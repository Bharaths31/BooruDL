//! Engine integration tests against a local HTTP server that streams
//! slowly, honors or ignores `Range`, and can fail on purpose.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use md5::{Digest, Md5};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::core::downloader::files::hex;
use crate::core::models::Rating;
use crate::core::storage::DownloadedRecord;
use crate::core::storage::template::DEFAULT_TEMPLATE;

// ----- test server ------------------------------------------------------

#[derive(Debug, Clone)]
struct Route {
    body: Vec<u8>,
    chunk: usize,
    delay: Duration,
    honor_range: bool,
    /// Answer this many requests with 503 first.
    fail_first: usize,
}

impl Route {
    fn new(body: Vec<u8>) -> Self {
        Self {
            body,
            chunk: 64 * 1024,
            delay: Duration::ZERO,
            honor_range: true,
            fail_first: 0,
        }
    }

    fn slow(mut self) -> Self {
        self.chunk = 16 * 1024;
        self.delay = Duration::from_millis(15);
        self
    }
}

#[derive(Debug, Default)]
struct ServerState {
    routes: HashMap<String, Route>,
    /// `(path, Range header)` of every request.
    requests: Vec<(String, Option<String>)>,
    active: usize,
    max_active: usize,
}

#[derive(Clone)]
struct TestServer {
    base: String,
    state: Arc<Mutex<ServerState>>,
}

impl TestServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(ServerState::default()));
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(handle(stream, Arc::clone(&shared)));
            }
        });
        Self { base, state }
    }

    fn route(&self, path: &str, route: Route) -> String {
        self.state
            .lock()
            .unwrap()
            .routes
            .insert(path.to_owned(), route);
        format!("{}{path}", self.base)
    }

    fn requests(&self, path: &str) -> Vec<Option<String>> {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(p, _)| p == path)
            .map(|(_, r)| r.clone())
            .collect()
    }

    fn max_active(&self) -> usize {
        self.state.lock().unwrap().max_active
    }
}

async fn handle(mut stream: TcpStream, state: Arc<Mutex<ServerState>>) {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut byte).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&byte[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let mut lines = head.lines();
    let path = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");
    // Routes ignore the query string, like a file host checking a token.
    let path = path.split('?').next().unwrap_or(path).to_owned();
    let range = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("range"))
        .map(|(_, v)| v.trim().to_owned());

    let route = {
        let mut s = state.lock().unwrap();
        s.requests.push((path.clone(), range.clone()));
        match s.routes.get_mut(&path) {
            None => Err(
                &b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..],
            ),
            Some(route) if route.fail_first > 0 => {
                route.fail_first -= 1;
                Err(&b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..])
            }
            Some(route) => Ok(route.clone()),
        }
    };
    let route = match route {
        Ok(route) => route,
        Err(reply) => {
            let _ = stream.write_all(reply).await;
            return;
        }
    };

    let len = route.body.len();
    let start = range
        .filter(|_| route.honor_range)
        .and_then(|r| {
            r.strip_prefix("bytes=")?
                .strip_suffix('-')?
                .parse::<usize>()
                .ok()
        })
        .unwrap_or(0);
    let header = if start >= len && start > 0 {
        let _ = stream
            .write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return;
    } else if start > 0 {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{len}\r\nConnection: close\r\n\r\n",
            len - start,
            len - 1
        )
    } else {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n")
    };
    if stream.write_all(header.as_bytes()).await.is_err() {
        return;
    }

    {
        let mut s = state.lock().unwrap();
        s.active += 1;
        s.max_active = s.max_active.max(s.active);
    }
    for (index, piece) in route.body[start..].chunks(route.chunk.max(1)).enumerate() {
        // Pause between chunks, not after the last one, so a finished
        // transfer stops counting as active as soon as its bytes are out.
        if index > 0 && !route.delay.is_zero() {
            tokio::time::sleep(route.delay).await;
        }
        if stream.write_all(piece).await.is_err() || stream.flush().await.is_err() {
            break;
        }
    }
    state.lock().unwrap().active -= 1;
}

