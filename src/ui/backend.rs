//! The async side of the GUI. Runs on the tokio runtime, owns the providers
//! and the download engine, and talks to the UI thread only through
//! [`Command`] and [`Reply`] channels. The UI never blocks on it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use booru_dl::core::batch::{CollectOptions, collect_query};
use booru_dl::core::config::{AppPaths, Config};
use booru_dl::core::downloader::{
    BatchStats, DownloadEvent, DownloadManager, DownloadSettings, EnqueueReport,
};
use booru_dl::core::filter::PostFilter;
use booru_dl::core::http::build_client;
use booru_dl::core::models::{Post, Site};
use booru_dl::core::providers::{BooruProvider, Page, SearchQuery, TagSuggestion, build_provider};
use booru_dl::core::ratelimit::RateLimiters;
use booru_dl::core::storage::{Database, QueueItem};
use booru_dl::core::{Error, Result};
use eframe::egui;
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use crate::ui::thumbs::{self, ThumbKey};

/// Posts per search page in the grid.
pub const GRID_PAGE_SIZE: u32 = 60;
/// Thumbnails fetched at once.
const THUMB_CONNECTIONS: usize = 6;

/// A request from the UI.
#[derive(Debug)]
pub enum Command {
    Search {
        request: u64,
        site: Site,
        tags: String,
        page: u32,
    },
    Autocomplete {
        request: u64,
        site: Site,
        prefix: String,
    },
    Thumbnail {
        key: ThumbKey,
        url: String,
        blur: bool,
    },
    /// Full-size preview for the double-click view.
    Preview {
        key: ThumbKey,
        url: String,
        blur: bool,
    },
    /// Queue these posts (all from one site) after resolving their tags.
    QueuePosts {
        site: Site,
        posts: Vec<Post>,
        query: Option<String>,
    },
    /// Search `pages` pages from `first_page` and queue every match.
    QueueAllPages {
        site: Site,
        tags: String,
        first_page: u32,
        pages: u32,
    },
    StopCollecting,
    Pause(i64),
    Resume(i64),
    Retry(i64),
    Cancel(i64),
    PauseAll,
    ResumeAll,
    ClearCompleted,
    SetConcurrency(usize),
    RefreshQueue,
    ScanLibrary,
    SaveConfig(Box<Config>),
    PickFolder,
}

/// One page of search results, already filtered.
#[derive(Debug)]
pub struct SearchPage {
    pub site: Site,
    pub page: u32,
    pub posts: Vec<Post>,
    pub rejected_by_rating: usize,
    pub rejected_by_blacklist: usize,
}

/// How serious a notice is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Error,
}

/// A message from the backend.
#[derive(Debug)]
pub enum Reply {
    Search {
        request: u64,
        result: std::result::Result<SearchPage, String>,
    },
    Suggestions {
        request: u64,
        items: Vec<TagSuggestion>,
    },
    Thumbnail {
        key: ThumbKey,
        image: Option<egui::ColorImage>,
    },
    Preview {
        key: ThumbKey,
        image: Option<egui::ColorImage>,
    },
    Queue(Vec<QueueItem>),
    Download(DownloadEvent),
    Stats(BatchStats),
    /// `None` when collecting stopped.
    Collecting(Option<String>),
    Notice(Level, String),
    ConfigSaved(Box<Config>),
    ConfigRejected(String),
    FolderPicked(PathBuf),
}

/// Sends replies and wakes the UI.
#[derive(Clone)]
struct Outbox {
    tx: mpsc::UnboundedSender<Reply>,
    ctx: egui::Context,
}

impl Outbox {
    fn send(&self, reply: Reply) {
        // The UI is gone if this fails; nothing is left to tell.
        let _ = self.tx.send(reply);
        self.ctx.request_repaint();
    }

    fn notice(&self, level: Level, text: impl Into<String>) {
        self.send(Reply::Notice(level, text.into()));
    }
}

/// Everything rebuilt when the config changes.
struct Services {
    config: Arc<Config>,
    client: reqwest::Client,
    providers: HashMap<Site, Arc<dyn BooruProvider>>,
}

impl Services {
    fn new(config: Config, limiters: &RateLimiters) -> Result<Self> {
        let client = build_client(&config)?;
        let providers = config
            .all_sites()
            .into_iter()
            .filter_map(|site| {
                build_provider(site, &config, client.clone(), limiters)
                    .ok()
                    .map(|p| (site, p))
            })
            .collect();
        Ok(Self {
            config: Arc::new(config),
            client,
            providers,
        })
    }

