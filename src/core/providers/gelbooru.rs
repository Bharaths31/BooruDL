//! Gelbooru-style `index.php?page=dapi` API, used by Gelbooru, Rule34.xxx
//! and Safebooru. JSON is requested with `json=1`; sites or endpoints that
//! ignore it and answer in XML are parsed as XML.
//!
//! Tag categories come from `fields=tag_info` on post searches when the site
//! supports it (Safebooru, Rule34.xxx). Gelbooru is looked up in batches with
//! the tag API's `names` parameter. The 0.2 sites ignore `names`, so they
//! are never looked up tag by tag.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use reqwest::Client;
use serde_json::Value;

use crate::core::error::{Error, Result};
use crate::core::http::{api_message, send_for_text};
use crate::core::models::{Post, Rating, Site};
use crate::core::providers::danbooru::extension_from_url;
use crate::core::providers::raw::{RawRecord, XmlError, html_unescape, json_records, xml_records};
use crate::core::providers::{
    BooruProvider, Page, SearchQuery, TagCategory, TagSuggestion, clamp_limit, normalize_prefix,
};
use crate::core::ratelimit::{RetryPolicy, TokenBucket};
use crate::core::sites::Engine;

/// Gelbooru's page-size limit.
const GELBOORU_MAX_LIMIT: u32 = 100;
/// Page-size limit of the older Gelbooru 0.2 sites (Rule34.xxx, Safebooru).
const LEGACY_MAX_LIMIT: u32 = 1000;
/// Tag names looked up per tag-API request.
const TAG_LOOKUP_CHUNK: usize = 100;

/// Client for a Gelbooru-family site.
pub struct GelbooruFamilyProvider {
    client: Client,
    site: Site,
    /// [`Engine::Gelbooru`] (0.2.5) or [`Engine::Gelbooru02`].
    engine: Engine,
    base_url: String,
    /// `(api_key, user_id)`.
    credentials: Option<(String, String)>,
    limiter: Option<Arc<TokenBucket>>,
    retry: RetryPolicy,
    /// Tag categories seen so far, shared by every task using this provider.
    tag_cache: Mutex<HashMap<String, TagCategory>>,
}

impl std::fmt::Debug for GelbooruFamilyProvider {
    // Hand-written so the API key never lands in logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GelbooruFamilyProvider")
            .field("site", &self.site)
            .field("base_url", &self.base_url)
            .field("authenticated", &self.credentials.is_some())
            .finish_non_exhaustive()
    }
}

