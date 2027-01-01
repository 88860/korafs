use crate::context::CoreState;
use crate::error::AppError;
use axum::{
    body::Body,
    http::{header, HeaderMap, Method, StatusCode},
    response::Response,
};
use percent_encoding::utf8_percent_encode;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

/// 流式传输缓冲区大小（256 KiB），大幅减少系统调用并显著提升在线视频 Range 播放吞吐
pub const STREAM_READ_BUFFER_SIZE: usize = 256 * 1024;

/// 统一生成基于毫秒级修改时间与字节大小的文件乐观锁版本标识
pub fn file_version_info(meta: &std::fs::Metadata) -> (String, i64, u64) {
    let dur = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    let mtime_ms = dur.map(|d| d.as_millis()).unwrap_or(0);
    let mtime_sec = dur.map(|d| d.as_secs() as i64).unwrap_or(0);
    let size = meta.len();
    (format!("{mtime_ms}:{size}"), mtime_sec, size)
}

pub fn build_content_disposition(filename: &str, as_attachment: bool) -> String {
    const ATTR_ENCODE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.');
    let encoded_utf8 = utf8_percent_encode(filename, ATTR_ENCODE).to_string();
    let ascii_only: String = filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let ascii_trim = ascii_only.trim_matches('_');
    let fallback_name = if ascii_trim.is_empty() || ascii_trim.starts_with('.') {
        format!("download{ascii_trim}")
    } else {
        ascii_only
    };
    if as_attachment {
        format!("attachment; filename=\"{fallback_name}\"; filename*=UTF-8''{encoded_utf8}")
    } else {
        format!("inline; filename*=UTF-8''{encoded_utf8}")
    }
}

fn encode_x_accel_uri(prefix: &str, clean_rel: &str) -> String {
    const X_ACCEL_ENCODE: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'#')
        .add(b'%')
        .add(b'?')
        .add(b'<')
        .add(b'>')
        .add(b'`')
        .add(b'{')
        .add(b'}');
    let encoded_rel = clean_rel
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|seg| utf8_percent_encode(seg, X_ACCEL_ENCODE).to_string())
        .collect::<Vec<_>>()
        .join("/");
    format!("{}/{}", prefix.trim_end_matches('/'), encoded_rel)
}

fn is_active_web_mime(mime: &str) -> bool {
    let low = mime.to_ascii_lowercase();
    low.starts_with("text/html")
        || low.starts_with("application/xhtml")
        || low.starts_with("image/svg")
        || low.starts_with("text/xml")
        || low.starts_with("application/xml")
        || low.starts_with("text/xsl")
        || low.ends_with("+xml")
        || low.contains("javascript")
}

fn is_streamable_media(filename: &str, mime: &str) -> bool {
    if mime.starts_with("video/") || mime.starts_with("audio/") {
        return true;
    }
    matches!(
        std::path::Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("mkv" | "ts" | "m2ts" | "mts" | "flv" | "f4v" | "rmvb" | "rm" | "flac" | "ape" | "opus")
    )
}

#[expect(clippy::too_many_arguments)]
pub async fn serve_resolved_optimal(
    core: &CoreState,
    mount: &crate::config::MountConfig,
    full: &std::path::Path,
    clean_rel: &str,
    user_root_dir: &str,
    method: Method,
    headers: &HeaderMap,
    as_attachment: bool,
) -> Result<Response, AppError> {
    if !as_attachment {
        let filename = full.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let mime = mime_guess::from_path(filename).first_or_octet_stream();
        if is_streamable_media(filename, mime.essence_str()) {
            core.mark_media_stream_active();
        }
    }
    if core.config.server.use_x_accel && user_root_dir.trim().is_empty() {
        let meta = tokio::fs::metadata(full).await?;
        if meta.is_dir() {
            return Err(AppError::BadRequest("不能直接以文件流读取目录".into()));
        }
        let filename = full.file_name().and_then(|n| n.to_str()).unwrap_or("download");
        let mime = mime_guess::from_path(filename).first_or_octet_stream().to_string();
        let disposition = build_content_disposition(filename, as_attachment);
        let internal_uri = encode_x_accel_uri(&mount.nginx_internal_prefix, clean_rel);
        let is_active = !as_attachment && is_active_web_mime(&mime);
        let (ver, mtime_sec, _) = file_version_info(&meta);
        let mut rb = Response::builder()
            .status(StatusCode::OK)
            .header("X-Accel-Redirect", internal_uri)
            .header("X-Accel-Buffering", "no")
            .header(header::CONTENT_TYPE, mime)
            .header(header::CONTENT_DISPOSITION, disposition)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CACHE_CONTROL, "no-transform")
            .header("X-Content-Type-Options", "nosniff")
            .header("X-Korafs-Version", &ver)
            .header("X-Korafs-Mtime", mtime_sec.to_string())
            .header(header::ETAG, format!("\"{ver}\""));
        if is_active {
            rb = rb.header("Content-Security-Policy", "sandbox; default-src 'none'; img-src data:; style-src 'unsafe-inline'");
        }
        return rb.body(Body::empty()).map_err(|e| AppError::Internal(e.to_string()));
    }
    serve_path_with_range(full, method, headers, as_attachment).await
}

