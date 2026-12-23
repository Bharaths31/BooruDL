//! Moebooru API (`/post.json`, `/tag.json`), as on yande.re, Konachan and
//! Sakugabooru.
//!
//! Moebooru's post API returns a flat tag list and its tag lookup matches
//! substrings, so tag categories are not resolved for these sites.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;

use crate::core::error::{Error, Result};
use crate::core::http::send_for_text;
use crate::core::models::{Post, Rating, Site};
use crate::core::providers::danbooru::extension_from_url;
use crate::core::providers::{
    BooruProvider, Page, SearchQuery, TagCategory, TagSuggestion, clamp_limit, normalize_prefix,
};
use crate::core::ratelimit::{RetryPolicy, TokenBucket};

/// Moebooru's page-size limit.
const MAX_LIMIT: u32 = 100;

/// Client for a Moebooru site.
#[derive(Debug)]
pub struct MoebooruProvider {
    client: Client,
    site: Site,
    base_url: String,
    limiter: Option<Arc<TokenBucket>>,
    retry: RetryPolicy,
}

impl MoebooruProvider {
    pub fn new(client: Client, site: Site, base_url: &str) -> Self {
        Self {
            client,
            site,
            base_url: base_url.trim_end_matches('/').to_owned(),
            limiter: None,
            retry: RetryPolicy::default(),
        }
    }

    /// Waits on `limiter` before every request.
    pub fn with_rate_limiter(mut self, limiter: Arc<TokenBucket>) -> Self {
        self.limiter = Some(limiter);
        self
    }

