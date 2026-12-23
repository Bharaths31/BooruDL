//! File-system helpers for downloads: `.part` paths, free names, sidecars
//! and MD5 hex.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};

use crate::core::error::{Error, Result};
use crate::core::models::{Post, SidecarFormat};

/// Most `name (n).ext` candidates tried before giving up.
const MAX_RENAME_ATTEMPTS: u32 = 9_999;

/// `photo.png` -> `photo.png.part`, in the same folder, so the final rename
/// stays on one file system and is atomic.
pub(crate) fn part_path(target: &Path) -> PathBuf {
    with_suffix(target, ".part")
}

/// `photo.png` -> `photo.png<suffix>`.
pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Lowercase hex of a digest.
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// MD5 of a whole file, read in blocks. Blocking.
pub(crate) fn md5_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// `target` if nothing is there, otherwise the first free
/// `stem (1).ext`, `stem (2).ext`, ….
pub(crate) async fn free_path(target: &Path) -> Result<PathBuf> {
    if !exists(target).await? {
        return Ok(target.to_path_buf());
    }
    let stem = target
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = target
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 1..=MAX_RENAME_ATTEMPTS {
        let candidate = target.with_file_name(format!("{stem} ({n}){ext}"));
        if !exists(&candidate).await? {
            return Ok(candidate);
        }
    }
    Err(Error::Download(format!(
        "no free file name next to {}",
        target.display()
    )))
}

/// Deletes `path`; a file that is already gone is not an error.
pub(crate) async fn remove_if_exists(path: &Path) -> Result<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io_path(path, e)),
    }
}

async fn exists(path: &Path) -> Result<bool> {
    tokio::fs::try_exists(path)
        .await
        .map_err(|e| Error::io_path(path, e))
}

/// Writes the post's metadata next to `file` as `<file>.txt` or
/// `<file>.json`, through a temporary file and a rename.
pub(crate) async fn write_sidecar(file: &Path, post: &Post, format: SidecarFormat) -> Result<()> {
    let (suffix, contents) = match format {
        SidecarFormat::None => return Ok(()),
        SidecarFormat::Txt => (".txt", format!("{}\n", post.tags.join(" "))),
        SidecarFormat::Json => (".json", serde_json::to_string_pretty(post)?),
    };
    let path = with_suffix(file, suffix);
    let tmp = with_suffix(&path, ".tmp");
    tokio::fs::write(&tmp, contents)
        .await
        .map_err(|e| Error::io_path(&tmp, e))?;
    tokio::fs::rename(&tmp, &path)
        .await
        .map_err(|e| Error::io_path(&path, e))
}

/// The host part of a URL, for per-host connection caps.
pub(crate) fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_paths() {
        assert_eq!(
            part_path(Path::new("/a/b/x.png")),
            PathBuf::from("/a/b/x.png.part")
        );
        assert_eq!(
            with_suffix(Path::new("/a/x.png"), ".json"),
            PathBuf::from("/a/x.png.json")
        );
    }

    #[test]
    fn md5_hex_matches_known_values() {
        assert_eq!(hex(&Md5::digest(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"hello").unwrap();
        assert_eq!(md5_file(&path).unwrap(), "5d41402abc4b2a76b9719d911017c592");
    }

    #[tokio::test]
    async fn free_path_counts_up() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.png");
        assert_eq!(free_path(&target).await.unwrap(), target);
        std::fs::write(&target, b"x").unwrap();
        std::fs::write(dir.path().join("a (1).png"), b"x").unwrap();
        assert_eq!(
            free_path(&target).await.unwrap(),
            dir.path().join("a (2).png")
        );
    }

    #[test]
    fn hosts() {
        assert_eq!(host_of("https://cdn.donmai.us/a/b.png"), "cdn.donmai.us");
        assert_eq!(host_of("not a url"), "");
    }
}
