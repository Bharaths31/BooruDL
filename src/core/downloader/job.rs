//! One queue item from start to finish: permits, rate limit, transfer to
//! `.part` with resume, MD5 check, and the atomic rename into place.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use md5::{Digest, Md5};
use reqwest::StatusCode;
use reqwest::header::{CONTENT_RANGE, RANGE};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::core::downloader::files::{
    free_path, hex, host_of, md5_file, part_path, remove_if_exists, write_sidecar,
};
use crate::core::downloader::{DownloadEvent, Inner, lock};
use crate::core::error::{Error, Result};
use crate::core::http::{is_transient, retry_after};
use crate::core::models::{DownloadStatus, DuplicatePolicy};
use crate::core::providers::BooruProvider;
use crate::core::ratelimit::TokenBucket;
use crate::core::storage::db::{DownloadedRecord, QueueItem, unix_now};
use crate::core::storage::template::TemplateContext;

/// How a task ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JobEnd {
    /// The file is in place and recorded.
    Completed,
    /// Paused or cancelled; the caller decides which from the job's intent.
    Stopped,
}

/// How one transfer attempt ended.
enum Attempt {
    Done {
        md5: String,
        size: u64,
    },
    Stopped,
    /// Worth another try after `after` (or the policy's backoff).
    Retry {
        error: Error,
        after: Option<Duration>,
    },
}

pub(super) async fn run(inner: &Arc<Inner>, id: i64, token: &CancellationToken) -> Result<JobEnd> {
    let Some(_global) = acquire(&inner.global, token).await? else {
        return Ok(JobEnd::Stopped);
    };
    let item = inner
        .db(move |db| db.queue_item(id))
        .await?
        .ok_or_else(|| Error::Download(format!("queue item {id} no longer exists")))?;
    let site = item.post.source_site;
    let host = inner.host_semaphore(&host_of(&item.post.file_url), site);
    let Some(_host) = acquire(&host, token).await? else {
        return Ok(JobEnd::Stopped);
    };

    inner
        .set_status(id, DownloadStatus::Downloading, None)
        .await?;
    let limiter = inner.limiters.get(site);
    let policy = inner.settings().retry;
    let part = part_path(&item.target_path);
    let expected_md5 = item.post.md5.trim().to_ascii_lowercase();

    let resolver = lock(&inner.resolvers).get(&site).cloned();

    let mut retry = 0;
    let (md5, size) = loop {
        inner.db(move |db| db.increment_attempts(id)).await?;
        let url = match resolve_url(resolver.as_deref(), &item, token).await? {
            Resolved::Url(url) => url,
            Resolved::Stopped => return Ok(JobEnd::Stopped),
            Resolved::Retry(error) => {
                if retry + 1 >= policy.max_attempts {
                    return Err(error);
                }
                let delay = policy.delay(retry, None);
                tokio::select! {
                    biased;
                    () = token.cancelled() => return Ok(JobEnd::Stopped),
                    () = tokio::time::sleep(delay) => {}
                }
                retry += 1;
                continue;
            }
        };
        let (error, after) = match transfer(inner, &item, &url, &limiter, token).await? {
            Attempt::Done { md5, size } => {
                if expected_md5.is_empty() || expected_md5 == md5 {
                    break (md5, size);
                }
                // Bad bytes cannot be resumed from; start over.
                remove_if_exists(&part).await?;
                let error = Error::Integrity {
                    expected: expected_md5.clone(),
                    actual: md5,
                };
                (error, None)
            }
            Attempt::Stopped => return Ok(JobEnd::Stopped),
            Attempt::Retry { error, after } => (error, after),
        };
        if retry + 1 >= policy.max_attempts {
            return Err(error);
        }
        let delay = policy.delay(retry, after);
        tokio::select! {
            biased;
            () = token.cancelled() => return Ok(JobEnd::Stopped),
            () = tokio::time::sleep(delay) => {}
        }
        retry += 1;
    };

    finalize(inner, &item, md5, size).await?;
    Ok(JobEnd::Completed)
}

/// A permit, or `None` if the token is cancelled first.
async fn acquire(
    semaphore: &Arc<Semaphore>,
    token: &CancellationToken,
) -> Result<Option<OwnedSemaphorePermit>> {
    tokio::select! {
        biased;
        () = token.cancelled() => Ok(None),
        permit = Arc::clone(semaphore).acquire_owned() => permit
            .map(Some)
            .map_err(|e| Error::Task(e.to_string())),
    }
}

/// Outcome of asking for the URL to download from.
enum Resolved {
    Url(String),
    Stopped,
    Retry(Error),
}

/// The URL to download from: the post's own, or a fresh one from the
/// site's provider.
async fn resolve_url(
    resolver: Option<&dyn BooruProvider>,
    item: &QueueItem,
    token: &CancellationToken,
) -> Result<Resolved> {
    let Some(resolver) = resolver else {
        return Ok(Resolved::Url(item.post.file_url.clone()));
    };
    let resolved = tokio::select! {
        biased;
        () = token.cancelled() => return Ok(Resolved::Stopped),
        resolved = resolver.resolve_file_url(&item.post) => resolved,
    };
    match resolved {
        Ok(url) => Ok(Resolved::Url(
            url.unwrap_or_else(|| item.post.file_url.clone()),
        )),
        // The page is gone or forbidden: another try will not help.
        Err(error) if is_permanent(&error) => Err(error),
        Err(error) => Ok(Resolved::Retry(error)),
    }
}