// ----- helpers ----------------------------------------------------------

/// Deterministic, non-repeating test bytes.
fn body(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + i / 251) % 256) as u8).collect()
}

fn md5_of(bytes: &[u8]) -> String {
    hex(&Md5::digest(bytes))
}

fn post(id: u64, url: &str, bytes: &[u8]) -> Post {
    Post {
        id,
        md5: md5_of(bytes),
        file_url: url.to_owned(),
        preview_url: None,
        file_ext: "bin".into(),
        rating: Rating::General,
        tags: vec!["tag_a".into(), "tag_b".into()],
        artist_tags: vec!["artist".into()],
        character_tags: vec![],
        copyright_tags: vec![],
        width: 1,
        height: 1,
        file_size: Some(bytes.len() as u64),
        source_site: Site::Safebooru,
        source: None,
    }
}

fn settings(base_dir: &Path) -> DownloadSettings {
    DownloadSettings {
        base_dir: base_dir.to_path_buf(),
        template: PathTemplate::parse(DEFAULT_TEMPLATE).unwrap(),
        duplicate_policy: DuplicatePolicy::Skip,
        sidecar_format: SidecarFormat::None,
        concurrency: 4,
        per_site_connections: HashMap::new(),
        default_connections: 4,
        retry: RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        },
        progress_interval: Duration::from_millis(10),
    }
}

struct Harness {
    manager: DownloadManager,
    events: mpsc::UnboundedReceiver<DownloadEvent>,
    dir: tempfile::TempDir,
}

fn harness_with(settings_fn: impl FnOnce(&mut DownloadSettings), db: Option<Database>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let mut s = settings(&dir.path().join("library"));
    settings_fn(&mut s);
    let db = db.unwrap_or_else(|| Database::open_in_memory().unwrap());
    let (manager, events) = DownloadManager::new(s, Client::new(), db, RateLimiters::unlimited());
    Harness {
        manager,
        events,
        dir,
    }
}

fn harness() -> Harness {
    harness_with(|_| {}, None)
}

impl Harness {
    fn base(&self) -> PathBuf {
        self.manager.settings().base_dir.clone()
    }

    fn target(&self, post: &Post) -> PathBuf {
        self.manager.settings().template.render(&TemplateContext {
            base_dir: &self.base(),
            post,
            query: None,
        })
    }

    async fn item(&self, id: i64) -> crate::core::storage::QueueItem {
        self.manager
            .inner
            .db(move |db| db.queue_item(id))
            .await
            .unwrap()
            .unwrap()
    }

    async fn idle(&self) {
        tokio::time::timeout(Duration::from_secs(20), self.manager.wait_until_idle())
            .await
            .expect("downloads did not finish in time");
    }

    async fn enqueue_one(&self, post: Post) -> i64 {
        let report = self.manager.enqueue_posts(vec![post], None).await.unwrap();
        assert_eq!(report.queued.len(), 1, "{report:?}");
        report.queued[0]
    }

    fn drain(&mut self) -> Vec<DownloadEvent> {
        let mut out = Vec::new();
        while let Ok(e) = self.events.try_recv() {
            out.push(e);
        }
        out
    }
}

/// Waits until `path` holds at least `min` bytes.
async fn wait_for_bytes(path: &Path, min: u64) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) >= min {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("partial file did not grow");
}

// ----- tests ------------------------------------------------------------

