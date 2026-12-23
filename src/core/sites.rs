//! The built-in site table: which engine each site runs, its defaults,
//! whether it needs credentials, and how to get them.
//!
//! Users can add more sites of a supported engine in the config
//! (`[[custom_sites]]`); see [`crate::core::config::CustomSite`].

use serde::{Deserialize, Serialize};

use crate::core::models::Site;

/// The software a site runs, which decides how BooruDL talks to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    /// Danbooru 2 JSON API (`/posts.json`).
    Danbooru,
    /// Gelbooru 0.2.5 (gelbooru.com): `dapi`, `autocomplete2`, tag lookup by `names`.
    Gelbooru,
    /// Gelbooru 0.2.0 clones: `dapi` with `fields=tag_info`, `autocomplete.php`.
    Gelbooru02,
    /// Moebooru (`/post.json`), as on yande.re and Konachan.
    Moebooru,
    /// e621's own API (`/posts.json` returning a bare list).
    E621,
    /// rule34video.com: no API; HTML listings and video pages.
    Rule34Video,
}

impl Engine {
    /// Engines a user may pick for a custom site. Page-reading engines are
    /// tied to one site's markup, so they are not offered.
    pub const CUSTOMIZABLE: [Engine; 5] = [
        Engine::Danbooru,
        Engine::Gelbooru,
        Engine::Gelbooru02,
        Engine::Moebooru,
        Engine::E621,
    ];

    pub const fn display_name(self) -> &'static str {
        match self {
            Engine::Danbooru => "Danbooru",
            Engine::Gelbooru => "Gelbooru 0.2.5",
            Engine::Gelbooru02 => "Gelbooru 0.2 (Safebooru, Rule34.xxx and clones)",
            Engine::Moebooru => "Moebooru (yande.re, Konachan)",
            Engine::E621 => "e621",
            Engine::Rule34Video => "rule34video.com pages",
        }
    }

    pub const fn allows_custom_sites(self) -> bool {
        !matches!(self, Engine::Rule34Video)
    }
}

/// What kind of content a site hosts, for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentScope {
    /// Safe-for-work only.
    Sfw,
    /// Both, with ratings.
    Mixed,
    /// Adult content.
    Nsfw,
}

/// Whether a site needs the user's credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Works without an account.
    Open,
    /// Works without an account; credentials add features.
    OptionalLogin,
    /// Refuses API requests without credentials.
    CredentialsRequired,
}

/// A value a site asks for; stored in the matching [`SiteConfig`] field.
///
/// [`SiteConfig`]: crate::core::config::SiteConfig
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialField {
    Username,
    ApiKey,
    UserId,
}

impl CredentialField {
    pub const fn label(self) -> &'static str {
        match self {
            CredentialField::Username => "User name",
            CredentialField::ApiKey => "API key",
            CredentialField::UserId => "User ID",
        }
    }
}

/// How to get a site's credentials, shown in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialHelp {
    /// The fields to fill in, in order.
    pub fields: &'static [CredentialField],
    /// The page where the key is generated.
    pub page_url: &'static str,
    /// Numbered steps.
    pub steps: &'static [&'static str],
    /// What the credentials unlock.
    pub benefit: &'static str,
}

/// One built-in site.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SiteInfo {
    pub site: Site,
    pub name: &'static str,
    pub engine: Engine,
    pub base_url: &'static str,
    pub content: ContentScope,
    pub access: Access,
    /// Default sustained request rate.
    pub requests_per_second: f64,
    /// Default burst size.
    pub burst: u32,
    /// Default simultaneous downloads from the site's file hosts.
    pub max_connections: usize,
    pub credentials: Option<CredentialHelp>,
    /// Limitations worth showing in Settings. Empty if none.
    pub notes: &'static str,
}

const DANBOORU_HELP: CredentialHelp = CredentialHelp {
    fields: &[CredentialField::Username, CredentialField::ApiKey],
    page_url: "https://danbooru.donmai.us/profile",
    steps: &[
        "Log in at danbooru.donmai.us. A free account works.",
        "Open your profile (My Account, or the page above).",
        "Click \"Generate API key\" and confirm with your password.",
        "Copy the key. Enter it here together with your exact user name.",
    ],
    benefit: "Optional. Without it, searches are limited to 2 tags. With it, searches run as your \
              account, so upgraded accounts can combine more tags and see posts limited to them.",
};

