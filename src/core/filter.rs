//! Rating and blacklist filtering, applied to search results before they
//! are shown or queued.
//!
//! Blacklist entry syntax, case-insensitive:
//! - `ai_generated`: posts with this tag.
//! - `animated sound`: posts with every listed tag.
//! - `*_(cosplay)`: `*` matches any run of characters.

use std::collections::HashSet;

use crate::core::config::Config;
use crate::core::models::{Post, Rating, Site};

/// One tag pattern of a blacklist entry.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pattern {
    Exact(String),
    Glob(String),
}

impl Pattern {
    fn new(tag: &str) -> Self {
        if tag.contains('*') {
            Pattern::Glob(tag.to_owned())
        } else {
            Pattern::Exact(tag.to_owned())
        }
    }

    fn matches(&self, tags: &HashSet<String>) -> bool {
        match self {
            Pattern::Exact(tag) => tags.contains(tag),
            Pattern::Glob(glob) => tags.iter().any(|t| glob_match(glob, t)),
        }
    }
}

/// A blacklist: a post is blocked if any entry matches it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Blacklist {
    /// Each entry blocks a post when all its patterns match.
    entries: Vec<Vec<Pattern>>,
}

impl Blacklist {
    /// Builds a blacklist from entry strings. Blank entries are ignored.
    pub fn new<I, S>(entries: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let entries = entries
            .into_iter()
            .map(|entry| {
                entry
                    .as_ref()
                    .split_whitespace()
                    .map(|tag| Pattern::new(&tag.to_lowercase()))
                    .collect::<Vec<_>>()
            })
            .filter(|patterns| !patterns.is_empty())
            .collect();
        Self { entries }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// True if any entry matches the post's tags.
    pub fn matches(&self, post: &Post) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let tags = post_tags(post);
        self.entries
            .iter()
            .any(|patterns| patterns.iter().all(|p| p.matches(&tags)))
    }
}

/// Every tag of the post, lowercased, categorized tags included.
fn post_tags(post: &Post) -> HashSet<String> {
    post.tags
        .iter()
        .chain(&post.artist_tags)
        .chain(&post.character_tags)
        .chain(&post.copyright_tags)
        .map(|t| t.to_lowercase())
        .collect()
}

/// `*` matches any run of characters, including none.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    // Position after the last `*` seen, and the text index it was tried at.
    let mut backtrack: Option<(usize, usize)> = None;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            pi += 1;
            backtrack = Some((pi, ti));
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((star_pi, star_ti)) = backtrack {
            pi = star_pi;
            ti = star_ti + 1;
            backtrack = Some((star_pi, star_ti + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Why a post was filtered out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    Rating,
    Blacklist,
}

/// Results of [`PostFilter::apply`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterOutcome {
    pub kept: Vec<Post>,
    pub rejected_by_rating: usize,
    pub rejected_by_blacklist: usize,
}

/// Rating toggles, Safe Mode, and global plus per-site blacklists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostFilter {
    /// Indexed like [`Rating::ALL`].
    allowed_ratings: [bool; 4],
    blacklist: Blacklist,
}

impl PostFilter {
    /// The filter for `site` under the current settings.
    pub fn from_config(config: &Config, site: Site) -> Self {
        let allowed_ratings = Rating::ALL.map(|r| config.rating_allowed(r));
        let site_blacklist = config.site(site).blacklist;
        let blacklist = Blacklist::new(config.blacklist.iter().chain(&site_blacklist));
        Self {
            allowed_ratings,
            blacklist,
        }
    }

    /// A filter that allows the given ratings and blocks `blacklist`.
    pub fn new(allowed: &[Rating], blacklist: Blacklist) -> Self {
        Self {
            allowed_ratings: Rating::ALL.map(|r| allowed.contains(&r)),
            blacklist,
        }
    }

    pub fn rating_allowed(&self, rating: Rating) -> bool {
        Rating::ALL
            .iter()
            .position(|&r| r == rating)
            .is_some_and(|i| self.allowed_ratings[i])
    }

    /// `None` if the post passes, otherwise why it does not.
    pub fn check(&self, post: &Post) -> Option<Rejection> {
        if !self.rating_allowed(post.rating) {
            Some(Rejection::Rating)
        } else if self.blacklist.matches(post) {
            Some(Rejection::Blacklist)
        } else {
            None
        }
    }

    pub fn allows(&self, post: &Post) -> bool {
        self.check(post).is_none()
    }

