use crate::hls::HlsManager;
use crate::watcher::{self, FsChangeEvent};
use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, StatusCode},
    response::Response,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::config::MediaConfig;
use korafs_core::context::CoreState;
use korafs_core::db::{purge_thumbs_for_path, register_thumb};
use korafs_core::error::AppError;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::Semaphore;

pub const DEFAULT_BACKFILL_WIDTH: u32 = 360;

/// 将宽度量化到固定档位（HTTP 与后台预热共用同一档位集合，保证预热 100% 命中缓存且防任意 w 缓存放大）
pub fn quantize_thumb_width(w: u32) -> u32 {
    match w.clamp(120, 1280) {
        w if w <= 240 => 240,
        w if w <= 360 => 360,
        w if w <= 512 => 512,
        w if w <= 768 => 768,
        _ => 1024,
    }
}

const SETTLE_DELAY_SECS: u64 = 5;
const RECENT_MTIME_GUARD_SECS: u64 = 10;
const MAX_BACKOFF_SECS: u64 = 120;
const DISK_FALLBACK_POLL_SECS: u64 = 30;
const DISK_FALLBACK_QUIET_SECS: u64 = 60;
const DISK_FALLBACK_MAX_DEFER_SECS: u64 = 600;
const MAX_FAILED_CACHE: usize = 2048;
const FAILED_COOLDOWN_SECS: u64 = 300;
const TRANSIENT_BACKOFF_SECS: &[u64] = &[30, 120, 300, 900, 1800, 3600];
const MAX_PENDING_MEDIA: usize = 4096;
const REMOVAL_COALESCE_MS: u64 = 150;
const REMOVAL_BULK_SWEEP_THRESHOLD: usize = 200;

pub struct ThumbManager {
    pub config: MediaConfig,
    pub(crate) sem: Semaphore,
    pub(crate) bg_sem: Semaphore,
    pub(crate) in_flight: dashmap::DashMap<String, Arc<tokio::sync::Notify>>,
    pub max_workers: usize,
    pub foreground_active: AtomicUsize,
    pub(crate) corrupt_cache: Mutex<HashMap<PathBuf, (u64, u64)>>,
    pub(crate) failed_cooldown: Mutex<HashMap<PathBuf, (u64, u64, Instant)>>,
    pub(crate) active_download_roots: RwLock<Vec<PathBuf>>,
    completed_notify_tx: Mutex<Option<tokio::sync::mpsc::UnboundedSender<PathBuf>>>,
}

struct ForegroundGuard<'a>(&'a AtomicUsize);
impl Drop for ForegroundGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct ThumbInFlightGuard<'a> {
    map: &'a dashmap::DashMap<String, Arc<tokio::sync::Notify>>,
    key: String,
    notify: Arc<tokio::sync::Notify>,
}
impl Drop for ThumbInFlightGuard<'_> {
    fn drop(&mut self) {
        self.map.remove(&self.key);
        self.notify.notify_waiters();
    }
}

impl ThumbManager {
    pub fn new(config: MediaConfig) -> Self {
        let _ = std::fs::create_dir_all(&config.thumbs_dir);
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        let max_workers = config.thumb_workers.clamp(1, cpus.max(1));
        Self {
            sem: Semaphore::new(max_workers),
            bg_sem: Semaphore::new(1),
            in_flight: dashmap::DashMap::new(),
            max_workers,
            foreground_active: AtomicUsize::new(0),
            corrupt_cache: Mutex::new(HashMap::new()),
            failed_cooldown: Mutex::new(HashMap::new()),
            active_download_roots: RwLock::new(Vec::new()),
            completed_notify_tx: Mutex::new(None),
            config,
        }
    }

    pub(crate) fn cache_path(&self, key: &str, ext: &str) -> PathBuf {
        let shard = key.get(..2).unwrap_or("00");
        self.config.thumbs_dir.join(shard).join(format!("{key}.{ext}"))
    }

    pub(crate) fn is_known_corrupt(&self, path: &Path, size: u64, mtime: u64) -> bool {
        self.corrupt_cache
            .lock()
            .ok()
            .and_then(|g| g.get(path).copied())
            .is_some_and(|sig| sig == (size, mtime))
    }

    pub(crate) fn mark_corrupt(&self, path: &Path, size: u64, mtime: u64) {
        if let Ok(mut g) = self.corrupt_cache.lock() {
            if g.len() >= MAX_FAILED_CACHE && !g.contains_key(path) {
                trim_hashmap(&mut g, MAX_FAILED_CACHE / 4);
            }
            g.insert(path.to_path_buf(), (size, mtime));
        }
    }

    pub(crate) fn is_in_failed_cooldown(&self, path: &Path, size: u64, mtime: u64) -> bool {
        let Ok(mut g) = self.failed_cooldown.lock() else {
            return false;
        };
        if let Some((s, m, until)) = g.get(path).copied() {
            if s == size && m == mtime && Instant::now() < until {
                return true;
            }
            g.remove(path);
        }
        false
    }

    pub(crate) fn mark_failed_cooldown(&self, path: &Path, size: u64, mtime: u64) {
        if let Ok(mut g) = self.failed_cooldown.lock() {
            if g.len() >= MAX_FAILED_CACHE && !g.contains_key(path) {
                let now = Instant::now();
                g.retain(|_, (_, _, until)| *until > now);
                if g.len() >= MAX_FAILED_CACHE {
                    trim_hashmap(&mut g, MAX_FAILED_CACHE / 4);
                }
            }
            g.insert(
                path.to_path_buf(),
                (size, mtime, Instant::now() + Duration::from_secs(FAILED_COOLDOWN_SECS)),
            );
        }
    }

    pub(crate) fn purge_corrupt_prefix(&self, path: &Path) {
        if let Ok(mut g) = self.corrupt_cache.lock() {
            g.retain(|k, _| !k.starts_with(path));
        }
        if let Ok(mut g) = self.failed_cooldown.lock() {
            g.retain(|k, _| !k.starts_with(path));
        }
    }

    /// 同步四个下载器当前的未完成任务路径；当某路径离开活跃列表时自动通知后台补刷缩略图
    pub fn set_active_download_paths(&self, paths: Vec<PathBuf>) {
        let finished: Vec<PathBuf> = if let Ok(mut g) = self.active_download_roots.write() {
            let old = std::mem::replace(&mut *g, paths);
            let cur = &*g;
            old.into_iter().filter(|p| !cur.contains(p)).collect()
        } else {
            Vec::new()
        };
        if !finished.is_empty() {
            let tx = self.completed_notify_tx.lock().ok().and_then(|g| g.clone());
            for p in finished {
                self.purge_corrupt_prefix(&p);
                if let Some(ref sender) = tx {
                    let _ = sender.send(p);
                }
            }
        }
    }

    /// 精准判定路径是否属于四个下载器（qBittorrent / Transmission / aria2 / 迅雷）正在下载中的文件
    pub(crate) fn is_downloading_path(&self, path: &Path) -> bool {
        if is_temp_download_file(path) {
            return true;
        }
        let has_roots = {
            if let Ok(roots) = self.active_download_roots.read() {
                if roots.is_empty() {
                    false
                } else if roots.iter().any(|r| path.starts_with(r)) {
                    return true;
                } else {
                    true
                }
            } else {
                false
            }
        };
        if has_roots
            && let Ok(canon) = std::fs::canonicalize(path)
            && let Ok(roots) = self.active_download_roots.read()
            && roots.iter().any(|r| canon.starts_with(r))
        {
            return true;
        }
        has_active_download_sidecar(path)
    }

    /// 供已规范化路径使用的快速判定（避免热路径上重复 canonicalize 且不跨 I/O 持锁）。
    pub(crate) fn is_downloading_canon_path(&self, path: &Path) -> bool {
        if is_temp_download_file(path) {
            return true;
        }
        if let Ok(roots) = self.active_download_roots.read()
            && roots.iter().any(|r| path.starts_with(r))
        {
            return true;
        }
        has_active_download_sidecar(path)
    }
}

fn trim_hashmap<K: Eq + std::hash::Hash + Clone, V>(map: &mut HashMap<K, V>, drop_count: usize) {
    let keys: Vec<K> = map.keys().take(drop_count).cloned().collect();
    for k in keys {
        map.remove(&k);
    }
}

