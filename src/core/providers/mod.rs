//! Booru site clients behind one async trait.

mod danbooru;
mod e621;
mod gelbooru;
mod moebooru;
mod raw;
mod rule34video;

use std::fmt::Debug;
use std::sync::Arc;

use async_trait::async_trait;

use crate::core::config::Config;
use crate::core::error::{Error, Result};
use crate::core::models::{Post, Site};
use crate::core::ratelimit::RateLimiters;
use crate::core::sites::Engine;

pub use danbooru::DanbooruProvider;
pub use e621::E621Provider;
pub use gelbooru::GelbooruFamilyProvider;
pub use moebooru::MoebooruProvider;
pub use rule34video::Rule34VideoProvider;

/// Which page of results to fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// 1-based page number.
    Number(u32),
    /// Posts with an ID lower than this one. Stable while new posts arrive,
    /// and not limited by the sites' maximum page number.
    BeforeId(u64),
}

/// A tag search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    /// Space-separated tags, in the site's own syntax.
    pub tags: String,
    pub page: Page,
    /// Posts per page; providers clamp it to their maximum.
    pub limit: u32,
}

impl SearchQuery {
    pub const DEFAULT_LIMIT: u32 = 100;

    /// First page of `tags` with the default page size.
    pub fn new(tags: impl Into<String>) -> Self {
        Self {
            tags: tags.into(),
            page: Page::Number(1),
            limit: Self::DEFAULT_LIMIT,
        }
    }

    pub fn with_page(mut self, page: Page) -> Self {
        self.page = page;
        self
    }

    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = limit;
        self
    }

    /// The tags with runs of whitespace collapsed to single spaces.
    pub(crate) fn normalized_tags(&self) -> String {
        self.tags.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// Kind of tag, as the sites categorize them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TagCategory {
    General,
    Artist,
    Copyright,
    Character,
    Meta,
    Unknown,
}

impl TagCategory {
    /// Danbooru and the Gelbooru family share these numeric codes.
    pub const fn from_code(code: i64) -> Self {
        match code {
            0 => TagCategory::General,
            1 => TagCategory::Artist,
            3 => TagCategory::Copyright,
            4 => TagCategory::Character,
            5 => TagCategory::Meta,
            _ => TagCategory::Unknown,
        }
    }

    /// Category words used by Gelbooru and the `tag_info` field.
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "tag" | "general" => TagCategory::General,
            "artist" => TagCategory::Artist,
            "copyright" => TagCategory::Copyright,
            "character" => TagCategory::Character,
            "metadata" | "meta" => TagCategory::Meta,
            _ => TagCategory::Unknown,
        }
    }
}

/// One autocomplete result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagSuggestion {
    pub name: String,
    pub post_count: u64,
    pub category: TagCategory,
}

/// A booru site client. Implementations are cheap to share across tasks.
#[async_trait]
pub trait BooruProvider: Send + Sync + Debug {
    fn site(&self) -> Site;

    /// Most posts one search request may return.
    fn max_limit(&self) -> u32;

    /// One page of posts matching `query`. Posts the API returns without a
    /// file URL (deleted, or restricted to logged-in users) are left out.
    async fn search(&self, query: &SearchQuery) -> Result<Vec<Post>>;

    /// Up to `limit` tags starting with `prefix`, most used first.
    async fn autocomplete_tags(&self, prefix: &str, limit: u32) -> Result<Vec<TagSuggestion>>;

    /// Fills `artist_tags`, `character_tags` and `copyright_tags` for sites
    /// whose post API returns only a flat tag list. Call it before rendering
    /// paths that use those tokens. Sites that already categorize tags do
    /// nothing.
    async fn resolve_tag_categories(&self, _posts: &mut [Post]) -> Result<()> {
        Ok(())
    }

    /// False if the site cannot page by "posts before this ID"; callers
    /// then use page numbers.
    fn supports_id_paging(&self) -> bool {
        true
    }