#[tokio::test]
async fn downloads_verifies_and_renames_atomically() {
    let server = TestServer::start().await;
    let bytes = body(300_000);
    let url = server.route("/a.bin", Route::new(bytes.clone()));
    let mut h = harness_with(|s| s.sidecar_format = SidecarFormat::Json, None);
    let p = post(1, &url, &bytes);
    let target = h.target(&p);
    let id = h.enqueue_one(p).await;
    h.idle().await;

    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    assert!(!part_path(&target).exists());
    assert!(target.starts_with(h.base().join("safebooru/general/artist")));
    let sidecar: Post = serde_json::from_str(
        &std::fs::read_to_string(files::with_suffix(&target, ".json")).unwrap(),
    )
    .unwrap();
    assert_eq!(sidecar.id, 1);

    let item = h.item(id).await;
    assert_eq!(item.status, DownloadStatus::Completed);
    assert_eq!(item.bytes_done, bytes.len() as u64);
    assert_eq!(item.attempts, 1);
    let record = h
        .manager
        .inner
        .db(|db| db.find_downloaded(Site::Safebooru, 1, ""))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.path, target);
    assert_eq!(record.md5, md5_of(&bytes));

    let events = h.drain();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DownloadEvent::Queued { id: i, .. } if *i == id))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DownloadEvent::Progress { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DownloadEvent::Completed { path, .. } if *path == target))
    );
    let stats = h.manager.stats().borrow().clone();
    assert_eq!((stats.total, stats.completed), (1, 1));
    assert_eq!(stats.bytes_done, bytes.len() as u64);
}

#[tokio::test]
async fn pause_mid_stream_then_resume_with_range() {
    let server = TestServer::start().await;
    let bytes = body(1_000_000);
    let url = server.route("/big.bin", Route::new(bytes.clone()).slow());
    let h = harness();
    let p = post(2, &url, &bytes);
    let target = h.target(&p);
    let id = h.enqueue_one(p).await;

    wait_for_bytes(&part_path(&target), 100_000).await;
    h.manager.pause(id).await.unwrap();
    h.idle().await;

    let item = h.item(id).await;
    assert_eq!(item.status, DownloadStatus::Paused);
    let partial = std::fs::metadata(part_path(&target)).unwrap().len();
    assert!(
        partial >= 100_000 && partial < bytes.len() as u64,
        "{partial}"
    );
    assert_eq!(item.bytes_done, partial);
    assert!(!target.exists());

    h.manager.resume(id).await.unwrap();
    h.idle().await;
    assert_eq!(h.item(id).await.status, DownloadStatus::Completed);
    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    assert_eq!(
        server.requests("/big.bin"),
        vec![None, Some(format!("bytes={partial}-"))]
    );
}

#[tokio::test]
async fn server_ignoring_range_restarts_clean() {
    let server = TestServer::start().await;
    let bytes = body(200_000);
    let mut route = Route::new(bytes.clone());
    route.honor_range = false;
    let url = server.route("/norange.bin", route);
    let h = harness();
    let p = post(3, &url, &bytes);
    let target = h.target(&p);
    // A stale partial file with wrong bytes.
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(part_path(&target), vec![0xAA; 5_000]).unwrap();

    let id = h.enqueue_one(p).await;
    h.idle().await;
    assert_eq!(h.item(id).await.status, DownloadStatus::Completed);
    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    assert_eq!(
        server.requests("/norange.bin"),
        vec![Some("bytes=5000-".to_owned())]
    );
}

#[tokio::test]
async fn md5_mismatch_fails_after_retries_and_cleans_up() {
    let server = TestServer::start().await;
    let bytes = body(10_000);
    let url = server.route("/bad.bin", Route::new(bytes.clone()));
    let h = harness();
    let mut p = post(4, &url, &bytes);
    p.md5 = "0".repeat(32);
    let target = h.target(&p);
    let id = h.enqueue_one(p).await;
    h.idle().await;

    let item = h.item(id).await;
    assert_eq!(item.status, DownloadStatus::Failed);
    assert!(item.last_error.unwrap().contains("MD5 mismatch"));
    assert_eq!(item.attempts, 3);
    assert_eq!(server.requests("/bad.bin").len(), 3);
    assert!(!target.exists());
    assert!(!part_path(&target).exists());
}

#[tokio::test]
async fn transient_503_is_retried() {
    let server = TestServer::start().await;
    let bytes = body(5_000);
    let mut route = Route::new(bytes.clone());
    route.fail_first = 2;
    let url = server.route("/flaky.bin", route);
    let h = harness();
    let id = h.enqueue_one(post(5, &url, &bytes)).await;
    h.idle().await;
    let item = h.item(id).await;
    assert_eq!(item.status, DownloadStatus::Completed);
    assert_eq!(item.attempts, 3);
}

