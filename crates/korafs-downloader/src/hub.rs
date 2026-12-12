use crate::aria2::Aria2Engine;
use crate::model::DownloadTask;
use crate::qb::QbEngine;
use crate::transmission::TransmissionClient;
use crate::xunlei::XunleiClient;
use axum::{extract::{Path, Query, State}, Json};
use korafs_auth::jwt::AuthUser;
use korafs_core::config::DownloadersConfig;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use serde::Deserialize;
use std::sync::{Arc, OnceLock, RwLock};

fn shared_probe_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .unwrap_or_default()
    })
}

fn is_public_probe_url(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw) else { return false; };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else { return false; };
    let lower = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".local") || lower.ends_with(".internal") {
        return false;
    }
    if let Ok(ip) = lower.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                !(v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.is_multicast())
            }
            std::net::IpAddr::V6(v6) => {
                !(v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || v6.is_unique_local()
                    || v6.is_unicast_link_local())
            }
        };
    }
    true
}

struct HubInner {
    qb: Option<QbEngine>,
    aria2: Option<Aria2Engine>,
    transmission: Option<TransmissionClient>,
    xunlei: Option<XunleiClient>,
    qb_save_path: String,
    aria2_save_path: String,
    transmission_save_path: String,
    xunlei_save_path: String,
}

impl HubInner {
    fn from_cfg(cfg: &DownloadersConfig) -> Self {
        Self {
            qb: if cfg.qbittorrent.enabled { Some(QbEngine::new(cfg.qbittorrent.clone())) } else { None },
            aria2: if cfg.aria2.enabled { Some(Aria2Engine::new(cfg.aria2.clone())) } else { None },
            transmission: if cfg.transmission.enabled { Some(TransmissionClient::new(cfg.transmission.clone())) } else { None },
            xunlei: if cfg.xunlei.enabled { Some(XunleiClient::new(cfg.xunlei.clone())) } else { None },
            qb_save_path: cfg.qbittorrent.save_path.clone(),
            aria2_save_path: cfg.aria2.save_path.clone(),
            transmission_save_path: cfg.transmission.save_path.clone(),
            xunlei_save_path: cfg.xunlei.save_path.clone(),
        }
    }
}

pub struct DownloaderHub {
    inner: RwLock<HubInner>,
}

impl DownloaderHub {
    pub fn new(cfg: &DownloadersConfig) -> Self {
        Self {
            inner: RwLock::new(HubInner::from_cfg(cfg)),
        }
    }

    pub fn reload(&self, cfg: &DownloadersConfig) {
        let mut g = self.inner.write().unwrap();
        *g = HubInner::from_cfg(cfg);
    }

    pub fn enabled_engines(&self) -> Vec<&'static str> {
        let g = self.inner.read().unwrap();
        let mut out = Vec::new();
        if g.qb.is_some() { out.push("qb"); }
        if g.aria2.is_some() { out.push("aria2"); }
        if g.transmission.is_some() { out.push("transmission"); }
        if g.xunlei.is_some() { out.push("xunlei"); }
        out
    }

    pub fn save_defaults(&self) -> (String, String, String, String) {
        let g = self.inner.read().unwrap();
        (
            g.qb_save_path.clone(),
            g.aria2_save_path.clone(),
            g.transmission_save_path.clone(),
            g.xunlei_save_path.clone(),
        )
    }

    pub fn qb(&self) -> Result<QbEngine, AppError> {
        self.inner.read().unwrap().qb.clone()
            .ok_or_else(|| AppError::BadRequest("qBittorrent 未启用".into()))
    }

    pub fn aria2(&self) -> Result<Aria2Engine, AppError> {
        self.inner.read().unwrap().aria2.clone()
            .ok_or_else(|| AppError::BadRequest("aria2 未启用".into()))
    }

    pub fn transmission(&self) -> Result<TransmissionClient, AppError> {
        self.inner.read().unwrap().transmission.clone()
            .ok_or_else(|| AppError::BadRequest("Transmission 未启用".into()))
    }

    pub fn xunlei(&self) -> Result<XunleiClient, AppError> {
        self.inner.read().unwrap().xunlei.clone()
            .ok_or_else(|| AppError::BadRequest("迅雷未启用".into()))
    }
}

pub fn user_effective_root(core: &CoreState, user: &AuthUser) -> Option<std::path::PathBuf> {
    if user.is_admin() {
        return None;
    }
    let raw = if !user.root_dir.trim().is_empty() {
        std::path::PathBuf::from(user.root_dir.trim())
    } else {
        core.mounts.list_mounts().into_iter().next()?.path
    };
    Some(std::fs::canonicalize(&raw).unwrap_or(raw))
}

pub fn path_within_root(path: &std::path::Path, root: &std::path::Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    if path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return false;
    }
    let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let check_path = if path.exists() {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        let mut cursor = path;
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        while !cursor.exists() {
            if let Some(name) = cursor.file_name() {
                tail.push(name.to_os_string());
            }
            let Some(parent) = cursor.parent() else {
                return false;
            };
            cursor = parent;
        }
        let mut rebuilt = std::fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
        for seg in tail.into_iter().rev() {
            rebuilt.push(seg);
        }
        rebuilt
    };
    check_path.starts_with(&root_canon)
}