    fn provider(&self, site: Site) -> Result<Arc<dyn BooruProvider>> {
        use booru_dl::core::config::SiteStatus;
        let name = self.config.display_name(site);
        match self.config.site_status(site) {
            SiteStatus::Ready => {}
            SiteStatus::Disabled => {
                return Err(Error::InvalidConfig(format!(
                    "{name} is turned off in Settings"
                )));
            }
            SiteStatus::NeedsCredentials => {
                return Err(Error::InvalidConfig(format!(
                    "{name} needs an API key: add it in Settings → Sites"
                )));
            }
            SiteStatus::Unknown => {
                return Err(Error::InvalidConfig(format!("unknown site `{site}`")));
            }
        }
        self.providers
            .get(&site)
            .cloned()
            .ok_or_else(|| Error::InvalidConfig(format!("{name} is not set up")))
    }
}

/// The running backend.
pub struct Backend {
    services: Arc<std::sync::RwLock<Arc<Services>>>,
    limiters: RateLimiters,
    manager: DownloadManager,
    paths: AppPaths,
    out: Outbox,
    thumb_slots: Arc<Semaphore>,
    thumb_dir: Option<PathBuf>,
    collecting: std::sync::Mutex<Option<CancellationToken>>,
}

/// Starts the backend on `runtime`. Returns the command sender and the
/// reply receiver for the UI.
pub fn start(
    runtime: &tokio::runtime::Runtime,
    config: Config,
    paths: AppPaths,
    ctx: egui::Context,
) -> Result<(
    mpsc::UnboundedSender<Command>,
    mpsc::UnboundedReceiver<Reply>,
)> {
    let (reply_tx, reply_rx) = mpsc::unbounded_channel();
    let (command_tx, mut command_rx) = mpsc::unbounded_channel();
    let out = Outbox { tx: reply_tx, ctx };

    let _guard = runtime.enter();
    let limiters = RateLimiters::from_config(&config);
    let services = Services::new(config.clone(), &limiters)?;
    let db = Database::open(&paths.database_file)?;
    let settings = DownloadSettings::from_config(&config)?;
    let (manager, events) =
        DownloadManager::new(settings, services.client.clone(), db, limiters.clone());
    for provider in services.providers.values() {
        manager.register_provider(Arc::clone(provider));
    }

    let backend = Arc::new(Backend {
        services: Arc::new(std::sync::RwLock::new(Arc::new(services))),
        limiters,
        manager,
        paths,
        out,
        thumb_slots: Arc::new(Semaphore::new(THUMB_CONNECTIONS)),
        thumb_dir: thumbs::cache_dir(),
        collecting: std::sync::Mutex::new(None),
    });

    runtime.spawn(forward_events(Arc::clone(&backend), events));
    runtime.spawn(forward_stats(Arc::clone(&backend)));
    runtime.spawn({
        let backend = Arc::clone(&backend);
        async move {
            match backend.manager.restore().await {
                Ok(0) => {}
                Ok(n) => backend
                    .out
                    .notice(Level::Info, format!("Resuming {n} saved download(s)")),
                Err(e) => backend.out.notice(Level::Error, e.to_string()),
            }
            backend.refresh_queue().await;
        }
    });
    runtime.spawn(async move {
        while let Some(command) = command_rx.recv().await {
            let backend = Arc::clone(&backend);
            tokio::spawn(async move { backend.handle(command).await });
        }
    });
    Ok((command_tx, reply_rx))
}

async fn forward_events(backend: Arc<Backend>, mut events: mpsc::UnboundedReceiver<DownloadEvent>) {
    while let Some(event) = events.recv().await {
        backend.out.send(Reply::Download(event));
    }
}

