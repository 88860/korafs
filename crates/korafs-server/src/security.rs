use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, StatusCode},
    middleware::Next,
    response::Response,
};

fn decode_percent_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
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

fn is_blocked_scanner_probe(raw_path: &str, raw_query: &str) -> bool {
    if raw_path.contains('\0') || raw_query.contains("%00") || raw_path.contains("%00") {
        return true;
    }
    // 干净路径快速通道：无百分比编码且无反斜杠时零堆分配直接逐段校验
    let needs_path_decode = raw_path.contains('%') || raw_path.contains('\\');
    let path_owned;
    let twice = if needs_path_decode {
        let once = decode_percent_lossy(raw_path);
        path_owned = decode_percent_lossy(&once).replace('\\', "/").to_ascii_lowercase();
        if path_owned.contains('\0') {
            return true;
        }
        path_owned.as_str()
    } else {
        raw_path
    };

    for seg in twice.split('/') {
        if seg == ".."
            || seg.eq_ignore_ascii_case(".git")
            || seg.eq_ignore_ascii_case(".svn")
            || seg.eq_ignore_ascii_case(".hg")
            || seg.eq_ignore_ascii_case(".env")
            || seg.get(..5).is_some_and(|p| p.eq_ignore_ascii_case(".env."))
            || seg.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(".korafs_"))
            || seg.eq_ignore_ascii_case(".korafs-meta")
            || seg.eq_ignore_ascii_case(".htaccess")
            || seg.eq_ignore_ascii_case(".htpasswd")
            || seg.eq_ignore_ascii_case(".ds_store")
        {
            return true;
        }
    }

    if !raw_query.is_empty() {
        let q_owned;
        let q_dec = if raw_query.contains('%') || raw_query.contains('\\') || raw_query.bytes().any(|b| b.is_ascii_uppercase()) {
            q_owned = decode_percent_lossy(&decode_percent_lossy(raw_query))
                .replace('\\', "/")
                .to_lowercase();
            q_owned.as_str()
        } else {
            raw_query
        };
        if q_dec.contains('\0')
            || q_dec.contains(".korafs_")
            || q_dec.contains(".korafs-meta")
        {
            return true;
        }
        if raw_query.contains("..") || raw_query.contains('%') || raw_query.contains('\\') {
            for kv in raw_query.split('&') {
                let raw_val = kv.split_once('=').map(|(_, v)| v).unwrap_or(kv);
                let v_owned;
                let v_dec = if raw_val.contains('%') || raw_val.contains('\\') {
                    v_owned = decode_percent_lossy(&decode_percent_lossy(raw_val))
                        .replace('\\', "/")
                        .to_lowercase();
                    v_owned.as_str()
                } else {
                    raw_val
                };
                if v_dec.split('/').any(|seg| seg == "..") {
                    return true;
                }
            }
        }
    }

    const BLOCKED_PREFIXES: &[&str] = &[
        "/config.yaml",
        "/config.yml",
        "/config.example.yaml",
        "/korafs.db",
        "/data/korafs.db",
        "/wp-admin",
        "/wp-login",
        "/wp-includes",
        "/phpmyadmin",
        "/phpinfo.php",
        "/actuator",
        "/server-status",
        "/cgi-bin",
        "/.well-known/security",
        "/.aws",
        "/.ssh",
        "/vendor/phpunit",
    ];
    let path_lower = if needs_path_decode {
        twice.to_string()
    } else if twice.bytes().any(|b| b.is_ascii_uppercase()) {
        twice.to_ascii_lowercase()
    } else {
        String::new()
    };
    let check_path = if path_lower.is_empty() { twice } else { path_lower.as_str() };
    if BLOCKED_PREFIXES.iter().any(|p| check_path.starts_with(p)) {
        return true;
    }

    if !check_path.starts_with("/api/")
        && !check_path.starts_with("/d/")
        && !check_path.starts_with("/dl/")
        && (check_path.ends_with(".sql")
            || check_path.ends_with(".sqlite")
            || check_path.ends_with(".db")
            || check_path.ends_with(".bak")
            || check_path.ends_with(".old")
            || check_path.ends_with(".swp"))
    {
        return true;
    }

    false
}

fn attach_security_headers(resp: &mut Response) {
    let headers = resp.headers_mut();
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("SAMEORIGIN"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "x-permitted-cross-domain-policies",
        HeaderValue::from_static("none"),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
}

fn has_korafs_cookie(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|raw| {
            raw.split(';').any(|pair| {
                pair.trim()
                    .split_once('=')
                    .is_some_and(|(k, v)| k.trim() == "korafs_token" && !v.trim().is_empty())
            })
        })
}

fn origin_matches_host(origin: &str, host: &str, default_https: bool) -> bool {
    let trimmed = origin.trim().trim_end_matches('/');
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        return false;
    };
    let Some(orig_auth) = korafs_core::context::sanitize_host_authority(rest) else {
        return false;
    };
    let Some(host_auth) = korafs_core::context::sanitize_host_authority(host) else {
        return false;
    };
    let norm = |s: &str, sch: &str| {
        let low = s.to_ascii_lowercase();
        let def_port = if sch == "https" { ":443" } else { ":80" };
        low.strip_suffix(def_port).unwrap_or(&low).to_string()
    };
    if default_https && scheme != "https" {
        return false;
    }
    let host_scheme = if default_https { "https" } else { scheme };
    norm(&orig_auth, scheme) == norm(&host_auth, host_scheme)
}

