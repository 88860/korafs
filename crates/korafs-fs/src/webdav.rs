use axum::{
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Router,
};
use base64::Engine;
use korafs_core::{
    config::{MountConfig, WebDavConfig},
    context::{check_disk_space, record_bounded_rate_limit},
    db::{purge_shares_for_canonical_path, purge_thumbs_for_path},
    http_stream::{file_version_info, serve_path_with_range},
    sandbox::MountTable,
};
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS};
use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, RwLock};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const DAV_URI_ENCODE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'[')
    .add(b']');

#[derive(Debug, Clone, Serialize, Default)]
pub struct WebDavStatus {
    pub enabled: bool,
    pub running: bool,
    pub port: u16,
    pub message: String,
}

struct RunningInstance {
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

pub struct WebDavManager {
    op_lock: Mutex<()>,
    instance: Mutex<Option<RunningInstance>>,
    status: RwLock<WebDavStatus>,
}

#[derive(Clone)]
struct DavHandlerState {
    mounts: Arc<MountTable>,
    db: sqlx::SqlitePool,
    thumbs_dir: PathBuf,
    username: String,
    password: String,
    readonly: bool,
    failed_auth: Arc<dashmap::DashMap<String, (u32, i64)>>,
}

impl Default for WebDavManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WebDavManager {
    pub fn new() -> Self {
        Self {
            op_lock: Mutex::new(()),
            instance: Mutex::new(None),
            status: RwLock::new(WebDavStatus::default()),
        }
    }

    pub async fn current_status(&self) -> WebDavStatus {
        self.status.read().await.clone()
    }

    pub async fn stop(&self) {
        let _op = self.op_lock.lock().await;
        if let Some(prev) = self.instance.lock().await.take() {
            prev.cancel.cancel();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), prev.handle).await;
        }
        let mut st = self.status.write().await;
        st.running = false;
        st.message = "已停止".into();
    }

    pub async fn reload(
        &self,
        cfg: &WebDavConfig,
        fallback_root: PathBuf,
        db: sqlx::SqlitePool,
        thumbs_dir: PathBuf,
    ) -> WebDavStatus {
        let _op = self.op_lock.lock().await;
        if let Some(prev) = self.instance.lock().await.take() {
            prev.cancel.cancel();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), prev.handle).await;
        }

        if !cfg.enabled {
            let st = WebDavStatus {
                enabled: false,
                running: false,
                port: cfg.port,
                message: "未启用".into(),
            };
            *self.status.write().await = st.clone();
            return st;
        }

        if cfg.username.trim().is_empty() || cfg.password.is_empty() {
            let st = WebDavStatus {
                enabled: true,
                running: false,
                port: cfg.port,
                message: "请设置 WebDAV 账号与密码".into(),
            };
            *self.status.write().await = st.clone();
            return st;
        }

        let root_path = if cfg.root_dir.trim().is_empty() {
            fallback_root
        } else {
            PathBuf::from(cfg.root_dir.trim())
        };
        let is_valid_root = tokio::fs::metadata(&root_path)
            .await
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if !is_valid_root {
            let st = WebDavStatus {
                enabled: true,
                running: false,
                port: cfg.port,
                message: "挂载目录不存在或不是文件夹".into(),
            };
            *self.status.write().await = st.clone();
            return st;
        }

        let std_listener = match bind_dual_stack(cfg.port) {
            Ok(l) => l,
            Err(e) => {
                let msg = if e.kind() == std::io::ErrorKind::AddrInUse {
                    format!("端口 {} 已被占用，请更换其他端口", cfg.port)
                } else {
                    format!("端口 {} 绑定失败", cfg.port)
                };
                let st = WebDavStatus {
                    enabled: true,
                    running: false,
                    port: cfg.port,
                    message: msg,
                };
                *self.status.write().await = st.clone();
                return st;
            }
        };

        let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) else {
            let st = WebDavStatus {
                enabled: true,
                running: false,
                port: cfg.port,
                message: "初始化异步监听器失败".into(),
            };
            *self.status.write().await = st.clone();
            return st;
        };

        let mounts = Arc::new(MountTable::from_config(&[MountConfig {
            name: "dav".into(),
            path: root_path,
            nginx_internal_prefix: String::new(),
            readonly: cfg.readonly,
        }]));

        let state = DavHandlerState {
            mounts,
            db,
            thumbs_dir,
            username: cfg.username.trim().to_string(),
            password: cfg.password.clone(),
            readonly: cfg.readonly,
            failed_auth: Arc::new(dashmap::DashMap::new()),
        };

        let router = Router::new().fallback(handle_dav).with_state(state.clone());
        let cancel = CancellationToken::new();
        let cancel_child = cancel.clone();
        let port = cfg.port;

        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                cancel_child.cancelled().await;
            })
            .await;
        });

        *self.instance.lock().await = Some(RunningInstance { cancel, handle });

        // 实时执行本机 OPTIONS 探活校验；失败时立即停止刚拉起的实例避免僵尸监听
        let probe_ok = probe_webdav_options(port, &state.username, &state.password).await;
        if !probe_ok
            && let Some(prev) = self.instance.lock().await.take()
        {
            prev.cancel.cancel();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), prev.handle).await;
        }
        let st = WebDavStatus {
            enabled: true,
            running: probe_ok,
            port,
            message: if probe_ok {
                "运行中".into()
            } else {
                "服务已绑定但 OPTIONS 探活未响应".into()
            },
        };
        *self.status.write().await = st.clone();
        st
    }
}

