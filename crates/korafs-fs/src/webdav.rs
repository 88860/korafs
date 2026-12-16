use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode, Uri},
    response::Response,
    Router,
};
use base64::Engine;
use korafs_core::{
    config::{MountConfig, WebDavConfig},
    http_stream::serve_path_with_range,
    sandbox::MountTable,
};
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS};
use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::UNIX_EPOCH;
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
    instance: Mutex<Option<RunningInstance>>,
    status: RwLock<WebDavStatus>,
}

#[derive(Clone)]
struct DavHandlerState {
    mounts: Arc<MountTable>,
    username: String,
    password: String,
    readonly: bool,
}

impl Default for WebDavManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WebDavManager {
    pub fn new() -> Self {
        Self {
            instance: Mutex::new(None),
            status: RwLock::new(WebDavStatus::default()),
        }
    }

    pub async fn current_status(&self) -> WebDavStatus {
        self.status.read().await.clone()
    }

    pub async fn reload(&self, cfg: &WebDavConfig, fallback_root: PathBuf) -> WebDavStatus {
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
        if !root_path.is_dir() {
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
            nginx_internal_prefix: "/_internal/dav".into(),
            readonly: cfg.readonly,
        }]));

        let state = DavHandlerState {
            mounts,
            username: cfg.username.trim().to_string(),
            password: cfg.password.clone(),
            readonly: cfg.readonly,
        };

        let router = Router::new().fallback(handle_dav).with_state(state.clone());
        let cancel = CancellationToken::new();
        let cancel_child = cancel.clone();
        let port = cfg.port;

        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    cancel_child.cancelled().await;
                })
                .await;
        });

        *self.instance.lock().await = Some(RunningInstance { cancel, handle });

        // 实时执行本机 OPTIONS 探活校验
        let probe_ok = probe_webdav_options(port, &state.username, &state.password).await;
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
                if let Ok(n) = stream.read(&mut buf).await {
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
    let Some(b64) = raw.strip_prefix("Basic ").or_else(|| raw.strip_prefix("basic ")) else {
        return false;
    };
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
        return false;
    };
    let Ok(cred) = String::from_utf8(decoded) else {
        return false;
    };
    let Some((u, p)) = cred.split_once(':') else {
        return false;
    };
    fn ct_eq(a: &[u8], b: &[u8]) -> bool {
        a.len() == b.len() && a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
    ct_eq(u.as_bytes(), expected_user.as_bytes()) && ct_eq(p.as_bytes(), expected_pass.as_bytes())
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
    let stripped = uri_path.strip_prefix("/dav/").or_else(|| uri_path.strip_prefix("/dav")).unwrap_or(uri_path);
    percent_decode_str(stripped.trim_matches('/')).decode_utf8_lossy().into_owned()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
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

fn propfind_item_xml(href: &str, display_name: &str, is_dir: bool, size: u64, mtime: i64, mime: &str) -> String {
    let res_type = if is_dir { "<D:collection/>" } else { "" };
    let content_len = if is_dir { String::new() } else { format!("<D:getcontentlength>{size}</D:getcontentlength>") };
    let content_type = if is_dir {
        String::new()
    } else {
        format!("<D:getcontenttype>{}</D:getcontenttype>", xml_escape(mime))
    };
    format!(
        "<D:response><D:href>{}</D:href><D:propstat><D:prop><D:displayname>{}</D:displayname><D:resourcetype>{}</D:resourcetype>{}{}<D:getlastmodified>{}</D:getlastmodified></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        xml_escape(href),
        xml_escape(display_name),
        res_type,
        content_len,
        content_type,
        format_http_date(mtime)
    )
}

async fn handle_dav(State(st): State<DavHandlerState>, req: Request) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let headers = req.headers().clone();

    if !check_basic_auth(&headers, &st.username, &st.password) {
        return unauthorized_dav();
    }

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
    let prefix = if raw_path == "/dav" || raw_path.starts_with("/dav/") { "/dav" } else { "" };
    let rel = decode_dav_rel(raw_path);
    let Ok((_, full, clean_rel)) = st.mounts.resolve_for_user("dav", &rel, "", st.readonly, !st.readonly) else {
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
            let self_mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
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
            xml.push_str(&propfind_item_xml(
                &encode_href_path(prefix, &clean_rel, self_dir),
                &self_name,
                self_dir,
                meta.len(),
                self_mtime,
                &self_mime,
            ));

            if self_dir && depth != "0" && let Ok(mut rd) = tokio::fs::read_dir(&full).await {
                while let Ok(Some(ent)) = rd.next_entry().await {
                    let name = ent.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') {
                        continue;
                    }
                    let Ok(m) = tokio::fs::symlink_metadata(ent.path()).await else { continue };
                    if m.file_type().is_symlink() { continue; }
                    let child_rel = if clean_rel.is_empty() { name.clone() } else { format!("{clean_rel}/{name}") };
                    let child_mtime = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
                    let child_mime = if m.is_dir() {
                        String::new()
                    } else {
                        mime_guess::from_path(&name).first_or_octet_stream().to_string()
                    };
                    xml.push_str(&propfind_item_xml(
                        &encode_href_path(prefix, &child_rel, m.is_dir()),
                        &name,
                        m.is_dir(),
                        m.len(),
                        child_mtime,
                        &child_mime,
                    ));
                }
            }
            xml.push_str("</D:multistatus>");
            Response::builder()
                .status(StatusCode::MULTI_STATUS)
                .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
                .body(Body::from(xml))
                .unwrap()
        }
        "GET" | "HEAD" => {
            if full.is_dir() {
                return Response::builder().status(StatusCode::METHOD_NOT_ALLOWED).body(Body::empty()).unwrap();
            }
            match serve_path_with_range(&full, if m_str == "HEAD" { Method::HEAD } else { Method::GET }, &headers, false).await {
                Ok(resp) => resp,
                Err(_) => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
            }
        }
        "PUT" => {
            if st.readonly {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            let existed = full.exists();
            if let Some(parent) = full.parent()
                && tokio::fs::create_dir_all(parent).await.is_err()
            {
                return Response::builder().status(StatusCode::CONFLICT).body(Body::empty()).unwrap();
            }
            let tmp = full.with_file_name(format!(".korafs_tmp_dav_{}", uuid::Uuid::new_v4().simple()));
            let Ok(mut file) = tokio::fs::File::create(&tmp).await else {
                return Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR).body(Body::empty()).unwrap();
            };
            let mut stream = req.into_body().into_data_stream();
            use futures_util::StreamExt;
            while let Some(chunk_res) = stream.next().await {
                match chunk_res {
                    Ok(bytes) => {
                        if file.write_all(&bytes).await.is_err() {
                            let _ = tokio::fs::remove_file(&tmp).await;
                            return Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR).body(Body::empty()).unwrap();
                        }
                    }
                    Err(_) => {
                        let _ = tokio::fs::remove_file(&tmp).await;
                        return Response::builder().status(StatusCode::BAD_REQUEST).body(Body::empty()).unwrap();
                    }
                }
            }
            let _ = file.flush().await;
            drop(file);
            if tokio::fs::rename(&tmp, &full).await.is_err() {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR).body(Body::empty()).unwrap();
            }
            Response::builder()
                .status(if existed { StatusCode::NO_CONTENT } else { StatusCode::CREATED })
                .body(Body::empty())
                .unwrap()
        }
        "MKCOL" => {
            if st.readonly {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            if full.exists() {
                return Response::builder().status(StatusCode::METHOD_NOT_ALLOWED).body(Body::empty()).unwrap();
            }
            match tokio::fs::create_dir(&full).await {
                Ok(()) => Response::builder().status(StatusCode::CREATED).body(Body::empty()).unwrap(),
                Err(_) => Response::builder().status(StatusCode::CONFLICT).body(Body::empty()).unwrap(),
            }
        }
        "DELETE" => {
            if st.readonly || clean_rel.is_empty() {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            let Ok(meta) = tokio::fs::symlink_metadata(&full).await else {
                return Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap();
            };
            let res = if meta.is_dir() {
                tokio::fs::remove_dir_all(&full).await
            } else {
                tokio::fs::remove_file(&full).await
            };
            match res {
                Ok(()) => Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap(),
                Err(_) => Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR).body(Body::empty()).unwrap(),
            }
        }
        "MOVE" | "COPY" => {
            if st.readonly || clean_rel.is_empty() {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            if tokio::fs::symlink_metadata(&full).await.map(|m| m.file_type().is_symlink()).unwrap_or(true) {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            let Some(dest_hdr) = headers.get("Destination").and_then(|v| v.to_str().ok()) else {
                return Response::builder().status(StatusCode::BAD_REQUEST).body(Body::empty()).unwrap();
            };
            let dest_path = dest_hdr
                .parse::<Uri>()
                .ok()
                .map(|u| u.path().to_string())
                .unwrap_or_else(|| dest_hdr.to_string());
            let dest_rel = decode_dav_rel(&dest_path);
            let Ok((_, dst_full, clean_dst)) = st.mounts.resolve_for_user("dav", &dest_rel, "", false, !st.readonly) else {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            };
            if clean_dst.is_empty() || dst_full.starts_with(&full) {
                return Response::builder().status(StatusCode::FORBIDDEN).body(Body::empty()).unwrap();
            }
            if let Some(parent) = dst_full.parent()
                && !parent.is_dir()
            {
                return Response::builder().status(StatusCode::CONFLICT).body(Body::empty()).unwrap();
            }
            let overwrite = headers.get("Overwrite").and_then(|v| v.to_str().ok()).unwrap_or("T") != "F";
            let dst_existed = dst_full.exists();
            if dst_existed && !overwrite {
                return Response::builder().status(StatusCode::PRECONDITION_FAILED).body(Body::empty()).unwrap();
            }
            let ok = if m_str == "MOVE" {
                if dst_existed {
                    if dst_full.is_dir() { let _ = tokio::fs::remove_dir_all(&dst_full).await; }
                    else { let _ = tokio::fs::remove_file(&dst_full).await; }
                }
                tokio::fs::rename(&full, &dst_full).await.is_ok()
            } else {
                if dst_existed {
                    if dst_full.is_dir() { let _ = tokio::fs::remove_dir_all(&dst_full).await; }
                    else { let _ = tokio::fs::remove_file(&dst_full).await; }
                }
                if full.is_dir() {
                    let src_c = full.clone();
                    let dst_c = dst_full.clone();
                    tokio::task::spawn_blocking(move || copy_dir_recursive(&src_c, &dst_c))
                        .await
                        .map(|r| r.is_ok())
                        .unwrap_or(false)
                } else {
                    tokio::fs::copy(&full, &dst_full).await.is_ok()
                }
            };
            if ok {
                crate::ops::invalidate_dir_cache_for(&full);
                crate::ops::invalidate_dir_cache_for(&dst_full);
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
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>{}</D:href><D:propstat><D:prop/><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>",
                xml_escape(&encode_href_path(prefix, &clean_rel, full.is_dir()))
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

fn copy_dir_recursive(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if ft.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}
