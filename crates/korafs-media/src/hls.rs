use crate::decision::{decide_play_mode, ClientMediaCaps};
use crate::hwaccel::{apply_input_hwaccel, apply_video_encoder, detect_hw_pipeline, detect_hw_pipeline_cached, HwPipeline};
use crate::probe::probe_file;
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::Response,
    Json,
};
use dashmap::DashMap;
use korafs_auth::jwt::AuthUser;
use korafs_core::config::MediaConfig;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use korafs_core::http_stream::serve_cached_file_with_range;
use serde::{Deserialize, Serialize};
use std::path::Path as StdPath;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

pub struct HlsSession {
    pub user_id: i64,
    pub dir: std::path::PathBuf,
    pub child: Mutex<Child>,
    pub last_heartbeat: AtomicI64,
}

impl HlsSession {
    async fn terminate(self) {
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
        drop(child);
        let _ = tokio::fs::remove_dir_all(&self.dir).await;
    }
}

pub struct HlsManager {
    pub config: MediaConfig,
    pub sessions: DashMap<String, HlsSession>,
    admission: Mutex<()>,
}

fn ensure_private_hls_dir(dir: &StdPath) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        if let Ok(meta) = std::fs::symlink_metadata(dir) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "HLS temp directory must be a regular directory",
                ));
            }
            let euid = unsafe { libc::geteuid() };
            if meta.uid() != euid {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "HLS temp directory is owned by another user",
                ));
            }
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            return Ok(());
        }
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

impl HlsManager {
    pub fn new(config: MediaConfig) -> Self {
        let _ = std::fs::remove_dir_all(&config.hls_tmp_dir);
        if let Err(e) = ensure_private_hls_dir(&config.hls_tmp_dir) {
            tracing::warn!("Failed to prepare private HLS dir {}: {e}", config.hls_tmp_dir.display());
        }
        Self { config, sessions: DashMap::new(), admission: Mutex::new(()) }
    }

    pub fn is_session_active(&self, id: &str) -> bool {
        self.sessions.contains_key(id)
    }

    pub async fn kill_all(&self) {
        let keys: Vec<String> = self.sessions.iter().map(|e| e.key().clone()).collect();
        for key in keys {
            if let Some((_, sess)) = self.sessions.remove(&key) {
                sess.terminate().await;
            }
        }
    }
}

pub fn spawn_reaper(hls: Arc<HlsManager>, core: CoreState) {
    tokio::spawn(async move {
        let timeout = (hls.config.hls_idle_timeout_sec as i64).clamp(20, 60);
        loop {
            let interval = if hls.sessions.is_empty() { 30 } else { 5 };
            tokio::select! {
                _ = core.shutdown_token.cancelled() => {
                    break;
                }
                _ = tokio::time::sleep(std::time::Duration::from_secs(interval)) => {}
            }
            if hls.sessions.is_empty() {
                continue;
            }
            let now = chrono::Utc::now().timestamp();
            let mut expired = Vec::new();
            for entry in hls.sessions.iter() {
                if now - entry.value().last_heartbeat.load(Ordering::Relaxed) > timeout {
                    expired.push(entry.key().clone());
                } else if let Ok(mut child) = entry.value().child.try_lock() {
                    let _ = child.try_wait();
                }
            }
            for id in expired {
                if let Some((_, sess)) = hls.sessions.remove(&id) {
                    sess.terminate().await;
                    tracing::info!("Reaped idle HLS session {}", id);
                }
            }
        }
    });
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
pub struct ProbeQuery {
    pub mount: String,
    pub path: String,
    pub audio_index: Option<usize>,
    #[serde(default, deserialize_with = "korafs_core::http_stream::deserialize_lenient_bool")]
    pub hevc_ok: bool,
    #[serde(default, deserialize_with = "korafs_core::http_stream::deserialize_lenient_bool")]
    pub hevc10_ok: bool,
    #[serde(default = "default_true", deserialize_with = "korafs_core::http_stream::deserialize_lenient_bool")]
    pub vp9_ok: bool,
    #[serde(default, deserialize_with = "korafs_core::http_stream::deserialize_lenient_bool")]
    pub av1_ok: bool,
    #[serde(default, deserialize_with = "korafs_core::http_stream::deserialize_lenient_bool")]
    pub mkv_ok: bool,
    #[serde(default, deserialize_with = "korafs_core::http_stream::deserialize_lenient_bool")]
    pub ac3_ok: bool,
    #[serde(default, deserialize_with = "korafs_core::http_stream::deserialize_lenient_bool")]
    pub eac3_ok: bool,
}

#[derive(Serialize)]
pub struct LocalSubFile {
    pub name: String,
    pub path: String,
    pub format: String,
}

type SubtitleFileTuple = (String, String, String);
type DirSubtitleCache = DashMap<std::path::PathBuf, (u64, Vec<SubtitleFileTuple>)>;

fn dir_subtitle_cache() -> &'static DirSubtitleCache {
    static CACHE: std::sync::OnceLock<DirSubtitleCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(DashMap::new)
}