fn bind_dual_stack(port: u16) -> std::io::Result<std::net::TcpListener> {
    if let Ok(sock) = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP)) {
        let _ = sock.set_only_v6(false);
        let _ = sock.set_reuse_address(true);
        let addr = SocketAddr::from((Ipv6Addr::UNSPECIFIED, port));
        if sock.bind(&addr.into()).is_ok() && sock.listen(1024).is_ok() {
            let l: std::net::TcpListener = sock.into();
            l.set_nonblocking(true)?;
            return Ok(l);
        }
    }
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    let _ = sock.set_reuse_address(true);
    let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
    sock.bind(&addr.into())?;
    sock.listen(1024)?;
    let l: std::net::TcpListener = sock.into();
    l.set_nonblocking(true)?;
    Ok(l)
}

async fn probe_webdav_options(port: u16, user: &str, pass: &str) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
    for _ in 0..5 {
        if let Ok(mut stream) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
            let req = format!(
                "OPTIONS / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Basic {auth}\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).await.is_ok() {
                let mut buf = [0u8; 512];
                if let Ok(Ok(n)) = tokio::time::timeout(
                    std::time::Duration::from_millis(500),
                    stream.read(&mut buf),
                )
                .await
                {
                    let head = String::from_utf8_lossy(&buf[..n]);
                    if head.contains("200") && head.to_ascii_lowercase().contains("dav:") {
                        return true;
                    }
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

fn check_basic_auth(headers: &HeaderMap, expected_user: &str, expected_pass: &str) -> bool {
    let Some(raw) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some((scheme, rest)) = raw.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("basic") {
        return false;
    }
    let b64 = rest;
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
        return false;
    };
    let Ok(cred) = String::from_utf8(decoded) else {
        return false;
    };
    let Some((u, p)) = cred.split_once(':') else {
        return false;
    };
    korafs_auth::password::ct_eq_bytes(u.as_bytes(), expected_user.as_bytes())
        && korafs_auth::password::ct_eq_bytes(p.as_bytes(), expected_pass.as_bytes())
}

fn unauthorized_dav() -> Response {
    Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .header(header::WWW_AUTHENTICATE, "Basic realm=\"KoraFS WebDAV\", charset=\"UTF-8\"")
        .header("X-Content-Type-Options", "nosniff")
        .body(Body::empty())
        .unwrap()
}

fn decode_dav_rel(uri_path: &str) -> String {
    percent_decode_str(uri_path.trim_matches('/')).decode_utf8_lossy().into_owned()
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            '\u{00}'..='\u{1F}' | '\u{FFFE}' | '\u{FFFF}' => {}
            _ => out.push(c),
        }
    }
    out
}