impl GelbooruFamilyProvider {
    /// A client for `site`. `engine` picks the API dialect: anything but
    /// [`Engine::Gelbooru`] is treated as Gelbooru 0.2.0.
    pub fn new(
        client: Client,
        site: Site,
        engine: Engine,
        base_url: &str,
        credentials: Option<(String, String)>,
    ) -> Self {
        Self {
            client,
            site,
            engine,
            base_url: base_url.trim_end_matches('/').to_owned(),
            credentials,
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

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<String> {
        send_for_text(self.site(), self.limiter.as_deref(), &self.retry, request).await
    }

    /// A `dapi` request for resource `s` (`post` or `tag`).
    fn dapi(&self, s: &str, params: &[(&str, String)]) -> reqwest::RequestBuilder {
        let mut query: Vec<(&str, String)> = vec![
            ("page", "dapi".into()),
            ("s", s.into()),
            ("q", "index".into()),
            ("json", "1".into()),
        ];
        query.extend(params.iter().cloned());
        if let Some((api_key, user_id)) = &self.credentials {
            query.push(("api_key", api_key.clone()));
            query.push(("user_id", user_id.clone()));
        }
        self.client
            .get(format!("{}/index.php", self.base_url))
            .query(&query)
    }

    /// Records named `element` from a JSON or XML body.
    fn parse_records(&self, body: &str, element: &str) -> Result<Vec<RawRecord>> {
        let text = body.trim_start_matches('\u{feff}').trim();
        if text.is_empty() {
            // Rule34.xxx answers an empty result with an empty body.
            return Ok(Vec::new());
        }
        if text.starts_with('<') {
            return xml_records(text, element).map_err(|e| match e {
                XmlError::Refused(message) => self.refused(message),
                XmlError::Malformed(message) => self.parse_error(message),
            });
        }
        if text.starts_with('[') || text.starts_with('{') {
            let value: Value = serde_json::from_str(text)
                .map_err(|e| self.parse_error(format!("bad JSON: {e}")))?;
            if value.get("success").and_then(Value::as_bool) == Some(false) {
                return Err(self.refused(api_message(text)));
            }
            return json_records(&value, element).map_err(|m| self.parse_error(m));
        }
        // Plain text, e.g. "Missing authentication. Go to api.rule34.xxx …".
        Err(self.refused(api_message(text)))
    }

    /// The site answered 200 but refused the request.
    fn refused(&self, message: String) -> Error {
        Error::Api {
            site: self.site,
            status: 200,
            message,
        }
    }

    fn parse_error(&self, message: impl Into<String>) -> Error {
        Error::Parse {
            site: self.site,
            message: message.into(),
        }
    }

    /// `"https://host/a.png"` from absolute, protocol-relative or
    /// site-relative URLs.
    fn absolute_url(&self, url: &str) -> String {
        if url.starts_with("http://") || url.starts_with("https://") {
            url.to_owned()
        } else if let Some(rest) = url.strip_prefix("//") {
            format!("https://{rest}")
        } else if url.starts_with('/') {
            format!("{}{url}", self.base_url)
        } else {
            format!("{}/{url}", self.base_url)
        }
    }

    fn normalize(&self, record: &RawRecord) -> Option<Post> {
        let field = |key: &str| record.get(key).map(|v| v.trim()).filter(|v| !v.is_empty());

        let id: u64 = field("id")?.parse().ok()?;
        let directory = field("directory");
        let image = field("image");

        // Safebooru's JSON omits file_url; rebuild it from directory + image.
        let file_url = match (field("file_url"), directory, image) {
            (Some(url), _, _) => self.absolute_url(url),
            (None, Some(dir), Some(img)) => format!("{}/images/{dir}/{img}", self.base_url),
            _ => return None,
        };
        let preview_url = match (field("preview_url"), directory, image) {
            (Some(url), _, _) => Some(self.absolute_url(url)),
            (None, Some(dir), Some(img)) => {
                let stem = img.rsplit_once('.').map_or(img, |(stem, _)| stem);
                Some(format!(
                    "{}/thumbnails/{dir}/thumbnail_{stem}.jpg",
                    self.base_url
                ))
            }
            _ => None,
        };
        let file_ext = extension_from_url(&file_url)
            .or_else(|| image.and_then(extension_from_url))
            .unwrap_or_default();
        let tags: Vec<String> = field("tags")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect();

        let mut post = Post {
            id,
            md5: field("md5")
                .or_else(|| field("hash"))
                .unwrap_or_default()
                .to_ascii_lowercase(),
            file_url,
            preview_url,
            file_ext,
            rating: rating_from_text(field("rating")),
            tags,
            artist_tags: Vec::new(),
            character_tags: Vec::new(),
            copyright_tags: Vec::new(),
            width: field("width").and_then(|v| v.parse().ok()).unwrap_or(0),
            height: field("height").and_then(|v| v.parse().ok()).unwrap_or(0),
            file_size: field("file_size").and_then(|v| v.parse().ok()),
            source_site: self.site,
            source: field("source").map(str::to_owned),
        };
        if let Some(info) = field("tag_info") {
            let categories = parse_tag_info(info);
            if !categories.is_empty() {
                self.tag_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend(categories);
                self.apply_cached_categories(&mut post);
            }
        }
        Some(post)
    }

    /// Sets the post's artist, character and copyright tags from the cache.
    fn apply_cached_categories(&self, post: &mut Post) {
        let cache = self
            .tag_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let of = |category: TagCategory| -> Vec<String> {
            post.tags
                .iter()
                .filter(|t| cache.get(t.as_str()) == Some(&category))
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

    /// Looks up the category of each name with the tag API.
    async fn fetch_tag_categories(&self, names: &[String]) -> Result<HashMap<String, TagCategory>> {
        let request = self.dapi(
            "tag",
            &[
                ("names", names.join(" ")),
                ("limit", names.len().to_string()),
            ],
        );
        let body = self.send(request).await?;
        Ok(self
            .parse_records(&body, "tag")?
            .iter()
            .filter_map(|r| {
                let name = r.get("name")?.trim().to_owned();
                let code = r
                    .get("type")
                    .and_then(|t| t.trim().parse().ok())
                    .unwrap_or(-1);
                Some((name, TagCategory::from_code(code)))
            })
            .collect())
    }

    fn cached_category(&self, tag: &str) -> Option<TagCategory> {
        self.tag_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(tag)
            .copied()
    }
}

/// Gelbooru uses words (`general`, `sensitive`, …); the 0.2 sites use
/// `safe`/`questionable`/`explicit` or their first letters, where `s` means
/// safe. Anything unknown is treated as Explicit, so Safe Mode hides it.
fn rating_from_text(text: Option<&str>) -> Rating {
    match text.map(str::to_ascii_lowercase).as_deref() {
        Some("general" | "g" | "safe" | "s") => Rating::General,
        Some("sensitive") => Rating::Sensitive,
        Some("questionable" | "q") => Rating::Questionable,
        _ => Rating::Explicit,
    }
}

#[async_trait]
impl BooruProvider for GelbooruFamilyProvider {
    fn site(&self) -> Site {
        self.site
    }

    fn max_limit(&self) -> u32 {
        if self.engine == Engine::Gelbooru {
            GELBOORU_MAX_LIMIT
        } else {
            LEGACY_MAX_LIMIT
        }
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<Post>> {
        let mut tags = query.normalized_tags();
        // `pid` is 0-based. Before-ID paging uses the `id:<N` metatag.
        let pid = match query.page {
            Page::Number(n) => n.saturating_sub(1),
            Page::BeforeId(id) => {
                if !tags.is_empty() {
                    tags.push(' ');
                }
                tags.push_str(&format!("id:<{id}"));
                0
            }
        };
        let request = self.dapi(
            "post",
            &[
                ("tags", tags),
                ("pid", pid.to_string()),
                ("fields", "tag_info".into()),
                (
                    "limit",
                    clamp_limit(query.limit, self.max_limit()).to_string(),
                ),
            ],
        );
        let body = self.send(request).await?;
        Ok(self
            .parse_records(&body, "post")?
            .iter()
            .filter_map(|r| self.normalize(r))
            .collect())
    }

    async fn autocomplete_tags(&self, prefix: &str, limit: u32) -> Result<Vec<TagSuggestion>> {
        let prefix = normalize_prefix(prefix);
        if prefix.is_empty() {
            return Ok(Vec::new());
        }
        let limit = clamp_limit(limit, GELBOORU_MAX_LIMIT);
        // The dapi tag search ignores `name_pattern` on the 0.2 sites, so each
        // site's own autocomplete endpoint is used instead.
        let request = if self.engine == Engine::Gelbooru {
            self.client
                .get(format!("{}/index.php", self.base_url))
                .query(&[
                    ("page", "autocomplete2"),
                    ("term", prefix.as_str()),
                    ("type", "tag_query"),
                    ("limit", limit.to_string().as_str()),
                ])
        } else {
            self.client
                .get(format!("{}/autocomplete.php", self.base_url))
                .query(&[("q", prefix.as_str())])
        };
        let body = self.send(request).await?;
        let mut tags: Vec<TagSuggestion> = self
            .parse_records(&body, "tag")?
            .iter()
            .filter_map(suggestion_from_record)
            .filter(|t| t.name.starts_with(&prefix))
            .collect();
        tags.sort_by(|a, b| {
            b.post_count
                .cmp(&a.post_count)
                .then_with(|| a.name.cmp(&b.name))
        });
        tags.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(tags)
    }

    async fn resolve_tag_categories(&self, posts: &mut [Post]) -> Result<()> {
        if self.engine == Engine::Gelbooru {
            let unknown: Vec<String> = posts
                .iter()
                .flat_map(|p| p.tags.iter())
                .filter(|t| self.cached_category(t).is_none())
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();

            for chunk in unknown.chunks(TAG_LOOKUP_CHUNK) {
                let found = self.fetch_tag_categories(chunk).await?;
                let mut cache = self
                    .tag_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for name in chunk {
                    // Names the API did not return are cached as Unknown so
                    // they are not looked up again.
                    let category = found.get(name).copied().unwrap_or(TagCategory::Unknown);
                    cache.insert(name.clone(), category);
                }
            }
        }
        for post in posts.iter_mut() {
            self.apply_cached_categories(post);
        }
        Ok(())
    }
}

/// Categories from a post's `tag_info` JSON: either
/// `{"tag": {"type": "artist", "count": 1}, …}` or
/// `[{"tag": "…", "type": "artist"}, …]`. Unreadable input gives nothing.
fn parse_tag_info(text: &str) -> Vec<(String, TagCategory)> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let category = |info: &Value| match info.get("type") {
        Some(Value::String(name)) => TagCategory::from_name(name),
        Some(Value::Number(code)) => TagCategory::from_code(code.as_i64().unwrap_or(-1)),
        _ => TagCategory::Unknown,
    };
    match value {
        Value::Object(map) => map
            .iter()
            .map(|(name, info)| (html_unescape(name), category(info)))
            .collect(),
        Value::Array(items) => items
            .iter()
            .filter_map(|info| {
                let name = info.get("tag").or_else(|| info.get("name"))?.as_str()?;
                Some((html_unescape(name), category(info)))
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// One autocomplete entry. Gelbooru gives `value`, `post_count` and a
/// `category` word; the 0.2 sites give `value` and a `label` such as
/// `blue_eyes (1400544)`.
fn suggestion_from_record(record: &RawRecord) -> Option<TagSuggestion> {
    let name = record
        .get("value")
        .or_else(|| record.get("name"))?
        .trim()
        .to_owned();
    if name.is_empty() {
        return None;
    }
    let post_count = record
        .get("post_count")
        .or_else(|| record.get("count"))
        .and_then(|c| c.trim().parse().ok())
        .or_else(|| {
            let label = record.get("label")?;
            let (_, count) = label.trim().rsplit_once(" (")?;
            count.strip_suffix(')')?.parse().ok()
        })
        .unwrap_or(0);
    let category = record
        .get("category")
        .map_or(TagCategory::Unknown, |c| TagCategory::from_name(c));
    Some(TagSuggestion {
        name,
        post_count,
        category,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn server_with(body: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/index.php"))
            .and(query_param("s", "post"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        server
    }

    fn provider(server: &MockServer, site: Site) -> GelbooruFamilyProvider {
        let engine = if site == Site::Gelbooru {
            Engine::Gelbooru
        } else {
            Engine::Gelbooru02
        };
        GelbooruFamilyProvider::new(Client::new(), site, engine, &server.uri(), None)
            .with_retry(RetryPolicy::none())
    }

    #[tokio::test]
    async fn gelbooru_wrapped_json_with_entities() {
        let server = server_with(
            r#"{"@attributes":{"limit":100,"offset":0,"count":1},"post":[{
                "id":9001,"md5":"AAAA","file_url":"https://img3.gelbooru.test/images/aa/bb/aaaa.jpeg",
                "preview_url":"https://img3.gelbooru.test/thumbnails/aa/bb/thumbnail_aaaa.jpg",
                "rating":"sensitive","tags":"jeanne_d&#039;arc_(fate) 1girl","width":800,
                "height":"600","source":"","directory":"aa/bb","image":"aaaa.jpeg"}]}"#,
        )
        .await;
        let posts = provider(&server, Site::Gelbooru)
            .search(&SearchQuery::new("1girl"))
            .await
            .unwrap();

        assert_eq!(posts.len(), 1);
        let p = &posts[0];
        assert_eq!(
            (p.id, p.md5.as_str(), p.file_ext.as_str()),
            (9001, "aaaa", "jpeg")
        );
        assert_eq!(p.rating, Rating::Sensitive);
        assert_eq!(p.tags, vec!["jeanne_d'arc_(fate)", "1girl"]);
        assert_eq!((p.width, p.height), (800, 600));
        assert_eq!(p.source, None);
        assert_eq!(p.source_site, Site::Gelbooru);
    }

    #[tokio::test]
    async fn gelbooru_json_without_posts_is_empty() {
        let server = server_with(r#"{"@attributes":{"limit":100,"offset":0,"count":0}}"#).await;
        let posts = provider(&server, Site::Gelbooru)
            .search(&SearchQuery::new("nothing_matches"))
            .await
            .unwrap();
        assert!(posts.is_empty());
    }

    #[tokio::test]
    async fn rule34_bare_json_array_and_empty_body() {
        let server = server_with(
            r#"[{"id":5,"hash":"BEEF","file_url":"https://wimg.rule34.test/images/1/beef.mp4",
                 "preview_url":"https://wimg.rule34.test/thumbnails/1/thumbnail_beef.jpg",
                 "rating":"explicit","tags":"tag_a tag_b","width":1920,"height":1080}]"#,
        )
        .await;
        let posts = provider(&server, Site::Rule34)
            .search(&SearchQuery::new("tag_a"))
            .await
            .unwrap();
        assert_eq!(posts[0].md5, "beef");
        assert_eq!(posts[0].file_ext, "mp4");
        assert_eq!(posts[0].rating, Rating::Explicit);

        let empty = server_with("").await;
        assert!(
            provider(&empty, Site::Rule34)
                .search(&SearchQuery::new("x"))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn safebooru_json_without_file_url_is_rebuilt() {
        let server = server_with(
            r#"[{"directory":"4321","hash":"c0ffee","height":700,"id":77,"image":"c0ffee.png",
                 "rating":"safe","tags":" landscape  sky ","width":1000}]"#,
        )
        .await;
        let p = provider(&server, Site::Safebooru);
        let posts = p.search(&SearchQuery::new("sky")).await.unwrap();
        let post = &posts[0];
        assert_eq!(
            post.file_url,
            format!("{}/images/4321/c0ffee.png", server.uri())
        );
        assert_eq!(
            post.preview_url.as_deref(),
            Some(format!("{}/thumbnails/4321/thumbnail_c0ffee.jpg", server.uri()).as_str())
        );
        assert_eq!(post.file_ext, "png");
        assert_eq!(post.rating, Rating::General);
        assert_eq!(post.tags, vec!["landscape", "sky"]);
    }

    #[tokio::test]
    async fn xml_fallback_attribute_style() {
        let server = server_with(
            r#"<?xml version="1.0" encoding="UTF-8"?><posts count="2" offset="0">
               <post id="1" md5="aa" file_url="//cdn.test/images/1/aa.gif" rating="q"
                     tags=" a b " width="10" height="20" source="https://src.test/?a=1&amp;b=2"/>
               <post id="2" md5="bb" rating="s" tags="c"/>
               </posts>"#,
        )
        .await;
        let posts = provider(&server, Site::Safebooru)
            .search(&SearchQuery::new("a"))
            .await
            .unwrap();
        // The second post has no file and is skipped.
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].file_url, "https://cdn.test/images/1/aa.gif");
        assert_eq!(posts[0].rating, Rating::Questionable);
        assert_eq!(
            posts[0].source.as_deref(),
            Some("https://src.test/?a=1&b=2")
        );
    }

    #[tokio::test]
    async fn xml_fallback_child_element_style() {
        let server = server_with(
            r#"<posts count="1" offset="0"><post><id>3</id><md5>CC</md5>
               <file_url>https://img.test/images/x/cc.png</file_url><rating>general</rating>
               <tags>x y</tags><width>5</width><height>6</height></post></posts>"#,
        )
        .await;
        let posts = provider(&server, Site::Gelbooru)
            .search(&SearchQuery::new("x"))
            .await
            .unwrap();
        assert_eq!((posts[0].id, posts[0].md5.as_str()), (3, "cc"));
        assert_eq!(posts[0].rating, Rating::General);
    }

    #[tokio::test]
    async fn refusals_become_api_errors() {
        for body in [
            r#"<response success="false" reason="Missing authentication"/>"#,
            "Missing authentication. Go to api.rule34.xxx for more information",
            r#"{"success":false,"message":"Missing authentication"}"#,
        ] {
            let server = server_with(body).await;
            let err = provider(&server, Site::Rule34)
                .search(&SearchQuery::new("x"))
                .await
                .unwrap_err();
            match err {
                Error::Api {
                    site,
                    status,
                    message,
                } => {
                    assert_eq!((site, status), (Site::Rule34, 200));
                    assert!(message.contains("Missing authentication"), "{message}");
                }
                other => panic!("unexpected error for {body}: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn malformed_bodies_are_parse_errors() {
        for body in ["<posts><post id=\"1\"></posts>", "[{\"id\": 1,"] {
            let server = server_with(body).await;
            let err = provider(&server, Site::Gelbooru)
                .search(&SearchQuery::new("x"))
                .await
                .unwrap_err();
            assert!(matches!(err, Error::Parse { .. }), "{body}: {err:?}");
        }
    }

    #[tokio::test]
    async fn http_errors_keep_status() {
        let server = MockServer::start().await;
        Mock::given(path("/index.php"))
            .respond_with(ResponseTemplate::new(503).set_body_string("busy"))
            .mount(&server)
            .await;
        let err = provider(&server, Site::Gelbooru)
            .search(&SearchQuery::new("x"))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Api { status: 503, .. }), "{err:?}");
    }

    #[tokio::test]
    async fn query_params_paging_and_credentials() {
        let server = MockServer::start().await;
        Mock::given(path("/index.php"))
            .and(query_param("page", "dapi"))
            .and(query_param("s", "post"))
            .and(query_param("q", "index"))
            .and(query_param("json", "1"))
            .and(query_param("tags", "blue_sky"))
            .and(query_param("pid", "2"))
            .and(query_param("limit", "100"))
            .and(query_param("api_key", "KEY"))
            .and(query_param("user_id", "42"))
            .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/index.php"))
            .and(query_param("tags", "blue_sky id:<500"))
            .and(query_param("pid", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
            .expect(1)
            .mount(&server)
            .await;

        let p = GelbooruFamilyProvider::new(
            Client::new(),
            Site::Gelbooru,
            Engine::Gelbooru,
            &server.uri(),
            Some(("KEY".into(), "42".into())),
        );
        let q = SearchQuery::new("blue_sky").with_limit(5000);
        p.search(&q.clone().with_page(Page::Number(3)))
            .await
            .unwrap();
        p.search(&q.with_page(Page::BeforeId(500))).await.unwrap();
        assert!(!format!("{p:?}").contains("KEY"));
    }

    #[tokio::test]
    async fn legacy_autocomplete_uses_autocomplete_php() {
        // Shape recorded from safebooru.org/autocomplete.php.
        let server = MockServer::start().await;
        Mock::given(path("/autocomplete.php"))
            .and(query_param("q", "blue_e"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"label":"blue_eyeshadow (2509)","value":"blue_eyeshadow"},
                    {"label":"blue_eyes (1400544)","value":"blue_eyes"},
                    {"label":"odd label","value":"blue_eyes_white_dragon"}]"#,
            ))
            .expect(1)
            .mount(&server)
            .await;

        let tags = provider(&server, Site::Safebooru)
            .autocomplete_tags("Blue E", 2)
            .await
            .unwrap();
        let names: Vec<_> = tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["blue_eyes", "blue_eyeshadow"]);
        assert_eq!(tags[0].post_count, 1_400_544);
        assert_eq!(tags[0].category, TagCategory::Unknown);
    }

    #[tokio::test]
    async fn gelbooru_autocomplete_uses_autocomplete2() {
        // Shape recorded from gelbooru.com page=autocomplete2.
        let server = MockServer::start().await;
        Mock::given(path("/index.php"))
            .and(query_param("page", "autocomplete2"))
            .and(query_param("term", "blue_e"))
            .and(query_param("type", "tag_query"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"type":"tag","label":"blue eyes","value":"blue_eyes","post_count":"2937308","category":"tag"},
                    {"type":"tag","label":"blueberry","value":"blueberry","post_count":"4284","category":"tag"},
                    {"type":"tag","label":"blue eyes (artist)","value":"blue_eyes_(artist)","post_count":"7","category":"artist"}]"#,
            ))
            .expect(1)
            .mount(&server)
            .await;

        let tags = provider(&server, Site::Gelbooru)
            .autocomplete_tags("blue_e", 10)
            .await
            .unwrap();
        // `blueberry` does not start with the prefix and is dropped.
        let names: Vec<_> = tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["blue_eyes", "blue_eyes_(artist)"]);
        assert_eq!(tags[0].post_count, 2_937_308);
        assert_eq!(tags[0].category, TagCategory::General);
        assert_eq!(tags[1].category, TagCategory::Artist);
    }

    #[tokio::test]
    async fn tag_info_fills_categories_without_extra_requests() {
        // Shape recorded from safebooru.org with fields=tag_info.
        let server = MockServer::start().await;
        Mock::given(path("/index.php"))
            .and(query_param("s", "post"))
            .and(query_param("fields", "tag_info"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"id":7445396,"md5":"6066fb5973b6bd2b5462a192b06e4104","directory":3938,
                     "image":"5d93.jpg","rating":"general","tags":"1girl akatsuki_no_yona akehata_hikari yona_(akatsuki_no_yona)",
                     "tag_info":{"1girl":{"count":3895834,"type":"tag"},
                                 "akatsuki_no_yona":{"count":295,"type":"copyright"},
                                 "akehata_hikari":{"count":38,"type":"artist"},
                                 "yona_(akatsuki_no_yona)":{"count":100,"type":"character"}}}]"#,
            ))
            .expect(2)
            .mount(&server)
            .await;
        // Any tag-API request would fail the test.
        Mock::given(path("/index.php"))
            .and(query_param("s", "tag"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;

        let p = provider(&server, Site::Safebooru);
        let posts = p.search(&SearchQuery::new("1girl")).await.unwrap();
        let post = &posts[0];
        assert_eq!(post.artist_tags, vec!["akehata_hikari"]);
        assert_eq!(post.character_tags, vec!["yona_(akatsuki_no_yona)"]);
        assert_eq!(post.copyright_tags, vec!["akatsuki_no_yona"]);

        let mut again = p.search(&SearchQuery::new("1girl")).await.unwrap();
        again[0].artist_tags.clear();
        p.resolve_tag_categories(&mut again).await.unwrap();
        assert_eq!(again[0].artist_tags, vec!["akehata_hikari"]);
    }

    #[test]
    fn tag_info_list_form_and_garbage() {
        let list = parse_tag_info(
            r#"[{"tag":"a&amp;b","count":1,"type":"artist"},{"tag":"x","type":4},{"count":1}]"#,
        );
        assert_eq!(
            list,
            vec![
                ("a&b".to_owned(), TagCategory::Artist),
                ("x".to_owned(), TagCategory::Character)
            ]
        );
        assert!(parse_tag_info("not json").is_empty());
        assert!(parse_tag_info("42").is_empty());
    }

    #[tokio::test]
    async fn rule34_json_string_refusal() {
        // Exact body api.rule34.xxx sends without an API key.
        let server =
            server_with(r#""Missing authentication. Go to api.rule34.xxx for more information""#)
                .await;
        let err = provider(&server, Site::Rule34)
            .search(&SearchQuery::new("x"))
            .await
            .unwrap_err();
        match err {
            Error::Api { message, .. } => {
                assert!(message.starts_with("Missing authentication"), "{message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn tag_categories_resolve_once_and_are_cached() {
        let server = server_with(
            r#"[{"id":1,"md5":"a","file_url":"https://x.test/1.png","rating":"s",
                 "tags":"artist_x hatsune_miku vocaloid 1girl"}]"#,
        )
        .await;
        Mock::given(path("/index.php"))
            .and(query_param("s", "tag"))
            .and(query_param("names", "1girl artist_x hatsune_miku vocaloid"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"@attributes":{"count":3},"tag":[
                    {"id":1,"name":"artist_x","count":5,"type":1,"ambiguous":0},
                    {"id":2,"name":"hatsune_miku","count":9,"type":4,"ambiguous":0},
                    {"id":3,"name":"vocaloid","count":9,"type":3,"ambiguous":0}]}"#,
            ))
            .expect(1)
            .mount(&server)
            .await;

        let p = provider(&server, Site::Gelbooru);
        let mut posts = p.search(&SearchQuery::new("1girl")).await.unwrap();
        p.resolve_tag_categories(&mut posts).await.unwrap();
        assert_eq!(posts[0].artist_tags, vec!["artist_x"]);
        assert_eq!(posts[0].character_tags, vec!["hatsune_miku"]);
        assert_eq!(posts[0].copyright_tags, vec!["vocaloid"]);

        // Every tag is cached now, including `1girl` that the API left out:
        // no second tag request (the mock expects exactly one).
        let mut again = p.search(&SearchQuery::new("1girl")).await.unwrap();
        p.resolve_tag_categories(&mut again).await.unwrap();
        assert_eq!(again[0].artist_tags, vec!["artist_x"]);
    }

    #[test]
    fn rating_words_and_letters() {
        assert_eq!(rating_from_text(Some("safe")), Rating::General);
        assert_eq!(rating_from_text(Some("s")), Rating::General);
        assert_eq!(rating_from_text(Some("Sensitive")), Rating::Sensitive);
        assert_eq!(rating_from_text(Some("e")), Rating::Explicit);
        assert_eq!(rating_from_text(None), Rating::Explicit);
    }
}
