//! rule34video.com, which has no API: listings and video pages are read as
//! HTML, the way a browser would.
//!
//! Only paths the site's robots.txt allows are requested: `/latest-updates/`,
//! `/tags/<slug>/`, `/categories/<slug>/`, `/models/<slug>/` and video pages,
//! with page numbers as path segments. Site search (`/search/`) is not used.
//!
//! A search returns one listing page with no tags. [`resolve_tag_categories`]
//! reads each video page to fill them in, and [`resolve_file_url`] reads it
//! again right before a download, because the file links carry a token that
//! expires.
//!
//! [`resolve_tag_categories`]: BooruProvider::resolve_tag_categories
//! [`resolve_file_url`]: BooruProvider::resolve_file_url

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Client;
use scraper::{ElementRef, Html, Selector};

use crate::core::error::{Error, Result};
use crate::core::http::send_for_text;
use crate::core::models::{Post, Rating, Site};
use crate::core::providers::{BooruProvider, Page, SearchQuery, TagSuggestion};
use crate::core::ratelimit::{RetryPolicy, TokenBucket};

const SITE: Site = Site::Rule34Video;
/// Videos on one listing page.
const PAGE_SIZE: u32 = 24;
/// KVS player variables that hold file links, lowest quality first.
const FLASHVAR_KEYS: [&str; 6] = [
    "video_url",
    "video_alt_url",
    "video_alt_url2",
    "video_alt_url3",
    "video_alt_url4",
    "video_alt_url5",
];

/// Client for rule34video.com.
#[derive(Debug)]
pub struct Rule34VideoProvider {
    client: Client,
    base_url: String,
    limiter: Option<Arc<TokenBucket>>,
    retry: RetryPolicy,
}

/// What a search asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// A listing path such as `/tags/blue-hair/`, without the page number.
    Listing(String),
    /// One video page.
    Video(String),
}

/// What one video page says about the video.
#[derive(Debug, Default, PartialEq, Eq)]
struct VideoPage {
    id: Option<u64>,
    title: Option<String>,
    preview_url: Option<String>,
    tags: Vec<String>,
    artists: Vec<String>,
    categories: Vec<String>,
    /// `(height, url)` for each quality offered.
    files: Vec<(u32, String)>,
}

impl VideoPage {
    fn best_file(&self) -> Option<&str> {
        self.files
            .iter()
            .max_by_key(|(quality, _)| *quality)
            .map(|(_, url)| url.as_str())
    }

    /// Copies tags and categories into `post`.
    fn fill(&self, post: &mut Post) {
        let mut tags = self.tags.clone();
        for extra in self.categories.iter().chain(&self.artists) {
            if !tags.contains(extra) {
                tags.push(extra.clone());
            }
        }
        post.tags = tags;
        post.artist_tags = self.artists.clone();
        if post.preview_url.is_none() {
            post.preview_url = self.preview_url.clone();
        }
    }
}

