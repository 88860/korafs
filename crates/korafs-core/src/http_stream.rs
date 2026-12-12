use crate::context::CoreState;
use crate::error::AppError;
use axum::{
    body::Body,
    http::{header, HeaderMap, Method, StatusCode},
    response::Response,
};
use percent_encoding::utf8_percent_encode;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

/// 流式传输缓冲区大小（256 KiB），大幅减少系统调用并显著提升在线视频 Range 播放吞吐
pub const STREAM_READ_BUFFER_SIZE: usize = 256 * 1024;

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
        format!("download{}", ascii_trim)
    } else {
        ascii_only
    };
    if as_attachment {
        format!("attachment; filename=\"{}\"; filename*=UTF-8''{}", fallback_name, encoded_utf8)
    } else {
        format!("inline; filename*=UTF-8''{}", encoded_utf8)
    }
}

/// 公共零拷贝/断点续传文件输出（供 korafs-fs 直链/播放 与 korafs-office 拉取原文件共用）
#[allow(clippy::too_many_arguments)]
pub async fn serve_file_optimal_for_user(
    core: &CoreState,
    mount_name: &str,
    rel_path: &str,
    user_root_dir: &str,
    user_readonly: bool,
    method: Method,
    headers: &HeaderMap,
    as_attachment: bool,
) -> Result<Response, AppError> {
    let (mount, full, clean_rel) = core.mounts.resolve_for_user(mount_name, rel_path, user_root_dir, user_readonly)?;
    if core.config.server.use_x_accel && user_root_dir.trim().is_empty() {
        let filename = full.file_name().and_then(|n| n.to_str()).unwrap_or("download");
        let mime = mime_guess::from_path(filename).first_or_octet_stream().to_string();
        let disposition = build_content_disposition(filename, as_attachment);
        let internal_uri = format!("{}/{}", mount.nginx_internal_prefix.trim_end_matches('/'), clean_rel);
        let mut rb = Response::builder()
            .status(StatusCode::OK)
            .header("X-Accel-Redirect", internal_uri)
            .header("X-Accel-Buffering", "no")
            .header(header::CONTENT_TYPE, mime)
            .header(header::CONTENT_DISPOSITION, disposition)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CACHE_CONTROL, "no-transform");
        if as_attachment {
            rb = rb.header("X-Content-Type-Options", "nosniff");
        }
        return rb.body(Body::empty()).map_err(|e| AppError::Internal(e.to_string()));
    }
    serve_path_with_range(&full, method, headers, as_attachment).await
}

/// 解析 HTTP Range（含 bytes=start-end、bytes=start- 与 bytes=-suffix）
pub fn parse_byte_range(headers: &HeaderMap, file_size: u64) -> (u64, u64, bool) {
    let mut start = 0u64;
    let mut end = file_size.saturating_sub(1);
    let mut is_partial = false;

    if file_size > 0
        && let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        && let Some(spec) = range_val.strip_prefix("bytes=")
    {
        let parts: Vec<&str> = spec.split('-').collect();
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
                if !parts[1].is_empty()
                    && let Ok(e) = parts[1].parse::<u64>()
                {
                    end = e.min(file_size.saturating_sub(1));
                }
                if start <= end && start < file_size {
                    is_partial = true;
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
    let meta = tokio::fs::metadata(full).await?;
    let file_size = meta.len();
    let filename = full.file_name().and_then(|n| n.to_str()).unwrap_or("download");
    let mime = mime_guess::from_path(filename).first_or_octet_stream().to_string();

    let disposition = build_content_disposition(filename, as_attachment);

    let (start, end, is_partial) = parse_byte_range(headers, file_size);
    if file_size > 0 && (start >= file_size || start > end) {
        return Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{}", file_size))
            .body(Body::empty())
            .map_err(|e| AppError::Internal(e.to_string()));
    }
    let content_len = if file_size == 0 { 0 } else { end.saturating_sub(start) + 1 };
    let mut builder = Response::builder()
        .status(if is_partial { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK })
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_DISPOSITION, disposition)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, content_len)
        .header("X-Accel-Buffering", "no")
        .header(
            header::CACHE_CONTROL,
            if as_attachment { "private, no-transform" } else { "private, max-age=3600, no-transform" },
        );
    if as_attachment {
        builder = builder.header("X-Content-Type-Options", "nosniff");
    }

    if is_partial {
        builder = builder.header(header::CONTENT_RANGE, format!("bytes {}-{}/{}", start, end, file_size));
    }
    if method == Method::HEAD {
        return builder.body(Body::empty()).map_err(|e| AppError::Internal(e.to_string()));
    }

    let mut file = tokio::fs::File::open(full).await?;
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start)).await?;
    }
    builder
        .body(Body::from_stream(ReaderStream::with_capacity(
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
