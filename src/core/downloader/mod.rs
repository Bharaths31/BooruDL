//! The download engine.
//!
//! [`DownloadManager`] runs every queue item as a tokio task. A task waits
//! for a global permit (the concurrency limit), then a permit for the file's
//! host, then the site's rate limiter, and streams the file to
//! `<target>.part` while hashing it. Only a complete file whose MD5 matches
//! the post is renamed into place. Queue state lives in SQLite, so a restart
//! resumes where the last run stopped.
//!
//! Duplicates are caught twice: [`DownloadManager::enqueue_posts`] skips
//! posts whose ID or MD5 was downloaded before, is already queued, or was
//! found on disk by [`DownloadManager::scan_library`]; and a finished file
//! whose target path already holds identical bytes is not stored twice.

mod files;
mod job;
pub mod scan;
mod stats;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use reqwest::Client;
use tokio::sync::{Notify, Semaphore, mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::core::config::{CONCURRENCY_RANGE, Config};
use crate::core::error::{Error, Result};
use crate::core::models::{DownloadStatus, DuplicatePolicy, Post, SidecarFormat, Site};
use crate::core::providers::BooruProvider;
use crate::core::ratelimit::{RateLimiters, RetryPolicy};
use crate::core::storage::template::TemplateContext;
use crate::core::storage::{Database, PathTemplate, QueueItem};

pub use scan::ScanReport;
pub use stats::{BatchStats, Rate};

use files::part_path;
use stats::StatsTracker;

/// Everything the engine needs from the user's settings.
#[derive(Debug, Clone)]
pub struct DownloadSettings {
    pub base_dir: PathBuf,
    pub template: PathTemplate,
    pub duplicate_policy: DuplicatePolicy,
    pub sidecar_format: SidecarFormat,
    /// Downloads running at once, across all sites.
    pub concurrency: usize,
    /// Downloads running at once per file host, by the file's site.
    pub per_site_connections: HashMap<Site, usize>,
    /// Per-host limit for sites missing from `per_site_connections`.
    pub default_connections: usize,
    pub retry: RetryPolicy,
    /// How often progress is reported and saved.
    pub progress_interval: Duration,
}

impl DownloadSettings {
    pub fn from_config(config: &Config) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            base_dir: config.base_dir.clone(),
            template: config.template()?,
            duplicate_policy: config.duplicate_policy,
            sidecar_format: config.sidecar_format,
            concurrency: config.concurrency,
            per_site_connections: config
                .all_sites()
                .into_iter()
                .map(|site| (site, config.max_connections(site)))
                .collect(),
            default_connections: 2,
            retry: RetryPolicy::default(),
            progress_interval: Duration::from_millis(500),
        })
    }
}

/// What the engine reports to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum DownloadEvent {
    Queued {
        id: i64,
        site: Site,
        post_id: u64,
        target_path: PathBuf,
    },
    Status {
        id: i64,
        status: DownloadStatus,
        error: Option<String>,
    },
    Progress {
        id: i64,
        bytes_done: u64,
        total_bytes: Option<u64>,
        rate: Rate,
    },
    Completed {
        id: i64,
        path: PathBuf,
        md5: String,
        bytes: u64,
    },
    Removed {
        id: i64,
    },
    ScanProgress {
        files_seen: usize,
    },
}

/// Results of [`DownloadManager::enqueue_posts`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnqueueReport {
    /// Row IDs of the new queue items.
    pub queued: Vec<i64>,
    /// Skipped: same post or same file downloaded before, or found on disk.
    pub already_downloaded: usize,
    /// Skipped: same post or same file already in the queue.
    pub already_queued: usize,
}

const INTENT_PAUSE: u8 = 1;
const INTENT_CANCEL: u8 = 2;

/// Control handle of one running task.
#[derive(Debug, Default)]
struct Job {
    token: CancellationToken,
    /// Why `token` was cancelled: 0 (not cancelled), [`INTENT_PAUSE`] or
    /// [`INTENT_CANCEL`].
    intent: AtomicU8,
    /// Resume was asked for while a pause was still winding down.
    requeue: AtomicBool,
}

