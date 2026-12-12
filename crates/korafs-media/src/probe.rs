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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackInfo {
    pub index: usize,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    #[serde(default)]
    pub channels: Option<u32>,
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

pub async fn probe_file(ffprobe_bin: &str, path: &Path) -> Result<MediaInfo, String> {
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
    let output = Command::new(ffprobe_bin)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .args([
            "-v", "quiet", "-probesize", "5M", "-analyzeduration", "3000000",
            "-print_format", "json", "-show_format", "-show_streams",
        ])
        .arg(path)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("媒体元数据探测失败".into());
    }
    let v: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    let duration_sec = v["format"]["duration"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let container = v["format"]["format_name"].as_str().unwrap_or("").to_string();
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
                    let channels = s["channels"].as_u64().map(|n| n as u32).filter(|n| *n > 0);
                    audio_tracks.push(TrackInfo { index, codec, language, title: s_title, channels });
                }
                "subtitle" => {
                    subtitle_tracks.push(TrackInfo { index, codec, language, title: s_title, channels: None });
                }
                _ => {}
            }
        }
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
            cache.clear();
        }
        cache.insert(cache_key, (mt, sz, info.clone()));
    }
    Ok(info)
}

