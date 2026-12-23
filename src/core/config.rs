//! User configuration, stored as TOML in `~/.config/booru-dl/config.toml`.
//!
//! The file can hold API keys, so it is always written with mode `0600`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use directories::{BaseDirs, ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};

use crate::core::error::{Error, Result};
use crate::core::models::{DuplicatePolicy, Rating, SidecarFormat, Site};
use crate::core::sites::{self, Access, CredentialField, Engine};
use crate::core::storage::template::{DEFAULT_TEMPLATE, PathTemplate};

/// Lowest and highest allowed global download concurrency.
pub const CONCURRENCY_RANGE: std::ops::RangeInclusive<usize> = 1..=16;

/// Highest allowed request rate for one site, in requests per second.
pub const MAX_REQUESTS_PER_SECOND: f64 = 20.0;

const APP_NAME: &str = "booru-dl";
const CONFIG_FILE: &str = "config.toml";
const DB_FILE: &str = "booru-dl.sqlite3";
const CONFIG_MODE: u32 = 0o600;

/// Where the app keeps its config file and database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_file: PathBuf,
    pub database_file: PathBuf,
}

impl AppPaths {
    /// XDG locations: `~/.config/booru-dl/` and `~/.local/share/booru-dl/`.
    pub fn discover() -> Result<Self> {
        let dirs = ProjectDirs::from("", "", APP_NAME).ok_or(Error::NoHomeDir)?;
        Ok(Self {
            config_file: dirs.config_dir().join(CONFIG_FILE),
            database_file: dirs.data_dir().join(DB_FILE),
        })
    }
}

/// Which ratings are shown and queued. Safe Mode overrides this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RatingFilter {
    pub general: bool,
    pub sensitive: bool,
    pub questionable: bool,
    pub explicit: bool,
}

impl Default for RatingFilter {
    fn default() -> Self {
        Self {
            general: true,
            sensitive: true,
            questionable: false,
            explicit: false,
        }
    }
}

impl RatingFilter {
    /// True if posts with `rating` pass this filter.
    pub const fn is_enabled(&self, rating: Rating) -> bool {
        match rating {
            Rating::General => self.general,
            Rating::Sensitive => self.sensitive,
            Rating::Questionable => self.questionable,
            Rating::Explicit => self.explicit,
        }
    }

    /// Turns one rating on or off.
    pub fn set(&mut self, rating: Rating, enabled: bool) {
        match rating {
            Rating::General => self.general = enabled,
            Rating::Sensitive => self.sensitive = enabled,
            Rating::Questionable => self.questionable = enabled,
            Rating::Explicit => self.explicit = enabled,
        }
    }
}

/// Per-site settings. Every value is optional; unset limits use the
/// site's own defaults from [`crate::core::sites`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteConfig {
    /// Off hides the site from searches.
    pub enabled: bool,
    /// Overrides the site's default API base URL.
    pub base_url: Option<String>,
    /// Account name (Danbooru, e621).
    pub username: Option<String>,
    /// API key (Danbooru, Gelbooru, Rule34.xxx, e621).
    pub api_key: Option<String>,
    /// Numeric account ID that goes with a Gelbooru-family API key.
    pub user_id: Option<String>,
    /// Sustained request rate for the token bucket.
    pub requests_per_second: Option<f64>,
    /// Requests allowed in a burst before the rate applies.
    pub burst: Option<u32>,
    /// Most simultaneous downloads from this site's file hosts.
    pub max_concurrent_downloads: Option<usize>,
    /// Tags excluded on this site only, on top of the global blacklist.
    pub blacklist: Vec<String>,
}

impl Default for SiteConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            base_url: None,
            username: None,
            api_key: None,
            user_id: None,
            requests_per_second: None,
            burst: None,
            max_concurrent_downloads: None,
            blacklist: Vec::new(),
        }
    }
}