pub async fn scan_external_subtitles(full: &StdPath, clean_rel: &str) -> Vec<LocalSubFile> {
    let mut external_subs = Vec::new();
    let stem = full.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    if stem.is_empty() {
        return external_subs;
    }
    let Some(parent) = full.parent() else {
        return external_subs;
    };
    let rel_dir = StdPath::new(clean_rel)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir_mtime = tokio::fs::metadata(parent)
        .await
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let cache = dir_subtitle_cache();
    let sub_files: Vec<(String, String, String)> = if dir_mtime > 0
        && let Some(hit) = cache.get(parent)
        && hit.0 == dir_mtime
    {
        hit.1.clone()
    } else {
        let mut collected = Vec::new();
        if let Ok(mut rd) = tokio::fs::read_dir(parent).await {
            while let Ok(Some(ent)) = rd.next_entry().await {
                let fname = ent.file_name().to_string_lossy().into_owned();
                let lower = fname.to_lowercase();
                if let Some((_, ext)) = lower.rsplit_once('.')
                    && matches!(ext, "srt" | "ass" | "ssa" | "vtt")
                {
                    let ext_owned = ext.to_string();
                    collected.push((lower, fname, ext_owned));
                }
            }
        }
        if dir_mtime > 0 {
            if cache.len() >= 256 {
                crate::probe::trim_dashmap(cache, 64);
            }
            cache.insert(parent.to_path_buf(), (dir_mtime, collected.clone()));
        }
        collected
    };
    for (lower, fname, ext) in sub_files {
        let stem_matched = lower
            .strip_prefix(&stem)
            .and_then(|rest| rest.chars().next())
            .is_some_and(|ch| matches!(ch, '.' | '-' | '_' | ' ' | '[' | '('));
        if stem_matched {
            let sub_rel = if rel_dir.is_empty() {
                fname.clone()
            } else {
                format!("{rel_dir}/{fname}")
            };
            external_subs.push(LocalSubFile {
                name: fname,
                path: sub_rel,
                format: ext,
            });
        }
    }
    external_subs
}

pub async fn probe_handler(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<ProbeQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let (_, full, clean_rel) =
        core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let ff_bin = core.config.media.ffmpeg_bin.clone();
    let hw_req = core.config.media.hwaccel.clone();
    let (info_res, pipe_res, external_subs) = tokio::join!(
        probe_file(&core.config.media.ffprobe_bin, &full, core.config.media.probe_workers),
        async {
            if let Some(p) = detect_hw_pipeline_cached(&hw_req) {
                Ok(p)
            } else {
                tokio::task::spawn_blocking(move || detect_hw_pipeline(&ff_bin, &hw_req)).await
            }
        },
        scan_external_subtitles(&full, &clean_rel),
    );
    let info = match info_res {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!("ffprobe failed for {}: {}, falling back to transcode-safe metadata", full.display(), e);
            let ext = full.extension().and_then(|x| x.to_str()).unwrap_or("matroska").to_ascii_lowercase();
            crate::probe::MediaInfo {
                duration_sec: 0.0,
                container: if ext == "mkv" { "matroska".into() } else { ext },
                video_codec: None,
                audio_codec: None,
                width: None,
                height: None,
                fps: None,
                bit_rate: None,
                title: None,
                pix_fmt: None,
                video_profile: None,
                is_interlaced: false,
                audio_tracks: Vec::new(),
                subtitle_tracks: Vec::new(),
            }
        }
    };
    let pipeline = pipe_res.unwrap_or(HwPipeline::Software);
    let caps = ClientMediaCaps {
        hevc_ok: q.hevc_ok,
        hevc10_ok: q.hevc10_ok,
        vp9_ok: q.vp9_ok,
        av1_ok: q.av1_ok,
        mkv_ok: q.mkv_ok,
        ac3_ok: q.ac3_ok,
        eac3_ok: q.eac3_ok,
    };
    let mode = decide_play_mode(&info, q.audio_index, pipeline, caps);
    Ok(Json(serde_json::json!({
        "info": info,
        "play_mode": mode,
        "hw_pipeline": pipeline,
        "external_subtitles": external_subs,
    })))
}