impl Job {
    fn stop(&self, intent: u8) {
        self.intent.store(intent, Ordering::SeqCst);
        self.requeue.store(false, Ordering::SeqCst);
        self.token.cancel();
    }
}

pub(crate) struct Inner {
    db: Arc<Mutex<Database>>,
    client: Client,
    /// Swapped whole by [`DownloadManager::update_settings`].
    settings: std::sync::RwLock<Arc<DownloadSettings>>,
    limiters: RateLimiters,
    global: Arc<Semaphore>,
    concurrency: Mutex<usize>,
    hosts: Mutex<HashMap<String, Arc<Semaphore>>>,
    jobs: Mutex<HashMap<i64, Arc<Job>>>,
    idle: Notify,
    events: mpsc::UnboundedSender<DownloadEvent>,
    stats: Mutex<StatsTracker>,
    stats_tx: watch::Sender<BatchStats>,
    /// Providers asked for a fresh file URL before each attempt.
    resolvers: Mutex<HashMap<Site, Arc<dyn BooruProvider>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Inner {
    /// Runs `f` on the database on a blocking thread.
    async fn db<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Database) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || f(&lock(&db)))
            .await
            .map_err(|e| Error::Task(e.to_string()))?
    }

    fn emit(&self, event: DownloadEvent) {
        // The UI may have dropped its receiver; downloads go on regardless.
        let _ = self.events.send(event);
    }

    fn publish_stats(&self) {
        let snapshot = lock(&self.stats).snapshot();
        self.stats_tx.send_replace(snapshot);
    }

    async fn set_status(
        &self,
        id: i64,
        status: DownloadStatus,
        error: Option<String>,
    ) -> Result<()> {
        let stored = error.clone();
        self.db(move |db| db.set_status(id, status, stored.as_deref()).map(|_| ()))
            .await?;
        lock(&self.stats).set_status(id, status);
        self.publish_stats();
        self.emit(DownloadEvent::Status { id, status, error });
        Ok(())
    }

    /// The current settings. Each job reads them once per step, so a change
    /// applies to the next step.
    fn settings(&self) -> Arc<DownloadSettings> {
        Arc::clone(&self.settings.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn host_semaphore(&self, host: &str, site: Site) -> Arc<Semaphore> {
        let settings = self.settings();
        let cap = settings
            .per_site_connections
            .get(&site)
            .copied()
            .unwrap_or(settings.default_connections)
            .max(1);
        let mut hosts = lock(&self.hosts);
        Arc::clone(
            hosts
                .entry(host.to_owned())
                .or_insert_with(|| Arc::new(Semaphore::new(cap))),
        )
    }
}

/// Handle to the download engine. Cheap to clone; all clones share one queue.
/// Must be used inside a tokio runtime.
#[derive(Clone)]
pub struct DownloadManager {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for DownloadManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadManager")
            .field("base_dir", &self.inner.settings().base_dir)
            .field("running", &lock(&self.inner.jobs).len())
            .finish_non_exhaustive()
    }
}

impl DownloadManager {
    /// Creates the engine. Call [`DownloadManager::restore`] next to pick up
    /// the persisted queue.
    pub fn new(
        settings: DownloadSettings,
        client: Client,
        db: Database,
        limiters: RateLimiters,
    ) -> (Self, mpsc::UnboundedReceiver<DownloadEvent>) {
        let (events, receiver) = mpsc::unbounded_channel();
        let concurrency = settings
            .concurrency
            .clamp(*CONCURRENCY_RANGE.start(), *CONCURRENCY_RANGE.end());
        let (stats_tx, _) = watch::channel(BatchStats::default());
        let inner = Inner {
            db: Arc::new(Mutex::new(db)),
            client,
            settings: std::sync::RwLock::new(Arc::new(settings)),
            limiters,
            global: Arc::new(Semaphore::new(concurrency)),
            concurrency: Mutex::new(concurrency),
            hosts: Mutex::new(HashMap::new()),
            jobs: Mutex::new(HashMap::new()),
            idle: Notify::new(),
            events,
            stats: Mutex::new(StatsTracker::default()),
            stats_tx,
            resolvers: Mutex::new(HashMap::new()),
        };
        (
            Self {
                inner: Arc::new(inner),
            },
            receiver,
        )
    }

