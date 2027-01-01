use super::PropertiesPayload;
use axum::{extract::State, Json};
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

fn dir_stats_bounded(root: &Path, include_hidden: bool, max_entries: usize) -> (u64, u64, u64, usize, bool) {
    let mut total_size = 0u64;
    let mut file_count = 0u64;
    let mut dir_count = 0u64;
    let mut visited = 0usize;
    let mut truncated = false;
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            visited += 1;
            if visited > max_entries {
                truncated = true;
                return (total_size, file_count, dir_count, max_entries, truncated);
            }
            let name = ent.file_name().to_string_lossy().into_owned();
            if korafs_core::sandbox::is_forbidden_segment(&name) {
                continue;
            }
            if !include_hidden && name.starts_with('.') {
                continue;
            }
            let Ok(ft) = ent.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                dir_count += 1;
                stack.push(ent.path());
            } else if ft.is_file() {
                file_count += 1;
                if let Ok(md) = ent.metadata() {
                    total_size = total_size.saturating_add(md.len());
                }
            }
        }
    }
    (total_size, file_count, dir_count, visited, truncated)
}


fn parse_fps_str(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if let Some((n, d)) = s.split_once('/') {
        let num: f64 = n.parse().ok()?;
        let den: f64 = d.parse().ok()?;
        if den > 0.0 && num > 0.0 {
            let v = (num / den * 100.0).round() / 100.0;
            return if v.is_finite() && v <= 240.0 { Some(v) } else { None };
        }
        None
    } else {
        s.parse::<f64>().ok().filter(|v| *v > 0.0 && *v <= 240.0)
    }
}