/// A site the user added, running one of the supported engines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomSite {
    /// Lowercase ID used in paths and the database, e.g. `aibooru`.
    pub id: String,
    /// Name shown in the UI.
    pub name: String,
    pub engine: Engine,
    /// Root URL, e.g. `https://aibooru.online`.
    pub base_url: String,
}

/// The user's credentials for one site, blank values removed.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Credentials {
    pub username: Option<String>,
    pub api_key: Option<String>,
    pub user_id: Option<String>,
}

impl std::fmt::Debug for Credentials {
    // Hand-written so keys never land in logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .field("api_key", &self.api_key.as_ref().map(|_| "<set>"))
            .field("user_id", &self.user_id)
            .finish()
    }
}

/// Whether a site can be used right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteStatus {
    Ready,
    /// Turned off in Settings.
    Disabled,
    /// The site refuses requests without credentials, and some are missing.
    NeedsCredentials,
    /// A custom site ID that no `[[custom_sites]]` entry defines.
    Unknown,
}

/// Defaults for sites with no table entry (custom sites).
const CUSTOM_REQUESTS_PER_SECOND: f64 = 1.0;
const CUSTOM_BURST: u32 = 2;
const CUSTOM_CONNECTIONS: usize = 2;

/// All user settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Root folder for downloads; the `{base_dir}` template token.
    pub base_dir: PathBuf,
    pub path_template: String,
    /// Global download concurrency, within [`CONCURRENCY_RANGE`].
    pub concurrency: usize,
    pub duplicate_policy: DuplicatePolicy,
    pub sidecar_format: SidecarFormat,
    pub ratings: RatingFilter,
    /// When on, only General and Sensitive posts are shown or queued.
    pub safe_mode: bool,
    pub blur_nsfw_thumbnails: bool,
    /// Tags excluded on every site.
    pub blacklist: Vec<String>,
    /// Optional `http://`, `https://`, `socks5://` or `socks5h://` proxy URL.
    pub proxy: Option<String>,
    pub user_agent: String,
    /// Per-site settings, keyed by site ID (`[sites.danbooru]`).
    pub sites: BTreeMap<Site, SiteConfig>,
    /// Sites added by the user (`[[custom_sites]]`).
    pub custom_sites: Vec<CustomSite>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            base_dir: default_base_dir(),
            path_template: DEFAULT_TEMPLATE.to_owned(),
            concurrency: 4,
            duplicate_policy: DuplicatePolicy::default(),
            sidecar_format: SidecarFormat::default(),
            ratings: RatingFilter::default(),
            safe_mode: true,
            blur_nsfw_thumbnails: true,
            blacklist: Vec::new(),
            proxy: None,
            user_agent: format!("{APP_NAME}/{}", env!("CARGO_PKG_VERSION")),
            sites: BTreeMap::new(),
            custom_sites: Vec::new(),
        }
    }
}

