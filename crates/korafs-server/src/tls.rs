use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoConnBuilder;
use korafs_core::config::TlsConfig;
use korafs_core::error::AppError;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert, ServerSessionMemoryCache};
use rustls::sign::CertifiedKey;
use serde::Serialize;
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, RwLock};
use tokio::net::TcpListener;
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tower::Service;
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::*;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CertInfo {
    pub subject_cn: String,
    pub sans: Vec<String>,
    pub issuer: String,
    pub not_before: String,
    pub not_after: String,
    pub days_remaining: i64,
    pub expired: bool,
    pub is_self_signed: bool,
    pub fingerprint_sha256: String,
}

#[derive(Debug, Default)]
struct DynamicCertResolver {
    current: RwLock<Option<Arc<CertifiedKey>>>,
}

impl DynamicCertResolver {
    fn set(&self, key: Option<Arc<CertifiedKey>>) {
        if let Ok(mut guard) = self.current.write() {
            *guard = key;
        }
    }
}

impl ResolvesServerCert for DynamicCertResolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.current.read().ok().and_then(|g| g.clone())
    }
}

struct RunningTls {
    port: u16,
    listen_host: String,
    handle: JoinHandle<()>,
}

pub(crate) struct TlsManager {
    resolver: Arc<DynamicCertResolver>,
    running: Mutex<Option<RunningTls>>,
    router: RwLock<Option<Router>>,
    last_error: RwLock<Option<String>>,
    redirect_http_active: AtomicBool,
    active_https_port: AtomicU16,
}

impl TlsManager {
    pub(crate) fn new() -> Self {
        ensure_crypto_provider();
        Self {
            resolver: Arc::new(DynamicCertResolver::default()),
            running: Mutex::new(None),
            router: RwLock::new(None),
            last_error: RwLock::new(None),
            redirect_http_active: AtomicBool::new(false),
            active_https_port: AtomicU16::new(8443),
        }
    }

    /// 无锁读取当前是否需要把明文 HTTP 请求 307 跳转至原生 HTTPS 及目标端口。
    pub(crate) fn redirect_target_port(&self) -> Option<u16> {
        if self.redirect_http_active.load(Ordering::Relaxed) {
            Some(self.active_https_port.load(Ordering::Relaxed))
        } else {
            None
        }
    }

    pub(crate) fn set_router(&self, router: Router) {
        if let Ok(mut g) = self.router.write() {
            *g = Some(router);
        }
    }

    pub(crate) async fn status_snapshot(&self) -> (bool, Option<u16>, Option<String>) {
        let running = self.running.lock().await;
        let (active, port) = match running.as_ref() {
            Some(r) if !r.handle.is_finished() => (true, Some(r.port)),
            _ => (false, None),
        };
        let err = self.last_error.read().ok().and_then(|g| g.clone());
        (active, port, err)
    }

    pub(crate) async fn stop(&self) {
        let mut running = self.running.lock().await;
        if let Some(r) = running.take() {
            r.handle.abort();
            let _ = r.handle.await;
        }
        self.redirect_http_active.store(false, Ordering::Relaxed);
        self.resolver.set(None);
        if let Ok(mut e) = self.last_error.write() {
            *e = None;
        }
    }

