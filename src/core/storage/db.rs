//! SQLite persistence: the download queue (survives restarts) and the
//! record of finished downloads used for MD5 and post-ID dedup.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::core::error::{Error, Result};
use crate::core::models::{DownloadStatus, Post, Site};

/// Current schema version, stored in `PRAGMA user_version`.
const SCHEMA_VERSION: i64 = 2;

const SCHEMA_V1: &str = r"
CREATE TABLE downloaded_posts (
    site          TEXT    NOT NULL,
    post_id       INTEGER NOT NULL,
    md5           TEXT    NOT NULL,
    path          TEXT    NOT NULL,
    file_size     INTEGER NOT NULL,
    downloaded_at INTEGER NOT NULL,
    PRIMARY KEY (site, post_id)
);
CREATE INDEX idx_downloaded_posts_md5 ON downloaded_posts (md5) WHERE md5 <> '';

CREATE TABLE queue (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    site        TEXT    NOT NULL,
    post_id     INTEGER NOT NULL,
    md5         TEXT    NOT NULL,
    post_json   TEXT    NOT NULL,
    target_path TEXT    NOT NULL,
    query       TEXT,
    status      TEXT    NOT NULL,
    bytes_done  INTEGER NOT NULL DEFAULT 0,
    total_bytes INTEGER,
    attempts    INTEGER NOT NULL DEFAULT 0,
    last_error  TEXT,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    UNIQUE (site, post_id)
);
CREATE INDEX idx_queue_status ON queue (status);
";

/// v2: files found on disk by the library scan, for MD5 dedup of files
/// the app did not download itself.
const SCHEMA_V2: &str = r"
CREATE TABLE local_files (
    path       TEXT    PRIMARY KEY,
    md5        TEXT    NOT NULL,
    file_size  INTEGER NOT NULL,
    modified   INTEGER NOT NULL,
    scanned_at INTEGER NOT NULL
);
CREATE INDEX idx_local_files_md5 ON local_files (md5);
";

/// A file found on disk by the library scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub path: PathBuf,
    pub md5: String,
    pub file_size: u64,
    /// Modification time, seconds since the Unix epoch.
    pub modified: i64,
}

/// A finished download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedRecord {
    pub site: Site,
    pub post_id: u64,
    pub md5: String,
    pub path: PathBuf,
    pub file_size: u64,
    /// Seconds since the Unix epoch.
    pub downloaded_at: i64,
}

/// One row of the persistent download queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueItem {
    pub id: i64,
    pub post: Post,
    pub target_path: PathBuf,
    pub query: Option<String>,
    pub status: DownloadStatus,
    pub bytes_done: u64,
    pub total_bytes: Option<u64>,
    pub attempts: u32,
    pub last_error: Option<String>,
}

