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

pub(crate) async fn serve_spa(method: Method, State(core): State<CoreState>, uri: Uri) -> Response {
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
    let is_html = target == "index.html" || Assets::get(target).is_none();

    match Assets::get(target).or_else(|| Assets::get("index.html")) {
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

                return Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .header(header::CACHE_CONTROL, "no-store, no-cache, must-revalidate")
                    .header(header::PRAGMA, "no-cache")
                    .header(header::EXPIRES, "0")
                    .body(axum::body::Body::from(html))
                    .unwrap();
            }
            let mime = mime_guess::from_path(target).first_or_octet_stream();
            let cache_ctrl = if target.starts_with("assets/") {
                "public, max-age=31536000, immutable"
            } else {
                "public, max-age=3600"
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime.as_ref())
                .header(header::CACHE_CONTROL, cache_ctrl)
                .body(axum::body::Body::from(content.data))
                .unwrap()
        }
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(axum::body::Body::empty())
            .unwrap(),
    }
}