const GELBOORU_HELP: CredentialHelp = CredentialHelp {
    fields: &[CredentialField::ApiKey, CredentialField::UserId],
    page_url: "https://gelbooru.com/index.php?page=account&s=options",
    steps: &[
        "Log in at gelbooru.com. A free account works.",
        "Open My Account, then Options (the page above).",
        "Find \"API Access Credentials\". It shows a line like &api_key=…&user_id=….",
        "Copy the api_key value and the user_id value into the two fields here.",
    ],
    benefit: "Required. Gelbooru refuses API requests without a key.",
};

const RULE34_HELP: CredentialHelp = CredentialHelp {
    fields: &[CredentialField::ApiKey, CredentialField::UserId],
    page_url: "https://rule34.xxx/index.php?page=account&s=options",
    steps: &[
        "Log in at rule34.xxx. A free account works.",
        "Open My Account, then Options (the page above).",
        "Under \"API Access Credentials\", generate credentials if none are shown.",
        "Copy the api_key value and the user_id value into the two fields here.",
        "Keep to one key: the site's terms do not allow holding several.",
    ],
    benefit: "Required. Rule34.xxx answers \"Missing authentication\" without a key.",
};

const E621_HELP: CredentialHelp = CredentialHelp {
    fields: &[CredentialField::Username, CredentialField::ApiKey],
    page_url: "https://e621.net/users/home",
    steps: &[
        "Log in at e621.net. A free account works, and it is shared with e926.net.",
        "Open Account, then My profile (the page above).",
        "Click \"Manage API Access\", generate a key and confirm with your password.",
        "Enter your exact user name and the key here.",
    ],
    benefit: "Optional. Requests run as your account, and your user name is added to the \
              User-Agent, as e621 asks of API clients.",
};

const E926_HELP: CredentialHelp = CredentialHelp {
    page_url: "https://e926.net/users/home",
    ..E621_HELP
};

const MOEBOORU_NOTE: &str = "This site's API does not say which tags are artists, characters \
                             or series, so {artist}, {character} and {copyright} use their \
                             fallback names.";

