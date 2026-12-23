//! e621 / e926 API.
//!
//! `/posts.json` returns a bare list of posts with `files.meta.md5`,
//! `files.original.url` and a flat tag list (older responses wrapped the
//! list in `{"posts": …}` and grouped tags by category; both are read).
//! Categories come from `/tags.json?search[name]=a,b,c`.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use reqwest::Client;
use reqwest::header::USER_AGENT;
use serde_json::Value;

use crate::core::error::{Error, Result};
use crate::core::http::send_for_text;
use crate::core::models::{Post, Rating, Site};
use crate::core::providers::danbooru::extension_from_url;
use crate::core::providers::{
    BooruProvider, Page, SearchQuery, TagCategory, TagSuggestion, clamp_limit, normalize_prefix,
};
use crate::core::ratelimit::{RetryPolicy, TokenBucket};

/// e621's page-size limit.
const MAX_LIMIT: u32 = 320;
/// Tag names per category lookup.
const TAG_LOOKUP_CHUNK: usize = 100;
/// e621's autocomplete needs at least this many characters.
const MIN_AUTOCOMPLETE_CHARS: usize = 3;
/// Artist-category tags that are warnings, not artists.
const NOT_ARTISTS: [&str; 6] = [
    "conditional_dnp",
    "sound_warning",
    "epilepsy_warning",
    "unknown_artist",
    "anonymous_artist",
    "avoid_posting",
];

/// Client for e621 or e926.
pub struct E621Provider {
    client: Client,
    site: Site,
    base_url: String,
    /// `(username, api_key)`, sent as HTTP Basic auth.
    credentials: Option<(String, String)>,
    /// e621 asks clients to name the account in the User-Agent.
    user_agent: String,
    limiter: Option<Arc<TokenBucket>>,
    retry: RetryPolicy,
    tag_cache: Mutex<HashMap<String, TagCategory>>,
}

impl std::fmt::Debug for E621Provider {
    // Hand-written so the API key never lands in logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("E621Provider")
            .field("site", &self.site)
            .field("base_url", &self.base_url)
            .field("authenticated", &self.credentials.is_some())
            .finish_non_exhaustive()
    }
}