fn strip_root_display(path: &std::path::Path, root: &std::path::Path) -> String {
    let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let p_canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    p_canon
        .strip_prefix(&root_canon)
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

pub async fn verify_task_access(
    core: &CoreState,
    hub: &DownloaderHub,
    user: &AuthUser,
    engine: &str,
    id: &str,
) -> Result<(), AppError> {
    let Some(root) = user_effective_root(core, user) else {
        return Ok(());
    };
    let tasks = match engine {
        "qb" => hub.qb()?.list().await.unwrap_or_default(),
        "aria2" => hub.aria2()?.list().await.unwrap_or_default(),
        "transmission" => hub.transmission()?.list().await.unwrap_or_default(),
        "xunlei" => hub.xunlei()?.list().await.unwrap_or_default(),
        _ => return Err(AppError::BadRequest("未知下载引擎".into())),
    };
    let matched = tasks
        .into_iter()
        .find(|t| t.id == id)
        .ok_or_else(|| AppError::Forbidden("无权访问权限目录之外的下载任务".into()))?;
    if !path_within_root(std::path::Path::new(&matched.save_path), &root) {
        return Err(AppError::Forbidden("无权访问权限目录之外的下载任务".into()));
    }
    Ok(())
}

pub async fn list_engines(user: AuthUser, State(hub): State<Arc<DownloaderHub>>) -> Result<Json<Vec<&'static str>>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权访问离线下载".into()));
    }
    Ok(Json(hub.enabled_engines()))
}

pub async fn get_defaults(user: AuthUser, State(core): State<CoreState>, State(hub): State<Arc<DownloaderHub>>) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权访问离线下载".into()));
    }
    if !user.is_admin() {
        return Ok(Json(serde_json::json!({
            "qb_save_path": "",
            "aria2_save_path": "",
            "transmission_save_path": "",
            "xunlei_save_path": "",
            "root_dir": "",
        })));
    }
    let (qb_dir, aria2_dir, tr_dir, xl_dir) = hub.save_defaults();
    let root_dir = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Json(serde_json::json!({
        "qb_save_path": if qb_dir.is_empty() { &root_dir } else { &qb_dir },
        "aria2_save_path": if aria2_dir.is_empty() { &root_dir } else { &aria2_dir },
        "transmission_save_path": if tr_dir.is_empty() { &root_dir } else { &tr_dir },
        "xunlei_save_path": if xl_dir.is_empty() { &root_dir } else { &xl_dir },
        "root_dir": root_dir,
    })))
}

#[derive(Deserialize)]
pub struct ListDownloadsQuery { #[serde(default = "default_all")] pub engine: String }
fn default_all() -> String { "all".into() }

pub async fn list_tasks(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Query(q): Query<ListDownloadsQuery>,
) -> Result<Json<Vec<DownloadTask>>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let want_qb = q.engine == "all" || q.engine == "qb";
    let want_a2 = q.engine == "all" || q.engine == "aria2";
    let want_tr = q.engine == "all" || q.engine == "transmission";
    let want_xl = q.engine == "all" || q.engine == "xunlei";
    let list_timeout = std::time::Duration::from_secs(4);
    let qb_fut = async {
        if want_qb && let Ok(qb) = hub.qb() {
            tokio::time::timeout(list_timeout, qb.list()).await.ok().and_then(Result::ok).unwrap_or_default()
        } else { Vec::new() }
    };
    let a2_fut = async {
        if want_a2 && let Ok(a2) = hub.aria2() {
            tokio::time::timeout(list_timeout, a2.list()).await.ok().and_then(Result::ok).unwrap_or_default()
        } else { Vec::new() }
    };
    let tr_fut = async {
        if want_tr && let Ok(tr) = hub.transmission() {
            tokio::time::timeout(list_timeout, tr.list()).await.ok().and_then(Result::ok).unwrap_or_default()
        } else { Vec::new() }
    };
    let xl_fut = async {
        if want_xl && let Ok(xl) = hub.xunlei() {
            tokio::time::timeout(list_timeout, xl.list()).await.ok().and_then(Result::ok).unwrap_or_default()
        } else { Vec::new() }
    };
    let (mut qb_list, mut a2_list, mut tr_list, mut xl_list) = tokio::join!(qb_fut, a2_fut, tr_fut, xl_fut);
    let mut out = Vec::with_capacity(qb_list.len() + a2_list.len() + tr_list.len() + xl_list.len());
    out.append(&mut qb_list);
    out.append(&mut a2_list);
    out.append(&mut tr_list);
    out.append(&mut xl_list);
    if let Some(root) = user_effective_root(&core, &user) {
        out.retain(|t| {
            (t.status == "metadata" && t.save_path.trim().is_empty())
                || path_within_root(std::path::Path::new(&t.save_path), &root)
        });
        for t in &mut out {
            t.save_path = strip_root_display(std::path::Path::new(&t.save_path), &root);
        }
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct AddDownloadReq {
    pub engine: String,
    pub url: String,
    pub save_path: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
}


fn resolve_user_save_path(core: &CoreState, user: &AuthUser, requested: Option<&str>) -> Result<Option<String>, AppError> {
    let req_trimmed = requested.map(str::trim).filter(|s| !s.is_empty());
    let Some(root_canon) = user_effective_root(core, user) else {
        return Ok(req_trimmed.map(String::from));
    };
    let Some(raw) = req_trimmed else {
        return Ok(Some(root_canon.to_string_lossy().into_owned()));
    };
    if raw == "/" || raw == "." {
        return Ok(Some(root_canon.to_string_lossy().into_owned()));
    }
    let raw_path = std::path::Path::new(raw);
    if raw_path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(AppError::Forbidden("下载保存路径不允许包含上级目录跳转".into()));
    }
    let candidate = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        root_canon.join(raw_path)
    };
    if !path_within_root(&candidate, &root_canon) {
        return Err(AppError::Forbidden("无权将下载任务保存到权限目录之外".into()));
    }
    let resolved = std::fs::canonicalize(&candidate).unwrap_or(candidate);
    Ok(Some(resolved.to_string_lossy().into_owned()))
}

