//! Sluice's own copies of images and videos whose source addresses expire.
//!
//! Posts read through a data provider (Instagram, TikTok, Reddit) come with
//! signed media addresses that stop working within about a day. At ingest
//! Sluice downloads the images (and video posters, and videos up to
//! [`MediaLimits::max_video_bytes`]) through its SSRF-guarded client into
//! `<data dir>/media/`, and the posts point at `/api/v1/media/{token}`
//! instead. Each user has a quota ([`MediaLimits::max_bytes_per_user`]); the
//! least recently viewed copies go first when it is exceeded.
//!
//! Configuration: `SLUICE_MEDIA_MAX_MB` (per user, default 2048),
//! `SLUICE_MEDIA_VIDEO_MAX_MB` (largest video kept, default 25; larger
//! videos keep their source address and are refreshed through the provider
//! when it expires), `SLUICE_MEDIA_IMAGE_MAX_MB` (default 15).

use std::path::{Path, PathBuf};

/// Where cached media is served (the token follows).
pub const MEDIA_PATH: &str = "/api/v1/media/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaLimits {
    pub max_bytes_per_user: u64,
    pub max_video_bytes: u64,
    pub max_image_bytes: u64,
}

impl Default for MediaLimits {
    fn default() -> Self {
        Self {
            max_bytes_per_user: 2048 * MB,
            max_video_bytes: 25 * MB,
            max_image_bytes: 15 * MB,
        }
    }
}

const MB: u64 = 1024 * 1024;

impl MediaLimits {
    /// Reads `SLUICE_MEDIA_MAX_MB`, `SLUICE_MEDIA_VIDEO_MAX_MB` and
    /// `SLUICE_MEDIA_IMAGE_MAX_MB` through `lookup`; unset or invalid values
    /// keep the defaults (0 for videos keeps no video).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let d = Self::default();
        let mb = |key: &str, default: u64| {
            lookup(key)
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map_or(default, |n| n.saturating_mul(MB))
        };
        Self {
            max_bytes_per_user: mb("SLUICE_MEDIA_MAX_MB", d.max_bytes_per_user).max(MB),
            max_video_bytes: mb("SLUICE_MEDIA_VIDEO_MAX_MB", d.max_video_bytes),
            max_image_bytes: mb("SLUICE_MEDIA_IMAGE_MAX_MB", d.max_image_bytes).max(MB),
        }
    }
}

/// The folder copies live in.
#[derive(Debug)]
pub struct MediaStore {
    dir: PathBuf,
    pub limits: MediaLimits,
}

impl MediaStore {
    /// `dir` is created when missing.
    pub fn new(dir: impl Into<PathBuf>, limits: MediaLimits) -> std::io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir, limits })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file of `token` (tokens are hex: never a path).
    pub fn path(&self, token: &str) -> Option<PathBuf> {
        if token.len() < 16 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(self.dir.join(&token[..2]).join(token))
    }

    /// Writes a copy (through a temporary file, so a reader never sees half).
    pub async fn write(&self, token: &str, bytes: &[u8]) -> std::io::Result<()> {
        let path = self
            .path(token)
            .ok_or_else(|| std::io::Error::other("bad token"))?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let tmp = path.with_extension("part");
        tokio::fs::write(&tmp, bytes).await?;
        tokio::fs::rename(&tmp, &path).await
    }

    pub async fn remove(&self, token: &str) {
        if let Some(path) = self.path(token) {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

/// A new random token (32 hex characters).
pub fn new_token() -> String {
    let mut buf = [0u8; 16];
    // A failing system RNG leaves zeros; the timestamp keeps tokens apart.
    if getrandom::fill(&mut buf).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        buf = nanos.to_le_bytes();
    }
    hex::encode(buf)
}

/// What kind of file is expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

/// The MIME type to store for a download, or `None` when it isn't the
/// expected kind. Servers often send `application/octet-stream` (or
/// nothing): then the address's extension decides.
pub fn accepted_mime(content_type: Option<&str>, url: &str, kind: MediaKind) -> Option<String> {
    let ct = content_type
        .map(|c| c.split(';').next().unwrap_or(c).trim().to_ascii_lowercase())
        .unwrap_or_default();
    let wanted = match kind {
        MediaKind::Image => "image/",
        MediaKind::Video => "video/",
    };
    // SVG can carry scripts: never kept.
    if ct.starts_with(wanted) && ct != "image/svg+xml" {
        return Some(ct);
    }
    if !(ct.is_empty() || ct == "application/octet-stream" || ct == "binary/octet-stream") {
        return None;
    }
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    let ext = path.rsplit('.').next().unwrap_or("");
    let mime = match (kind, ext) {
        (MediaKind::Image, "jpg" | "jpeg") => "image/jpeg",
        (MediaKind::Image, "png") => "image/png",
        (MediaKind::Image, "webp") => "image/webp",
        (MediaKind::Image, "gif") => "image/gif",
        (MediaKind::Image, "heic") => "image/heic",
        (MediaKind::Image, "avif") => "image/avif",
        (MediaKind::Video, "mp4") => "video/mp4",
        (MediaKind::Video, "webm") => "video/webm",
        (MediaKind::Video, "mov") => "video/quicktime",
        _ => return None,
    };
    Some(mime.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_from_env() {
        let l = MediaLimits::from_lookup(|k| match k {
            "SLUICE_MEDIA_MAX_MB" => Some("100".into()),
            "SLUICE_MEDIA_VIDEO_MAX_MB" => Some("0".into()),
            _ => None,
        });
        assert_eq!(l.max_bytes_per_user, 100 * MB);
        assert_eq!(l.max_video_bytes, 0);
        assert_eq!(l.max_image_bytes, 15 * MB);
    }

    #[test]
    fn mime_types() {
        assert_eq!(
            accepted_mime(Some("image/jpeg; q=1"), "https://x/a", MediaKind::Image).as_deref(),
            Some("image/jpeg")
        );
        assert_eq!(
            accepted_mime(Some("image/svg+xml"), "https://x/a.svg", MediaKind::Image),
            None
        );
        assert_eq!(
            accepted_mime(Some("text/html"), "https://x/a.jpg", MediaKind::Image),
            None
        );
        assert_eq!(
            accepted_mime(None, "https://x/cover.heic?x-expires=1", MediaKind::Image).as_deref(),
            Some("image/heic")
        );
        assert_eq!(
            accepted_mime(Some("video/mp4"), "https://x/v", MediaKind::Image),
            None
        );
    }

    #[test]
    fn tokens_are_paths_only_when_hex() {
        let store = MediaStore::new(
            std::env::temp_dir().join("sluice-media-test"),
            MediaLimits::default(),
        )
        .unwrap();
        let t = new_token();
        assert_eq!(t.len(), 32);
        assert!(
            store
                .path(&t)
                .unwrap()
                .ends_with(format!("{}/{t}", &t[..2]))
        );
        assert!(store.path("../../etc/passwd").is_none());
    }
}