fn is_disallowed_media_playlist(path: &Path) -> bool {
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

async fn run_ffprobe_json(ffprobe_bin: &str, path: &Path) -> Option<serde_json::Value> {
    let check_p = path.to_path_buf();
    if tokio::task::spawn_blocking(move || is_disallowed_media_playlist(&check_p))
        .await
        .unwrap_or(false)
    {
        return None;
    }
    let mut cmd = tokio::process::Command::new(ffprobe_bin);
    cmd.kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .args([
            "-v", "quiet",
            "-protocol_whitelist", "file",
            "-probesize", "8M",
            "-analyzeduration", "5M",
            "-print_format", "json",
            "-show_format",
            "-show_streams",
            "-i",
        ])
        .arg(path);
    let out = tokio::time::timeout(std::time::Duration::from_secs(4), cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let clean: String = raw
        .chars()
        .map(|c| if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') { ' ' } else { c })
        .collect();
    serde_json::from_str(&clean).ok()
}

fn scan_zip_entries_fast(path: &Path) -> Option<Vec<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len < 22 {
        return None;
    }
    let tail_len = file_len.min(65_557) as usize;
    f.seek(SeekFrom::Start(file_len - tail_len as u64)).ok()?;
    let mut tail = vec![0u8; tail_len];
    f.read_exact(&mut tail).ok()?;

    let eocd_pos = tail.windows(4).rposition(|w| w == b"PK\x05\x06")?;
    if eocd_pos + 22 > tail.len() {
        return None;
    }
    let mut cd_size = u32::from_le_bytes(tail[eocd_pos + 12..eocd_pos + 16].try_into().ok()?) as u64;
    let mut cd_offset = u32::from_le_bytes(tail[eocd_pos + 16..eocd_pos + 20].try_into().ok()?) as u64;
    if (cd_offset == 0xFFFF_FFFF || cd_size == 0xFFFF_FFFF) && eocd_pos >= 20 {
        let loc = &tail[eocd_pos - 20..eocd_pos];
        if &loc[0..4] == b"PK\x06\x07" {
            let z64_off = u64::from_le_bytes(loc[8..16].try_into().ok()?);
            if z64_off + 56 <= file_len {
                let mut z64 = [0u8; 56];
                f.seek(SeekFrom::Start(z64_off)).ok()?;
                f.read_exact(&mut z64).ok()?;
                if &z64[0..4] == b"PK\x06\x06" {
                    cd_size = u64::from_le_bytes(z64[40..48].try_into().ok()?);
                    cd_offset = u64::from_le_bytes(z64[48..56].try_into().ok()?);
                }
            }
        }
    }
    const MAX_CD_BYTES: u64 = 16 * 1024 * 1024;
    if cd_size > MAX_CD_BYTES || cd_offset.saturating_add(cd_size) > file_len {
        return None;
    }
    f.seek(SeekFrom::Start(cd_offset)).ok()?;
    let mut cd = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd).ok()?;

    let mut names = Vec::new();
    let mut i = 0usize;
    while i + 46 <= cd.len() && names.len() < 100_000 {
        if &cd[i..i + 4] != b"PK\x01\x02" {
            break;
        }
        let name_len = u16::from_le_bytes([cd[i + 28], cd[i + 29]]) as usize;
        let extra_len = u16::from_le_bytes([cd[i + 30], cd[i + 31]]) as usize;
        let comment_len = u16::from_le_bytes([cd[i + 32], cd[i + 33]]) as usize;
        let start = i + 46;
        if start + name_len > cd.len() {
            break;
        }
        names.push(String::from_utf8_lossy(&cd[start..start + name_len]).into_owned());
        i = start + name_len + extra_len + comment_len;
    }
    if names.is_empty() { None } else { Some(names) }
}

fn count_pdf_pages_in_slice(data: &[u8], limit: usize) -> u64 {
    let mut count = 0u64;
    let mut i = 0usize;
    while i < limit && i + 5 <= data.len() {
        if &data[i..i + 5] == b"/Type" {
            let mut j = i + 5;
            while j < data.len() && matches!(data[j], b' ' | b'\t' | b'\r' | b'\n') {
                j += 1;
            }
            if j + 5 <= data.len() && &data[j..j + 5] == b"/Page" {
                let next = data.get(j + 5).copied().unwrap_or(b' ');
                if !next.is_ascii_alphabetic() {
                    count += 1;
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    count
}

fn count_pdf_pages_fast(path: &Path) -> Option<u64> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 64 * 1024 + 64];
    let mut carry = 0usize;
    let mut count = 0u64;
    const OVERLAP: usize = 32;
    loop {
        let n = f.read(&mut buf[carry..]).ok()?;
        if n == 0 {
            if carry > 0 {
                count = count.saturating_add(count_pdf_pages_in_slice(&buf[..carry], carry));
            }
            break;
        }
        let total = carry + n;
        let scan_limit = total.saturating_sub(OVERLAP);
        if scan_limit > 0 {
            count = count.saturating_add(count_pdf_pages_in_slice(&buf[..total], scan_limit));
            buf.copy_within(scan_limit..total, 0);
            carry = total - scan_limit;
        } else {
            carry = total;
        }
    }
    if count > 0 { Some(count) } else { None }
}

fn image_format_label(ext: &str) -> &'static str {
    match ext {
        "jpg" | "jpeg" | "jpe" | "jfif" => "JPEG",
        "png" => "PNG",
        "webp" => "WebP",
        "gif" => "GIF",
        "bmp" => "BMP",
        "avif" => "AVIF",
        "heic" | "heif" => "HEIF / HEIC",
        "tif" | "tiff" => "TIFF",
        "ico" => "ICO",
        "svg" => "SVG Vector",
        "psd" => "Adobe PSD",
        "dng" | "cr2" | "nef" | "arw" => "Camera RAW",
        _ => "Image",
    }
}

fn friendly_color_space(pix_fmt: Option<&str>, color_space: Option<&str>) -> Option<String> {
    if let Some(cs) = color_space.filter(|s| !s.is_empty() && *s != "unknown") {
        return Some(cs.to_uppercase());
    }
    let pf = pix_fmt?;
    let label = match pf {
        "rgba" | "bgra" | "argb" | "abgr" => "RGBA (含透明通道)",
        "rgb24" | "bgr24" => "RGB 24-bit",
        "rgb48be" | "rgb48le" => "RGB 48-bit",
        "pal8" => "8-bit Indexed",
        "gray" => "Grayscale 8-bit",
        "gray16be" | "gray16le" => "Grayscale 16-bit",
        "yuvj420p" | "yuv420p" => "YUV 4:2:0 (8-bit)",
        "yuvj422p" | "yuv422p" => "YUV 4:2:2 (8-bit)",
        "yuvj444p" | "yuv444p" => "YUV 4:4:4 (8-bit)",
        "yuv420p10le" | "yuv420p10be" => "YUV 4:2:0 (10-bit)",
        other => other,
    };
    Some(label.to_string())
}

fn lookup_tag_ci(tags: &serde_json::Value, keys: &[&str]) -> Option<String> {
    let obj = tags.as_object()?;
    for want in keys {
        for (k, v) in obj {
            if k.eq_ignore_ascii_case(want)
                && let Some(val) = v.as_str()
            {
                let t = val.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
    }
    None
}

async fn probe_archive_summary(sevenzip_bin: &str, full: &Path, ext: &str, size: u64) -> Option<serde_json::Value> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let bin = crate::archive::resolve_sevenzip_bin(sevenzip_bin).ok()?;
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    cmd.args(["l", "-slt", "-p"]).arg("--").arg(full);
    let mut child = cmd.spawn().ok()?;
    let stdout_pipe = child.stdout.take()?;
    let stderr_pipe = child.stderr.take();
    let err_task = tokio::spawn(async move {
        let mut kept = Vec::new();
        if let Some(mut se) = stderr_pipe {
            let mut buf = [0u8; 4096];
            while let Ok(n) = se.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if kept.len() < 64 * 1024 {
                    let take = n.min(64 * 1024 - kept.len());
                    kept.extend_from_slice(&buf[..take]);
                }
            }
        }
        String::from_utf8_lossy(&kept).into_owned()
    });

    let mut entry_count = 0u64;
    let mut uncompressed_size = 0u64;
    let mut encrypted = false;
    let mut in_entries = false;
    let mut cur_path = false;
    let mut cur_size = 0u64;
    let mut bytes_read = 0usize;
    const MAX_STDOUT_BYTES: usize = 16 * 1024 * 1024;
    let mut lines = BufReader::new(stdout_pipe).lines();

    let scan_ok = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while let Ok(Some(line)) = lines.next_line().await {
            bytes_read = bytes_read.saturating_add(line.len() + 1);
            if bytes_read > MAX_STDOUT_BYTES || entry_count >= 200_000 {
                break;
            }
            let l = line.trim();
            if l == "----------" {
                in_entries = true;
                continue;
            }
            if !in_entries {
                continue;
            }
            if l.is_empty() {
                if cur_path {
                    entry_count += 1;
                    uncompressed_size = uncompressed_size.saturating_add(cur_size);
                }
                cur_path = false;
                cur_size = 0;
                continue;
            }
            if let Some(v) = l.strip_prefix("Path = ") {
                if !v.is_empty() {
                    cur_path = true;
                }
            } else if let Some(v) = l.strip_prefix("Size = ") {
                cur_size = v.parse::<u64>().unwrap_or(0);
            } else if l == "Encrypted = +" {
                encrypted = true;
            }
        }
        if cur_path {
            entry_count += 1;
            uncompressed_size = uncompressed_size.saturating_add(cur_size);
        }
        child.wait().await.ok()
    })
    .await;
    let status = match scan_ok {
        Ok(st) => st,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return None;
        }
    };
    let stderr = err_task.await.unwrap_or_default();
    if stderr.contains("Wrong password") {
        encrypted = true;
    }
    if !status.is_some_and(|s| s.success()) && !encrypted {
        return None;
    }
    let ratio = if uncompressed_size > 0 {
        Some(((size as f64 / uncompressed_size as f64) * 1000.0).round() / 10.0)
    } else {
        None
    };
    Some(serde_json::json!({
        "format": ext.to_uppercase(),
        "entry_count": entry_count,
        "uncompressed_size": uncompressed_size,
        "compression_ratio": ratio,
        "encrypted": encrypted,
    }))
}

