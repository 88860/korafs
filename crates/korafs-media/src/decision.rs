use crate::hwaccel::HwPipeline;
use crate::probe::MediaInfo;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayMode {
    DirectPlay,
    DirectStreamRemux,
    HardwareTranscode,
    SoftwareTranscode,
}

#[derive(Debug, Clone, Copy)]
pub struct ClientMediaCaps {
    pub hevc_ok: bool,
    pub hevc10_ok: bool,
    pub vp9_ok: bool,
    pub av1_ok: bool,
    pub mkv_ok: bool,
    pub ac3_ok: bool,
    pub eac3_ok: bool,
}

fn is_nonstandard_h264(info: &MediaInfo) -> bool {
    if info.video_codec.as_deref() != Some("h264") {
        return false;
    }
    let pf = info.pix_fmt.as_deref().unwrap_or("");
    let prof = info.video_profile.as_deref().unwrap_or("");
    pf.contains("10")
        || pf.contains("12")
        || pf.contains("422")
        || pf.contains("444")
        || prof.contains("10")
        || prof.contains("4:2:2")
        || prof.contains("4:4:4")
}

fn is_10bit_hevc(info: &MediaInfo) -> bool {
    if info.video_codec.as_deref() != Some("hevc") {
        return false;
    }
    let pf = info.pix_fmt.as_deref().unwrap_or("");
    let prof = info.video_profile.as_deref().unwrap_or("");
    pf.contains("10") || prof.contains("10")
}

fn is_unsupported_hevc_chroma(info: &MediaInfo) -> bool {
    if info.video_codec.as_deref() != Some("hevc") {
        return false;
    }
    let pf = info.pix_fmt.as_deref().unwrap_or("");
    let prof = info.video_profile.as_deref().unwrap_or("");
    pf.contains("12")
        || pf.contains("422")
        || pf.contains("444")
        || prof.contains("4:2:2")
        || prof.contains("4:4:4")
        || prof.contains("rext")
}

fn is_unsupported_modern_chroma_or_depth(info: &MediaInfo, codec: &str) -> bool {
    if info.video_codec.as_deref() != Some(codec) {
        return false;
    }
    let pf = info.pix_fmt.as_deref().unwrap_or("");
    let prof = info.video_profile.as_deref().unwrap_or("");
    pf.contains("10")
        || pf.contains("12")
        || pf.contains("422")
        || pf.contains("444")
        || prof.contains("4:2:2")
        || prof.contains("4:4:4")
}

