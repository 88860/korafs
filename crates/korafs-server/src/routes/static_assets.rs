use axum::{
    extract::State,
    http::{header, Method, StatusCode, Uri},
    response::Response,
};
use korafs_core::context::CoreState;
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
struct Assets;

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(crate) async fn serve_spa(
    method: Method,
    headers: axum::http::HeaderMap,
    State(core): State<CoreState>,
    uri: Uri,
) -> Response {
    if !matches!(method, Method::GET | Method::HEAD) {
        return Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "GET, HEAD")
            .body(axum::body::Body::empty())
            .unwrap();
    }
    let raw = uri.path();
    // 严禁任何静态目录列举（autoindex off）
    let path = raw.trim_start_matches('/');
    if path.contains("..") || path.contains('\\') {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(axum::body::Body::empty())
            .unwrap();
    }
    let target = if path.is_empty() || raw.ends_with('/') {
        "index.html"
    } else {
        path
    };
    let direct_asset = if target == "index.html" { None } else { Assets::get(target) };
    let is_html = direct_asset.is_none();

    match direct_asset.or_else(|| Assets::get("index.html")) {
        Some(content) => {
            if is_html {
                let ui = core.live_config.read().await.ui.clone();
                let mut html = String::from_utf8_lossy(&content.data).into_owned();
                let title = escape_html(if ui.site_title.trim().is_empty() {
                    "KoraFS"
                } else {
                    &ui.site_title
                });
                html = html.replace("<title>KoraFS</title>", &format!("<title>{title}</title>"));

                let mut head_extra = String::new();
                if !ui.site_icon_url.trim().is_empty() {
                    let icon_href = escape_html(ui.site_icon_url.trim());
                    head_extra.push_str(&format!(
                        "<link id=\"korafs-favicon\" rel=\"icon\" href=\"{icon_href}\" /><link id=\"korafs-touch-icon\" rel=\"apple-touch-icon\" href=\"{icon_href}\" />"
                    ));
                }

                let mut vars = String::new();
                if !ui.accent_color.trim().is_empty() {
                    vars.push_str(&format!("--accent:{};", escape_html(ui.accent_color.trim())));
                }
                if !ui.bg_color.trim().is_empty() {
                    vars.push_str(&format!("--bg-page:{};", escape_html(ui.bg_color.trim())));
                }
                if !ui.surface_color.trim().is_empty() {
                    vars.push_str(&format!(
                        "--surface-card:{};",
                        escape_html(ui.surface_color.trim())
                    ));
                }
                if !vars.is_empty() {
                    head_extra.push_str(&format!(
                        "<style id=\"korafs-ssr-theme\">:root{{{vars}}}</style>"
                    ));
                }
                if !head_extra.is_empty() {
                    head_extra.push_str("</head>");
                    html = html.replace("</head>", &head_extra);
                }

                let content_len = html.len();
                let body = if method == Method::HEAD {
                    axum::body::Body::empty()
                } else {
                    axum::body::Body::from(html)
                };
                return Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .header(header::CONTENT_LENGTH, content_len)
                    .header(header::CACHE_CONTROL, "no-store, no-cache, must-revalidate")
                    .header(header::PRAGMA, "no-cache")
                    .header(header::EXPIRES, "0")
                    .body(body)
                    .unwrap();
            }
            let mime = if target.ends_with(".mjs") || target.ends_with(".js") {
                "text/javascript; charset=utf-8".to_string()
            } else {
                mime_guess::from_path(target).first_or_octet_stream().to_string()
            };
            let cache_ctrl = if target.starts_with("assets/") {
                "public, max-age=31536000, immutable"
            } else {
                "public, max-age=3600"
            };
            let hash = content.metadata.sha256_hash();
            let etag = format!("\"{}\"", hex::encode(&hash[..8]));
            if headers
                .get(header::IF_NONE_MATCH)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|inm| inm == etag || inm == "*")
            {
                return Response::builder()
                    .status(StatusCode::NOT_MODIFIED)
                    .header(header::ETAG, &etag)
                    .header(header::CACHE_CONTROL, cache_ctrl)
                    .body(axum::body::Body::empty())
                    .unwrap();
            }
            let content_len = content.data.len();
            let body = if method == Method::HEAD {
                axum::body::Body::empty()
            } else {
                axum::body::Body::from(content.data)
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .header(header::CONTENT_LENGTH, content_len)
                .header(header::ETAG, etag)
                .header(header::CACHE_CONTROL, cache_ctrl)
                .body(body)
                .unwrap()
        }
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(axum::body::Body::empty())
            .unwrap(),
    }
}