/// Every built-in site, in display order.
pub static BUILT_IN_SITES: [SiteInfo; 13] = [
    SiteInfo {
        site: Site::Danbooru,
        name: "Danbooru",
        engine: Engine::Danbooru,
        base_url: "https://danbooru.donmai.us",
        content: ContentScope::Mixed,
        access: Access::OptionalLogin,
        requests_per_second: 2.0,
        burst: 4,
        max_connections: 2,
        credentials: Some(DANBOORU_HELP),
        notes: "",
    },
    SiteInfo {
        site: Site::Gelbooru,
        name: "Gelbooru",
        engine: Engine::Gelbooru,
        base_url: "https://gelbooru.com",
        content: ContentScope::Mixed,
        access: Access::CredentialsRequired,
        requests_per_second: 2.0,
        burst: 4,
        max_connections: 2,
        credentials: Some(GELBOORU_HELP),
        notes: "",
    },
    SiteInfo {
        site: Site::Rule34,
        name: "Rule34.xxx",
        engine: Engine::Gelbooru02,
        base_url: "https://api.rule34.xxx",
        content: ContentScope::Nsfw,
        access: Access::CredentialsRequired,
        requests_per_second: 2.0,
        burst: 4,
        max_connections: 2,
        credentials: Some(RULE34_HELP),
        notes: "",
    },
    SiteInfo {
        site: Site::Safebooru,
        name: "Safebooru",
        engine: Engine::Gelbooru02,
        base_url: "https://safebooru.org",
        content: ContentScope::Sfw,
        access: Access::Open,
        requests_per_second: 2.0,
        burst: 4,
        max_connections: 2,
        credentials: None,
        notes: "",
    },
    SiteInfo {
        site: Site::Xbooru,
        name: "Xbooru",
        engine: Engine::Gelbooru02,
        base_url: "https://xbooru.com",
        content: ContentScope::Nsfw,
        access: Access::Open,
        requests_per_second: 2.0,
        burst: 4,
        max_connections: 2,
        credentials: None,
        notes: "",
    },
    SiteInfo {
        site: Site::Tbib,
        name: "TBIB",
        engine: Engine::Gelbooru02,
        base_url: "https://tbib.org",
        content: ContentScope::Mixed,
        access: Access::Open,
        requests_per_second: 2.0,
        burst: 4,
        max_connections: 2,
        credentials: None,
        notes: "",
    },
    SiteInfo {
        site: Site::Hypnohub,
        name: "HypnoHub",
        engine: Engine::Gelbooru02,
        base_url: "https://hypnohub.net",
        content: ContentScope::Nsfw,
        access: Access::Open,
        requests_per_second: 2.0,
        burst: 4,
        max_connections: 2,
        credentials: None,
        notes: "",
    },
    SiteInfo {
        site: Site::Yandere,
        name: "yande.re",
        engine: Engine::Moebooru,
        base_url: "https://yande.re",
        content: ContentScope::Mixed,
        access: Access::Open,
        requests_per_second: 1.0,
        burst: 2,
        max_connections: 2,
        credentials: None,
        notes: MOEBOORU_NOTE,
    },
    SiteInfo {
        site: Site::Konachan,
        name: "Konachan.net",
        engine: Engine::Moebooru,
        base_url: "https://konachan.net",
        content: ContentScope::Sfw,
        access: Access::Open,
        requests_per_second: 1.0,
        burst: 2,
        max_connections: 2,
        credentials: None,
        notes: MOEBOORU_NOTE,
    },
    SiteInfo {
        site: Site::Sakugabooru,
        name: "Sakugabooru",
        engine: Engine::Moebooru,
        base_url: "https://www.sakugabooru.com",
        content: ContentScope::Sfw,
        access: Access::Open,
        requests_per_second: 1.0,
        burst: 2,
        max_connections: 2,
        credentials: None,
        notes: MOEBOORU_NOTE,
    },
    SiteInfo {
        site: Site::E621,
        name: "e621",
        engine: Engine::E621,
        base_url: "https://e621.net",
        content: ContentScope::Mixed,
        access: Access::OptionalLogin,
        // e621 allows 2 requests/s at most and asks for 1/s sustained.
        requests_per_second: 1.0,
        burst: 2,
        max_connections: 2,
        credentials: Some(E621_HELP),
        notes: "",
    },
    SiteInfo {
        site: Site::E926,
        name: "e926",
        engine: Engine::E621,
        base_url: "https://e926.net",
        content: ContentScope::Sfw,
        access: Access::OptionalLogin,
        requests_per_second: 1.0,
        burst: 2,
        max_connections: 2,
        credentials: Some(E926_HELP),
        notes: "",
    },
    SiteInfo {
        site: Site::Rule34Video,
        name: "Rule34Video",
        engine: Engine::Rule34Video,
        base_url: "https://rule34video.com",
        content: ContentScope::Nsfw,
        access: Access::Open,
        requests_per_second: 1.0,
        burst: 2,
        max_connections: 2,
        credentials: None,
        notes: "No API: listings and video pages are read like a browser would. Search one tag, \
                category:<name> or artist:<name> at a time; there is no autocomplete. Download \
                links expire, so they are fetched again right before each download.",
    },
];

/// The table entry for a built-in site.
pub fn built_in(site: Site) -> Option<&'static SiteInfo> {
    BUILT_IN_SITES.iter().find(|info| info.site == site)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_built_in_site_has_one_entry() {
        for site in Site::BUILT_IN {
            let count = BUILT_IN_SITES.iter().filter(|i| i.site == site).count();
            assert_eq!(count, 1, "{site}");
        }
        assert_eq!(BUILT_IN_SITES.len(), Site::BUILT_IN.len());
    }

    #[test]
    fn credentials_match_access() {
        for info in &BUILT_IN_SITES {
            match info.access {
                Access::Open => assert!(info.credentials.is_none(), "{}", info.name),
                Access::OptionalLogin | Access::CredentialsRequired => {
                    let help = info.credentials.expect(info.name);
                    assert!(!help.fields.is_empty());
                    assert!(!help.steps.is_empty());
                    assert!(help.page_url.starts_with("https://"));
                }
            }
            assert!(info.base_url.starts_with("https://"));
            assert!(!info.base_url.ends_with('/'));
            assert!(info.requests_per_second > 0.0 && info.requests_per_second <= 2.0);
        }
    }
}