impl E621Provider {
    pub fn new(
        client: Client,
        site: Site,
        base_url: &str,
        credentials: Option<(String, String)>,
        user_agent: &str,
    ) -> Self {
        let base_url = base_url.trim_end_matches('/').to_owned();
        let user_agent = match &credentials {
            Some((user, _)) => {
                let host = reqwest::Url::parse(&base_url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_else(|| "e621.net".to_owned());
                format!("{} (by {user} on {host})", user_agent.trim())
            }
            None => user_agent.trim().to_owned(),
        };
        Self {
            client,
            site,
            base_url,
            credentials,
            user_agent,
            limiter: None,
            retry: RetryPolicy::default(),
            tag_cache: Mutex::new(HashMap::new()),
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

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let mut request = self
            .client
            .get(format!("{}{path}", self.base_url))
            .header(USER_AGENT, &self.user_agent)
            .query(query);
        if let Some((user, key)) = &self.credentials {
            request = request.basic_auth(user, Some(key));
        }
        let body = send_for_text(self.site, self.limiter.as_deref(), &self.retry, request).await?;
        serde_json::from_str(&body).map_err(|e| Error::Parse {
            site: self.site,
            message: format!("{path}: {e}"),
        })
    }

    fn normalize(&self, raw: &Value) -> Option<Post> {
        let id = raw.get("id")?.as_u64()?;
        // New layout: files.{meta,original,preview}; old: file, preview.
        let files = raw.get("files");
        let meta = files.and_then(|f| f.get("meta"));
        let original = files
            .and_then(|f| f.get("original"))
            .or_else(|| raw.get("file"));
        let file_url = text(original?.get("url"))?;
        let md5 = text(meta.and_then(|m| m.get("md5")))
            .or_else(|| text(raw.get("file").and_then(|f| f.get("md5"))))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let file_ext = text(meta.and_then(|m| m.get("ext")))
            .or_else(|| text(raw.get("file").and_then(|f| f.get("ext"))))
            .or_else(|| extension_from_url(&file_url))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let file_size = meta
            .and_then(|m| m.get("size"))
            .or_else(|| raw.get("file").and_then(|f| f.get("size")))
            .and_then(Value::as_u64);
        let preview = files
            .and_then(|f| f.get("preview"))
            .or_else(|| raw.get("preview"));
        let preview_url = text(preview.and_then(|p| p.get("jpg")))
            .or_else(|| text(preview.and_then(|p| p.get("url"))));
        let dimension = |key: &str| {
            original
                .and_then(|o| o.get(key))
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0)
        };

        let mut post = Post {
            id,
            md5,
            file_url,
            preview_url,
            file_ext,
            rating: rating_from_code(raw.get("rating").and_then(Value::as_str)),
            tags: Vec::new(),
            artist_tags: Vec::new(),
            character_tags: Vec::new(),
            copyright_tags: Vec::new(),
            width: dimension("width"),
            height: dimension("height"),
            file_size,
            source_site: self.site,
            source: raw
                .get("sources")
                .and_then(Value::as_array)
                .and_then(|s| s.first())
                .and_then(|s| text(Some(s))),
        };
        match raw.get("tags") {
            Some(Value::Array(list)) => {
                post.tags = list.iter().filter_map(|t| text(Some(t))).collect();
            }
            // Old layout: {"general": [...], "artist": [...], ...}.
            Some(Value::Object(groups)) => {
                let mut cache = self
                    .tag_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for (group, names) in groups {
                    let category = category_from_name(group);
                    for name in names.as_array().into_iter().flatten() {
                        if let Some(name) = text(Some(name)) {
                            cache.insert(name.clone(), category);
                            post.tags.push(name);
                        }
                    }
                }
                drop(cache);
                self.apply_cached_categories(&mut post);
            }
            _ => {}
        }
        Some(post)
    }

    fn apply_cached_categories(&self, post: &mut Post) {
        let cache = self
            .tag_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let of = |category: TagCategory| -> Vec<String> {
            post.tags
                .iter()
                .filter(|t| cache.get(t.as_str()) == Some(&category))
                .filter(|t| category != TagCategory::Artist || !NOT_ARTISTS.contains(&t.as_str()))
                .cloned()
                .collect()
        };
        let (artists, characters, copyrights) = (
            of(TagCategory::Artist),
            of(TagCategory::Character),
            of(TagCategory::Copyright),
        );
        post.artist_tags = artists;
        post.character_tags = characters;
        post.copyright_tags = copyrights;
    }

    fn is_cached(&self, tag: &str) -> bool {
        self.tag_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(tag)
    }
}

fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The list of posts or tags, bare or wrapped in an object under `key`.
fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    match value {
        Value::Array(items) => items,
        Value::Object(map) => map
            .get(key)
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice),
        _ => &[],
    }
}

/// e621 ratings: `s` (safe), `q`, `e`. Unknown counts as Explicit.
fn rating_from_code(code: Option<&str>) -> Rating {
    match code.map(str::trim) {
        Some("s") => Rating::General,
        Some("q") => Rating::Questionable,
        _ => Rating::Explicit,
    }
}

/// e621 tag categories: 0 general, 1 artist, 3 copyright, 4 character,
/// 5 species, 6 invalid, 7 meta, 8 lore.
const fn category_from_code(code: i64) -> TagCategory {
    match code {
        0 | 5 | 8 => TagCategory::General,
        1 => TagCategory::Artist,
        3 => TagCategory::Copyright,
        4 => TagCategory::Character,
        7 => TagCategory::Meta,
        _ => TagCategory::Unknown,
    }
}

fn category_from_name(name: &str) -> TagCategory {
    match name {
        "general" | "species" | "lore" => TagCategory::General,
        "artist" => TagCategory::Artist,
        "copyright" => TagCategory::Copyright,
        "character" => TagCategory::Character,
        "meta" => TagCategory::Meta,
        _ => TagCategory::Unknown,
    }
}

