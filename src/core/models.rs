//! Normalized data types shared by providers, storage, downloader and UI.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::core::error::Error;

/// A site: one of the built-in sites, or a custom one from the config.
///
/// `Copy` and cheap to compare. Custom site IDs are interned for the life
/// of the process, so [`Site::as_str`] can return `&'static str`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Site {
    Danbooru,
    Gelbooru,
    Rule34,
    Safebooru,
    Xbooru,
    Tbib,
    Hypnohub,
    Yandere,
    Konachan,
    Sakugabooru,
    E621,
    E926,
    Rule34Video,
    Custom(CustomSiteId),
}

/// The ID of a user-defined site, e.g. `aibooru`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CustomSiteId(&'static str);

impl CustomSiteId {
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Longest custom site ID, in bytes.
const MAX_SITE_ID_LEN: usize = 32;

impl Site {
    /// Every built-in site, in display order.
    pub const BUILT_IN: [Site; 13] = [
        Site::Danbooru,
        Site::Gelbooru,
        Site::Rule34,
        Site::Safebooru,
        Site::Xbooru,
        Site::Tbib,
        Site::Hypnohub,
        Site::Yandere,
        Site::Konachan,
        Site::Sakugabooru,
        Site::E621,
        Site::E926,
        Site::Rule34Video,
    ];

    /// Stable identifier, used in the database, config and path templates.
    pub const fn as_str(self) -> &'static str {
        match self {
            Site::Danbooru => "danbooru",
            Site::Gelbooru => "gelbooru",
            Site::Rule34 => "rule34",
            Site::Safebooru => "safebooru",
            Site::Xbooru => "xbooru",
            Site::Tbib => "tbib",
            Site::Hypnohub => "hypnohub",
            Site::Yandere => "yandere",
            Site::Konachan => "konachan",
            Site::Sakugabooru => "sakugabooru",
            Site::E621 => "e621",
            Site::E926 => "e926",
            Site::Rule34Video => "rule34video",
            Site::Custom(id) => id.as_str(),
        }
    }

    /// A custom site with this ID. The ID must be 1–32 characters of
    /// `a-z`, `0-9`, `-` or `_`, start with a letter, and not be a
    /// built-in site's ID.
    pub fn custom(id: &str) -> Result<Site, Error> {
        let id = id.trim();
        let valid = !id.is_empty()
            && id.len() <= MAX_SITE_ID_LEN
            && id.starts_with(|c: char| c.is_ascii_lowercase())
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !valid || Site::BUILT_IN.iter().any(|s| s.as_str() == id) {
            return Err(Error::UnknownValue {
                kind: "custom site ID",
                value: id.to_owned(),
            });
        }
        Ok(Site::Custom(CustomSiteId(intern(id))))
    }

    pub const fn is_custom(self) -> bool {
        matches!(self, Site::Custom(_))
    }
}

/// Keeps one `&'static str` per custom site ID. A handful of IDs per run,
/// so the leaked memory is bounded by the user's config.
fn intern(id: &str) -> &'static str {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock, PoisonError};

    static IDS: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut ids = IDS
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = ids.get(id) {
        return existing;
    }
    let leaked: &'static str = Box::leak(id.to_owned().into_boxed_str());
    ids.insert(leaked);
    leaked
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Site {
    type Err = Error;

    /// A built-in site ID (any case), or else a valid custom site ID.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if let Some(site) = Site::BUILT_IN
            .into_iter()
            .find(|site| site.as_str().eq_ignore_ascii_case(trimmed))
        {
            return Ok(site);
        }
        Site::custom(trimmed).map_err(|_| Error::UnknownValue {
            kind: "site",
            value: s.to_owned(),
        })
    }
}

impl Serialize for Site {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Site {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// Content rating, normalized across sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Rating {
    General,
    Sensitive,
    Questionable,
    Explicit,
}

impl Rating {
    /// Every rating, from safest to most explicit.
    pub const ALL: [Rating; 4] = [
        Rating::General,
        Rating::Sensitive,
        Rating::Questionable,
        Rating::Explicit,
    ];

    /// Stable identifier, used in the database, config and path templates.
    pub const fn as_str(self) -> &'static str {
        match self {
            Rating::General => "general",
            Rating::Sensitive => "sensitive",
            Rating::Questionable => "questionable",
            Rating::Explicit => "explicit",
        }
    }

    /// True for ratings hidden by Safe Mode and blurred in thumbnails.
    pub const fn is_nsfw(self) -> bool {
        matches!(self, Rating::Questionable | Rating::Explicit)
    }
}

impl fmt::Display for Rating {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Rating {
    type Err = Error;