/// 公共零拷贝/断点续传文件输出（供 korafs-fs 直链/播放 与 korafs-office 拉取原文件共用）
#[expect(clippy::too_many_arguments)]
pub async fn serve_file_optimal_for_user(
    core: &CoreState,
    mount_name: &str,
    rel_path: &str,
    user_root_dir: &str,
    user_readonly: bool,
    allow_hidden: bool,
    method: Method,
    headers: &HeaderMap,
    as_attachment: bool,
) -> Result<Response, AppError> {
    let (mount, full, clean_rel) =
        core.mounts.resolve_for_user(mount_name, rel_path, user_root_dir, user_readonly, allow_hidden)?;
    serve_resolved_optimal(core, &mount, &full, &clean_rel, user_root_dir, method, headers, as_attachment).await
}

/// 只读分享文件输出（保留调用方已校验过的创建者 `allow_hidden` 权限，避免只读挂载标志抹除隐藏文件访问权）
#[expect(clippy::too_many_arguments)]
pub async fn serve_file_read_optimal_for_user(
    core: &CoreState,
    mount_name: &str,
    rel_path: &str,
    user_root_dir: &str,
    allow_hidden: bool,
    method: Method,
    headers: &HeaderMap,
    as_attachment: bool,
) -> Result<Response, AppError> {
    let (mount, full, clean_rel) =
        core.mounts.resolve_read_for_user(mount_name, rel_path, user_root_dir, allow_hidden)?;
    serve_resolved_optimal(core, &mount, &full, &clean_rel, user_root_dir, method, headers, as_attachment).await
}

/// 解析 HTTP Range（含 bytes=start-end、bytes=start- 与 bytes=-suffix）
pub fn parse_byte_range(headers: &HeaderMap, file_size: u64) -> (u64, u64, bool) {
    let mut start = 0u64;
    let mut end = file_size.saturating_sub(1);
    let mut is_partial = false;

    if file_size > 0
        && let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).map(str::trim)
        && let Some(spec) = range_val.strip_prefix("bytes=")
    {
        let parts: Vec<&str> = spec.trim().split('-').map(str::trim).collect();
        if parts.len() == 2 {
            if parts[0].is_empty() {
                if let Ok(suffix) = parts[1].parse::<u64>()
                    && suffix > 0
                {
                    start = file_size.saturating_sub(suffix);
                    is_partial = true;
                }
            } else if let Ok(s) = parts[0].parse::<u64>() {
                start = s;
                let end_ok = if parts[1].is_empty() {
                    true
                } else if let Ok(e) = parts[1].parse::<u64>() {
                    end = e.min(file_size.saturating_sub(1));
                    true
                } else {
                    false
                };
                if end_ok && start <= end && start < file_size {
                    is_partial = true;
                } else if !end_ok {
                    start = 0;
                    end = file_size.saturating_sub(1);
                }
            }
        }
    }
    (start, end, is_partial)
}