    /// 按最新 TlsConfig 热加载或启停 HTTPS 监听（无需重启进程）
    pub(crate) async fn apply_config(
        &self,
        config_dir: &Path,
        listen_addr: &str,
        tls: &TlsConfig,
    ) -> Result<Option<CertInfo>, AppError> {
        if !tls.enabled {
            self.stop().await;
            return Ok(None);
        }

        let cert_path = resolve_tls_path(config_dir, &tls.cert_path, "cert.pem");
        let key_path = resolve_tls_path(config_dir, &tls.key_path, "key.pem");
        let (cert_p, key_p) = (cert_path.clone(), key_path.clone());
        let (certified_key, info) = tokio::task::spawn_blocking(move || load_from_files(&cert_p, &key_p))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))??;

        let port = if tls.https_port == 0 { 8443 } else { tls.https_port };
        let listen_host = extract_listen_host(listen_addr);

        let mut running = self.running.lock().await;
        let need_rebind = !matches!(running.as_ref(), Some(r) if !r.handle.is_finished() && r.port == port && r.listen_host == listen_host);

        if !need_rebind {
            // 同端口原地热切换证书与 HTTP 跳转开关（零中断）
            self.resolver.set(Some(certified_key));
            self.redirect_http_active.store(tls.enabled && tls.redirect_http, Ordering::Relaxed);
            if let Ok(mut e) = self.last_error.write() {
                *e = None;
            }
            return Ok(Some(info));
        }

        let router = self
            .router
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| AppError::Internal("HTTPS 路由器尚未初始化".into()))?;

        // 原子热切换：更换端口时先尝试绑定新端口，确认成功后再终止旧监听，避免绑定失败导致现网 HTTPS 断服
        let listener = match bind_tls_listener(&listen_host, port) {
            Ok(l) => l,
            Err(e) => {
                let msg = format!("HTTPS 监听端口 {port} 绑定失败: {e}");
                if let Ok(mut err_g) = self.last_error.write() {
                    *err_g = Some(msg.clone());
                }
                return Err(AppError::BadRequest(msg));
            }
        };

        self.resolver.set(Some(certified_key));
        if let Some(old) = running.take() {
            old.handle.abort();
            let _ = old.handle.await;
        }

        let mut server_cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_cert_resolver(self.resolver.clone());
        server_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        server_cfg.session_storage = ServerSessionMemoryCache::new(2048);
        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
        let conn_limit = Arc::new(Semaphore::new(4096));

        let log_host = listen_host.clone();
        let handle = tokio::spawn(async move {
            tracing::info!("KoraFS HTTPS listener active on {}:{}", log_host, port);
            loop {
                let (tcp_stream, peer) = match listener.accept().await {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::debug!("HTTPS accept error: {}", e);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Ok(permit) = conn_limit.clone().try_acquire_owned() else {
                    tracing::warn!("HTTPS connection limit (4096) reached, dropping incoming socket");
                    continue;
                };
                let _ = tcp_stream.set_nodelay(true);
                let acceptor = acceptor.clone();
                let app = router.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let tls_stream = match tokio::time::timeout(
                        Duration::from_secs(10),
                        acceptor.accept(tcp_stream),
                    )
                    .await
                    {
                        Ok(Ok(s)) => s,
                        _ => return,
                    };
                    let io = TokioIo::new(tls_stream);
                    let service = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                        let mut app = app.clone();
                        // 标记为原生 HTTPS 请求并注入真实 TCP 对端信息（防伪造头）
                        req.headers_mut()
                            .insert("x-forwarded-proto", hyper::header::HeaderValue::from_static("https"));
                        req.headers_mut()
                            .insert("x-korafs-direct-tls", hyper::header::HeaderValue::from_static("1"));
                        req.extensions_mut().insert(axum::extract::ConnectInfo(peer));
                        req.extensions_mut().insert(korafs_core::context::RequestPeerInfo {
                            peer_ip: peer.ip(),
                            is_direct_tls: true,
                        });
                        async move {
                            let axum_req = req.map(axum::body::Body::new);
                            app.call(axum_req).await
                        }
                    });
                    let mut conn_builder = AutoConnBuilder::new(TokioExecutor::new());
                    conn_builder
                        .http1()
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(15));
                    conn_builder
                        .http2()
                        .timer(TokioTimer::new())
                        .adaptive_window(true)
                        .max_concurrent_streams(256)
                        .max_frame_size(32 * 1024)
                        .keep_alive_interval(Duration::from_secs(30))
                        .keep_alive_timeout(Duration::from_secs(15));
                    let _ = conn_builder
                        .serve_connection_with_upgrades(io, service)
                        .await;
                });
            }
        });

        *running = Some(RunningTls {
            port,
            listen_host,
            handle,
        });
        self.active_https_port.store(port, Ordering::Relaxed);
        self.redirect_http_active.store(tls.enabled && tls.redirect_http, Ordering::Relaxed);
        if let Ok(mut e) = self.last_error.write() {
            *e = None;
        }
        Ok(Some(info))
    }
}

pub(crate) fn resolve_tls_path(config_dir: &Path, configured: &str, default_name: &str) -> PathBuf {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        return config_dir.join("data").join("tls").join(default_name);
    }
    let p = PathBuf::from(trimmed);
    if p.is_absolute() {
        p
    } else {
        config_dir.join(p)
    }
}

pub(crate) fn extract_listen_host(listen_addr: &str) -> String {
    if let Ok(sa) = listen_addr.parse::<SocketAddr>() {
        return match sa.ip() {
            IpAddr::V4(v4) if v4.is_unspecified() => "::".into(),
            IpAddr::V6(v6) if v6.is_unspecified() => "::".into(),
            ip => ip.to_string(),
        };
    }
    "127.0.0.1".into()
}

fn bind_tls_listener(host: &str, port: u16) -> std::io::Result<TcpListener> {
    if host == "::" || host == "0.0.0.0" {
        if let Ok(sock) = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP)) {
            let _ = sock.set_reuse_address(true);
            let _ = sock.set_only_v6(false);
            let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port);
            if sock.bind(&addr.into()).is_ok() && sock.listen(1024).is_ok() {
                sock.set_nonblocking(true)?;
                let std_listener: std::net::TcpListener = sock.into();
                return TcpListener::from_std(std_listener);
            }
        }
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
        let std_listener = std::net::TcpListener::bind(addr)?;
        std_listener.set_nonblocking(true)?;
        return TcpListener::from_std(std_listener);
    }
    let ip: IpAddr = host.parse().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let addr = SocketAddr::new(ip, port);
    let std_listener = std::net::TcpListener::bind(addr)?;
    std_listener.set_nonblocking(true)?;
    TcpListener::from_std(std_listener)
}

