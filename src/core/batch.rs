//! Batch & Pool Support: collect many pages of a search, and read text
//! files of queries and post URLs.

use reqwest::Url;
use tokio_util::sync::CancellationToken;

use crate::core::error::{Error, Result};
use crate::core::filter::PostFilter;
use crate::core::models::{Post, Site};
use crate::core::providers::{BooruProvider, Page, SearchQuery};

/// One line of a batch file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchEntry {
    /// A tag search.
    Query(String),
    /// A single post, from its URL. The URL is kept for sites that cannot
    /// look posts up by ID alone (rule34video).
    Post { site: Site, id: u64, url: String },
}

/// A line that could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchLineError {
    /// 1-based line number.
    pub line: usize,
    pub text: String,
}

/// Reads a batch file: one tag query or post URL per line. Blank lines and
/// lines starting with `#` are ignored. URLs of unknown sites are errors.
pub fn parse_batch_text(text: &str) -> (Vec<BatchEntry>, Vec<BatchLineError>) {
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("http://") || line.starts_with("https://") {
            match parse_post_url(line) {
                Some((site, id)) => entries.push(BatchEntry::Post {
                    site,
                    id,
                    url: line.to_owned(),
                }),
                None => errors.push(BatchLineError {
                    line: index + 1,
                    text: line.to_owned(),
                }),
            }
        } else {
            entries.push(BatchEntry::Query(
                line.split_whitespace().collect::<Vec<_>>().join(" "),
            ));
        }
    }
    (entries, errors)
}

/// The site and post ID of a built-in site's post page URL:
///
/// - Danbooru, e621, e926: `/posts/<id>`
/// - Gelbooru and its clones: `index.php?page=post&s=view&id=<id>`
/// - Moebooru sites: `/post/show/<id>`
/// - rule34video: `/video/<id>/<title>/`
pub fn parse_post_url(url: &str) -> Option<(Site, u64)> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let on = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let id_after = |prefix: &[&str]| -> Option<u64> {
        segments
            .strip_prefix(prefix)?
            .first()?
            .split('.')
            .next()?
            .parse()
            .ok()
    };

    let path_style = [
        ("donmai.us", Site::Danbooru, &["posts"][..]),
        ("e621.net", Site::E621, &["posts"][..]),
        ("e926.net", Site::E926, &["posts"][..]),
        ("yande.re", Site::Yandere, &["post", "show"][..]),
        ("konachan.net", Site::Konachan, &["post", "show"][..]),
        ("konachan.com", Site::Konachan, &["post", "show"][..]),
        ("sakugabooru.com", Site::Sakugabooru, &["post", "show"][..]),
        ("rule34video.com", Site::Rule34Video, &["video"][..]),
    ];
    if let Some((_, site, prefix)) = path_style.iter().find(|(domain, ..)| on(domain)) {
        return Some((*site, id_after(prefix)?));
    }

    let site = [
        ("gelbooru.com", Site::Gelbooru),
        ("rule34.xxx", Site::Rule34),
        ("safebooru.org", Site::Safebooru),
        ("xbooru.com", Site::Xbooru),
        ("tbib.org", Site::Tbib),
        ("hypnohub.net", Site::Hypnohub),
    ]
    .into_iter()
    .find(|(domain, _)| on(domain))?
    .1;
    let mut is_post_view = (false, false);
    let mut id = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "page" => is_post_view.0 = value == "post",
            "s" => is_post_view.1 = value == "view",
            "id" => id = value.parse().ok(),
            _ => {}
        }
    }
    (is_post_view == (true, true)).then_some(())?;
    Some((site, id?))
}

/// Limits for [`collect_query`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectOptions {
    /// Most pages to fetch.
    pub max_pages: u32,
    /// Posts per page; clamped by the provider.
    pub per_page: u32,
}

impl Default for CollectOptions {
    fn default() -> Self {
        Self {
            max_pages: 10,
            per_page: SearchQuery::DEFAULT_LIMIT,
        }
    }
}

/// Results of [`collect_query`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectReport {
    /// Posts that passed the filter, with tag categories resolved.
    pub posts: Vec<Post>,
    pub pages_fetched: u32,
    pub rejected_by_rating: usize,
    pub rejected_by_blacklist: usize,
    /// Stopped by the cancel token before the last page.
    pub cancelled: bool,
}