impl Rule34VideoProvider {
    pub fn new(client: Client, base_url: &str) -> Self {
        Self {
            client,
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

    async fn get(&self, url: &str) -> Result<String> {
        let request = self.client.get(url);
        send_for_text(SITE, self.limiter.as_deref(), &self.retry, request).await
    }

    fn unsupported(message: impl Into<String>) -> Error {
        Error::UnsupportedQuery {
            site: SITE,
            message: message.into(),
        }
    }

    /// Reads the search text: empty for the newest videos, one tag,
    /// `category:<name>`, `artist:<name>`, or a rule34video.com URL.
    fn target(&self, tags: &str) -> Result<Target> {
        let text = tags.trim();
        if text.is_empty() {
            return Ok(Target::Listing("/latest-updates/".into()));
        }
        if text.starts_with("http://") || text.starts_with("https://") {
            return self.target_from_url(text);
        }
        if text.split_whitespace().count() > 1 {
            return Err(Self::unsupported(
                "search one tag, category:<name> or artist:<name> at a time",
            ));
        }
        let (prefix, name) = match text.split_once(':') {
            Some(("category", name)) => ("/categories/", name),
            Some(("artist", name)) => ("/models/", name),
            Some(_) => {
                return Err(Self::unsupported(format!(
                    "`{text}`: the only prefixes are category: and artist:"
                )));
            }
            None => ("/tags/", text),
        };
        let slug = slug(name).ok_or_else(|| Self::unsupported(format!("`{text}` is not a tag")))?;
        Ok(Target::Listing(format!("{prefix}{slug}/")))
    }

    fn target_from_url(&self, text: &str) -> Result<Target> {
        let url = reqwest::Url::parse(text)
            .map_err(|_| Self::unsupported(format!("`{text}` is not a valid URL")))?;
        let base = reqwest::Url::parse(&self.base_url).ok();
        let same_host = base
            .as_ref()
            .and_then(reqwest::Url::host_str)
            .map(strip_www)
            == url.host_str().map(strip_www);
        if !same_host {
            return Err(Self::unsupported(format!(
                "`{text}` is not a rule34video.com link"
            )));
        }
        let segments: Vec<&str> = url
            .path_segments()
            .map(|s| s.filter(|seg| !seg.is_empty()).collect())
            .unwrap_or_default();
        match segments.as_slice() {
            ["video", id, slug, ..] if id.parse::<u64>().is_ok() => {
                Ok(Target::Video(format!("/video/{id}/{slug}/")))
            }
            ["latest-updates", ..] => Ok(Target::Listing("/latest-updates/".into())),
            [kind @ ("tags" | "categories" | "models"), name, ..] => {
                let slug = slug(name)
                    .ok_or_else(|| Self::unsupported(format!("`{text}` is not a listing")))?;
                Ok(Target::Listing(format!("/{kind}/{slug}/")))
            }
            _ => Err(Self::unsupported(format!(
                "`{text}`: use a video, tag, category, artist or latest-updates link"
            ))),
        }
    }

    fn absolute(&self, url: &str) -> String {
        if url.starts_with("http://") || url.starts_with("https://") {
            url.to_owned()
        } else if let Some(rest) = url.strip_prefix("//") {
            format!("https://{rest}")
        } else {
            format!("{}/{}", self.base_url, url.trim_start_matches('/'))
        }
    }

    /// A page link on this site, moved onto `base_url`, so a mirror set in
    /// Settings is used for every page. File links are not moved: they may
    /// live on another host.
    fn site_link(&self, url: &str) -> String {
        match reqwest::Url::parse(url) {
            Ok(parsed) => {
                let mut path = parsed.path().to_owned();
                if let Some(query) = parsed.query() {
                    path.push('?');
                    path.push_str(query);
                }
                format!("{}{path}", self.base_url)
            }
            Err(_) => self.absolute(url),
        }
    }

    /// The video page for `post`.
    fn page_url(&self, post: &Post) -> Option<String> {
        [post.source.as_deref(), Some(post.file_url.as_str())]
            .into_iter()
            .flatten()
            .find(|u| u.contains("/video/"))
            .map(|u| self.site_link(u))
    }

    async fn video_page(&self, url: &str) -> Result<VideoPage> {
        self.video_page_opt(url)
            .await?
            .ok_or_else(|| Error::Parse {
                site: SITE,
                message: format!("video not found: {url}"),
            })
    }

    /// Like [`Self::video_page`], but a 404 means the video was removed and
    /// gives `None` instead of an error.
    async fn video_page_opt(&self, url: &str) -> Result<Option<VideoPage>> {
        let html = match self.get(url).await {
            Ok(html) => html,
            Err(Error::Api { status: 404, .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        parse_video_page(&html)
            .map(Some)
            .map_err(|message| Error::Parse {
                site: SITE,
                message,
            })
    }

    fn post_from_page(&self, url: &str, page: &VideoPage) -> Option<Post> {
        let id = page.id.or_else(|| video_id(url))?;
        let mut post = Post {
            id,
            md5: String::new(),
            file_url: url.to_owned(),
            preview_url: None,
            file_ext: "mp4".into(),
            rating: Rating::Explicit,
            tags: Vec::new(),
            artist_tags: Vec::new(),
            character_tags: Vec::new(),
            copyright_tags: Vec::new(),
            width: 0,
            height: 0,
            file_size: None,
            source_site: SITE,
            source: Some(url.to_owned()),
        };
        page.fill(&mut post);
        Some(post)
    }
}

#[async_trait]
impl BooruProvider for Rule34VideoProvider {
    fn site(&self) -> Site {
        SITE
    }

    fn max_limit(&self) -> u32 {
        PAGE_SIZE
    }

    fn supports_id_paging(&self) -> bool {
        false
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<Post>> {
        let page = match query.page {
            Page::Number(n) => n.max(1),
            Page::BeforeId(_) => {
                return Err(Self::unsupported("listings can only be paged by number"));
            }
        };
        match self.target(&query.normalized_tags())? {
            Target::Video(path) => {
                if page > 1 {
                    return Ok(Vec::new());
                }
                let url = self.absolute(&path);
                let video = self.video_page(&url).await?;
                Ok(self.post_from_page(&url, &video).into_iter().collect())
            }
            Target::Listing(path) => {
                let path = if page > 1 {
                    format!("{path}{page}/")
                } else {
                    path
                };
                // A missing tag, category or artist page is the site's 404;
                // treat it as a search with no results.
                let html = match self.get(&self.absolute(&path)).await {
                    Ok(html) => html,
                    Err(Error::Api { status: 404, .. }) => return Ok(Vec::new()),
                    Err(e) => return Err(e),
                };
                Ok(parse_listing(&html)
                    .map_err(|message| Error::Parse {
                        site: SITE,
                        message,
                    })?
                    .into_iter()
                    .map(|card| card.into_post(self))
                    .collect())
            }
        }
    }

    /// The site offers no tag autocomplete that robots.txt allows.
    async fn autocomplete_tags(&self, _prefix: &str, _limit: u32) -> Result<Vec<TagSuggestion>> {
        Ok(Vec::new())
    }

    /// Reads the video page of every post that has no tags yet.
    async fn resolve_tag_categories(&self, posts: &mut [Post]) -> Result<()> {
        for post in posts.iter_mut().filter(|p| p.tags.is_empty()) {
            let Some(url) = self.page_url(post) else {
                continue;
            };
            // A video removed since the listing was fetched is skipped, not
            // fatal for the rest of the batch.
            if let Some(page) = self.video_page_opt(&url).await? {
                page.fill(post);
            }
        }
        Ok(())
    }

    async fn resolve_file_url(&self, post: &Post) -> Result<Option<String>> {
        let url = self.page_url(post).ok_or_else(|| Error::Parse {
            site: SITE,
            message: format!("post {} has no video page link", post.id),
        })?;
        let page = self.video_page(&url).await?;
        let file = page.best_file().ok_or_else(|| Error::Parse {
            site: SITE,
            message: format!("no download link on {url}; the video may be private or removed"),
        })?;
        Ok(Some(self.absolute(file)))
    }

    async fn fetch_post(&self, id: u64, url: Option<&str>) -> Result<Option<Post>> {
        let Some(url) = url else {
            return Err(Self::unsupported(format!(
                "post {id}: rule34video needs the full video link, e.g. \
                 https://rule34video.com/video/{id}/<title>/"
            )));
        };
        let Target::Video(path) = self.target_from_url(url)? else {
            return Err(Self::unsupported(format!("`{url}` is not a video link")));
        };
        let url = self.absolute(&path);
        let page = self.video_page(&url).await?;
        Ok(self.post_from_page(&url, &page).filter(|p| p.id == id))
    }
}

/// One video card on a listing page.
#[derive(Debug, PartialEq, Eq)]
struct Card {
    id: u64,
    url: String,
    preview_url: Option<String>,
}

impl Card {
    fn into_post(self, provider: &Rule34VideoProvider) -> Post {
        let url = provider.site_link(&self.url);
        Post {
            id: self.id,
            md5: String::new(),
            file_url: url.clone(),
            preview_url: self.preview_url.map(|u| provider.absolute(&u)),
            file_ext: "mp4".into(),
            rating: Rating::Explicit,
            tags: Vec::new(),
            artist_tags: Vec::new(),
            character_tags: Vec::new(),
            copyright_tags: Vec::new(),
            width: 0,
            height: 0,
            file_size: None,
            source_site: SITE,
            source: Some(url),
        }
    }
}

fn selector(css: &str) -> std::result::Result<Selector, String> {
    Selector::parse(css).map_err(|e| format!("bad selector `{css}`: {e}"))
}

fn text_of(element: ElementRef<'_>) -> String {
    element.text().collect::<Vec<_>>().join(" ")
}

/// Video cards on a listing page. A page with none is an empty result.
fn parse_listing(html: &str) -> std::result::Result<Vec<Card>, String> {
    let doc = Html::parse_document(html);
    let card = selector("a.th[href*=\"/video/\"]")?;
    let thumb = selector("img.thumb")?;
    let mut cards: Vec<Card> = Vec::new();
    for link in doc.select(&card) {
        let Some(url) = link.value().attr("href") else {
            continue;
        };
        let Some(id) = video_id(url) else {
            continue;
        };
        if cards.iter().any(|c| c.id == id) {
            continue;
        }
        let preview_url = link.select(&thumb).next().and_then(|img| {
            ["src", "data-original", "data-rd-jpg"]
                .into_iter()
                .filter_map(|attr| img.value().attr(attr))
                .find(|v| !v.is_empty() && !v.starts_with("data:"))
                .map(str::to_owned)
        });
        cards.push(Card {
            id,
            url: url.to_owned(),
            preview_url,
        });
    }
    Ok(cards)
}

fn parse_video_page(html: &str) -> std::result::Result<VideoPage, String> {
    let doc = Html::parse_document(html);
    let meta = |property: &str| -> std::result::Result<Option<String>, String> {
        let sel = selector(&format!("meta[property=\"{property}\"]"))?;
        Ok(doc
            .select(&sel)
            .next()
            .and_then(|m| m.value().attr("content"))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned))
    };
    let names = |css: &str| -> std::result::Result<Vec<String>, String> {
        let sel = selector(css)?;
        let mut out: Vec<String> = Vec::new();
        for name in doc.select(&sel).filter_map(|e| tag_name(&text_of(e))) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
        Ok(out)
    };

    let title_sel = selector("h1.title_video")?;
    let title = doc
        .select(&title_sel)
        .next()
        .map(|h| text_of(h).split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|t| !t.is_empty())
        .or(meta("og:title")?);

    let mut files = flashvar_files(html);
    let download_sel = selector("a[href*=\"get_file\"][href*=\"download=true\"]")?;
    for link in doc.select(&download_sel) {
        if let (Some(href), Some(quality)) = (link.value().attr("href"), quality(&text_of(link))) {
            files.push((quality, href.to_owned()));
        }
    }

    Ok(VideoPage {
        id: meta("og:url")?.as_deref().and_then(video_id),
        title,
        preview_url: meta("og:image")?,
        tags: names("a.tag_item")?,
        artists: names("a.video_meta_pill[href*=\"/models/\"] span.name")?,
        categories: names("a.video_meta_pill[href*=\"/categories/\"] span")?,
        files,
    })
}

/// File links from the KVS player's `flashvars`: `video_url: '…'` with its
/// `video_url_text: '720p'` label. Obfuscated links (`function/0/…`) are
/// left out.
fn flashvar_files(html: &str) -> Vec<(u32, String)> {
    FLASHVAR_KEYS
        .iter()
        .filter_map(|key| {
            let url = flashvar(html, key)?;
            if !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with('/'))
            {
                return None;
            }
            let label = flashvar(html, &format!("{key}_text")).unwrap_or_default();
            let quality = quality(&label).or_else(|| quality(&url)).unwrap_or(0);
            Some((quality, url))
        })
        .collect()
}

/// The single-quoted value of `key: '…'`, where `key` is a whole word.
fn flashvar(html: &str, key: &str) -> Option<String> {
    let mut from = 0;
    while let Some(found) = html[from..].find(key) {
        let start = from + found;
        from = start + key.len();
        let whole_word = html[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        let rest = html[from..].trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('\'') else {
            continue;
        };
        if whole_word {
            return rest.split_once('\'').map(|(value, _)| value.to_owned());
        }
    }
    None
}

/// Height from a label like `1080p`, `MP4 720p` or `…_480p.mp4`.
fn quality(text: &str) -> Option<u32> {
    let bytes = text.as_bytes();
    let mut best = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let followed_by_p = bytes.get(i).is_some_and(|b| b.eq_ignore_ascii_case(&b'p'));
            if followed_by_p && let Ok(n) = text[start..i].parse::<u32>() {
                best = best.max(Some(n));
            }
        } else {
            i += 1;
        }
    }
    best
}

/// The numeric ID in a `/video/<id>/…` link.
fn video_id(url: &str) -> Option<u64> {
    let (_, rest) = url.split_once("/video/")?;
    rest.split('/').next()?.parse().ok()
}

/// A displayed tag such as `Huge Breasts` as a booru-style tag:
/// `huge_breasts`.
fn tag_name(text: &str) -> Option<String> {
    let name = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .to_lowercase();
    (!name.is_empty()).then_some(name)
}

/// A tag as the site's URL slug: `blue_hair` → `blue-hair`. `None` if
/// nothing usable is left.
fn slug(name: &str) -> Option<String> {
    let mut out = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_owned();
    (!out.is_empty()).then_some(out)
}

fn strip_www(host: &str) -> &str {
    host.strip_prefix("www.").unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Trimmed from rule34video.com/latest-updates/ (2026-12-23).
    const LISTING: &str = r#"<html><body><div id="custom_list_videos_latest_videos_list_items">
      <div class="item thumb video_1" data-video-card-id="4794167">
        <a data-href="https://rule34video.com/popup-video/4794167/?popup_id=1" class="js-click hidden"></a>
        <a class="th js-open-popup" href="https://rule34video.com/video/4794167/thicc-2b-doggy/" title="Thicc 2B Doggy">
          <div class="img wrap_image" data-preview="https://rule34video.com/get_file/51/x/4794000/4794167/4794167_preview.mp4/">
            <img class="thumb" src="https://rule34video.com/contents/videos_screenshots/4794000/4794167/336x189/3.jpg"
                 data-rd-jpg="https://rule34video.com/contents/videos_screenshots/4794000/4794167/320x180/3.jpg" alt="Thicc 2B Doggy"/>
            <div class="time">3:02</div>
          </div>
          <div class="thumb_title">Thicc 2B Doggy</div>
        </a>
      </div>
      <div class="item thumb video_2" data-video-card-id="4794125">
        <a class="th js-open-popup" href="/video/4794125/slutty-mommy/" title="Two">
          <img class="thumb" src="data:image/gif;base64,R0lGOD" data-original="/contents/videos_screenshots/4794000/4794125/336x189/1.jpg"/>
        </a>
      </div>
    </div></body></html>"#;

    /// Trimmed from a rule34video.com video page (2026-12-23).
    const VIDEO: &str = r#"<html><head>
      <meta property="og:title" content="Thicc 2B Doggy"/>
      <meta property="og:url" content="https://rule34video.com/video/4794167/thicc-2b-doggy/"/>
      <meta property="og:image" content="https://rule34video.com/contents/videos_screenshots/4794000/4794167/preview.jpg"/>
      </head><body>
      <h1 class="title_video">Thicc 2B Doggy</h1>
      <div class="col"><div class="label">Artist</div>
        <a class="item btn_link video_meta_pill" href="https://rule34video.com/models/stardustnsfwtt/">
          <div class="wrap_image"><img src="x.png" alt="Stardustnsfwtt"/></div><span class="name">Stardustnsfwtt</span></a></div>
      <div class="col"><div class="label">Categories</div>
        <a class="item btn_link video_meta_pill" href="https://rule34video.com/categories/3d/"><span>3D</span></a>
        <a class="item btn_link video_meta_pill" href="https://rule34video.com/categories/nier-automata/"><span>Nier Automata</span></a></div>
      <a class="tag_item" href="https://rule34video.com/tags/yorha-2b-nier-automata/">yorha 2b (nier automata)</a>
      <a class="tag_item" href="https://rule34video.com/tags/huge-breasts/">huge  breasts</a>
      <div class="box"><h2 class="title">Top Artists</h2>
        <a href="https://rule34video.com/models/jackerman/" class="item"><div class="name">Jackerman</div></a></div>
      <script>var flashvars = {
        video_id: '4794167', preview_video_url: 'https://rule34video.com/get_file/51/a/p.mp4/',
        video_url: 'https://rule34video.com/get_file/51/a/4794167_360.mp4/?v-acctoken=A', video_url_text: '360p',
        video_alt_url: 'https://rule34video.com/get_file/51/b/4794167_480p.mp4/?v-acctoken=B', video_alt_url_text: '480p',
        video_alt_url2: 'https://rule34video.com/get_file/51/c/4794167_1080p.mp4/?v-acctoken=C', video_alt_url2_text: '1080p',
        video_alt_url3: 'function/0/https://rule34video.com/get_file/51/d/4794167_2160p.mp4/', video_alt_url3_text: '4K'
      };</script></body></html>"#;

    fn provider(base: &str) -> Rule34VideoProvider {
        Rule34VideoProvider::new(Client::new(), base).with_retry(RetryPolicy::none())
    }

    #[test]
    fn listing_cards() {
        let cards = parse_listing(LISTING).unwrap();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].id, 4_794_167);
        assert!(
            cards[0]
                .preview_url
                .as_deref()
                .unwrap()
                .ends_with("336x189/3.jpg")
        );
        assert_eq!(cards[1].url, "/video/4794125/slutty-mommy/");
        assert!(
            cards[1]
                .preview_url
                .as_deref()
                .unwrap()
                .ends_with("336x189/1.jpg")
        );
        assert!(parse_listing("<html></html>").unwrap().is_empty());
    }

    #[test]
    fn video_page_metadata() {
        let page = parse_video_page(VIDEO).unwrap();
        assert_eq!(page.id, Some(4_794_167));
        assert_eq!(page.title.as_deref(), Some("Thicc 2B Doggy"));
        assert_eq!(page.tags, ["yorha_2b_(nier_automata)", "huge_breasts"]);
        assert_eq!(
            page.artists,
            ["stardustnsfwtt"],
            "sidebar artists are ignored"
        );
        assert_eq!(page.categories, ["3d", "nier_automata"]);
        assert_eq!(page.files.len(), 3, "the obfuscated link is left out");
        assert!(
            page.best_file()
                .unwrap()
                .contains("1080p.mp4/?v-acctoken=C")
        );
    }

    #[test]
    fn query_targets() {
        let p = provider("https://rule34video.com");
        let listing = |s: &str| Target::Listing(s.to_owned());
        assert_eq!(p.target("").unwrap(), listing("/latest-updates/"));
        assert_eq!(p.target("Blue_Hair").unwrap(), listing("/tags/blue-hair/"));
        assert_eq!(
            p.target("category:nier_automata").unwrap(),
            listing("/categories/nier-automata/")
        );
        assert_eq!(
            p.target("artist:jackerman").unwrap(),
            listing("/models/jackerman/")
        );
        assert_eq!(
            p.target("https://www.rule34video.com/tags/huge-breasts/3/")
                .unwrap(),
            listing("/tags/huge-breasts/")
        );
        assert_eq!(
            p.target("https://rule34video.com/video/1/x/").unwrap(),
            Target::Video("/video/1/x/".into())
        );
        for bad in [
            "a b",
            "order:new",
            "https://example.com/tags/x/",
            "https://rule34video.com/search/x/",
        ] {
            assert!(
                matches!(p.target(bad), Err(Error::UnsupportedQuery { .. })),
                "{bad}"
            );
        }
    }

    #[test]
    fn helpers() {
        assert_eq!(quality("MP4 1080p"), Some(1080));
        assert_eq!(quality("x_360.mp4"), None);
        assert_eq!(quality("4K"), None);
        assert_eq!(
            flashvar("a_video_url: 'x', video_url: 'y'", "video_url").as_deref(),
            Some("y")
        );
        assert_eq!(slug("  Yorha 2B (Nier) "), Some("yorha-2b-nier".into()));
        assert_eq!(slug("()"), None);
        assert_eq!(video_id("https://h/video/42/t/"), Some(42));
    }

    #[tokio::test]
    async fn search_hydrate_and_resolve() {
        let server = MockServer::start().await;
        Mock::given(path("/tags/huge-breasts/2/"))
            .respond_with(ResponseTemplate::new(200).set_body_string(LISTING))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/video/4794167/thicc-2b-doggy/"))
            .respond_with(ResponseTemplate::new(200).set_body_string(VIDEO))
            .mount(&server)
            .await;
        Mock::given(path("/video/4794125/slutty-mommy/"))
            .respond_with(ResponseTemplate::new(200).set_body_string(VIDEO))
            .mount(&server)
            .await;

        let p = provider(&server.uri());
        let query = SearchQuery::new("huge_breasts").with_page(Page::Number(2));
        let mut posts = p.search(&query).await.unwrap();
        assert_eq!(posts.len(), 2);
        assert_eq!(
            posts[1].file_url,
            format!("{}/video/4794125/slutty-mommy/", server.uri())
        );
        assert!(
            posts
                .iter()
                .all(|p| p.rating == Rating::Explicit && p.md5.is_empty())
        );

        p.resolve_tag_categories(&mut posts).await.unwrap();
        assert_eq!(posts[0].artist_tags, ["stardustnsfwtt"]);
        assert!(posts[0].tags.contains(&"nier_automata".to_owned()));

        let file = p.resolve_file_url(&posts[0]).await.unwrap().unwrap();
        assert!(file.ends_with("1080p.mp4/?v-acctoken=C"), "{file}");

        assert!(p.search(&query.with_page(Page::BeforeId(5))).await.is_err());
    }

    #[tokio::test]
    async fn fetch_post_needs_the_link() {
        let server = MockServer::start().await;
        Mock::given(path("/video/4794167/thicc-2b-doggy/"))
            .respond_with(ResponseTemplate::new(200).set_body_string(VIDEO))
            .mount(&server)
            .await;
        let p = provider(&server.uri());
        assert!(p.fetch_post(4_794_167, None).await.is_err());
        let url = format!("{}/video/4794167/thicc-2b-doggy/", server.uri());
        let post = p.fetch_post(4_794_167, Some(&url)).await.unwrap().unwrap();
        assert_eq!(post.artist_tags, ["stardustnsfwtt"]);
        assert!(post.preview_url.unwrap().ends_with("preview.jpg"));
        assert!(p.fetch_post(1, Some(&url)).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn missing_tag_page_is_an_empty_search() {
        let server = MockServer::start().await;
        Mock::given(path("/tags/no-such-tag/"))
            .respond_with(ResponseTemplate::new(404).set_body_string("<html>404</html>"))
            .mount(&server)
            .await;
        let p = provider(&server.uri());
        let posts = p.search(&SearchQuery::new("no_such_tag")).await.unwrap();
        assert!(posts.is_empty());
    }

    #[tokio::test]
    async fn removed_video_page_is_skipped_while_resolving() {
        let server = MockServer::start().await;
        Mock::given(path("/video/4794167/thicc-2b-doggy/"))
            .respond_with(ResponseTemplate::new(404).set_body_string("gone"))
            .mount(&server)
            .await;
        Mock::given(path("/video/4794125/slutty-mommy/"))
            .respond_with(ResponseTemplate::new(200).set_body_string(VIDEO))
            .mount(&server)
            .await;
        let p = provider(&server.uri());
        let make = |id, slug| Post {
            id,
            md5: String::new(),
            file_url: format!("{}/video/{id}/{slug}/", server.uri()),
            preview_url: None,
            file_ext: "mp4".into(),
            rating: Rating::Explicit,
            tags: Vec::new(),
            artist_tags: Vec::new(),
            character_tags: Vec::new(),
            copyright_tags: Vec::new(),
            width: 0,
            height: 0,
            file_size: None,
            source_site: SITE,
            source: None,
        };
        let mut posts = vec![
            make(4_794_167, "thicc-2b-doggy"),
            make(4_794_125, "slutty-mommy"),
        ];
        p.resolve_tag_categories(&mut posts).await.unwrap();
        assert!(posts[0].tags.is_empty(), "the removed video is left alone");
        assert!(!posts[1].tags.is_empty(), "the rest still resolve");
    }
}