pub(crate) fn load_from_files(cert_path: &Path, key_path: &Path) -> Result<(Arc<CertifiedKey>, CertInfo), AppError> {
    if !cert_path.exists() {
        return Err(AppError::BadRequest("尚未导入 HTTPS 证书文件 (cert.pem)".into()));
    }
    if !key_path.exists() {
        return Err(AppError::BadRequest("尚未导入 HTTPS 私钥文件 (key.pem)".into()));
    }
    let cert_pem = std::fs::read_to_string(cert_path)
        .map_err(|e| AppError::BadRequest(format!("读取证书文件失败: {e}")))?;
    let key_pem = std::fs::read_to_string(key_path)
        .map_err(|e| AppError::BadRequest(format!("读取私钥文件失败: {e}")))?;
    validate_and_parse_pem(&cert_pem, &key_pem)
}

pub(crate) fn read_cert_info_only(cert_path: &Path) -> Option<CertInfo> {
    let cert_pem = std::fs::read_to_string(cert_path).ok()?;
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let leaf = certs.first()?;
    parse_leaf_cert_info(leaf.as_ref()).ok()
}

pub(crate) fn write_pem_files(
    cert_path: &Path,
    key_path: &Path,
    cert_pem: &str,
    key_pem: &str,
) -> Result<(), AppError> {
    if let Some(p) = cert_path.parent() {
        std::fs::create_dir_all(p).map_err(|e| AppError::Internal(format!("创建证书目录失败: {e}")))?;
    }
    if let Some(p) = key_path.parent() {
        std::fs::create_dir_all(p).map_err(|e| AppError::Internal(format!("创建私钥目录失败: {e}")))?;
    }

    let prev_cert = std::fs::read(cert_path).ok();
    write_atomic_file(cert_path, cert_pem.as_bytes(), 0o644)
        .map_err(|e| AppError::Internal(format!("保存证书文件失败: {e}")))?;
    if let Err(e) = write_atomic_file(key_path, key_pem.as_bytes(), 0o600) {
        if let Some(old_cert) = prev_cert {
            let _ = write_atomic_file(cert_path, &old_cert, 0o644);
        } else {
            let _ = std::fs::remove_file(cert_path);
        }
        return Err(AppError::Internal(format!("保存私钥文件失败: {e}")));
    }
    Ok(())
}

fn write_atomic_file(path: &Path, content: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("tls"),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp_path)?;
        f.write_all(content)?;
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(mode));
        }
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

/// 生成 ECDSA P-256 自签名证书（支持自定义域名与 IP SAN，默认有效期 10 年）
pub(crate) fn generate_self_signed_pem(
    hosts: &[String],
    valid_days: u32,
) -> Result<(String, String), AppError> {
    use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};

    let mut clean_hosts: Vec<String> = Vec::new();
    for raw in hosts {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        // 去掉端口后缀（保留 IPv6 方括号内的纯地址）
        let host_only = if let Some(inner) = trimmed.strip_prefix('[') {
            inner.split(']').next().unwrap_or(trimmed).trim()
        } else if trimmed.matches(':').count() == 1 {
            trimmed.split(':').next().unwrap_or(trimmed).trim()
        } else {
            trimmed
        };
        if !host_only.is_empty() && !clean_hosts.iter().any(|h| h.eq_ignore_ascii_case(host_only)) {
            clean_hosts.push(host_only.to_string());
        }
    }
    if clean_hosts.is_empty() {
        clean_hosts.push("localhost".to_string());
        clean_hosts.push("127.0.0.1".to_string());
    }

    let mut params = CertificateParams::new(clean_hosts.clone())
        .map_err(|e| AppError::BadRequest(format!("域名或 IP 参数无效: {e}")))?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, clean_hosts[0].clone());
    dn.push(DnType::OrganizationName, "KoraFS Self-Signed");
    params.distinguished_name = dn;

    use chrono::Datelike;
    let days = valid_days.clamp(30, 3650) as i64;
    let start = chrono::Utc::now() - chrono::Duration::days(1);
    let end = chrono::Utc::now() + chrono::Duration::days(days);
    params.not_before = rcgen::date_time_ymd(start.year(), start.month() as u8, start.day() as u8);
    params.not_after = rcgen::date_time_ymd(end.year(), end.month() as u8, end.day() as u8);

    let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| AppError::Internal(format!("生成 ECDSA 私钥失败: {e}")))?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| AppError::Internal(format!("签发自签名证书失败: {e}")))?;

    Ok((cert.pem(), key_pair.serialize_pem()))
}

