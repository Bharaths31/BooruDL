//! Library scan: MD5s of the files already in the download folder, so a
//! post whose file is on disk is not downloaded again, even if this app
//! did not download it.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use tokio_util::sync::CancellationToken;

use crate::core::downloader::files::md5_file;
use crate::core::downloader::lock;
use crate::core::error::Result;
use crate::core::storage::{Database, LocalFile};

/// Extensions that are never media: partial downloads, temporary files and
/// sidecars.
const SKIPPED_EXTENSIONS: [&str; 4] = ["part", "tmp", "txt", "json"];

/// Files counted between progress callbacks.
const PROGRESS_EVERY: usize = 50;

/// What a scan did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub files_seen: usize,
    /// New or changed files that were hashed.
    pub hashed: usize,
    /// Files with the same size and modification time as last scan.
    pub unchanged: usize,
    /// Records dropped because their file is gone.
    pub removed: usize,
    /// Files or folders that could not be read, with the reason.
    pub errors: Vec<(PathBuf, String)>,
    /// The scan stopped early; nothing was removed.
    pub cancelled: bool,
}

/// Walks `root` (symbolic links are not followed) and records the MD5 of
/// every media file in `local_files`. Blocking; run it on a blocking thread.
pub fn scan_library(
    db: &Mutex<Database>,
    root: &Path,
    cancel: &CancellationToken,
    mut on_progress: impl FnMut(usize),
) -> Result<ScanReport> {
    let mut report = ScanReport::default();
    let mut seen = HashSet::new();
    let mut folders = vec![root.to_path_buf()];
    if !root.is_dir() {
        return Ok(report);
    }

    while let Some(folder) = folders.pop() {
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) => {
                report.errors.push((folder, e.to_string()));
                continue;
            }
        };
        for entry in entries {
            if cancel.is_cancelled() {
                report.cancelled = true;
                return Ok(report);
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    report.errors.push((folder.clone(), e.to_string()));
                    continue;
                }
            };
            let path = entry.path();
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(e) => {
                    report.errors.push((path, e.to_string()));
                    continue;
                }
            };
            if kind.is_dir() {
                folders.push(path);
                continue;
            }
            if !kind.is_file() || is_skipped(&path) {
                continue;
            }
            if path.to_str().is_none() {
                report
                    .errors
                    .push((path, "file name is not valid UTF-8".into()));
                continue;
            }

            report.files_seen += 1;
            if report.files_seen % PROGRESS_EVERY == 0 {
                on_progress(report.files_seen);
            }
            seen.insert(path.clone());

            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(e) => {
                    report.errors.push((path, e.to_string()));
                    continue;
                }
            };
            let file_size = meta.len();
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_secs()).ok())
                .unwrap_or(0);

            let known = lock(db).local_file(&path)?;
            if known.is_some_and(|k| k.file_size == file_size && k.modified == modified) {
                report.unchanged += 1;
                continue;
            }
            match md5_file(&path) {
                Ok(md5) => {
                    lock(db).upsert_local_file(&LocalFile {
                        path,
                        md5,
                        file_size,
                        modified,
                    })?;
                    report.hashed += 1;
                }
                Err(e) => report.errors.push((path, e.to_string())),
            }
        }
    }

    let known = lock(db).local_file_paths()?;
    for path in known {
        if path.starts_with(root) && !seen.contains(&path) && !path.exists() {
            lock(db).remove_local_file(&path)?;
            report.removed += 1;
        }
    }
    on_progress(report.files_seen);
    Ok(report)
}

fn is_skipped(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            SKIPPED_EXTENSIONS
                .iter()
                .any(|s| s.eq_ignore_ascii_case(ext))
        })
}