#[tokio::test]
async fn http_404_fails_without_retrying() {
    let server = TestServer::start().await;
    let h = harness();
    let id = h
        .enqueue_one(post(6, &format!("{}/missing.bin", server.base), b"x"))
        .await;
    h.idle().await;
    let item = h.item(id).await;
    assert_eq!(item.status, DownloadStatus::Failed);
    assert!(item.last_error.unwrap().contains("404"));
    assert_eq!(server.requests("/missing.bin").len(), 1);
}

#[tokio::test]
async fn cancel_deletes_partial_file_and_retry_restarts() {
    let server = TestServer::start().await;
    let bytes = body(800_000);
    let url = server.route("/cancel.bin", Route::new(bytes.clone()).slow());
    let h = harness();
    let p = post(7, &url, &bytes);
    let target = h.target(&p);
    let id = h.enqueue_one(p).await;

    wait_for_bytes(&part_path(&target), 50_000).await;
    h.manager.cancel(id).await.unwrap();
    h.idle().await;
    assert_eq!(h.item(id).await.status, DownloadStatus::Cancelled);
    assert!(!part_path(&target).exists());

    h.manager.retry(id).await.unwrap();
    h.idle().await;
    assert_eq!(h.item(id).await.status, DownloadStatus::Completed);
    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    // The retry started from zero: no Range header.
    assert_eq!(server.requests("/cancel.bin"), vec![None, None]);
}

#[tokio::test]
async fn global_concurrency_limit_is_respected() {
    let server = TestServer::start().await;
    let h = harness_with(|s| s.concurrency = 2, None);
    let posts: Vec<Post> = (0..6)
        .map(|i| {
            let bytes = body(150_000 + i);
            let url = server.route(&format!("/c{i}.bin"), Route::new(bytes.clone()).slow());
            post(100 + i as u64, &url, &bytes)
        })
        .collect();
    let report = h.manager.enqueue_posts(posts, None).await.unwrap();
    assert_eq!(report.queued.len(), 6);
    h.idle().await;
    assert_eq!(server.max_active(), 2);
    assert_eq!(h.manager.stats().borrow().completed, 6);
}

#[tokio::test]
async fn per_host_limit_is_respected() {
    let server = TestServer::start().await;
    let h = harness_with(|s| s.default_connections = 1, None);
    let posts: Vec<Post> = (0..3)
        .map(|i| {
            let bytes = body(60_000 + i);
            let url = server.route(&format!("/h{i}.bin"), Route::new(bytes.clone()).slow());
            post(200 + i as u64, &url, &bytes)
        })
        .collect();
    h.manager.enqueue_posts(posts, None).await.unwrap();
    h.idle().await;
    assert_eq!(server.max_active(), 1);
}

#[tokio::test]
async fn pause_all_and_resume_all() {
    let server = TestServer::start().await;
    let h = harness();
    let posts: Vec<Post> = (0..3)
        .map(|i| {
            let bytes = body(400_000 + i);
            let url = server.route(&format!("/p{i}.bin"), Route::new(bytes.clone()).slow());
            post(300 + i as u64, &url, &bytes)
        })
        .collect();
    let ids = h.manager.enqueue_posts(posts, None).await.unwrap().queued;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(h.manager.pause_all().await.unwrap(), 3);
    h.idle().await;
    for &id in &ids {
        assert_eq!(h.item(id).await.status, DownloadStatus::Paused);
    }
    assert_eq!(h.manager.stats().borrow().paused, 3);

    assert_eq!(h.manager.resume_all().await.unwrap(), 3);
    h.idle().await;
    for &id in &ids {
        assert_eq!(h.item(id).await.status, DownloadStatus::Completed);
    }
}

