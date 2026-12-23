//! Crate-wide error type.

use std::path::PathBuf;

use crate::core::models::Site;

/// Every fallible operation in `core` returns this error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("I/O error on {path}: {source}")]
    IoPath {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("could not parse config: {0}")]
    ConfigParse(#[from] toml::de::Error),

    #[error("could not serialize config: {0}")]
    ConfigSerialize(#[from] toml::ser::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("{site} returned HTTP {status}: {message}")]
    Api {
        site: Site,
        status: u16,
        message: String,
    },

    #[error("could not read {site} response: {message}")]
    Parse { site: Site, message: String },

    #[error("{site} cannot run this search: {message}")]
    UnsupportedQuery { site: Site, message: String },

    #[error("MD5 mismatch: expected {expected}, got {actual}")]
    Integrity { expected: String, actual: String },

    #[error("download failed: {0}")]
    Download(String),

    #[error("background task failed: {0}")]
    Task(String),

    #[error("invalid config: {0}")]
    InvalidConfig(String),

    #[error("invalid path template: {0}")]
    Template(String),

    #[error("could not determine the user's home directory")]
    NoHomeDir,

    #[error("unknown value `{value}` for {kind}")]
    UnknownValue { kind: &'static str, value: String },
}

impl Error {
    /// Wraps an I/O error together with the path it happened on.
    pub fn io_path(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::IoPath {
            path: path.into(),
            source,
        }
    }
}

/// Shorthand for `Result<T, core::Error>`.
pub type Result<T> = std::result::Result<T, Error>;