async fn probe_single_file_details(
    ffprobe_bin: &str,
    sevenzip_bin: &str,
    full: &Path,
    ext: &str,
    size: u64,
) -> (Option<serde_json::Value>, Option<serde_json::Value>, Option<serde_json::Value>) {
    let is_video = matches!(
        ext,
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "ts" | "m2ts" | "mts" | "flv" | "wmv" | "m4v"
            | "mpg" | "mpeg" | "rmvb" | "rm" | "3gp" | "ogv" | "vob" | "asf" | "f4v" | "divx" | "mxf"
    );
    let is_audio = matches!(
        ext,
        "mp3" | "flac" | "wav" | "aac" | "m4a" | "ogg" | "opus" | "ape" | "alac" | "wma" | "aiff" | "dsf" | "amr"
    );
    let is_image = matches!(
        ext,
        "jpg" | "jpeg" | "jpe" | "png" | "webp" | "gif" | "bmp" | "avif" | "heic" | "heif" | "tiff" | "tif" | "ico" | "jfif" | "svg" | "psd" | "dng" | "cr2" | "nef" | "arw"
    );
    let is_archive = matches!(
        ext,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "tbz2" | "xz" | "txz" | "zst" | "tzst"
            | "lzma" | "wim" | "iso" | "cab" | "deb" | "rpm" | "apk" | "jar" | "cbz" | "cbr" | "cb7"
    );

    // 1. 图片专属属性（绝不返回视频编码/帧率/时长/容器等视频字段）
    if is_image {
        let img_fmt = image_format_label(ext);
        if ext == "svg" {
            use tokio::io::AsyncReadExt;
            let mut head = Vec::new();
            if let Ok(f) = tokio::fs::File::open(full).await {
                let _ = f.take(64 * 1024).read_to_end(&mut head).await;
            }
            if !head.is_empty() {
                let txt = String::from_utf8_lossy(&head);
                let low = txt.to_ascii_lowercase();
                let open_tag = low
                    .find("<svg")
                    .and_then(|start| {
                        let tail = &txt[start..];
                        tail.find('>').map(|end| &tail[..end])
                    })
                    .unwrap_or("");
                let extract_dim = |attr: &str| -> Option<u32> {
                    for quote in ['"', '\''] {
                        let pat = format!("{attr}={quote}");
                        if let Some(pos) = open_tag.find(&pat) {
                            let rest = &open_tag[pos + pat.len()..];
                            let end = rest.find(quote)?;
                            let num_str: String = rest[..end]
                                .trim()
                                .chars()
                                .take_while(|c| c.is_ascii_digit() || *c == '.')
                                .collect();
                            if let Some(v) = num_str.parse::<f64>().ok().filter(|v| *v > 0.0) {
                                return Some(v.round() as u32);
                            }
                        }
                    }
                    None
                };
                return (
                    Some(serde_json::json!({
                        "kind": "image",
                        "image_format": img_fmt,
                        "width": extract_dim("width"),
                        "height": extract_dim("height"),
                        "color_space": "Vector (SVG)",
                    })),
                    None,
                    None,
                );
            }
            return (Some(serde_json::json!({ "kind": "image", "image_format": img_fmt })), None, None);
        }
        if let Some(v) = run_ffprobe_json(ffprobe_bin, full).await {
            let mut width = None;
            let mut height = None;
            let mut color_space = None;
            let mut frames: Option<u64> = None;
            if let Some(streams) = v["streams"].as_array() {
                for st in streams {
                    if st["codec_type"].as_str() == Some("video") {
                        width = st["width"].as_u64().map(|n| n as u32).filter(|n| *n > 0);
                        height = st["height"].as_u64().map(|n| n as u32).filter(|n| *n > 0);
                        color_space = friendly_color_space(st["pix_fmt"].as_str(), st["color_space"].as_str());
                        frames = st["nb_frames"].as_str().and_then(|s| s.parse::<u64>().ok()).filter(|n| *n > 1);
                        break;
                    }
                }
            }
            let tags = &v["format"]["tags"];
            let make = lookup_tag_ci(tags, &["make"]);
            let model = lookup_tag_ci(tags, &["model"]);
            let camera = match (make, model) {
                (Some(mk), Some(md)) if !md.to_lowercase().starts_with(&mk.to_lowercase()) => Some(format!("{mk} {md}")),
                (_, Some(md)) => Some(md),
                (Some(mk), None) => Some(mk),
                _ => None,
            };
            let date_taken = lookup_tag_ci(tags, &["date_time_original", "creation_time", "date"]);
            return (
                Some(serde_json::json!({
                    "kind": "image",
                    "image_format": img_fmt,
                    "width": width,
                    "height": height,
                    "color_space": color_space,
                    "frames": frames,
                    "camera": camera,
                    "date_taken": date_taken,
                })),
                None,
                None,
            );
        }
        return (Some(serde_json::json!({ "kind": "image", "image_format": img_fmt })), None, None);
    }

    // 2. 视频与音频专属属性
    if is_video || is_audio {
        if let Some(v) = run_ffprobe_json(ffprobe_bin, full).await {
            let duration_sec = v["format"]["duration"].as_str().and_then(|s| s.parse::<f64>().ok()).filter(|d| *d > 0.0);
            let mut bit_rate = v["format"]["bit_rate"].as_str().and_then(|s| s.parse::<u64>().ok()).filter(|b| *b > 0);
            let container = v["format"]["format_long_name"]
                .as_str()
                .or_else(|| v["format"]["format_name"].as_str())
                .map(|s| s.to_string());
            let (mut width, mut height, mut fps, mut vcodec, mut vprofile, mut pix_fmt) =
                (None, None, None, None, None, None);
            let (mut acodec, mut achannels, mut asample_rate, mut audio_tracks, mut subtitle_tracks) =
                (None, None, None, 0u32, 0u32);
            if let Some(streams) = v["streams"].as_array() {
                for st in streams {
                    let ct = st["codec_type"].as_str().unwrap_or("");
                    match ct {
                        "video" if is_video && vcodec.is_none() => {
                            if st["disposition"]["attached_pic"].as_u64() == Some(1) {
                                continue;
                            }
                            vcodec = st["codec_name"].as_str().map(|x| x.to_uppercase());
                            vprofile = st["profile"].as_str().map(|x| x.to_string());
                            pix_fmt = st["pix_fmt"].as_str().map(|x| x.to_string());
                            width = st["width"].as_u64().map(|n| n as u32).filter(|n| *n > 0);
                            height = st["height"].as_u64().map(|n| n as u32).filter(|n| *n > 0);
                            fps = st["avg_frame_rate"].as_str().and_then(parse_fps_str)
                                .or_else(|| st["r_frame_rate"].as_str().and_then(parse_fps_str));
                            if bit_rate.is_none() {
                                bit_rate = st["bit_rate"].as_str().and_then(|b| b.parse::<u64>().ok()).filter(|b| *b > 0);
                            }
                        }
                        "audio" => {
                            audio_tracks += 1;
                            if acodec.is_none() {
                                acodec = st["codec_name"].as_str().map(|x| x.to_uppercase());
                                achannels = st["channels"].as_u64().map(|n| n as u32).filter(|n| *n > 0);
                                asample_rate = st["sample_rate"].as_str().and_then(|x| x.parse::<u32>().ok()).filter(|n| *n > 0);
                                if bit_rate.is_none() {
                                    bit_rate = st["bit_rate"].as_str().and_then(|b| b.parse::<u64>().ok()).filter(|b| *b > 0);
                                }
                            }
                        }
                        "subtitle" if is_video => {
                            subtitle_tracks += 1;
                        }
                        _ => {}
                    }
                }
            }
            if bit_rate.is_none()
                && let Some(dur) = duration_sec
                && dur > 0.5
                && size > 0
            {
                bit_rate = Some(((size as f64 * 8.0) / dur) as u64);
            }
            if is_audio {
                let tags = &v["format"]["tags"];
                return (
                    Some(serde_json::json!({
                        "kind": "audio",
                        "duration_sec": duration_sec,
                        "bit_rate": bit_rate,
                        "audio_codec": acodec,
                        "audio_channels": achannels,
                        "audio_sample_rate": asample_rate,
                        "container": container,
                        "title": lookup_tag_ci(tags, &["title"]),
                        "artist": lookup_tag_ci(tags, &["artist", "album_artist"]),
                        "album": lookup_tag_ci(tags, &["album"]),
                    })),
                    None,
                    None,
                );
            }
            return (
                Some(serde_json::json!({
                    "kind": "video",
                    "width": width,
                    "height": height,
                    "duration_sec": duration_sec,
                    "bit_rate": bit_rate,
                    "fps": fps,
                    "video_codec": vcodec,
                    "video_profile": vprofile,
                    "pix_fmt": pix_fmt,
                    "audio_codec": acodec,
                    "audio_channels": achannels,
                    "audio_sample_rate": asample_rate,
                    "audio_tracks": audio_tracks,
                    "subtitle_tracks": subtitle_tracks,
                    "container": container,
                })),
                None,
                None,
            );
        }
        return (None, None, None);
    }

    // 3. 压缩包专属属性
    if is_archive {
        let arch = probe_archive_summary(sevenzip_bin, full, ext, size).await;
        return (None, None, arch);
    }

    // 4. PDF 文档页数统计
    if ext == "pdf" && size <= 64 * 1024 * 1024 {
        let p = full.to_path_buf();
        let pages = tokio::task::spawn_blocking(move || count_pdf_pages_fast(&p)).await.ok().flatten();
        if let Some(pg) = pages {
            return (None, Some(serde_json::json!({ "kind": "pdf", "pages": pg })), None);
        }
        return (None, None, None);
    }

    // 5. Office 文档结构统计（docx / xlsx / pptx / odt / ods / odp / doc / xls / ppt）
    if matches!(ext, "docx" | "xlsx" | "pptx" | "doc" | "xls" | "ppt" | "odt" | "ods" | "odp") && size <= 64 * 1024 * 1024 {
        let p = full.to_path_buf();
        let ext_owned = ext.to_string();
        let info = tokio::task::spawn_blocking(move || {
            if matches!(ext_owned.as_str(), "docx" | "xlsx" | "pptx")
                && let Some(entries) = scan_zip_entries_fast(&p)
            {
                if ext_owned == "pptx" {
                    let slides = entries.iter().filter(|n| n.starts_with("ppt/slides/slide") && n.ends_with(".xml")).count();
                    return Some(serde_json::json!({ "kind": "office", "format": "PowerPoint", "slides": slides }));
                }
                if ext_owned == "xlsx" {
                    let sheets = entries.iter().filter(|n| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml")).count();
                    return Some(serde_json::json!({ "kind": "office", "format": "Excel", "sheets": sheets }));
                }
                return Some(serde_json::json!({ "kind": "office", "format": "Word", "entries": entries.len() }));
            }
            let fmt = match ext_owned.as_str() {
                "doc" => "Word (Legacy)",
                "xls" => "Excel (Legacy)",
                "ppt" => "PowerPoint (Legacy)",
                "odt" => "OpenDocument Text",
                "ods" => "OpenDocument Spreadsheet",
                "odp" => "OpenDocument Presentation",
                _ => "Office",
            };
            Some(serde_json::json!({ "kind": "office", "format": fmt }))
        })
        .await
        .ok()
        .flatten();
        return (None, info, None);
    }

    // 6. 文本/代码/日志/配置类文档（<= 5 MiB）统计行数、字符数与编码
    let is_text = matches!(
        ext,
        "txt" | "md" | "markdown" | "json" | "yaml" | "yml" | "toml" | "ini" | "conf" | "cfg"
            | "xml" | "html" | "htm" | "css" | "scss" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx"
            | "svelte" | "vue" | "rs" | "go" | "py" | "java" | "c" | "cpp" | "cc" | "h" | "hpp"
            | "sh" | "bash" | "zsh" | "sql" | "csv" | "tsv" | "log" | "srt" | "ass" | "vtt" | "nfo"
    );
    if is_text && size <= 5 * 1024 * 1024 {
        let p = full.to_path_buf();
        let doc = tokio::task::spawn_blocking(move || {
            let bytes = std::fs::read(p).ok()?;
            let (encoding, slice) = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                ("UTF-8 BOM", &bytes[3..])
            } else if std::str::from_utf8(&bytes).is_ok() {
                ("UTF-8", &bytes[..])
            } else {
                ("Other / Binary", &bytes[..])
            };
            let text = String::from_utf8_lossy(slice);
            let lines = if text.is_empty() { 0 } else { text.lines().count() };
            let chars = text.chars().count();
            Some(serde_json::json!({
                "kind": "text",
                "lines": lines,
                "chars": chars,
                "encoding": encoding,
            }))
        })
        .await
        .ok()
        .flatten();
        if doc.is_some() {
            return (None, doc, None);
        }
    }

    (None, None, None)
}