pub fn decide_play_mode(
    info: &MediaInfo,
    selected_audio_idx: Option<usize>,
    pipeline: HwPipeline,
    caps: ClientMediaCaps,
) -> PlayMode {
    let v = info.video_codec.as_deref().unwrap_or("");
    if v.is_empty() {
        return PlayMode::DirectPlay;
    }
    let h264_ok = v == "h264" && !is_nonstandard_h264(info);
    let hevc_ok = v == "hevc"
        && !is_unsupported_hevc_chroma(info)
        && if is_10bit_hevc(info) {
            caps.hevc10_ok
        } else {
            caps.hevc_ok
        };
    let vp9_ok = v == "vp9" && caps.vp9_ok && !is_unsupported_modern_chroma_or_depth(info, "vp9");
    let av1_ok = v == "av1" && caps.av1_ok && !is_unsupported_modern_chroma_or_depth(info, "av1");

    // 隔行扫描视频（1080i/MBAFF/PAFF）浏览器原生解码不会去隔行，直接透传会导致明显画面拉丝撕裂，需走服务端转码去隔行
    let browser_video_ok =
        !info.is_interlaced && (h264_ok || hevc_ok || vp9_ok || av1_ok || v == "vp8");
    // fMP4 HLS 视频直通拷贝支持 H.264 / HEVC / VP9 / AV1（要求客户端浏览器实际支持对应解码器）
    let fmp4_remux_video_ok = !info.is_interlaced && (h264_ok || hevc_ok || vp9_ok || av1_ok);

    let c = info.container.to_lowercase();
    let is_mkv = c == "mkv" || c.contains("matroska");
    let is_webm = !is_mkv && c.contains("webm");
    let is_mp4_mov = c.contains("mp4") || c.contains("mov") || c == "m4v";
    let unsupported_container = c.contains("avi")
        || c.contains("mpegts")
        || c.contains("flv")
        || c.contains("asf")
        || c.contains("rm")
        || c.contains("vob")
        || c.contains("mpeg")
        || c == "3gp"
        || c == "3g2"
        || c == "mj2";
    // WebM 容器原生仅支持 VP8/VP9/AV1；MP4/MOV 原生不支持 VP8
    let container_video_match = if is_webm {
        matches!(v, "vp8" | "vp9" | "av1")
    } else if is_mp4_mov {
        v != "vp8"
    } else {
        true
    };
    let direct_container_ok = !unsupported_container
        && container_video_match
        && (is_mp4_mov || is_webm || (is_mkv && caps.mkv_ok));

    let default_audio_idx = info.audio_tracks.first().map(|t| t.index);
    let target_audio = selected_audio_idx
        .and_then(|idx| info.audio_tracks.iter().find(|t| t.index == idx))
        .or_else(|| info.audio_tracks.first());

    // 按当前浏览器真实解码能力与容器规范精准判定音频能否直出：
    // - AAC / MP3：全浏览器全容器直出
    // - AC3 / EAC3：Safari / Edge 等原生支持杜比解码的浏览器在 MP4/MOV 下可直出，其余走 Remux 音频转 AAC
    // - Opus / FLAC：WebM 或支持 MKV 的 Chromium 浏览器可直出；Safari/Firefox MP4 走音频转 AAC
    // - Vorbis：WebM 或支持 MKV 的浏览器可直出（MP4 中 Vorbis 浏览器无法解码）
    // - 其余 DTS/TrueHD/PCM/WMA/ALAC 等走音频转码（视频仍优先直通拷贝，绝不重编码视频）
    let browser_audio_ok = target_audio
        .map(|a| match a.codec.as_str() {
            "aac" | "mp3" => true,
            "ac3" => caps.ac3_ok && is_mp4_mov,
            "eac3" => caps.eac3_ok && is_mp4_mov,
            "opus" | "flac" => is_webm || (caps.mkv_ok && (is_mp4_mov || is_mkv)),
            "vorbis" => is_webm || (is_mkv && caps.mkv_ok),
            _ => false,
        })
        .unwrap_or(true);
    let switching_audio = selected_audio_idx.is_some()
        && selected_audio_idx != default_audio_idx
        && info.audio_tracks.len() > 1;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::TrackInfo;

    fn sample_info(container: &str, vcodec: &str, acodec: &str) -> MediaInfo {
        MediaInfo {
            duration_sec: 120.0,
            container: container.into(),
            video_codec: Some(vcodec.into()),
            audio_codec: Some(acodec.into()),
            width: Some(1920),
            height: Some(1080),
            fps: Some(24.0),
            bit_rate: Some(4_000_000),
            title: None,
            pix_fmt: Some("yuv420p".into()),
            video_profile: Some("high".into()),
            is_interlaced: false,
            audio_tracks: vec![TrackInfo {
                index: 1,
                codec: acodec.into(),
                language: None,
                title: None,
            }],
            subtitle_tracks: vec![],
        }
    }

    fn full_caps() -> ClientMediaCaps {
        ClientMediaCaps {
            hevc_ok: true,
            hevc10_ok: true,
            vp9_ok: true,
            av1_ok: true,
            mkv_ok: true,
            ac3_ok: false,
            eac3_ok: false,
        }
    }

    #[test]
    fn direct_play_for_native_mp4_mkv_and_safari_ac3() {
        assert_eq!(
            decide_play_mode(&sample_info("mov,mp4,m4a", "h264", "aac"), None, HwPipeline::Software, full_caps()),
            PlayMode::DirectPlay
        );
        assert_eq!(
            decide_play_mode(&sample_info("matroska,webm", "hevc", "aac"), None, HwPipeline::Software, full_caps()),
            PlayMode::DirectPlay
        );
        let mut safari_caps = full_caps();
        safari_caps.mkv_ok = false;
        safari_caps.ac3_ok = true;
        assert_eq!(
            decide_play_mode(&sample_info("mov,mp4,m4a", "h264", "ac3"), None, HwPipeline::Software, safari_caps),
            PlayMode::DirectPlay
        );
        assert_eq!(
            decide_play_mode(&sample_info("webm", "vp9", "opus"), None, HwPipeline::Software, safari_caps),
            PlayMode::DirectPlay
        );
    }

    #[test]
    fn remux_for_vp9_hevc10_and_unsupported_audio_without_video_transcode() {
        assert_eq!(
            decide_play_mode(&sample_info("matroska,webm", "hevc", "ac3"), None, HwPipeline::Software, full_caps()),
            PlayMode::DirectStreamRemux
        );
        assert_eq!(
            decide_play_mode(&sample_info("matroska,webm", "vp9", "dts"), None, HwPipeline::Software, full_caps()),
            PlayMode::DirectStreamRemux
        );
        assert_eq!(
            decide_play_mode(&sample_info("mov,mp4,m4a", "h264", "vorbis"), None, HwPipeline::Software, full_caps()),
            PlayMode::DirectStreamRemux
        );
        let mut no_mkv = full_caps();
        no_mkv.mkv_ok = false;
        assert_eq!(
            decide_play_mode(&sample_info("mov,mp4,m4a", "h264", "opus"), None, HwPipeline::Software, no_mkv),
            PlayMode::DirectStreamRemux
        );
    }

    #[test]
    fn transcode_only_when_video_codec_profile_or_browser_cap_unsupported() {
        let mut interlaced = sample_info("mov,mp4,m4a", "h264", "aac");
        interlaced.is_interlaced = true;
        assert_eq!(
            decide_play_mode(&interlaced, None, HwPipeline::Vaapi, full_caps()),
            PlayMode::HardwareTranscode
        );
        assert_eq!(
            decide_play_mode(&sample_info("avi", "mpeg4", "mp3"), None, HwPipeline::Software, full_caps()),
            PlayMode::SoftwareTranscode
        );
        let mut hevc10 = sample_info("mov,mp4,m4a", "hevc", "aac");
        hevc10.pix_fmt = Some("yuv420p10le".into());
        hevc10.video_profile = Some("main 10".into());
        let mut hevc8_only = full_caps();
        hevc8_only.hevc10_ok = false;
        assert_eq!(
            decide_play_mode(&hevc10, None, HwPipeline::Nvenc, hevc8_only),
            PlayMode::HardwareTranscode
        );
        assert_eq!(
            decide_play_mode(&hevc10, None, HwPipeline::Nvenc, full_caps()),
            PlayMode::DirectPlay
        );
        let mut no_av1 = full_caps();
        no_av1.av1_ok = false;
        assert_eq!(
            decide_play_mode(&sample_info("mov,mp4,m4a", "av1", "aac"), None, HwPipeline::Software, no_av1),
            PlayMode::SoftwareTranscode
        );
    }
}