fn is_permanent(error: &Error) -> bool {
    match error {
        Error::Api { status, .. } => !StatusCode::from_u16(*status).is_ok_and(is_transient),
        Error::UnsupportedQuery { .. } => true,
        _ => false,
    }
}

/// Downloads into `<target>.part`, resuming from its current length.
async fn transfer(
    inner: &Inner,
    item: &QueueItem,
    url: &str,
    limiter: &TokenBucket,
    token: &CancellationToken,
) -> Result<Attempt> {
    let site = item.post.source_site;
    let part = part_path(&item.target_path);
    if let Some(dir) = item.target_path.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| Error::io_path(dir, e))?;
    }
    let existing = match tokio::fs::metadata(&part).await {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(Error::io_path(&part, e)),
    };

    tokio::select! {
        biased;
        () = token.cancelled() => return Ok(Attempt::Stopped),
        () = limiter.acquire() => {}
    }
    let mut request = inner.client.get(url);
    if existing > 0 {
        request = request.header(RANGE, format!("bytes={existing}-"));
    }
    let sent = tokio::select! {
        biased;
        () = token.cancelled() => return Ok(Attempt::Stopped),
        sent = request.send() => sent,
    };
    let mut response = match sent {
        Ok(response) => response,
        Err(e) => {
            return Ok(Attempt::Retry {
                error: e.into(),
                after: None,
            });
        }
    };

    let status = response.status();
    let (mut file, mut hasher, mut done, total) = match status {
        StatusCode::PARTIAL_CONTENT if existing > 0 => {
            let range = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range);
            match range {
                Some((start, size)) if start == existing => {
                    let hasher = hash_prefix(&part).await?;
                    let file = OpenOptions::new()
                        .append(true)
                        .open(&part)
                        .await
                        .map_err(|e| Error::io_path(&part, e))?;
                    let total = size.or_else(|| response.content_length().map(|n| n + existing));
                    (file, hasher, existing, total)
                }
                _ => {
                    remove_if_exists(&part).await?;
                    return Ok(Attempt::Retry {
                        error: Error::Download("server resumed at the wrong offset".into()),
                        after: None,
                    });
                }
            }
        }
        // 200 (also after a Range request the server ignored): start over.
        s if s.is_success() => {
            let file = File::create(&part)
                .await
                .map_err(|e| Error::io_path(&part, e))?;
            (file, Md5::new(), 0, response.content_length())
        }
        StatusCode::RANGE_NOT_SATISFIABLE => {
            remove_if_exists(&part).await?;
            return Ok(Attempt::Retry {
                error: http_error(site, status),
                after: None,
            });
        }
        s if is_transient(s) => {
            return Ok(Attempt::Retry {
                error: http_error(site, s),
                after: retry_after(response.headers()),
            });
        }
        s => return Err(http_error(site, s)),
    };

    let mut reporter = Reporter::new(inner, item.id, total);
    reporter.publish(done).await?;
    loop {
        tokio::select! {
            biased;
            () = token.cancelled() => {
                close(&mut file, &part).await?;
                reporter.publish(done).await?;
                return Ok(Attempt::Stopped);
            }
            chunk = response.chunk() => match chunk {
                Ok(Some(bytes)) => {
                    file.write_all(&bytes).await.map_err(|e| Error::io_path(&part, e))?;
                    hasher.update(&bytes);
                    done += bytes.len() as u64;
                    reporter.tick(done).await?;
                }
                Ok(None) => break,
                Err(e) => {
                    // Keep what arrived; the next attempt resumes from it.
                    close(&mut file, &part).await?;
                    reporter.publish(done).await?;
                    return Ok(Attempt::Retry { error: e.into(), after: None });
                }
            },
        }
    }
    close(&mut file, &part).await?;
    reporter.publish(done).await?;

    if let Some(total) = total
        && done != total
    {
        return Ok(Attempt::Retry {
            error: Error::Download(format!("got {done} of {total} bytes")),
            after: None,
        });
    }
    Ok(Attempt::Done {
        md5: hex(&hasher.finalize()),
        size: done,
    })
}

fn http_error(site: crate::core::models::Site, status: StatusCode) -> Error {
    Error::Api {
        site,
        status: status.as_u16(),
        message: status
            .canonical_reason()
            .unwrap_or("request failed")
            .to_owned(),
    }
}

/// Flushes and syncs so the bytes survive a crash.
async fn close(file: &mut File, path: &Path) -> Result<()> {
    file.flush().await.map_err(|e| Error::io_path(path, e))?;
    file.sync_all().await.map_err(|e| Error::io_path(path, e))
}

/// MD5 state after the bytes already in `path`.
async fn hash_prefix(path: &Path) -> Result<Md5> {
    let mut file = File::open(path)
        .await
        .map_err(|e| Error::io_path(path, e))?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .await
            .map_err(|e| Error::io_path(path, e))?;
        if n == 0 {
            return Ok(hasher);
        }
        hasher.update(&buf[..n]);
    }
}