fn is_csrf_blocked(
    method: &axum::http::Method,
    path: &str,
    headers: &axum::http::HeaderMap,
    peer: Option<&korafs_core::context::RequestPeerInfo>,
    trusted_proxies: &[String],
) -> bool {
    if matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS) {
        return false;
    }
    if path == "/api/v1/office/callback" {
        return false;
    }
    if headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.starts_with("Bearer "))
    {
        return false;
    }
    if !has_korafs_cookie(headers) {
        return false;
    }
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        let val = sfs.trim();
        if !val.eq_ignore_ascii_case("same-origin") && !val.eq_ignore_ascii_case("none") {
            return true;
        }
    }
    if let Some(origin) = headers.get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let req_host = korafs_core::context::extract_request_host_with_peer(headers, peer, trusted_proxies);
        let is_https = korafs_core::context::is_https_request_with_peer(headers, peer, trusted_proxies);
        if req_host.is_empty() || !origin_matches_host(origin, &req_host, is_https) {
            return true;
        }
    }
    false
}

pub(crate) async fn csrf_middleware(
    axum::extract::State(core): axum::extract::State<korafs_core::context::CoreState>,
    req: Request,
    next: Next,
) -> Response {
    let peer = req.extensions().get::<korafs_core::context::RequestPeerInfo>().copied();
    if is_csrf_blocked(
        req.method(),
        req.uri().path(),
        req.headers(),
        peer.as_ref(),
        &core.config.server.trusted_proxies,
    ) {
        let mut resp = Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"code":"FORBIDDEN","message":"Cross-site request blocked"}"#))
            .unwrap();
        attach_security_headers(&mut resp);
        return resp;
    }
    next.run(req).await
}

pub(crate) async fn security_middleware(req: Request, next: Next) -> Response {
    let raw_path = req.uri().path();
    let raw_query = req.uri().query().unwrap_or("");
    if is_blocked_scanner_probe(raw_path, raw_query) {
        let mut resp = if raw_path.starts_with("/api/") {
            Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"code":"UNAUTHORIZED","message":"Unauthorized"}"#))
                .unwrap()
        } else {
            Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Body::empty())
                .unwrap()
        };
        attach_security_headers(&mut resp);
        return resp;
    }

    let mut resp = next.run(req).await;
    attach_security_headers(&mut resp);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scanner_probe_middleware_blocks_sensitive_and_double_encoded_paths() {
        for bad in [
            "/../etc/passwd",
            "/%252e%252e%252fconfig.yaml",
            "/.git/HEAD",
            "/.env",
            "/config.yaml",
            "/data/korafs.db",
            "/api/v1/fs/list?path=a%00b",
            "/api/v1/fs/list?path=../secret",
        ] {
            let (p, q) = bad.split_once('?').unwrap_or((bad, ""));
            assert!(is_blocked_scanner_probe(p, q), "expected block for {bad}");
        }
        assert!(!is_blocked_scanner_probe("/api/v1/fs/list", "mount=root&path=movies"));
        assert!(!is_blocked_scanner_probe("/d/tok123/package_tok123.mp4", "exp=0&sign=abc"));
        assert!(!is_blocked_scanner_probe("/api/v1/fs/list", "mount=root&path=my%20..%20file.txt"));
        assert!(is_blocked_scanner_probe("/Config.yaml", ""));
        assert!(is_blocked_scanner_probe("/Data/KoraFS.db", ""));
        assert!(is_blocked_scanner_probe("/Backup.SQL", ""));
    }

    #[test]
    fn csrf_blocks_cross_site_and_sibling_subdomain_mutations() {
        use axum::http::{HeaderMap, Method};
        let mut h = HeaderMap::new();
        h.insert("cookie", HeaderValue::from_static("korafs_token=abc"));
        h.insert("host", HeaderValue::from_static("drive.example.com"));
        h.insert("sec-fetch-site", HeaderValue::from_static("same-site"));
        assert!(is_csrf_blocked(&Method::POST, "/api/v1/fs/delete-batch", &h, None, &[]));

        let mut h_ok = HeaderMap::new();
        h_ok.insert("cookie", HeaderValue::from_static("korafs_token=abc"));
        h_ok.insert("host", HeaderValue::from_static("drive.example.com"));
        h_ok.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        h_ok.insert("origin", HeaderValue::from_static("https://drive.example.com"));
        assert!(!is_csrf_blocked(&Method::POST, "/api/v1/fs/delete-batch", &h_ok, None, &[]));

        let mut h_bearer = h.clone();
        h_bearer.insert("authorization", HeaderValue::from_static("Bearer tok"));
        assert!(!is_csrf_blocked(&Method::POST, "/api/v1/fs/delete-batch", &h_bearer, None, &[]));

        assert!(!origin_matches_host("http://drive.example.com", "drive.example.com", true));
        assert!(origin_matches_host("https://drive.example.com", "drive.example.com", true));
    }
}
