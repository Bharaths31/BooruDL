//! Thumbnail cache: preview images are kept on disk under
//! `~/.cache/booru-dl/thumbs/<site>/<id>`, decoded off the UI thread and
//! shrunk to grid size. NSFW previews can be blurred before they ever reach
//! the screen.

use std::path::{Path, PathBuf};

use booru_dl::core::models::Site;
use directories::ProjectDirs;
use eframe::egui;
use image::imageops::FilterType;

/// Longest side of a grid thumbnail, in pixels.
pub const THUMB_SIZE: u32 = 256;
/// Longest side of the large preview opened by double-clicking a card.
pub const PREVIEW_SIZE: u32 = 1600;
/// Largest preview file accepted.
const MAX_PREVIEW_BYTES: usize = 8 * 1024 * 1024;

/// Which post a thumbnail belongs to, and whether it is blurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub site: Site,
    pub id: u64,
    pub blurred: bool,
}

/// `~/.cache/booru-dl/thumbs`, or `None` without a home folder.
pub fn cache_dir() -> Option<PathBuf> {
    ProjectDirs::from("", "", "booru-dl").map(|d| d.cache_dir().join("thumbs"))
}

fn cache_path(dir: &Path, key: &ThumbKey) -> PathBuf {
    dir.join(key.site.as_str()).join(key.id.to_string())
}

/// The preview's bytes, from the disk cache or the network. Downloads are
/// saved to the cache; a failed cache write only costs a later re-download.
pub async fn load(
    client: &reqwest::Client,
    dir: Option<&Path>,
    key: &ThumbKey,
    url: &str,
) -> Option<Vec<u8>> {
    let path = dir.map(|d| cache_path(d, key));
    if let Some(path) = &path
        && let Ok(bytes) = tokio::fs::read(path).await
    {
        return Some(bytes);
    }

    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_PREVIEW_BYTES as u64)
    {
        return None;
    }
    let bytes = response.bytes().await.ok()?.to_vec();
    if bytes.len() > MAX_PREVIEW_BYTES {
        return None;
    }

    if let Some(path) = path {
        let _ = save(&path, &bytes).await;
    }
    Some(bytes)
}

/// Writes atomically, so a crash never leaves half a thumbnail.
async fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let tmp = path.with_extension("tmp");
    tokio::fs::write(&tmp, bytes).await?;
    tokio::fs::rename(&tmp, path).await
}

/// Decodes and shrinks a preview. `blur` makes it unrecognizable: it is
/// scaled down to a few pixels and back up.
pub fn decode(bytes: &[u8], blur: bool) -> Option<egui::ColorImage> {
    decode_within(bytes, blur, THUMB_SIZE)
}

/// Decodes a preview kept large for the full-window view.
pub fn decode_preview(bytes: &[u8], blur: bool) -> Option<egui::ColorImage> {
    decode_within(bytes, blur, PREVIEW_SIZE)
}

fn decode_within(bytes: &[u8], blur: bool, max_side: u32) -> Option<egui::ColorImage> {
    let image = image::load_from_memory(bytes).ok()?;
    let mut image = if image.width() > max_side || image.height() > max_side {
        image.thumbnail(max_side, max_side)
    } else {
        image
    };
    if blur {
        let (w, h) = (image.width(), image.height());
        image = image
            .resize_exact((w / 24).max(1), (h / 24).max(1), FilterType::Triangle)
            .resize_exact(w, h, FilterType::Triangle);
    }
    let rgba = image.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(
        size,
        rgba.as_raw(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| {
            image::Rgba([
                (x % 256) as u8,
                (y % 256) as u8,
                if (x / 8 + y / 8) % 2 == 0 { 255 } else { 0 },
                255,
            ])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn decodes_and_shrinks() {
        let image = decode(&png(1024, 512), false).unwrap();
        assert_eq!(image.size, [256, 128]);
        assert!(decode(b"not an image", false).is_none());
    }

    #[test]
    fn preview_keeps_more_detail_than_grid_thumb() {
        let bytes = png(1024, 512);
        let thumb = decode(&bytes, false).unwrap();
        let preview = decode_preview(&bytes, false).unwrap();
        assert_eq!(thumb.size, [256, 128]);
        assert_eq!(preview.size, [1024, 512]);
    }

    #[test]
    fn blur_removes_detail() {
        let sharp = decode(&png(512, 512), false).unwrap();
        let blurred = decode(&png(512, 512), true).unwrap();
        assert_eq!(sharp.size, blurred.size);
        // The checkerboard's neighbouring pixels differ sharply; blurred, they do not.
        let jump = |img: &egui::ColorImage| {
            img.pixels
                .windows(2)
                .map(|w| (i32::from(w[0].b()) - i32::from(w[1].b())).abs())
                .max()
                .unwrap_or(0)
        };
        assert!(jump(&sharp) > 200);
        assert!(jump(&blurred) < 60, "{}", jump(&blurred));
    }

    #[tokio::test]
    async fn cache_is_read_before_the_network() {
        let dir = tempfile::tempdir().unwrap();
        let key = ThumbKey {
            site: Site::Safebooru,
            id: 7,
            blurred: false,
        };
        save(&cache_path(dir.path(), &key), b"cached")
            .await
            .unwrap();
        // An unroutable URL: only the cache can answer.
        let bytes = load(
            &reqwest::Client::new(),
            Some(dir.path()),
            &key,
            "http://127.0.0.1:9/x",
        )
        .await
        .unwrap();
        assert_eq!(bytes, b"cached");
    }
}