#[async_trait]
impl BooruProvider for E621Provider {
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
        let tags = query.normalized_tags();
        let value = self
            .get(
                "/posts.json",
                &[("tags", &tags), ("page", &page), ("limit", &limit)],
            )
            .await?;
        Ok(list(&value, "posts")
            .iter()
            .filter_map(|raw| self.normalize(raw))
            .collect())
    }

    async fn autocomplete_tags(&self, prefix: &str, limit: u32) -> Result<Vec<TagSuggestion>> {
        let prefix = normalize_prefix(prefix);
        if prefix.chars().count() < MIN_AUTOCOMPLETE_CHARS {
            return Ok(Vec::new());
        }
        let value = self
            .get(
                "/tags/autocomplete.json",
                &[("search[name_matches]", &prefix), ("expiry", "7")],
            )
            .await?;
        let mut tags: Vec<TagSuggestion> = list(&value, "tags")
            .iter()
            .filter_map(|t| {
                Some(TagSuggestion {
                    name: text(t.get("name"))?,
                    post_count: t.get("post_count").and_then(Value::as_u64).unwrap_or(0),
                    category: category_from_code(
                        t.get("category").and_then(Value::as_i64).unwrap_or(-1),
                    ),
                })
            })
            .collect();
        tags.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(tags)
    }

    async fn resolve_tag_categories(&self, posts: &mut [Post]) -> Result<()> {
        let unknown: Vec<String> = posts
            .iter()
            .flat_map(|p| p.tags.iter())
            .filter(|t| !self.is_cached(t))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        for chunk in unknown.chunks(TAG_LOOKUP_CHUNK) {
            let names = chunk.join(",");
            let limit = chunk.len().to_string();
            let value = self
                .get("/tags.json", &[("search[name]", &names), ("limit", &limit)])
                .await?;
            let found: HashMap<String, TagCategory> = list(&value, "tags")
                .iter()
                .filter_map(|t| {
                    let name = text(t.get("name"))?;
                    let code = t.get("category").and_then(Value::as_i64).unwrap_or(-1);
                    Some((name, category_from_code(code)))
                })
                .collect();
            let mut cache = self
                .tag_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for name in chunk {
                let category = found.get(name).copied().unwrap_or(TagCategory::Unknown);
                cache.insert(name.clone(), category);
            }
        }
        for post in posts.iter_mut() {
            self.apply_cached_categories(post);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Shape recorded from e926.net/posts.json (2026-12-23).
    const NEW_POSTS: &str = r#"[{"id":6950805,"files":{"meta":{"md5":"BBD145","ext":"jpg","size":586764},
        "original":{"width":2755,"height":2755,"url":"https://static1.e926.net/data/bb/d1/bbd145.jpg"},
        "preview":{"width":256,"height":256,"jpg":"https://static1.e926.net/data/preview/bb/d1/bbd145.jpg"}},
        "rating":"s","sources":["https://x.com/a/status/1"],
        "tags":["absurd_res","anthro","some_artist","conditional_dnp","pokemon","pikachu"]},
        {"id":2,"files":{"meta":{"md5":"x","ext":"png"},"original":{"url":null}},"rating":"e","tags":[]}]"#;

    fn provider(server: &MockServer, credentials: Option<(String, String)>) -> E621Provider {
        E621Provider::new(
            Client::new(),
            Site::E926,
            &server.uri(),
            credentials,
            "booru-dl/0.1.0",
        )
        .with_retry(RetryPolicy::none())
    }

    #[tokio::test]
    async fn new_layout_posts_and_categories() {
        let server = MockServer::start().await;
        Mock::given(path("/posts.json"))
            .and(query_param("page", "b7000000"))
            .and(query_param("limit", "320"))
            .respond_with(ResponseTemplate::new(200).set_body_string(NEW_POSTS))
            .mount(&server)
            .await;
        Mock::given(path("/tags.json"))
            .and(query_param(
                "search[name]",
                "absurd_res,anthro,conditional_dnp,pikachu,pokemon,some_artist",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"name":"some_artist","category":1},{"name":"conditional_dnp","category":1},
                    {"name":"pokemon","category":3},{"name":"pikachu","category":4},
                    {"name":"anthro","category":0},{"name":"absurd_res","category":7}]"#,
            ))
            .expect(1)
            .mount(&server)
            .await;

        let p = provider(&server, None);
        let query = SearchQuery::new("anthro")
            .with_page(Page::BeforeId(7_000_000))
            .with_limit(9999);
        let mut posts = p.search(&query).await.unwrap();
        assert_eq!(posts.len(), 1, "post without a URL is skipped");
        let post = &posts[0];
        assert_eq!(
            (post.md5.as_str(), post.file_ext.as_str()),
            ("bbd145", "jpg")
        );
        assert_eq!(
            (post.width, post.height, post.file_size),
            (2755, 2755, Some(586_764))
        );
        assert_eq!(post.rating, Rating::General);
        assert_eq!(post.source.as_deref(), Some("https://x.com/a/status/1"));
        assert!(post.preview_url.as_deref().unwrap().contains("/preview/"));

        p.resolve_tag_categories(&mut posts).await.unwrap();
        assert_eq!(
            posts[0].artist_tags,
            vec!["some_artist"],
            "warnings are not artists"
        );
        assert_eq!(posts[0].copyright_tags, vec!["pokemon"]);
        assert_eq!(posts[0].character_tags, vec!["pikachu"]);
        // Cached: a second resolve makes no request (the mock expects one).
        p.resolve_tag_categories(&mut posts).await.unwrap();
    }

    #[tokio::test]
    async fn old_layout_with_grouped_tags() {
        let server = MockServer::start().await;
        Mock::given(path("/posts.json"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"posts":[{"id":9,"file":{"url":"https://s.test/a.webm","md5":"AA","ext":"webm","size":5,
                    "width":640,"height":480},"preview":{"url":"https://s.test/p.jpg"},"rating":"q",
                    "tags":{"general":["solo"],"artist":["artist_a"],"character":["char_b"],"copyright":["series_c"]},
                    "sources":[]}]}"#,
            ))
            .mount(&server)
            .await;
        let posts = provider(&server, None)
            .search(&SearchQuery::new("solo"))
            .await
            .unwrap();
        let post = &posts[0];
        assert_eq!(post.rating, Rating::Questionable);
        assert_eq!(post.tags.len(), 4);
        assert_eq!(post.artist_tags, vec!["artist_a"]);
        assert_eq!(post.character_tags, vec!["char_b"]);
        assert_eq!((post.width, post.height), (640, 480));
        assert_eq!(post.source, None);
    }

    #[tokio::test]
    async fn credentials_go_in_basic_auth_and_user_agent() {
        let server = MockServer::start().await;
        Mock::given(path("/posts.json"))
            // base64("alice:KEY")
            .and(header("authorization", "Basic YWxpY2U6S0VZ"))
            .and(header(
                "user-agent",
                "booru-dl/0.1.0 (by alice on 127.0.0.1)",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
            .expect(1)
            .mount(&server)
            .await;
        let p = provider(&server, Some(("alice".into(), "KEY".into())));
        assert!(p.search(&SearchQuery::new("x")).await.unwrap().is_empty());
        assert!(!format!("{p:?}").contains("KEY"));
    }

    #[tokio::test]
    async fn autocomplete_needs_three_characters() {
        // Shape recorded from e926.net/tags/autocomplete.json.
        let server = MockServer::start().await;
        Mock::given(path("/tags/autocomplete.json"))
            .and(query_param("search[name_matches]", "blue_e"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"id":10220,"name":"blue_eyes","post_count":678073,"category":0,"antecedent_name":null},
                    {"id":24403,"name":"ear_tuft","post_count":29062,"category":0,"antecedent_name":"blue_ear_tuft"}]"#,
            ))
            .expect(1)
            .mount(&server)
            .await;
        let p = provider(&server, None);
        assert!(p.autocomplete_tags("bl", 5).await.unwrap().is_empty());
        let tags = p.autocomplete_tags("blue e", 1).await.unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].name, "blue_eyes");
        assert_eq!(tags[0].post_count, 678_073);
    }

    #[tokio::test]
    async fn rate_limit_503_is_an_api_error() {
        let server = MockServer::start().await;
        Mock::given(path("/posts.json"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let err = provider(&server, None)
            .search(&SearchQuery::new("x"))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Api { status: 503, .. }), "{err:?}");
    }
}