#[tokio::test]
async fn resume_right_after_pause_is_not_lost() {
    let server = TestServer::start().await;
    let bytes = body(500_000);
    let url = server.route("/quick.bin", Route::new(bytes.clone()).slow());
    let h = harness();
    let p = post(8, &url, &bytes);
    let target = h.target(&p);
    let id = h.enqueue_one(p).await;
    wait_for_bytes(&part_path(&target), 20_000).await;

    h.manager.pause(id).await.unwrap();
    h.manager.resume(id).await.unwrap();
    h.idle().await;
    assert_eq!(h.item(id).await.status, DownloadStatus::Completed);
    assert_eq!(std::fs::read(&target).unwrap(), bytes);
}

#[tokio::test]
async fn duplicates_are_skipped_at_enqueue() {
    let server = TestServer::start().await;
    let h = harness();
    let a = body(1_000);
    let b = body(2_000);
    let c = body(3_000);
    let url = server.route("/x.bin", Route::new(a.clone()));

    // `a` was downloaded before from another site; `b` is on disk.
    let record = DownloadedRecord {
        site: Site::Danbooru,
        post_id: 999,
        md5: md5_of(&a),
        path: PathBuf::from("/elsewhere/a"),
        file_size: 1_000,
        downloaded_at: 0,
    };
    let local = LocalFileSeed {
        path: h.base().join("old/b.bin"),
        md5: md5_of(&b),
    };
    h.manager
        .inner
        .db(move |db| {
            db.record_download(&record)?;
            db.upsert_local_file(&crate::core::storage::LocalFile {
                path: local.path,
                md5: local.md5,
                file_size: 2_000,
                modified: 0,
            })
        })
        .await
        .unwrap();

    // Hold the queue so the new item stays queued during the test.
    h.manager.set_concurrency(1);
    let held = h
        .manager
        .inner
        .global
        .clone()
        .acquire_owned()
        .await
        .unwrap();

    let posts = vec![
        post(10, &url, &a), // same MD5 as a past download
        post(11, &url, &b), // same MD5 as a file on disk
        post(12, &url, &c), // new
        post(13, &url, &c), // same MD5 as #12, queued just now
    ];
    let report = h.manager.enqueue_posts(posts, None).await.unwrap();
    assert_eq!(report.queued.len(), 1);
    assert_eq!(report.already_downloaded, 2);
    assert_eq!(report.already_queued, 1);

    // The same post again is already queued.
    let again = h
        .manager
        .enqueue_posts(vec![post(12, &url, &c)], None)
        .await
        .unwrap();
    assert_eq!((again.queued.len(), again.already_queued), (0, 1));
    drop(held);
    // The item downloads `/x.bin` (bytes `a`), whose MD5 is not `c`'s:
    // it fails integrity, which is fine for this test.
    h.idle().await;
}

struct LocalFileSeed {
    path: PathBuf,
    md5: String,
}

#[tokio::test]
async fn overwrite_policy_ignores_history() {
    let server = TestServer::start().await;
    let bytes = body(1_000);
    let url = server.route("/o.bin", Route::new(bytes.clone()));
    let h = harness_with(|s| s.duplicate_policy = DuplicatePolicy::Overwrite, None);
    let p = post(20, &url, &bytes);
    let target = h.target(&p);
    let id = h.enqueue_one(p.clone()).await;
    h.idle().await;
    assert_eq!(h.item(id).await.status, DownloadStatus::Completed);

    // Already downloaded, but Overwrite queues it again once the old queue
    // row is cleared.
    h.manager.clear_completed().await.unwrap();
    std::fs::write(&target, b"stale").unwrap();
    let id = h.enqueue_one(p).await;
    h.idle().await;
    assert_eq!(h.item(id).await.status, DownloadStatus::Completed);
    assert_eq!(std::fs::read(&target).unwrap(), bytes);
}