#[derive(Deserialize)]
pub struct StartHlsReq {
    #[serde(default)]
    pub mount: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub start_sec: f64,
    pub audio_index: Option<usize>,
    #[serde(default)]
    pub force_transcode: bool,
    #[serde(default)]
    pub video_codec: Option<String>,
    #[serde(default)]
    pub audio_codec: Option<String>,
    #[serde(default)]
    pub is_interlaced: bool,
}

#[derive(Clone, Copy)]
struct HlsAttempt {
    pipeline: Option<HwPipeline>,
    use_hw_decode: bool,
    force_audio_transcode: bool,
    force_genpts: bool,
    use_mpegts: bool,
}

fn build_hls_ffmpeg_cmd(
    ffmpeg_bin: &str,
    input_arg: &str,
    out_dir: &StdPath,
    playlist: &StdPath,
    req: &StartHlsReq,
    attempt: HlsAttempt,
    fps: Option<f64>,
) -> Command {
    let HlsAttempt { pipeline, use_hw_decode, force_audio_transcode, force_genpts, use_mpegts } = attempt;
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.kill_on_drop(true);
    cmd.stdin(std::process::Stdio::null());
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let base_threads = if matches!(pipeline, Some(HwPipeline::Software)) {
        (cpus * 3 / 4).clamp(2, 6).to_string()
    } else {
        "2".to_string()
    };
    cmd.args(["-y", "-v", "error", "-threads", &base_threads]);
    if matches!(pipeline, Some(HwPipeline::Software)) && cpus <= 2 {
        crate::apply_subprocess_priority(&mut cmd, crate::SubprocessPriority::TranscodeSoft);
    }
    if let Some(pipe) = pipeline {
        apply_input_hwaccel(&mut cmd, pipe, use_hw_decode);
    }
    if req.start_sec.is_finite() && req.start_sec > 0.5 {
        // 视频直通（-c:v copy）配合音频转码时必须启用 -noaccurate_seek，让音视频同时对齐到同一关键帧起点，
        // 避免默认 accurate_seek 仅裁剪音频却回退视频关键帧导致 2~10 秒音画不同步
        if pipeline.is_none() {
            cmd.arg("-noaccurate_seek");
        }
        cmd.args(["-ss", &format!("{:.2}", req.start_sec)]);
    }
    // 视频直通拷贝（-c:v copy）禁用 +genpts，防止含 B 帧的 MKV/MP4 触发 non monotonically increasing dts 导致 FFmpeg 直接报错退出
    let fflags = if pipeline.is_some() || force_genpts {
        "+genpts+discardcorrupt"
    } else {
        "+discardcorrupt"
    };
    cmd.args([
        "-fflags", fflags,
        "-protocol_whitelist", "file",
        "-probesize", "1500000",
        "-analyzeduration", "1500000",
        "-i",
    ])
    .arg(input_arg)
    .args(["-map", "0:V:0?"]);
    if let Some(a_idx) = req.audio_index {
        cmd.args(["-map", &format!("0:{a_idx}?")]);
    } else {
        cmd.args(["-map", "0:a:0?"]);
    }

    if let Some(pipe) = pipeline {
        apply_video_encoder(&mut cmd, pipe, req.is_interlaced, use_hw_decode, fps);
    } else {
        cmd.args(["-c:v", "copy"]);
        if req
            .video_codec
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("hevc"))
        {
            cmd.args(["-tag:v", "hvc1"]);
        }
    }

    // 浏览器原生支持的 AAC/MP3 允许音频直接拷贝，其余 AC3/EAC3/DTS/TrueHD/PCM 统一转码为 48kHz 双声道 AAC
    // （fMP4 封装器会对 ADTS AAC 自动补齐 asc，不强制手写 -bsf:a aac_adtstoasc，避免非 ADTS 流报错）
    let can_copy_audio = !force_audio_transcode
        && pipeline.is_none()
        && req
            .audio_codec
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("aac") || c.eq_ignore_ascii_case("mp3"));
    if can_copy_audio {
        cmd.args(["-c:a", "copy"]);
    } else {
        cmd.args(["-c:a", "aac", "-ac", "2", "-ar", "48000", "-b:a", "192k", "-af", "aresample=async=1000"]);
    }
    cmd.args([
        "-avoid_negative_ts", "make_non_negative",
        "-muxdelay", "0",
        "-muxpreload", "0",
        "-max_muxing_queue_size", "2048",
        "-f", "hls",
        "-hls_playlist_type", "event",
        "-hls_init_time", "1",
        "-hls_time", "2",
        "-hls_list_size", "0",
        "-hls_flags", "independent_segments+temp_file",
    ]);
    if use_mpegts {
        cmd.args([
            "-hls_segment_type", "mpegts",
            "-hls_segment_filename", &out_dir.join("seg_%05d.ts").to_string_lossy(),
        ]);
    } else {
        cmd.args([
            "-hls_segment_type", "fmp4",
            "-hls_fmp4_init_filename", "init.mp4",
            "-hls_segment_filename", &out_dir.join("seg_%05d.m4s").to_string_lossy(),
        ]);
    }
    cmd.arg(playlist);
    cmd
}

