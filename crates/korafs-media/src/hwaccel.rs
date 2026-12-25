use serde::Serialize;
use std::path::Path;
use std::sync::OnceLock;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HwPipeline {
    Nvenc,
    Qsv,
    Vaapi,
    Amf,
    Rkmpp,
    V4l2m2m,
    Videotoolbox,
    Software,
}

impl HwPipeline {
    pub fn is_hardware(self) -> bool {
        !matches!(self, Self::Software)
    }

    /// 是否在输入侧挂载硬件解码器（当遇到非常规输入编码如 10bit H.264/AV1/RMVB/VC-1 时可降级为软解+硬编）
    pub fn has_hw_decode(self) -> bool {
        matches!(self, Self::Nvenc | Self::Qsv | Self::Videotoolbox)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nvenc => "nvenc",
            Self::Qsv => "qsv",
            Self::Vaapi => "vaapi",
            Self::Amf => "amf",
            Self::Rkmpp => "rkmpp",
            Self::V4l2m2m => "v4l2m2m",
            Self::Videotoolbox => "videotoolbox",
            Self::Software => "software",
        }
    }
}

static AUTO_PIPELINE: OnceLock<HwPipeline> = OnceLock::new();

fn list_dri_render_nodes() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/dev/dri") else {
        return Vec::new();
    };
    let mut nodes: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("renderD").then(|| format!("/dev/dri/{name}"))
        })
        .collect();
    nodes.sort();
    nodes
}

fn find_dri_render_node() -> Option<String> {
    list_dri_render_nodes().into_iter().next()
}

