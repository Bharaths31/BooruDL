//! Danbooru JSON API (`/posts.json`, `/tags.json`).

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;

use crate::core::error::{Error, Result};
use crate::core::http::send_for_text;
use crate::core::models::{Post, Rating, Site};
use crate::core::providers::{
    BooruProvider, Page, SearchQuery, TagCategory, TagSuggestion, clamp_limit, normalize_prefix,
};
use crate::core::ratelimit::{RetryPolicy, TokenBucket};

/// Danbooru's page-size limit.
const MAX_LIMIT: u32 = 200;

/// Client for Danbooru or a compatible site.
#[derive(Clone)]
pub struct DanbooruProvider {
    client: Client,
    site: Site,
    base_url: String,
    /// `(username, api_key)`, sent as HTTP Basic auth.
    credentials: Option<(String, String)>,
    limiter: Option<Arc<TokenBucket>>,
    retry: RetryPolicy,
}

impl std::fmt::Debug for DanbooruProvider {
    // Hand-written so the API key never lands in logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DanbooruProvider")
            .field("site", &self.site)
            .field("base_url", &self.base_url)
            .field("authenticated", &self.credentials.is_some())
            .finish_non_exhaustive()
    }
}

impl DanbooruProvider {
    /// A client for `site` (Danbooru, or a custom site running Danbooru).
    pub fn new(
        client: Client,
        site: Site,
        base_url: &str,
        credentials: Option<(String, String)>,
    ) -> Self {
        Self {
            client,
            site,
            base_url: base_url.trim_end_matches('/').to_owned(),
            credentials,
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

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<String> {
        send_for_text(self.site(), self.limiter.as_deref(), &self.retry, request).await
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        let request = self.client.get(format!("{}{path}", self.base_url));
        match &self.credentials {
            Some((user, key)) => request.basic_auth(user, Some(key)),
            None => request,
        }
    }

    fn parse_error(&self, message: impl Into<String>) -> Error {
        Error::Parse {
            site: self.site,
            message: message.into(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawPost {
    id: Option<u64>,
    md5: Option<String>,
    file_url: Option<String>,
    preview_file_url: Option<String>,
    file_ext: Option<String>,
    rating: Option<String>,
    #[serde(default)]
    tag_string: String,
    #[serde(default)]
    tag_string_artist: String,
    #[serde(default)]
    tag_string_character: String,
    #[serde(default)]
    tag_string_copyright: String,
    image_width: Option<u32>,
    image_height: Option<u32>,
    file_size: Option<u64>,
    source: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawTag {
    name: String,
    #[serde(default)]
    post_count: u64,
    #[serde(default)]
    category: i64,
}

/// Danbooru's one-letter ratings. Anything else is treated as Explicit, so
/// Safe Mode hides it.
fn rating_from_code(code: Option<&str>) -> Rating {
    match code.map(str::trim) {
        Some("g") => Rating::General,
        Some("s") => Rating::Sensitive,
        Some("q") => Rating::Questionable,
        _ => Rating::Explicit,
    }
}

fn split_tags(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

fn normalize(raw: RawPost, site: Site) -> Option<Post> {
    let id = raw.id?;
    let file_url = raw.file_url.filter(|u| !u.trim().is_empty())?;
    let file_ext = raw
        .file_ext
        .filter(|e| !e.is_empty())
        .or_else(|| extension_from_url(&file_url))
        .unwrap_or_default()
        .to_ascii_lowercase();
    Some(Post {
        id,
        md5: raw.md5.unwrap_or_default().to_ascii_lowercase(),
        file_url,
        preview_url: raw.preview_file_url.filter(|u| !u.is_empty()),
        file_ext,
        rating: rating_from_code(raw.rating.as_deref()),
        tags: split_tags(&raw.tag_string),
        artist_tags: split_tags(&raw.tag_string_artist),
        character_tags: split_tags(&raw.tag_string_character),
        copyright_tags: split_tags(&raw.tag_string_copyright),
        width: raw.image_width.unwrap_or(0),
        height: raw.image_height.unwrap_or(0),
        file_size: raw.file_size,
        source_site: site,
        source: raw.source.filter(|s| !s.trim().is_empty()),
    })
}

/// `png` from `https://host/a/b.PNG?x=1`.
pub(crate) fn extension_from_url(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let name = path.rsplit('/').next()?;
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

#[async_trait]
impl BooruProvider for DanbooruProvider {
    fn site(&self) -> Site {
        self.site
    }

    fn max_limit(&self) -> u32 {
        MAX_LIMIT
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<Post>> {
        let page = match query.page {
            Page::Number(n) => n.max(1).to_string(),
            Page::BeforeId(id) => format!("b{id}"),
        };
        let limit = clamp_limit(query.limit, MAX_LIMIT).to_string();
        let request = self.get("/posts.json").query(&[
            ("tags", query.normalized_tags().as_str()),
            ("page", page.as_str()),
            ("limit", limit.as_str()),
        ]);
        let body = self.send(request).await?;
        let posts: Vec<RawPost> =
            serde_json::from_str(&body).map_err(|e| self.parse_error(format!("posts: {e}")))?;
        Ok(posts
            .into_iter()
            .filter_map(|raw| normalize(raw, self.site))
            .collect())
    }

    async fn autocomplete_tags(&self, prefix: &str, limit: u32) -> Result<Vec<TagSuggestion>> {
        let prefix = normalize_prefix(prefix);
        if prefix.is_empty() {
            return Ok(Vec::new());
        }
        let pattern = format!("{prefix}*");
        let limit = clamp_limit(limit, MAX_LIMIT).to_string();
        let request = self.get("/tags.json").query(&[
            ("search[name_matches]", pattern.as_str()),
            ("search[order]", "count"),
            ("search[hide_empty]", "true"),
            ("limit", limit.as_str()),
        ]);
        let body = self.send(request).await?;
        let tags: Vec<RawTag> =
            serde_json::from_str(&body).map_err(|e| self.parse_error(format!("tags: {e}")))?;
        Ok(tags
            .into_iter()
            .map(|t| TagSuggestion {
                name: t.name,
                post_count: t.post_count,
                category: TagCategory::from_code(t.category),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const POSTS: &str = r#"[
      {"id": 101, "md5": "ABCDEF0123", "file_url": "https://cdn.test/original/ab/cd/abcdef0123.png",
       "preview_file_url": "https://cdn.test/preview/abcdef0123.jpg", "file_ext": "png",
       "rating": "s", "tag_string": "1girl hatsune_miku solo some_artist vocaloid",
       "tag_string_artist": "some_artist", "tag_string_character": "hatsune_miku",
       "tag_string_copyright": "vocaloid", "image_width": 1000, "image_height": 1500,
       "file_size": 123456, "source": "https://pixiv.test/1"},
      {"id": 102, "rating": "e", "tag_string": "restricted"},
      {"id": 103, "md5": "ff", "file_url": "https://cdn.test/x/ff.webm", "file_ext": "webm",
       "rating": "g", "source": "", "unknown_field": [1, 2]}
    ]"#;

    fn provider(server: &MockServer, credentials: Option<(String, String)>) -> DanbooruProvider {
        DanbooruProvider::new(
            Client::new(),
            Site::Danbooru,
            &format!("{}/", server.uri()),
            credentials,
        )
        .with_retry(RetryPolicy::none())
    }

    #[tokio::test]
    async fn search_parses_and_skips_posts_without_files() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/posts.json"))
            .and(query_param("tags", "hatsune_miku 1girl"))
            .and(query_param("page", "2"))
            .and(query_param("limit", "200"))
            .respond_with(ResponseTemplate::new(200).set_body_string(POSTS))
            .expect(1)
            .mount(&server)
            .await;

        let query = SearchQuery::new(" hatsune_miku  1girl ")
            .with_page(Page::Number(2))
            .with_limit(9999);
        let posts = provider(&server, None).search(&query).await.unwrap();

        assert_eq!(posts.len(), 2);
        let p = &posts[0];
        assert_eq!(p.id, 101);
        assert_eq!(p.md5, "abcdef0123");
        assert_eq!(p.file_ext, "png");
        assert_eq!(p.rating, Rating::Sensitive);
        assert_eq!(p.artist_tags, vec!["some_artist"]);
        assert_eq!(p.character_tags, vec!["hatsune_miku"]);
        assert_eq!(p.copyright_tags, vec!["vocaloid"]);
        assert_eq!(p.tags.len(), 5);
        assert_eq!((p.width, p.height, p.file_size), (1000, 1500, Some(123456)));
        assert_eq!(p.source.as_deref(), Some("https://pixiv.test/1"));
        assert_eq!(p.source_site, Site::Danbooru);

        assert_eq!(posts[1].rating, Rating::General);
        assert!(posts[1].source.is_none());
        assert!(posts[1].preview_url.is_none());
    }

    #[tokio::test]
    async fn before_id_paging_and_basic_auth() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/posts.json"))
            .and(query_param("page", "b5000"))
            // base64("alice:key123")
            .and(header("authorization", "Basic YWxpY2U6a2V5MTIz"))
            .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
            .expect(1)
            .mount(&server)
            .await;

        let p = provider(&server, Some(("alice".into(), "key123".into())));
        let query = SearchQuery::new("x").with_page(Page::BeforeId(5000));
        assert!(p.search(&query).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn api_errors_carry_the_message() {
        let server = MockServer::start().await;
        Mock::given(path("/posts.json"))
            .respond_with(ResponseTemplate::new(422).set_body_string(
                r#"{"success":false,"message":"You cannot search for more than 2 tags at a time."}"#,
            ))
            .mount(&server)
            .await;

        let err = provider(&server, None)
            .search(&SearchQuery::new("a b c"))
            .await
            .unwrap_err();
        match err {
            Error::Api {
                status, message, ..
            } => {
                assert_eq!(status, 422);
                assert!(message.contains("more than 2 tags"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn malformed_json_is_a_parse_error() {
        let server = MockServer::start().await;
        Mock::given(path("/posts.json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>oops</html>"))
            .mount(&server)
            .await;
        let err = provider(&server, None)
            .search(&SearchQuery::new("x"))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                Error::Parse {
                    site: Site::Danbooru,
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn autocomplete_uses_name_matches() {
        let server = MockServer::start().await;
        Mock::given(path("/tags.json"))
            .and(query_param("search[name_matches]", "hatsune_m*"))
            .and(query_param("search[order]", "count"))
            .and(query_param("limit", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"id":1,"name":"hatsune_miku","post_count":150000,"category":4},
                    {"id":2,"name":"hatsune_miku_(append)","post_count":900,"category":4}]"#,
            ))
            .expect(1)
            .mount(&server)
            .await;

        let p = provider(&server, None);
        let tags = p.autocomplete_tags("Hatsune M", 5).await.unwrap();
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0].name, "hatsune_miku");
        assert_eq!(tags[0].post_count, 150_000);
        assert_eq!(tags[0].category, TagCategory::Character);
        assert!(p.autocomplete_tags("   ", 5).await.unwrap().is_empty());
    }

    #[test]
    fn ratings_and_extensions() {
        assert_eq!(rating_from_code(Some("g")), Rating::General);
        assert_eq!(rating_from_code(Some("q")), Rating::Questionable);
        assert_eq!(rating_from_code(None), Rating::Explicit);
        assert_eq!(
            extension_from_url("https://h/a/b.PNG?x=1").as_deref(),
            Some("png")
        );
        assert_eq!(extension_from_url("https://h/a/noext"), None);
        assert_eq!(extension_from_url("https://h/a/.hidden"), None);
    }

    #[test]
    fn debug_hides_api_key() {
        let p = DanbooruProvider::new(
            Client::new(),
            Site::Danbooru,
            "https://x",
            Some(("u".into(), "SECRET".into())),
        );
        assert!(!format!("{p:?}").contains("SECRET"));
    }
}
