//! On-disk state: the SQLite database, path templates and filename sanitizing.

pub mod db;
pub mod sanitize;
pub mod template;

pub use db::{Database, DownloadedRecord, LocalFile, QueueItem};
pub use template::{DEFAULT_TEMPLATE, PathTemplate};
