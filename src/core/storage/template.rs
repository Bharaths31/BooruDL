//! Deterministic download paths from templates such as
//! `{base_dir}/{site}/{rating}/{artist}/{id}_{md5}.{ext}`.
//!
//! Every rendered path stays inside the base folder: token values and
//! literals are sanitized per path component, so no value can add a folder
//! or climb out with `..`.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::core::error::{Error, Result};
use crate::core::models::Post;
use crate::core::storage::sanitize::{sanitize_component, sanitize_filename};

/// The template used when the user has not set one.
pub const DEFAULT_TEMPLATE: &str = "{base_dir}/{site}/{rating}/{artist}/{id}_{md5}.{ext}";

/// Joins several tags of one kind, e.g. two artists.
const MULTI_VALUE_SEPARATOR: &str = "+";

/// A placeholder in a template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    BaseDir,
    Site,
    Rating,
    Artist,
    Character,
    Copyright,
    Id,
    Md5,
    Ext,
    Query,
}

impl Token {
    pub const ALL: [Token; 10] = [
        Token::BaseDir,
        Token::Site,
        Token::Rating,
        Token::Artist,
        Token::Character,
        Token::Copyright,
        Token::Id,
        Token::Md5,
        Token::Ext,
        Token::Query,
    ];

    /// The name between the braces.
    pub const fn name(self) -> &'static str {
        match self {
            Token::BaseDir => "base_dir",
            Token::Site => "site",
            Token::Rating => "rating",
            Token::Artist => "artist",
            Token::Character => "character",
            Token::Copyright => "copyright",
            Token::Id => "id",
            Token::Md5 => "md5",
            Token::Ext => "ext",
            Token::Query => "query",
        }
    }

    /// Text used when the post has no value for this token.
    const fn fallback(self) -> &'static str {
        match self {
            Token::BaseDir => "",
            Token::Site => "unknown_site",
            Token::Rating => "unknown_rating",
            Token::Artist => "unknown_artist",
            Token::Character => "unknown_character",
            Token::Copyright => "unknown_copyright",
            Token::Id => "unknown_id",
            Token::Md5 => "unknown_md5",
            Token::Ext => "bin",
            Token::Query => "no_query",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Token::ALL.into_iter().find(|t| t.name() == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Literal(String),
    Token(Token),
}

/// A parsed, validated path template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathTemplate {
    source: String,
    /// One entry per path component; the last one is the file name.
    /// A leading `{base_dir}` component is removed during parsing.
    segments: Vec<Vec<Piece>>,
}

/// The values a template is rendered with.
#[derive(Debug, Clone, Copy)]
pub struct TemplateContext<'a> {
    pub base_dir: &'a Path,
    pub post: &'a Post,
    /// The search query the post was queued from, if any.
    pub query: Option<&'a str>,
}

impl PathTemplate {
    /// Parses `source`.
    ///
    /// Rules:
    /// - Components are separated by `/`; none may be empty.
    /// - `{base_dir}` may only appear as the whole first component. Without
    ///   it, paths are still placed under the base folder.
    /// - Unknown tokens and unbalanced braces are errors.
    /// - At least one component must follow `{base_dir}`.
    pub fn parse(source: &str) -> Result<Self> {
        let trimmed = source.trim();
        if trimmed.is_empty() {
            return Err(Error::Template("template is empty".into()));
        }

        let mut segments = Vec::new();
        for (index, raw) in trimmed.split('/').enumerate() {
            if raw.is_empty() {
                return Err(Error::Template(format!(
                    "empty folder name at position {} (check for `//` or a leading or trailing `/`)",
                    index + 1
                )));
            }
            let pieces = parse_segment(raw)?;
            let has_base_dir = pieces.contains(&Piece::Token(Token::BaseDir));
            if has_base_dir {
                if index != 0 || pieces.len() != 1 {
                    return Err(Error::Template(
                        "{base_dir} must be the whole first part of the template".into(),
                    ));
                }
                continue;
            }
            segments.push(pieces);
        }

        if segments.is_empty() {
            return Err(Error::Template(
                "template needs a file name after {base_dir}".into(),
            ));
        }
        Ok(Self {
            source: trimmed.to_owned(),
            segments,
        })
    }