    /// Splits `posts` into the ones that pass and counts of the rest.
    pub fn apply(&self, posts: Vec<Post>) -> FilterOutcome {
        let mut outcome = FilterOutcome::default();
        for post in posts {
            match self.check(&post) {
                None => outcome.kept.push(post),
                Some(Rejection::Rating) => outcome.rejected_by_rating += 1,
                Some(Rejection::Blacklist) => outcome.rejected_by_blacklist += 1,
            }
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(id: u64, rating: Rating, tags: &[&str]) -> Post {
        Post {
            id,
            md5: String::new(),
            file_url: "https://x.test/a.png".into(),
            preview_url: None,
            file_ext: "png".into(),
            rating,
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            artist_tags: vec![],
            character_tags: vec![],
            copyright_tags: vec![],
            width: 1,
            height: 1,
            file_size: None,
            source_site: Site::Danbooru,
            source: None,
        }
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("*", ""));
        assert!(glob_match("*_(cosplay)", "hatsune_miku_(cosplay)"));
        assert!(glob_match("ai_*", "ai_generated"));
        assert!(glob_match("a*b*c", "axxbyyc"));
        assert!(glob_match("a*b*c", "abcbc"));
        assert!(!glob_match("a*b*c", "axxbyy"));
        assert!(!glob_match("ai_*", "fai_generated"));
        assert!(glob_match("exact", "exact"));
        assert!(!glob_match("exact", "exactly"));
    }

    #[test]
    fn single_tag_and_combo_entries() {
        let bl = Blacklist::new(["AI_Generated", "animated sound", "  ", "*_(cosplay)"]);
        assert!(bl.matches(&post(1, Rating::General, &["ai_generated", "1girl"])));
        assert!(bl.matches(&post(2, Rating::General, &["animated", "sound", "x"])));
        assert!(!bl.matches(&post(3, Rating::General, &["animated"])));
        assert!(bl.matches(&post(4, Rating::General, &["miku_(cosplay)"])));
        assert!(!bl.matches(&post(5, Rating::General, &["landscape"])));
        assert!(!Blacklist::new(Vec::<String>::new()).matches(&post(6, Rating::General, &["x"])));
    }

    #[test]
    fn categorized_tags_are_checked_too() {
        let mut p = post(1, Rating::General, &[]);
        p.artist_tags = vec!["Banned_Artist".into()];
        assert!(Blacklist::new(["banned_artist"]).matches(&p));
    }

    #[test]
    fn from_config_merges_blacklists_and_honors_safe_mode() {
        let mut config = Config {
            blacklist: vec!["global_tag".into()],
            safe_mode: true,
            ..Config::default()
        };
        config.ratings.set(Rating::Explicit, true);
        config.site_mut(Site::Gelbooru).blacklist = vec!["gelbooru_only".into()];

        let gel = PostFilter::from_config(&config, Site::Gelbooru);
        let dan = PostFilter::from_config(&config, Site::Danbooru);
        let only = post(1, Rating::General, &["gelbooru_only"]);
        assert_eq!(gel.check(&only), Some(Rejection::Blacklist));
        assert!(dan.allows(&only));
        assert_eq!(
            dan.check(&post(2, Rating::General, &["global_tag"])),
            Some(Rejection::Blacklist)
        );
        // Safe Mode wins over the Explicit toggle.
        assert_eq!(
            dan.check(&post(3, Rating::Explicit, &[])),
            Some(Rejection::Rating)
        );

        config.safe_mode = false;
        assert!(
            PostFilter::from_config(&config, Site::Danbooru).allows(&post(
                3,
                Rating::Explicit,
                &[]
            ))
        );
    }

    #[test]
    fn apply_counts_rejections() {
        let filter = PostFilter::new(
            &[Rating::General, Rating::Sensitive],
            Blacklist::new(["bad"]),
        );
        let outcome = filter.apply(vec![
            post(1, Rating::General, &["ok"]),
            post(2, Rating::Explicit, &["ok"]),
            post(3, Rating::Sensitive, &["bad"]),
            post(4, Rating::Questionable, &["bad"]),
            post(5, Rating::Sensitive, &[]),
        ]);
        let ids: Vec<u64> = outcome.kept.iter().map(|p| p.id).collect();
        assert_eq!(ids, [1, 5]);
        // Rating is checked first, so post 4 counts as a rating rejection.
        assert_eq!(outcome.rejected_by_rating, 2);
        assert_eq!(outcome.rejected_by_blacklist, 1);
    }
}
