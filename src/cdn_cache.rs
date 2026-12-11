//! Cache disque des pièces jointes (images, vidéos, fichiers).
//!
//! Quand une pièce jointe est supprimée, le CDN de Discord finit par répondre
//! 403/404 : le proxy sert alors la copie gardée ici.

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
    /// `orig` pour cdn.discordapp.com, sinon la variante redimensionnée de media.discordapp.net.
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
    cfg: AttachmentsConfig,
}

impl AttachmentCache {
    pub fn new(dir: PathBuf, cfg: AttachmentsConfig) -> Self {
        Self { dir, cfg }
    }

    pub fn enabled(&self) -> bool {
        self.cfg.cache
    }

    pub fn max_file_bytes(&self) -> u64 {
        self.cfg.max_file_mb * 1024 * 1024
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
        debug!(attachment = key.attachment_id, variant = %key.variant, size = bytes.len(), "pièce jointe mise en cache");
        Ok(())
    }

    /// Cherche la variante exacte, sinon l'original, sinon n'importe quelle copie.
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

    /// Supprime toutes les copies d'une pièce jointe.
    pub fn remove(&self, attachment_id: u64) {
        let _ = std::fs::remove_dir_all(self.dir.join(attachment_id.to_string()));
    }

    /// Supprime les copies les plus anciennes au-delà de la taille maximale.
    pub fn prune(&self) -> Result<()> {
        let max = self.cfg.max_cache_mb * 1024 * 1024;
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
        info!("cache des pièces jointes : {removed} fichier(s) supprimé(s)");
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

/// Télécharge une pièce jointe en tâche de fond (MP reçus, pour la garder même
/// si elle est supprimée avant d'avoir été affichée).
pub fn prefetch(app: &Arc<App>, url: &str, size: Option<u64>) {
    let Some(key) = AttachmentKey::from_url(url) else { return };
    if !app.attachments.enabled()
        || app.attachments.contains(&key)
        || size.is_some_and(|s| s > app.attachments.max_file_bytes())
    {
        return;
    }
    let app = app.clone();
    let url = url.to_string();
    tokio::spawn(async move {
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
            debug!("préchargement d'une pièce jointe échoué : {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_attachment_urls() {
        let k = AttachmentKey::from_request("cdn.discordapp.com", "/attachments/1/22/photo.png", Some("ex=1&is=2&hm=3")).unwrap();
        assert_eq!(k, AttachmentKey { attachment_id: 22, variant: "orig".into() });
        let k = AttachmentKey::from_request("media.discordapp.net", "/attachments/1/22/photo.png", Some("ex=1&width=320&height=240&format=webp")).unwrap();
        assert_eq!(k.variant, "media_w320_h240_fwebp");
        assert!(AttachmentKey::from_request("cdn.discordapp.com", "/avatars/1/abc.png", None).is_none());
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