/// Handle to the app database.
///
/// `rusqlite::Connection` is `Send` but not `Sync`; the download engine owns
/// it behind a mutex or on a dedicated task.
#[derive(Debug)]
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Opens or creates the database at `path`, creating parent folders and
    /// migrating the schema.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(|e| Error::io_path(dir, e))?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Self::init(conn)
    }

    /// A private in-memory database, for tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&mut self) -> Result<()> {
        let version: i64 = self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(Error::InvalidConfig(format!(
                "database schema version {version} is newer than this app supports ({SCHEMA_VERSION})"
            )));
        }
        for (target, sql) in [(1, SCHEMA_V1), (2, SCHEMA_V2)] {
            if version < target {
                let tx = self.conn.transaction()?;
                tx.execute_batch(sql)?;
                tx.pragma_update(None, "user_version", target)?;
                tx.commit()?;
            }
        }
        Ok(())
    }

    // ----- dedup --------------------------------------------------------

    /// Finds an earlier download of the same post (same site and ID) or of
    /// the same file (same MD5, any site). An empty MD5 only matches by ID.
    pub fn find_downloaded(
        &self,
        site: Site,
        post_id: u64,
        md5: &str,
    ) -> Result<Option<DownloadedRecord>> {
        let md5 = md5.trim().to_ascii_lowercase();
        let record = self
            .conn
            .query_row(
                "SELECT site, post_id, md5, path, file_size, downloaded_at
                 FROM downloaded_posts
                 WHERE (site = ?1 AND post_id = ?2) OR (?3 <> '' AND md5 = ?3)
                 ORDER BY (site = ?1 AND post_id = ?2) DESC
                 LIMIT 1",
                params![site.as_str(), post_id, md5],
                downloaded_from_row,
            )
            .optional()?;
        Ok(record)
    }

    /// Stores a finished download, replacing any earlier record of the post.
    pub fn record_download(&self, record: &DownloadedRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO downloaded_posts (site, post_id, md5, path, file_size, downloaded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (site, post_id) DO UPDATE SET
                 md5 = excluded.md5,
                 path = excluded.path,
                 file_size = excluded.file_size,
                 downloaded_at = excluded.downloaded_at",
            params![
                record.site.as_str(),
                record.post_id,
                record.md5.to_ascii_lowercase(),
                path_to_db(&record.path)?,
                record.file_size,
                record.downloaded_at,
            ],
        )?;
        Ok(())
    }

    /// Forgets a download, e.g. after the user deleted the file.
    pub fn forget_download(&self, site: Site, post_id: u64) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM downloaded_posts WHERE site = ?1 AND post_id = ?2",
            params![site.as_str(), post_id],
        )?;
        Ok(n > 0)
    }

    // ----- library scan -------------------------------------------------

    /// The scan record for `path`, if it was scanned before.
    pub fn local_file(&self, path: &Path) -> Result<Option<LocalFile>> {
        let file = self
            .conn
            .query_row(
                "SELECT path, md5, file_size, modified FROM local_files WHERE path = ?1",
                params![path_to_db(path)?],
                local_from_row,
            )
            .optional()?;
        Ok(file)
    }

    /// A scanned file with this MD5, if any.
    pub fn find_local_by_md5(&self, md5: &str) -> Result<Option<LocalFile>> {
        let md5 = md5.trim().to_ascii_lowercase();
        if md5.is_empty() {
            return Ok(None);
        }
        let file = self
            .conn
            .query_row(
                "SELECT path, md5, file_size, modified FROM local_files WHERE md5 = ?1 LIMIT 1",
                params![md5],
                local_from_row,
            )
            .optional()?;
        Ok(file)
    }

    /// Stores or refreshes a scanned file.
    pub fn upsert_local_file(&self, file: &LocalFile) -> Result<()> {
        self.conn.execute(
            "INSERT INTO local_files (path, md5, file_size, modified, scanned_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (path) DO UPDATE SET
                 md5 = excluded.md5,
                 file_size = excluded.file_size,
                 modified = excluded.modified,
                 scanned_at = excluded.scanned_at",
            params![
                path_to_db(&file.path)?,
                file.md5.to_ascii_lowercase(),
                file.file_size,
                file.modified,
                unix_now(),
            ],
        )?;
        Ok(())
    }

    /// Every scanned path.
    pub fn local_file_paths(&self) -> Result<Vec<PathBuf>> {
        let mut stmt = self.conn.prepare("SELECT path FROM local_files")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut paths = Vec::new();
        for row in rows {
            paths.push(PathBuf::from(row?));
        }
        Ok(paths)
    }

    /// Forgets a scanned file, e.g. one deleted since the last scan.
    pub fn remove_local_file(&self, path: &Path) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM local_files WHERE path = ?1",
            params![path_to_db(path)?],
        )?;
        Ok(n > 0)
    }

    // ----- queue --------------------------------------------------------

    /// True if a queue item that has not failed or been cancelled already
    /// has this MD5. An empty MD5 never matches.
    pub fn is_md5_queued(&self, md5: &str) -> Result<bool> {
        let md5 = md5.trim().to_ascii_lowercase();
        if md5.is_empty() {
            return Ok(false);
        }
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM queue WHERE md5 = ?1 AND status NOT IN (?2, ?3) LIMIT 1",
                params![
                    md5,
                    DownloadStatus::Failed.as_str(),
                    DownloadStatus::Cancelled.as_str()
                ],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Adds a post to the queue as `Queued`.
    ///
    /// Returns the new row ID, or `None` if this post is already queued.
    pub fn enqueue(
        &self,
        post: &Post,
        target_path: &Path,
        query: Option<&str>,
    ) -> Result<Option<i64>> {
        let now = unix_now();
        let n = self.conn.execute(
            "INSERT INTO queue (site, post_id, md5, post_json, target_path, query, status,
                                created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
             ON CONFLICT (site, post_id) DO NOTHING",
            params![
                post.source_site.as_str(),
                post.id,
                post.md5.to_ascii_lowercase(),
                serde_json::to_string(post)?,
                path_to_db(target_path)?,
                query,
                DownloadStatus::Queued.as_str(),
                now,
            ],
        )?;
        Ok((n > 0).then(|| self.conn.last_insert_rowid()))
    }

    /// One queue item by row ID.
    pub fn queue_item(&self, id: i64) -> Result<Option<QueueItem>> {
        let item = self
            .conn
            .query_row(
                &format!("{QUEUE_SELECT} WHERE id = ?1"),
                params![id],
                queue_from_row,
            )
            .optional()?;
        item.transpose()
    }

    /// The whole queue, oldest first.
    pub fn load_queue(&self) -> Result<Vec<QueueItem>> {
        let mut stmt = self.conn.prepare(&format!("{QUEUE_SELECT} ORDER BY id"))?;
        let rows = stmt.query_map([], queue_from_row)?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row??);
        }
        Ok(items)
    }

    /// Queue items with the given status, oldest first.
    pub fn queue_by_status(&self, status: DownloadStatus) -> Result<Vec<QueueItem>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{QUEUE_SELECT} WHERE status = ?1 ORDER BY id"))?;
        let rows = stmt.query_map(params![status.as_str()], queue_from_row)?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row??);
        }
        Ok(items)
    }

    /// Sets an item's status. `error` replaces `last_error` (`None` clears it).
    pub fn set_status(&self, id: i64, status: DownloadStatus, error: Option<&str>) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE queue SET status = ?2, last_error = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, status.as_str(), error, unix_now()],
        )?;
        Ok(n > 0)
    }

    /// Saves download progress so a restart can resume from it.
    pub fn set_progress(&self, id: i64, bytes_done: u64, total_bytes: Option<u64>) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE queue SET bytes_done = ?2, total_bytes = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, bytes_done, total_bytes, unix_now()],
        )?;
        Ok(n > 0)
    }

    /// Counts one more download attempt; returns the new count.
    pub fn increment_attempts(&self, id: i64) -> Result<Option<u32>> {
        let attempts = self
            .conn
            .query_row(
                "UPDATE queue SET attempts = attempts + 1, updated_at = ?2
                 WHERE id = ?1 RETURNING attempts",
                params![id, unix_now()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(attempts)
    }

    /// Run at startup: items that were `Downloading` when the app stopped go
    /// back to `Queued`. Returns how many were reset.
    pub fn recover_interrupted(&self) -> Result<usize> {
        let n = self.conn.execute(
            "UPDATE queue SET status = ?1, updated_at = ?3 WHERE status = ?2",
            params![
                DownloadStatus::Queued.as_str(),
                DownloadStatus::Downloading.as_str(),
                unix_now()
            ],
        )?;
        Ok(n)
    }

    /// Removes one item from the queue.
    pub fn remove_from_queue(&self, id: i64) -> Result<bool> {
        let n = self
            .conn
            .execute("DELETE FROM queue WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    /// Removes every `Completed` item. Returns how many were removed.
    pub fn clear_completed(&self) -> Result<usize> {
        let n = self.conn.execute(
            "DELETE FROM queue WHERE status = ?1",
            params![DownloadStatus::Completed.as_str()],
        )?;
        Ok(n)
    }
}

const QUEUE_SELECT: &str = "SELECT id, post_json, target_path, query, status, bytes_done,
                                   total_bytes, attempts, last_error
                            FROM queue";

/// Reads one queue row. The outer `Result` is SQLite's; the inner one covers
/// decoding the stored JSON and status text.
fn queue_from_row(row: &Row<'_>) -> rusqlite::Result<Result<QueueItem>> {
    let id: i64 = row.get(0)?;
    let post_json: String = row.get(1)?;
    let target_path: String = row.get(2)?;
    let query: Option<String> = row.get(3)?;
    let status: String = row.get(4)?;
    let bytes_done: u64 = row.get(5)?;
    let total_bytes: Option<u64> = row.get(6)?;
    let attempts: u32 = row.get(7)?;
    let last_error: Option<String> = row.get(8)?;

    Ok((|| {
        Ok(QueueItem {
            id,
            post: serde_json::from_str(&post_json)?,
            target_path: PathBuf::from(target_path),
            query,
            status: status.parse()?,
            bytes_done,
            total_bytes,
            attempts,
            last_error,
        })
    })())
}

fn local_from_row(row: &Row<'_>) -> rusqlite::Result<LocalFile> {
    let path: String = row.get(0)?;
    Ok(LocalFile {
        path: PathBuf::from(path),
        md5: row.get(1)?,
        file_size: row.get(2)?,
        modified: row.get(3)?,
    })
}

fn downloaded_from_row(row: &Row<'_>) -> rusqlite::Result<DownloadedRecord> {
    let site: String = row.get(0)?;
    let path: String = row.get(3)?;
    Ok(DownloadedRecord {
        site: site.parse().map_err(|e: Error| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })?,
        post_id: row.get(1)?,
        md5: row.get(2)?,
        path: PathBuf::from(path),
        file_size: row.get(4)?,
        downloaded_at: row.get(5)?,
    })
}

/// Paths are stored as UTF-8 text. Rendered templates are always UTF-8;
/// a non-UTF-8 base folder is rejected instead of being stored lossily.
fn path_to_db(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| Error::InvalidConfig(format!("path is not valid UTF-8: {}", path.display())))
}

/// Seconds since the Unix epoch; 0 if the clock is before 1970.
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::models::Rating;

    fn post(site: Site, id: u64, md5: &str) -> Post {
        Post {
            id,
            md5: md5.into(),
            file_url: format!("https://example.com/{id}.png"),
            preview_url: Some(format!("https://example.com/{id}_thumb.jpg")),
            file_ext: "png".into(),
            rating: Rating::General,
            tags: vec!["tag_a".into()],
            artist_tags: vec![],
            character_tags: vec![],
            copyright_tags: vec![],
            width: 10,
            height: 10,
            file_size: Some(100),
            source_site: site,
            source: None,
        }
    }

    fn record(site: Site, id: u64, md5: &str) -> DownloadedRecord {
        DownloadedRecord {
            site,
            post_id: id,
            md5: md5.into(),
            path: PathBuf::from(format!("/dl/{id}.png")),
            file_size: 100,
            downloaded_at: 1_700_000_000,
        }
    }

    #[test]
    fn open_creates_file_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/db.sqlite3");
        {
            let db = Database::open(&path).unwrap();
            db.enqueue(&post(Site::Danbooru, 1, "aa"), Path::new("/dl/1.png"), None)
                .unwrap();
        }
        let db = Database::open(&path).unwrap();
        assert_eq!(db.load_queue().unwrap().len(), 1);
    }

    #[test]
    fn rejects_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite3");
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", 99).unwrap();
        }
        assert!(Database::open(&path).is_err());
    }

    #[test]
    fn dedup_by_id_or_md5() {
        let db = Database::open_in_memory().unwrap();
        db.record_download(&record(Site::Danbooru, 1, "ABCDEF"))
            .unwrap();

        // Same site and ID.
        let hit = db.find_downloaded(Site::Danbooru, 1, "").unwrap().unwrap();
        assert_eq!(hit.md5, "abcdef");
        // Same file on another site, matched by MD5 in any case.
        let hit = db
            .find_downloaded(Site::Gelbooru, 77, "AbCdEf")
            .unwrap()
            .unwrap();
        assert_eq!(hit.post_id, 1);
        // Same ID on a different site is a different post.
        assert!(db.find_downloaded(Site::Gelbooru, 1, "").unwrap().is_none());
        // Empty MD5 never matches empty MD5.
        db.record_download(&record(Site::Rule34, 5, "")).unwrap();
        assert!(
            db.find_downloaded(Site::Safebooru, 9, "")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn dedup_prefers_exact_post_match() {
        let db = Database::open_in_memory().unwrap();
        db.record_download(&record(Site::Gelbooru, 2, "same"))
            .unwrap();
        db.record_download(&record(Site::Danbooru, 1, "other"))
            .unwrap();
        let hit = db
            .find_downloaded(Site::Danbooru, 1, "same")
            .unwrap()
            .unwrap();
        assert_eq!((hit.site, hit.post_id), (Site::Danbooru, 1));
    }

    #[test]
    fn record_download_upserts_and_forget_removes() {
        let db = Database::open_in_memory().unwrap();
        db.record_download(&record(Site::Danbooru, 1, "aa"))
            .unwrap();
        let mut newer = record(Site::Danbooru, 1, "bb");
        newer.path = PathBuf::from("/dl/new.png");
        db.record_download(&newer).unwrap();

        let hit = db.find_downloaded(Site::Danbooru, 1, "").unwrap().unwrap();
        assert_eq!(hit, newer);
        assert!(db.forget_download(Site::Danbooru, 1).unwrap());
        assert!(!db.forget_download(Site::Danbooru, 1).unwrap());
        assert!(
            db.find_downloaded(Site::Danbooru, 1, "bb")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn enqueue_ignores_duplicates_and_round_trips_post() {
        let db = Database::open_in_memory().unwrap();
        let p = post(Site::Danbooru, 1, "aa");
        let id = db
            .enqueue(&p, Path::new("/dl/1.png"), Some("blue_sky"))
            .unwrap()
            .unwrap();
        assert!(
            db.enqueue(&p, Path::new("/dl/other.png"), None)
                .unwrap()
                .is_none()
        );

        let item = db.queue_item(id).unwrap().unwrap();
        assert_eq!(item.post, p);
        assert_eq!(item.target_path, PathBuf::from("/dl/1.png"));
        assert_eq!(item.query.as_deref(), Some("blue_sky"));
        assert_eq!(item.status, DownloadStatus::Queued);
        assert_eq!(
            (item.bytes_done, item.total_bytes, item.attempts),
            (0, None, 0)
        );
        assert!(db.queue_item(id + 100).unwrap().is_none());
    }

    #[test]
    fn status_progress_and_attempts_update() {
        let db = Database::open_in_memory().unwrap();
        let id = db
            .enqueue(&post(Site::Gelbooru, 3, "cc"), Path::new("/dl/3.png"), None)
            .unwrap()
            .unwrap();

        assert!(
            db.set_status(id, DownloadStatus::Failed, Some("HTTP 503"))
                .unwrap()
        );
        assert!(db.set_progress(id, 512, Some(1024)).unwrap());
        assert_eq!(db.increment_attempts(id).unwrap(), Some(1));
        assert_eq!(db.increment_attempts(id).unwrap(), Some(2));
        assert_eq!(db.increment_attempts(999).unwrap(), None);

        let item = db.queue_item(id).unwrap().unwrap();
        assert_eq!(item.status, DownloadStatus::Failed);
        assert_eq!(item.last_error.as_deref(), Some("HTTP 503"));
        assert_eq!(
            (item.bytes_done, item.total_bytes, item.attempts),
            (512, Some(1024), 2)
        );

        assert!(db.set_status(id, DownloadStatus::Queued, None).unwrap());
        assert!(db.queue_item(id).unwrap().unwrap().last_error.is_none());
        assert!(!db.set_status(999, DownloadStatus::Queued, None).unwrap());
    }

    #[test]
    fn interrupted_downloads_are_requeued() {
        let db = Database::open_in_memory().unwrap();
        let a = db
            .enqueue(&post(Site::Danbooru, 1, "a"), Path::new("/dl/1"), None)
            .unwrap()
            .unwrap();
        let b = db
            .enqueue(&post(Site::Danbooru, 2, "b"), Path::new("/dl/2"), None)
            .unwrap()
            .unwrap();
        db.set_status(a, DownloadStatus::Downloading, None).unwrap();
        db.set_status(b, DownloadStatus::Paused, None).unwrap();

        assert_eq!(db.recover_interrupted().unwrap(), 1);
        assert_eq!(
            db.queue_item(a).unwrap().unwrap().status,
            DownloadStatus::Queued
        );
        assert_eq!(
            db.queue_item(b).unwrap().unwrap().status,
            DownloadStatus::Paused
        );
    }

    #[test]
    fn filter_clear_and_remove() {
        let db = Database::open_in_memory().unwrap();
        let ids: Vec<i64> = (1..=3)
            .map(|i| {
                db.enqueue(&post(Site::Safebooru, i, ""), Path::new("/dl/x"), None)
                    .unwrap()
                    .unwrap()
            })
            .collect();
        db.set_status(ids[0], DownloadStatus::Completed, None)
            .unwrap();
        db.set_status(ids[1], DownloadStatus::Completed, None)
            .unwrap();

        assert_eq!(
            db.queue_by_status(DownloadStatus::Completed).unwrap().len(),
            2
        );
        assert_eq!(db.clear_completed().unwrap(), 2);
        let left = db.load_queue().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, ids[2]);

        assert!(db.remove_from_queue(ids[2]).unwrap());
        assert!(db.load_queue().unwrap().is_empty());
    }

    #[test]
    fn v1_database_is_migrated_to_v2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite3");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
        }
        let db = Database::open(&path).unwrap();
        let version: i64 = db
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert!(db.local_file_paths().unwrap().is_empty());
    }

    #[test]
    fn local_files_round_trip() {
        let db = Database::open_in_memory().unwrap();
        let file = LocalFile {
            path: PathBuf::from("/dl/a.png"),
            md5: "ABC".into(),
            file_size: 10,
            modified: 1_700_000_000,
        };
        db.upsert_local_file(&file).unwrap();
        let stored = db.local_file(&file.path).unwrap().unwrap();
        assert_eq!(stored.md5, "abc");
        assert_eq!(
            db.find_local_by_md5("Abc").unwrap().unwrap().path,
            file.path
        );
        assert!(db.find_local_by_md5("").unwrap().is_none());

        let changed = LocalFile {
            md5: "def".into(),
            ..file.clone()
        };
        db.upsert_local_file(&changed).unwrap();
        assert!(db.find_local_by_md5("abc").unwrap().is_none());
        assert_eq!(db.local_file_paths().unwrap(), vec![file.path.clone()]);
        assert!(db.remove_local_file(&file.path).unwrap());
        assert!(db.local_file(&file.path).unwrap().is_none());
    }

    #[test]
    fn queued_md5_ignores_failed_and_cancelled() {
        let db = Database::open_in_memory().unwrap();
        let id = db
            .enqueue(&post(Site::Danbooru, 1, "MD5X"), Path::new("/dl/1"), None)
            .unwrap()
            .unwrap();
        assert!(db.is_md5_queued("md5x").unwrap());
        assert!(!db.is_md5_queued("").unwrap());
        db.set_status(id, DownloadStatus::Failed, None).unwrap();
        assert!(!db.is_md5_queued("md5x").unwrap());
    }

    #[test]
    fn bad_stored_status_is_an_error_not_a_panic() {
        let db = Database::open_in_memory().unwrap();
        let id = db
            .enqueue(&post(Site::Danbooru, 1, "a"), Path::new("/dl/1"), None)
            .unwrap()
            .unwrap();
        db.conn
            .execute(
                "UPDATE queue SET status = 'bogus' WHERE id = ?1",
                params![id],
            )
            .unwrap();
        assert!(db.queue_item(id).is_err());
        assert!(db.load_queue().is_err());
    }
}