async fn forward_stats(backend: Arc<Backend>) {
    let mut stats = backend.manager.stats();
    loop {
        let snapshot = stats.borrow_and_update().clone();
        backend.out.send(Reply::Stats(snapshot));
        if stats.changed().await.is_err() {
            return;
        }
        // At most a few updates a second is plenty for the UI.
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

impl Backend {
    fn services(&self) -> Arc<Services> {
        Arc::clone(
            &self
                .services
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    async fn handle(&self, command: Command) {
        let result = match command {
            Command::Search {
                request,
                site,
                tags,
                page,
            } => {
                let result = self
                    .search(site, &tags, page)
                    .await
                    .map_err(|e| e.to_string());
                self.out.send(Reply::Search { request, result });
                Ok(())
            }
            Command::Autocomplete {
                request,
                site,
                prefix,
            } => {
                let items = self.autocomplete(site, &prefix).await.unwrap_or_default();
                self.out.send(Reply::Suggestions { request, items });
                Ok(())
            }
            Command::Thumbnail { key, url, blur } => {
                let image = self.thumbnail(&key, &url, blur).await;
                self.out.send(Reply::Thumbnail { key, image });
                Ok(())
            }
            Command::Preview { key, url, blur } => {
                let image = self.preview(&key, &url, blur).await;
                self.out.send(Reply::Preview { key, image });
                Ok(())
            }
            Command::QueuePosts { site, posts, query } => {
                self.queue_posts(site, posts, query).await
            }
            Command::QueueAllPages {
                site,
                tags,
                first_page,
                pages,
            } => self.queue_all_pages(site, tags, first_page, pages).await,
            Command::StopCollecting => {
                if let Some(token) = self
                    .collecting
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    token.cancel();
                }
                Ok(())
            }
            Command::Pause(id) => self.manager.pause(id).await,
            Command::Resume(id) => self.manager.resume(id).await,
            Command::Retry(id) => self.manager.retry(id).await,
            Command::Cancel(id) => self.manager.cancel(id).await,
            Command::PauseAll => self.manager.pause_all().await.map(drop),
            Command::ResumeAll => self.manager.resume_all().await.map(drop),
            Command::ClearCompleted => {
                let result = self.manager.clear_completed().await.map(drop);
                self.refresh_queue().await;
                result
            }
            Command::SetConcurrency(n) => {
                self.manager.set_concurrency(n);
                Ok(())
            }
            Command::RefreshQueue => {
                self.refresh_queue().await;
                Ok(())
            }
            Command::ScanLibrary => self.scan_library().await,
            Command::SaveConfig(config) => {
                self.save_config(*config);
                Ok(())
            }
            Command::PickFolder => {
                if let Some(folder) = rfd::AsyncFileDialog::new()
                    .set_title("Download folder")
                    .pick_folder()
                    .await
                {
                    self.out
                        .send(Reply::FolderPicked(folder.path().to_path_buf()));
                }
                Ok(())
            }
        };
        if let Err(e) = result {
            self.out.notice(Level::Error, e.to_string());
        }
    }

    async fn search(&self, site: Site, tags: &str, page: u32) -> Result<SearchPage> {
        let services = self.services();
        let provider = services.provider(site)?;
        let query = SearchQuery::new(tags)
            .with_page(Page::Number(page.max(1)))
            .with_limit(GRID_PAGE_SIZE.min(provider.max_limit()));
        let posts = provider.search(&query).await?;
        let filter = PostFilter::from_config(&services.config, site);
        let outcome = filter.apply(posts);
        Ok(SearchPage {
            site,
            page,
            posts: outcome.kept,
            rejected_by_rating: outcome.rejected_by_rating,
            rejected_by_blacklist: outcome.rejected_by_blacklist,
        })
    }

    async fn autocomplete(&self, site: Site, prefix: &str) -> Result<Vec<TagSuggestion>> {
        let provider = self.services().provider(site)?;
        provider.autocomplete_tags(prefix, 10).await
    }

    async fn thumbnail(&self, key: &ThumbKey, url: &str, blur: bool) -> Option<egui::ColorImage> {
        let bytes = self.preview_bytes(key, url).await?;
        tokio::task::spawn_blocking(move || thumbs::decode(&bytes, blur))
            .await
            .ok()
            .flatten()
    }

    async fn preview(&self, key: &ThumbKey, url: &str, blur: bool) -> Option<egui::ColorImage> {
        let bytes = self.preview_bytes(key, url).await?;
        tokio::task::spawn_blocking(move || thumbs::decode_preview(&bytes, blur))
            .await
            .ok()
            .flatten()
    }

    async fn preview_bytes(&self, key: &ThumbKey, url: &str) -> Option<Vec<u8>> {
        let _slot = self.thumb_slots.acquire().await.ok()?;
        let client = self.services().client.clone();
        thumbs::load(&client, self.thumb_dir.as_deref(), key, url).await
    }

    async fn queue_posts(&self, site: Site, posts: Vec<Post>, query: Option<String>) -> Result<()> {
        let services = self.services();
        let provider = services.provider(site)?;
        let filter = PostFilter::from_config(&services.config, site);
        let total = posts.len();
        if total > 3 {
            self.out
                .notice(Level::Info, format!("Reading tags of {total} post(s)…"));
        }
        let mut posts = filter.apply(posts).kept;
        provider.resolve_tag_categories(&mut posts).await?;
        let posts = filter.apply(posts).kept;
        let skipped = total - posts.len();
        let report = self.manager.enqueue_posts(posts, query).await?;
        self.report_enqueue(&report, skipped);
        self.refresh_queue().await;
        Ok(())
    }

    async fn queue_all_pages(
        &self,
        site: Site,
        tags: String,
        first_page: u32,
        pages: u32,
    ) -> Result<()> {
        let services = self.services();
        let provider = services.provider(site)?;
        let filter = PostFilter::from_config(&services.config, site);
        let token = CancellationToken::new();
        if let Some(old) = self
            .collecting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(token.clone())
        {
            old.cancel();
        }
        self.out.send(Reply::Collecting(Some(format!(
            "Collecting {pages} page(s) of `{tags}` from {}…",
            services.config.display_name(site)
        ))));

        // From page 1, `collect_query` pages by post ID, which stays stable
        // while new posts arrive. From a later page, walk by page number.
        let result = if first_page <= 1 {
            let options = CollectOptions {
                max_pages: pages,
                per_page: provider.max_limit(),
            };
            collect_query(provider.as_ref(), &filter, &tags, options, &token).await
        } else {
            collect_from_page(provider.as_ref(), &filter, &tags, first_page, pages, &token).await
        };
        self.out.send(Reply::Collecting(None));
        let report = result?;
        let rejected = report.rejected_by_rating + report.rejected_by_blacklist;
        let enqueued = self
            .manager
            .enqueue_posts(report.posts, Some(tags.clone()))
            .await?;
        self.report_enqueue(&enqueued, rejected);
        if report.cancelled {
            self.out.notice(Level::Info, "Stopped collecting early");
        }
        self.refresh_queue().await;
        Ok(())
    }

    fn report_enqueue(&self, report: &EnqueueReport, filtered: usize) {
        let mut text = format!("Queued {}", report.queued.len());
        if report.already_downloaded > 0 {
            text.push_str(&format!(
                ", {} already downloaded",
                report.already_downloaded
            ));
        }
        if report.already_queued > 0 {
            text.push_str(&format!(", {} already queued", report.already_queued));
        }
        if filtered > 0 {
            text.push_str(&format!(", {filtered} filtered out"));
        }
        self.out.notice(Level::Info, text);
    }

    async fn refresh_queue(&self) {
        match self.manager.queue_items().await {
            Ok(items) => self.out.send(Reply::Queue(items)),
            Err(e) => self.out.notice(Level::Error, e.to_string()),
        }
    }

    async fn scan_library(&self) -> Result<()> {
        self.out
            .notice(Level::Info, "Scanning the download folder for known files…");
        let report = self.manager.scan_library(CancellationToken::new()).await?;
        self.out.notice(
            Level::Info,
            format!(
                "Library scan: {} file(s), {} hashed, {} unchanged, {} removed, {} error(s)",
                report.files_seen,
                report.hashed,
                report.unchanged,
                report.removed,
                report.errors.len()
            ),
        );
        Ok(())
    }

    fn save_config(&self, config: Config) {
        let saved = config
            .save(&self.paths.config_file)
            .and_then(|()| DownloadSettings::from_config(&config))
            .and_then(|settings| {
                let services = Services::new(config.clone(), &self.limiters)?;
                Ok((settings, services))
            });
        match saved {
            Ok((settings, services)) => {
                self.manager.update_settings(settings);
                for provider in services.providers.values() {
                    self.manager.register_provider(Arc::clone(provider));
                }
                *self
                    .services
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(services);
                self.out.send(Reply::ConfigSaved(Box::new(config)));
            }
            Err(e) => self.out.send(Reply::ConfigRejected(e.to_string())),
        }
    }
}

/// Like [`collect_query`], starting at page number `first`.
async fn collect_from_page(
    provider: &dyn BooruProvider,
    filter: &PostFilter,
    tags: &str,
    first: u32,
    pages: u32,
    cancel: &CancellationToken,
) -> Result<booru_dl::core::batch::CollectReport> {
    let mut report = booru_dl::core::batch::CollectReport::default();
    for number in first..first.saturating_add(pages) {
        if cancel.is_cancelled() {
            report.cancelled = true;
            break;
        }
        let query = SearchQuery::new(tags)
            .with_page(Page::Number(number))
            .with_limit(provider.max_limit());
        let posts = match provider.search(&query).await {
            Ok(posts) => posts,
            Err(Error::Api { status: 404, .. }) => break,
            Err(e) => return Err(e),
        };
        report.pages_fetched += 1;
        if posts.is_empty() {
            break;
        }
        let outcome = filter.apply(posts);
        report.rejected_by_rating += outcome.rejected_by_rating;
        report.rejected_by_blacklist += outcome.rejected_by_blacklist;
        let mut kept = outcome.kept;
        provider.resolve_tag_categories(&mut kept).await?;
        let outcome = filter.apply(kept);
        report.rejected_by_rating += outcome.rejected_by_rating;
        report.rejected_by_blacklist += outcome.rejected_by_blacklist;
        report.posts.extend(outcome.kept);
    }
    Ok(report)
}