    /// Lets the engine ask `provider` for a fresh file URL before every
    /// attempt on its site's posts. Needed for sites whose links expire
    /// (rule34video); harmless for the rest.
    pub fn register_provider(&self, provider: Arc<dyn BooruProvider>) {
        lock(&self.inner.resolvers).insert(provider.site(), provider);
    }

    pub fn settings(&self) -> Arc<DownloadSettings> {
        self.inner.settings()
    }

    /// Replaces the settings: folder, template, policies and limits. Queued
    /// items keep the path they were given; new ones use the new settings.
    /// Per-host limits apply to hosts not seen yet.
    pub fn update_settings(&self, settings: DownloadSettings) {
        let concurrency = settings.concurrency;
        *self
            .inner
            .settings
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(settings);
        self.set_concurrency(concurrency);
    }

    /// Every queue item, oldest first.
    pub async fn queue_items(&self) -> Result<Vec<QueueItem>> {
        self.inner.db(Database::load_queue).await
    }

    /// Live batch totals.
    pub fn stats(&self) -> watch::Receiver<BatchStats> {
        self.inner.stats_tx.subscribe()
    }

    /// Loads the persisted queue: items interrupted mid-download go back to
    /// Queued, and every Queued item starts. Returns how many started.
    pub async fn restore(&self) -> Result<usize> {
        let items = self
            .inner
            .db(|db| {
                db.recover_interrupted()?;
                db.load_queue()
            })
            .await?;
        {
            let mut stats = lock(&self.inner.stats);
            for item in &items {
                let done = if item.status == DownloadStatus::Completed {
                    item.total_bytes.unwrap_or(item.bytes_done)
                } else {
                    item.bytes_done
                };
                let total = item.total_bytes.or(item.post.file_size);
                stats.track(item.id, item.status, done, total);
            }
        }
        self.inner.publish_stats();
        let mut started = 0;
        for item in items.iter().filter(|i| i.status == DownloadStatus::Queued) {
            spawn_job(&self.inner, item.id);
            started += 1;
        }
        Ok(started)
    }

    /// Queues posts for download and starts them.
    ///
    /// With the Skip policy, posts already downloaded (same site and ID, or
    /// same MD5 on any site, or an MD5 found by the library scan) are left
    /// out. Posts already queued are always left out. Gelbooru-family posts
    /// need [`BooruProvider::resolve_tag_categories`] first if the template
    /// uses artist, character or copyright tokens.
    ///
    /// [`BooruProvider::resolve_tag_categories`]: crate::core::providers::BooruProvider::resolve_tag_categories
    pub async fn enqueue_posts(
        &self,
        posts: Vec<Post>,
        query: Option<String>,
    ) -> Result<EnqueueReport> {
        let settings = self.inner.settings();
        let base_dir = settings.base_dir.clone();
        let template = settings.template.clone();
        let skip_known = settings.duplicate_policy == DuplicatePolicy::Skip;

        let (report, added) = self
            .inner
            .db(move |db| {
                let mut report = EnqueueReport::default();
                let mut added = Vec::new();
                for post in posts {
                    let site = post.source_site;
                    if skip_known
                        && (db.find_downloaded(site, post.id, &post.md5)?.is_some()
                            || db.find_local_by_md5(&post.md5)?.is_some())
                    {
                        report.already_downloaded += 1;
                        continue;
                    }
                    if db.is_md5_queued(&post.md5)? {
                        report.already_queued += 1;
                        continue;
                    }
                    let target = template.render(&TemplateContext {
                        base_dir: &base_dir,
                        post: &post,
                        query: query.as_deref(),
                    });
                    match db.enqueue(&post, &target, query.as_deref())? {
                        Some(id) => {
                            report.queued.push(id);
                            added.push((id, site, post.id, target, post.file_size));
                        }
                        None => report.already_queued += 1,
                    }
                }
                Ok((report, added))
            })
            .await?;

        {
            let mut stats = lock(&self.inner.stats);
            for (id, _, _, _, size) in &added {
                stats.track(*id, DownloadStatus::Queued, 0, *size);
            }
        }
        self.inner.publish_stats();
        for (id, site, post_id, target_path, _) in added {
            self.inner.emit(DownloadEvent::Queued {
                id,
                site,
                post_id,
                target_path,
            });
            spawn_job(&self.inner, id);
        }
        Ok(report)
    }