/// 下载器简写后缀（用于多个下载器同时下载同一任务时自动防冲突改名）
pub fn engine_short_suffix(engine: &str) -> &'static str {
    match engine {
        "qb" => "_qb",
        "aria2" => "_aria2",
        "transmission" => "_tr",
        "xunlei" => "_xl",
        _ => "_dl",
    }
}

/// 在保留文件扩展名的前提下追加下载器简写后缀（如 movie.mp4 -> movie_aria2.mp4，archive.tar.gz -> archive_qb.tar.gz）
pub fn append_engine_suffix(name: &str, engine: &str) -> String {
    let suffix = engine_short_suffix(engine);
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return format!("download{}", suffix);
    }
    let lower = trimmed.to_ascii_lowercase();
    for compound in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if lower.ends_with(compound) && trimmed.len() > compound.len() {
            let stem = &trimmed[..trimmed.len() - compound.len()];
            if stem.to_ascii_lowercase().ends_with(suffix) {
                return trimmed.to_string();
            }
            return format!("{}{}{}", stem, suffix, &trimmed[trimmed.len() - compound.len()..]);
        }
    }
    if let Some(dot) = trimmed.rfind('.')
        && dot > 0
        && dot + 1 < trimmed.len()
        && trimmed.len() - dot <= 10
    {
        let stem = &trimmed[..dot];
        let ext = &trimmed[dot..];
        if stem.to_ascii_lowercase().ends_with(suffix) {
            return trimmed.to_string();
        }
        return format!("{}{}{}", stem, suffix, ext);
    }
    if lower.ends_with(suffix) {
        trimmed.to_string()
    } else {
        format!("{}{}", trimmed, suffix)
    }
}