#[derive(Deserialize)]
pub struct ThumbQuery { pub mount: String, pub path: String, #[serde(default = "default_w")] pub w: u32 }
fn default_w() -> u32 { DEFAULT_BACKFILL_WIDTH }

fn is_video_path(full: &Path) -> bool {
    if mime_guess::from_path(full).first_or_octet_stream().type_() == "video" {
        return true;
    }
    matches!(
        full.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
        Some(
            "mp4" | "m4v" | "mkv" | "webm" | "mov" | "avi" | "ts" | "m2ts" | "mts"
            | "flv" | "f4v" | "wmv" | "asf" | "rmvb" | "rm" | "mpg" | "mpeg" | "mpe"
            | "3gp" | "3g2" | "ogv" | "vob" | "mxf" | "divx"
        )
    )
}

fn is_raster_image_path(full: &Path) -> bool {
    matches!(
        full.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("jpg" | "jpeg" | "jpe" | "jfif" | "png" | "webp" | "gif" | "bmp" | "avif" | "heic" | "heif" | "tif" | "tiff" | "ico")
    )
}

/// 精准识别四大下载器（qBittorrent / Transmission / aria2 / 迅雷）的临时/控制文件
pub(crate) fn is_temp_download_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".xltd.cfg") || lower.ends_with(".td.cfg") || lower.contains(".tmp.") {
        return true;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "!qb" | "part" | "aria2" | "xltd" | "td" | "tmp" | "crdownload" | "download" | "downloading"
    )
}

/// 若路径是四大下载器的伴随控制文件（如 movie.mp4.aria2 / MovieDir.aria2 / movie.mp4.xltd.cfg），还原其对应的目标路径
pub(crate) fn strip_downloader_sidecar(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    for suffix in [".xltd.cfg", ".td.cfg", ".aria2", ".!qb", ".part", ".xltd", ".td"] {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            let trimmed = &name[..name.len() - suffix.len()];
            return Some(path.with_file_name(trimmed));
        }
    }
    None
}

/// 检查目标文件及其祖先目录（最多 4 层）旁是否存在四大下载器的伴随控制/临时文件
/// - qBittorrent: .!qB / .!qb
/// - Transmission: .part
/// - aria2: 文件级 .aria2 以及多文件 BT 父目录级 <Dir>.aria2
/// - 迅雷: .xltd / .xltd.cfg / .td / .td.cfg
pub(crate) fn has_active_download_sidecar(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(parent) = path.parent() else {
        return false;
    };
    for suffix in [".aria2", ".!qB", ".!qb", ".part", ".xltd", ".xltd.cfg", ".td", ".td.cfg"] {
        if parent.join(format!("{name}{suffix}")).exists() {
            return true;
        }
    }
    // 检查祖先目录上的控制文件（aria2 多文件 BT 会在父目录旁生成 <FolderName>.aria2）
    let mut cur = parent;
    for _ in 0..4 {
        let Some(dir_name) = cur.file_name().and_then(|n| n.to_str()) else {
            break;
        };
        let Some(grand) = cur.parent() else {
            break;
        };
        if grand.join(format!("{dir_name}.aria2")).exists() {
            return true;
        }
        cur = grand;
    }
    false
}

fn is_mpeg_ts_file(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut b0 = [0u8; 1];
    if f.read_exact(&mut b0).is_err() || b0[0] != 0x47 {
        return false;
    }
    if f.seek(SeekFrom::Start(188)).is_err() {
        return false;
    }
    let mut b1 = [0u8; 1];
    f.read_exact(&mut b1).is_ok() && b1[0] == 0x47
}

/// 判断路径是否为可生成缩略图的已完成媒体文件候选
pub(crate) fn is_media_candidate(path: &Path) -> bool {
    if is_temp_download_file(path) {
        return false;
    }
    is_video_path(path) || is_raster_image_path(path)
}

/// 磁盘候选检查：额外排除 TypeScript 文本 `.ts` 文件（仅放行具备 MPEG-TS 0x47 同步字节的流文件）
pub(crate) fn is_media_candidate_on_disk(path: &Path) -> bool {
    if !is_media_candidate(path) {
        return false;
    }
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("ts")) {
        return is_mpeg_ts_file(path);
    }
    true
}

fn direct_image_mime(full: &Path) -> Option<&'static str> {
    match full.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("jpg" | "jpeg" | "jpe" | "jfif") => Some("image/jpeg"),
        Some("png") => Some("image/png"),
        Some("webp") => Some("image/webp"),
        Some("gif") => Some("image/gif"),
        Some("svg") => Some("image/svg+xml"),
        Some("bmp") => Some("image/bmp"),
        Some("ico") => Some("image/x-icon"),
        Some("avif") => Some("image/avif"),
        _ => None,
    }
}

fn compute_thumb_key(full: &Path, size: u64, mtime: u64, width: u32) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{}:{}:{}:{}", full.display(), size, mtime, width));
    hex::encode(hasher.finalize())
}

fn is_valid_thumb_bytes(bytes: &[u8], is_jpeg: bool) -> bool {
    if bytes.len() < 64 {
        return false;
    }
    if is_jpeg {
        bytes.starts_with(&[0xFF, 0xD8, 0xFF])
    } else {
        bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
    }
}

fn read_valid_thumb_sync(path: &Path, is_jpeg: bool) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    if is_valid_thumb_bytes(&bytes, is_jpeg) {
        Some(bytes)
    } else {
        None
    }
}

fn is_valid_thumb_file_sync(path: &Path, is_jpeg: bool) -> bool {
    use std::io::Read;
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() < 64 {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 12];
    if f.read_exact(&mut head).is_err() {
        return false;
    }
    if is_jpeg {
        head.starts_with(&[0xFF, 0xD8, 0xFF])
    } else {
        &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP"
    }
}

async fn is_valid_thumb_file(path: &Path, is_jpeg: bool) -> bool {
    let p = path.to_path_buf();
    tokio::task::spawn_blocking(move || is_valid_thumb_file_sync(&p, is_jpeg))
        .await
        .unwrap_or(false)
}

struct ThumbRenderOpts<'a> {
    width: u32,
    seek_sec: Option<&'a str>,
    fast_probe: bool,
    is_video: bool,
    strict_video_map: bool,
    use_jpeg: bool,
    background: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ThumbRunOutcome {
    Ok,
    Failed,
    Corrupt,
    SpawnError,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EnsureThumbOutcome {
    Hit(&'static str, bool),
    Failed,
    Corrupt,
    SpawnError,
}

fn thumb_skip_response(status: StatusCode, reason: &'static str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-KoraFS-Thumb-Skip", reason)
        .body(Body::empty())
        .unwrap()
}

fn is_corrupt_ffmpeg_stderr(stderr: &str) -> bool {
    let low = stderr.to_ascii_lowercase();
    [
        "invalid data found when processing input",
        "moov atom not found",
        "ebml header parsing failed",
        "does not contain any stream",
        "output file does not contain any stream",
        "could not find codec parameters",
        "invalid png",
        "invalid jpeg",
        "error reading header",
        "invalid nal unit",
        "cannot determine file type",
    ]
    .iter()
    .any(|pat| low.contains(pat))
}

async fn ffmpeg_has_libwebp(ffmpeg_bin: &str) -> bool {
    // 0 = 未探测/上次启动失败，1 = 不支持，2 = 支持；避免服务先于 ffmpeg 安装启动时永久锁死为 false
    static HAS_WEBP: AtomicU8 = AtomicU8::new(0);
    match HAS_WEBP.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .args(["-hide_banner", "-v", "quiet", "-encoders"]);
    match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
        Ok(Ok(o)) => {
            let supported = String::from_utf8_lossy(&o.stdout).contains("libwebp");
            HAS_WEBP.store(if supported { 2 } else { 1 }, Ordering::Relaxed);
            supported
        }
        _ => false,
    }
}

async fn run_ffmpeg_thumb(
    ffmpeg_bin: &str,
    full: &Path,
    tmp_out: &Path,
    opts: ThumbRenderOpts<'_>,
) -> Result<ThumbRunOutcome, AppError> {
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let threads = if cpus <= 2 { "1" } else { "2" };
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.kill_on_drop(true);
    cmd.stdin(std::process::Stdio::null());
    cmd.args(["-y", "-v", "error", "-threads", threads, "-fflags", "+discardcorrupt"]);
    if let Some(ss) = opts.seek_sec {
        if opts.fast_probe {
            // 禁止使用 -skip_frame nokey：部分 4K HEVC/MKV/VP9/AV1 开放 GOP 视频会导致 0 帧输出
            cmd.args([
                "-noaccurate_seek",
                "-probesize", "8M",
                "-analyzeduration", "5M",
                "-ss", ss,
            ]);
        } else {
            cmd.args(["-probesize", "16M", "-analyzeduration", "10M", "-ss", ss]);
        }
    }
    crate::apply_subprocess_priority(
        &mut cmd,
        if opts.background {
            crate::SubprocessPriority::BackgroundIdle
        } else {
            crate::SubprocessPriority::ForegroundLow
        },
    );
    let pix_fmt = if opts.use_jpeg { "yuvj420p" } else { "yuv420p" };
    let vf = format!(
        "scale=w='min({},iw)':h=-2:force_original_aspect_ratio=decrease:flags=fast_bilinear,setsar=1,format={}",
        opts.width, pix_fmt
    );
    let check_p = full.to_path_buf();
    if tokio::task::spawn_blocking(move || crate::probe::is_disallowed_media_playlist(&check_p))
        .await
        .unwrap_or(false)
    {
        return Ok(ThumbRunOutcome::Corrupt);
    }
    cmd.args(["-protocol_whitelist", "file", "-i"]).arg(full);
    if opts.is_video {
        cmd.args(["-map", if opts.strict_video_map { "0:V:0?" } else { "0:v:0?" }]);
    }
    cmd.args(["-an", "-sn", "-dn", "-frames:v", "1", "-vf", &vf]);
    if opts.use_jpeg {
        cmd.args(["-c:v", "mjpeg", "-q:v", "5", "-update", "1", "-f", "image2"]);
    } else {
        cmd.args(["-c:v", "libwebp", "-quality", "75", "-f", "webp"]);
    }
    cmd.arg(tmp_out);
    let timeout_secs = if opts.fast_probe { 25 } else { 40 };
    let out = match tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            tracing::error!(
                "Thumbnail ffmpeg spawn failed (bin={}) for {}: {}",
                ffmpeg_bin,
                full.display(),
                e
            );
            return Ok(ThumbRunOutcome::SpawnError);
        }
        Err(_) => {
            tracing::warn!(
                "Thumbnail ffmpeg timed out after {}s for {}",
                timeout_secs,
                full.display()
            );
            return Ok(ThumbRunOutcome::Failed);
        }
    };
    if !out.status.success() {
        let err_msg = String::from_utf8_lossy(&out.stderr);
        let tail = err_msg.lines().rev().take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ");
        if is_corrupt_ffmpeg_stderr(&err_msg) {
            tracing::debug!("Thumbnail source corrupt/incomplete for {}: {}", full.display(), tail);
            return Ok(ThumbRunOutcome::Corrupt);
        }
        tracing::debug!("Thumbnail ffmpeg failed (jpg={}) for {}: {}", opts.use_jpeg, full.display(), tail);
        return Ok(ThumbRunOutcome::Failed);
    }
    if is_valid_thumb_file(tmp_out, opts.use_jpeg).await {
        Ok(ThumbRunOutcome::Ok)
    } else {
        Ok(ThumbRunOutcome::Failed)
    }
}