pub(crate) fn validate_and_parse_pem(
    cert_pem: &str,
    key_pem: &str,
) -> Result<(Arc<CertifiedKey>, CertInfo), AppError> {
    ensure_crypto_provider();

    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(cert_pem.trim().as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| AppError::BadRequest(format!("证书 PEM 格式无效: {e}")))?;
    if certs.is_empty() {
        return Err(AppError::BadRequest(
            "未在证书内容中检测到有效的 X.509 CERTIFICATE 区块".into(),
        ));
    }

    let private_key: PrivateKeyDer<'static> =
        match PrivateKeyDer::from_pem_slice(key_pem.trim().as_bytes()) {
            Ok(k) => k,
            Err(rustls::pki_types::pem::Error::NoItemsFound) => {
                return Err(AppError::BadRequest(
                    "未在私钥内容中检测到有效的 PRIVATE KEY 区块".into(),
                ));
            }
            Err(e) => return Err(AppError::BadRequest(format!("私钥 PEM 格式无效: {e}"))),
        };

    let signing_key = rustls::crypto::ring::sign::any_supported_type(&private_key)
        .map_err(|_| AppError::BadRequest("不支持的私钥算法或私钥文件已损坏".into()))?;

    let info = parse_leaf_cert_info(certs[0].as_ref())?;
    let ck = CertifiedKey::new(certs, signing_key);
    ck.keys_match()
        .map_err(|_| AppError::BadRequest("证书与私钥不匹配，请确认两者属于同一套证书".into()))?;

    Ok((Arc::new(ck), info))
}

fn parse_leaf_cert_info(der: &[u8]) -> Result<CertInfo, AppError> {
    let (_, cert) = X509Certificate::from_der(der)
        .map_err(|e| AppError::BadRequest(format!("无法解析 X.509 证书元数据: {e}")))?;

    let subject_cn = cert
        .subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .map(String::from)
        .unwrap_or_else(|| cert.subject().to_string());

    let issuer = cert
        .issuer()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .map(String::from)
        .unwrap_or_else(|| cert.issuer().to_string());

    let mut sans = Vec::new();
    if let Ok(Some(ext)) = cert.subject_alternative_name() {
        for name in &ext.value.general_names {
            match name {
                GeneralName::DNSName(dns) => sans.push((*dns).to_string()),
                GeneralName::IPAddress(bytes) => {
                    if bytes.len() == 4 {
                        sans.push(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).to_string());
                    } else if bytes.len() == 16 {
                        let arr: [u8; 16] = (*bytes).try_into().unwrap_or([0; 16]);
                        sans.push(Ipv6Addr::from(arr).to_string());
                    }
                }
                _ => {}
            }
        }
    }
    if sans.is_empty() && !subject_cn.is_empty() {
        sans.push(subject_cn.clone());
    }

    let nb_ts = cert.validity().not_before.timestamp();
    let na_ts = cert.validity().not_after.timestamp();
    let now_ts = chrono::Utc::now().timestamp();
    let days_remaining = (na_ts - now_ts) / 86400;
    let expired = now_ts > na_ts;

    let fmt_ts = |ts: i64| -> String {
        chrono::DateTime::<chrono::Utc>::from_timestamp(ts, 0)
            .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_default()
    };

    let is_self_signed = cert.subject() == cert.issuer();
    let digest = Sha256::digest(der);
    let fingerprint_sha256 = hex::encode_upper(digest);

    Ok(CertInfo {
        subject_cn,
        sans,
        issuer,
        not_before: fmt_ts(nb_ts),
        not_after: fmt_ts(na_ts),
        days_remaining,
        expired,
        is_self_signed,
        fingerprint_sha256,
    })
}

#[expect(deprecated)]
fn ensure_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_invalid_pem_cleanly() {
        let err = validate_and_parse_pem("not a cert", "not a key").unwrap_err();
        assert!(err.to_string().contains("CERTIFICATE"));
    }

    #[test]
    fn self_signed_generation_roundtrips_cleanly() {
        let (cert_pem, key_pem) = generate_self_signed_pem(
            &["korafs.example.com:8443".into(), "192.168.1.10".into()],
            365,
        )
        .expect("generate self-signed cert");
        let (_, info) = validate_and_parse_pem(&cert_pem, &key_pem).expect("validate cert");
        assert!(info.is_self_signed);
        assert!(!info.expired);
        assert!(info.sans.iter().any(|s| s == "korafs.example.com"));
        assert!(info.sans.iter().any(|s| s == "192.168.1.10"));
    }
}