/// 公共本地文件 HTTP Range 流式输出（供文件系统直链与下载器已完成文件共用）
pub async fn serve_path_with_range(
    full: &std::path::Path,
    method: Method,
    headers: &HeaderMap,
    as_attachment: bool,
) -> Result<Response, AppError> {
    let (std_file, meta) = if method == Method::HEAD {
        (None, tokio::fs::metadata(full).await?)
    } else {
        let open_path = full.to_path_buf();
        let (f, m) = tokio::task::spawn_blocking(move || -> std::io::Result<(std::fs::File, std::fs::Metadata)> {
            let f = std::fs::File::open(&open_path)?;
            let m = f.metadata()?;
            Ok((f, m))
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
        (Some(f), m)
    };
    if meta.is_dir() {
        return Err(AppError::BadRequest("不能直接以文件流读取目录".into()));
    }
    let file_size = meta.len();
    let filename = full.file_name().and_then(|n| n.to_str()).unwrap_or("download");
    let mime = mime_guess::from_path(filename).first_or_octet_stream().to_string();

    let disposition = build_content_disposition(filename, as_attachment);

    let raw_range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    let range_unsatisfiable = if let Some(rv) = raw_range
        && let Some(spec) = rv.strip_prefix("bytes=")
    {
        file_size == 0 || spec.trim() == "-0"
    } else {
        false
    };
    let (start, end, is_partial) = parse_byte_range(headers, file_size);
    if range_unsatisfiable || (file_size > 0 && (start >= file_size || start > end)) {
        return Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{file_size}"))
            .body(Body::empty())
            .map_err(|e| AppError::Internal(e.to_string()));
    }
    let content_len = if file_size == 0 { 0 } else { end.saturating_sub(start) + 1 };
    let is_active = !as_attachment && is_active_web_mime(&mime);
    let (version_tok, mtime_sec, _) = file_version_info(&meta);
    let mut builder = Response::builder()
        .status(if is_partial { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK })
        .header(header::CONTENT_TYPE, &mime)
        .header(header::CONTENT_DISPOSITION, disposition)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, content_len)
        .header("X-Accel-Buffering", "no")
        .header("X-Content-Type-Options", "nosniff")
        .header("X-Korafs-Version", &version_tok)
        .header("X-Korafs-Mtime", mtime_sec.to_string())
        .header(header::ETAG, format!("\"{version_tok}\""))
        .header(
            header::CACHE_CONTROL,
            if as_attachment { "private, no-transform" } else { "private, max-age=3600, no-transform" },
        );
    if is_active {
        builder = builder.header("Content-Security-Policy", "sandbox; default-src 'none'; img-src data:; style-src 'unsafe-inline'");
    }

    if is_partial {
        builder = builder.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{file_size}"));
    }
    let Some(mut f) = std_file else {
        return builder.body(Body::empty()).map_err(|e| AppError::Internal(e.to_string()));
    };

    let is_media_seq = !as_attachment && is_streamable_media(filename, &mime);
    let std_file = tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
        use std::io::Seek;
        #[cfg(target_os = "linux")]
        if is_media_seq {
            use std::os::unix::io::AsRawFd;
            unsafe {
                libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_SEQUENTIAL);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = is_media_seq;
        if start > 0 {
            f.seek(std::io::SeekFrom::Start(start))?;
        }
        Ok(f)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;
    let file = tokio::fs::File::from_std(std_file);
    builder
        .body(Body::from_stream(ReaderStream::with_capacity(
            file.take(content_len),
            STREAM_READ_BUFFER_SIZE,
        )))
        .map_err(|e| AppError::Internal(e.to_string()))
}

/// 流式输出缓存文件（如 HLS `.m4s`/`.ts` 分片），支持 `HEAD` 零读取与 `Range 206/416`，避免整段读入内存。
pub async fn serve_cached_file_with_range(
    full: &std::path::Path,
    method: Method,
    headers: &HeaderMap,
    mime: &str,
    cache_ctrl: &str,
) -> Result<Response, AppError> {
    let (std_file, meta) = if method == Method::HEAD {
        (None, tokio::fs::metadata(full).await?)
    } else {
        let open_path = full.to_path_buf();
        let (f, m) = tokio::task::spawn_blocking(move || -> std::io::Result<(std::fs::File, std::fs::Metadata)> {
            let f = std::fs::File::open(&open_path)?;
            let m = f.metadata()?;
            Ok((f, m))
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
        (Some(f), m)
    };
    if meta.is_dir() {
        return Err(AppError::BadRequest("不能直接以文件流读取目录".into()));
    }
    let total_len = meta.len();
    let raw_range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    let range_unsatisfiable = if let Some(rv) = raw_range
        && let Some(spec) = rv.strip_prefix("bytes=")
    {
        total_len == 0 || spec.trim() == "-0"
    } else {
        false
    };
    let (start, end, is_partial) = parse_byte_range(headers, total_len);
    if range_unsatisfiable || (total_len > 0 && (start >= total_len || start > end)) {
        return Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
            .body(Body::empty())
            .map_err(|e| AppError::Internal(e.to_string()));
    }
    let content_len = if total_len == 0 { 0 } else { end.saturating_sub(start) + 1 };
    let mut rb = Response::builder()
        .status(if is_partial { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK })
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, content_len)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, cache_ctrl)
        .header("X-Accel-Buffering", "no");
    if is_partial {
        rb = rb.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total_len}"));
    }
    let Some(mut f) = std_file else {
        return rb.body(Body::empty()).map_err(|e| AppError::Internal(e.to_string()));
    };
    let std_file = tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
        use std::io::Seek;
        if start > 0 {
            f.seek(std::io::SeekFrom::Start(start))?;
        }
        Ok(f)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;
    let file = tokio::fs::File::from_std(std_file);
    rb.body(Body::from_stream(ReaderStream::with_capacity(
        file.take(content_len),
        STREAM_READ_BUFFER_SIZE,
    )))
    .map_err(|e| AppError::Internal(e.to_string()))
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum LenientBoolInput {
    Bool(bool),
    Num(i64),
    Str(String),
}

pub fn deserialize_lenient_bool<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;
    match LenientBoolInput::deserialize(deserializer)? {
        LenientBoolInput::Bool(b) => Ok(b),
        LenientBoolInput::Num(n) => Ok(n != 0),
        LenientBoolInput::Str(s) => Ok(matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_accel_uri_encodes_special_chars_and_preserves_slashes() {
        assert_eq!(
            encode_x_accel_uri("/_internal/root/", "dir/a#b?c%20d.mp4"),
            "/_internal/root/dir/a%23b%3Fc%2520d.mp4"
        );
    }
}
