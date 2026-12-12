use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, StatusCode},
    response::Response,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::config::MediaConfig;
use korafs_core::context::CoreState;
use korafs_core::db::register_thumb;
use korafs_core::error::AppError;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use tokio::process::Command;
use tokio::sync::Semaphore;

pub struct ThumbManager {
    pub config: MediaConfig,
    pub sem: Semaphore,
}

impl ThumbManager {
    pub fn new(config: MediaConfig) -> Self {
        let _ = std::fs::create_dir_all(&config.thumbs_dir);
        Self { sem: Semaphore::new(config.thumb_workers.max(1)), config }
    }

    pub fn cache_path(&self, key: &str) -> PathBuf {
        self.config.thumbs_dir.join(&key[..2]).join(format!("{}.webp", key))
    }
}

#[derive(Deserialize)]
pub struct ThumbQuery { pub mount: String, pub path: String, #[serde(default = "default_w")] pub w: u32 }
fn default_w() -> u32 { 400 }

async fn run_ffmpeg_thumb(
    ffmpeg_bin: &str,
    full: &std::path::Path,
    tmp_out: &std::path::Path,
    width: u32,
    seek_sec: Option<&str>,
) -> Result<bool, AppError> {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.kill_on_drop(true);
    cmd.stdin(std::process::Stdio::null());
    cmd.args(["-y", "-v", "error", "-threads", "1"]);
    if let Some(ss) = seek_sec {
        cmd.args(["-noaccurate_seek", "-ss", ss]);
    }
    cmd.arg("-i")
        .arg(full)
        .args([
            "-an", "-sn", "-dn",
            "-vframes", "1",
            "-vf", &format!("scale={}:-2:flags=fast_bilinear", width),
            "-c:v", "libwebp",
            "-quality", "75",
            "-f", "webp",
        ])
        .arg(tmp_out);
    let status = match tokio::time::timeout(std::time::Duration::from_secs(12), cmd.status()).await {
        Ok(Ok(st)) => st,
        _ => return Ok(false),
    };
    Ok(status.success() && tokio::fs::metadata(tmp_out).await.is_ok_and(|m| m.len() > 0))
}

pub async fn get_thumbnail(
    user: AuthUser,
    State(core): State<CoreState>,
    State(thumbs): State<Arc<ThumbManager>>,
    Query(q): Query<ThumbQuery>,
) -> Result<Response, AppError> {
    let (_, full, _) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly)?;
    let meta = tokio::fs::metadata(&full).await?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    let width = q.w.clamp(120, 1280);

    let mut hasher = Sha256::new();
    hasher.update(format!("{}:{}:{}:{}", full.display(), meta.len(), mtime, width));
    let key = hex::encode(hasher.finalize());
    let cache_rel = format!("{}/{}.webp", &key[..2], key);
    let cache_file = thumbs.cache_path(&key);

    if !cache_file.exists() {
        let _permit = thumbs.sem.acquire().await.map_err(|e| AppError::Internal(e.to_string()))?;
        if !cache_file.exists() {
            if let Some(p) = cache_file.parent() { tokio::fs::create_dir_all(p).await?; }
            let is_video = mime_guess::from_path(&full).first_or_octet_stream().type_() == "video";
            let tmp_out = cache_file.with_extension("webp.tmp");
            let ok = if is_video {
                let first = run_ffmpeg_thumb(&core.config.media.ffmpeg_bin, &full, &tmp_out, width, Some("00:00:02")).await?;
                if first {
                    true
                } else {
                    run_ffmpeg_thumb(&core.config.media.ffmpeg_bin, &full, &tmp_out, width, Some("00:00:00")).await?
                }
            } else {
                run_ffmpeg_thumb(&core.config.media.ffmpeg_bin, &full, &tmp_out, width, None).await?
            };
            if !ok {
                let _ = tokio::fs::remove_file(&tmp_out).await;
                return Err(AppError::Internal("缩略图生成失败".into()));
            }
            tokio::fs::rename(&tmp_out, &cache_file).await?;
            register_thumb(&core.db, &cache_rel, &full).await;
        }
    } else {
        register_thumb(&core.db, &cache_rel, &full).await;
    }

    if core.config.server.use_x_accel {
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header("X-Accel-Redirect", format!("/_internal/thumbs/{}", cache_rel))
            .header(header::CONTENT_TYPE, "image/webp")
            .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
            .body(Body::empty()).unwrap());
    }
    let bytes = tokio::fs::read(&cache_file).await?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/webp")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(Body::from(bytes))
        .unwrap())
}