#[tokio::test]
async fn identical_file_at_target_is_adopted_and_different_one_renamed() {
    let server = TestServer::start().await;
    let one = body(4_000);
    let two = body(5_000);
    let url_one = server.route("/one.bin", Route::new(one.clone()));
    let url_two = server.route("/two.bin", Route::new(two.clone()));
    let h = harness();

    let p1 = post(30, &url_one, &one);
    let t1 = h.target(&p1);
    std::fs::create_dir_all(t1.parent().unwrap()).unwrap();
    std::fs::write(&t1, &one).unwrap();

    let p2 = post(31, &url_two, &two);
    let t2 = h.target(&p2);
    std::fs::write(&t2, b"someone else's file").unwrap();

    h.manager.enqueue_posts(vec![p1, p2], None).await.unwrap();
    h.idle().await;

    assert_eq!(std::fs::read(&t1).unwrap(), one);
    let renamed = t1.with_file_name(format!(
        "{} (1).bin",
        t1.file_stem().unwrap().to_string_lossy()
    ));
    assert!(!renamed.exists(), "identical file must not be stored twice");

    assert_eq!(std::fs::read(&t2).unwrap(), b"someone else's file");
    let t2_renamed = t2.with_file_name(format!(
        "{} (1).bin",
        t2.file_stem().unwrap().to_string_lossy()
    ));
    assert_eq!(std::fs::read(&t2_renamed).unwrap(), two);
}

#[tokio::test]
async fn restore_resumes_interrupted_download_after_restart() {
    let server = TestServer::start().await;
    let bytes = body(200_000);
    let url = server.route("/restart.bin", Route::new(bytes.clone()));
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("db.sqlite3");
    let base = dir.path().join("library");
    let p = post(40, &url, &bytes);
    let target = settings(&base).template.render(&TemplateContext {
        base_dir: &base,
        post: &p,
        query: None,
    });

    // State left by a crash: Downloading, with half the file on disk.
    {
        let db = Database::open(&db_path).unwrap();
        let id = db.enqueue(&p, &target, None).unwrap().unwrap();
        db.set_status(id, DownloadStatus::Downloading, None)
            .unwrap();
        db.set_progress(id, 70_000, Some(200_000)).unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(part_path(&target), &bytes[..70_000]).unwrap();
    }

    let db = Database::open(&db_path).unwrap();
    let (manager, _events) = DownloadManager::new(
        settings(&base),
        Client::new(),
        db,
        RateLimiters::unlimited(),
    );
    assert_eq!(manager.restore().await.unwrap(), 1);
    tokio::time::timeout(Duration::from_secs(20), manager.wait_until_idle())
        .await
        .unwrap();

    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    assert_eq!(
        server.requests("/restart.bin"),
        vec![Some("bytes=70000-".to_owned())]
    );
    assert_eq!(manager.stats().borrow().completed, 1);
}

