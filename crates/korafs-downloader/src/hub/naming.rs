use super::access::sanitize_single_segment;
use super::DownloaderHub;
use crate::model::DownloadTask;
use korafs_core::error::AppError;
use std::sync::OnceLock;

struct PublicOnlyProbeDnsResolver;

impl reqwest::dns::Resolve for PublicOnlyProbeDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            if korafs_core::net::is_forbidden_hostname(&host) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "forbidden host",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            if addrs.is_empty() || addrs.iter().any(|a| korafs_core::net::is_non_public_ip(a.ip())) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "non-public ip blocked",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

pub(crate) fn shared_probe_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .dns_resolver(std::sync::Arc::new(PublicOnlyProbeDnsResolver))
            .build()
            .unwrap_or_default()
    })
}

pub(crate) fn is_public_probe_url(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw) else { return false; };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else { return false; };
    let lower = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if korafs_core::net::is_forbidden_hostname(&lower) {
        return false;
    }
    if let Ok(ip) = lower.parse::<std::net::IpAddr>() {
        return !korafs_core::net::is_non_public_ip(ip);
    }
    true
}

pub(super) async fn validate_torrent_urls_for_user(
    urls: &[String],
    is_admin: bool,
) -> Result<(), korafs_core::error::AppError> {
    if is_admin {
        return Ok(());
    }
    for raw in urls {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(parsed) = reqwest::Url::parse(trimmed) else {
            continue;
        };
        if matches!(parsed.scheme(), "file" | "gopher" | "dict" | "php" | "data" | "javascript") {
            return Err(korafs_core::error::AppError::Forbidden("种子文件包含受限协议地址".into()));
        }
        if matches!(parsed.scheme(), "http" | "https" | "udp" | "ws" | "wss" | "ftp" | "ftps")
            && let Some(host) = parsed.host_str()
        {
            let clean_host = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
            if korafs_core::net::is_forbidden_hostname(&clean_host) {
                return Err(korafs_core::error::AppError::Forbidden("普通账号禁止种子访问回环或内网地址".into()));
            }
            if let Ok(ip) = clean_host.parse::<std::net::IpAddr>()
                && korafs_core::net::is_non_public_ip(ip)
            {
                return Err(korafs_core::error::AppError::Forbidden("普通账号禁止种子访问内网或保留 IP 地址".into()));
            }
        }
    }
    Ok(())
}

async fn validate_public_http_with_redirects(raw: &str) -> Result<(), korafs_core::error::AppError> {
    let mut current = raw.to_string();
    for _ in 0..=4 {
        let parsed = reqwest::Url::parse(&current)
            .map_err(|_| korafs_core::error::AppError::BadRequest("无效的下载链接格式".into()))?;
        let scheme = parsed.scheme();
        if !matches!(scheme, "http" | "https" | "ftp" | "ftps" | "sftp") {
            return Err(korafs_core::error::AppError::Forbidden("普通账号仅允许 http/https/ftp/sftp/magnet/ed2k/thunder 下载链接".into()));
        }
        let Some(host) = parsed.host_str() else {
            return Err(korafs_core::error::AppError::BadRequest("无效的下载链接主机".into()));
        };
        let clean_host = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
        if korafs_core::net::is_forbidden_hostname(&clean_host) {
            return Err(korafs_core::error::AppError::Forbidden("普通账号禁止下载回环或内网地址资源".into()));
        }
        if let Ok(ip) = clean_host.parse::<std::net::IpAddr>() {
            if korafs_core::net::is_non_public_ip(ip) {
                return Err(korafs_core::error::AppError::Forbidden("普通账号禁止下载内网或私有网段资源".into()));
            }
        } else {
            let port = parsed.port_or_known_default().unwrap_or(80);
            let addrs = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                tokio::net::lookup_host((clean_host.as_str(), port)),
            )
            .await
            .map_err(|_| korafs_core::error::AppError::Forbidden("目标域名解析超时，已拒绝下载".into()))?
            .map_err(|_| korafs_core::error::AppError::Forbidden("目标域名解析失败，已拒绝下载".into()))?;
            let mut saw_addr = false;
            for addr in addrs {
                saw_addr = true;
                if korafs_core::net::is_non_public_ip(addr.ip()) {
                    return Err(korafs_core::error::AppError::Forbidden("目标域名解析到内网或保留地址，已拒绝下载".into()));
                }
            }
            if !saw_addr {
                return Err(korafs_core::error::AppError::Forbidden("目标域名未解析到有效地址，已拒绝下载".into()));
            }
        }
        if !matches!(scheme, "http" | "https") {
            return Ok(());
        }
        let Some(resp) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            shared_probe_client().head(&current).send(),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
        else {
            return Ok(());
        };
        if !resp.status().is_redirection() {
            return Ok(());
        }
        let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) else {
            return Ok(());
        };
        let Ok(next) = parsed.join(loc.trim()) else {
            return Err(korafs_core::error::AppError::Forbidden("下载链接重定向目标无效".into()));
        };
        current = next.to_string();
    }
    Err(korafs_core::error::AppError::Forbidden("下载链接重定向次数过多".into()))
}

