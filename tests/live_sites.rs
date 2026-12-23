//! Talks to the real yande.re, e926.net and rule34video.com. Skipped by
//! default; run with `cargo test --test live_sites -- --ignored`.

use booru_dl::core::config::Config;
use booru_dl::core::http::build_client;
use booru_dl::core::models::Site;
use booru_dl::core::providers::{BooruProvider, SearchQuery, build_provider};
use booru_dl::core::ratelimit::RateLimiters;
use std::sync::Arc;

fn provider(site: Site) -> booru_dl::core::Result<Arc<dyn BooruProvider>> {
    let config = Config::default();
    let client = build_client(&config)?;
    build_provider(site, &config, client, &RateLimiters::from_config(&config))
}

#[tokio::test]
#[ignore = "needs network access"]
async fn yandere_search_and_autocomplete() {
    let p = provider(Site::Yandere).unwrap();
    let posts = p
        .search(&SearchQuery::new("rating:s").with_limit(3))
        .await
        .unwrap();
    assert!(!posts.is_empty());
    assert!(
        posts
            .iter()
            .all(|p| p.md5.len() == 32 && p.file_url.starts_with("https://"))
    );
    let tags = p.autocomplete_tags("blue_e", 5).await.unwrap();
    assert!(
        tags.iter().all(|t| t.name.starts_with("blue_e")),
        "{tags:?}"
    );
}

#[tokio::test]
#[ignore = "needs network access"]
async fn e926_search_categories_and_autocomplete() {
    let p = provider(Site::E926).unwrap();
    let mut posts = p
        .search(&SearchQuery::new("fox").with_limit(3))
        .await
        .unwrap();
    assert!(!posts.is_empty());
    assert!(
        posts
            .iter()
            .all(|p| p.md5.len() == 32 && !p.tags.is_empty())
    );
    p.resolve_tag_categories(&mut posts).await.unwrap();
    assert!(
        posts
            .iter()
            .any(|p| !p.copyright_tags.is_empty() || !p.artist_tags.is_empty())
    );
    let tags = p.autocomplete_tags("blue_e", 5).await.unwrap();
    assert!(!tags.is_empty());
}

#[tokio::test]
#[ignore = "needs network access"]
async fn rule34video_listing_page_and_link() {
    let p = provider(Site::Rule34Video).unwrap();
    let mut posts = p.search(&SearchQuery::new("")).await.unwrap();
    assert!(posts.len() >= 10, "{}", posts.len());
    posts.truncate(1);
    p.resolve_tag_categories(&mut posts).await.unwrap();
    assert!(!posts[0].tags.is_empty(), "{:?}", posts[0]);
    let file = p.resolve_file_url(&posts[0]).await.unwrap().unwrap();
    assert!(file.contains("get_file"), "{file}");
}