#[tokio::test]
async fn library_scan_hashes_skips_and_forgets() {
    let h = harness();
    let base = h.base();
    std::fs::create_dir_all(base.join("sub")).unwrap();
    std::fs::write(base.join("a.png"), b"aaa").unwrap();
    std::fs::write(base.join("sub/b.jpg"), b"bbbb").unwrap();
    std::fs::write(base.join("c.txt"), b"tags").unwrap();
    std::fs::write(base.join("d.png.part"), b"partial").unwrap();

    let report = h
        .manager
        .scan_library(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        (report.files_seen, report.hashed, report.unchanged),
        (2, 2, 0)
    );

    let again = h
        .manager
        .scan_library(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((again.hashed, again.unchanged), (0, 2));

    std::fs::write(base.join("a.png"), b"changed!").unwrap();
    std::fs::remove_file(base.join("sub/b.jpg")).unwrap();
    let third = h
        .manager
        .scan_library(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((third.hashed, third.removed), (1, 1));

    // A post whose file is already on disk is not queued.
    let p = post(50, "http://127.0.0.1:9/never", b"changed!");
    let report = h.manager.enqueue_posts(vec![p], None).await.unwrap();
    assert_eq!((report.queued.len(), report.already_downloaded), (0, 1));

    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(h.manager.scan_library(cancel).await.unwrap().cancelled);
    drop(h.dir);
}

/// Hands out a fresh link to `real` on every call, like a site whose file
/// links expire; fails the first `fail_first` calls with a 503.
#[derive(Debug)]
struct ExpiringLinks {
    real: String,
    calls: Mutex<u32>,
    fail_first: u32,
    status_after: Option<u16>,
}

#[async_trait::async_trait]
impl crate::core::providers::BooruProvider for ExpiringLinks {
    fn site(&self) -> Site {
        Site::Rule34Video
    }
    fn max_limit(&self) -> u32 {
        1
    }
    async fn search(&self, _: &crate::core::providers::SearchQuery) -> Result<Vec<Post>> {
        Ok(vec![])
    }
    async fn autocomplete_tags(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Vec<crate::core::providers::TagSuggestion>> {
        Ok(vec![])
    }
    async fn resolve_file_url(&self, _: &Post) -> Result<Option<String>> {
        let call = {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        if call <= self.fail_first {
            return Err(Error::Api {
                site: Site::Rule34Video,
                status: self.status_after.unwrap_or(503),
                message: "busy".into(),
            });
        }
        Ok(Some(format!("{}?token={call}", self.real)))
    }
}

fn video_post(id: u64, page: &str) -> Post {
    Post {
        md5: String::new(),
        file_url: page.to_owned(),
        file_ext: "mp4".into(),
        source_site: Site::Rule34Video,
        source: Some(page.to_owned()),
        file_size: None,
        ..post(id, page, b"")
    }
}

#[tokio::test]
async fn expiring_links_are_resolved_per_attempt_and_named_by_md5() {
    let server = TestServer::start().await;
    let bytes = body(20_000);
    let real = server.route("/clip.mp4", Route::new(bytes.clone()));
    let mut h = harness();
    let resolver = Arc::new(ExpiringLinks {
        real,
        calls: Mutex::new(0),
        fail_first: 1,
        status_after: None,
    });
    h.manager.register_provider(resolver.clone());

    let page = format!("{}/video/77/some-title/", server.base);
    let queued = h.enqueue_one(video_post(77, &page)).await;
    let unnamed = h.item(queued).await.target_path;
    assert!(
        unnamed.to_string_lossy().contains("unknown_md5"),
        "{unnamed:?}"
    );
    h.idle().await;

    let item = h.item(queued).await;
    assert_eq!(
        item.status,
        DownloadStatus::Completed,
        "{:?}",
        item.last_error
    );
    assert_eq!(
        *resolver.calls.lock().unwrap(),
        2,
        "503 once, then a fresh link"
    );
    assert!(
        server.requests("/video/77/some-title/").is_empty(),
        "the page URL is never downloaded"
    );

    let md5 = md5_of(&bytes);
    let completed = h
        .drain()
        .into_iter()
        .find_map(|e| match e {
            DownloadEvent::Completed { path, md5, .. } => Some((path, md5)),
            _ => None,
        })
        .unwrap();
    assert_eq!(completed.1, md5);
    assert!(
        completed.0.ends_with(format!("77_{md5}.mp4")),
        "{:?}",
        completed.0
    );
    assert_eq!(std::fs::read(&completed.0).unwrap(), bytes);
    assert!(!part_path(&unnamed).exists());

    // Known now, by ID and by MD5.
    let again = h
        .manager
        .enqueue_posts(vec![video_post(77, &page)], None)
        .await
        .unwrap();
    assert_eq!(again.already_downloaded, 1);
}

#[tokio::test]
async fn a_gone_video_page_fails_without_retrying() {
    let h = harness();
    let resolver = Arc::new(ExpiringLinks {
        real: "http://127.0.0.1:9/never".into(),
        calls: Mutex::new(0),
        fail_first: u32::MAX,
        status_after: Some(404),
    });
    h.manager.register_provider(resolver.clone());
    let queued = h
        .enqueue_one(video_post(5, "http://127.0.0.1:9/video/5/x/"))
        .await;
    h.idle().await;
    let item = h.item(queued).await;
    assert_eq!(item.status, DownloadStatus::Failed);
    assert_eq!(*resolver.calls.lock().unwrap(), 1);
}