fn encode_href_path(prefix: &str, rel: &str, is_dir: bool) -> String {
    let base = prefix.trim_end_matches('/');
    if rel.is_empty() {
        return format!("{base}/");
    }
    let segs: Vec<String> = rel
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| utf8_percent_encode(s, DAV_URI_ENCODE).to_string())
        .collect();
    if is_dir {
        format!("{}/{}/", base, segs.join("/"))
    } else {
        format!("{}/{}", base, segs.join("/"))
    }
}

fn format_http_date(sec: i64) -> String {
    chrono::DateTime::from_timestamp(sec, 0)
        .unwrap_or_else(chrono::Utc::now)
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

fn propfind_item_xml(href: &str, display_name: &str, is_dir: bool, size: u64, mtime: i64, etag: &str, mime: &str) -> String {
    let res_type = if is_dir { "<D:collection/>" } else { "" };
    let content_len = if is_dir { String::new() } else { format!("<D:getcontentlength>{size}</D:getcontentlength>") };
    let content_type = if is_dir {
        String::new()
    } else {
        format!("<D:getcontenttype>{}</D:getcontenttype>", xml_escape(mime))
    };
    format!(
        "<D:response><D:href>{}</D:href><D:propstat><D:prop><D:displayname>{}</D:displayname><D:resourcetype>{}</D:resourcetype>{}{}<D:getetag>\"{}\"</D:getetag><D:getlastmodified>{}</D:getlastmodified></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        xml_escape(href),
        xml_escape(display_name),
        res_type,
        content_len,
        content_type,
        xml_escape(etag),
        format_http_date(mtime)
    )
}

struct DavTempGuard(Option<PathBuf>);
impl Drop for DavTempGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

async fn handle_dav(
    State(st): State<DavHandlerState>,
    req: Request,
) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let headers = req.headers().clone();
    let client_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip().to_string())
        .unwrap_or_else(|| "local".into());
    let now = chrono::Utc::now().timestamp();
    if let Some(entry) = st.failed_auth.get(&client_ip)
        && entry.0 >= 10
        && now.saturating_sub(entry.1) < 60
    {
        return Response::builder()
            .status(StatusCode::TOO_MANY_REQUESTS)
            .header(header::RETRY_AFTER, "60")
            .header("X-Content-Type-Options", "nosniff")
            .body(Body::empty())
            .unwrap();
    }

    if !check_basic_auth(&headers, &st.username, &st.password) {
        let _ = record_bounded_rate_limit(&st.failed_auth, &client_ip, now, 60, 4096);
        return unauthorized_dav();
    }
    st.failed_auth.remove(&client_ip);

    let m_str = method.as_str();
    if m_str == "OPTIONS" {
        return Response::builder()
            .status(StatusCode::OK)
            .header("DAV", "1, 2")
            .header("MS-Author-Via", "DAV")
            .header(
                header::ALLOW,
                "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, COPY, MOVE, PROPFIND, PROPPATCH, LOCK, UNLOCK",
            )
            .header(header::CONTENT_LENGTH, 0)
            .body(Body::empty())
            .unwrap();
    }

    let raw_path = uri.path();
    let prefix = "";
    let rel = decode_dav_rel(raw_path);
    let resolve_res = if matches!(m_str, "PUT" | "MKCOL" | "DELETE" | "MOVE" | "COPY") {
        st.mounts
            .resolve_logical_leaf_for_user("dav", &rel, "", st.readonly, !st.readonly)
            .map(|(m, _, logical, clean)| (m, logical, clean))
    } else {
        st.mounts
            .resolve_for_user("dav", &rel, "", st.readonly, !st.readonly)
    };
    let Ok((_, full, clean_rel)) = resolve_res else {
        return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
    };

    match m_str {
        "PROPFIND" => {
            let Ok(meta) = tokio::fs::metadata(&full).await else {
                return Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap();
            };
            let depth = headers
                .get("Depth")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("1")
                .trim();

            let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">");
            let self_dir = meta.is_dir();
            let self_name = if clean_rel.is_empty() {
                "root".to_string()
            } else {
                full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            };
            let self_mime = if self_dir {
                String::new()
            } else {
                mime_guess::from_path(&self_name).first_or_octet_stream().to_string()
            };
            let (self_etag, self_mtime, self_size) = file_version_info(&meta);
            xml.push_str(&propfind_item_xml(
                &encode_href_path(prefix, &clean_rel, self_dir),
                &self_name,
                self_dir,
                self_size,
                self_mtime,
                &self_etag,
                &self_mime,
            ));

            if self_dir && depth != "0" {
                let full_c = full.clone();
                let clean_rel_c = clean_rel.clone();
                let readonly = st.readonly;
                let children_xml = tokio::task::spawn_blocking(move || {
                    let mut out = String::new();
                    let Ok(rd) = std::fs::read_dir(&full_c) else {
                        return out;
                    };
                    for ent in rd.flatten() {
                        let name = ent.file_name().to_string_lossy().into_owned();
                        if korafs_core::sandbox::is_forbidden_segment(&name) || (readonly && name.starts_with('.')) {
                            continue;
                        }
                        let Ok(m) = std::fs::symlink_metadata(ent.path()) else { continue };
                        if m.file_type().is_symlink() { continue; }
                        let is_dir = m.is_dir();
                        let child_rel = if clean_rel_c.is_empty() { name.clone() } else { format!("{clean_rel_c}/{name}") };
                        let (child_etag, child_mtime, child_size) = file_version_info(&m);
                        let child_mime = if is_dir {
                            String::new()
                        } else {
                            mime_guess::from_path(&name).first_or_octet_stream().essence_str().to_string()
                        };
                        out.push_str(&propfind_item_xml(
                            &encode_href_path("", &child_rel, is_dir),
                            &name,
                            is_dir,
                            child_size,
                            child_mtime,
                            &child_etag,
                            &child_mime,
                        ));
                    }
                    out
                })
                .await
                .unwrap_or_default();
                xml.push_str(&children_xml);
            }
            xml.push_str("</D:multistatus>");
            Response::builder()
                .status(StatusCode::MULTI_STATUS)
                .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
                .body(Body::from(xml))
                .unwrap()
        }
        "GET" | "HEAD" => {
            if tokio::fs::metadata(&full).await.map(|m| m.is_dir()).unwrap_or(false) {
                return Response::builder().status(StatusCode::METHOD_NOT_ALLOWED).body(Body::empty()).unwrap();
            }
            match serve_path_with_range(&full, if m_str == "HEAD" { Method::HEAD } else { Method::GET }, &headers, false).await {
                Ok(resp) => resp,
                Err(e) => e.into_response(),
            }
        }
        "PUT" => {
            if st.readonly {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            if clean_rel.is_empty() {
                return Response::builder().status(StatusCode::METHOD_NOT_ALLOWED).body(Body::empty()).unwrap();
            }
            let existing_meta = tokio::fs::symlink_metadata(&full).await.ok();
            if existing_meta.as_ref().is_some_and(|m| m.is_dir()) {
                return Response::builder().status(StatusCode::METHOD_NOT_ALLOWED).body(Body::empty()).unwrap();
            }
            if existing_meta.as_ref().is_some_and(|m| m.file_type().is_symlink()) {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            let existed = existing_meta.is_some();
            let Some(parent) = full.parent() else {
                return Response::builder().status(StatusCode::CONFLICT).body(Body::empty()).unwrap();
            };
            if !tokio::fs::metadata(parent).await.map(|m| m.is_dir()).unwrap_or(false) {
                return Response::builder().status(StatusCode::CONFLICT).body(Body::empty()).unwrap();
            }
            let parent_c = parent.to_path_buf();
            let avail_bytes = tokio::task::spawn_blocking(move || check_disk_space(&parent_c))
                .await
                .ok()
                .flatten()
                .map(|(_, _, avail)| avail)
                .unwrap_or(u64::MAX);
            const RESERVE_BYTES: u64 = 64 * 1024 * 1024;
            let max_put = avail_bytes.saturating_sub(RESERVE_BYTES);
            if headers
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .is_some_and(|len| len > max_put)
            {
                return Response::builder().status(StatusCode::INSUFFICIENT_STORAGE).body(Body::empty()).unwrap();
            }
            let tmp = full.with_file_name(format!(".korafs_tmp_dav_{}", uuid::Uuid::new_v4().simple()));
            let mut guard = DavTempGuard(Some(tmp.clone()));
            let Ok(raw_file) = tokio::fs::File::create(&tmp).await else {
                return Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR).body(Body::empty()).unwrap();
            };
            let mut file = tokio::io::BufWriter::with_capacity(256 * 1024, raw_file);
            let mut stream = req.into_body().into_data_stream();
            let mut written: u64 = 0;
            use futures_util::StreamExt;
            while let Some(chunk_res) = stream.next().await {
                match chunk_res {
                    Ok(bytes) => {
                        written = written.saturating_add(bytes.len() as u64);
                        if written > max_put {
                            return Response::builder().status(StatusCode::INSUFFICIENT_STORAGE).body(Body::empty()).unwrap();
                        }
                        if let Err(e) = file.write_all(&bytes).await {
                            let status = if e.raw_os_error() == Some(28) {
                                StatusCode::INSUFFICIENT_STORAGE
                            } else {
                                StatusCode::INTERNAL_SERVER_ERROR
                            };
                            return Response::builder().status(status).body(Body::empty()).unwrap();
                        }
                    }
                    Err(_) => {
                        return Response::builder().status(StatusCode::BAD_REQUEST).body(Body::empty()).unwrap();
                    }
                }
            }
            if let Err(e) = file.flush().await {
                let status = if e.raw_os_error() == Some(28) {
                    StatusCode::INSUFFICIENT_STORAGE
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                };
                return Response::builder().status(status).body(Body::empty()).unwrap();
            }
            drop(file);
            if tokio::fs::rename(&tmp, &full).await.is_err() {
                return Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR).body(Body::empty()).unwrap();
            }
            guard.0 = None;
            crate::ops::invalidate_dir_cache_for(&full);
            purge_shares_for_canonical_path(&st.db, &st.mounts, &full).await;
            purge_thumbs_for_path(&st.db, &st.thumbs_dir, &full).await;
            Response::builder()
                .status(if existed { StatusCode::NO_CONTENT } else { StatusCode::CREATED })
                .body(Body::empty())
                .unwrap()
        }
        "MKCOL" => {
            if st.readonly {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            let has_body_hdr = headers
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .is_some_and(|n| n > 0)
                || headers.contains_key(header::TRANSFER_ENCODING);
            if has_body_hdr {
                return Response::builder().status(StatusCode::UNSUPPORTED_MEDIA_TYPE).body(Body::empty()).unwrap();
            }
            if let Ok(bytes) = axum::body::to_bytes(req.into_body(), 1024).await
                && !bytes.is_empty()
            {
                return Response::builder().status(StatusCode::UNSUPPORTED_MEDIA_TYPE).body(Body::empty()).unwrap();
            }
            if tokio::fs::symlink_metadata(&full).await.is_ok() {
                return Response::builder().status(StatusCode::METHOD_NOT_ALLOWED).body(Body::empty()).unwrap();
            }
            match tokio::fs::create_dir(&full).await {
                Ok(()) => {
                    crate::ops::invalidate_dir_cache_for(&full);
                    Response::builder().status(StatusCode::CREATED).body(Body::empty()).unwrap()
                }
                Err(_) => Response::builder().status(StatusCode::CONFLICT).body(Body::empty()).unwrap(),
            }
        }
        "DELETE" => {
            if st.readonly || clean_rel.is_empty() {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            if tokio::fs::symlink_metadata(&full).await.is_err() {
                return Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap();
            }
            match crate::ops::remove_any(&full).await {
                Ok(()) => {
                    crate::ops::invalidate_dir_cache_for(&full);
                    purge_shares_for_canonical_path(&st.db, &st.mounts, &full).await;
                    purge_thumbs_for_path(&st.db, &st.thumbs_dir, &full).await;
                    Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap()
                }
                Err(_) => Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR).body(Body::empty()).unwrap(),
            }
        }
        "MOVE" | "COPY" => {
            if st.readonly || clean_rel.is_empty() {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            let Ok(src_meta) = tokio::fs::symlink_metadata(&full).await else {
                return Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap();
            };
            if src_meta.file_type().is_symlink() {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            let Some(dest_hdr) = headers.get("Destination").and_then(|v| v.to_str().ok()) else {
                return Response::builder().status(StatusCode::BAD_REQUEST).body(Body::empty()).unwrap();
            };
            let dest_path = dest_hdr
                .parse::<Uri>()
                .ok()
                .map(|u| u.path().to_string())
                .unwrap_or_else(|| {
                    let raw = if let Some((_, after_scheme)) = dest_hdr.split_once("://") {
                        after_scheme
                            .find('/')
                            .map(|idx| &after_scheme[idx..])
                            .unwrap_or("/")
                    } else {
                        dest_hdr
                    };
                    raw.split(['?', '#']).next().unwrap_or("/").to_string()
                });
            let dest_rel = decode_dav_rel(&dest_path);
            let Ok((_, _, dst_full, clean_dst)) = st.mounts.resolve_logical_leaf_for_user("dav", &dest_rel, "", false, !st.readonly) else {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            };
            if clean_dst.is_empty() || dst_full.starts_with(&full) {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            if let Some(parent) = dst_full.parent()
                && !tokio::fs::metadata(parent).await.map(|m| m.is_dir()).unwrap_or(false)
            {
                return Response::builder().status(StatusCode::CONFLICT).body(Body::empty()).unwrap();
            }
            let overwrite = !headers
                .get("Overwrite")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("F"));
            let dst_meta = tokio::fs::symlink_metadata(&dst_full).await.ok();
            let dst_existed = dst_meta.is_some();
            if dst_existed && !overwrite {
                return Response::builder().status(StatusCode::PRECONDITION_FAILED).body(Body::empty()).unwrap();
            }
            if dst_meta.is_some_and(|m| m.file_type().is_symlink()) {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            let depth_zero = headers
                .get("Depth")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim() == "0");
            let ok = if m_str == "MOVE" {
                match crate::ops::replace_path_safely(&full, &dst_full).await {
                    Ok(()) => true,
                    Err(e) if crate::ops::is_cross_device_err(&e) => {
                        let stage = dst_full.with_file_name(format!(".korafs_tmp_dav_mv_{}", uuid::Uuid::new_v4().simple()));
                        let copied = if src_meta.is_dir() {
                            let s = full.clone();
                            let t = stage.clone();
                            let ah = !st.readonly;
                            tokio::task::spawn_blocking(move || copy_dir_iterative(&s, &t, ah))
                                .await
                                .is_ok_and(|r| r.is_ok())
                        } else {
                            tokio::fs::copy(&full, &stage).await.is_ok()
                        };
                        if copied && crate::ops::replace_path_safely(&stage, &dst_full).await.is_ok() {
                            crate::ops::remove_any(&full).await.is_ok()
                        } else {
                            let _ = crate::ops::remove_any(&stage).await;
                            false
                        }
                    }
                    Err(_) => false,
                }
            } else if src_meta.is_dir() && depth_zero {
                let stage = dst_full.with_file_name(format!(".korafs_tmp_dav_copy_{}", uuid::Uuid::new_v4().simple()));
                if tokio::fs::create_dir(&stage).await.is_ok() {
                    if crate::ops::replace_path_safely(&stage, &dst_full).await.is_ok() {
                        true
                    } else {
                        let _ = crate::ops::remove_any(&stage).await;
                        false
                    }
                } else {
                    false
                }
            } else {
                let stage = dst_full.with_file_name(format!(".korafs_tmp_dav_copy_{}", uuid::Uuid::new_v4().simple()));
                let copied = if src_meta.is_dir() {
                    let src_c = full.clone();
                    let stage_c = stage.clone();
                    let allow_hidden = !st.readonly;
                    tokio::task::spawn_blocking(move || copy_dir_iterative(&src_c, &stage_c, allow_hidden))
                        .await
                        .is_ok_and(|r| r.is_ok())
                } else {
                    tokio::fs::copy(&full, &stage).await.is_ok()
                };
                if copied && crate::ops::replace_path_safely(&stage, &dst_full).await.is_ok() {
                    true
                } else {
                    let _ = crate::ops::remove_any(&stage).await;
                    false
                }
            };
            if ok {
                crate::ops::invalidate_dir_cache_for(&full);
                crate::ops::invalidate_dir_cache_for(&dst_full);
                if m_str == "MOVE" {
                    purge_shares_for_canonical_path(&st.db, &st.mounts, &full).await;
                    purge_thumbs_for_path(&st.db, &st.thumbs_dir, &full).await;
                }
                if m_str == "MOVE" || dst_existed {
                    purge_shares_for_canonical_path(&st.db, &st.mounts, &dst_full).await;
                    purge_thumbs_for_path(&st.db, &st.thumbs_dir, &dst_full).await;
                }
                Response::builder()
                    .status(if dst_existed { StatusCode::NO_CONTENT } else { StatusCode::CREATED })
                    .body(Body::empty())
                    .unwrap()
            } else {
                Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR).body(Body::empty()).unwrap()
            }
        }
        "LOCK" => {
            if st.readonly {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            if !clean_rel.is_empty()
                && let Some(parent) = full.parent()
                && !tokio::fs::metadata(parent).await.is_ok_and(|m| m.is_dir())
            {
                return Response::builder().status(StatusCode::CONFLICT).body(Body::empty()).unwrap();
            }
            let tok = format!("opaquelocktoken:{}", uuid::Uuid::new_v4());
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>Infinity</D:depth><D:timeout>Second-3600</D:timeout><D:locktoken><D:href>{tok}</D:href></D:locktoken></D:activelock></D:lockdiscovery></D:prop>"
            );
            Response::builder()
                .status(StatusCode::OK)
                .header("Lock-Token", format!("<{tok}>"))
                .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
                .body(Body::from(xml))
                .unwrap()
        }
        "UNLOCK" => {
            if st.readonly {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap()
        }
        "PROPPATCH" => {
            if st.readonly {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            let Ok(meta) = tokio::fs::metadata(&full).await else {
                return Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap();
            };
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>{}</D:href><D:propstat><D:prop/><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>",
                xml_escape(&encode_href_path(prefix, &clean_rel, meta.is_dir()))
            );
            Response::builder()
                .status(StatusCode::MULTI_STATUS)
                .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
                .body(Body::from(xml))
                .unwrap()
        }
        _ => Response::builder().status(StatusCode::METHOD_NOT_ALLOWED).body(Body::empty()).unwrap(),
    }
}

fn copy_dir_iterative(
    src: &std::path::Path,
    dst: &std::path::Path,
    allow_hidden: bool,
) -> std::io::Result<()> {
    const MAX_DEPTH: usize = 64;
    const MAX_ENTRIES: usize = 50_000;
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    while let Some((cur_src, cur_dst, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "directory depth limit exceeded",
            ));
        }
        std::fs::create_dir_all(&cur_dst)?;
        for entry in std::fs::read_dir(&cur_src)? {
            visited += 1;
            if visited > MAX_ENTRIES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "directory entry limit exceeded",
                ));
            }
            let entry = entry?;
            let fname = entry.file_name().to_string_lossy().into_owned();
            if korafs_core::sandbox::is_forbidden_segment(&fname)
                || (!allow_hidden && fname.starts_with('.'))
            {
                continue;
            }
            let ft = entry.file_type()?;
            if ft.is_symlink() {
                continue;
            }
            let target = cur_dst.join(entry.file_name());
            if ft.is_dir() {
                stack.push((entry.path(), target, depth + 1));
            } else if ft.is_file() {
                std::fs::copy(entry.path(), target)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::decode_dav_rel;

    #[test]
    fn decode_dav_rel_preserves_dav_folder_name() {
        assert_eq!(decode_dav_rel("/"), "");
        assert_eq!(decode_dav_rel("/dav"), "dav");
        assert_eq!(decode_dav_rel("/dav/a/b%20c.txt"), "dav/a/b c.txt");
        assert_eq!(decode_dav_rel("/david/file.txt"), "david/file.txt");
    }
}
