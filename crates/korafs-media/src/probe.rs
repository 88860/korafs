use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;
use tokio::process::Command;

fn probe_cache() -> &'static DashMap<String, (i64, u64, MediaInfo)> {
    static CACHE: OnceLock<DashMap<String, (i64, u64, MediaInfo)>> = OnceLock::new();
    CACHE.get_or_init(DashMap::new)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaInfo {
    pub duration_sec: f64,
    pub container: String,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub bit_rate: Option<u64>,
    pub title: Option<String>,
    #[serde(default)]
    pub pix_fmt: Option<String>,
    #[serde(default)]
    pub video_profile: Option<String>,
    #[serde(default)]
    pub is_interlaced: bool,
    pub audio_tracks: Vec<TrackInfo>,
    pub subtitle_tracks: Vec<TrackInfo>,
}

pub(crate) fn trim_dashmap<K: Eq + std::hash::Hash + Clone, V>(map: &DashMap<K, V>, drop_count: usize) {
    let keys: Vec<K> = map.iter().take(drop_count).map(|e| e.key().clone()).collect();
    for k in keys {
        map.remove(&k);
    }
}

/// 拦截伪装为音视频扩展名的 HLS/ffconcat/SDP 播放列表，防止 FFmpeg 越权读取本地文件或触发外网请求
pub(crate) fn is_disallowed_media_playlist(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 64];
    let n = f.read(&mut head).unwrap_or(0);
    let prefix = &head[..n];
    let upper = String::from_utf8_lossy(prefix).to_ascii_uppercase();
    upper.starts_with("#EXTM3U")
        || upper.starts_with("FFCONCAT VERSION")
        || prefix.starts_with(b"v=0\r\no=")
        || prefix.starts_with(b"v=0\no=")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackInfo {
    pub index: usize,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
}

fn parse_fps_ratio(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if let Some((num_s, den_s)) = s.split_once('/') {
        let num: f64 = num_s.parse().ok()?;
        let den: f64 = den_s.parse().ok()?;
        if den > 0.0 && num > 0.0 {
            let v = (num / den * 100.0).round() / 100.0;
            return if v.is_finite() && v <= 240.0 { Some(v) } else { None };
        }
        None
    } else {
        s.parse::<f64>().ok().filter(|v| *v > 0.0 && *v <= 240.0)
    }
}