async fn try_generate_thumb(
    ffmpeg_bin: &str,
    full: &Path,
    tmp_out: &Path,
    width: u32,
    is_video: bool,
    use_jpeg: bool,
    background: bool,
) -> Result<ThumbRunOutcome, AppError> {
    if is_video {
        // 首次尝试仅作快速 seek 抽帧，绝不直接判定为损坏（防止 <2s 短视频或延迟关键帧被误判）
        match run_ffmpeg_thumb(
            ffmpeg_bin,
            full,
            tmp_out,
            ThumbRenderOpts { width, seek_sec: Some("00:00:02"), fast_probe: true, is_video: true, strict_video_map: true, use_jpeg, background },
        ).await? {
            ThumbRunOutcome::Ok => return Ok(ThumbRunOutcome::Ok),
            ThumbRunOutcome::SpawnError => return Ok(ThumbRunOutcome::SpawnError),
            ThumbRunOutcome::Corrupt | ThumbRunOutcome::Failed => {}
        }
        run_ffmpeg_thumb(
            ffmpeg_bin,
            full,
            tmp_out,
            ThumbRenderOpts { width, seek_sec: Some("00:00:00"), fast_probe: false, is_video: true, strict_video_map: false, use_jpeg, background },
        ).await
    } else {
        run_ffmpeg_thumb(
            ffmpeg_bin,
            full,
            tmp_out,
            ThumbRenderOpts { width, seek_sec: None, fast_probe: false, is_video: false, strict_video_map: false, use_jpeg, background },
        ).await
    }
}

/// 生成或复用指定文件的缩略图缓存，返回命中的缓存扩展名（webp / jpg）或失败类型
async fn ensure_thumb_cached(
    core: &CoreState,
    thumbs: &ThumbManager,
    full: &Path,
    key: &str,
    width: u32,
    background: bool,
) -> Result<EnsureThumbOutcome, AppError> {
    let webp_file = thumbs.cache_path(key, "webp");
    let jpg_file = thumbs.cache_path(key, "jpg");
    let _in_flight_guard = loop {
        if is_valid_thumb_file(&webp_file, false).await {
            return Ok(EnsureThumbOutcome::Hit("webp", false));
        }
        if is_valid_thumb_file(&jpg_file, true).await {
            return Ok(EnsureThumbOutcome::Hit("jpg", false));
        }
        match thumbs.in_flight.entry(key.to_string()) {
            dashmap::mapref::entry::Entry::Occupied(occ) => {
                let notify = occ.get().clone();
                let notified = notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                drop(occ);
                notified.await;
            }
            dashmap::mapref::entry::Entry::Vacant(vac) => {
                let notify = Arc::new(tokio::sync::Notify::new());
                vac.insert(notify.clone());
                break ThumbInFlightGuard {
                    map: &thumbs.in_flight,
                    key: key.to_string(),
                    notify,
                };
            }
        }
    };

    let _bg_permit = if background {
        Some(thumbs.bg_sem.acquire().await.map_err(|e| AppError::Internal(e.to_string()))?)
    } else {
        None
    };
    let _permit = thumbs.sem.acquire().await.map_err(|e| AppError::Internal(e.to_string()))?;
    if is_valid_thumb_file(&webp_file, false).await {
        return Ok(EnsureThumbOutcome::Hit("webp", false));
    }
    if is_valid_thumb_file(&jpg_file, true).await {
        return Ok(EnsureThumbOutcome::Hit("jpg", false));
    }

    if let Some(p) = webp_file.parent() {
        tokio::fs::create_dir_all(p).await?;
    }
    struct TmpFileGuard(PathBuf);
    impl Drop for TmpFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let is_video = is_video_path(full);
    let unique_suffix = uuid::Uuid::new_v4().simple().to_string();
    if ffmpeg_has_libwebp(&core.config.media.ffmpeg_bin).await {
        let tmp_webp = webp_file.with_file_name(format!(".tmp_{key}_{unique_suffix}.webp"));
        let _tmp_guard = TmpFileGuard(tmp_webp.clone());
        match try_generate_thumb(&core.config.media.ffmpeg_bin, full, &tmp_webp, width, is_video, false, background).await? {
            ThumbRunOutcome::Ok => {
                if tokio::fs::rename(&tmp_webp, &webp_file).await.is_ok() {
                    return Ok(EnsureThumbOutcome::Hit("webp", true));
                }
                if tokio::fs::metadata(&webp_file).await.is_ok() {
                    return Ok(EnsureThumbOutcome::Hit("webp", false));
                }
            }
            ThumbRunOutcome::Corrupt => {
                return Ok(EnsureThumbOutcome::Corrupt);
            }
            ThumbRunOutcome::SpawnError => {
                return Ok(EnsureThumbOutcome::SpawnError);
            }
            ThumbRunOutcome::Failed => {}
        }
    }
    // libwebp 不可用或编码失败时自动降级 mjpeg
    let tmp_jpg = jpg_file.with_file_name(format!(".tmp_{key}_{unique_suffix}.jpg"));
    let _tmp_guard = TmpFileGuard(tmp_jpg.clone());
    match try_generate_thumb(&core.config.media.ffmpeg_bin, full, &tmp_jpg, width, is_video, true, background).await? {
        ThumbRunOutcome::Ok => {
            if tokio::fs::rename(&tmp_jpg, &jpg_file).await.is_ok() {
                return Ok(EnsureThumbOutcome::Hit("jpg", true));
            }
            if tokio::fs::metadata(&jpg_file).await.is_ok() {
                return Ok(EnsureThumbOutcome::Hit("jpg", false));
            }
        }
        ThumbRunOutcome::Corrupt => {
            return Ok(EnsureThumbOutcome::Corrupt);
        }
        ThumbRunOutcome::SpawnError => {
            return Ok(EnsureThumbOutcome::SpawnError);
        }
        ThumbRunOutcome::Failed => {
            tracing::warn!("Failed to generate thumbnail for {}", full.display());
        }
    }
    Ok(EnsureThumbOutcome::Failed)
}

