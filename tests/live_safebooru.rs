//! Talks to the real safebooru.org. Skipped by default; run with
//! `cargo test --test live_safebooru -- --ignored`.

use booru_dl::core::config::Config;
use booru_dl::core::http::build_client;
use booru_dl::core::models::Site;
use booru_dl::core::providers::{SearchQuery, build_provider};
use booru_dl::core::ratelimit::RateLimiters;

#[tokio::test]
#[ignore = "needs network access"]
async fn safebooru_search_categories_and_autocomplete() {
    let config = Config::default();
    let client = build_client(&config).unwrap();
    let provider = build_provider(
        Site::Safebooru,
        &config,
        client,
        &RateLimiters::from_config(&config),
    )
    .unwrap();

    let mut posts = provider
        .search(&SearchQuery::new("sky").with_limit(3))
        .await
        .unwrap();
    assert!(!posts.is_empty());
    for post in &posts {
        assert!(post.file_url.starts_with("https://"), "{}", post.file_url);
        assert_eq!(post.md5.len(), 32);
        assert!(post.tags.iter().any(|t| t == "sky"));
    }
    provider.resolve_tag_categories(&mut posts).await.unwrap();
    assert!(
        posts
            .iter()
            .any(|p| !p.artist_tags.is_empty() || !p.copyright_tags.is_empty()),
        "tag_info should categorize some tags"
    );

    let tags = provider.autocomplete_tags("blue_e", 5).await.unwrap();
    assert_eq!(tags.first().map(|t| t.name.as_str()), Some("blue_eyes"));
}