async fn wait_first_hls_segment(child: &mut Child, playlist: &StdPath, max_ticks: usize) -> bool {
    // 40ms 轮询显著降低低配机/高负载下的无谓 read_to_string 系统调用
    let polls = (max_ticks * 6) / 4;
    for _ in 0..polls.max(1) {
        if tokio::fs::read_to_string(playlist)
            .await
            .is_ok_and(|c| c.contains(".m4s") || c.contains(".ts"))
        {
            return true;
        }
        if child.try_wait().is_ok_and(|s| s.is_some()) {
            return tokio::fs::read_to_string(playlist)
                .await
                .is_ok_and(|c| c.contains(".m4s") || c.contains(".ts"));
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
    tokio::fs::read_to_string(playlist)
        .await
        .is_ok_and(|c| c.contains(".m4s") || c.contains(".ts"))
}

pub async fn start_hls(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hls): State<Arc<HlsManager>>,
    Json(req): Json<StartHlsReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    let (_, full, _) = core
        .mounts
        .resolve_for_user(&req.mount, &req.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let mut req = req;
    if !tokio::fs::metadata(&full).await.is_ok_and(|m| m.is_file()) {
        return Err(AppError::BadRequest("播放目标必须是有效视频文件".into()));
    }
    let check_full = full.clone();
    if tokio::task::spawn_blocking(move || crate::probe::is_disallowed_media_playlist(&check_full))
        .await
        .unwrap_or(false)
    {
        return Err(AppError::Forbidden("不支持该媒体播放列表格式".into()));
    }

    // 以后端缓存 probe 结果为准校验编码与音轨参数，避免信任客户端伪造字段
    let probed = probe_file(&hls.config.ffprobe_bin, &full, core.config.media.probe_workers).await.ok();
    let mut probed_fps: Option<f64> = None;
    if let Some(info) = probed {
        probed_fps = info.fps;
        req.video_codec = info.video_codec;
        req.is_interlaced = info.is_interlaced;
        if let Some(req_idx) = req.audio_index {
            if let Some(track) = info.audio_tracks.iter().find(|t| t.index == req_idx) {
                req.audio_codec = Some(track.codec.clone());
            } else {
                req.audio_index = None;
                req.audio_codec = info.audio_codec;
            }
        } else {
            req.audio_codec = info.audio_codec;
        }
        if !req.start_sec.is_finite() || req.start_sec < 0.0 {
            req.start_sec = 0.0;
        } else if info.duration_sec.is_finite() && info.duration_sec > 1.0 {
            req.start_sec = req.start_sec.min((info.duration_sec - 0.5).max(0.0));
        }
    } else if !req.start_sec.is_finite() || req.start_sec < 0.0 {
        req.start_sec = 0.0;
    }

    // 在启动 FFmpeg 之前强制并发准入：先驱逐同一用户最旧会话，若全部被其他用户占满则返回 429
    const MAX_HLS_SESSIONS: usize = 4;
    let _admit = hls.admission.lock().await;
    while hls.sessions.len() >= MAX_HLS_SESSIONS {
        let own_oldest = hls
            .sessions
            .iter()
            .filter(|entry| entry.value().user_id == user.user_id)
            .map(|entry| (entry.key().clone(), entry.value().last_heartbeat.load(Ordering::Relaxed)))
            .min_by_key(|(_, hb)| *hb);
        if let Some((evict_id, _)) = own_oldest {
            if let Some((_, sess)) = hls.sessions.remove(&evict_id) {
                sess.terminate().await;
                tracing::info!("Evicted own oldest HLS session {} due to concurrency cap", evict_id);
            }
        } else {
            return Err(AppError::TooManyRequests("当前转码并发已满，请稍后再试".into()));
        }
    }

    let input_arg = full.to_string_lossy().into_owned();
    let session_id = uuid::Uuid::new_v4().simple().to_string();
    let mut base_tmp = hls.config.hls_tmp_dir.clone();
    let mut out_dir = base_tmp.join(&session_id);
    if let Err(e) = ensure_private_hls_dir(&base_tmp)
        .and_then(|()| ensure_private_hls_dir(&out_dir))
    {
        tracing::warn!("Primary HLS tmp dir unavailable ({e}), falling back to private temp dir");
        base_tmp = std::env::temp_dir().join(format!("korafs_hls_{}", std::process::id()));
        out_dir = base_tmp.join(&session_id);
        let b = base_tmp.clone();
        let o = out_dir.clone();
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            ensure_private_hls_dir(&b)?;
            ensure_private_hls_dir(&o)
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
    }
    struct HlsDirCleanupGuard {
        dir: std::path::PathBuf,
        armed: bool,
    }
    impl Drop for HlsDirCleanupGuard {
        fn drop(&mut self) {
            if self.armed {
                let d = std::mem::take(&mut self.dir);
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn_blocking(move || {
                        let _ = std::fs::remove_dir_all(&d);
                    });
                } else {
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }
    let mut dir_guard = HlsDirCleanupGuard {
        dir: out_dir.clone(),
        armed: true,
    };
    let playlist = out_dir.join("index.m3u8");

    // 构造无缝降级链路：视频直出重封装(Remux) -> 硬解+硬编 -> 软解+硬编(兼容 10bit/AV1/VC-1/RMVB 等) -> 多核软编 libx264
    let detected_hw = if let Some(p) = detect_hw_pipeline_cached(&hls.config.hwaccel) {
        p
    } else {
        let ff_bin_probe = hls.config.ffmpeg_bin.clone();
        let hw_req_probe = hls.config.hwaccel.clone();
        tokio::task::spawn_blocking(move || detect_hw_pipeline(&ff_bin_probe, &hw_req_probe))
            .await
            .unwrap_or(HwPipeline::Software)
    };

    let mut attempts: Vec<HlsAttempt> = Vec::new();
    let remux_video_supported = matches!(
        req.video_codec.as_deref().map(|c| c.to_ascii_lowercase()).as_deref(),
        None | Some("h264" | "hevc" | "vp9" | "av1")
    );
    if !req.force_transcode && !req.is_interlaced && remux_video_supported {
        let would_copy_audio = req
            .audio_codec
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("aac") || c.eq_ignore_ascii_case("mp3"));
        attempts.push(HlsAttempt { pipeline: None, use_hw_decode: false, force_audio_transcode: false, force_genpts: false, use_mpegts: false });
        if would_copy_audio {
            attempts.push(HlsAttempt { pipeline: None, use_hw_decode: false, force_audio_transcode: true, force_genpts: false, use_mpegts: false });
        }
        // 部分 MKV 缺少 DTS 或时间戳异常，补一次 +genpts 视频直通重试
        attempts.push(HlsAttempt { pipeline: None, use_hw_decode: false, force_audio_transcode: true, force_genpts: true, use_mpegts: false });
    }
    if detected_hw.is_hardware() {
        // 隔行扫描视频需经软件 yadif 去隔行滤镜，跳过硬件帧解码路径以免 hwaccel 像素格式不兼容
        if detected_hw.has_hw_decode() && !req.is_interlaced {
            attempts.push(HlsAttempt { pipeline: Some(detected_hw), use_hw_decode: true, force_audio_transcode: true, force_genpts: true, use_mpegts: false });
        }
        attempts.push(HlsAttempt { pipeline: Some(detected_hw), use_hw_decode: false, force_audio_transcode: true, force_genpts: true, use_mpegts: false });
    }
    attempts.push(HlsAttempt { pipeline: Some(HwPipeline::Software), use_hw_decode: false, force_audio_transcode: true, force_genpts: true, use_mpegts: false });
    // 终极保底：MPEG-TS 封装 + libx264 + AAC，兼容一切异常时间戳/封装的 MKV
    attempts.push(HlsAttempt { pipeline: Some(HwPipeline::Software), use_hw_decode: false, force_audio_transcode: true, force_genpts: true, use_mpegts: true });

    let mut active_pipeline: Option<HwPipeline> = attempts[0].pipeline;
    let mut active_child: Option<Child> = None;

    for (idx, att) in attempts.iter().copied().enumerate() {
        let HlsAttempt { pipeline: pipe, use_hw_decode, force_audio_transcode: force_audio_tc, .. } = att;
        if idx > 0 {
            let _ = tokio::fs::remove_dir_all(&out_dir).await;
            let o = out_dir.clone();
            tokio::task::spawn_blocking(move || ensure_private_hls_dir(&o))
                .await
                .map_err(|e| AppError::Internal(e.to_string()))??;
        }
        let mut cmd = build_hls_ffmpeg_cmd(
            &hls.config.ffmpeg_bin,
            &input_arg,
            &out_dir,
            &playlist,
            &req,
            att,
            probed_fps,
        );
        cmd.stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| AppError::Internal(e.to_string()))?;
        // 立即启动 stderr 排空任务（保留末尾 16 KiB），避免启动阶段写满 64 KiB 管道导致 FFmpeg 死锁
        let stderr_tail_task = child.stderr.take().map(|mut err_pipe| {
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut ring = std::collections::VecDeque::<u8>::with_capacity(16 * 1024);
                let mut chunk = [0u8; 4096];
                while let Ok(n) = err_pipe.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    let excess = ring.len().saturating_add(n).saturating_sub(16 * 1024);
                    for _ in 0..excess {
                        ring.pop_front();
                    }
                    ring.extend(&chunk[..n]);
                }
                let buf: Vec<u8> = ring.into_iter().collect();
                let s = String::from_utf8_lossy(&buf);
                s.lines().rev().take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ")
            })
        });
        let wait_ticks = if pipe.is_none() { 220 } else { 150 };
        let ready = wait_first_hls_segment(&mut child, &playlist, wait_ticks).await;
        let still_alive = ready || matches!(child.try_wait(), Ok(None));
        if ready || (idx + 1 == attempts.len() && still_alive) {
            active_pipeline = pipe;
            active_child = Some(child);
            break;
        }
        let _ = child.kill().await;
        let _ = child.wait().await;
        let err_tail = if let Some(t) = stderr_tail_task {
            tokio::time::timeout(std::time::Duration::from_secs(1), t)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
        } else {
            String::new()
        };
        tracing::warn!(
            "HLS attempt {} (pipeline={}, hw_decode={}, force_audio_tc={}) failed; falling back. stderr={}",
            idx + 1,
            pipe.map(|p| p.as_str()).unwrap_or("remux"),
            use_hw_decode,
            force_audio_tc,
            err_tail
        );
    }

    let child = active_child.ok_or_else(|| AppError::Internal("视频转码启动失败，不支持该编码格式或文件已损坏".into()))?;

    hls.sessions.insert(
        session_id.clone(),
        HlsSession {
            user_id: user.user_id,
            dir: out_dir,
            child: Mutex::new(child),
            last_heartbeat: AtomicI64::new(chrono::Utc::now().timestamp()),
        },
    );
    drop(_admit);
    dir_guard.armed = false;
    core.mark_media_stream_active();

    Ok(Json(serde_json::json!({
        "session_id": session_id,
        "playlist_url": format!("/api/v1/media/hls/{}/index.m3u8", session_id),
        "pipeline": active_pipeline.map(|p| p.as_str()).unwrap_or("remux"),
    })))
}