    /// Retries transient failures with `policy`.
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = policy;
        self
    }

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String> {
        let request = self
            .client
            .get(format!("{}{path}", self.base_url))
            .query(query);
        send_for_text(self.site, self.limiter.as_deref(), &self.retry, request).await
    }

    fn parse_error(&self, message: String) -> Error {
        Error::Parse {
            site: self.site,
            message,
        }
    }

    fn normalize(&self, raw: RawPost) -> Option<Post> {
        let file_url = raw.file_url.filter(|u| !u.trim().is_empty())?;
        let file_ext = raw
            .file_ext
            .filter(|e| !e.is_empty())
            .or_else(|| extension_from_url(&file_url))
            .unwrap_or_default()
            .to_ascii_lowercase();
        Some(Post {
            id: raw.id,
            md5: raw.md5.unwrap_or_default().to_ascii_lowercase(),
            file_url,
            preview_url: raw.preview_url.filter(|u| !u.is_empty()),
            file_ext,
            rating: rating_from_code(raw.rating.as_deref()),
            tags: raw.tags.split_whitespace().map(str::to_owned).collect(),
            artist_tags: Vec::new(),
            character_tags: Vec::new(),
            copyright_tags: Vec::new(),
            width: raw.width.unwrap_or(0),
            height: raw.height.unwrap_or(0),
            file_size: raw.file_size,
            source_site: self.site,
            source: raw.source.filter(|s| !s.trim().is_empty()),
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawPost {
    id: u64,
    md5: Option<String>,
    file_url: Option<String>,
    preview_url: Option<String>,
    file_ext: Option<String>,
    file_size: Option<u64>,
    rating: Option<String>,
    #[serde(default)]
    tags: String,
    width: Option<u32>,
    height: Option<u32>,
    source: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawTag {
    name: String,
    #[serde(default)]
    count: u64,
    #[serde(rename = "type", default)]
    kind: i64,
}

/// Moebooru ratings: `s` (safe), `q`, `e`. Unknown counts as Explicit.
fn rating_from_code(code: Option<&str>) -> Rating {
    match code.map(str::trim) {
        Some("s") => Rating::General,
        Some("q") => Rating::Questionable,
        _ => Rating::Explicit,
    }
}

/// Moebooru tag types: 0 general, 1 artist, 3 copyright, 4 character,
/// 5 circle, 6 faults.
const fn category(kind: i64) -> TagCategory {
    match kind {
        0 => TagCategory::General,
        1 => TagCategory::Artist,
        3 => TagCategory::Copyright,
        4 => TagCategory::Character,
        6 => TagCategory::Meta,
        _ => TagCategory::Unknown,
    }
}

#[async_trait]
impl BooruProvider for MoebooruProvider {
    fn site(&self) -> Site {
        self.site
    }

    fn max_limit(&self) -> u32 {
        MAX_LIMIT
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<Post>> {
        let mut tags = query.normalized_tags();
        let page = match query.page {
            Page::Number(n) => n.max(1),
            Page::BeforeId(id) => {
                if !tags.is_empty() {
                    tags.push(' ');
                }
                tags.push_str(&format!("id:<{id}"));
                1
            }
        };
        let page = page.to_string();
        let limit = clamp_limit(query.limit, MAX_LIMIT).to_string();
        let body = self
            .get(
                "/post.json",
                &[("tags", &tags), ("page", &page), ("limit", &limit)],
            )
            .await?;
        let posts: Vec<RawPost> =
            serde_json::from_str(&body).map_err(|e| self.parse_error(format!("posts: {e}")))?;
        Ok(posts
            .into_iter()
            .filter_map(|p| self.normalize(p))
            .collect())
    }

    async fn autocomplete_tags(&self, prefix: &str, limit: u32) -> Result<Vec<TagSuggestion>> {
        let prefix = normalize_prefix(prefix);
        if prefix.is_empty() {
            return Ok(Vec::new());
        }
        let pattern = format!("{prefix}*");
        let limit = clamp_limit(limit, MAX_LIMIT).to_string();
        let body = self
            .get(
                "/tag.json",
                &[("name", &pattern), ("order", "count"), ("limit", &limit)],
            )
            .await?;
        let tags: Vec<RawTag> =
            serde_json::from_str(&body).map_err(|e| self.parse_error(format!("tags: {e}")))?;
        Ok(tags
            .into_iter()
            .filter(|t| t.name.starts_with(&prefix))
            .map(|t| TagSuggestion {
                name: t.name,
                post_count: t.count,
                category: category(t.kind),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn provider(server: &MockServer) -> MoebooruProvider {
        MoebooruProvider::new(Client::new(), Site::Yandere, &server.uri())
            .with_retry(RetryPolicy::none())
    }

    #[tokio::test]
    async fn search_parses_and_pages_by_id() {
        // Shape recorded from yande.re/post.json.
        let server = MockServer::start().await;
        Mock::given(path("/post.json"))
            .and(query_param("tags", "dress id:<1274000"))
            .and(query_param("page", "1"))
            .and(query_param("limit", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"id":1273999,"tags":"dress kusaka_shi the_idolm@ster","created_at":1798005650,
                     "md5":"ABCDEF","file_size":2048,"file_ext":"png",
                     "file_url":"https://files.yande.re/image/abcdef/yande.re%201273999.png",
                     "preview_url":"https://assets.yande.re/data/preview/ab/cd/abcdef.jpg",
                     "rating":"s","width":1000,"height":1400,"source":""},
                    {"id":1273998,"tags":"x","md5":"ff","rating":"e"}]"#,
            ))
            .expect(1)
            .mount(&server)
            .await;

        let query = SearchQuery::new("dress")
            .with_page(Page::BeforeId(1_274_000))
            .with_limit(500);
        let posts = provider(&server).search(&query).await.unwrap();
        assert_eq!(posts.len(), 1, "the post without file_url is skipped");
        let p = &posts[0];
        assert_eq!(
            (p.id, p.md5.as_str(), p.file_ext.as_str()),
            (1_273_999, "abcdef", "png")
        );
        assert_eq!(p.rating, Rating::General);
        assert_eq!(p.file_size, Some(2048));
        assert_eq!(p.tags, vec!["dress", "kusaka_shi", "the_idolm@ster"]);
        assert_eq!(p.source, None);
        assert_eq!(p.source_site, Site::Yandere);
    }

    #[tokio::test]
    async fn autocomplete_filters_substring_matches() {
        let server = MockServer::start().await;
        Mock::given(path("/tag.json"))
            .and(query_param("name", "blue_e*"))
            .and(query_param("order", "count"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"id":1,"name":"blue_eyes","count":900,"type":0,"ambiguous":false},
                    {"id":2,"name":"ako_(blue_e)","count":5,"type":4,"ambiguous":false},
                    {"id":3,"name":"blue_eyes_white_dragon","count":16,"type":4,"ambiguous":false}]"#,
            ))
            .mount(&server)
            .await;
        let tags = provider(&server)
            .autocomplete_tags("Blue E", 5)
            .await
            .unwrap();
        let names: Vec<_> = tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["blue_eyes", "blue_eyes_white_dragon"]);
        assert_eq!(tags[1].category, TagCategory::Character);
    }

    #[tokio::test]
    async fn errors_are_reported() {
        let server = MockServer::start().await;
        Mock::given(path("/post.json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
            .mount(&server)
            .await;
        let err = provider(&server)
            .search(&SearchQuery::new("x"))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                Error::Parse {
                    site: Site::Yandere,
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn ratings() {
        assert_eq!(rating_from_code(Some("s")), Rating::General);
        assert_eq!(rating_from_code(Some("q")), Rating::Questionable);
        assert_eq!(rating_from_code(Some("x")), Rating::Explicit);
    }
}