pub async fn get_thumbnail(
    user: AuthUser,
    headers: axum::http::HeaderMap,
    State(core): State<CoreState>,
    State(thumbs): State<Arc<ThumbManager>>,
    Query(q): Query<ThumbQuery>,
) -> Result<Response, AppError> {
    let (_, full, _clean_rel) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let width = quantize_thumb_width(q.w);
    let thumbs_c = thumbs.clone();
    let full_c = full.clone();
    let use_x_accel = core.config.server.use_x_accel;
    let pre_inm = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    enum PreCheck {
        Skip(StatusCode, &'static str),
        NotModified(String),
        Cached { key: String, ext: &'static str, bytes: Option<Vec<u8>> },
        Generate { size: u64, mtime: u64, key: String },
    }

    // 单次阻塞池调用完成：下载中检查 + stat + 损坏/冷却检查 + 缓存读取与魔数校验（消除 12 次异步线程 stat 与缓存二次读盘）
    let pre = tokio::task::spawn_blocking(move || -> Result<PreCheck, AppError> {
        if thumbs_c.is_downloading_canon_path(&full_c) {
            return Ok(PreCheck::Skip(StatusCode::TOO_EARLY, "downloading"));
        }
        let meta = std::fs::metadata(&full_c)?;
        if !meta.is_file() {
            return Err(AppError::BadRequest("目标不是有效文件".into()));
        }
        let size = meta.len();
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
        if size == 0 && is_recently_modified(mtime, 5) {
            return Ok(PreCheck::Skip(StatusCode::TOO_EARLY, "downloading"));
        }
        if size == 0 || thumbs_c.is_known_corrupt(&full_c, size, mtime) {
            return Ok(PreCheck::Skip(StatusCode::UNPROCESSABLE_ENTITY, "corrupt"));
        }
        if thumbs_c.is_in_failed_cooldown(&full_c, size, mtime) {
            return Ok(PreCheck::Skip(StatusCode::TOO_EARLY, "cooldown"));
        }
        let key = compute_thumb_key(&full_c, size, mtime, width);
        let etag = format!("\"{key}\"");
        if pre_inm.as_deref().is_some_and(|inm| inm == etag || inm == "*") {
            let webp_file = thumbs_c.cache_path(&key, "webp");
            let jpg_file = thumbs_c.cache_path(&key, "jpg");
            if is_valid_thumb_file_sync(&webp_file, false) || is_valid_thumb_file_sync(&jpg_file, true) {
                return Ok(PreCheck::NotModified(etag));
            }
        }
        let webp_file = thumbs_c.cache_path(&key, "webp");
        let jpg_file = thumbs_c.cache_path(&key, "jpg");
        if use_x_accel {
            if is_valid_thumb_file_sync(&webp_file, false) {
                return Ok(PreCheck::Cached { key, ext: "webp", bytes: None });
            }
            if is_valid_thumb_file_sync(&jpg_file, true) {
                return Ok(PreCheck::Cached { key, ext: "jpg", bytes: None });
            }
        } else {
            if let Some(bytes) = read_valid_thumb_sync(&webp_file, false) {
                return Ok(PreCheck::Cached { key, ext: "webp", bytes: Some(bytes) });
            }
            if let Some(bytes) = read_valid_thumb_sync(&jpg_file, true) {
                return Ok(PreCheck::Cached { key, ext: "jpg", bytes: Some(bytes) });
            }
        }
        Ok(PreCheck::Generate { size, mtime, key })
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;

    let (size, mtime, key) = match pre {
        PreCheck::Skip(st, reason) => return Ok(thumb_skip_response(st, reason)),
        PreCheck::NotModified(etag) => {
            return Ok(Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, etag)
                .header(header::CACHE_CONTROL, "private, max-age=31536000, immutable")
                .body(Body::empty())
                .unwrap());
        }
        PreCheck::Cached { key, ext, bytes } => {
            let content_type = if ext == "jpg" { "image/jpeg" } else { "image/webp" };
            let etag = format!("\"{key}\"");
            if use_x_accel {
                let cache_rel = format!("{}/{}.{}", key.get(..2).unwrap_or("00"), key, ext);
                return Ok(Response::builder()
                    .status(StatusCode::OK)
                    .header("X-Accel-Redirect", format!("/_internal/thumbs/{cache_rel}"))
                    .header(header::CONTENT_TYPE, content_type)
                    .header(header::ETAG, etag)
                    .header(header::CACHE_CONTROL, "private, max-age=31536000, immutable")
                    .body(Body::empty())
                    .unwrap());
            }
            if let Some(data) = bytes {
                return Ok(Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, content_type)
                    .header(header::ETAG, etag)
                    .header(header::CACHE_CONTROL, "private, max-age=31536000, immutable")
                    .body(Body::from(data))
                    .unwrap());
            }
            return Err(AppError::Internal("缩略图缓存读取失败".into()));
        }
        PreCheck::Generate { size, mtime, key } => (size, mtime, key),
    };

    // SVG 等矢量图直接透传原图，无需经过 ffmpeg（强制 CSP sandbox + nosniff 阻断同源脚本执行）
    if let Some("image/svg+xml") = direct_image_mime(&full)
        && size <= 8 * 1024 * 1024
    {
        let bytes = tokio::fs::read(&full).await?;
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/svg+xml")
            .header("X-Content-Type-Options", "nosniff")
            .header("Content-Security-Policy", "sandbox; default-src 'none'; style-src 'unsafe-inline'")
            .header(header::CACHE_CONTROL, "private, max-age=31536000, immutable")
            .body(Body::from(bytes))
            .unwrap());
    }

    thumbs.foreground_active.fetch_add(1, Ordering::Relaxed);
    let _fg_guard = ForegroundGuard(&thumbs.foreground_active);
    let (active_ext, newly_generated, failed_outcome) = match ensure_thumb_cached(&core, &thumbs, &full, &key, width, false).await? {
        EnsureThumbOutcome::Hit(ext, created) => (Some(ext), created, None),
        EnsureThumbOutcome::Corrupt => {
            // 15 秒内刚修改的大文件可能是预分配下载写入滞后，返回 425 而不误标永久损坏
            if is_recently_modified(mtime, 15) {
                return Ok(thumb_skip_response(StatusCode::TOO_EARLY, "downloading"));
            }
            thumbs.mark_corrupt(&full, size, mtime);
            return Ok(thumb_skip_response(StatusCode::UNPROCESSABLE_ENTITY, "corrupt"));
        }
        other @ (EnsureThumbOutcome::Failed | EnsureThumbOutcome::SpawnError) => (None, false, Some(other)),
    };

    let Some(ext) = active_ext else {
        // 标准位图若 ffmpeg 缺失或单图异常，直接回退原图（<= 10 MiB）；严禁透传 SVG（防止绕过 8 MiB CSP sandbox 防线）
        if let Some(mime) = direct_image_mime(&full)
            && mime != "image/svg+xml"
            && size <= 10 * 1024 * 1024
        {
            let bytes = tokio::fs::read(&full).await?;
            return Ok(Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .header("X-Content-Type-Options", "nosniff")
                .header(header::CACHE_CONTROL, "private, max-age=86400")
                .body(Body::from(bytes))
                .unwrap());
        }
        if failed_outcome == Some(EnsureThumbOutcome::Failed) {
            if is_recently_modified(mtime, 15) {
                return Ok(thumb_skip_response(StatusCode::TOO_EARLY, "downloading"));
            }
            thumbs.mark_failed_cooldown(&full, size, mtime);
            return Ok(thumb_skip_response(StatusCode::TOO_EARLY, "cooldown"));
        }
        return Err(AppError::Internal("缩略图生成失败".into()));
    };

    let cache_rel = format!("{}/{}.{}", key.get(..2).unwrap_or("00"), key, ext);
    let cache_file = thumbs.cache_path(&key, ext);
    let content_type = if ext == "jpg" { "image/jpeg" } else { "image/webp" };
    let etag = format!("\"{key}\"");
    if newly_generated {
        register_thumb(&core.db, &cache_rel, &full).await;
    }

    if core.config.server.use_x_accel {
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header("X-Accel-Redirect", format!("/_internal/thumbs/{cache_rel}"))
            .header(header::CONTENT_TYPE, content_type)
            .header(header::ETAG, etag)
            .header(header::CACHE_CONTROL, "private, max-age=31536000, immutable")
            .body(Body::empty())
            .unwrap());
    }
    let bytes = tokio::fs::read(&cache_file).await?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ETAG, etag)
        .header(header::CACHE_CONTROL, "private, max-age=31536000, immutable")
        .body(Body::from(bytes))
        .unwrap())
}

pub(crate) fn should_skip_dir_name(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "@eaDir" | "#recycle" | "node_modules" | "lost+found" | "$RECYCLE.BIN" | "System Volume Information"
        )
}

type MountDiskSnapshot = Vec<(PathBuf, Option<(u64, u64, u64)>)>;

fn snapshot_mount_disk_usage(core: &CoreState) -> MountDiskSnapshot {
    core.mounts
        .list_mounts()
        .into_iter()
        .map(|m| {
            let usage = korafs_core::context::check_disk_space(&m.path);
            (m.path, usage)
        })
        .collect()
}