/// 离线下载链接安全校验：拦截危险本地协议；对非管理员账号额外强制 thunder:// 解包、磁力参数与重定向 SSRF 阻断
pub(crate) async fn validate_download_url_for_user(raw: &str, is_admin: bool) -> Result<(), korafs_core::error::AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(korafs_core::error::AppError::BadRequest("下载链接不能为空".into()));
    }
    let mut current = trimmed.to_string();
    let lower_init = current.to_ascii_lowercase();
    if lower_init.starts_with("thunder://") {
        use base64::Engine as _;
        let encoded = &current["thunder://".len()..];
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded))
            .map_err(|_| korafs_core::error::AppError::BadRequest("无效的迅雷链接编码".into()))?;
        let text = String::from_utf8(decoded)
            .map_err(|_| korafs_core::error::AppError::BadRequest("无效的迅雷链接内容".into()))?;
        let inner = text
            .strip_prefix("AA")
            .and_then(|s| s.strip_suffix("ZZ"))
            .ok_or_else(|| korafs_core::error::AppError::BadRequest("无效的迅雷链接格式".into()))?
            .trim();
        if inner.is_empty() {
            return Err(korafs_core::error::AppError::BadRequest("下载链接不能为空".into()));
        }
        if inner.to_ascii_lowercase().starts_with("thunder://") {
            return Err(korafs_core::error::AppError::BadRequest("不支持嵌套的迅雷链接".into()));
        }
        current = inner.to_string();
    }
    let lower_full = current.to_ascii_lowercase();
    if lower_full.starts_with("magnet:") {
        if is_admin {
            return Ok(());
        }
        let query = current.split_once('?').map(|(_, q)| q).unwrap_or("");
        let mut tracker_urls = Vec::new();
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                let kl = k.to_ascii_lowercase();
                if matches!(kl.as_str(), "ws" | "xs" | "as") {
                    let dec = percent_decode_utf8(v);
                    if !dec.trim().is_empty() {
                        validate_public_http_with_redirects(dec.trim()).await?;
                    }
                } else if kl == "tr" {
                    let dec = percent_decode_utf8(v);
                    if !dec.trim().is_empty() {
                        tracker_urls.push(dec);
                    }
                }
            }
        }
        validate_torrent_urls_for_user(&tracker_urls, false).await?;
        return Ok(());
    }
    if lower_full.starts_with("ed2k:") {
        return Ok(());
    }
    let Ok(parsed) = reqwest::Url::parse(&current) else {
        return Err(korafs_core::error::AppError::BadRequest("无效的下载链接格式".into()));
    };
    let scheme = parsed.scheme();
    if matches!(scheme, "file" | "gopher" | "dict" | "php" | "data" | "javascript") {
        return Err(korafs_core::error::AppError::Forbidden("不允许使用本地或受限协议链接".into()));
    }
    if is_admin {
        return Ok(());
    }
    validate_public_http_with_redirects(&current).await
}