/// 查询单文件、单文件夹或多选项目的详细属性（含递归大小统计与隐藏状态）
pub async fn get_properties(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<PropertiesPayload>,
) -> Result<Json<serde_json::Value>, AppError> {
    if req.paths.is_empty() {
        return Err(AppError::BadRequest("未选择任何项目".into()));
    }
    if req.paths.len() > 5000 {
        return Err(AppError::BadRequest("单次查询属性数量超出上限（5000）".into()));
    }
    let can_hidden = user.can_access_hidden();
    let (mount, _, _) = core.mounts.resolve_for_user(&req.mount, "", &user.root_dir, user.readonly, can_hidden)?;
    let can_toggle_hidden = can_hidden && !mount.readonly;

    let mounts = core.mounts.clone();
    let req_mount = req.mount;
    let req_paths = req.paths;
    let user_root = user.root_dir;
    let user_ro = user.readonly;
    let resolved_items: Vec<(PathBuf, String, std::fs::Metadata)> = tokio::task::spawn_blocking(move || -> Result<_, AppError> {
        let mut out = Vec::with_capacity(req_paths.len());
        for raw in &req_paths {
            let (_, full, clean_rel) = mounts.resolve_for_user(&req_mount, raw, &user_root, user_ro, can_hidden)?;
            let meta = std::fs::metadata(&full)
                .map_err(|_| AppError::NotFound("目标文件或文件夹不存在".into()))?;
            out.push((full, clean_rel, meta));
        }
        Ok(out)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;

    if resolved_items.len() == 1 {
        let (full, clean_rel, meta) = resolved_items.into_iter().next().unwrap();
        let name = full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| clean_rel.clone());
        let parent_dir = match clean_rel.rfind('/') {
            Some(i) => format!("/{}", &clean_rel[..i]),
            None => "/".to_string(),
        };
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        let ctime = meta.created().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
        let is_hidden = name.starts_with('.');

        if meta.is_dir() {
            let full_c = full.clone();
            let (total_size, file_count, dir_count, _, truncated) = tokio::task::spawn_blocking(move || {
                dir_stats_bounded(&full_c, can_hidden, 50_000)
            }).await.unwrap_or((0, 0, 0, 0, false));

            return Ok(Json(serde_json::json!({
                "kind": "dir",
                "name": name,
                "path": clean_rel,
                "parent_dir": parent_dir,
                "size": total_size,
                "file_count": file_count,
                "dir_count": dir_count,
                "truncated": truncated,
                "mtime": mtime,
                "ctime": ctime,
                "is_hidden": is_hidden,
                "readonly": mount.readonly,
                "can_toggle_hidden": can_toggle_hidden,
            })));
        } else {
            let ext = full.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            let mime = mime_guess::from_path(&name).first_or_octet_stream().to_string();
            let (media_info, doc_info, archive_info) =
                probe_single_file_details(&core.config.media.ffprobe_bin, &core.config.media.sevenzip_bin, &full, &ext, meta.len()).await;
            return Ok(Json(serde_json::json!({
                "kind": "file",
                "name": name,
                "path": clean_rel,
                "parent_dir": parent_dir,
                "size": meta.len(),
                "ext": ext,
                "mime": mime,
                "mtime": mtime,
                "ctime": ctime,
                "is_hidden": is_hidden,
                "readonly": mount.readonly,
                "can_toggle_hidden": can_toggle_hidden,
                "media": media_info,
                "doc": doc_info,
                "archive": archive_info,
            })));
        }
    }

    // 多选属性汇总（支持多文件、多文件夹或混合选择，去重重叠父子路径避免重复计数）
    let first_rel = resolved_items[0].1.clone();
    let parent_dir = match first_rel.rfind('/') {
        Some(i) => format!("/{}", &first_rel[..i]),
        None => "/".to_string(),
    };
    let item_count = resolved_items.len();
    let mut names: Vec<String> = Vec::with_capacity(item_count.min(6));
    let mut all_hidden = true;
    let mut any_hidden = false;
    for (full, rel, _) in &resolved_items {
        let nm = full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| rel.clone());
        let h = nm.starts_with('.');
        if h { any_hidden = true; } else { all_hidden = false; }
        if names.len() < 6 {
            names.push(nm);
        }
    }

    let (total_size, file_count, dir_count, selected_files, selected_dirs, truncated) =
        tokio::task::spawn_blocking(move || {
            let mut items: Vec<(PathBuf, std::fs::Metadata)> = resolved_items
                .into_iter()
                .map(|(p, _, m)| (p, m))
                .collect();
            items.sort_by(|a, b| a.0.cmp(&b.0));
            let mut total_size = 0u64;
            let mut file_count = 0u64;
            let mut dir_count = 0u64;
            let mut sel_files = 0u64;
            let mut sel_dirs = 0u64;
            let mut truncated = false;
            let mut budget = 50_000usize;
            let mut covered_dirs: Vec<PathBuf> = Vec::new();
            for (p, md) in items {
                if covered_dirs.last().is_some_and(|d| p.starts_with(d)) {
                    continue;
                }
                if md.is_dir() {
                    sel_dirs += 1;
                    dir_count += 1;
                    if budget == 0 {
                        truncated = true;
                        covered_dirs.push(p);
                        continue;
                    }
                    let (sz, fc, dc, used, tr) = dir_stats_bounded(&p, can_hidden, budget);
                    total_size = total_size.saturating_add(sz);
                    file_count += fc;
                    dir_count += dc;
                    covered_dirs.push(p);
                    if tr {
                        truncated = true;
                        budget = 0;
                    } else {
                        budget = budget.saturating_sub(used);
                    }
                } else {
                    sel_files += 1;
                    file_count += 1;
                    total_size = total_size.saturating_add(md.len());
                }
            }
            (total_size, file_count, dir_count, sel_files, sel_dirs, truncated)
        })
        .await
        .unwrap_or((0, 0, 0, 0, 0, false));

    Ok(Json(serde_json::json!({
        "kind": "multi",
        "item_count": item_count,
        "selected_files": selected_files,
        "selected_dirs": selected_dirs,
        "file_count": file_count,
        "dir_count": dir_count,
        "size": total_size,
        "truncated": truncated,
        "parent_dir": parent_dir,
        "names": names,
        "all_hidden": all_hidden,
        "any_hidden": any_hidden,
        "readonly": mount.readonly,
        "can_toggle_hidden": can_toggle_hidden,
    })))
}