pub async fn heartbeat_hls(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hls): State<Arc<HlsManager>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if let Some(sess) = hls.sessions.get(&id) {
        if !user.is_admin() && sess.user_id != user.user_id {
            return Err(AppError::Forbidden("无权操作他人的播放会话".into()));
        }
        sess.last_heartbeat.store(chrono::Utc::now().timestamp(), Ordering::Relaxed);
        core.mark_media_stream_active();
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    Err(AppError::NotFound("播放会话已过期".into()))
}

pub async fn stop_hls(
    user: AuthUser,
    State(hls): State<Arc<HlsManager>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if let Some(sess) = hls.sessions.get(&id)
        && !user.is_admin()
        && sess.user_id != user.user_id
    {
        return Err(AppError::Forbidden("无权停止他人的播放会话".into()));
    }
    if let Some((_, sess)) = hls.sessions.remove(&id) {
        sess.terminate().await;
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

fn is_valid_hls_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_valid_hls_file(file: &str) -> bool {
    if file == "index.m3u8" || file == "init.mp4" {
        return true;
    }
    if let Some(rest) = file.strip_prefix("seg_") {
        let stem = rest
            .strip_suffix(".m4s")
            .or_else(|| rest.strip_suffix(".ts"));
        return stem.is_some_and(|s| !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit()));
    }
    false
}

pub async fn serve_hls_file(
    user: AuthUser,
    method: Method,
    headers: HeaderMap,
    State(core): State<CoreState>,
    State(hls): State<Arc<HlsManager>>,
    Path((id, file)): Path<(String, String)>,
) -> Result<Response, AppError> {
    if !is_valid_hls_id(&id) || !is_valid_hls_file(&file) {
        return Err(AppError::Forbidden("非法路径".into()));
    }
    let sess_dir = {
        let sess = hls
            .sessions
            .get(&id)
            .ok_or_else(|| AppError::NotFound("播放会话已过期".into()))?;
        if !user.is_admin() && sess.user_id != user.user_id {
            return Err(AppError::Forbidden("无权访问他人的播放会话".into()));
        }
        sess.last_heartbeat.store(chrono::Utc::now().timestamp(), Ordering::Relaxed);
        sess.dir.clone()
    };
    core.mark_media_stream_active();
    let is_session_alive = |hls: &HlsManager, sid: &str| -> bool {
        let Some(sess) = hls.sessions.get(sid) else {
            return false;
        };
        if let Ok(mut child) = sess.child.try_lock() {
            !matches!(child.try_wait(), Ok(Some(_)))
        } else {
            true
        }
    };
    let is_m3u8 = file.ends_with(".m3u8");
    let mime = if is_m3u8 {
        "application/vnd.apple.mpegurl"
    } else if file.ends_with(".ts") {
        "video/mp2t"
    } else {
        "video/mp4"
    };
    let cache_ctrl = if is_m3u8 {
        "no-cache, no-store, must-revalidate"
    } else {
        "private, max-age=3600"
    };
    let full = sess_dir.join(&file);
    let can_x_accel = core.config.server.use_x_accel && sess_dir.starts_with(&hls.config.hls_tmp_dir);
    let is_regular_non_symlink = |p: std::path::PathBuf| async move {
        tokio::fs::symlink_metadata(&p)
            .await
            .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
    };
    if can_x_accel {
        if !is_regular_non_symlink(full.clone()).await && is_session_alive(&hls, &id) {
            for _ in 0..126 {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                if is_regular_non_symlink(full.clone()).await || !is_session_alive(&hls, &id) {
                    break;
                }
            }
        }
        if is_regular_non_symlink(full.clone()).await {
            let mut rb = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .header(header::CACHE_CONTROL, cache_ctrl)
                .header("X-Accel-Redirect", format!("/_internal/hls/{id}/{file}"))
                .header("X-Accel-Buffering", "no");
            if !is_m3u8 {
                rb = rb.header(header::ACCEPT_RANGES, "bytes");
            }
            return rb.body(Body::empty()).map_err(|e| AppError::Internal(e.to_string()));
        }
        return Err(AppError::NotFound("视频分片尚未就绪或会话已结束".into()));
    }
    let mut ready = is_regular_non_symlink(full.clone()).await;
    if !ready && is_session_alive(&hls, &id) {
        for _ in 0..126 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            if is_regular_non_symlink(full.clone()).await {
                ready = true;
                break;
            }
            if !is_session_alive(&hls, &id) {
                break;
            }
        }
        if !ready {
            ready = is_regular_non_symlink(full.clone()).await;
        }
    }
    if !ready {
        return Err(AppError::NotFound("视频分片尚未就绪或会话已结束".into()));
    }
    if is_m3u8 {
        let bytes = tokio::fs::read(&full)
            .await
            .map_err(|_| AppError::NotFound("视频分片尚未就绪或会话已结束".into()))?;
        let content_len = bytes.len();
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(bytes)
        };
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CONTENT_LENGTH, content_len)
            .header(header::CACHE_CONTROL, cache_ctrl)
            .header("X-Accel-Buffering", "no")
            .body(body)
            .map_err(|e| AppError::Internal(e.to_string()));
    }
    serve_cached_file_with_range(&full, method, &headers, mime, cache_ctrl).await
}

