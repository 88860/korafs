use crate::decision::decide_play_mode;
use crate::hwaccel::{apply_input_hwaccel, apply_video_encoder, detect_hw_pipeline, HwPipeline};
use crate::probe::probe_file;
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::Response,
    Json,
};
use dashmap::DashMap;
use korafs_auth::jwt::AuthUser;
use korafs_core::config::MediaConfig;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use serde::{Deserialize, Serialize};
use std::path::Path as StdPath;
use std::sync::Arc;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

pub struct HlsSession {
    pub id: String,
    pub user_id: i64,
    pub child: Mutex<Child>,
    pub last_heartbeat: Mutex<i64>,
}

pub struct HlsManager {
    pub config: MediaConfig,
    pub sessions: DashMap<String, HlsSession>,
}

impl HlsManager {
    pub fn new(config: MediaConfig) -> Self {
        let _ = std::fs::remove_dir_all(&config.hls_tmp_dir);
        let _ = std::fs::create_dir_all(&config.hls_tmp_dir);
        Self { config, sessions: DashMap::new() }
    }

    pub async fn kill_all(&self) {
        let keys: Vec<String> = self.sessions.iter().map(|e| e.key().clone()).collect();
        for key in keys {
            if let Some((_, sess)) = self.sessions.remove(&key) {
                let mut child = sess.child.lock().await;
                let _ = child.kill().await;
                let _ = child.wait().await;
                let _ = tokio::fs::remove_dir_all(self.config.hls_tmp_dir.join(&sess.id)).await;
            }
        }
    }
}

pub fn spawn_reaper(hls: Arc<HlsManager>) {
    tokio::spawn(async move {
        let timeout = (hls.config.hls_idle_timeout_sec as i64).clamp(20, 60);
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let now = chrono::Utc::now().timestamp();
            let mut expired = Vec::new();
            for entry in hls.sessions.iter() {
                if now - *entry.value().last_heartbeat.lock().await > timeout {
                    expired.push(entry.key().clone());
                }
            }
            for id in expired {
                if let Some((_, sess)) = hls.sessions.remove(&id) {
                    let mut child = sess.child.lock().await;
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    let _ = tokio::fs::remove_dir_all(hls.config.hls_tmp_dir.join(&id)).await;
                    tracing::info!("Reaped idle HLS session {}", id);
                }
            }
        }
    });
}

#[derive(Deserialize)]
pub struct ProbeQuery {
    pub mount: String,
    pub path: String,
    pub audio_index: Option<usize>,
    #[serde(default, deserialize_with = "korafs_core::http_stream::deserialize_lenient_bool")]
    pub hevc_ok: bool,
    #[serde(default, deserialize_with = "korafs_core::http_stream::deserialize_lenient_bool")]
    pub mkv_ok: bool,
}

#[derive(Serialize)]
pub struct LocalSubFile {
    pub name: String,
    pub path: String,
    pub format: String,
}