pub fn engine_short_suffix(engine: &str) -> &'static str {
    match engine {
        "qb" => "-qb",
        "aria2" => "-aria2",
        "transmission" => "-tr",
        "xunlei" => "-xl",
        _ => "-dl",
    }
}

pub(crate) fn has_engine_suffix(name: &str, engine: &str) -> bool {
    let suffix = engine_short_suffix(engine);
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(suffix) {
        return true;
    }
    for compound in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if lower.ends_with(compound) && trimmed.len() > compound.len() {
            let stem = &lower[..trimmed.len() - compound.len()];
            if stem.ends_with(suffix) {
                return true;
            }
        }
    }
    if let Some(dot) = trimmed.rfind('.')
        && dot > 0
        && dot + 1 < trimmed.len()
        && is_file_like_ext(&trimmed[dot + 1..])
    {
        let stem = &lower[..dot];
        if stem.ends_with(suffix) {
            return true;
        }
    }
    false
}

pub(super) fn strip_known_engine_suffix(name: &str) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    for sfx in [
        "-aria2",
        "-qb",
        "-tr",
        "-xl",
        "-dl",
        "_qbittorrent",
        "_transmission",
        "_aria2",
        "_迅雷",
        "_qb",
        "_tr",
        "_xl",
    ] {
        if let Some(pos) = lower.rfind(sfx) {
            let after = &trimmed[pos + sfx.len()..];
            if after.is_empty() || after.starts_with('.') {
                return format!("{}{}", &trimmed[..pos], after);
            }
        }
    }
    trimmed.to_string()
}

fn is_known_file_ext(ext: &str) -> bool {
    if ext.is_empty() || ext.len() > 7 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "ts" | "m2ts" | "rmvb"
        | "mp3" | "flac" | "wav" | "aac" | "m4a" | "ogg" | "opus" | "wma"
        | "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "iso" | "img"
        | "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "heic" | "avif" | "svg"
        | "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "epub" | "srt" | "ass" | "vtt" | "nfo"
        | "exe" | "msi" | "dmg" | "pkg" | "deb" | "rpm" | "apk" | "bin" | "torrent"
    )
}

fn is_file_like_ext(ext: &str) -> bool {
    if is_known_file_ext(ext) {
        return true;
    }
    !ext.is_empty()
        && ext.len() <= 6
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
        && ext.chars().any(|c| c.is_ascii_alphabetic())
}

/// 明确为目录（多文件种子根目录）时：直接在目录名末尾追加 `-qb`/`-aria2`/`-tr`/`-xl`，绝不拆目录名中的点号
pub(crate) fn append_engine_suffix_for_dir(name: &str, engine: &str) -> String {
    let suffix = engine_short_suffix(engine);
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return format!("download{suffix}");
    }
    if trimmed.to_ascii_lowercase().ends_with(suffix) {
        trimmed.to_string()
    } else {
        format!("{trimmed}{suffix}")
    }
}

/// 迅雷跨引擎冲突时构造独立隔离子目录名与路径（如 `foo.iso` -> `/data/foo-xl`、`Season.01` -> `/data/Season.01-xl`）
pub(super) fn xunlei_conflict_save_dir(effective_dir: &str, conflict_name: &str) -> String {
    let trimmed = conflict_name.trim();
    let lower = trimmed.to_ascii_lowercase();
    let mut stem = trimmed;
    let mut stripped_compound = false;
    for compound in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if lower.ends_with(compound) && trimmed.len() > compound.len() {
            stem = &trimmed[..trimmed.len() - compound.len()];
            stripped_compound = true;
            break;
        }
    }
    if !stripped_compound
        && let Some(dot) = trimmed.rfind('.')
        && dot > 0
        && dot + 1 < trimmed.len()
        && is_known_file_ext(&trimmed[dot + 1..])
    {
        stem = &trimmed[..dot];
    }
    let clean_stem = strip_known_engine_suffix(stem);
    let iso_dir = append_engine_suffix_for_dir(&clean_stem, "xunlei");
    let safe_dir = super::access::sanitize_single_segment(&iso_dir).unwrap_or_else(|| "download-xl".into());
    format!("{}/{safe_dir}", effective_dir.trim_end_matches('/'))
}

