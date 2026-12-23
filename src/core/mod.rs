//! GUI-independent library code.

pub mod batch;
pub mod config;
pub mod downloader;
pub mod error;
pub mod filter;
pub mod http;
pub mod models;
pub mod providers;
pub mod ratelimit;
pub mod sites;
pub mod storage;

pub use error::{Error, Result};