fn stat_file_sig(meta: &std::fs::Metadata) -> (u64, u64) {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    (meta.len(), mtime)
}

fn is_recently_modified(mtime_secs: u64, guard_secs: u64) -> bool {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    mtime_secs <= now_secs && (now_secs - mtime_secs) < guard_secs
}

async fn yield_to_foreground(core: &CoreState, thumbs: &ThumbManager, hls: &HlsManager) {
    let max_workers = thumbs.max_workers;
    while !hls.sessions.is_empty()
        || core.is_media_stream_recent(15)
        || thumbs.foreground_active.load(Ordering::Relaxed) > 0
        || thumbs.sem.available_permits() < max_workers
    {
        let wait_ms = if !hls.sessions.is_empty() || core.is_media_stream_recent(15) { 3000 } else { 800 };
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    }
}

#[derive(Debug, Clone)]
struct PendingMedia {
    size: u64,
    mtime: u64,
    ready_at: Instant,
    unstable_hits: u32,
}

#[derive(Debug, Clone, Copy)]
struct RetryEntry {
    size: u64,
    mtime: u64,
    attempts: u32,
    next_retry_at: Instant,
}

fn should_defer_retry(retry_cache: &HashMap<PathBuf, RetryEntry>, path: &Path, size: u64, mtime: u64) -> bool {
    retry_cache
        .get(path)
        .is_some_and(|r| r.size == size && r.mtime == mtime && Instant::now() < r.next_retry_at)
}

fn record_transient_retry(retry_cache: &mut HashMap<PathBuf, RetryEntry>, path: PathBuf, size: u64, mtime: u64) {
    if retry_cache.len() >= MAX_FAILED_CACHE && !retry_cache.contains_key(&path) {
        trim_hashmap(retry_cache, MAX_FAILED_CACHE / 4);
    }
    let prev_attempts = retry_cache
        .get(&path)
        .filter(|r| r.size == size && r.mtime == mtime)
        .map(|r| r.attempts)
        .unwrap_or(0);
    let idx = (prev_attempts as usize).min(TRANSIENT_BACKOFF_SECS.len() - 1);
    let delay = Duration::from_secs(TRANSIENT_BACKOFF_SECS[idx]);
    retry_cache.insert(
        path,
        RetryEntry {
            size,
            mtime,
            attempts: prev_attempts.saturating_add(1),
            next_retry_at: Instant::now() + delay,
        },
    );
}

async fn enqueue_candidate(thumbs: &Arc<ThumbManager>, pending: &mut HashMap<PathBuf, PendingMedia>, path: PathBuf) {
    let t = thumbs.clone();
    let p_check = path.clone();
    let eligible = tokio::task::spawn_blocking(move || {
        is_media_candidate_on_disk(&p_check) && !t.is_downloading_path(&p_check)
    })
    .await
    .unwrap_or(false);
    if !eligible {
        return;
    }
    if !pending.contains_key(&path) && pending.len() >= MAX_PENDING_MEDIA {
        return;
    }
    let Ok(meta) = tokio::fs::metadata(&path).await else {
        return;
    };
    if !meta.is_file() || meta.len() == 0 {
        return;
    }
    let (size, mtime) = stat_file_sig(&meta);
    let now = Instant::now();
    let delay = if is_recently_modified(mtime, RECENT_MTIME_GUARD_SECS) {
        Duration::from_secs(RECENT_MTIME_GUARD_SECS)
    } else {
        Duration::from_secs(SETTLE_DELAY_SECS)
    };
    pending
        .entry(path)
        .and_modify(|e| {
            if e.size != size || e.mtime != mtime {
                e.unstable_hits = e.unstable_hits.saturating_add(1);
                e.size = size;
                e.mtime = mtime;
            }
            let backoff_secs = (10u64 << e.unstable_hits.min(4)).min(MAX_BACKOFF_SECS);
            e.ready_at = now + Duration::from_secs(backoff_secs.max(delay.as_secs()));
        })
        .or_insert(PendingMedia {
            size,
            mtime,
            ready_at: now + delay,
            unstable_hits: 0,
        });
}

/// 处理单个到达静默稳定期的媒体候选：若仍在写入则指数退避延迟，稳定后生成缩略图
async fn process_ready_candidate(
    core: &CoreState,
    thumbs: &Arc<ThumbManager>,
    hls: &HlsManager,
    path: PathBuf,
    entry: PendingMedia,
    pending: &mut HashMap<PathBuf, PendingMedia>,
    failed_cache: &mut HashMap<PathBuf, RetryEntry>,
) -> bool {
    let t = thumbs.clone();
    let p_check = path.clone();
    let eligible = tokio::task::spawn_blocking(move || {
        is_media_candidate_on_disk(&p_check) && !t.is_downloading_path(&p_check)
    })
    .await
    .unwrap_or(false);
    if !eligible {
        return false;
    }
    let Ok(meta) = tokio::fs::metadata(&path).await else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    let (cur_size, cur_mtime) = stat_file_sig(&meta);
    if cur_size != entry.size || cur_mtime != entry.mtime || is_recently_modified(cur_mtime, SETTLE_DELAY_SECS) {
        // 文件仍在被下载器持续写入：不触发 ffmpeg，指数退避后复检（10s -> 20s -> 40s -> 80s -> 120s）
        let hits = entry.unstable_hits.saturating_add(1);
        let backoff_secs = (10u64 << hits.min(4)).min(MAX_BACKOFF_SECS);
        pending.insert(
            path,
            PendingMedia {
                size: cur_size,
                mtime: cur_mtime,
                ready_at: Instant::now() + Duration::from_secs(backoff_secs),
                unstable_hits: hits,
            },
        );
        return false;
    }

    if thumbs.is_known_corrupt(&path, cur_size, cur_mtime)
        || should_defer_retry(failed_cache, &path, cur_size, cur_mtime)
    {
        return false;
    }

    let key = compute_thumb_key(&path, cur_size, cur_mtime, DEFAULT_BACKFILL_WIDTH);
    if is_valid_thumb_file(&thumbs.cache_path(&key, "webp"), false).await
        || is_valid_thumb_file(&thumbs.cache_path(&key, "jpg"), true).await
    {
        return false;
    }

    yield_to_foreground(core, thumbs, hls).await;

    // 不在生成前整路径 purge_thumbs_for_path，避免并发删除其他档位宽度的缩略图导致前台 404
    let is_vid = is_video_path(&path);
    let generated = match ensure_thumb_cached(core, thumbs, &path, &key, DEFAULT_BACKFILL_WIDTH, true).await {
        Ok(EnsureThumbOutcome::Hit(ext, newly_generated)) => {
            if newly_generated {
                let cache_rel = format!("{}/{}.{}", key.get(..2).unwrap_or("00"), key, ext);
                register_thumb(&core.db, &cache_rel, &path).await;
            }
            failed_cache.remove(&path);
            true
        }
        Ok(EnsureThumbOutcome::Corrupt) => {
            thumbs.mark_corrupt(&path, cur_size, cur_mtime);
            failed_cache.remove(&path);
            false
        }
        _ => {
            record_transient_retry(failed_cache, path, cur_size, cur_mtime);
            false
        }
    };

    tokio::time::sleep(Duration::from_millis(if is_vid { 800 } else { 300 })).await;
    generated
}

async fn canonicalize_mount_roots(core: &CoreState) -> Vec<PathBuf> {
    let mounts = core.mounts.list_mounts();
    let pairs: Vec<(Option<PathBuf>, PathBuf)> = mounts
        .into_iter()
        .map(|m| (core.mounts.canonical_path(&m.name), m.path))
        .collect();
    tokio::task::spawn_blocking(move || {
        let mut roots: Vec<PathBuf> = pairs
            .into_iter()
            .map(|(canon, raw)| canon.unwrap_or_else(|| raw.canonicalize().unwrap_or(raw)))
            .collect();
        roots.sort();
        roots.dedup();
        roots
    })
    .await
    .unwrap_or_default()
}

async fn canonicalize_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|p| p.canonicalize().unwrap_or(p))
            .collect()
    })
    .await
    .unwrap_or_default()
}