pub async fn scan_external_subtitles(full: &StdPath, clean_rel: &str) -> Vec<LocalSubFile> {
    let mut external_subs = Vec::new();
    let stem = full.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    if let Some(parent) = full.parent() {
        let rel_dir = StdPath::new(clean_rel)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Ok(mut rd) = tokio::fs::read_dir(parent).await {
            while let Ok(Some(ent)) = rd.next_entry().await {
                let fname = ent.file_name().to_string_lossy().into_owned();
                let lower = fname.to_lowercase();
                if lower.starts_with(&stem) {
                    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
                    if matches!(ext, "srt" | "ass" | "ssa" | "vtt") {
                        let sub_rel = if rel_dir.is_empty() {
                            fname.clone()
                        } else {
                            format!("{}/{}", rel_dir, fname)
                        };
                        external_subs.push(LocalSubFile {
                            name: fname,
                            path: sub_rel,
                            format: ext.into(),
                        });
                    }
                }
            }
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
        core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly)?;
    let info = probe_file(&core.config.media.ffprobe_bin, &full)
        .await
        .map_err(AppError::Internal)?;
    let ff_bin = core.config.media.ffmpeg_bin.clone();
    let hw_req = core.config.media.hwaccel.clone();
    let pipeline = tokio::task::spawn_blocking(move || detect_hw_pipeline(&ff_bin, &hw_req))
        .await
        .unwrap_or(HwPipeline::Software);
    let mode = decide_play_mode(&info, q.audio_index, pipeline, q.hevc_ok, q.mkv_ok);
    let external_subs = scan_external_subtitles(&full, &clean_rel).await;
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
}

fn build_hls_ffmpeg_cmd(
    ffmpeg_bin: &str,
    input_arg: &str,
    out_dir: &StdPath,
    playlist: &StdPath,
    req: &StartHlsReq,
    pipeline: Option<HwPipeline>,
) -> Command {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.kill_on_drop(true);
    cmd.stdin(std::process::Stdio::null());
    let base_threads = if matches!(pipeline, Some(HwPipeline::Software)) {
        (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) * 3 / 4)
            .clamp(2, 6)
            .to_string()
    } else {
        "2".to_string()
    };
    cmd.args(["-y", "-v", "error", "-threads", &base_threads]);
    if let Some(pipe) = pipeline {
        apply_input_hwaccel(&mut cmd, pipe);
    }
    let is_http = input_arg.starts_with("http://") || input_arg.starts_with("https://");
    if is_http {
        cmd.args([
            "-reconnect", "1",
            "-reconnect_streamed", "1",
            "-reconnect_delay_max", "5",
            "-rw_timeout", "20000000",
        ]);
    }
    if req.start_sec > 0.5 {
        // 视频直通（-c:v copy）配合音频转码时必须启用 -noaccurate_seek，让音视频同时对齐到同一关键帧起点，
        // 避免默认 accurate_seek 仅裁剪音频却回退视频关键帧导致 2~10 秒音画不同步
        if pipeline.is_none() {
            cmd.arg("-noaccurate_seek");
        }
        cmd.args(["-ss", &format!("{:.2}", req.start_sec)]);
    }
    cmd.args([
        "-probesize", if is_http { "2000000" } else { "500000" },
        "-analyzeduration", if is_http { "1500000" } else { "500000" },
        "-i",
    ])
    .arg(input_arg)
    .args(["-map", "0:V:0?"]);
    if let Some(a_idx) = req.audio_index {
        cmd.args(["-map", &format!("0:{}", a_idx)]);
    } else {
        cmd.args(["-map", "0:a:0?"]);
    }

    if let Some(pipe) = pipeline {
        apply_video_encoder(&mut cmd, pipe);
    } else {
        cmd.args(["-c:v", "copy"]);
        if req.video_codec.as_deref() == Some("hevc") {
            cmd.args(["-tag:v", "hvc1"]);
        }
    }

    // 浏览器原生支持的 AAC/MP3 允许音频直接拷贝，其余 AC3/EAC3/DTS/TrueHD/PCM 统一转码为双声道 AAC
    let can_copy_audio =
        pipeline.is_none() && matches!(req.audio_codec.as_deref(), Some("aac" | "mp3"));
    if can_copy_audio {
        cmd.args(["-c:a", "copy"]);
    } else {
        cmd.args(["-c:a", "aac", "-ac", "2", "-b:a", "192k", "-af", "aresample=async=1000"]);
    }
    cmd.args([
        "-avoid_negative_ts", "make_non_negative",
        "-max_muxing_queue_size", "2048",
        "-f", "hls",
        "-hls_init_time", "1",
        "-hls_time", "2",
        "-hls_list_size", "0",
        "-hls_flags", "independent_segments+temp_file",
        "-hls_segment_type", "fmp4",
        "-hls_fmp4_init_filename", "init.mp4",
        "-hls_segment_filename", &out_dir.join("seg_%05d.m4s").to_string_lossy(),
    ])
    .arg(playlist);
    cmd
}