#[derive(Deserialize)]
pub struct PreviewFrameQuery {
    pub mount: String,
    pub path: String,
    #[serde(default)]
    pub sec: f64,
}

fn preview_cache() -> &'static DashMap<String, Vec<u8>> {
    static CACHE: std::sync::OnceLock<DashMap<String, Vec<u8>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(DashMap::new)
}

fn preview_in_flight() -> &'static DashMap<String, Arc<tokio::sync::Notify>> {
    static MAP: std::sync::OnceLock<DashMap<String, Arc<tokio::sync::Notify>>> = std::sync::OnceLock::new();
    MAP.get_or_init(DashMap::new)
}

struct PreviewInFlightGuard {
    key: String,
    notify: Arc<tokio::sync::Notify>,
}
impl Drop for PreviewInFlightGuard {
    fn drop(&mut self) {
        preview_in_flight().remove(&self.key);
        self.notify.notify_waiters();
    }
}

fn preview_semaphore() -> &'static Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SEM.get_or_init(|| {
        let permits = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 2))
            .unwrap_or(2);
        Arc::new(tokio::sync::Semaphore::new(permits))
    })
}

fn jpeg_response(bytes: Vec<u8>) -> Result<Response, AppError> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CACHE_CONTROL, "private, max-age=3600")
        .body(Body::from(bytes))
        .map_err(|e| AppError::Internal(e.to_string()))
}