/// `bytes 100-199/1000` -> `(100, Some(1000))`; `bytes 100-199/*` ->
/// `(100, None)`.
pub(super) fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes")?.trim_start();
    let (range, size) = rest.split_once('/')?;
    let (start, _end) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let size = match size.trim() {
        "*" => None,
        n => Some(n.parse().ok()?),
    };
    Some((start, size))
}

/// Moves the verified `.part` into place, writes the sidecar and records
/// the download.
async fn finalize(inner: &Inner, item: &QueueItem, md5: String, size: u64) -> Result<()> {
    let id = item.id;
    let part = part_path(&item.target_path);
    // Sites that publish no MD5 get their path rendered again now that the
    // hash is known, so `{md5}` in the template still works.
    let mut post = item.post.clone();
    let renamed;
    let target = if post.md5.trim().is_empty() {
        post.md5.clone_from(&md5);
        let settings = inner.settings();
        renamed = settings.template.render(&TemplateContext {
            base_dir: &settings.base_dir,
            post: &post,
            query: item.query.as_deref(),
        });
        if let Some(dir) = renamed.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(|e| Error::io_path(dir, e))?;
        }
        &renamed
    } else {
        &item.target_path
    };

    let settings = inner.settings();
    let final_path = match settings.duplicate_policy {
        DuplicatePolicy::Overwrite => target.clone(),
        DuplicatePolicy::Skip | DuplicatePolicy::Rename => {
            if same_file_at(target, &md5).await? {
                // Identical bytes are already there: keep them, drop ours.
                remove_if_exists(&part).await?;
                target.clone()
            } else {
                free_path(target).await?
            }
        }
    };
    if tokio::fs::try_exists(&part)
        .await
        .map_err(|e| Error::io_path(&part, e))?
    {
        tokio::fs::rename(&part, &final_path)
            .await
            .map_err(|e| Error::io_path(&final_path, e))?;
        sync_parent(&final_path).await;
    }
    write_sidecar(&final_path, &post, settings.sidecar_format).await?;

    let record = DownloadedRecord {
        site: post.source_site,
        post_id: post.id,
        md5: md5.clone(),
        path: final_path.clone(),
        file_size: size,
        downloaded_at: unix_now(),
    };
    inner
        .db(move |db| {
            db.record_download(&record)?;
            db.set_progress(id, size, Some(size))?;
            Ok(())
        })
        .await?;
    {
        let mut stats = lock(&inner.stats);
        stats.progress(id, size, Some(size), Instant::now());
    }
    inner
        .set_status(id, DownloadStatus::Completed, None)
        .await?;
    inner.emit(DownloadEvent::Completed {
        id,
        path: final_path,
        md5,
        bytes: size,
    });
    Ok(())
}

/// True if `path` exists and its MD5 is `md5`.
async fn same_file_at(path: &Path, md5: &str) -> Result<bool> {
    if !tokio::fs::try_exists(path)
        .await
        .map_err(|e| Error::io_path(path, e))?
    {
        return Ok(false);
    }
    let owned: PathBuf = path.to_path_buf();
    let actual = tokio::task::spawn_blocking(move || md5_file(&owned))
        .await
        .map_err(|e| Error::Task(e.to_string()))?
        .map_err(|e| Error::io_path(path, e))?;
    Ok(actual == md5)
}

/// Syncs the folder so the rename itself survives a crash. Best effort:
/// the file is already complete either way.
async fn sync_parent(path: &Path) {
    if let Some(dir) = path.parent()
        && let Ok(handle) = File::open(dir).await
    {
        let _ = handle.sync_all().await;
    }
}

/// Throttled progress: events, stats and the database.
struct Reporter<'a> {
    inner: &'a Inner,
    id: i64,
    total: Option<u64>,
    last: Instant,
}

impl<'a> Reporter<'a> {
    fn new(inner: &'a Inner, id: i64, total: Option<u64>) -> Self {
        Self {
            inner,
            id,
            total,
            last: Instant::now(),
        }
    }

    async fn tick(&mut self, done: u64) -> Result<()> {
        if self.last.elapsed() >= self.inner.settings().progress_interval {
            self.publish(done).await?;
        }
        Ok(())
    }

    async fn publish(&mut self, done: u64) -> Result<()> {
        self.last = Instant::now();
        let (id, total) = (self.id, self.total);
        let rate = lock(&self.inner.stats).progress(id, done, total, self.last);
        self.inner.publish_stats();
        self.inner.emit(DownloadEvent::Progress {
            id,
            bytes_done: done,
            total_bytes: total,
            rate,
        });
        self.inner
            .db(move |db| db.set_progress(id, done, total).map(|_| ()))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_parsing() {
        assert_eq!(
            parse_content_range("bytes 100-199/1000"),
            Some((100, Some(1000)))
        );
        assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, None)));
        assert_eq!(parse_content_range("bytes */1000"), None);
        assert_eq!(parse_content_range("items 1-2/3"), None);
    }
}
