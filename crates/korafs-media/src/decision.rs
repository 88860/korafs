use crate::hwaccel::HwPipeline;
use crate::probe::MediaInfo;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayMode {
    DirectPlay,
    DirectStreamRemux,
    HardwareTranscode,
    SoftwareTranscode,
}

fn is_10bit_h264(info: &MediaInfo) -> bool {
    if info.video_codec.as_deref() != Some("h264") {
        return false;
    }
    let pf = info.pix_fmt.as_deref().unwrap_or("");
    let prof = info.video_profile.as_deref().unwrap_or("");
    pf.contains("10") || pf.contains("12") || prof.contains("10") || prof.contains("4:2:2") || prof.contains("4:4:4")
}

pub fn decide_play_mode(
    info: &MediaInfo,
    selected_audio_idx: Option<usize>,
    pipeline: HwPipeline,
    hevc_ok: bool,
    mkv_ok: bool,
) -> PlayMode {
    let v = info.video_codec.as_deref().unwrap_or("");
    let h264_10bit = is_10bit_h264(info);

    // 隔行扫描视频（1080i/MBAFF/PAFF）浏览器原生解码不会去隔行，直接透传会导致明显画面拉丝撕裂，需走服务端转码去隔行
    let browser_video_ok = !info.is_interlaced
        && ((v == "h264" && !h264_10bit) || matches!(v, "vp8" | "vp9" | "av1") || (hevc_ok && v == "hevc"));
    let fmp4_remux_video_ok = !info.is_interlaced
        && ((v == "h264" && !h264_10bit) || v == "av1" || (hevc_ok && v == "hevc"));

    let c = info.container.to_lowercase();
    let is_mkv = c.contains("matroska");
    let unsupported_container =
        c.contains("avi") || c.contains("mpegts") || c.contains("flv") || c.contains("asf") || c.contains("rm") || c.contains("vob");
    let direct_container_ok = !unsupported_container
        && (c.contains("mp4")
            || c.contains("mov")
            || (!is_mkv && c.contains("webm"))
            || (is_mkv && mkv_ok));

    let target_audio = selected_audio_idx
        .and_then(|idx| info.audio_tracks.iter().find(|t| t.index == idx))
        .or_else(|| info.audio_tracks.first());

    // 现代浏览器原生支持 AAC/MP3/Opus/FLAC/Vorbis（含 5.1/7.1 自动下混），仅对 AC3/EAC3/DTS/TrueHD/PCM 等非原生音轨走音频转码
    let browser_audio_ok = target_audio
        .map(|a| matches!(a.codec.as_str(), "aac" | "mp3" | "opus" | "flac" | "vorbis"))
        .unwrap_or(true);
    let switching_audio = selected_audio_idx.is_some() && info.audio_tracks.len() > 1;

    if direct_container_ok && browser_video_ok && browser_audio_ok && !switching_audio {
        return PlayMode::DirectPlay;
    }
    if fmp4_remux_video_ok {
        return PlayMode::DirectStreamRemux;
    }
    if pipeline.is_hardware() {
        PlayMode::HardwareTranscode
    } else {
        PlayMode::SoftwareTranscode
    }
}