/// Fetches up to `options.max_pages` pages of `tags`, filters them and
/// resolves tag categories, ready for
/// [`DownloadManager::enqueue_posts`](crate::core::downloader::DownloadManager::enqueue_posts).
///
/// After the first page it pages by "posts before the lowest ID seen",
/// which is stable while new posts arrive and not limited by the sites'
/// maximum page number. Queries with an `order:` or `sort:` metatag, and
/// sites without ID paging, use page numbers instead.
///
/// Posts are filtered before tag categories are resolved, which saves
/// lookups, and again after, for sites whose search results carry no tags.
pub async fn collect_query(
    provider: &dyn BooruProvider,
    filter: &PostFilter,
    tags: &str,
    options: CollectOptions,
    cancel: &CancellationToken,
) -> Result<CollectReport> {
    let mut report = CollectReport::default();
    let by_id = provider.supports_id_paging()
        && !tags
            .split_whitespace()
            .any(|t| t.starts_with("order:") || t.starts_with("sort:"));
    let limit = options.per_page.clamp(1, provider.max_limit());
    let mut page = Page::Number(1);

    for number in 1..=options.max_pages {
        if cancel.is_cancelled() {
            report.cancelled = true;
            break;
        }
        let query = SearchQuery::new(tags).with_page(page).with_limit(limit);
        let posts = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                report.cancelled = true;
                break;
            }
            posts = provider.search(&query) => posts,
        };
        let posts = match posts {
            Ok(posts) => posts,
            // Listing sites answer 404 past their last page.
            Err(Error::Api { status: 404, .. }) if number > 1 => break,
            Err(e) => return Err(e),
        };
        report.pages_fetched += 1;
        let count = posts.len();
        let lowest = posts.iter().map(|p| p.id).min();

        let outcome = filter.apply(posts);
        report.rejected_by_rating += outcome.rejected_by_rating;
        report.rejected_by_blacklist += outcome.rejected_by_blacklist;
        let mut kept = outcome.kept;
        provider.resolve_tag_categories(&mut kept).await?;
        let outcome = filter.apply(kept);
        report.rejected_by_rating += outcome.rejected_by_rating;
        report.rejected_by_blacklist += outcome.rejected_by_blacklist;
        report.posts.extend(outcome.kept);

        // A short page is the last one. Listing sites have no page size to
        // compare with, so only an empty page ends them.
        let short = if provider.supports_id_paging() {
            count < usize::try_from(limit).unwrap_or(usize::MAX)
        } else {
            count == 0
        };
        if short {
            break;
        }
        page = match (by_id, lowest) {
            (true, Some(id)) => Page::BeforeId(id),
            _ => Page::Number(number + 1),
        };
    }
    Ok(report)
}

