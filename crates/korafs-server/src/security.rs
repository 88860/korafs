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
    // 两轮解码以拦截双重 URL 编码路径穿越 (%252e%252e%252f)
    let once = decode_percent_lossy(raw_path);
    let twice = decode_percent_lossy(&once).replace('\\', "/").to_lowercase();
    if twice.contains('\0') {
        return true;
    }
    let q_dec = decode_percent_lossy(&decode_percent_lossy(raw_query))
        .replace('\\', "/")
        .to_lowercase();

    for seg in twice.split('/') {
        if seg == ".."
            || seg == ".git"
            || seg == ".svn"
            || seg == ".hg"
            || seg == ".env"
            || seg.starts_with(".env.")
            || seg.starts_with(".korafs_")
            || seg == ".korafs-meta"
            || seg == ".htaccess"
            || seg == ".htpasswd"
            || seg == ".ds_store"
        {
            return true;
        }
    }

    // 逐参数按路径段精确比对 ".."，避免对包含 "..." 省略号的合法文件名（如 "Wait...txt"）产生 401 误杀
    if q_dec.contains('\0') || q_dec.contains(".korafs_") || q_dec.contains(".korafs-meta") {
        return true;
    }
    for kv in raw_query.split('&') {
        let raw_val = kv.split_once('=').map(|(_, v)| v).unwrap_or(kv);
        let v_dec = decode_percent_lossy(&decode_percent_lossy(raw_val))
            .replace('\\', "/")
            .to_lowercase();
        if v_dec.split('/').any(|seg| seg == "..") {
            return true;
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
    if BLOCKED_PREFIXES.iter().any(|p| twice.starts_with(p)) {
        return true;
    }

    if !twice.starts_with("/api/")
        && !twice.starts_with("/d/")
        && !twice.starts_with("/dl/")
        && (twice.ends_with(".sql")
            || twice.ends_with(".sqlite")
            || twice.ends_with(".db")
            || twice.ends_with(".bak")
            || twice.ends_with(".old")
            || twice.ends_with(".swp"))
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
    }
}