    /// Parses full rating words. `safe` (older Gelbooru-family sites) maps to
    /// `General`. Single-letter codes are site-specific (`s` means "sensitive"
    /// on Danbooru but "safe" on older sites), so providers map those.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "general" | "safe" => Ok(Rating::General),
            "sensitive" => Ok(Rating::Sensitive),
            "questionable" => Ok(Rating::Questionable),
            "explicit" => Ok(Rating::Explicit),
            _ => Err(Error::UnknownValue {
                kind: "rating",
                value: s.to_owned(),
            }),
        }
    }
}

/// A post, normalized from any provider's API response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    pub id: u64,
    /// Lowercase hex MD5 of the original file. May be empty if the site omits it.
    pub md5: String,
    pub file_url: String,
    pub preview_url: Option<String>,
    /// Lowercase extension without the dot, e.g. `png`.
    pub file_ext: String,
    pub rating: Rating,
    /// All tags, general tags included.
    pub tags: Vec<String>,
    pub artist_tags: Vec<String>,
    pub character_tags: Vec<String>,
    pub copyright_tags: Vec<String>,
    pub width: u32,
    pub height: u32,
    /// Size in bytes, when the site reports it.
    pub file_size: Option<u64>,
    pub source_site: Site,
    /// The post's original source link, when the site reports it.
    #[serde(default)]
    pub source: Option<String>,
}

/// State of one item in the download queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl DownloadStatus {
    pub const ALL: [DownloadStatus; 6] = [
        DownloadStatus::Queued,
        DownloadStatus::Downloading,
        DownloadStatus::Paused,
        DownloadStatus::Completed,
        DownloadStatus::Failed,
        DownloadStatus::Cancelled,
    ];

    /// Stable identifier stored in the database.
    pub const fn as_str(self) -> &'static str {
        match self {
            DownloadStatus::Queued => "queued",
            DownloadStatus::Downloading => "downloading",
            DownloadStatus::Paused => "paused",
            DownloadStatus::Completed => "completed",
            DownloadStatus::Failed => "failed",
            DownloadStatus::Cancelled => "cancelled",
        }
    }

    /// True once the item will not change without user action.
    pub const fn is_finished(self) -> bool {
        matches!(
            self,
            DownloadStatus::Completed | DownloadStatus::Failed | DownloadStatus::Cancelled
        )
    }
}

impl fmt::Display for DownloadStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DownloadStatus {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        DownloadStatus::ALL
            .into_iter()
            .find(|status| status.as_str() == s)
            .ok_or_else(|| Error::UnknownValue {
                kind: "download status",
                value: s.to_owned(),
            })
    }
}

/// What to do when a post was already downloaded or its target file exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DuplicatePolicy {
    #[default]
    Skip,
    Overwrite,
    Rename,
}

/// Optional metadata file written next to each download.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidecarFormat {
    #[default]
    None,
    /// Space-separated booru tag list.
    Txt,
    /// The full normalized `Post` as JSON.
    Json,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_round_trips_through_str() {
        for site in Site::BUILT_IN {
            assert_eq!(site.as_str().parse::<Site>().unwrap(), site);
        }
        assert_eq!(" Rule34 ".parse::<Site>().unwrap(), Site::Rule34);
        assert!("".parse::<Site>().is_err());
        assert!("Has Space".parse::<Site>().is_err());
        assert!("9lives".parse::<Site>().is_err());
    }

    #[test]
    fn custom_sites_are_interned_and_validated() {
        let a = Site::custom("aibooru").unwrap();
        let b: Site = "aibooru".parse().unwrap();
        assert_eq!(a, b);
        assert!(a.is_custom());
        assert_eq!(a.as_str(), "aibooru");
        assert!(Site::custom("danbooru").is_err());
        assert!(Site::custom(&"x".repeat(33)).is_err());
        assert!(Site::custom("UPPER").is_err());

        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(json, "\"aibooru\"");
        assert_eq!(serde_json::from_str::<Site>(&json).unwrap(), a);
    }

    #[test]
    fn rating_parses_words_and_safe_alias() {
        assert_eq!("safe".parse::<Rating>().unwrap(), Rating::General);
        assert_eq!("Explicit".parse::<Rating>().unwrap(), Rating::Explicit);
        assert!("s".parse::<Rating>().is_err());
        assert!(Rating::Explicit.is_nsfw());
        assert!(!Rating::Sensitive.is_nsfw());
    }

    #[test]
    fn status_round_trips_through_str() {
        for status in DownloadStatus::ALL {
            assert_eq!(status.as_str().parse::<DownloadStatus>().unwrap(), status);
        }
        assert!("done".parse::<DownloadStatus>().is_err());
    }
}