/// 根据链接协议自动匹配最合适的已启用下载器
pub fn pick_best_engine_for_url(url: &str, enabled: &[&'static str]) -> Result<&'static str, AppError> {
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

fn extract_infohash(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let idx = lower.find("xt=urn:btih:")?;
    let rest = &lower[idx + "xt=urn:btih:".len()..];
    let hash: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    if hash.len() >= 32 { Some(hash) } else { None }
}

fn extract_candidate_name(url: &str, explicit: Option<&str>) -> Option<String> {
    if let Some(ex) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(ex.to_string());
    }
    if url.to_ascii_lowercase().starts_with("magnet:") {
        if let Some(idx) = url.find("dn=") {
            let raw = &url[idx + 3..];
            let seg = raw.split('&').next().unwrap_or("");
            if !seg.is_empty() {
                let decoded = seg.replace('+', " ");
                if let Some(clean) = sanitize_single_segment(&decoded) {
                    return Some(clean);
                }
            }
        }
        return extract_infohash(url).map(|h| format!("magnet_{}", &h[..8.min(h.len())]));
    }
    if let Ok(parsed) = reqwest::Url::parse(url)
        && let Some(last) = parsed.path_segments().and_then(|mut s| s.next_back())
        && !last.is_empty()
    {
        return sanitize_single_segment(last);
    }
    None
}

async fn resolve_collision_rename(
    hub: &DownloaderHub,
    target_engine: &str,
    url: &str,
    effective_save_dir: &str,
    explicit_name: Option<String>,
) -> (Option<String>, Option<String>) {
    let cand = extract_candidate_name(url, explicit_name.as_deref());
    let hash = extract_infohash(url);
    let cand_lower = cand.as_deref().map(|s| s.to_ascii_lowercase());

    let mut other_conflict = false;
    let enabled = hub.enabled_engines();
    let mut other_tasks: Vec<DownloadTask> = Vec::new();
    for eng in enabled {
        if eng == target_engine {
            continue;
        }
        if eng == "qb" && let Ok(e) = hub.qb() {
            other_tasks.extend(e.list().await.unwrap_or_default());
        } else if eng == "aria2" && let Ok(e) = hub.aria2() {
            other_tasks.extend(e.list().await.unwrap_or_default());
        } else if eng == "transmission" && let Ok(e) = hub.transmission() {
            other_tasks.extend(e.list().await.unwrap_or_default());
        } else if eng == "xunlei" && let Ok(e) = hub.xunlei() {
            other_tasks.extend(e.list().await.unwrap_or_default());
        }
    }

    for t in &other_tasks {
        if let Some(ref h) = hash
            && t.id.eq_ignore_ascii_case(h)
        {
            other_conflict = true;
            break;
        }
        if let Some(ref cl) = cand_lower
            && !cl.is_empty()
            && t.name.to_ascii_lowercase() == *cl
        {
            other_conflict = true;
            break;
        }
    }

    if !other_conflict
        && let Some(ref cname) = cand
        && !effective_save_dir.is_empty()
    {
        let base = std::path::Path::new(effective_save_dir);
        let direct = base.join(cname);
        let aria_tmp = base.join(format!("{}.aria2", cname));
        let qb_tmp = base.join(format!("{}.!qB", cname));
        let part_tmp = base.join(format!("{}.part", cname));
        if direct.exists() || aria_tmp.exists() || qb_tmp.exists() || part_tmp.exists() {
            other_conflict = true;
        }
    }

    if other_conflict {
        let base_name = cand.unwrap_or_else(|| "download".into());
        let renamed = append_engine_suffix(&base_name, target_engine);
        (Some(renamed.clone()), Some(renamed))
    } else {
        (explicit_name, None)
    }
}

pub async fn add_task(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<AddDownloadReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let url = normalize_download_url(&req.url);
    let save_path = resolve_user_save_path(&core, &user, req.save_path.as_deref())?;
    let clean_name = req.filename.as_deref().and_then(sanitize_single_segment);
    let enabled = hub.enabled_engines();
    if enabled.is_empty() {
        return Err(AppError::BadRequest("未安装或未启用下载器，请先前往设置配置下载器".into()));
    }
    let raw_trimmed = req.url.trim();
    let target_engine = if req.engine.trim().is_empty() || req.engine == "auto" {
        pick_best_engine_for_url(raw_trimmed, &enabled)
            .or_else(|_| pick_best_engine_for_url(&url, &enabled))?
    } else {
        match req.engine.as_str() {
            "qb" => "qb",
            "aria2" => "aria2",
            "transmission" => "transmission",
            "xunlei" => "xunlei",
            _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
        }
    };

    let (qb_def, a2_def, tr_def, xl_def) = hub.save_defaults();
    let effective_dir = save_path
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(match target_engine {
            "qb" => qb_def.as_str(),
            "aria2" => a2_def.as_str(),
            "transmission" => tr_def.as_str(),
            "xunlei" => xl_def.as_str(),
            _ => "",
        });

    let (final_name, auto_renamed) =
        resolve_collision_rename(&hub, target_engine, &url, effective_dir, clean_name).await;

    match target_engine {
        "qb" => hub.qb()?.add(&url, save_path.as_deref(), final_name.as_deref()).await?,
        "aria2" => hub.aria2()?.add(&url, save_path.as_deref(), final_name.as_deref()).await?,
        "transmission" => hub.transmission()?.add_with_name(&url, save_path.as_deref(), final_name.as_deref()).await?,
        "xunlei" => hub.xunlei()?.add_with_name(&url, save_path.as_deref(), final_name.as_deref()).await?,
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    }
    Ok(Json(serde_json::json!({
        "ok": true,
        "engine": target_engine,
        "auto_renamed": auto_renamed,
    })))
}

#[derive(Deserialize)]
pub struct BatchAddDownloadReq {
    pub engine: String,
    pub urls: Vec<String>,
    pub save_path: Option<String>,
}

/// 批量高速添加数千条下载链接（qB 分块换行批量提交 / aria2 system.multicall）
pub async fn batch_add_tasks(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<BatchAddDownloadReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let pairs: Vec<(String, String)> = req
        .urls
        .iter()
        .map(|u| (u.trim().to_string(), normalize_download_url(u)))
        .filter(|(_, norm)| !norm.is_empty())
        .collect();
    let normalized: Vec<String> = pairs.iter().map(|(_, n)| n.clone()).collect();
    if normalized.is_empty() {
        return Err(AppError::BadRequest("未检测到有效下载链接".into()));
    }
    let save_path = resolve_user_save_path(&core, &user, req.save_path.as_deref())?;
    if hub.enabled_engines().is_empty() {
        return Err(AppError::BadRequest("未安装或未启用下载器，请先前往设置配置下载器".into()));
    }
    let (added, failed) = if req.engine.trim().is_empty() || req.engine == "auto" {
        let enabled = hub.enabled_engines();
        let mut by_eng: std::collections::HashMap<&'static str, Vec<String>> = std::collections::HashMap::new();
        let mut routed_fail = 0usize;
        for (raw, norm) in &pairs {
            match pick_best_engine_for_url(raw, &enabled).or_else(|_| pick_best_engine_for_url(norm, &enabled)) {
                Ok(eng) => by_eng.entry(eng).or_default().push(norm.clone()),
                Err(_) => routed_fail += 1,
            }
        }
        let mut tot_ok = 0usize;
        let mut tot_fail = routed_fail;
        for (eng, group) in by_eng {
            let res = match eng {
                "qb" => hub.qb()?.add_batch(&group, save_path.as_deref()).await,
                "aria2" => hub.aria2()?.add_batch(&group, save_path.as_deref()).await,
                "transmission" => hub.transmission()?.add_batch(&group, save_path.as_deref()).await,
                "xunlei" => hub.xunlei()?.add_batch(&group, save_path.as_deref()).await,
                _ => Ok((0, group.len())),
            };
            match res {
                Ok((a, f)) => { tot_ok += a; tot_fail += f; }
                Err(_) => tot_fail += group.len(),
            }
        }
        (tot_ok, tot_fail)
    } else {
        match req.engine.as_str() {
            "qb" => hub.qb()?.add_batch(&normalized, save_path.as_deref()).await?,
            "aria2" => hub.aria2()?.add_batch(&normalized, save_path.as_deref()).await?,
            "transmission" => hub.transmission()?.add_batch(&normalized, save_path.as_deref()).await?,
            "xunlei" => hub.xunlei()?.add_batch(&normalized, save_path.as_deref()).await?,
            _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
        }
    };
    Ok(Json(serde_json::json!({ "ok": true, "added": added, "failed": failed })))
}

#[derive(Deserialize, Default)]
pub struct ControlQuery {
    #[serde(default)]
    pub delete_files: bool,
}

pub async fn control_task(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Path((engine, id, action)): Path<(String, String, String)>,
    Query(q): Query<ControlQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    verify_task_access(&core, &hub, &user, &engine, &id).await?;
    match engine.as_str() {
        "qb" => hub.qb()?.action_with_opts(&id, &action, q.delete_files).await?,
        "aria2" => hub.aria2()?.action_with_opts(&id, &action, q.delete_files).await?,
        "transmission" => hub.transmission()?.action_with_opts(&id, &action, q.delete_files).await?,
        "xunlei" => hub.xunlei()?.action_with_opts(&id, &action, q.delete_files).await?,
        _ => return Err(AppError::BadRequest("未知下载引擎".into())),
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct BatchTaskItem {
    pub engine: String,
    pub id: String,
}

#[derive(Deserialize)]
pub struct BatchControlReq {
    pub items: Vec<BatchTaskItem>,
    pub action: String,
    #[serde(default)]
    pub delete_files: bool,
}

/// 批量控制/删除任务（支持多选、全选与一键全部删除，异常状态任务亦可幂等清理）
pub async fn batch_control_tasks(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<BatchControlReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let user_root = user_effective_root(&core, &user);
    let allowed_qb: Option<std::collections::HashSet<String>> = if let Some(ref root) = user_root {
        let list = if let Ok(qb) = hub.qb() { qb.list().await.unwrap_or_default() } else { Vec::new() };
        Some(list.into_iter().filter(|t| path_within_root(std::path::Path::new(&t.save_path), root)).map(|t| t.id).collect())
    } else {
        None
    };
    let allowed_a2: Option<std::collections::HashSet<String>> = if let Some(ref root) = user_root {
        let list = if let Ok(a2) = hub.aria2() { a2.list().await.unwrap_or_default() } else { Vec::new() };
        Some(list.into_iter().filter(|t| path_within_root(std::path::Path::new(&t.save_path), root)).map(|t| t.id).collect())
    } else {
        None
    };

    let allowed_tr: Option<std::collections::HashSet<String>> = if let Some(ref root) = user_root {
        let list = if let Ok(tr) = hub.transmission() { tr.list().await.unwrap_or_default() } else { Vec::new() };
        Some(list.into_iter().filter(|t| path_within_root(std::path::Path::new(&t.save_path), root)).map(|t| t.id).collect())
    } else {
        None
    };
    let allowed_xl: Option<std::collections::HashSet<String>> = if let Some(ref root) = user_root {
        let list = if let Ok(xl) = hub.xunlei() { xl.list().await.unwrap_or_default() } else { Vec::new() };
        Some(list.into_iter().filter(|t| path_within_root(std::path::Path::new(&t.save_path), root)).map(|t| t.id).collect())
    } else {
        None
    };

    let mut qb_ids = Vec::new();
    let mut aria2_ids = Vec::new();
    let mut tr_ids = Vec::new();
    let mut xl_ids = Vec::new();
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    for item in req.items {
        if item.id.trim().is_empty() {
            continue;
        }
        match item.engine.as_str() {
            "qb" => {
                if allowed_qb.as_ref().is_none_or(|s| s.contains(&item.id)) {
                    qb_ids.push(item.id);
                } else {
                    failed += 1;
                }
            }
            "aria2" => {
                if allowed_a2.as_ref().is_none_or(|s| s.contains(&item.id)) {
                    aria2_ids.push(item.id);
                } else {
                    failed += 1;
                }
            }
            "transmission" => {
                if allowed_tr.as_ref().is_none_or(|s| s.contains(&item.id)) {
                    tr_ids.push(item.id);
                } else {
                    failed += 1;
                }
            }
            "xunlei" => {
                if allowed_xl.as_ref().is_none_or(|s| s.contains(&item.id)) {
                    xl_ids.push(item.id);
                } else {
                    failed += 1;
                }
            }
            _ => {}
        }
    }

    if !qb_ids.is_empty()
        && let Ok(qb) = hub.qb()
    {
        for chunk in qb_ids.chunks(100) {
            let joined = chunk.join("|");
            match qb.action_with_opts(&joined, &req.action, req.delete_files).await {
                Ok(()) => succeeded += chunk.len(),
                Err(_) => failed += chunk.len(),
            }
        }
    }
    if !aria2_ids.is_empty()
        && let Ok(a2) = hub.aria2()
    {
        let (ok_n, fail_n) = a2.batch_action(&aria2_ids, &req.action, req.delete_files).await;
        succeeded += ok_n;
        failed += fail_n;
    }
    if !tr_ids.is_empty()
        && let Ok(tr) = hub.transmission()
    {
        let (ok_n, fail_n) = tr.batch_action(&tr_ids, &req.action, req.delete_files).await;
        succeeded += ok_n;
        failed += fail_n;
    }
    if !xl_ids.is_empty()
        && let Ok(xl) = hub.xunlei()
    {
        let (ok_n, fail_n) = xl.batch_action(&xl_ids, &req.action, req.delete_files).await;
        succeeded += ok_n;
        failed += fail_n;
    }

    Ok(Json(serde_json::json!({
        "ok": true,
        "succeeded": succeeded,
        "failed": failed,
    })))
}

#[derive(Deserialize)]
pub struct InspectLinkReq {
    pub engine: String,
    pub url: String,
}

/// 迅雷同款第一步：粘贴磁力或直链后解析全部文件列表，自动识别视频与广告并保留所有资源
pub async fn inspect_link(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<InspectLinkReq>,
) -> Result<Json<crate::model::InspectResult>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let url = normalize_download_url(&req.url);
    let is_magnet = url.len() >= 7 && url[..7].eq_ignore_ascii_case("magnet:");
    if req.engine == "xunlei" {
        let (task_id, title, raw_files) = hub.xunlei()?.inspect_url(&url).await?;
        let has_multi = is_magnet || raw_files.len() > 1;
        return Ok(Json(crate::model::InspectResult {
            engine: req.engine,
            task_id,
            title,
            is_magnet: has_multi,
            files: raw_files,
        }));
    }
    if !is_magnet {
        let raw_seg = url
            .split(['?', '#'])
            .next()
            .unwrap_or(&url)
            .rsplit('/')
            .next()
            .unwrap_or("download");
        let fname = {
            let dec = decode_percent(raw_seg);
            if dec.trim().is_empty() { "download".into() } else { dec }
        };
        let size = if is_public_probe_url(&url) {
            shared_probe_client()
                .head(&url)
                .send()
                .await
                .ok()
                .and_then(|r| {
                    r.headers()
                        .get(reqwest::header::CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse().ok())
                })
                .unwrap_or(0)
        } else {
            0
        };
        let files = crate::filter::classify_and_filter(vec![crate::model::InspectFile {
            index: 1, name: fname.clone(), size, category: "other".into(), is_ad: false, recommended: true,
        }]);
        return Ok(Json(crate::model::InspectResult {
            engine: req.engine, task_id: "direct".into(), title: fname, is_magnet: false, files,
        }));
    }

    let save_path = resolve_user_save_path(&core, &user, None)?;
    let (task_id, title, raw_files) = match req.engine.as_str() {
        "qb" => hub.qb()?.inspect_magnet(&url, save_path.as_deref()).await?,
        "aria2" => hub.aria2()?.inspect_magnet(&url, save_path.as_deref()).await?,
        "transmission" => hub.transmission()?.inspect_magnet(&url, save_path.as_deref()).await?,
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    };

    Ok(Json(crate::model::InspectResult {
        engine: req.engine,
        task_id,
        title,
        is_magnet: true,
        files: crate::filter::classify_and_filter(raw_files),
    }))
}

#[derive(Deserialize)]
pub struct TorrentDownloadReq {
    pub engine: String,
    pub torrent_base64: String,
    #[serde(default)]
    pub filename: Option<String>,
    pub save_path: Option<String>,
}

/// 上传 .torrent 种子文件直接开始下载
pub async fn add_torrent(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<TorrentDownloadReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let b64 = req.torrent_base64.trim();
    if b64.is_empty() {
        return Err(AppError::BadRequest("种子文件内容为空".into()));
    }
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| AppError::BadRequest("种子文件 Base64 编码无效".into()))?;
    let fname = req.filename.as_deref().unwrap_or("upload.torrent");
    let save_path = resolve_user_save_path(&core, &user, req.save_path.as_deref())?;
    match req.engine.as_str() {
        "qb" => hub.qb()?.add_torrent_bytes(&bytes, fname, save_path.as_deref(), None).await?,
        "aria2" => hub.aria2()?.add_torrent_base64(b64, save_path.as_deref()).await?,
        "transmission" => hub.transmission()?.add_torrent_bytes(&bytes, save_path.as_deref()).await?,
        "xunlei" => hub.xunlei()?.add_torrent_bytes(&bytes, fname, save_path.as_deref()).await?,
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// 上传 .torrent 种子文件并解析全部文件列表供选片改名
pub async fn inspect_torrent(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<TorrentDownloadReq>,
) -> Result<Json<crate::model::InspectResult>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let b64 = req.torrent_base64.trim();
    if b64.is_empty() {
        return Err(AppError::BadRequest("种子文件内容为空".into()));
    }
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| AppError::BadRequest("种子文件 Base64 编码无效".into()))?;
    let fname = req.filename.as_deref().unwrap_or("upload.torrent");
    let save_path = resolve_user_save_path(&core, &user, req.save_path.as_deref())?;
    let (task_id, title, raw_files) = match req.engine.as_str() {
        "qb" => hub.qb()?.inspect_torrent_bytes(&bytes, fname, save_path.as_deref()).await?,
        "aria2" => hub.aria2()?.inspect_torrent_base64(b64, fname, save_path.as_deref()).await?,
        "transmission" => hub.transmission()?.inspect_torrent_bytes(&bytes, save_path.as_deref()).await?,
        "xunlei" => hub.xunlei()?.inspect_torrent_bytes(&bytes, fname).await?,
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    };
    Ok(Json(crate::model::InspectResult {
        engine: req.engine,
        task_id,
        title,
        is_magnet: true,
        files: crate::filter::classify_and_filter(raw_files),
    }))
}

#[derive(Debug, Deserialize, Clone)]
pub struct FileRenameItem {
    pub index: usize,
    #[serde(default)]
    pub old_path: String,
    pub new_path: String,
}

#[derive(Deserialize)]
pub struct CommitDownloadReq {
    pub engine: String,
    pub task_id: String,
    pub url: Option<String>,
    pub save_path: Option<String>,
    pub selected_indices: Vec<usize>,
    #[serde(default)]
    pub all_indices: Vec<usize>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub renames: Vec<FileRenameItem>,
}

/// 迅雷同款第二步：按用户勾选与重命名的文件配置启动下载
pub async fn commit_download(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<CommitDownloadReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let save_path = resolve_user_save_path(&core, &user, req.save_path.as_deref())?;
    if req.task_id == "direct" {
        let u = req.url.ok_or_else(|| AppError::BadRequest("缺少直链地址".into()))?;
        let filename = req.renames.first()
            .and_then(|r| sanitize_single_segment(&r.new_path))
            .or_else(|| req.title.as_deref().and_then(sanitize_single_segment));
        return add_task(user, State(core), State(hub), Json(AddDownloadReq {
            engine: req.engine,
            url: u,
            save_path: save_path.clone(),
            filename,
        })).await;
    }
    if req.engine == "xunlei" && req.task_id.starts_with("xl_res_") {
        let custom_title = req.renames.first()
            .and_then(|r| sanitize_single_segment(&r.new_path))
            .or_else(|| req.title.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from));
        hub.xunlei()?.commit_selected(
            &req.task_id,
            &req.selected_indices,
            save_path.as_deref(),
            custom_title.as_deref(),
        ).await?;
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    verify_task_access(&core, &hub, &user, &req.engine, &req.task_id).await?;
    match req.engine.as_str() {
        "qb" => hub.qb()?.commit_selected(
            &req.task_id,
            &req.selected_indices,
            &req.all_indices,
            save_path.as_deref(),
            req.title.as_deref(),
            &req.renames,
        ).await?,
        "aria2" => hub.aria2()?.commit_selected(
            &req.task_id,
            &req.selected_indices,
            save_path.as_deref(),
            &req.renames,
        ).await?,
        "transmission" => hub.transmission()?.commit_selected(
            &req.task_id,
            &req.selected_indices,
            &req.all_indices,
            save_path.as_deref(),
        ).await?,
        _ => return Err(AppError::BadRequest("未知下载引擎".into())),
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub(crate) fn sanitize_rel_path(raw: &str) -> Option<String> {
    let normalized = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." {
            continue;
        }
        if s == ".." || s.contains('\0') {
            return None;
        }
        parts.push(s);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

pub(crate) fn sanitize_single_segment(raw: &str) -> Option<String> {
    let s = raw.replace(['/', '\\', '\0'], " ").trim().to_string();
    if s.is_empty() || s == "." || s == ".." {
        None
    } else {
        Some(s)
    }
}

fn normalize_download_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() > 10 && trimmed[..10].eq_ignore_ascii_case("thunder://")
        && let Some(bytes) = decode_base64(&trimmed[10..])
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

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut buf = 0u32;
    let mut bits = 0u8;
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    for b in input.bytes() {
        if matches!(b, b' ' | b'\r' | b'\n' | b'\t' | b'=') {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn decode_percent(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16))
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

/// 获取合集任务内部的全部文件列表（同时自动映射本地文件系统路径，使下载完成后的任意类型文件可直接像文件管理器一样点击打开）
pub async fn list_task_files(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Path((engine, id)): Path<(String, String)>,
) -> Result<Json<Vec<crate::model::TaskFileEntry>>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权查看离线下载".into()));
    }
    verify_task_access(&core, &hub, &user, &engine, &id).await?;
    let mut files = match engine.as_str() {
        "qb" => hub.qb()?.list_files(&id).await?,
        "aria2" => hub.aria2()?.list_files(&id).await?,
        "transmission" => hub.transmission()?.list_files(&id).await?,
        "xunlei" => hub.xunlei()?.list_files(&id).await?,
        _ => return Err(AppError::BadRequest("未知下载引擎".into())),
    };

    let user_canon_root = user_effective_root(&core, &user);
    let mount_roots: Vec<(String, std::path::PathBuf)> = core
        .mounts
        .list_mounts()
        .into_iter()
        .filter_map(|m| m.path.canonicalize().ok().map(|p| (m.name, p)))
        .collect();

    for entry in &mut files {
        let Some(ref dp) = entry.disk_path else {
            continue;
        };
        let Ok(canon_file) = dp.canonicalize() else {
            continue;
        };
        if let Some(ref uroot) = user_canon_root {
            if let Ok(rel) = canon_file.strip_prefix(uroot) {
                entry.local_mount = Some("root".into());
                entry.local_path = Some(rel.to_string_lossy().replace('\\', "/"));
            }
        } else {
            for (m_name, m_root) in &mount_roots {
                if let Ok(rel) = canon_file.strip_prefix(m_root) {
                    entry.local_mount = Some(m_name.clone());
                    entry.local_path = Some(rel.to_string_lossy().replace('\\', "/"));
                    break;
                }
            }
        }
    }

    Ok(Json(files))
}

/// 获取迅雷登录状态（供设置页迅雷账号登录窗口轮询）
pub async fn xunlei_auth_status(
    user: AuthUser,
    State(hub): State<Arc<DownloaderHub>>,
) -> Result<Json<crate::xunlei::XunleiAuthStatus>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可查看迅雷登录状态".into()));
    }
    let xl = hub.xunlei()?;
    Ok(Json(xl.auth_status().await))
}

pub async fn xunlei_logout(
    user: AuthUser,
    State(hub): State<Arc<DownloaderHub>>,
) -> Result<Json<crate::xunlei::XunleiAuthStatus>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可注销迅雷账号".into()));
    }
    let xl = hub.xunlei()?;
    let st = xl.logout().await?;
    Ok(Json(st))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloader_path_within_root_and_display_strip() {
        let base = std::env::temp_dir().join(format!("korafs_dl_test_{}", std::process::id()));
        let alice = base.join("alice");
        let alice2 = base.join("alice_2");
        std::fs::create_dir_all(alice.join("movies")).unwrap();
        std::fs::create_dir_all(&alice2).unwrap();

        assert!(path_within_root(&alice.join("movies"), &alice));
        assert!(path_within_root(&alice.join("movies/new_file.mp4"), &alice));
        assert!(!path_within_root(&base, &alice));
        assert!(!path_within_root(&alice2, &alice));
        assert!(!path_within_root(&alice.join("../alice_2"), &alice));
        assert_eq!(strip_root_display(&alice.join("movies"), &alice), "movies");
        assert_eq!(strip_root_display(&base, &alice), "");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn auto_rename_preserves_extension_and_avoids_double_suffix() {
        assert_eq!(append_engine_suffix("movie.mp4", "aria2"), "movie_aria2.mp4");
        assert_eq!(append_engine_suffix("movie_aria2.mp4", "aria2"), "movie_aria2.mp4");
        assert_eq!(append_engine_suffix("backup.tar.gz", "qb"), "backup_qb.tar.gz");
        assert_eq!(append_engine_suffix("Season01", "transmission"), "Season01_tr");
        assert_eq!(append_engine_suffix("clip.mkv", "xunlei"), "clip_xl.mkv");
    }

    #[test]
    fn smart_engine_routing_matches_protocols() {
        let all = ["qb", "aria2", "transmission", "xunlei"];
        assert_eq!(pick_best_engine_for_url("thunder://QUFodHRwOi8vZXhhbXBsZS5jb20vYS56aXBaWg==", &all).unwrap(), "xunlei");
        assert_eq!(pick_best_engine_for_url("ed2k://|file|a.mkv|123|ABC|/", &all).unwrap(), "xunlei");
        assert_eq!(pick_best_engine_for_url("https://example.com/file.zip", &all).unwrap(), "aria2");
        assert_eq!(pick_best_engine_for_url("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567", &all).unwrap(), "qb");
        assert_eq!(pick_best_engine_for_url("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567", &["transmission", "aria2"]).unwrap(), "transmission");
    }
}