    /// The template text as parsed.
    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// Builds the full target path for a post. The result always starts
    /// with `ctx.base_dir`.
    pub fn render(&self, ctx: &TemplateContext<'_>) -> PathBuf {
        let mut path = ctx.base_dir.to_path_buf();
        let last = self.segments.len().saturating_sub(1);
        for (index, pieces) in self.segments.iter().enumerate() {
            let raw: String = pieces
                .iter()
                .map(|piece| match piece {
                    Piece::Literal(text) => text.clone(),
                    Piece::Token(token) => token_value(*token, ctx),
                })
                .collect();
            let mut component = if index == last {
                sanitize_filename(&raw)
            } else {
                sanitize_component(&raw)
            };
            if component.is_empty() {
                component.push('_');
            }
            path.push(component);
        }
        path
    }
}

impl fmt::Display for PathTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

fn parse_segment(raw: &str) -> Result<Vec<Piece>> {
    let mut pieces = Vec::new();
    let mut literal = String::new();
    let mut chars = raw.chars();

    while let Some(c) = chars.next() {
        match c {
            '{' => {
                let mut name = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    match c {
                        '}' => {
                            closed = true;
                            break;
                        }
                        '{' => {
                            return Err(Error::Template(format!("nested `{{` in `{raw}`")));
                        }
                        other => name.push(other),
                    }
                }
                if !closed {
                    return Err(Error::Template(format!("unclosed `{{` in `{raw}`")));
                }
                let token = Token::from_name(name.trim()).ok_or_else(|| {
                    let known: Vec<_> = Token::ALL.iter().map(|t| t.name()).collect();
                    Error::Template(format!(
                        "unknown token `{{{name}}}`; known tokens: {}",
                        known.join(", ")
                    ))
                })?;
                if !literal.is_empty() {
                    pieces.push(Piece::Literal(std::mem::take(&mut literal)));
                }
                pieces.push(Piece::Token(token));
            }
            '}' => {
                return Err(Error::Template(format!("`}}` without `{{` in `{raw}`")));
            }
            other => literal.push(other),
        }
    }
    if !literal.is_empty() {
        pieces.push(Piece::Literal(literal));
    }
    Ok(pieces)
}

/// The text a token stands for, or its fallback when the post has none.
fn token_value(token: Token, ctx: &TemplateContext<'_>) -> String {
    let post = ctx.post;
    let value = match token {
        // Removed by `parse`; never rendered as a component.
        Token::BaseDir => String::new(),
        Token::Site => post.source_site.as_str().to_owned(),
        Token::Rating => post.rating.as_str().to_owned(),
        Token::Artist => join_tags(&post.artist_tags),
        Token::Character => join_tags(&post.character_tags),
        Token::Copyright => join_tags(&post.copyright_tags),
        Token::Id => post.id.to_string(),
        Token::Md5 => post.md5.to_ascii_lowercase(),
        Token::Ext => post.file_ext.trim_start_matches('.').to_ascii_lowercase(),
        Token::Query => ctx.query.unwrap_or_default().to_owned(),
    };
    // A value that sanitizes to nothing (e.g. only whitespace) counts as missing.
    if sanitize_component(&value).is_empty() {
        token.fallback().to_owned()
    } else {
        value
    }
}