fn run_cmd_success_with_timeout(mut cmd: std::process::Command, timeout_secs: u64) -> bool {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn is_intel_render_node(node: &str) -> bool {
    let Some(name) = Path::new(node).file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let vendor_path = format!("/sys/class/drm/{name}/device/vendor");
    std::fs::read_to_string(vendor_path)
        .map(|s| s.trim().eq_ignore_ascii_case("0x8086"))
        .unwrap_or(false)
}

/// 真实 1 帧编码探活：防止宿主机存在设备节点但缺少驱动/容器权限不足时误选硬解导致转码失败
fn verify_encoder_works_on_node(ffmpeg_bin: &str, pipeline: HwPipeline, dri: &str) -> bool {
    let mut cmd = std::process::Command::new(ffmpeg_bin);
    cmd.args(["-hide_banner", "-v", "error", "-y"]);
    match pipeline {
        HwPipeline::Vaapi => {
            cmd.args([
                "-vaapi_device", dri,
                "-f", "lavfi", "-i", "color=c=black:s=128x128:d=0.1",
                "-vf", "format=nv12,hwupload",
                "-c:v", "h264_vaapi", "-frames:v", "1", "-f", "null", "-",
            ]);
        }
        HwPipeline::Qsv => {
            cmd.args([
                "-qsv_device", dri,
                "-f", "lavfi", "-i", "color=c=black:s=128x128:d=0.1",
                "-c:v", "h264_qsv", "-frames:v", "1", "-f", "null", "-",
            ]);
        }
        HwPipeline::Nvenc => {
            cmd.args([
                "-f", "lavfi", "-i", "color=c=black:s=128x128:d=0.1",
                "-c:v", "h264_nvenc", "-frames:v", "1", "-f", "null", "-",
            ]);
        }
        HwPipeline::Amf => {
            cmd.args([
                "-f", "lavfi", "-i", "color=c=black:s=128x128:d=0.1",
                "-c:v", "h264_amf", "-frames:v", "1", "-f", "null", "-",
            ]);
        }
        HwPipeline::Rkmpp => {
            cmd.args([
                "-f", "lavfi", "-i", "color=c=black:s=128x128:d=0.1",
                "-c:v", "h264_rkmpp", "-frames:v", "1", "-f", "null", "-",
            ]);
        }
        HwPipeline::V4l2m2m => {
            cmd.args([
                "-f", "lavfi", "-i", "color=c=black:s=128x128:d=0.1",
                "-c:v", "h264_v4l2m2m", "-frames:v", "1", "-f", "null", "-",
            ]);
        }
        HwPipeline::Videotoolbox => {
            cmd.args([
                "-f", "lavfi", "-i", "color=c=black:s=128x128:d=0.1",
                "-c:v", "h264_videotoolbox", "-frames:v", "1", "-f", "null", "-",
            ]);
        }
        HwPipeline::Software => return true,
    }
    run_cmd_success_with_timeout(cmd, 5)
}

fn verify_encoder_works(ffmpeg_bin: &str, pipeline: HwPipeline) -> bool {
    let dri = find_dri_render_node().unwrap_or_else(|| "/dev/dri/renderD128".into());
    verify_encoder_works_on_node(ffmpeg_bin, pipeline, &dri)
}

fn probe_auto_sync(ffmpeg_bin: &str) -> HwPipeline {
    let encoders = std::process::Command::new(ffmpeg_bin)
        .stdin(std::process::Stdio::null())
        .args(["-hide_banner", "-v", "quiet", "-encoders"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    let mut nv_smi = std::process::Command::new("nvidia-smi");
    nv_smi.arg("-L");
    if encoders.contains("h264_nvenc")
        && (Path::new("/dev/nvidia0").exists() || run_cmd_success_with_timeout(nv_smi, 5))
        && verify_encoder_works(ffmpeg_bin, HwPipeline::Nvenc)
    {
        return HwPipeline::Nvenc;
    }

    for node in list_dri_render_nodes() {
        if is_intel_render_node(&node)
            && encoders.contains("h264_qsv")
            && verify_encoder_works_on_node(ffmpeg_bin, HwPipeline::Qsv, &node)
        {
            return HwPipeline::Qsv;
        }
        if encoders.contains("h264_vaapi")
            && verify_encoder_works_on_node(ffmpeg_bin, HwPipeline::Vaapi, &node)
        {
            return HwPipeline::Vaapi;
        }
    }

    if encoders.contains("h264_amf") && verify_encoder_works(ffmpeg_bin, HwPipeline::Amf) {
        return HwPipeline::Amf;
    }

    if (Path::new("/dev/mpp_service").exists() || Path::new("/dev/rga").exists())
        && encoders.contains("h264_rkmpp")
        && verify_encoder_works(ffmpeg_bin, HwPipeline::Rkmpp)
    {
        return HwPipeline::Rkmpp;
    }

    if Path::new("/dev/video11").exists()
        && encoders.contains("h264_v4l2m2m")
        && verify_encoder_works(ffmpeg_bin, HwPipeline::V4l2m2m)
    {
        return HwPipeline::V4l2m2m;
    }

    if cfg!(target_os = "macos")
        && encoders.contains("h264_videotoolbox")
        && verify_encoder_works(ffmpeg_bin, HwPipeline::Videotoolbox)
    {
        return HwPipeline::Videotoolbox;
    }

    HwPipeline::Software
}

pub fn detect_hw_pipeline(ffmpeg_bin: &str, requested: &str) -> HwPipeline {
    match requested.trim().to_lowercase().as_str() {
        "none" | "software" | "cpu" | "off" => HwPipeline::Software,
        "nvenc" | "cuda" | "nvidia" => HwPipeline::Nvenc,
        "qsv" | "intel" => HwPipeline::Qsv,
        "vaapi" => HwPipeline::Vaapi,
        "amf" | "amd" => HwPipeline::Amf,
        "rkmpp" | "rockchip" => HwPipeline::Rkmpp,
        "v4l2m2m" | "v4l2" => HwPipeline::V4l2m2m,
        "videotoolbox" => HwPipeline::Videotoolbox,
        _ => *AUTO_PIPELINE.get_or_init(|| {
            let detected = probe_auto_sync(ffmpeg_bin);
            tracing::info!("Detected host media transcode pipeline: {}", detected.as_str());
            detected
        }),
    }
}

pub fn apply_input_hwaccel(cmd: &mut Command, pipeline: HwPipeline, use_hw_decode: bool) {
    let dri = find_dri_render_node().unwrap_or_else(|| "/dev/dri/renderD128".into());
    match pipeline {
        HwPipeline::Nvenc => {
            if use_hw_decode {
                cmd.args(["-hwaccel", "cuda"]);
            }
        }
        HwPipeline::Qsv => {
            if use_hw_decode {
                cmd.args(["-hwaccel", "qsv", "-qsv_device", &dri]);
            } else {
                cmd.args(["-init_hw_device", &format!("qsv=hw:{dri}"), "-filter_hw_device", "hw"]);
            }
        }
        HwPipeline::Vaapi => {
            cmd.args(["-vaapi_device", &dri]);
        }
        HwPipeline::Videotoolbox => {
            if use_hw_decode {
                cmd.args(["-hwaccel", "videotoolbox"]);
            }
        }
        HwPipeline::Amf | HwPipeline::Rkmpp | HwPipeline::V4l2m2m | HwPipeline::Software => {}
    }
}

pub fn apply_video_encoder(cmd: &mut Command, pipeline: HwPipeline, is_interlaced: bool, use_hw_decode: bool) {
    match pipeline {
        HwPipeline::Nvenc => {
            if is_interlaced && !use_hw_decode {
                cmd.args(["-vf", "yadif=0:-1:1"]);
            }
            cmd.args([
                "-c:v", "h264_nvenc", "-preset", "p3", "-tune", "ull",
                "-g", "24", "-rc", "vbr", "-cq", "24", "-pix_fmt", "yuv420p",
            ]);
        }
        HwPipeline::Qsv => {
            if !use_hw_decode {
                let vf = if is_interlaced {
                    "yadif=0:-1:1,format=nv12,hwupload=extra_hw_frames=64"
                } else {
                    "format=nv12,hwupload=extra_hw_frames=64"
                };
                cmd.args(["-vf", vf]);
            }
            cmd.args(["-c:v", "h264_qsv", "-preset", "veryfast", "-g", "24", "-global_quality", "24"]);
        }
        HwPipeline::Vaapi => {
            let vf = if is_interlaced { "yadif=0:-1:1,format=nv12,hwupload" } else { "format=nv12,hwupload" };
            cmd.args(["-vf", vf, "-c:v", "h264_vaapi", "-g", "24", "-qp", "24"]);
        }
        HwPipeline::Amf => {
            if is_interlaced {
                cmd.args(["-vf", "yadif=0:-1:1"]);
            }
            cmd.args(["-c:v", "h264_amf", "-quality", "speed", "-g", "24", "-rc", "cqp", "-qp_i", "24", "-qp_p", "24", "-pix_fmt", "yuv420p"]);
        }
        HwPipeline::Rkmpp => {
            if is_interlaced {
                cmd.args(["-vf", "yadif=0:-1:1"]);
            }
            cmd.args(["-c:v", "h264_rkmpp", "-g", "24", "-rc_mode", "VBR", "-qp_init", "24", "-pix_fmt", "nv12"]);
        }
        HwPipeline::V4l2m2m => {
            if is_interlaced {
                cmd.args(["-vf", "yadif=0:-1:1"]);
            }
            cmd.args(["-c:v", "h264_v4l2m2m", "-g", "24", "-b:v", "4M", "-pix_fmt", "yuv420p"]);
        }
        HwPipeline::Videotoolbox => {
            if is_interlaced && !use_hw_decode {
                cmd.args(["-vf", "yadif=0:-1:1"]);
            }
            cmd.args(["-c:v", "h264_videotoolbox", "-realtime", "true", "-g", "24", "-q:v", "65", "-pix_fmt", "yuv420p"]);
        }
        HwPipeline::Software => {
            let sw_threads = (std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                * 3
                / 4)
            .clamp(2, 6)
            .to_string();
            cmd.args(["-threads", &sw_threads]);
            if is_interlaced {
                cmd.args(["-vf", "yadif=0:-1:1"]);
            }
            cmd.args([
                "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
                "-g", "24", "-sc_threshold", "0",
                "-crf", "24", "-pix_fmt", "yuv420p",
            ]);
        }
    }
}