fn append_engine_suffix_with<F>(name: &str, engine: &str, is_ext: F) -> String
where
    F: Fn(&str) -> bool,
{
    let suffix = engine_short_suffix(engine);
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return format!("download{suffix}");
    }
    let lower = trimmed.to_ascii_lowercase();
    for compound in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if lower.ends_with(compound) && trimmed.len() > compound.len() {
            let stem = &trimmed[..trimmed.len() - compound.len()];
            if stem.to_ascii_lowercase().ends_with(suffix) {
                return trimmed.to_string();
            }
            return format!("{stem}{suffix}{}", &trimmed[trimmed.len() - compound.len()..]);
        }
    }
    if let Some(dot) = trimmed.rfind('.')
        && dot > 0
        && dot + 1 < trimmed.len()
        && is_ext(&trimmed[dot + 1..])
    {
        let stem = &trimmed[..dot];
        let ext = &trimmed[dot..];
        if stem.to_ascii_lowercase().ends_with(suffix) {
            return trimmed.to_string();
        }
        return format!("{stem}{suffix}{ext}");
    }
    if lower.ends_with(suffix) {
        trimmed.to_string()
    } else {
        format!("{trimmed}{suffix}")
    }
}

/// 明确为单文件时：将 `-qb`/`-aria2`/`-tr`/`-xl` 插在文件扩展名之前（如 `1.mp3` -> `1-aria2.mp3`、`1.mp4` -> `1-qb.mp4`）
pub(crate) fn append_engine_suffix_for_file(name: &str, engine: &str) -> String {
    append_engine_suffix_with(name, engine, is_file_like_ext)
}

/// 在保留真实文件扩展名的前提下追加下载器短后缀（如 `1.mp3` -> `1-aria2.mp3`，`Movie.2026.x264` -> `Movie.2026.x264-qb`）
pub(crate) fn append_engine_suffix(name: &str, engine: &str) -> String {
    append_engine_suffix_with(name, engine, is_known_file_ext)
}


pub(crate) fn pick_best_engine_for_url(url: &str, enabled: &[&'static str]) -> Result<&'static str, AppError> {
    if enabled.is_empty() {
        return Err(AppError::BadRequest("未安装或未启用下载器，请先前往设置配置下载器".into()));
    }
    let lower = url.trim().to_ascii_lowercase();
    let is_xunlei_only = lower.starts_with("thunder://")
        || lower.starts_with("ed2k://")
        || lower.starts_with("flashget://")
        || lower.starts_with("qqdl://");
    if is_xunlei_only {
        if enabled.contains(&"xunlei") {
            return Ok("xunlei");
        }
        return Err(AppError::BadRequest(
            "检测到迅雷/电驴专链，当前仅「迅雷」支持此类链接，请先在设置中启用迅雷".into(),
        ));
    }

    let is_bt = lower.starts_with("magnet:")
        || lower.ends_with(".torrent")
        || lower.contains(".torrent?");
    if is_bt {
        for cand in ["qb", "transmission", "aria2", "xunlei"] {
            if enabled.contains(&cand) {
                return Ok(cand);
            }
        }
    }

    for cand in ["aria2", "xunlei", "qb", "transmission"] {
        if enabled.contains(&cand) {
            return Ok(cand);
        }
    }
    Ok(enabled[0])
}

fn base32_to_hex(s: &str) -> Option<String> {
    let mut buf = 0u32;
    let mut bits = 0u8;
    let mut bytes = Vec::with_capacity(20);
    for b in s.to_ascii_uppercase().bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        buf = (buf << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buf >> bits) & 0xff) as u8);
        }
    }
    if bytes.len() != 20 {
        return None;
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(40);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    Some(out)
}