fn join_tags(tags: &[String]) -> String {
    tags.iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(MULTI_VALUE_SEPARATOR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::models::{Rating, Site};
    use crate::core::storage::sanitize::MAX_NAME_BYTES;

    fn post() -> Post {
        Post {
            id: 12345,
            md5: "D41D8CD98F00B204E9800998ECF8427E".into(),
            file_url: "https://example.com/a.png".into(),
            preview_url: None,
            file_ext: "PNG".into(),
            rating: Rating::Sensitive,
            tags: vec!["1girl".into(), "solo".into()],
            artist_tags: vec!["some_artist".into()],
            character_tags: vec!["hatsune_miku".into()],
            copyright_tags: vec!["fate/stay_night".into()],
            width: 800,
            height: 600,
            file_size: Some(1024),
            source_site: Site::Danbooru,
            source: None,
        }
    }

    fn render(template: &str, post: &Post, query: Option<&str>) -> PathBuf {
        let ctx = TemplateContext {
            base_dir: Path::new("/data/booru"),
            post,
            query,
        };
        PathTemplate::parse(template).unwrap().render(&ctx)
    }

    #[test]
    fn default_template_renders() {
        assert_eq!(
            render(DEFAULT_TEMPLATE, &post(), None),
            PathBuf::from(
                "/data/booru/danbooru/sensitive/some_artist/12345_d41d8cd98f00b204e9800998ecf8427e.png"
            )
        );
    }

    #[test]
    fn empty_artist_falls_back() {
        let mut p = post();
        p.artist_tags.clear();
        let path = render(DEFAULT_TEMPLATE, &p, None);
        assert!(
            path.to_string_lossy().contains("/unknown_artist/"),
            "{path:?}"
        );

        p.artist_tags = vec!["  ".into(), "\n".into()];
        let path = render(DEFAULT_TEMPLATE, &p, None);
        assert!(
            path.to_string_lossy().contains("/unknown_artist/"),
            "{path:?}"
        );
    }

    #[test]
    fn every_token_renders() {
        let path = render(
            "{site}/{rating}/{artist}/{character}/{copyright}/{query}/{id}-{md5}.{ext}",
            &post(),
            Some("blue_eyes rating:general"),
        );
        assert_eq!(
            path,
            PathBuf::from(
                "/data/booru/danbooru/sensitive/some_artist/hatsune_miku/fate_stay_night/blue_eyes rating:general/12345-d41d8cd98f00b204e9800998ecf8427e.png"
            )
        );
    }

    #[test]
    fn missing_query_and_ext_fall_back() {
        let mut p = post();
        p.file_ext.clear();
        p.md5.clear();
        let path = render("{query}/{id}_{md5}.{ext}", &p, None);
        assert_eq!(
            path,
            PathBuf::from("/data/booru/no_query/12345_unknown_md5.bin")
        );
    }

    #[test]
    fn multiple_artists_are_joined() {
        let mut p = post();
        p.artist_tags = vec!["a".into(), "b".into()];
        let path = render("{artist}/{id}.{ext}", &p, None);
        assert_eq!(path, PathBuf::from("/data/booru/a+b/12345.png"));
    }

    #[test]
    fn values_cannot_escape_base_dir() {
        let mut p = post();
        p.artist_tags = vec!["..".into()];
        p.character_tags = vec!["../../etc/passwd".into()];
        let path = render("{artist}/{character}/{id}.{ext}", &p, None);
        assert_eq!(
            path,
            PathBuf::from("/data/booru/_/.._.._etc_passwd/12345.png")
        );

        let path = render("../{id}.{ext}", &post(), None);
        assert_eq!(path, PathBuf::from("/data/booru/_/12345.png"));
    }

    #[test]
    fn control_chars_in_values_are_removed() {
        let mut p = post();
        p.artist_tags = vec!["bad\0na\nme".into()];
        let path = render("{artist}/{id}.{ext}", &p, None);
        assert_eq!(path, PathBuf::from("/data/booru/badname/12345.png"));
    }

    #[test]
    fn template_without_base_dir_still_lands_inside_it() {
        let path = render("{site}/{id}.{ext}", &post(), None);
        assert!(path.starts_with("/data/booru"));
        assert_eq!(path, PathBuf::from("/data/booru/danbooru/12345.png"));
    }

    #[test]
    fn long_filename_is_cut_and_keeps_extension() {
        let mut p = post();
        p.character_tags = (0..100).map(|i| format!("character_name_{i}")).collect();
        let path = render("{character}_{id}.{ext}", &p, None);
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.len() <= MAX_NAME_BYTES);
        assert!(name.ends_with(".png"));
    }

    #[test]
    fn long_folder_name_is_cut() {
        let mut p = post();
        p.character_tags = (0..100).map(|i| format!("character_name_{i}")).collect();
        let path = render("{character}/{id}.{ext}", &p, None);
        let folder = path.parent().unwrap().file_name().unwrap();
        assert!(folder.len() <= MAX_NAME_BYTES);
    }

    #[test]
    fn invalid_templates_are_rejected() {
        let bad = [
            "",
            "   ",
            "{base_dir}",
            "{base_dir}/{nope}.{ext}",
            "{base_dir}/{id",
            "{base_dir}/id}",
            "{base_dir}/{{id}}",
            "{base_dir}//{id}",
            "/{id}",
            "{id}/",
            "{site}/{base_dir}/{id}",
            "x{base_dir}/{id}",
        ];
        for template in bad {
            assert!(
                PathTemplate::parse(template).is_err(),
                "`{template}` should be rejected"
            );
        }
    }

    #[test]
    fn token_names_tolerate_inner_spaces() {
        let path = render("{ site }/{ id }.{ext}", &post(), None);
        assert_eq!(path, PathBuf::from("/data/booru/danbooru/12345.png"));
    }

    #[test]
    fn display_shows_source() {
        let t = PathTemplate::parse(DEFAULT_TEMPLATE).unwrap();
        assert_eq!(t.to_string(), DEFAULT_TEMPLATE);
        assert_eq!(t.as_str(), DEFAULT_TEMPLATE);
    }
}