async fn wait_first_hls_segment(child: &mut Child, playlist: &StdPath, max_ticks: usize) -> bool {
    let polls = max_ticks * 3;
    for _ in 0..polls {
        if tokio::fs::read_to_string(playlist)
            .await
            .is_ok_and(|c| c.contains(".m4s"))
        {
            return true;
        }
        if let Ok(Some(status)) = child.try_wait()
            && !status.success()
        {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    tokio::fs::read_to_string(playlist)
        .await
        .is_ok_and(|c| c.contains(".m4s"))
}

pub async fn start_hls(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hls): State<Arc<HlsManager>>,
    Json(req): Json<StartHlsReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    let input_arg: String = core
        .mounts
        .resolve_for_user(&req.mount, &req.path, &user.root_dir, user.readonly)?
        .1
        .to_string_lossy()
        .into_owned();

    let session_id = uuid::Uuid::new_v4().simple().to_string();
    let out_dir = hls.config.hls_tmp_dir.join(&session_id);
    tokio::fs::create_dir_all(&out_dir).await?;
    let playlist = out_dir.join("index.m3u8");

    let mut active_pipeline = if req.force_transcode {
        let ff_bin = hls.config.ffmpeg_bin.clone();
        let hw_req = hls.config.hwaccel.clone();
        let detected = tokio::task::spawn_blocking(move || detect_hw_pipeline(&ff_bin, &hw_req))
            .await
            .unwrap_or(HwPipeline::Software);
        Some(detected)
    } else {
        None
    };

    let mut cmd = build_hls_ffmpeg_cmd(
        &hls.config.ffmpeg_bin,
        &input_arg,
        &out_dir,
        &playlist,
        &req,
        active_pipeline,
    );
    let mut child = cmd.spawn().map_err(|e| AppError::Internal(e.to_string()))?;

    let ready = wait_first_hls_segment(&mut child, &playlist, 110).await;
    if !ready
        && let Some(pipe) = active_pipeline
        && pipe.is_hardware()
    {
        tracing::warn!(
            "Hardware HLS transcode ({}) failed to produce segment; falling back to multi-core software libx264",
            pipe.as_str()
        );
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = tokio::fs::remove_dir_all(&out_dir).await;
        tokio::fs::create_dir_all(&out_dir).await?;
        active_pipeline = Some(HwPipeline::Software);
        let mut sw_cmd = build_hls_ffmpeg_cmd(
            &hls.config.ffmpeg_bin,
            &input_arg,
            &out_dir,
            &playlist,
            &req,
            active_pipeline,
        );
        child = sw_cmd.spawn().map_err(|e| AppError::Internal(e.to_string()))?;
        let _ = wait_first_hls_segment(&mut child, &playlist, 110).await;
    }

    const MAX_HLS_SESSIONS: usize = 4;
    while hls.sessions.len() >= MAX_HLS_SESSIONS {
        let mut oldest: Option<(String, i64)> = None;
        for entry in hls.sessions.iter() {
            let hb = *entry.value().last_heartbeat.lock().await;
            if oldest.as_ref().is_none_or(|(_, t)| hb < *t) {
                oldest = Some((entry.key().clone(), hb));
               };
        }
        if let Some((evict_id, _)) = oldest {
            if let Some((_, sess)) = hls.sessions.remove(&evict_id) {
                let mut c = sess.child.lock().await;
                let _ = c.kill().await;
                let _ = c.wait().await;
                let _ = tokio::fs::remove_dir_all(hls.config.hls_tmp_dir.join(&evict_id)).await;
                tracing::info!("Evicted oldest HLS session {} due to concurrency cap", evict_id);
            }
        } else {
            break;
        }
    }

    hls.sessions.insert(
        session_id.clone(),
        HlsSession {
            id: session_id.clone(),
            user_id: user.user_id,
            child: Mutex::new(child),
            last_heartbeat: Mutex::new(chrono::Utc::now().timestamp()),
        },
    );

    Ok(Json(serde_json::json!({
        "session_id": session_id,
        "playlist_url": format!("/api/v1/media/hls/{}/index.m3u8", session_id),
        "pipeline": active_pipeline.map(|p| p.as_str()).unwrap_or("remux"),
    })))
}

pub async fn heartbeat_hls(
    user: AuthUser,
    State(hls): State<Arc<HlsManager>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if let Some(sess) = hls.sessions.get(&id) {
        if !user.is_admin() && sess.user_id != user.user_id {
            return Err(AppError::Forbidden("无权操作他人的播放会话".into()));
        }
        *sess.last_heartbeat.lock().await = chrono::Utc::now().timestamp();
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
        let mut child = sess.child.lock().await;
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = tokio::fs::remove_dir_all(hls.config.hls_tmp_dir.join(&id)).await;
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn serve_hls_file(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hls): State<Arc<HlsManager>>,
    Path((id, file)): Path<(String, String)>,
) -> Result<Response, AppError> {
    if id.contains("..")
        || id.contains('/')
        || id.contains('\\')
        || file.contains("..")
        || file.contains('/')
        || file.contains('\\')
    {
        return Err(AppError::Forbidden("非法路径".into()));
    }
    {
        let sess = hls
            .sessions
            .get(&id)
            .ok_or_else(|| AppError::NotFound("播放会话已过期".into()))?;
        if !user.is_admin() && sess.user_id != user.user_id {
            return Err(AppError::Forbidden("无权访问他人的播放会话".into()));
        }
        *sess.last_heartbeat.lock().await = chrono::Utc::now().timestamp();
    }
    if core.config.server.use_x_accel {
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header("X-Accel-Redirect", format!("/_internal/hls/{}/{}", id, file))
            .header("X-Accel-Buffering", "no")
            .body(Body::empty())
            .unwrap());
    }
    let full = hls.config.hls_tmp_dir.join(&id).join(&file);
    let mut bytes = tokio::fs::read(&full).await;
    if bytes.is_err() && hls.sessions.contains_key(&id) {
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            bytes = tokio::fs::read(&full).await;
            if bytes.is_ok() || !hls.sessions.contains_key(&id) {
                break;
            }
        }
    }
    let bytes = bytes?;
    let is_m3u8 = file.ends_with(".m3u8");
    let mime = if is_m3u8 {
        "application/vnd.apple.mpegurl"
    } else {
        "video/mp4"
    };
    let cache_ctrl = if is_m3u8 { "no-cache" } else { "public, max-age=3600" };
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, cache_ctrl)
        .header("X-Accel-Buffering", "no")
        .body(Body::from(bytes))
        .unwrap())
}