async fn run_backfill_pass(
    core: &CoreState,
    thumbs: &Arc<ThumbManager>,
    hls: &HlsManager,
    pending: &mut HashMap<PathBuf, PendingMedia>,
    failed_cache: &mut HashMap<PathBuf, RetryEntry>,
) -> usize {
    let roots = canonicalize_mount_roots(core).await;
    let excluded = canonicalize_paths(vec![
        core.config.media.thumbs_dir.clone(),
        core.config.media.hls_tmp_dir.clone(),
    ])
    .await;
    let mut generated = 0usize;
    for root in roots {
        let mut stack: Vec<(PathBuf, usize)> = vec![(root, 0)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 16 || excluded.iter().any(|ex| dir.starts_with(ex)) {
                continue;
            }
            let dir_c = dir.clone();
            let (sub_dirs, media_entries) = tokio::task::spawn_blocking(move || {
                let mut sub_dirs = Vec::new();
                let mut candidates: Vec<(PathBuf, u64, u64)> = Vec::new();
                let mut names: std::collections::HashSet<String> = std::collections::HashSet::new();
                let mut ancestor_aria2 = false;
                let mut anc = dir_c.as_path();
                for _ in 0..4 {
                    let Some(dn) = anc.file_name().and_then(|n| n.to_str()) else { break };
                    let Some(grand) = anc.parent() else { break };
                    if grand.join(format!("{dn}.aria2")).exists() {
                        ancestor_aria2 = true;
                        break;
                    }
                    anc = grand;
                }
                let Ok(rd) = std::fs::read_dir(&dir_c) else {
                    return (sub_dirs, candidates);
                };
                let mut raw_files: Vec<(String, PathBuf, u64, u64)> = Vec::new();
                for ent in rd.flatten() {
                    let Ok(ft) = ent.file_type() else { continue };
                    if ft.is_symlink() {
                        continue;
                    }
                    let path = ent.path();
                    let name_os = ent.file_name();
                    let name = name_os.to_string_lossy().into_owned();
                    if ft.is_dir() {
                        if !should_skip_dir_name(&name) {
                            sub_dirs.push(path);
                        }
                        continue;
                    }
                    if !ft.is_file() {
                        continue;
                    }
                    names.insert(name.clone());
                    if is_media_candidate_on_disk(&path) && !ancestor_aria2 {
                        let Ok(meta) = ent.metadata() else { continue };
                        if meta.len() > 0 {
                            let (size, mtime) = stat_file_sig(&meta);
                            raw_files.push((name, path, size, mtime));
                        }
                    }
                }
                for (name, path, size, mtime) in raw_files {
                    let has_sidecar = [".aria2", ".!qB", ".!qb", ".part", ".xltd", ".xltd.cfg", ".td", ".td.cfg"]
                        .iter()
                        .any(|sfx| names.contains(&format!("{name}{sfx}")));
                    if !has_sidecar {
                        candidates.push((path, size, mtime));
                    }
                }
                (sub_dirs, candidates)
            })
            .await
            .unwrap_or_default();
            for sd in sub_dirs {
                stack.push((sd, depth + 1));
            }
            for (path, size, mtime) in media_entries {
                if thumbs.active_download_roots.read().ok().is_some_and(|r| r.iter().any(|x| path.starts_with(x))) {
                    continue;
                }
                if is_recently_modified(mtime, RECENT_MTIME_GUARD_SECS) {
                    enqueue_candidate(thumbs, pending, path).await;
                    continue;
                }
                if thumbs.is_known_corrupt(&path, size, mtime)
                    || should_defer_retry(failed_cache, &path, size, mtime)
                {
                    continue;
                }
                let key = compute_thumb_key(&path, size, mtime, DEFAULT_BACKFILL_WIDTH);
                if is_valid_thumb_file(&thumbs.cache_path(&key, "webp"), false).await
                    || is_valid_thumb_file(&thumbs.cache_path(&key, "jpg"), true).await
                {
                    continue;
                }

                yield_to_foreground(core, thumbs, hls).await;

                let is_vid = is_video_path(&path);
                match ensure_thumb_cached(core, thumbs, &path, &key, DEFAULT_BACKFILL_WIDTH, true).await {
                    Ok(EnsureThumbOutcome::Hit(ext, newly_generated)) => {
                        if newly_generated {
                            let cache_rel = format!("{}/{}.{}", key.get(..2).unwrap_or("00"), key, ext);
                            register_thumb(&core.db, &cache_rel, &path).await;
                        }
                        failed_cache.remove(&path);
                        generated += 1;
                    }
                    Ok(EnsureThumbOutcome::Corrupt) => {
                        thumbs.mark_corrupt(&path, size, mtime);
                        failed_cache.remove(&path);
                    }
                    _ => {
                        record_transient_retry(failed_cache, path, size, mtime);
                    }
                }

                // 低负载节流：视频 800ms、图片 300ms
                tokio::time::sleep(Duration::from_millis(if is_vid { 800 } else { 300 })).await;
            }
        }
    }
    generated
}

