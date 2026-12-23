//! Turns untrusted text (tags, queries, template literals) into safe Linux
//! path components.

/// Linux `NAME_MAX`: the longest file or folder name, in bytes.
pub const MAX_NAME_BYTES: usize = 255;

/// Makes `input` safe to use as one path component.
///
/// - `/` becomes `_`, so a tag such as `fate/stay_night` cannot add a folder.
/// - NUL and other control characters are removed.
/// - Leading and trailing whitespace is trimmed.
/// - `.` and `..` become `_`, so the result never points elsewhere.
/// - The result is cut to [`MAX_NAME_BYTES`] on a character boundary.
///
/// Returns an empty string if nothing usable is left; callers pick a fallback.
pub fn sanitize_component(input: &str) -> String {
    truncate_bytes(&clean(input), MAX_NAME_BYTES)
        .trim_end()
        .to_owned()
}

/// Like [`sanitize_component`], but keeps the extension when the name is cut.
///
/// The extension is everything after the last `.`, as long as that `.` is
/// not the first character and the extension is short (at most 16 bytes).
pub fn sanitize_filename(input: &str) -> String {
    let full = clean(input);
    if full.len() <= MAX_NAME_BYTES {
        return full;
    }
    match full.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 => {
            let budget = MAX_NAME_BYTES - ext.len() - 1;
            let stem = truncate_bytes(stem, budget).trim_end();
            format!("{stem}.{ext}")
        }
        _ => truncate_bytes(&full, MAX_NAME_BYTES).trim_end().to_owned(),
    }
}

/// Every rule of [`sanitize_component`] except the length limit.
fn clean(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '/' { '_' } else { c })
        .collect();
    match cleaned.trim() {
        "." | ".." => "_".to_owned(),
        other => other.to_owned(),
    }
}

/// Longest prefix of `s` that fits in `max` bytes without splitting a character.
pub fn truncate_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slashes_become_underscores() {
        assert_eq!(sanitize_component("fate/stay_night"), "fate_stay_night");
        assert_eq!(sanitize_component("../../etc"), ".._.._etc");
    }

    #[test]
    fn nul_and_control_chars_are_removed() {
        assert_eq!(sanitize_component("a\0b\nc\td\u{7f}e\u{9b}f"), "abcdef");
    }

    #[test]
    fn dot_names_are_neutralized() {
        assert_eq!(sanitize_component("."), "_");
        assert_eq!(sanitize_component(".."), "_");
        assert_eq!(sanitize_component(" .. "), "_");
        assert_eq!(sanitize_component("..."), "...");
    }

    #[test]
    fn empty_and_whitespace_give_empty() {
        assert_eq!(sanitize_component(""), "");
        assert_eq!(sanitize_component("  \n "), "");
    }

    #[test]
    fn unicode_is_kept() {
        assert_eq!(sanitize_component("初音ミク"), "初音ミク");
    }

    #[test]
    fn long_names_are_cut_on_char_boundary() {
        let long = "ミ".repeat(200); // 3 bytes each, 600 bytes
        let out = sanitize_component(&long);
        assert!(out.len() <= MAX_NAME_BYTES);
        assert_eq!(out.len(), 255);
        assert!(out.chars().all(|c| c == 'ミ'));
    }

    #[test]
    fn long_filenames_keep_their_extension() {
        let long = format!("{}.png", "a".repeat(400));
        let out = sanitize_filename(&long);
        assert_eq!(out.len(), MAX_NAME_BYTES);
        assert!(out.ends_with(".png"));

        let short = sanitize_filename("123_abc.jpg");
        assert_eq!(short, "123_abc.jpg");
    }

    #[test]
    fn truncate_bytes_handles_boundaries() {
        assert_eq!(truncate_bytes("héllo", 2), "h");
        assert_eq!(truncate_bytes("héllo", 3), "hé");
        assert_eq!(truncate_bytes("abc", 10), "abc");
    }
}