pub async fn probe_file(ffprobe_bin: &str, path: &Path, probe_workers: usize) -> Result<MediaInfo, String> {
    let cache_key = path.to_string_lossy().into_owned();
    let sig = tokio::fs::metadata(path).await.ok().map(|m| {
        let mt = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        (mt, m.len())
    });
    if let Some((mt, sz)) = sig
        && let Some(hit) = probe_cache().get(&cache_key)
        && hit.0 == mt
        && hit.1 == sz
    {
        return Ok(hit.2.clone());
    }
    async fn run_ffprobe(
        ffprobe_bin: &str,
        path: &Path,
        limits: Option<(&str, &str)>,
    ) -> Result<serde_json::Value, String> {
        let check_p = path.to_path_buf();
        if tokio::task::spawn_blocking(move || is_disallowed_media_playlist(&check_p))
            .await
            .unwrap_or(false)
        {
            return Err("不支持的播放列表格式".into());
        }
        let mut cmd = Command::new(ffprobe_bin);
        cmd.kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .args(["-v", "quiet", "-protocol_whitelist", "file"]);
        if let Some((probesize, analyze)) = limits {
            cmd.args(["-probesize", probesize, "-analyzeduration", analyze]);
        }
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(12),
            cmd.args(["-print_format", "json", "-show_format", "-show_streams", "-i"])
                .arg(path)
                .output(),
        )
        .await
        .map_err(|_| "媒体元数据探测超时".to_string())?
        .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err("媒体元数据探测失败".into());
        }
        // 使用 lossy UTF-8 解码并清洗非法 ASCII 控制字符，防止含脏标签的 MKV/MP4/AVI 解析崩溃返回 500
        let raw_text = String::from_utf8_lossy(&output.stdout);
        let text: String = raw_text
            .chars()
            .map(|c| if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') { ' ' } else { c })
            .collect();
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    fn probe_semaphore(workers: usize) -> &'static tokio::sync::Semaphore {
        static SEM: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
        SEM.get_or_init(|| {
            let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
            tokio::sync::Semaphore::new(workers.clamp(1, cpus.max(1)))
        })
    }
    let _permit = probe_semaphore(probe_workers).acquire().await.map_err(|e| e.to_string())?;
    let v = match run_ffprobe(ffprobe_bin, path, Some(("2M", "1500000"))).await {
        Ok(val) if val["streams"].as_array().is_some_and(|arr| !arr.is_empty()) => val,
        Ok(_) => match run_ffprobe(ffprobe_bin, path, Some(("10M", "5000000"))).await {
            Ok(val) if val["streams"].as_array().is_some_and(|arr| !arr.is_empty()) => val,
            Ok(_) => run_ffprobe(ffprobe_bin, path, None).await?,
            Err(e) => return Err(e),
        },
        Err(e) => return Err(e),
    };
    let duration_sec = v["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or(0.0);
    let raw_container = v["format"]["format_name"].as_str().unwrap_or("");
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let container = if raw_container.contains("matroska") && raw_container.contains("webm") {
        if ext == "webm" {
            "webm".to_string()
        } else {
            "mkv".to_string()
        }
    } else if (raw_container.contains("mp4") && matches!(ext.as_str(), "mp4" | "m4v" | "f4v"))
        || (raw_container.contains("mov") && matches!(ext.as_str(), "3gp" | "3g2" | "mj2"))
    {
        ext.clone()
    } else if raw_container.contains("mov") && ext == "mov" {
        "mov".to_string()
    } else if raw_container.trim().is_empty() && !ext.is_empty() {
        ext.clone()
    } else {
        raw_container.split(',').next().unwrap_or(&ext).to_string()
    };
    let mut bit_rate = v["format"]["bit_rate"].as_str().and_then(|s| s.parse::<u64>().ok());
    let title = v["format"]["tags"]["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let (mut video_codec, mut width, mut height, mut fps, mut pix_fmt, mut video_profile) =
        (None, None, None, None, None, None);
    let mut is_interlaced = false;
    let (mut audio_tracks, mut subtitle_tracks) = (Vec::new(), Vec::new());

    if let Some(streams) = v["streams"].as_array() {
        for s in streams {
            let ct = s["codec_type"].as_str().unwrap_or("");
            let codec = s["codec_name"].as_str().unwrap_or("").to_lowercase();
            let index = s["index"].as_u64().unwrap_or(0) as usize;
            let language = s["tags"]["language"].as_str().map(String::from);
            let s_title = s["tags"]["title"].as_str().map(String::from);
            match ct {
                "video" if video_codec.is_none() => {
                    // 跳过封面图流（如 attached_pic）
                    if s["disposition"]["attached_pic"].as_u64() == Some(1) {
                        continue;
                    }
                    video_codec = Some(codec);
                    width = s["width"].as_u64().map(|n| n as u32).filter(|n| *n > 0);
                    height = s["height"].as_u64().map(|n| n as u32).filter(|n| *n > 0);
                    pix_fmt = s["pix_fmt"].as_str().map(|x| x.to_lowercase());
                    video_profile = s["profile"].as_str().map(|x| x.to_lowercase());
                    let field_order = s["field_order"].as_str().unwrap_or("").to_lowercase();
                    is_interlaced = matches!(field_order.as_str(), "tt" | "bb" | "tb" | "bt");
                    fps = s["avg_frame_rate"]
                        .as_str()
                        .and_then(parse_fps_ratio)
                        .or_else(|| s["r_frame_rate"].as_str().and_then(parse_fps_ratio));
                    if bit_rate.is_none() {
                        bit_rate = s["bit_rate"].as_str().and_then(|b| b.parse::<u64>().ok());
                    }
                }
                "audio" => {
                    audio_tracks.push(TrackInfo { index, codec, language, title: s_title });
                }
                "subtitle" => {
                    subtitle_tracks.push(TrackInfo { index, codec, language, title: s_title });
                }
                _ => {}
            }
        }
    }
    if bit_rate.is_none()
        && let Some((_, sz)) = sig
        && duration_sec > 0.5
        && sz > 0
    {
        bit_rate = Some(((sz as f64 * 8.0) / duration_sec) as u64);
    }
    let audio_codec = audio_tracks.first().map(|a| a.codec.clone());
    let info = MediaInfo {
        duration_sec,
        container,
        video_codec,
        audio_codec,
        width,
        height,
        fps,
        bit_rate,
        title,
        pix_fmt,
        video_profile,
        is_interlaced,
        audio_tracks,
        subtitle_tracks,
    };
    if let Some((mt, sz)) = sig {
        let cache = probe_cache();
        if cache.len() >= 512 {
            trim_dashmap(cache, 128);
        }
        cache.insert(cache_key, (mt, sz, info.clone()));
    }
    Ok(info)
}