/// 后台缩略图维护引擎（事件驱动 + 下载稳定防抖 + 静默窗口兜底）：
/// 1. 优先使用 Linux inotify 内核事件精准感知文件关闭写入（IN_CLOSE_WRITE）、重命名完成（IN_MOVED_TO）与删除（IN_DELETE/IN_MOVED_FROM）：
///    - 不监听 IN_MODIFY，下载器高速持续写入 20GB 文件期间零事件风暴、零全盘扫描
///    - 过滤 .!qB / .aria2 / .part / .xltd 等临时文件及伴随锁文件，并校验 (size, mtime) 稳定后才调用 ffmpeg（仍在写入则 10s→120s 指数退避）
///    - 任何途径（UI / WebDAV / SSH / 下载器）删除文件或目录，毫秒级实时清理旧缩略图
/// 2. 仅在网络盘（NFS/SMB/FUSE）或目录数超限时启用 statvfs 兜底，且附带 60s 静默窗口防抖（持续下载期间绝不反复全盘扫）
pub fn spawn_background_backfill(core: CoreState, thumbs: Arc<ThumbManager>, hls: Arc<HlsManager>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;

        let mut watched_roots = canonicalize_mount_roots(&core).await;
        let excluded_paths = canonicalize_paths(vec![
            core.config.media.thumbs_dir.clone(),
            core.config.media.hls_tmp_dir.clone(),
        ])
        .await;
        // 先挂载内核事件监听再执行首次巡检，确保启动期间的新增/删除事件不丢失
        let core_notify = core.clone();
        let fs_notify: Arc<dyn Fn(&Path) + Send + Sync> = Arc::new(move |dir: &Path| {
            core_notify.emit_fs_change(dir);
        });
        let mut handle = watcher::start_mount_watcher(watched_roots.clone(), excluded_paths.clone(), Some(fs_notify.clone()));
        let mut fs_ev_rx = core.fs_events.subscribe();
        let (dl_done_tx, mut dl_done_rx) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
        if let Ok(mut g) = thumbs.completed_notify_tx.lock() {
            *g = Some(dl_done_tx);
        }
        let mut pending: HashMap<PathBuf, PendingMedia> = HashMap::new();
        let mut failed_cache: HashMap<PathBuf, RetryEntry> = HashMap::new();

        korafs_core::db::sweep_orphan_thumbs(&core.db, &core.config.media.thumbs_dir).await;
        let init_gen = run_backfill_pass(&core, &thumbs, &hls, &mut pending, &mut failed_cache).await;
        if init_gen > 0 {
            tracing::info!("Initial background thumbnail backfill generated {} cached thumbnails", init_gen);
        }

        let core_snap = core.clone();
        let mut last_disk_snap = tokio::task::spawn_blocking(move || snapshot_mount_disk_usage(&core_snap))
            .await
            .unwrap_or_default();
        let mut disk_dirty_since: Option<Instant> = None;
        let mut disk_last_change: Option<Instant> = None;
        let mut overflow_reconcile_at: Option<Instant> = None;
        let mut pending_removals: Vec<PathBuf> = Vec::new();
        let mut removal_flush_at: Option<Instant> = None;
        let mut watcher_closed = false;

        loop {
            // 计算下一次需要唤醒的最早时间点；若 inotify 全覆盖且无待处理项，则纯阻塞等待内核事件（零唤醒、零 CPU）
            let now = Instant::now();
            let mut next_wake: Option<Instant> = pending.values().map(|e| e.ready_at).min();
            if let Some(retry_at) = failed_cache.values().map(|e| e.next_retry_at).min() {
                next_wake = Some(next_wake.map_or(retry_at, |cur| cur.min(retry_at)));
            }
            if let Some(rm_at) = removal_flush_at {
                next_wake = Some(next_wake.map_or(rm_at, |cur| cur.min(rm_at)));
            }
            if let Some(ov) = overflow_reconcile_at {
                next_wake = Some(next_wake.map_or(ov, |cur| cur.min(ov)));
            }
            if handle.needs_disk_fallback {
                let poll_at = now + Duration::from_secs(DISK_FALLBACK_POLL_SECS);
                next_wake = Some(next_wake.map_or(poll_at, |cur| cur.min(poll_at)));
            }

            let wake_fut = async {
                match next_wake {
                    Some(deadline) => {
                        let dur = deadline.saturating_duration_since(Instant::now());
                        tokio::time::sleep(dur).await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                _ = core.shutdown_token.cancelled() => {
                    break;
                }
                ev = fs_ev_rx.recv() => {
                    if matches!(ev, Ok(ref s) if s == "*") || matches!(ev, Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) {
                        let cur_roots = canonicalize_mount_roots(&core).await;
                        if cur_roots != watched_roots {
                            watched_roots = cur_roots.clone();
                            handle = watcher::start_mount_watcher(cur_roots, excluded_paths.clone(), Some(fs_notify.clone()));
                            watcher_closed = false;
                            tracing::info!("Rebound thumbnail inotify watcher to updated mount roots");
                        }
                    }
                }
                Some(done_path) = dl_done_rx.recv() => {
                    // 下载器任务完成后立即补充该文件或目录内全部媒体缩略图
                    if tokio::fs::metadata(&done_path).await.is_ok_and(|m| m.is_dir()) {
                        let mut stack = vec![(done_path, 0usize)];
                        while let Some((d, depth)) = stack.pop() {
                            if depth > 4 { continue; }
                            if let Ok(mut rd) = tokio::fs::read_dir(&d).await {
                                while let Ok(Some(ent)) = rd.next_entry().await {
                                    let Ok(ft) = ent.file_type().await else { continue };
                                    if ft.is_symlink() { continue; }
                                    let p = ent.path();
                                    if ft.is_dir() {
                                        let n = ent.file_name().to_string_lossy().into_owned();
                                        if !should_skip_dir_name(&n) { stack.push((p, depth + 1)); }
                                    } else if ft.is_file() {
                                        enqueue_candidate(&thumbs, &mut pending, p).await;
                                    }
                                }
                            }
                        }
                    } else {
                        enqueue_candidate(&thumbs, &mut pending, done_path).await;
                    }
                }
                maybe_ev = handle.rx.recv(), if !watcher_closed => {
                    match maybe_ev {
                        Some(FsChangeEvent::MediaCandidate(p)) => {
                            core.emit_fs_change(&p);
                            enqueue_candidate(&thumbs, &mut pending, p).await;
                        }
                        Some(FsChangeEvent::PathRemoved(p)) => {
                            core.emit_fs_change(&p);
                            pending_removals.push(p);
                            if pending_removals.len() >= 512 {
                                flush_pending_removals(&core, &thumbs, &mut pending_removals, &mut pending, &mut failed_cache).await;
                                removal_flush_at = None;
                            } else {
                                removal_flush_at.get_or_insert_with(|| Instant::now() + Duration::from_millis(REMOVAL_COALESCE_MS));
                            }
                        }
                        Some(FsChangeEvent::QueueOverflow) => {
                            let _ = core.fs_events.send("*".to_string());
                            overflow_reconcile_at = Some(Instant::now() + Duration::from_secs(15));
                        }
                        None => {
                            // 监听线程异常退出时停止监听已关闭通道并切换至静默窗口兜底，避免 select! 饥饿
                            watcher_closed = true;
                            handle.needs_disk_fallback = true;
                        }
                    }
                }
                _ = wake_fut => {
                    let now = Instant::now();

                    // 0. 批量合并防抖后的删除事件：父目录前缀去重，避免批量删除数千文件时引发 SQLite 写入风暴
                    if let Some(rm_at) = removal_flush_at
                        && now >= rm_at
                    {
                        removal_flush_at = None;
                        flush_pending_removals(&core, &thumbs, &mut pending_removals, &mut pending, &mut failed_cache).await;
                    }

                    // 1. 优先处理已度过稳定窗口的单个候选文件
                    if let Some(ready_path) = pending
                        .iter()
                        .filter(|(_, e)| e.ready_at <= now)
                        .min_by_key(|(_, e)| e.ready_at)
                        .map(|(p, _)| p.clone())
                        && let Some(entry) = pending.remove(&ready_path)
                    {
                        let _ = process_ready_candidate(
                            &core,
                            &thumbs,
                            &hls,
                            ready_path,
                            entry,
                            &mut pending,
                            &mut failed_cache,
                        ).await;
                    } else if let Some((retry_path, retry_meta)) = failed_cache
                        .iter()
                        .filter(|(_, r)| r.next_retry_at <= now)
                        .min_by_key(|(_, r)| r.next_retry_at)
                        .map(|(p, r)| (p.clone(), *r))
                    {
                        // 1b. 处理到达退避窗口的临时失败缩略图（损坏文件不在此列），失败后自动指数退避（30s→2m→5m→15m→30m→60m）
                        let entry = PendingMedia {
                            size: retry_meta.size,
                            mtime: retry_meta.mtime,
                            ready_at: now,
                            unstable_hits: 0,
                        };
                        let ok = process_ready_candidate(
                            &core,
                            &thumbs,
                            &hls,
                            retry_path.clone(),
                            entry,
                            &mut pending,
                            &mut failed_cache,
                        ).await;
                        if !ok {
                            let still_exists = tokio::fs::metadata(&retry_path).await.is_ok();
                            if !still_exists {
                                failed_cache.remove(&retry_path);
                            } else if failed_cache.get(&retry_path).is_some_and(|r| r.next_retry_at <= now) {
                                // 若因正在下载/已缓存/文件变更为 0 字节等原因提前返回，推进退避时间或移除，杜绝空转
                                let t_dl = thumbs.clone();
                                let rp = retry_path.clone();
                                let downloading = tokio::task::spawn_blocking(move || t_dl.is_downloading_path(&rp))
                                    .await
                                    .unwrap_or(false);
                                if downloading {
                                    failed_cache.remove(&retry_path);
                                } else {
                                    record_transient_retry(&mut failed_cache, retry_path, retry_meta.size, retry_meta.mtime);
                                }
                            }
                        }
                    }

                    // 2. 内核事件队列溢出时执行一次防抖对账
                    if let Some(ov_at) = overflow_reconcile_at
                        && now >= ov_at
                    {
                        overflow_reconcile_at = None;
                        korafs_core::db::sweep_orphan_thumbs(&core.db, &core.config.media.thumbs_dir).await;
                        let generated = run_backfill_pass(&core, &thumbs, &hls, &mut pending, &mut failed_cache).await;
                        if generated > 0 {
                            tracing::info!("Post-overflow thumbnail reconciliation generated {} cached thumbnails", generated);
                        }
                    }

                    // 3. 兜底模式（仅网络盘/FUSE/超监听上限启用）：使用静默窗口防抖，避免下载持续写入导致反复全盘扫描
                    if handle.needs_disk_fallback {
                        let core_snap = core.clone();
                        let cur_snap = tokio::task::spawn_blocking(move || snapshot_mount_disk_usage(&core_snap))
                            .await
                            .unwrap_or_default();
                        if cur_snap != last_disk_snap {
                            last_disk_snap = cur_snap;
                            disk_dirty_since.get_or_insert(now);
                            disk_last_change = Some(now);
                        }
                        if let (Some(dirty_since), Some(last_chg)) = (disk_dirty_since, disk_last_change) {
                            let quiet_enough = now.duration_since(last_chg) >= Duration::from_secs(DISK_FALLBACK_QUIET_SECS);
                            let deferred_too_long = now.duration_since(dirty_since) >= Duration::from_secs(DISK_FALLBACK_MAX_DEFER_SECS);
                            if quiet_enough || deferred_too_long {
                                disk_dirty_since = None;
                                disk_last_change = None;
                                korafs_core::db::sweep_orphan_thumbs(&core.db, &core.config.media.thumbs_dir).await;
                                let generated = run_backfill_pass(&core, &thumbs, &hls, &mut pending, &mut failed_cache).await;
                                if generated > 0 {
                                    tracing::info!(
                                        "Fallback quiet-window backfill generated {} cached thumbnails",
                                        generated
                                    );
                                }
                                let core_snap2 = core.clone();
                                last_disk_snap = tokio::task::spawn_blocking(move || snapshot_mount_disk_usage(&core_snap2))
                                    .await
                                    .unwrap_or_default();
                            }
                        }
                    }
                }
            }
        }
    });
}


/// 将批量删除事件中的路径按父目录前缀合并去重（例如删除含 5000 个文件的文件夹时合并为 1 条目录前缀）
pub(crate) fn coalesce_removed_paths(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    if paths.len() <= 1 {
        return paths;
    }
    paths.sort_by_key(|p| p.as_os_str().len());
    let mut out: Vec<PathBuf> = Vec::with_capacity(paths.len().min(64));
    for p in paths {
        if !out.iter().any(|parent| p.starts_with(parent)) {
            out.push(p);
        }
    }
    out
}

