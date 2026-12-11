//! Disk cache for attachments (images, videos, files).
//!
//! Once an attachment is deleted, Discord's CDN ends up answering 403/404:
//! the proxy then serves the copy kept here.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::Result;
use tracing::{debug, info};

use crate::config::AttachmentsConfig;
use crate::state::App;
use crate::util::query_params;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentKey {
    pub attachment_id: u64,
    /// `orig` for cdn.discordapp.com, otherwise the resized media.discordapp.net variant.
    pub variant: String,
}

impl AttachmentKey {
    pub fn from_request(host: &str, path: &str, query: Option<&str>) -> Option<Self> {
        let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        if segs.len() < 4 || !matches!(segs[0], "attachments" | "ephemeral-attachments") {
            return None;
        }
        let attachment_id = segs[2].parse().ok()?;
        let mut variant = String::from(if host.starts_with("media.") { "media" } else { "orig" });
        if host.starts_with("media.") {
            let params = query_params(query);
            for k in ["width", "height", "format", "quality"] {
                if let Some(v) = params.get(k) {
                    let clean: String = v.chars().filter(|c| c.is_ascii_alphanumeric()).take(16).collect();
                    variant.push('_');
                    variant.push_str(&k[..1]);
                    variant.push_str(&clean);
                }
            }
        }
        Some(Self { attachment_id, variant })
    }

    pub fn from_url(url: &str) -> Option<Self> {
        let url = reqwest::Url::parse(url).ok()?;
        Self::from_request(url.host_str()?, url.path(), url.query())
    }
}

pub struct AttachmentCache {
    dir: PathBuf,
    cfg: std::sync::RwLock<AttachmentsConfig>,
}

impl AttachmentCache {
    pub fn new(dir: PathBuf, cfg: AttachmentsConfig) -> Self {
        Self { dir, cfg: std::sync::RwLock::new(cfg) }
    }

    /// After a crash (safe mode): the lock works again.
    pub fn clear_poison(&self) {
        self.cfg.clear_poison();
    }

    /// Applies a config change made from the tray menu.
    pub fn set_config(&self, cfg: AttachmentsConfig) {
        *self.cfg.write().unwrap() = cfg;
    }

    pub fn enabled(&self) -> bool {
        self.cfg.read().unwrap().cache
    }

    pub fn max_file_bytes(&self) -> u64 {
        self.cfg.read().unwrap().max_file_mb * 1024 * 1024
    }

    fn entry_dir(&self, key: &AttachmentKey) -> PathBuf {
        self.dir.join(key.attachment_id.to_string())
    }

    pub fn contains(&self, key: &AttachmentKey) -> bool {
        self.entry_dir(key).join(format!("{}.bin", key.variant)).exists()
    }

    pub fn store(&self, key: &AttachmentKey, content_type: &str, bytes: &[u8]) -> Result<()> {
        if !self.enabled() || bytes.len() as u64 > self.max_file_bytes() {
            return Ok(());
        }
        let dir = self.entry_dir(key);
        std::fs::create_dir_all(&dir)?;
        let bin = dir.join(format!("{}.bin", key.variant));
        let tmp = dir.join(format!("{}.tmp", key.variant));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &bin)?;
        std::fs::write(dir.join(format!("{}.ct", key.variant)), content_type)?;
        debug!(attachment = key.attachment_id, variant = %key.variant, size = bytes.len(), "attachment cached");
        Ok(())
    }

    /// Looks for the exact variant, then the original, then any copy.
    pub fn lookup(&self, key: &AttachmentKey) -> Option<(String, Vec<u8>)> {
        let dir = self.entry_dir(key);
        let mut candidates = vec![key.variant.clone(), "orig".to_string()];
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(v) = name.strip_suffix(".bin") {
                    candidates.push(v.to_string());
                }
            }
        }
        for variant in candidates {
            let bin = dir.join(format!("{variant}.bin"));
            if let Ok(bytes) = std::fs::read(&bin) {
                let ct = std::fs::read_to_string(dir.join(format!("{variant}.ct")))
                    .unwrap_or_else(|_| "application/octet-stream".to_string());
                return Some((ct, bytes));
            }
        }
        None
    }

    /// Deletes every copy of an attachment.
    pub fn remove(&self, attachment_id: u64) {
        let _ = std::fs::remove_dir_all(self.dir.join(attachment_id.to_string()));
    }

    /// Deletes the oldest copies above the maximum size.
    pub fn prune(&self) -> Result<()> {
        let max = self.cfg.read().unwrap().max_cache_mb * 1024 * 1024;
        let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        collect_files(&self.dir, &mut files)?;
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        if total <= max {
            return Ok(());
        }
        files.sort_by_key(|f| f.0);
        let mut removed = 0;
        for (_, size, path) in files {
            if total <= max {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(size);
                removed += 1;
            }
        }
        info!("attachment cache: {removed} file(s) removed");
        Ok(())
    }
}

fn collect_files(dir: &Path, out: &mut Vec<(SystemTime, u64, PathBuf)>) -> Result<()> {
    for entry in std::fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        let meta = entry.metadata()?;
        if meta.is_dir() {
            collect_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "bin") {
            out.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len(), path));
        }
    }
    Ok(())
}