    /// A fresh download URL for sites whose file links expire. `None` means
    /// `post.file_url` is good as it is. The downloader calls this before
    /// every attempt.
    async fn resolve_file_url(&self, _post: &Post) -> Result<Option<String>> {
        Ok(None)
    }

    /// One post by ID, with tag categories resolved. `url` is the post's
    /// page when known; sites that cannot look posts up by ID need it.
    async fn fetch_post(&self, id: u64, _url: Option<&str>) -> Result<Option<Post>> {
        let query = SearchQuery::new(format!("id:{id}")).with_limit(1);
        let mut posts = self.search(&query).await?;
        posts.retain(|p| p.id == id);
        self.resolve_tag_categories(&mut posts).await?;
        Ok(posts.into_iter().next())
    }
}

/// Builds the provider for `site` from the user's settings.
///
/// Fails for a custom site ID that the config does not define.
pub fn build_provider(
    site: Site,
    config: &Config,
    client: reqwest::Client,
    limiters: &RateLimiters,
) -> Result<Arc<dyn BooruProvider>> {
    let unknown = || Error::InvalidConfig(format!("site `{site}` is not defined"));
    let engine = config.engine(site).ok_or_else(unknown)?;
    let base_url = config.base_url(site).ok_or_else(unknown)?;
    let creds = config.credentials(site);
    let limiter = limiters.get(site);
    let pair = |a: Option<String>, b: Option<String>| a.zip(b);

    Ok(match engine {
        Engine::Danbooru => Arc::new(
            DanbooruProvider::new(client, site, &base_url, pair(creds.username, creds.api_key))
                .with_rate_limiter(limiter),
        ),
        Engine::Gelbooru | Engine::Gelbooru02 => Arc::new(
            GelbooruFamilyProvider::new(
                client,
                site,
                engine,
                &base_url,
                pair(creds.api_key, creds.user_id),
            )
            .with_rate_limiter(limiter),
        ),
        Engine::Moebooru => {
            Arc::new(MoebooruProvider::new(client, site, &base_url).with_rate_limiter(limiter))
        }
        Engine::E621 => Arc::new(
            E621Provider::new(
                client,
                site,
                &base_url,
                pair(creds.username, creds.api_key),
                &config.user_agent,
            )
            .with_rate_limiter(limiter),
        ),
        Engine::Rule34Video => {
            Arc::new(Rule34VideoProvider::new(client, &base_url).with_rate_limiter(limiter))
        }
    })
}

/// Keeps `limit` within `1..=max`.
pub(crate) fn clamp_limit(limit: u32, max: u32) -> u32 {
    limit.clamp(1, max.max(1))
}

/// Lowercases a tag prefix and turns spaces into underscores.
pub(crate) fn normalize_prefix(prefix: &str) -> String {
    prefix
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_normalizes_whitespace() {
        let q = SearchQuery::new("  blue_sky \t 1girl\n");
        assert_eq!(q.normalized_tags(), "blue_sky 1girl");
    }

    #[test]
    fn limits_are_clamped() {
        assert_eq!(clamp_limit(0, 100), 1);
        assert_eq!(clamp_limit(500, 100), 100);
        assert_eq!(clamp_limit(50, 100), 50);
    }

    #[test]
    fn prefix_is_normalized() {
        assert_eq!(normalize_prefix("  Blue Sk "), "blue_sk");
    }

    #[test]
    fn providers_build_for_every_site() {
        let config = Config::default();
        let client = reqwest::Client::new();
        let limiters = RateLimiters::from_config(&config);
        for site in Site::BUILT_IN {
            let provider = build_provider(site, &config, client.clone(), &limiters).unwrap();
            assert_eq!(provider.site(), site);
        }
        let ghost = Site::custom("ghost").unwrap();
        assert!(build_provider(ghost, &config, client.clone(), &limiters).is_err());
    }
}