/// One post by ID, with tag categories resolved. `url` is its page, which
/// sites without an ID lookup need.
pub async fn fetch_post(
    provider: &dyn BooruProvider,
    id: u64,
    url: Option<&str>,
) -> Result<Option<Post>> {
    provider.fetch_post(id, url).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::filter::Blacklist;
    use crate::core::models::Rating;
    use crate::core::providers::TagSuggestion;
    use async_trait::async_trait;
    use std::sync::Mutex;

    #[test]
    fn post_urls() {
        assert_eq!(
            parse_post_url("https://danbooru.donmai.us/posts/123?q=x"),
            Some((Site::Danbooru, 123))
        );
        assert_eq!(
            parse_post_url("https://gelbooru.com/index.php?page=post&s=view&id=9"),
            Some((Site::Gelbooru, 9))
        );
        assert_eq!(
            parse_post_url("https://rule34.xxx/index.php?id=5&page=post&s=view"),
            Some((Site::Rule34, 5))
        );
        assert_eq!(
            parse_post_url("https://safebooru.org/index.php?page=post&s=view&id=7"),
            Some((Site::Safebooru, 7))
        );
        assert_eq!(
            parse_post_url("https://safebooru.org/index.php?page=post&s=list"),
            None
        );
        assert_eq!(parse_post_url("https://danbooru.donmai.us/tags/x"), None);
        assert_eq!(parse_post_url("https://example.com/posts/1"), None);
        assert_eq!(parse_post_url("https://notdonmai.us/posts/1"), None);
    }

    #[test]
    fn post_urls_of_newer_sites() {
        let cases = [
            (
                "https://e621.net/posts/6950805?q=fox",
                Some((Site::E621, 6_950_805)),
            ),
            ("https://e926.net/posts/12", Some((Site::E926, 12))),
            (
                "https://yande.re/post/show/1273999",
                Some((Site::Yandere, 1_273_999)),
            ),
            (
                "https://konachan.com/post/show/5/blue-sky",
                Some((Site::Konachan, 5)),
            ),
            (
                "https://www.sakugabooru.com/post/show/77",
                Some((Site::Sakugabooru, 77)),
            ),
            (
                "https://xbooru.com/index.php?page=post&s=view&id=3",
                Some((Site::Xbooru, 3)),
            ),
            (
                "https://tbib.org/index.php?page=post&s=view&id=4",
                Some((Site::Tbib, 4)),
            ),
            (
                "https://hypnohub.net/index.php?page=post&s=view&id=6",
                Some((Site::Hypnohub, 6)),
            ),
            (
                "https://rule34video.com/video/4794167/thicc-2b-doggy/",
                Some((Site::Rule34Video, 4_794_167)),
            ),
            ("https://yande.re/post?tags=x", None),
            ("https://rule34video.com/tags/x/", None),
        ];
        for (url, expected) in cases {
            assert_eq!(parse_post_url(url), expected, "{url}");
        }
    }

    #[test]
    fn batch_text() {
        let text = "# my list\n\n  blue_sky   cloud \nhttps://danbooru.donmai.us/posts/42\nhttps://example.com/x\n";
        let (entries, errors) = parse_batch_text(text);
        assert_eq!(
            entries,
            vec![
                BatchEntry::Query("blue_sky cloud".into()),
                BatchEntry::Post {
                    site: Site::Danbooru,
                    id: 42,
                    url: "https://danbooru.donmai.us/posts/42".into(),
                },
            ]
        );
        assert_eq!(
            errors,
            vec![BatchLineError {
                line: 5,
                text: "https://example.com/x".into()
            }]
        );
    }

    /// Serves posts with IDs counting down from `newest`, recording queries.
    #[derive(Debug)]
    struct FakeProvider {
        newest: u64,
        oldest: u64,
        queries: Mutex<Vec<SearchQuery>>,
        /// False acts like a listing site: page numbers only, no tags in
        /// search results until categories are resolved.
        id_paging: bool,
    }

    fn post(id: u64) -> Post {
        Post {
            id,
            md5: format!("{id:032x}"),
            file_url: format!("https://x.test/{id}.png"),
            preview_url: None,
            file_ext: "png".into(),
            rating: if id % 5 == 0 {
                Rating::Explicit
            } else {
                Rating::General
            },
            tags: if id % 7 == 0 {
                vec!["bad".into()]
            } else {
                vec!["ok".into()]
            },
            artist_tags: vec![],
            character_tags: vec![],
            copyright_tags: vec![],
            width: 1,
            height: 1,
            file_size: None,
            source_site: Site::Safebooru,
            source: None,
        }
    }

    #[async_trait]
    impl BooruProvider for FakeProvider {
        fn site(&self) -> Site {
            Site::Safebooru
        }
        fn max_limit(&self) -> u32 {
            10
        }
        async fn search(&self, query: &SearchQuery) -> Result<Vec<Post>> {
            self.queries.lock().unwrap().push(query.clone());
            let start = match query.page {
                Page::Number(n) => self
                    .newest
                    .saturating_sub(u64::from(n - 1) * u64::from(query.limit)),
                Page::BeforeId(id) => id - 1,
            };
            if let Some(id) = query.tags.strip_prefix("id:") {
                let id: u64 = id.parse().unwrap();
                return Ok(vec![post(id)]);
            }
            let posts = (self.oldest..=start)
                .rev()
                .take(query.limit as usize)
                .map(post);
            if self.id_paging {
                Ok(posts.collect())
            } else {
                // Short pages mid-listing; tags come later.
                Ok(posts
                    .skip(1)
                    .map(|mut p| {
                        p.tags.clear();
                        p
                    })
                    .collect())
            }
        }
        fn supports_id_paging(&self) -> bool {
            self.id_paging
        }
        async fn resolve_tag_categories(&self, posts: &mut [Post]) -> Result<()> {
            for p in posts.iter_mut().filter(|p| p.tags.is_empty()) {
                p.tags = post(p.id).tags;
            }
            Ok(())
        }
        async fn autocomplete_tags(&self, _: &str, _: u32) -> Result<Vec<TagSuggestion>> {
            Ok(vec![])
        }
    }

    fn fake(newest: u64, oldest: u64) -> FakeProvider {
        FakeProvider {
            newest,
            oldest,
            queries: Mutex::new(vec![]),
            id_paging: true,
        }
    }

    #[tokio::test]
    async fn collects_pages_by_id_and_filters() {
        let provider = fake(100, 76); // 25 posts: pages of 10, 10, 5
        let filter = PostFilter::new(&[Rating::General], Blacklist::new(["bad"]));
        let options = CollectOptions {
            max_pages: 10,
            per_page: 50,
        };
        let report = collect_query(&provider, &filter, "ok", options, &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(report.pages_fetched, 3);
        let pages: Vec<Page> = provider
            .queries
            .lock()
            .unwrap()
            .iter()
            .map(|q| q.page)
            .collect();
        assert_eq!(
            pages,
            vec![Page::Number(1), Page::BeforeId(91), Page::BeforeId(81)]
        );
        // 100,95,90,85,80 explicit; 98,91,84,77 blacklisted.
        assert_eq!(report.rejected_by_rating, 5);
        assert_eq!(report.rejected_by_blacklist, 4);
        assert_eq!(report.posts.len(), 25 - 9);
    }

    #[tokio::test]
    async fn order_metatag_uses_page_numbers_and_max_pages() {
        let provider = fake(1000, 1);
        let filter = PostFilter::new(&Rating::ALL, Blacklist::default());
        let options = CollectOptions {
            max_pages: 2,
            per_page: 10,
        };
        let report = collect_query(
            &provider,
            &filter,
            "ok order:score",
            options,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let pages: Vec<Page> = provider
            .queries
            .lock()
            .unwrap()
            .iter()
            .map(|q| q.page)
            .collect();
        assert_eq!(pages, vec![Page::Number(1), Page::Number(2)]);
        assert_eq!(report.posts.len(), 20);
    }

    #[tokio::test]
    async fn cancelled_collection_stops() {
        let provider = fake(1000, 1);
        let filter = PostFilter::new(&Rating::ALL, Blacklist::default());
        let cancel = CancellationToken::new();
        cancel.cancel();
        let report = collect_query(&provider, &filter, "ok", CollectOptions::default(), &cancel)
            .await
            .unwrap();
        assert!(report.cancelled);
        assert_eq!(report.pages_fetched, 0);
    }

    #[tokio::test]
    async fn fetch_post_by_id() {
        let provider = fake(10, 1);
        let post = fetch_post(&provider, 3, None).await.unwrap().unwrap();
        assert_eq!(post.id, 3);
    }

    #[tokio::test]
    async fn listing_sites_page_by_number_and_filter_after_resolving() {
        let mut provider = fake(30, 1);
        provider.id_paging = false;
        let filter = PostFilter::new(&Rating::ALL, Blacklist::new(["bad"]));
        let options = CollectOptions {
            max_pages: 10,
            per_page: 10,
        };
        let report = collect_query(&provider, &filter, "x", options, &CancellationToken::new())
            .await
            .unwrap();
        let pages: Vec<Page> = provider
            .queries
            .lock()
            .unwrap()
            .iter()
            .map(|q| q.page)
            .collect();
        // Pages 1-3 hold 9 posts each (short, but not the end); page 4 is empty.
        assert_eq!(pages, (1..=4).map(Page::Number).collect::<Vec<_>>());
        // 29..=1 minus 30, 20, 10 (skipped by the fake): 27 posts, of
        // which 28, 21, 14, 7 get "bad" only once resolved.
        assert_eq!(report.rejected_by_blacklist, 4);
        assert_eq!(report.posts.len(), 27 - 4);
    }
}