/// Query parameter added to the attachment URLs of deleted messages, so the
/// proxy knows it must tint the image (and Phoenix fetches it again).
pub const DELETED_MARKER: &str = "cinder=deleted";

pub fn mark_deleted_url(url: &str) -> String {
    if url.contains(DELETED_MARKER) {
        return url.to_string();
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}{DELETED_MARKER}")
}

/// Removes the marker from a query string. Returns (query without it, was marked).
pub fn strip_marker(query: Option<&str>) -> (Option<String>, bool) {
    let Some(q) = query else { return (None, false) };
    let mut marked = false;
    let kept: Vec<&str> = q
        .split('&')
        .filter(|kv| {
            let is_marker = *kv == DELETED_MARKER;
            marked |= is_marker;
            !is_marker && !kv.is_empty()
        })
        .collect();
    let rest = (!kept.is_empty()).then(|| kept.join("&"));
    (rest, marked)
}

/// Gives an image a red tint. Returns a PNG, or `None` if it is not a
/// decodable image (videos, files…).
pub fn tint_red(bytes: &[u8]) -> Option<Vec<u8>> {
    const RED: [f32; 3] = [237.0, 66.0, 69.0];
    const STRENGTH: f32 = 0.38;
    if bytes.len() > 25 * 1024 * 1024 {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?;
    let mut rgba = img.to_rgba8();
    for px in rgba.pixels_mut() {
        for (c, red) in px.0[..3].iter_mut().zip(RED) {
            *c = (f32::from(*c) * (1.0 - STRENGTH) + red * STRENGTH).round() as u8;
        }
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(rgba).write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

/// Downloads an attachment in the background (received DMs, to keep it even
/// if it is deleted before being displayed).
pub fn prefetch(app: &Arc<App>, url: &str, size: Option<u64>) {
    let Some(key) = AttachmentKey::from_url(url) else { return };
    if !app.attachments.enabled()
        || app.attachments.contains(&key)
        || size.is_some_and(|s| s > app.attachments.max_file_bytes())
    {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
    let app = app.clone();
    let url = url.to_string();
    runtime.spawn(async move {
        let result = async {
            let resp = app.http.get(&url).send().await?;
            if !resp.status().is_success() {
                return anyhow::Ok(());
            }
            let ct = resp
                .headers()
                .get(http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            let bytes = resp.bytes().await?;
            app.attachments.store(&key, &ct, &bytes)?;
            Ok(())
        }
        .await;
        if let Err(e) = result {
            debug!("attachment prefetch failed: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_attachment_urls() {
        let k =
            AttachmentKey::from_request("cdn.discordapp.com", "/attachments/1/22/photo.png", Some("ex=1&is=2&hm=3"))
                .unwrap();
        assert_eq!(k, AttachmentKey { attachment_id: 22, variant: "orig".into() });
        let k = AttachmentKey::from_request(
            "media.discordapp.net",
            "/attachments/1/22/photo.png",
            Some("ex=1&width=320&height=240&format=webp"),
        )
        .unwrap();
        assert_eq!(k.variant, "media_w320_h240_fwebp");
        assert!(AttachmentKey::from_request("cdn.discordapp.com", "/avatars/1/abc.png", None).is_none());
    }

    #[test]
    fn marks_and_strips_deleted_urls() {
        let url = mark_deleted_url("https://cdn.discordapp.com/attachments/1/2/a.png?ex=1&is=2");
        assert!(url.ends_with("&cinder=deleted"));
        assert_eq!(mark_deleted_url(&url), url);
        assert_eq!(mark_deleted_url("https://x/a.png"), "https://x/a.png?cinder=deleted");
        assert_eq!(strip_marker(Some("ex=1&cinder=deleted&width=3")), (Some("ex=1&width=3".into()), true));
        assert_eq!(strip_marker(Some("cinder=deleted")), (None, true));
        assert_eq!(strip_marker(Some("ex=1")), (Some("ex=1".into()), false));
    }

    #[test]
    fn tints_images_red() {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 0, 255, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let tinted = tint_red(png.get_ref()).unwrap();
        let px = image::load_from_memory(&tinted).unwrap().to_rgba8().get_pixel(0, 0).0;
        assert!(px[0] > 80 && px[2] < 200, "{px:?}");
        assert!(tint_red(b"not an image").is_none());
    }

    #[test]
    fn serves_any_variant_as_fallback() {
        let dir = std::env::temp_dir().join(format!("cinder-test-{}", std::process::id()));
        let cache = AttachmentCache::new(dir.clone(), AttachmentsConfig::default());
        let orig = AttachmentKey { attachment_id: 7, variant: "orig".into() };
        cache.store(&orig, "image/png", b"PNG").unwrap();
        let resized = AttachmentKey { attachment_id: 7, variant: "media_w100".into() };
        assert_eq!(cache.lookup(&resized).unwrap(), ("image/png".to_string(), b"PNG".to_vec()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