async fn extract_preview_jpeg(
    ff_bin: &str,
    full: &StdPath,
    ss_arg: &str,
    fast_seek: bool,
) -> Result<Vec<u8>, AppError> {
    let mut cmd = Command::new(ff_bin);
    cmd.kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .args(["-hide_banner", "-loglevel", "error", "-threads", "1"]);
    if fast_seek {
        cmd.args(["-noaccurate_seek", "-probesize", "1M", "-analyzeduration", "1M"]);
    } else {
        cmd.args(["-probesize", "8M", "-analyzeduration", "5M"]);
    }
    cmd.args(["-protocol_whitelist", "file", "-ss", ss_arg, "-i"])
        .arg(full)
        .args([
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-vf",
            "scale=256:-2:flags=fast_bilinear",
            "-q:v",
            "6",
            "-f",
            "image2pipe",
            "-vcodec",
            "mjpeg",
            "pipe:1",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    crate::apply_subprocess_priority(&mut cmd, crate::SubprocessPriority::ForegroundLow);

    let output = tokio::time::timeout(std::time::Duration::from_secs(6), cmd.output())
        .await
        .map_err(|_| AppError::Internal("预览帧提取超时".into()))?
        .map_err(|e| AppError::Internal(format!("预览帧提取失败: {e}")))?;

    if !output.status.success() || output.stdout.is_empty() {
        return Err(AppError::NotFound("无法生成预览帧".into()));
    }
    Ok(output.stdout)
}

pub async fn preview_frame_handler(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<PreviewFrameQuery>,
) -> Result<Response, AppError> {
    let (_, full, _) =
        core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let meta = tokio::fs::metadata(&full)
        .await
        .map_err(|_| AppError::NotFound("目标视频文件不存在".into()))?;
    if !meta.is_file() {
        return Err(AppError::BadRequest("目标不是文件".into()));
    }
    let mtime_sec = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let target_sec = if q.sec.is_finite() && q.sec > 0.0 {
        q.sec.round() as u64
    } else {
        0
    };
    let cache_key = format!("{}|{}|{}|{}", full.to_string_lossy(), mtime_sec, meta.len(), target_sec);
    let cache = preview_cache();
    let _in_flight = loop {
        if let Some(hit) = cache.get(&cache_key) {
            return jpeg_response(hit.value().clone());
        }
        match preview_in_flight().entry(cache_key.clone()) {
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
                break PreviewInFlightGuard {
                    key: cache_key.clone(),
                    notify,
                };
            }
        }
    };

    let _permit = preview_semaphore()
        .acquire()
        .await
        .map_err(|_| AppError::Internal("预览信号量异常".into()))?;

    if let Some(hit) = cache.get(&cache_key) {
        return jpeg_response(hit.value().clone());
    }

    let check_full = full.clone();
    if tokio::task::spawn_blocking(move || crate::probe::is_disallowed_media_playlist(&check_full))
        .await
        .unwrap_or(false)
    {
        return Err(AppError::Forbidden("不支持该媒体播放列表格式".into()));
    }
    let ff_bin = core.config.media.ffmpeg_bin.clone();
    let ss_arg = format!("{target_sec}");
    let bytes = match extract_preview_jpeg(&ff_bin, &full, &ss_arg, true).await {
        Ok(b) => b,
        Err(AppError::NotFound(_)) => extract_preview_jpeg(&ff_bin, &full, &ss_arg, false).await?,
        Err(e) => return Err(e),
    };
    if cache.len() >= 240 {
        crate::probe::trim_dashmap(cache, 60);
    }
    cache.insert(cache_key, bytes.clone());
    jpeg_response(bytes)
}