    /// Pauses one item, keeping its partial file for resuming.
    pub async fn pause(&self, id: i64) -> Result<()> {
        if let Some(job) = self.active(id) {
            job.stop(INTENT_PAUSE);
            return Ok(());
        }
        if self.status(id).await? == Some(DownloadStatus::Queued) {
            self.inner
                .set_status(id, DownloadStatus::Paused, None)
                .await?;
        }
        Ok(())
    }

    /// Resumes a paused item.
    pub async fn resume(&self, id: i64) -> Result<()> {
        if let Some(job) = self.active(id) {
            if job.intent.load(Ordering::SeqCst) == INTENT_PAUSE {
                job.requeue.store(true, Ordering::SeqCst);
            }
            return Ok(());
        }
        if self.status(id).await? == Some(DownloadStatus::Paused) {
            self.requeue(id).await?;
        }
        Ok(())
    }

    /// Tries a failed or cancelled item again.
    pub async fn retry(&self, id: i64) -> Result<()> {
        if self.active(id).is_some() {
            return Ok(());
        }
        if matches!(
            self.status(id).await?,
            Some(DownloadStatus::Failed | DownloadStatus::Cancelled)
        ) {
            self.requeue(id).await?;
        }
        Ok(())
    }

    /// Cancels an item and deletes its partial file.
    pub async fn cancel(&self, id: i64) -> Result<()> {
        if let Some(job) = self.active(id) {
            job.stop(INTENT_CANCEL);
            return Ok(());
        }
        if matches!(
            self.status(id).await?,
            Some(DownloadStatus::Queued | DownloadStatus::Paused | DownloadStatus::Failed)
        ) {
            cancel_stopped(&self.inner, id).await?;
        }
        Ok(())
    }

    /// Pauses every running or waiting item. Returns how many.
    pub async fn pause_all(&self) -> Result<usize> {
        let jobs: Vec<Arc<Job>> = lock(&self.inner.jobs).values().cloned().collect();
        for job in &jobs {
            job.stop(INTENT_PAUSE);
        }
        Ok(jobs.len())
    }

    /// Resumes every paused item. Returns how many.
    pub async fn resume_all(&self) -> Result<usize> {
        let paused = self
            .inner
            .db(|db| db.queue_by_status(DownloadStatus::Paused))
            .await?;
        for item in &paused {
            self.resume(item.id).await?;
        }
        Ok(paused.len())
    }

    /// Removes completed items from the queue (not their files).
    pub async fn clear_completed(&self) -> Result<usize> {
        let ids = self
            .inner
            .db(|db| {
                let ids: Vec<i64> = db
                    .queue_by_status(DownloadStatus::Completed)?
                    .iter()
                    .map(|i| i.id)
                    .collect();
                db.clear_completed()?;
                Ok(ids)
            })
            .await?;
        {
            let mut stats = lock(&self.inner.stats);
            for id in &ids {
                stats.remove(*id);
            }
        }
        self.inner.publish_stats();
        for &id in &ids {
            self.inner.emit(DownloadEvent::Removed { id });
        }
        Ok(ids.len())
    }

    /// Changes the global concurrency limit (clamped to 1–16). Running
    /// downloads finish; the new limit applies as permits free up.
    pub fn set_concurrency(&self, limit: usize) {
        let limit = limit.clamp(*CONCURRENCY_RANGE.start(), *CONCURRENCY_RANGE.end());
        let mut current = lock(&self.inner.concurrency);
        if limit > *current {
            self.inner.global.add_permits(limit - *current);
        } else if limit < *current {
            let surplus = u32::try_from(*current - limit).unwrap_or(u32::MAX);
            let global = Arc::clone(&self.inner.global);
            tokio::spawn(async move {
                if let Ok(permits) = global.acquire_many_owned(surplus).await {
                    permits.forget();
                }
            });
        }
        *current = limit;
    }