impl Config {
    /// Reads and validates the config at `path`.
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).map_err(|e| Error::io_path(path, e))?;
        let config: Config = toml::from_str(&text)?;
        config.validate()?;
        Ok(config)
    }

    /// Like [`Config::load`], but returns defaults when the file does not exist.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        match fs::metadata(path) {
            Ok(_) => Self::load(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(Error::io_path(path, e)),
        }
    }

    /// Validates, then writes atomically with mode `0600`.
    ///
    /// The data goes to a temporary file in the same folder, is synced,
    /// and then renamed over `path`, so a crash never leaves a partial file.
    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let text = toml::to_string_pretty(self)?;

        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(dir).map_err(|e| Error::io_path(dir, e))?;

        let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
        tmp_name.push(".tmp");
        let tmp = dir.join(tmp_name);

        let write = || -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(CONFIG_MODE)
                .open(&tmp)?;
            // `mode` only applies when the file is created; enforce it anyway.
            file.set_permissions(fs::Permissions::from_mode(CONFIG_MODE))?;
            file.write_all(text.as_bytes())?;
            file.sync_all()
        };
        if let Err(e) = write() {
            // Best effort: the temporary file is useless after a failed write.
            let _ = fs::remove_file(&tmp);
            return Err(Error::io_path(&tmp, e));
        }
        fs::rename(&tmp, path).map_err(|e| Error::io_path(path, e))?;
        Ok(())
    }

    /// Checks every value the rest of the app relies on.
    pub fn validate(&self) -> Result<()> {
        if !CONCURRENCY_RANGE.contains(&self.concurrency) {
            return Err(Error::InvalidConfig(format!(
                "concurrency must be between {} and {}, got {}",
                CONCURRENCY_RANGE.start(),
                CONCURRENCY_RANGE.end(),
                self.concurrency
            )));
        }
        if self.user_agent.trim().is_empty() {
            return Err(Error::InvalidConfig("user_agent must not be empty".into()));
        }
        if let Some(proxy) = &self.proxy {
            const SCHEMES: [&str; 4] = ["http://", "https://", "socks5://", "socks5h://"];
            if !SCHEMES.iter().any(|s| proxy.starts_with(s)) {
                return Err(Error::InvalidConfig(format!(
                    "proxy must start with one of {SCHEMES:?}, got `{proxy}`"
                )));
            }
        }
        PathTemplate::parse(&self.path_template)?;

        self.validate_sites()
    }

    fn validate_sites(&self) -> Result<()> {
        let mut ids = std::collections::HashSet::new();
        for custom in &self.custom_sites {
            let site = Site::custom(&custom.id).map_err(|_| {
                Error::InvalidConfig(format!(
                    "custom site ID `{}` must be 1-32 characters of a-z, 0-9, - or _, \
                     start with a letter, and differ from the built-in sites",
                    custom.id
                ))
            })?;
            if !ids.insert(site) {
                return Err(Error::InvalidConfig(format!(
                    "custom site `{site}` is defined twice"
                )));
            }
            if !custom.engine.allows_custom_sites() {
                return Err(Error::InvalidConfig(format!(
                    "custom site `{site}`: engine `{}` cannot be used for custom sites",
                    custom.engine.display_name()
                )));
            }
            check_url(&format!("custom site `{site}`"), &custom.base_url)?;
        }

        for (site, sc) in &self.sites {
            if site.is_custom() && !ids.contains(site) {
                return Err(Error::InvalidConfig(format!(
                    "[sites.{site}] has no matching [[custom_sites]] entry"
                )));
            }
            if let Some(url) = &sc.base_url {
                check_url(&format!("{site}: base_url"), url)?;
            }
            if let Some(rate) = sc.requests_per_second
                && !(rate > 0.0 && rate <= MAX_REQUESTS_PER_SECOND)
            {
                return Err(Error::InvalidConfig(format!(
                    "{site}: requests_per_second must be above 0 and at most \
                     {MAX_REQUESTS_PER_SECOND}, got {rate}"
                )));
            }
            if sc.burst == Some(0) {
                return Err(Error::InvalidConfig(format!(
                    "{site}: burst must be at least 1"
                )));
            }
            if let Some(n) = sc.max_concurrent_downloads
                && !CONCURRENCY_RANGE.contains(&n)
            {
                return Err(Error::InvalidConfig(format!(
                    "{site}: max_concurrent_downloads must be between {} and {}, got {n}",
                    CONCURRENCY_RANGE.start(),
                    CONCURRENCY_RANGE.end()
                )));
            }
        }
        Ok(())
    }

    // ----- sites ----------------------------------------------------------

    /// Built-in sites, then the user's custom sites.
    pub fn all_sites(&self) -> Vec<Site> {
        let custom = self
            .custom_sites
            .iter()
            .filter_map(|c| Site::custom(&c.id).ok());
        Site::BUILT_IN.into_iter().chain(custom).collect()
    }

    fn custom_site(&self, site: Site) -> Option<&CustomSite> {
        match site {
            Site::Custom(id) => self
                .custom_sites
                .iter()
                .find(|c| c.id.trim() == id.as_str()),
            _ => None,
        }
    }

    /// The user's settings for `site`, or defaults.
    pub fn site(&self, site: Site) -> SiteConfig {
        self.sites.get(&site).cloned().unwrap_or_default()
    }

    /// Mutable settings for `site`, created on first use.
    pub fn site_mut(&mut self, site: Site) -> &mut SiteConfig {
        self.sites.entry(site).or_default()
    }

    /// The engine `site` runs, or `None` for an undefined custom site.
    pub fn engine(&self, site: Site) -> Option<Engine> {
        sites::built_in(site)
            .map(|info| info.engine)
            .or_else(|| self.custom_site(site).map(|c| c.engine))
    }

    /// Name for the UI.
    pub fn display_name(&self, site: Site) -> String {
        sites::built_in(site)
            .map(|info| info.name.to_owned())
            .or_else(|| self.custom_site(site).map(|c| c.name.clone()))
            .unwrap_or_else(|| site.as_str().to_owned())
    }

    /// The API root: the user's override, else the site's default. No
    /// trailing slash.
    pub fn base_url(&self, site: Site) -> Option<String> {
        let configured = self.sites.get(&site).and_then(|sc| sc.base_url.clone());
        configured
            .or_else(|| sites::built_in(site).map(|i| i.base_url.to_owned()))
            .or_else(|| self.custom_site(site).map(|c| c.base_url.clone()))
            .map(|url| url.trim().trim_end_matches('/').to_owned())
            .filter(|url| !url.is_empty())
    }

    pub fn requests_per_second(&self, site: Site) -> f64 {
        self.sites
            .get(&site)
            .and_then(|sc| sc.requests_per_second)
            .or_else(|| sites::built_in(site).map(|i| i.requests_per_second))
            .unwrap_or(CUSTOM_REQUESTS_PER_SECOND)
    }

    pub fn burst(&self, site: Site) -> u32 {
        self.sites
            .get(&site)
            .and_then(|sc| sc.burst)
            .or_else(|| sites::built_in(site).map(|i| i.burst))
            .unwrap_or(CUSTOM_BURST)
    }

    pub fn max_connections(&self, site: Site) -> usize {
        self.sites
            .get(&site)
            .and_then(|sc| sc.max_concurrent_downloads)
            .or_else(|| sites::built_in(site).map(|i| i.max_connections))
            .unwrap_or(CUSTOM_CONNECTIONS)
    }

    /// The user's credentials for `site`, with blank values removed.
    pub fn credentials(&self, site: Site) -> Credentials {
        let sc = self.sites.get(&site);
        let value = |pick: fn(&SiteConfig) -> &Option<String>| {
            sc.and_then(|sc| pick(sc).as_deref())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        Credentials {
            username: value(|sc| &sc.username),
            api_key: value(|sc| &sc.api_key),
            user_id: value(|sc| &sc.user_id),
        }
    }

    /// Whether `site` can be searched with the current settings.
    pub fn site_status(&self, site: Site) -> SiteStatus {
        if self.engine(site).is_none() {
            return SiteStatus::Unknown;
        }
        if !self.site(site).enabled {
            return SiteStatus::Disabled;
        }
        let required =
            sites::built_in(site).is_some_and(|info| info.access == Access::CredentialsRequired);
        if required {
            let creds = self.credentials(site);
            let help_fields = sites::built_in(site)
                .and_then(|info| info.credentials)
                .map_or(&[][..], |help| help.fields);
            let missing = help_fields.iter().any(|field| match field {
                CredentialField::Username => creds.username.is_none(),
                CredentialField::ApiKey => creds.api_key.is_none(),
                CredentialField::UserId => creds.user_id.is_none(),
            });
            if missing {
                return SiteStatus::NeedsCredentials;
            }
        }
        SiteStatus::Ready
    }

    /// True if posts with `rating` may be shown and queued.
    pub const fn rating_allowed(&self, rating: Rating) -> bool {
        if self.safe_mode && rating.is_nsfw() {
            return false;
        }
        self.ratings.is_enabled(rating)
    }

    /// The parsed path template. [`Config::validate`] guarantees this succeeds
    /// for a loaded config, but a UI edit may have changed the string.
    pub fn template(&self) -> Result<PathTemplate> {
        PathTemplate::parse(&self.path_template)
    }
}