async fn flush_pending_removals(
    core: &CoreState,
    thumbs: &ThumbManager,
    pending_removals: &mut Vec<PathBuf>,
    pending: &mut HashMap<PathBuf, PendingMedia>,
    failed_cache: &mut HashMap<PathBuf, RetryEntry>,
) {
    if pending_removals.is_empty() {
        return;
    }
    let batch = std::mem::take(pending_removals);
    let coalesced = coalesce_removed_paths(batch);
    pending.retain(|k, _| !coalesced.iter().any(|p| k.starts_with(p)));
    failed_cache.retain(|k, _| !coalesced.iter().any(|p| k.starts_with(p)));
    for p in &coalesced {
        thumbs.purge_corrupt_prefix(p);
    }

    if coalesced.len() > REMOVAL_BULK_SWEEP_THRESHOLD {
        // 离散文件大批量删除时直接执行一次孤儿对账，避免数百次独立 SQLite LIKE 查询
        korafs_core::db::sweep_orphan_thumbs(&core.db, &core.config.media.thumbs_dir).await;
    } else {
        for p in coalesced {
            purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &p).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_temp_and_sidecar_detection() {
        assert!(is_temp_download_file(Path::new("/data/movie.mp4.!qB")));
        assert!(is_temp_download_file(Path::new("/data/movie.mp4.aria2")));
        assert!(is_temp_download_file(Path::new("/data/movie.mkv.part")));
        assert!(is_temp_download_file(Path::new("/data/movie.mp4.xltd")));
        assert!(is_temp_download_file(Path::new("/data/clip.tmp.mp4")));
        assert!(is_temp_download_file(Path::new("/data/clip.tmp")));
        assert!(is_temp_download_file(Path::new("/data/clip.crdownload")));
        assert!(is_temp_download_file(Path::new("/data/clip.downloading")));
        assert!(!is_temp_download_file(Path::new("/data/movie.mp4")));

        assert!(!is_media_candidate(Path::new("/data/movie.mp4.!qB")));
        assert!(!is_media_candidate(Path::new("/data/movie.mp4.aria2")));
        assert!(is_media_candidate(Path::new("/data/movie.mp4")));
        assert!(is_media_candidate(Path::new("/data/photo.jpg")));

        assert_eq!(
            strip_downloader_sidecar(Path::new("/data/movie.mp4.aria2")),
            Some(PathBuf::from("/data/movie.mp4"))
        );
        assert_eq!(
            strip_downloader_sidecar(Path::new("/data/movie.mp4.xltd.cfg")),
            Some(PathBuf::from("/data/movie.mp4"))
        );
        assert_eq!(strip_downloader_sidecar(Path::new("/data/movie.mp4")), None);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_inotify_download_lifecycle_and_delete() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join(format!("korafs_watch_test_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();

        let mut handle = watcher::start_mount_watcher(vec![tmp.clone()], vec![], None);
        assert!(!handle.needs_disk_fallback, "local temp dir should use pure inotify without disk fallback");

        // 1. 模拟下载器持续写入（未关闭句柄）：不应触发 MediaCandidate 事件
        let movie = tmp.join("demo.mp4");
        let sidecar = tmp.join("demo.mp4.aria2");
        std::fs::write(&sidecar, b"aria2-state").unwrap();
        {
            let mut f = std::fs::File::create(&movie).unwrap();
            f.write_all(b"chunk1").unwrap();
            f.flush().unwrap();
            // 仍打开写入时不应有 MediaCandidate
            let early = tokio::time::timeout(Duration::from_millis(120), handle.rx.recv()).await;
            assert!(early.is_err(), "open write must not fire MediaCandidate while downloading");
            f.write_all(b"chunk2").unwrap();
        }
        // 关闭句柄后立即收到 MediaCandidate
        let ev1 = tokio::time::timeout(Duration::from_secs(2), handle.rx.recv()).await.unwrap().unwrap();
        assert!(matches!(ev1, FsChangeEvent::MediaCandidate(ref p) if p == &movie));
        assert!(has_active_download_sidecar(&movie));

        // 2. 删除 .aria2 伴随控制文件：自动再次触发 MediaCandidate(movie)
        std::fs::remove_file(&sidecar).unwrap();
        let ev2 = tokio::time::timeout(Duration::from_secs(2), handle.rx.recv()).await.unwrap().unwrap();
        assert!(matches!(ev2, FsChangeEvent::MediaCandidate(ref p) if p == &movie));
        assert!(!has_active_download_sidecar(&movie));

        // 3. 删除媒体文件：实时触发 PathRemoved(movie)
        std::fs::remove_file(&movie).unwrap();
        let ev3 = tokio::time::timeout(Duration::from_secs(2), handle.rx.recv()).await.unwrap().unwrap();
        assert!(matches!(ev3, FsChangeEvent::PathRemoved(ref p) if p == &movie));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_coalesce_removed_paths_collapses_subtree() {
        let mut paths = Vec::new();
        for i in 0..1000 {
            paths.push(PathBuf::from(format!("/data/Movies/BigPack/clip_{i}.mp4")));
        }
        paths.push(PathBuf::from("/data/Movies/BigPack"));
        paths.push(PathBuf::from("/data/Photos/single.jpg"));
        let coalesced = coalesce_removed_paths(paths);
        assert_eq!(coalesced.len(), 2);
        assert!(coalesced.contains(&PathBuf::from("/data/Movies/BigPack")));
        assert!(coalesced.contains(&PathBuf::from("/data/Photos/single.jpg")));
    }

    #[test]
    fn test_ancestor_aria2_and_active_roots_and_corrupt_precision() {
        let tmp = std::env::temp_dir().join(format!("korafs_dl_detect_{}", uuid::Uuid::new_v4().simple()));
        let movie_dir = tmp.join("MovieFolder").join("CD1");
        std::fs::create_dir_all(&movie_dir).unwrap();
        let mkv = movie_dir.join("part1.mkv");
        std::fs::write(&mkv, b"fake").unwrap();

        assert!(!has_active_download_sidecar(&mkv));
        let parent_aria2 = tmp.join("MovieFolder.aria2");
        std::fs::write(&parent_aria2, b"aria2").unwrap();
        assert!(has_active_download_sidecar(&mkv), "ancestor folder .aria2 must mark nested files as downloading");
        std::fs::remove_file(&parent_aria2).unwrap();
        assert!(!has_active_download_sidecar(&mkv));

        // 活跃任务路径同步（即使下载器未启用 .!qB/.part 后缀也能准确识别）
        let cfg = MediaConfig {
            ffmpeg_bin: "ffmpeg".into(),
            ffprobe_bin: "ffprobe".into(),
            hwaccel: "auto".into(),
            hls_tmp_dir: tmp.join("hls"),
            hls_idle_timeout_sec: 60,
            probe_workers: 1,
            thumbs_dir: tmp.join("thumbs"),
            thumb_workers: 1,
            sevenzip_bin: "7z".into(),
            max_extract_gb: 50,
        };
        let mgr = ThumbManager::new(cfg);
        assert!(!mgr.is_downloading_path(&mkv));
        mgr.set_active_download_paths(vec![std::fs::canonicalize(tmp.join("MovieFolder")).unwrap()]);
        assert!(mgr.is_downloading_path(&mkv));
        mgr.set_active_download_paths(vec![]);
        assert!(!mgr.is_downloading_path(&mkv));

        // 损坏判定精确度：明确容器/流损坏才返回 true，普通 seek EOF / corrupt 警告不误判
        assert!(is_corrupt_ffmpeg_stderr("Invalid data found when processing input"));
        assert!(is_corrupt_ffmpeg_stderr("[mov,mp4] moov atom not found"));
        assert!(!is_corrupt_ffmpeg_stderr("End of file"));
        assert!(!is_corrupt_ffmpeg_stderr("corrupt decoded frame discarded"));

        // 外部临时文件过滤 + 失败冷却抑制 + worker 上限收敛
        assert!(is_temp_download_file(Path::new("/data/video.mp4.tmp.mp4")));
        assert!(is_temp_download_file(Path::new("/data/video.tmp")));
        assert!(is_temp_download_file(Path::new("/data/video.crdownload")));
        assert!(is_temp_download_file(Path::new("/data/video.download")));
        assert!(is_temp_download_file(Path::new("/data/video.downloading")));
        assert!(!is_media_candidate(Path::new("/data/video.mp4.tmp.mp4")));
        assert!(mgr.max_workers <= std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).max(1));
        assert!(!mgr.is_in_failed_cooldown(&mkv, 10, 20));
        mgr.mark_failed_cooldown(&mkv, 10, 20);
        assert!(mgr.is_in_failed_cooldown(&mkv, 10, 20));
        assert!(!mgr.is_in_failed_cooldown(&mkv, 11, 20));
        mgr.purge_corrupt_prefix(&mkv);
        assert!(!mgr.is_in_failed_cooldown(&mkv, 10, 20));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