    /// Waits until no item is running or waiting.
    pub async fn wait_until_idle(&self) {
        loop {
            let notified = self.inner.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if lock(&self.inner.jobs).is_empty() {
                return;
            }
            notified.await;
        }
    }

    /// Hashes the files under the base folder so posts whose MD5 is already
    /// on disk are not downloaded again. Unchanged files (same size and
    /// modification time) are not hashed twice.
    pub async fn scan_library(&self, cancel: CancellationToken) -> Result<ScanReport> {
        let db = Arc::clone(&self.inner.db);
        let root = self.inner.settings().base_dir.clone();
        let events = self.inner.events.clone();
        tokio::task::spawn_blocking(move || {
            scan::scan_library(&db, &root, &cancel, |files_seen| {
                let _ = events.send(DownloadEvent::ScanProgress { files_seen });
            })
        })
        .await
        .map_err(|e| Error::Task(e.to_string()))?
    }

    fn active(&self, id: i64) -> Option<Arc<Job>> {
        lock(&self.inner.jobs).get(&id).cloned()
    }

    async fn status(&self, id: i64) -> Result<Option<DownloadStatus>> {
        Ok(self
            .inner
            .db(move |db| db.queue_item(id))
            .await?
            .map(|item| item.status))
    }

    async fn requeue(&self, id: i64) -> Result<()> {
        self.inner
            .set_status(id, DownloadStatus::Queued, None)
            .await?;
        spawn_job(&self.inner, id);
        Ok(())
    }
}

/// Starts a task for `id` unless one is already running.
fn spawn_job(inner: &Arc<Inner>, id: i64) {
    let job = {
        let mut jobs = lock(&inner.jobs);
        if jobs.contains_key(&id) {
            return;
        }
        let job = Arc::new(Job::default());
        jobs.insert(id, Arc::clone(&job));
        job
    };
    start_task(Arc::clone(inner), id, job);
}

fn start_task(inner: Arc<Inner>, id: i64, job: Arc<Job>) {
    tokio::spawn(async move {
        let result = job::run(&inner, id, &job.token).await;
        let intent = job.intent.load(Ordering::SeqCst);
        // Status bookkeeping errors cannot be reported anywhere better than
        // the event stream, which `finish` already uses.
        let _ = finish(&inner, id, result, intent).await;

        let requeue = intent == INTENT_PAUSE && job.requeue.load(Ordering::SeqCst);
        if requeue
            && inner
                .set_status(id, DownloadStatus::Queued, None)
                .await
                .is_ok()
        {
            let next = Arc::new(Job::default());
            lock(&inner.jobs).insert(id, Arc::clone(&next));
            start_task(Arc::clone(&inner), id, next);
            return;
        }
        let now_idle = {
            let mut jobs = lock(&inner.jobs);
            jobs.remove(&id);
            jobs.is_empty()
        };
        if now_idle {
            inner.idle.notify_waiters();
        }
    });
}

/// Records how a task ended, unless it completed (which `job::run` records).
async fn finish(inner: &Inner, id: i64, result: Result<job::JobEnd>, intent: u8) -> Result<()> {
    match (result, intent) {
        (Ok(job::JobEnd::Completed), _) => Ok(()),
        (_, INTENT_CANCEL) => cancel_stopped(inner, id).await,
        (Ok(job::JobEnd::Stopped), _) => inner.set_status(id, DownloadStatus::Paused, None).await,
        (Err(e), _) => {
            inner
                .set_status(id, DownloadStatus::Failed, Some(e.to_string()))
                .await
        }
    }
}

/// Marks an item that is not running as Cancelled and deletes its `.part`.
async fn cancel_stopped(inner: &Inner, id: i64) -> Result<()> {
    if let Some(item) = inner.db(move |db| db.queue_item(id)).await? {
        files::remove_if_exists(&part_path(&item.target_path)).await?;
    }
    inner
        .db(move |db| db.set_progress(id, 0, None).map(|_| ()))
        .await?;
    {
        let mut stats = lock(&inner.stats);
        stats.track(id, DownloadStatus::Cancelled, 0, None);
    }
    inner.set_status(id, DownloadStatus::Cancelled, None).await
}