pub(crate) fn normalize_infohash(raw: &str) -> Option<String> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.len() == 40 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(clean);
    }
    if clean.len() == 32 && clean.bytes().all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)) {
        return base32_to_hex(&clean);
    }
    if clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(clean);
    }
    None
}

pub(crate) fn extract_infohash(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    if let Some(idx) = lower.find("xt=urn:btih:") {
        let rest = &lower[idx + "xt=urn:btih:".len()..];
        let hash: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if let Some(norm) = normalize_infohash(&hash) {
            return Some(norm);
        }
    }
    if let Some(idx) = lower.find("xt=urn:btmh:1220") {
        let rest = &lower[idx + "xt=urn:btmh:1220".len()..];
        let hash: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        if hash.len() == 64 {
            return Some(hash);
        }
    }
    None
}

pub(super) fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn extract_candidate_name(url: &str, explicit: Option<&str>) -> Option<String> {
    if let Some(ex) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(ex.to_string());
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("magnet:") {
        let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k.eq_ignore_ascii_case("dn")
                && !v.is_empty()
            {
                let decoded = percent_decode_utf8(&v.replace('+', " "));
                if let Some(clean) = sanitize_single_segment(&decoded) {
                    return Some(clean);
                }
            }
        }
        return extract_infohash(url).map(|h| format!("magnet_{}", &h[..8.min(h.len())]));
    }
    if lower.starts_with("ed2k://") {
        let parts: Vec<&str> = url.split('|').collect();
        if parts.len() >= 4 && parts[1].eq_ignore_ascii_case("file") && !parts[2].trim().is_empty() {
            let decoded = percent_decode_utf8(parts[2].trim());
            if let Some(clean) = sanitize_single_segment(&decoded) {
                return Some(clean);
            }
        }
    }
    if let Ok(parsed) = reqwest::Url::parse(url)
        && let Some(last) = parsed.path_segments().and_then(|mut s| s.next_back())
        && !last.is_empty()
    {
        let decoded = percent_decode_utf8(last);
        return sanitize_single_segment(&decoded);
    }
    None
}

pub(super) async fn snapshot_other_engine_tasks(
    hub: &DownloaderHub,
    target_engine: &str,
) -> Vec<DownloadTask> {
    let enabled = hub.enabled_engines();
    let enabled_ref = &enabled;
    let probe_timeout = std::time::Duration::from_millis(1500);
    let fetch_other = |eng: &'static str| async move {
        if eng == target_engine || !enabled_ref.contains(&eng) {
            return Vec::new();
        }
        hub.list_engine_resilient(eng, probe_timeout).await
    };
    let (o_qb, o_a2, o_tr, o_xl) = tokio::join!(
        fetch_other("qb"),
        fetch_other("aria2"),
        fetch_other("transmission"),
        fetch_other("xunlei"),
    );
    let mut other_tasks: Vec<DownloadTask> = Vec::with_capacity(o_qb.len() + o_a2.len() + o_tr.len() + o_xl.len());
    other_tasks.extend(o_qb);
    other_tasks.extend(o_a2);
    other_tasks.extend(o_tr);
    other_tasks.extend(o_xl);
    other_tasks
}