fn check_url(what: &str, url: &str) -> Result<()> {
    let url = url.trim();
    if url.starts_with("https://") || url.starts_with("http://") {
        Ok(())
    } else {
        Err(Error::InvalidConfig(format!(
            "{what} must start with https:// or http://, got `{url}`"
        )))
    }
}

/// `~/Downloads/booru-dl`, falling back to `~/booru-dl`, then `./booru-dl`.
fn default_base_dir() -> PathBuf {
    if let Some(downloads) = UserDirs::new().and_then(|u| u.download_dir().map(Path::to_path_buf)) {
        return downloads.join(APP_NAME);
    }
    if let Some(base) = BaseDirs::new() {
        return base.home_dir().join(APP_NAME);
    }
    PathBuf::from(APP_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        Config::default().validate().unwrap();
    }

    #[test]
    fn save_then_load_round_trips_with_0600() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");

        let mut config = Config {
            concurrency: 8,
            blacklist: vec!["ai_generated".into()],
            ..Config::default()
        };
        config.site_mut(Site::Danbooru).api_key = Some("secret".into());
        config.save(&path).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(Config::load(&path).unwrap(), config);
        assert!(!path.with_file_name("config.toml.tmp").exists());
    }

    #[test]
    fn save_tightens_permissions_of_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        Config::default().save(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn missing_file_gives_defaults_and_partial_file_fills_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(Config::load_or_default(&path).unwrap(), Config::default());

        fs::write(
            &path,
            "concurrency = 2\n[sites.gelbooru]\nuser_id = \"42\"\n",
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(config.concurrency, 2);
        assert_eq!(config.site(Site::Gelbooru).user_id.as_deref(), Some("42"));
        assert_eq!(config.site(Site::Gelbooru).burst, None);
        assert_eq!(config.burst(Site::Gelbooru), 4);
        assert_eq!(config.path_template, DEFAULT_TEMPLATE);
    }

    #[test]
    fn invalid_values_are_rejected() {
        let bad = [
            Config {
                concurrency: 17,
                ..Config::default()
            },
            Config {
                proxy: Some("ftp://example.com".into()),
                ..Config::default()
            },
            Config {
                path_template: "{base_dir}/{nope}".into(),
                ..Config::default()
            },
        ];
        for config in bad {
            assert!(config.validate().is_err(), "{config:?}");
        }

        let mut config = Config::default();
        config.site_mut(Site::Rule34).requests_per_second = Some(0.0);
        assert!(config.validate().is_err());
    }

    #[test]
    fn safe_mode_overrides_rating_toggles() {
        let mut config = Config::default();
        config.ratings.set(Rating::Explicit, true);
        config.safe_mode = true;
        assert!(!config.rating_allowed(Rating::Explicit));
        assert!(config.rating_allowed(Rating::General));

        config.safe_mode = false;
        assert!(config.rating_allowed(Rating::Explicit));
        assert!(!config.rating_allowed(Rating::Questionable));
    }

    #[test]
    fn site_defaults_come_from_the_table_unless_overridden() {
        let mut config = Config::default();
        assert_eq!(config.requests_per_second(Site::E621), 1.0);
        assert_eq!(config.requests_per_second(Site::Danbooru), 2.0);
        assert_eq!(config.max_connections(Site::Safebooru), 2);
        config.site_mut(Site::E621).requests_per_second = Some(0.5);
        assert_eq!(config.requests_per_second(Site::E621), 0.5);
        assert_eq!(
            config.base_url(Site::Rule34).as_deref(),
            Some("https://api.rule34.xxx")
        );
        config.site_mut(Site::Rule34).base_url = Some("https://mirror.test/ ".into());
        assert_eq!(
            config.base_url(Site::Rule34).as_deref(),
            Some("https://mirror.test")
        );
    }

    #[test]
    fn status_reflects_required_credentials_and_enabled_flag() {
        let mut config = Config::default();
        assert_eq!(
            config.site_status(Site::Gelbooru),
            SiteStatus::NeedsCredentials
        );
        assert_eq!(config.site_status(Site::Danbooru), SiteStatus::Ready);
        config.site_mut(Site::Gelbooru).api_key = Some("k".into());
        config.site_mut(Site::Gelbooru).user_id = Some("  ".into());
        assert_eq!(
            config.site_status(Site::Gelbooru),
            SiteStatus::NeedsCredentials
        );
        config.site_mut(Site::Gelbooru).user_id = Some("42".into());
        assert_eq!(config.site_status(Site::Gelbooru), SiteStatus::Ready);
        config.site_mut(Site::Safebooru).enabled = false;
        assert_eq!(config.site_status(Site::Safebooru), SiteStatus::Disabled);
        let undefined = Site::custom("nowhere").unwrap();
        assert_eq!(config.site_status(undefined), SiteStatus::Unknown);

        let creds = config.credentials(Site::Gelbooru);
        assert_eq!(creds.api_key.as_deref(), Some("k"));
        assert!(!format!("{creds:?}").contains("\"k\""));
    }

    #[test]
    fn custom_sites_round_trip_and_validate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            r#"
[[custom_sites]]
id = "aibooru"
name = "AIBooru"
engine = "danbooru"
base_url = "https://aibooru.online/"

[sites.aibooru]
requests_per_second = 0.5
"#,
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        let site = Site::custom("aibooru").unwrap();
        assert!(config.all_sites().contains(&site));
        assert_eq!(config.engine(site), Some(Engine::Danbooru));
        assert_eq!(config.display_name(site), "AIBooru");
        assert_eq!(
            config.base_url(site).as_deref(),
            Some("https://aibooru.online")
        );
        assert_eq!(config.requests_per_second(site), 0.5);
        assert_eq!(config.burst(site), CUSTOM_BURST);
        assert_eq!(config.site_status(site), SiteStatus::Ready);
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);

        let bad = |custom: CustomSite| {
            Config {
                custom_sites: vec![custom],
                ..Config::default()
            }
            .validate()
            .is_err()
        };
        let ok = CustomSite {
            id: "mine".into(),
            name: "Mine".into(),
            engine: Engine::Moebooru,
            base_url: "https://mine.test".into(),
        };
        assert!(!bad(ok.clone()));
        assert!(bad(CustomSite {
            id: "danbooru".into(),
            ..ok.clone()
        }));
        assert!(bad(CustomSite {
            id: "Bad Id".into(),
            ..ok.clone()
        }));
        assert!(bad(CustomSite {
            engine: Engine::Rule34Video,
            ..ok.clone()
        }));
        assert!(bad(CustomSite {
            base_url: "ftp://x".into(),
            ..ok.clone()
        }));

        let orphan = "[sites.ghost]\napi_key = \"x\"\n";
        fs::write(&path, orphan).unwrap();
        assert!(Config::load(&path).is_err());
    }

    #[test]
    fn old_style_site_sections_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[sites.danbooru]\nrequests_per_second = 2.0\nburst = 4\nmax_concurrent_downloads = 2\nblacklist = []\n",
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(config.burst(Site::Danbooru), 4);
    }
}
