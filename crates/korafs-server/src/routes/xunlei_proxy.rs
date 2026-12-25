use axum::{
    body::Body,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::{context::CoreState, error::AppError};

pub(crate) async fn proxy_xunlei_ui_root(
    user: AuthUser,
    State(core): State<CoreState>,
    req: axum::extract::Request,
) -> Result<Response, AppError> {
    proxy_xunlei_ui_inner(user, core, String::new(), req).await
}

pub(crate) async fn proxy_xunlei_ui(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(rest): Path<String>,
    req: axum::extract::Request,
) -> Result<Response, AppError> {
    proxy_xunlei_ui_inner(user, core, rest, req).await
}

pub(crate) async fn proxy_xunlei_webman(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(rest): Path<String>,
    req: axum::extract::Request,
) -> Result<Response, AppError> {
    let full = format!("webman/{}", rest.trim_start_matches('/'));
    proxy_xunlei_ui_inner(user, core, full, req).await
}

/// 将本机回环迅雷 Web/登录界面通过管理员鉴权反代到设置弹窗，避免对外暴露迅雷端口
async fn proxy_xunlei_ui_inner(
    user: AuthUser,
    core: CoreState,
    rest: String,
    req: axum::extract::Request,
) -> Result<Response, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可访问迅雷登录窗口".into()));
    }
    let xl_cfg = core.live_config.read().await.downloaders.xunlei.clone();
    if !xl_cfg.enabled {
        return Err(AppError::BadRequest("迅雷尚未开启".into()));
    }
    let base = if xl_cfg.url.trim().is_empty() {
        "http://127.0.0.1:7070".to_string()
    } else {
        xl_cfg.url.trim().trim_end_matches('/').to_string()
    };
    // 严格限定仅反代本机回环迅雷服务，禁止被用作通用 SSRF 跳板（SEC-06）
    if !korafs_core::net::is_loopback_http_url(&base) {
        return Err(AppError::Forbidden("迅雷反代仅允许连接本机回环地址".into()));
    }
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let target_url = if rest.is_empty() {
        format!("{base}/{query}")
    } else {
        format!("{}/{}{}", base, rest.trim_start_matches('/'), query)
    };

    static XL_PROXY_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = XL_PROXY_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default()
    });

    let method = req.method().clone();
    let headers = req.headers().clone();
    let body_bytes = axum::body::to_bytes(req.into_body(), 10 * 1024 * 1024)
        .await
        .map_err(|e| AppError::BadRequest(e.to_string()))?;

    let mut out_req = client.request(
        reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::GET),
        &target_url,
    );
    if !xl_cfg.username.trim().is_empty() {
        out_req = out_req.basic_auth(xl_cfg.username.trim(), Some(xl_cfg.password.as_str()));
    }
    for (k, v) in headers.iter() {
        let name = k.as_str();
        if name == "cookie" {
            // 严禁将 KoraFS 管理员登录态 korafs_token 转发至上游迅雷服务（SEC-04）
            if let Ok(raw_cookie) = v.to_str() {
                let filtered: Vec<&str> = raw_cookie
                    .split(';')
                    .map(str::trim)
                    .filter(|pair| {
                        let cname = pair.split('=').next().unwrap_or("").trim();
                        !cname.is_empty() && !cname.eq_ignore_ascii_case("korafs_token")
                    })
                    .collect();
                if !filtered.is_empty() {
                    out_req = out_req.header("cookie", filtered.join("; "));
                }
            }
        } else if (matches!(
            name,
            "content-type" | "accept" | "accept-language" | "user-agent" | "pan-auth"
        ) || name.starts_with("x-"))
            && !name.eq_ignore_ascii_case("x-korafs-direct-tls")
            && let Ok(val) = v.to_str()
        {
            out_req = out_req.header(name, val);
        }
    }
    out_req = out_req
        .header("origin", &base)
        .header("referer", format!("{base}/"));
    if !body_bytes.is_empty() {
        out_req = out_req.body(body_bytes.to_vec());
    }

    let upstream = out_req
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("连接迅雷服务失败: {e}")))?;

    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::OK);
    let mut builder = Response::builder().status(status);
    for (k, v) in upstream.headers().iter() {
        let name = k.as_str();
        if matches!(name, "content-type" | "cache-control") {
            builder = builder.header(k.as_str(), v.as_bytes());
        } else if name == "set-cookie"
            && let Ok(sc) = v.to_str()
        {
            // 严禁上游通过 Set-Cookie 覆盖 KoraFS 登录态 korafs_token
            let cookie_name = sc.split('=').next().unwrap_or("").trim();
            if cookie_name.eq_ignore_ascii_case("korafs_token") {
                continue;
            }
            // 移除可能阻断同源 HTTP iframe 的 Secure / Domain 属性
            let cleaned: Vec<&str> = sc
                .split(';')
                .map(|part| part.trim())
                .filter(|part| {
                    let low = part.to_ascii_lowercase();
                    !low.starts_with("domain=") && low != "secure"
                })
                .collect();
            builder = builder.header("set-cookie", cleaned.join("; "));
        } else if name == "location"
            && let Ok(loc) = v.to_str()
        {
            let rewritten = if loc.starts_with("/webman/") {
                loc.to_string()
            } else if loc.starts_with('/') {
                format!("/api/v1/downloads/xunlei/ui{loc}")
            } else if let Some(stripped) = loc.strip_prefix(&base) {
                if stripped.starts_with("/webman/") {
                    stripped.to_string()
                } else {
                    format!("/api/v1/downloads/xunlei/ui{stripped}")
                }
            } else {
                loc.to_string()
            };
            let rewritten = if query.contains("korafs_qr=1") && !rewritten.contains("korafs_qr=1") {
                let (base_part, frag_part) = match rewritten.split_once('#') {
                    Some((b, f)) => (b, Some(f)),
                    None => (rewritten.as_str(), None),
                };
                let sep = if base_part.contains('?') { '&' } else { '?' };
                match frag_part {
                    Some(f) => format!("{base_part}{sep}korafs_qr=1#{f}"),
                    None => format!("{base_part}{sep}korafs_qr=1"),
                }
            } else {
                rewritten
            };
            builder = builder.header("location", rewritten);
        }
    }
    let is_html = upstream
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase().contains("text/html"))
        .unwrap_or(false);
    let qr_mode = query.contains("korafs_qr=1")
        || headers
            .get("referer")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.contains("korafs_qr=1"))
            .unwrap_or(false);
    const MAX_XUNLEI_PROXY_BYTES: usize = 32 * 1024 * 1024;
    if upstream.content_length().is_some_and(|n| n > MAX_XUNLEI_PROXY_BYTES as u64) {
        return Err(AppError::Internal("迅雷反代响应体积超出安全上限".into()));
    }
    use futures_util::StreamExt;
    let mut resp_bytes = Vec::new();
    let mut stream = upstream.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| AppError::Internal(e.to_string()))?;
        if resp_bytes.len().saturating_add(chunk.len()) > MAX_XUNLEI_PROXY_BYTES {
            return Err(AppError::Internal("迅雷反代响应体积超出安全上限".into()));
        }
        resp_bytes.extend_from_slice(&chunk);
    }
    if is_html && qr_mode {
        let mut html = String::from_utf8_lossy(&resp_bytes).into_owned();
        // 仅注入轻量登录成功探测桥（插入 <head> 早于迅雷主脚本执行），不遮挡迅雷原生二维码、协议勾选与刷新按钮
        let inject = r#"<script id="korafs-xl-qr-bridge">
(function(){
  if (window.__korafsXlBridge) return;
  window.__korafsXlBridge = true;
  var notified = false;
  function notifyLoggedIn() {
    if (notified) return;
    notified = true;
    try { window.parent.postMessage({ type: 'korafs-xunlei-logged-in' }, window.location.origin); } catch (_) {}
  }
  function checkPayload(u, d) {
    if (!d || typeof d !== 'object') return;
    if (u.indexOf('/auth/qrlogin/status') >= 0 && (d.status === 'complete' || d.state === 'complete' || d.status === 'CONFIRMED')) {
      notifyLoggedIn();
      return;
    }
    if (u.indexOf('/device/info/watch') >= 0 && d.user && (d.user.name || d.user.id)) {
      notifyLoggedIn();
      return;
    }
    if ((u.indexOf('/drive/v1/user') >= 0 || u.indexOf('/drive/v1/tasks') >= 0 || u.indexOf('/device/authlogin') >= 0)
        && (d.nickname || d.name || d.uid || d.user_id || (d.user && d.user.id) || Array.isArray(d.tasks))) {
      notifyLoggedIn();
    }
  }
  function isWatchedUrl(u) {
    return u.indexOf('/auth/qrlogin/status') >= 0
      || u.indexOf('/device/info/watch') >= 0
      || u.indexOf('/device/authlogin') >= 0
      || u.indexOf('/drive/v1/user') >= 0
      || u.indexOf('/drive/v1/tasks') >= 0;
  }
  var origFetch = window.fetch;
  if (typeof origFetch === 'function') {
    window.fetch = function() {
      var p = origFetch.apply(this, arguments);
      try {
        var u = String((arguments[0] && arguments[0].url) || arguments[0] || '');
        if (isWatchedUrl(u)) {
          p.then(function(res){
            if (res && res.ok) {
              res.clone().json().then(function(d){ checkPayload(u, d); }).catch(function(){});
            }
          }).catch(function(){});
        }
      } catch (_) {}
      return p;
    };
  }
  var origOpen = XMLHttpRequest.prototype.open;
  var origSend = XMLHttpRequest.prototype.send;
  if (origOpen && origSend) {
    XMLHttpRequest.prototype.open = function(m, url) {
      this.__korafsUrl = String(url || '');
      return origOpen.apply(this, arguments);
    };
    XMLHttpRequest.prototype.send = function() {
      var self = this;
      if (self.__korafsUrl && isWatchedUrl(self.__korafsUrl)) {
        self.addEventListener('load', function(){
          if (self.status >= 200 && self.status < 300) {
            try { checkPayload(self.__korafsUrl, JSON.parse(self.responseText || '{}')); } catch (_) {}
          }
        });
      }
      return origSend.apply(this, arguments);
    };
  }
})();
</script>"#;
        if let Some(pos) = html.find("<head>") {
            html.insert_str(pos + "<head>".len(), inject);
        } else if let Some(pos) = html.find("</head>") {
            html.insert_str(pos, inject);
        } else {
            html.insert_str(0, inject);
        }
        return builder
            .body(Body::from(html.into_bytes()))
            .map_err(|e| AppError::Internal(e.to_string()));
    }
    builder
        .body(Body::from(resp_bytes))
        .map_err(|e| AppError::Internal(e.to_string()))
}