pub(super) async fn has_cross_engine_conflict_with_snapshot(
    hub: &DownloaderHub,
    target_engine: &str,
    hash: Option<&str>,
    cand_name: Option<&str>,
    effective_save_dir: &str,
    other_tasks: &[DownloadTask],
) -> bool {
    let norm_hash = hash.and_then(normalize_infohash);
    let cand_norm = cand_name
        .map(strip_known_engine_suffix)
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    if hub.has_recent_other_engine_submission(target_engine, norm_hash.as_deref(), cand_norm.as_deref()) {
        return true;
    }

    for t in other_tasks {
        if let Some(ref h) = norm_hash {
            let tid_norm = normalize_infohash(&t.id);
            let tih_norm = t.info_hash.as_deref().and_then(normalize_infohash);
            if t.id.eq_ignore_ascii_case(h)
                || tid_norm.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(h))
                || tih_norm.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(h))
                || t.info_hash.as_deref().is_some_and(|ih| ih.eq_ignore_ascii_case(h))
            {
                return true;
            }
        }
        if let Some(ref cl) = cand_norm {
            let t_norm = strip_known_engine_suffix(&t.name).to_ascii_lowercase();
            if !t_norm.is_empty() && t_norm == *cl {
                return true;
            }
        }
    }

    if let Some(cname) = cand_name
        && !cname.is_empty()
        && !effective_save_dir.is_empty()
    {
        let base = std::path::Path::new(effective_save_dir);
        let stripped = strip_known_engine_suffix(cname);
        let candidates: Vec<&str> = if !stripped.is_empty() && stripped != cname {
            vec![cname, stripped.as_str()]
        } else {
            vec![cname]
        };
        let check_paths: Vec<std::path::PathBuf> = candidates
            .into_iter()
            .flat_map(|n| {
                [
                    base.join(n),
                    base.join(format!("{n}.xltd")),
                    base.join(format!("{n}.xltd.cfg")),
                    base.join(format!("{n}.aria2")),
                    base.join(format!("{n}.!qB")),
                    base.join(format!("{n}.part")),
                ]
            })
            .collect();
        if tokio::task::spawn_blocking(move || check_paths.iter().any(|p| p.exists()))
            .await
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

pub(crate) async fn has_cross_engine_conflict(
    hub: &DownloaderHub,
    target_engine: &str,
    hash: Option<&str>,
    cand_name: Option<&str>,
    effective_save_dir: &str,
) -> bool {
    let other_tasks = snapshot_other_engine_tasks(hub, target_engine).await;
    has_cross_engine_conflict_with_snapshot(
        hub,
        target_engine,
        hash,
        cand_name,
        effective_save_dir,
        &other_tasks,
    )
    .await
}

pub(super) async fn resolve_collision_rename_with_snapshot(
    hub: &DownloaderHub,
    target_engine: &str,
    url: &str,
    effective_save_dir: &str,
    explicit_name: Option<String>,
    other_tasks: &[DownloadTask],
) -> (Option<String>, Option<String>) {
    let cand = extract_candidate_name(url, explicit_name.as_deref());
    let hash = extract_infohash(url);
    if has_cross_engine_conflict_with_snapshot(
        hub,
        target_engine,
        hash.as_deref(),
        cand.as_deref(),
        effective_save_dir,
        other_tasks,
    )
    .await
    {
        let base_name = cand.unwrap_or_else(|| {
            hash.as_deref()
                .map(|h| format!("bt_{}", &h[..8.min(h.len())]))
                .unwrap_or_else(|| "download".into())
        });
        let renamed = append_engine_suffix(&base_name, target_engine);
        (Some(renamed.clone()), Some(renamed))
    } else {
        (explicit_name, None)
    }
}

pub(super) async fn resolve_collision_rename(
    hub: &DownloaderHub,
    target_engine: &str,
    url: &str,
    effective_save_dir: &str,
    explicit_name: Option<String>,
) -> (Option<String>, Option<String>) {
    let other_tasks = snapshot_other_engine_tasks(hub, target_engine).await;
    resolve_collision_rename_with_snapshot(
        hub,
        target_engine,
        url,
        effective_save_dir,
        explicit_name,
        &other_tasks,
    )
    .await
}


pub(super) fn normalize_download_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() > 10 && trimmed[..10].eq_ignore_ascii_case("thunder://")
        && let Some(bytes) = crate::common::decode_base64_lenient(&trimmed[10..])
        && let Ok(text) = String::from_utf8(bytes)
    {
        let s = text.strip_prefix("AA").unwrap_or(&text);
        let clean = s.strip_suffix("ZZ").unwrap_or(s).trim();
        if !clean.is_empty() {
            return clean.to_string();
        }
    }
    trimmed.to_string()
}

