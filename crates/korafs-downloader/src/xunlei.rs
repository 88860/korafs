use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use korafs_core::{config::XunleiConfig, error::AppError};
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::RwLock;

use crate::common::{build_engine_client, url_encode_component as url_encode};
use crate::model::{is_video_filename, DownloadTask, InspectFile, TaskFileEntry};

#[derive(Clone, Debug)]
struct CachedInspect {
    owner_user_id: i64,
    url: String,
    info_hash: Option<String>,
    title: String,
    file_size: u64,
    file_count: usize,
    created_at: Instant,
}

/// 迅雷（cnk3x/xunlei xlp 本机直装版）客户端
/// 默认监听本机回环 http://127.0.0.1:7070，自动提取 pan-auth 与 device_id，
/// 支持资源解析、选文件提交、进度/速度映射与账号头像/昵称状态读取。
#[derive(Clone)]
pub struct XunleiClient {
    cfg: XunleiConfig,
    client: Client,
    fast_client: Client,
    token_cache: Arc<RwLock<Option<(String, Instant)>>>,
    auth_refresh_lock: Arc<tokio::sync::Mutex<()>>,
    device_id_cache: Arc<RwLock<Option<String>>>,
    download_dir_cache: Arc<RwLock<Option<String>>>,
    inspect_cache: Arc<RwLock<HashMap<String, CachedInspect>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XunleiAuthStatus {
    pub reachable: bool,
    pub logged_in: bool,
    pub account: Option<String>,
    pub avatar: Option<String>,
    pub vip_label: Option<String>,
    pub daily_limit: Option<String>,
    pub message: String,
    pub ui_proxy_path: String,
}

impl XunleiClient {
    pub fn new(cfg: XunleiConfig) -> Self {
        let base_url = {
            let u = cfg.url.trim().trim_end_matches('/');
            if u.is_empty() { "http://127.0.0.1:7070" } else { u }
        };
        let client = build_engine_client(base_url, 12, 3, true);
        let fast_client = build_engine_client(base_url, 10, 3, true);
        Self {
            cfg,
            client,
            fast_client,
            token_cache: Arc::new(RwLock::new(None)),
            auth_refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
            device_id_cache: Arc::new(RwLock::new(None)),
            download_dir_cache: Arc::new(RwLock::new(None)),
            inspect_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub(crate) fn base_url(&self) -> String {
        let u = self.cfg.url.trim().trim_end_matches('/');
        if u.is_empty() {
            "http://127.0.0.1:7070".into()
        } else {
            u.to_string()
        }
    }

    pub async fn inspected_info_hash(&self, task_id: &str) -> Option<String> {
        self.inspect_cache
            .read()
            .await
            .get(task_id)
            .and_then(|c| c.info_hash.clone())
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder, pan_auth: Option<&str>) -> reqwest::RequestBuilder {
        let req = if !self.cfg.username.trim().is_empty() {
            req.basic_auth(self.cfg.username.trim(), Some(self.cfg.password.as_str()))
        } else {
            req
        };
        if let Some(tok) = pan_auth.filter(|s| !s.is_empty()) {
            req.header("pan-auth", tok)
        } else {
            req
        }
    }

    fn pan_api_base(&self) -> String {
        format!("{}/webman/3rdparty/pan-xunlei-com/index.cgi", self.base_url())
    }

    /// 从迅雷 Web 入口 HTML 自动提取 `uiauth` 签发令牌（单飞刷新，缓存 8 分钟）
    async fn get_pan_auth(&self) -> Option<String> {
        {
            let guard = self.token_cache.read().await;
            if let Some((tok, at)) = guard.as_ref()
                && at.elapsed() < Duration::from_secs(480)
            {
                return Some(tok.clone());
            }
        }
        let _refresh = self.auth_refresh_lock.lock().await;
        {
            let guard = self.token_cache.read().await;
            if let Some((tok, at)) = guard.as_ref()
                && at.elapsed() < Duration::from_secs(480)
            {
                return Some(tok.clone());
            }
        }
        let url = format!("{}/", self.pan_api_base());
        let resp = self.apply_auth(self.fast_client.get(&url), None).send().await.ok()?;
        let body = resp.text().await.ok()?;
        static UIAUTH_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let re = UIAUTH_RE.get_or_init(|| {
            Regex::new(r#"function\s+uiauth\s*\([^)]*\)\s*\{\s*return\s*["']([^"']+)["']"#).unwrap()
        });
        if let Some(cap) = re.captures(&body)
            && let Some(m) = cap.get(1)
        {
            let tok = m.as_str().trim().to_string();
            if !tok.is_empty() {
                *self.token_cache.write().await = Some((tok.clone(), Instant::now()));
                return Some(tok);
            }
        }
        None
    }

    async fn invalidate_token_if_matches(&self, failed_tok: Option<&str>) {
        let _refresh = self.auth_refresh_lock.lock().await;
        let mut guard = self.token_cache.write().await;
        let should_clear = match (guard.as_ref(), failed_tok) {
            (Some((cur, _)), Some(failed)) => cur == failed,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if should_clear {
            *guard = None;
        }
    }

    /// 调用 POST /device/info/watch 获取设备、用户信息、下载目录与每日限额
    /// 返回 (Some(json), false) 表示已登录；(None, true) 表示服务可达但明确未登录 (HTTP 402)
    async fn watch_device_info_ex(&self, pan_auth: Option<&str>) -> (Option<Value>, bool) {
        let url = match pan_auth {
            Some(tok) if !tok.is_empty() => format!(
                "{}/device/info/watch?pan_auth={}&device_space=",
                self.pan_api_base(),
                url_encode(tok)
            ),
            _ => format!("{}/device/info/watch", self.pan_api_base()),
        };
        let Ok(resp) = self
            .apply_auth(self.fast_client.post(&url).json(&json!({})), pan_auth)
            .send()
            .await
        else {
            return (None, false);
        };
        if resp.status().as_u16() == 402 {
            // 未登录或会话已注销，仅在缓存仍等于当前失败 token 时清理
            self.invalidate_token_if_matches(pan_auth).await;
            return (None, true);
        }
        if !resp.status().is_success() {
            return (None, false);
        }
        let Ok(val) = resp.json::<Value>().await else {
            return (None, false);
        };
        if let Some(target) = val["target"]
            .as_str()
            .or_else(|| val["device_id"].as_str())
            .or_else(|| val["space"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *self.device_id_cache.write().await = Some(target.to_string());
        }
        if let Some(dl_path) = val["downloads"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|d| d["path"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *self.download_dir_cache.write().await = Some(dl_path.to_string());
        }
        (Some(val), false)
    }

    /// 获取迅雷设备 ID（space / target）
    async fn get_device_id(&self, pan_auth: Option<&str>) -> Option<String> {
        {
            let guard = self.device_id_cache.read().await;
            if let Some(id) = guard.as_ref() {
                return Some(id.clone());
            }
        }
        let _ = self.watch_device_info_ex(pan_auth).await.0;
        self.device_id_cache.read().await.clone()
    }

    /// 获取迅雷默认下载挂载路径（如 "/data/"）
    async fn get_download_dir(&self, pan_auth: Option<&str>) -> Option<String> {
        {
            let guard = self.download_dir_cache.read().await;
            if let Some(dir) = guard.as_ref() {
                return Some(dir.clone());
            }
        }
        let _ = self.watch_device_info_ex(pan_auth).await.0;
        self.download_dir_cache.read().await.clone()
    }

    pub async fn test_connection(&self) -> Result<String, String> {
        let url = format!("{}/", self.base_url());
        let resp = self
            .apply_auth(self.fast_client.get(&url), None)
            .send()
            .await
            .map_err(|e| format!("迅雷服务未连接 ({url}): {e}"))?;
        if resp.status().is_success() || resp.status().as_u16() == 401 || resp.status().is_redirection() {
            Ok("迅雷".into())
        } else {
            Err(format!("迅雷服务返回 HTTP {}", resp.status()))
        }
    }

    /// 检查迅雷登录状态、用户头像、昵称与会员标识
    pub async fn auth_status(&self) -> XunleiAuthStatus {
        let ui_proxy_path = "/api/v1/downloads/xunlei/ui/".to_string();
        let pan_auth = self.get_pan_auth().await;
        let tok_ref = pan_auth.as_deref();
        let qs = tok_ref
            .map(|t| format!("?pan_auth={}&device_space=", url_encode(t)))
            .unwrap_or_default();

        let mut reachable = pan_auth.is_some();
        let mut account: Option<String> = None;
        let mut avatar: Option<String> = None;
        let mut vip_label: Option<String> = None;
        let daily_limit: Option<String> = None;
        let mut logged_in = false;

        // 1. 优先调用 POST /device/info/watch（真实固件唯一完整的用户/头像/VIP/目录/限额接口）
        let (watch_val, explicit_not_login) = self.watch_device_info_ex(tok_ref).await;
        if explicit_not_login {
            reachable = true;
        }
        if let Some(val) = watch_val {
            reachable = true;
            account = extract_user_name(&val);
            avatar = extract_user_avatar(&val);
            vip_label = extract_vip_label(&val);
            if is_logged_in_payload(&val, account.is_some()) {
                logged_in = true;
            }
        }

        // 2. 兼容旧版固件：仅当非明确 402 未登录且 watch 未返回用户信息时兜底探测 /drive/v1/user
        if !explicit_not_login && (!logged_in || account.is_none()) {
            let fallback_urls = [
                format!("{}/drive/v1/user{}", self.pan_api_base(), qs),
                format!("{}/drive/v1/user/info{}", self.pan_api_base(), qs),
            ];
            for u in &fallback_urls {
                if let Ok(resp) = self.apply_auth(self.fast_client.get(u), tok_ref).send().await {
                    if resp.status().as_u16() < 500 {
                        reachable = true;
                    }
                    if resp.status().is_success()
                        && let Ok(val) = resp.json::<Value>().await
                    {
                        if account.is_none() {
                            account = extract_user_name(&val);
                        }
                        if avatar.is_none() {
                            avatar = extract_user_avatar(&val);
                        }
                        if vip_label.is_none() {
                            vip_label = extract_vip_label(&val);
                        }
                        if is_logged_in_payload(&val, account.is_some()) {
                            logged_in = true;
                            break;
                        }
                    }
                }
            }
        }

        // 3. 若上述接口均未连通，优先探测免登录探针 /device/now，再兜底根地址
        if !reachable {
            let now_url = format!("{}/device/now{}", self.pan_api_base(), qs);
            if let Ok(resp) = self.apply_auth(self.fast_client.get(&now_url), tok_ref).send().await
                && resp.status().as_u16() < 500
            {
                reachable = true;
            } else if let Ok(resp) = self.apply_auth(self.fast_client.get(format!("{}/", self.base_url())), None).send().await
                && resp.status().as_u16() < 500
            {
                reachable = true;
            }
        }

        if logged_in {
            return XunleiAuthStatus {
                reachable: true,
                logged_in: true,
                account,
                avatar,
                vip_label,
                daily_limit,
                message: "已登录".into(),
                ui_proxy_path,
            };
        }

        XunleiAuthStatus {
            reachable,
            logged_in: false,
            account: None,
            avatar: None,
            vip_label: None,
            daily_limit: None,
            message: if reachable {
                "请使用手机迅雷扫码登录".into()
            } else {
                "迅雷服务未启动".into()
            },
            ui_proxy_path,
        }
    }

    /// 递归解析（或按需创建）迅雷下载目录对应的 parent_folder_id；若指定隔离目录无法映射到迅雷根之下则严格 fail-closed
    async fn resolve_parent_folder_id(
        &self,
        pan_auth: Option<&str>,
        device_id: &str,
        save_path: Option<&str>,
    ) -> Result<String, AppError> {
        let filters = "%7B%22kind%22%3A%7B%22eq%22%3A%22drive%23folder%22%7D%7D";

        // 先获取根目录列表拿默认挂载根目录 ID
        let root_url = self.pan_url(
            "/drive/v1/files",
            &format!("space={}&limit=200&filters={}&page_token=", url_encode(device_id), filters),
            pan_auth,
        );
        let resp = self
            .apply_auth(self.client.get(&root_url), pan_auth)
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("获取迅雷下载目录失败: {e}")))?;
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!(
                "获取迅雷下载目录失败 (HTTP {})",
                resp.status().as_u16()
            )));
        }
        let val = resp
            .json::<Value>()
            .await
            .map_err(|e| AppError::BadRequest(format!("解析迅雷下载目录响应失败: {e}")))?;
        let mut parent_id = val["files"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|f| f["id"].as_str())
            .map(String::from)
            .ok_or_else(|| AppError::BadRequest("未找到迅雷默认存储目录".into()))?;

        // 计算相对于默认保存目录的子目录路径（绝对路径若不在迅雷挂载根内，严禁静默回落全局根目录）
        let rel_sub: Option<String> = if let Some(sp) = save_path.map(str::trim).filter(|s| !s.is_empty()) {
            let def_raw = self.cfg.save_path.trim().trim_end_matches('/');
            let def_canon = if !def_raw.is_empty() {
                tokio::fs::canonicalize(def_raw)
                    .await
                    .map(|p| p.to_string_lossy().trim_end_matches('/').to_string())
                    .unwrap_or_else(|_| def_raw.to_string())
            } else {
                String::new()
            };
            let sp_clean = sp.trim_end_matches('/');
            let matches_def = |base: &str| {
                !base.is_empty() && (sp_clean == base || sp_clean.starts_with(&format!("{base}/")))
            };
            if matches_def(def_raw) {
                (sp_clean != def_raw).then(|| sp_clean[def_raw.len() + 1..].to_string())
            } else if matches_def(&def_canon) {
                (sp_clean != def_canon).then(|| sp_clean[def_canon.len() + 1..].to_string())
            } else if !sp_clean.starts_with('/') {
                Some(sp_clean.to_string())
            } else {
                return Err(AppError::Forbidden("迅雷下载目录超出其允许的存储根范围".into()));
            }
        } else {
            None
        };

        if let Some(sub) = rel_sub {
            for seg in sub.split('/').map(str::trim).filter(|s| !s.is_empty() && *s != "." && *s != "..") {
                let list_url = self.pan_url(
                    "/drive/v1/files",
                    &format!(
                        "space={}&limit=200&filters={}&page_token=&parent_id={}",
                        url_encode(device_id),
                        filters,
                        url_encode(&parent_id)
                    ),
                    pan_auth,
                );
                let mut found: Option<String> = None;
                if let Ok(r) = self.apply_auth(self.client.get(&list_url), pan_auth).send().await
                    && r.status().is_success()
                    && let Ok(v) = r.json::<Value>().await
                    && let Some(files) = v["files"].as_array()
                {
                    for f in files {
                        if f["name"].as_str() == Some(seg)
                            && let Some(id) = f["id"].as_str()
                        {
                            found = Some(id.to_string());
                            break;
                        }
                    }
                }
                if let Some(id) = found {
                    parent_id = id;
                } else {
                    let create_url = format!(
                        "{}/drive/v1/files?{}",
                        self.pan_api_base(),
                        pan_auth
                            .map(|t| format!("pan_auth={}&device_space=", url_encode(t)))
                            .unwrap_or_default()
                    );
                    let create_body = json!({
                        "parent_id": parent_id,
                        "name": seg,
                        "space": device_id,
                        "kind": "drive#folder"
                    });
                    let cr = self
                        .apply_auth(self.client.post(&create_url).json(&create_body), pan_auth)
                        .send()
                        .await
                        .map_err(|e| AppError::BadRequest(format!("创建迅雷子目录失败: {e}")))?;
                    if !cr.status().is_success() {
                        return Err(AppError::BadRequest(format!(
                            "无法创建迅雷目标子目录 '{seg}' (HTTP {})",
                            cr.status().as_u16()
                        )));
                    }
                    let cv = cr
                        .json::<Value>()
                        .await
                        .map_err(|e| AppError::BadRequest(format!("解析迅雷子目录响应失败: {e}")))?;
                    let new_id = cv["file"]["id"]
                        .as_str()
                        .or_else(|| cv["id"].as_str())
                        .ok_or_else(|| AppError::BadRequest(format!("创建迅雷子目录 '{seg}' 未返回目录 ID")))?;
                    parent_id = new_id.to_string();
                }
            }
        }
        Ok(parent_id)
    }

    /// 注销迅雷账号并清空本地缓存与会话态
    pub async fn logout(&self) -> Result<XunleiAuthStatus, AppError> {
        let pan_auth = self.get_pan_auth().await;
        let tok_ref = pan_auth.as_deref();
        let qs = tok_ref
            .map(|t| format!("?pan_auth={}&device_space=", url_encode(t)))
            .unwrap_or_default();

        let logout_urls = [
            format!("{}/auth/signout{}", self.pan_api_base(), qs),
            format!("{}/drive/v1/user/logout{}", self.pan_api_base(), qs),
        ];
        let mut saw_402 = false;
        let mut api_logged_out = false;
        for u in &logout_urls {
            // POST /auth/signout 实测耗时 3-4 秒，使用 12 秒超时的 client 避免提前断开
            if let Ok(resp) = self
                .apply_auth(self.client.post(u).json(&json!({})), tok_ref)
                .send()
                .await
            {
                if resp.status().is_success() {
                    api_logged_out = true;
                    break;
                } else if resp.status().as_u16() == 402 {
                    saw_402 = true;
                }
            }
        }

        // 清空内存令牌与设备缓存
        *self.token_cache.write().await = None;
        *self.device_id_cache.write().await = None;
        *self.download_dir_cache.write().await = None;
        self.inspect_cache.write().await.clear();

        // 若本机托管了迅雷数据目录，尝试清理 .drive 中的登录会话文件（保留下载文件）
        let xl_drive_dir = crate::provision::state_root().join("xunlei").join(".drive");
        let _ = tokio::task::spawn_blocking(move || {
            if xl_drive_dir.exists() {
                for fname in ["token", "session", "user.json", "account.json", "auth.json"] {
                    let p = xl_drive_dir.join(fname);
                    if p.exists() {
                        let _ = std::fs::remove_file(p);
                    }
                }
            }
        })
        .await;

        // 若固件 API 返回 402 且实测仍处于登录态，如实提示在迅雷面板/手机 App 中退出
        if !api_logged_out && saw_402 {
            let st = self.auth_status().await;
            if st.logged_in {
                return Err(AppError::BadRequest(
                    "迅雷固件限制了 API 注销（HTTP 402），请在迅雷面板或手机 App 中退出登录".into(),
                ));
            }
        }

        Ok(XunleiAuthStatus {
            reachable: true,
            logged_in: false,
            account: None,
            avatar: None,
            vip_label: None,
            daily_limit: None,
            message: "未登录".into(),
            ui_proxy_path: "/api/v1/downloads/xunlei/ui/".into(),
        })
    }

    async fn resolve_resource_raw(&self, pan_auth: Option<&str>, uri: &str) -> Option<Value> {
        let url = match pan_auth {
            Some(tok) if !tok.is_empty() => format!(
                "{}/drive/v1/resource/list?pan_auth={}&device_space=",
                self.pan_api_base(),
                url_encode(tok)
            ),
            _ => format!("{}/drive/v1/resource/list", self.pan_api_base()),
        };
        let resp = self
            .apply_auth(self.client.post(&url).json(&json!({ "urls": uri })), pan_auth)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let val = resp.json::<Value>().await.ok()?;
        val["list"]["resources"].as_array().and_then(|a| a.first()).cloned()
    }

    /// 操作前统一校验迅雷登录态：未登录时直接提示「请先登录迅雷账号」
    async fn ensure_logged_in(&self) -> Result<Option<String>, AppError> {
        let pan_auth = self.get_pan_auth().await;
        let tok_ref = pan_auth.as_deref();
        let (watch_val, explicit_not_login) = self.watch_device_info_ex(tok_ref).await;
        if explicit_not_login {
            return Err(AppError::BadRequest("请先登录迅雷账号".into()));
        }
        if let Some(val) = watch_val {
            let logged = extract_user_name(&val).is_some()
                || val["user"]["id"].as_str().is_some_and(|s| !s.is_empty())
                || val["logged_in"].as_bool() == Some(true)
                || val["is_login"].as_bool() == Some(true)
                || val["uid"].as_str().is_some_and(|s| !s.is_empty());
            if logged {
                return Ok(pan_auth);
            }
            return Err(AppError::BadRequest("请先登录迅雷账号".into()));
        }
        let st = self.auth_status().await;
        if !st.reachable {
            return Err(AppError::Internal("迅雷服务未连接，请先在设置中启动迅雷".into()));
        }
        if !st.logged_in {
            return Err(AppError::BadRequest("请先登录迅雷账号".into()));
        }
        Ok(pan_auth)
    }

    fn pan_url(&self, path: &str, query: &str, pan_auth: Option<&str>) -> String {
        let auth_part = pan_auth.map(|t| format!("pan_auth={}&device_space=", url_encode(t)));
        let base = self.pan_api_base();
        match (query.is_empty(), auth_part) {
            (true, None) => format!("{base}{path}"),
            (true, Some(a)) => format!("{base}{path}?{a}"),
            (false, None) => format!("{base}{path}?{query}"),
            (false, Some(a)) => format!("{base}{path}?{query}&{a}"),
        }
    }

    async fn store_inspect_cache(
        &self,
        owner_user_id: i64,
        url: String,
        title: String,
        file_size: u64,
        file_count: usize,
    ) -> String {
        let task_id = format!("xl_res_{}", uuid::Uuid::new_v4().simple());
        let info_hash = crate::hub::extract_infohash(&url);
        let mut cache = self.inspect_cache.write().await;
        cache.retain(|_, v| v.created_at.elapsed() < Duration::from_secs(900));
        if cache.len() >= 256 {
            let mut by_age: Vec<(String, Instant)> = cache.iter().map(|(k, v)| (k.clone(), v.created_at)).collect();
            by_age.sort_by_key(|(_, at)| *at);
            for (k, _) in by_age.into_iter().take(cache.len() - 255) {
                cache.remove(&k);
            }
        }
        cache.insert(
            task_id.clone(),
            CachedInspect {
                owner_user_id,
                url,
                info_hash,
                title,
                file_size,
                file_count: file_count.max(1),
                created_at: Instant::now(),
            },
        );
        task_id
    }

    fn parse_resource_files(r: &Value) -> Vec<InspectFile> {
        let Some(sub_arr) = r["dir"]["resources"].as_array() else {
            return Vec::new();
        };
        sub_arr
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let name = item["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("file")
                    .to_string();
                InspectFile::new(extract_resource_file_index(item, i), name, parse_u64_any(&item["file_size"]))
            })
            .collect()
    }

    /// 解析任意链接并返回文件清单（用于离线下载界面的资源解析弹窗）
    pub async fn inspect_url(&self, uri: &str, owner_user_id: i64) -> Result<(String, String, Vec<InspectFile>), AppError> {
        let pan_auth = self.ensure_logged_in().await?;
        let normalized = normalize_uri_scheme(uri);
        let trimmed = normalized.as_str();
        let res = self.resolve_resource_raw(pan_auth.as_deref(), trimmed).await;

        let (title, total_size, files) = if let Some(r) = res {
            let title = r["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("xunlei_task")
                .to_string();
            let total_size = parse_u64_any(&r["file_size"]);
            let mut list = Self::parse_resource_files(&r);
            if list.is_empty() {
                list.push(InspectFile::new(0, title.clone(), total_size));
            }
            (title, total_size, list)
        } else {
            let lower = trimmed.to_ascii_lowercase();
            if lower.starts_with("magnet:") || lower.starts_with("ed2k:") || lower.starts_with("thunder:") {
                let auth = self.auth_status().await;
                if !auth.reachable {
                    return Err(AppError::BadRequest("迅雷服务未启动，请先在设置中启用".into()));
                }
                if !auth.logged_in {
                    return Err(AppError::BadRequest("迅雷尚未登录，请先在设置中扫码登录".into()));
                }
            }
            let fallback_name = crate::hub::extract_candidate_name(trimmed, None)
                .unwrap_or_else(|| "xunlei_task".into());
            (fallback_name.clone(), 0, vec![InspectFile::new(0, fallback_name, 0)])
        };

        let task_id = self
            .store_inspect_cache(owner_user_id, trimmed.to_string(), title.clone(), total_size, files.len())
            .await;
        Ok((task_id, title, files))
    }

    /// 解析 .torrent 种子文件：自动提取 infohash 转磁力，同时读取种子内文件清单
    pub async fn inspect_torrent_bytes(
        &self,
        bytes: &[u8],
        filename: &str,
        owner_user_id: i64,
    ) -> Result<(String, String, Vec<InspectFile>), AppError> {
        let pan_auth = self.ensure_logged_in().await?;
        let parsed = crate::torrent::parse_torrent_metadata(bytes, filename)?;
        if let Some(r) = self.resolve_resource_raw(pan_auth.as_deref(), &parsed.magnet).await {
            let list = Self::parse_resource_files(&r);
            if !list.is_empty() {
                let title = r["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| parsed.title.clone());
                let total_size = parse_u64_any(&r["file_size"]).max(parsed.total_size);
                let task_id = self
                    .store_inspect_cache(owner_user_id, parsed.magnet, title.clone(), total_size, list.len())
                    .await;
                return Ok((task_id, title, list));
            }
        }
        let task_id = self
            .store_inspect_cache(owner_user_id, parsed.magnet, parsed.title.clone(), parsed.total_size, parsed.files.len())
            .await;
        Ok((task_id, parsed.title, parsed.files))
    }

    /// 确认提交已解析的迅雷下载任务（支持勾选子文件索引与重命名）
    pub async fn commit_selected(
        &self,
        task_id: &str,
        selected_indices: &[usize],
        save_path: Option<&str>,
        custom_title: Option<&str>,
        caller_user_id: i64,
        is_admin: bool,
    ) -> Result<(Option<String>, String), AppError> {
        self.ensure_logged_in().await?;
        let cached = {
            let mut cache = self.inspect_cache.write().await;
            let Some(entry) = cache.get(task_id) else {
                return Err(AppError::BadRequest("解析记录已过期，请重新解析".into()));
            };
            if !is_admin && entry.owner_user_id != caller_user_id {
                return Err(AppError::Forbidden("无权提交其他用户的解析任务".into()));
            }
            cache
                .remove(task_id)
                .ok_or_else(|| AppError::BadRequest("解析记录已过期，请重新解析".into()))?
        };
        let name = custom_title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&cached.title);
        let sub_idx = if cached.file_count <= 1 {
            String::new()
        } else if selected_indices.is_empty() {
            format!("0-{}", cached.file_count.saturating_sub(1))
        } else {
            selected_indices
                .iter()
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        self.submit_task_internal(
            &cached.url,
            name,
            cached.file_size,
            cached.file_count,
            &sub_idx,
            save_path,
        )
        .await?;
        let hash = cached
            .info_hash
            .or_else(|| crate::hub::extract_infohash(&cached.url));
        Ok((hash, name.to_string()))
    }

    pub async fn add_torrent_bytes(
        &self,
        bytes: &[u8],
        filename: &str,
        save_path: Option<&str>,
        override_name: Option<&str>,
    ) -> Result<(Option<String>, String), AppError> {
        let parsed = crate::torrent::parse_torrent_metadata(bytes, filename)?;
        let eff_name = override_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&parsed.title);
        self.add_with_name(&parsed.magnet, save_path, Some(eff_name)).await
    }

    async fn fetch_tasks_json(&self) -> Result<Vec<Value>, AppError> {
        let mut pan_auth = self.get_pan_auth().await;
        if pan_auth.is_none() {
            return Err(AppError::BadRequest("迅雷鉴权令牌获取超时".into()));
        }
        let filters = url_encode(
            r#"{"phase":{"in":"PHASE_TYPE_PENDING,PHASE_TYPE_RUNNING,PHASE_TYPE_PAUSED,PHASE_TYPE_ERROR,PHASE_TYPE_COMPLETE"},"type":{"in":"user#download-url,user#download"}}"#,
        );
        let mut auth_retried = false;
        loop {
            let tok_ref = pan_auth.as_deref();
            let device_id = self.get_device_id(tok_ref).await.unwrap_or_default();

            let mut all_tasks = Vec::new();
            let mut page_token = String::new();
            let mut primary_ok = false;
            let mut page_failed = false;
            let mut saw_auth_err = false;
            let mut explicit_402 = false;
            for _ in 0..20 {
                let mut q = if !device_id.is_empty() {
                    format!("space={}&limit=100&filters={}", url_encode(&device_id), filters)
                } else {
                    format!("type=user%23download-url&limit=100&filters={}", filters)
                };
                if !page_token.is_empty() {
                    q.push_str(&format!("&page_token={}", url_encode(&page_token)));
                }
                let ep = self.pan_url("/drive/v1/tasks", &q, tok_ref);
                let Ok(resp) = self.apply_auth(self.fast_client.get(&ep), tok_ref).send().await else {
                    page_failed = true;
                    break;
                };
                let code = resp.status().as_u16();
                if code == 401 || code == 402 {
                    saw_auth_err = true;
                    explicit_402 = code == 402;
                    break;
                }
                if !resp.status().is_success() {
                    page_failed = true;
                    break;
                }
                let Ok(val) = resp.json::<Value>().await else {
                    page_failed = true;
                    break;
                };
                primary_ok = true;
                if let Some(arr) = val["tasks"]
                    .as_array()
                    .or_else(|| val["data"].as_array())
                    .or_else(|| val.as_array())
                {
                    all_tasks.extend(arr.iter().cloned());
                }
                let next = val["next_page_token"].as_str().unwrap_or("").trim();
                if next.is_empty() {
                    break;
                }
                page_token = next.to_string();
            }
            if saw_auth_err && !auth_retried {
                auth_retried = true;
                self.invalidate_token_if_matches(tok_ref).await;
                pan_auth = self.get_pan_auth().await;
                if pan_auth.is_none() {
                    return Err(AppError::BadRequest("迅雷鉴权令牌刷新超时".into()));
                }
                continue;
            }
            if saw_auth_err && explicit_402 && auth_retried && pan_auth.is_some() {
                return Ok(Vec::new());
            }
            if primary_ok && page_failed {
                return Err(AppError::BadRequest("迅雷任务分页拉取不完整".into()));
            }
            if primary_ok {
                if let Some(sp) = all_tasks
                    .iter()
                    .filter_map(|t| t["space"].as_str())
                    .map(str::trim)
                    .find(|s| s.starts_with("device_id#"))
                {
                    *self.device_id_cache.write().await = Some(sp.to_string());
                }
                return Ok(all_tasks);
            }

            // 兼容旧版固件回退
            let fallback_ep = self.pan_url("/drive/v1/tasks", "type=user%23download&limit=100", tok_ref);
            if let Ok(resp) = self.apply_auth(self.fast_client.get(&fallback_ep), tok_ref).send().await {
                if resp.status().as_u16() == 402 && auth_retried && pan_auth.is_some() {
                    return Ok(Vec::new());
                }
                if resp.status().is_success()
                    && let Ok(val) = resp.json::<Value>().await
                    && let Some(arr) = val["tasks"]
                        .as_array()
                        .or_else(|| val["data"].as_array())
                        .or_else(|| val.as_array())
                {
                    return Ok(arr.clone());
                }
            }
            return Err(AppError::BadRequest("迅雷任务列表拉取失败".into()));
        }
    }

    pub async fn list(&self) -> Result<Vec<DownloadTask>, AppError> {
        let items = self.fetch_tasks_json().await?;
        let mut out = Vec::with_capacity(items.len());
        for v in items {
            if matches!(
                v["type"].as_str(),
                Some("event-deletion" | "user#runner" | "collection")
            ) {
                continue;
            }
            let id = v["id"]
                .as_str()
                .map(String::from)
                .or_else(|| v["id"].as_i64().map(|n| n.to_string()))
                .unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            let name = v["name"]
                .as_str()
                .or_else(|| v["file_name"].as_str())
                .unwrap_or(&id)
                .to_string();
            let raw_phase = v["phase"]
                .as_str()
                .or_else(|| v["status"].as_str())
                .unwrap_or("");
            let mut status = map_phase(raw_phase);
            if status != "completed"
                && status != "error"
                && let Some(spec_str) = v["params"]["spec"].as_str()
                && let Ok(spec_val) = serde_json::from_str::<Value>(spec_str)
                && spec_val["phase"].as_str() == Some("pause")
            {
                status = "paused".into();
            }

            let total_size = parse_u64_any(&v["file_size"])
                .max(parse_u64_any(&v["params"]["file_size"]))
                .max(parse_u64_any(&v["params"]["total_file_size"]))
                .max(parse_u64_any(&v["size"]));

            let explicit_done = parse_u64_any(&v["params"]["checked_size"])
                .max(parse_u64_any(&v["completed_size"]))
                .max(parse_u64_any(&v["params"]["downloaded_size"]))
                .max(parse_u64_any(&v["params"]["down_size"]))
                .max(parse_u64_any(&v["params"]["finish_size"]))
                .max(parse_u64_any(&v["params"]["completed_size"]));

            let raw_dl_speed = parse_u64_any(&v["params"]["speed"])
                .max(parse_u64_any(&v["params"]["down_speed"]))
                .max(parse_u64_any(&v["params"]["download_speed"]))
                .max(parse_u64_any(&v["speed"]))
                .max(parse_u64_any(&v["dl_speed"]));
            let raw_ul_speed = parse_u64_any(&v["params"]["upload_speed"])
                .max(parse_u64_any(&v["params"]["up_speed"]))
                .max(parse_u64_any(&v["ul_speed"]));

            let raw_prog = parse_f64_any(&v["progress"]).max(parse_f64_any(&v["params"]["progress"]));
            let mut progress = if explicit_done > 0 && total_size > 0 {
                (explicit_done as f64 / total_size as f64 * 100.0).clamp(0.0, 100.0)
            } else if raw_prog > 0.0 {
                raw_prog.clamp(0.0, 100.0)
            } else {
                0.0
            };
            finalize_xunlei_status_progress(
                &mut status,
                &mut progress,
                total_size,
                explicit_done,
                raw_dl_speed,
            );

            let completed_size = if explicit_done > 0 {
                explicit_done.min(if total_size > 0 { total_size } else { explicit_done })
            } else if status == "completed" {
                total_size
            } else if total_size > 0 {
                ((total_size as f64) * (progress / 100.0)) as u64
            } else {
                0
            };

            // 迅雷已完成/暂停/校验收尾任务仍可能残留末次 params.speed，仅在下载中保留实时速率
            let dl_speed = if status == "downloading" { raw_dl_speed } else { 0 };
            let ul_speed = if status == "downloading" { raw_ul_speed } else { 0 };

            // 保留隔离账号的真实子目录路径，仅将迅雷虚拟前缀重映射到托管目录
            let raw_save = v["params"]["real_path"]
                .as_str()
                .or_else(|| v["save_path"].as_str())
                .unwrap_or("")
                .trim();
            let cfg_save = self.cfg.save_path.trim().trim_end_matches('/');
            let save_path = if !cfg_save.is_empty() {
                if raw_save.is_empty() {
                    cfg_save.to_string()
                } else if raw_save == cfg_save || raw_save.starts_with(&format!("{cfg_save}/")) {
                    raw_save.to_string()
                } else if let Some(sub) = raw_save
                    .strip_prefix("/downloads/")
                    .or_else(|| raw_save.strip_prefix("/xunlei/"))
                {
                    let sub_clean = sub.trim_start_matches('/');
                    if sub_clean.is_empty() {
                        cfg_save.to_string()
                    } else {
                        format!("{cfg_save}/{sub_clean}")
                    }
                } else if raw_save == "/downloads" || raw_save == "/xunlei" {
                    cfg_save.to_string()
                } else {
                    raw_save.to_string()
                }
            } else {
                raw_save.to_string()
            };

            let created_at = v["created_time"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp_millis())
                .or_else(|| v["created_at"].as_i64())
                .unwrap_or(0);

            let error_message = if status == "error" {
                [
                    v["message"].as_str(),
                    v["error_description"].as_str(),
                    v["params"]["message"].as_str(),
                    v["params"]["error_msg"].as_str(),
                    v["params"]["err_msg"].as_str(),
                ]
                .into_iter()
                .flatten()
                .map(str::trim)
                .find(|s| !s.is_empty())
                .map(String::from)
            } else {
                None
            };

            let info_hash = v["params"]["url"]
                .as_str()
                .and_then(crate::hub::extract_infohash)
                .or_else(|| v["params"]["origin_url"].as_str().and_then(crate::hub::extract_infohash))
                .or_else(|| v["url"].as_str().and_then(crate::hub::extract_infohash))
                .or_else(|| v["params"]["info_hash"].as_str().and_then(crate::hub::naming::normalize_infohash))
                .or_else(|| v["params"]["bt_hash"].as_str().and_then(crate::hub::naming::normalize_infohash));
            let has_video = is_video_filename(&name)
                || v["mime_type"].as_str().is_some_and(|m| m.starts_with("video/"));
            // 迅雷接口无“最后完整可见”字段，不伪造时间
            let seen_complete = None;
            out.push(DownloadTask {
                id,
                engine: "xunlei".into(),
                name,
                status,
                progress,
                total_size,
                completed_size,
                dl_speed,
                ul_speed,
                save_path,
                has_video,
                created_at,
                seen_complete,
                error_message,
                info_hash,
            });
        }
        Ok(out)
    }

    pub async fn add_with_name(
        &self,
        uri: &str,
        save_path: Option<&str>,
        custom_name: Option<&str>,
    ) -> Result<(Option<String>, String), AppError> {
        let pan_auth = self.ensure_logged_in().await?;
        let normalized = normalize_uri_scheme(uri);
        let trimmed = normalized.as_str();
        let res = self.resolve_resource_raw(pan_auth.as_deref(), trimmed).await;

        let (name, file_size, file_count, sub_idx) = if let Some(r) = res {
            let resolved_name = custom_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| r["name"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
                .unwrap_or_else(|| crate::hub::extract_candidate_name(trimmed, None).unwrap_or_else(|| "xunlei_task".into()));
            let fsize = parse_u64_any(&r["file_size"]);
            let fcount = (parse_u64_any(&r["file_count"]) as usize).max(1);
            let sub = if fcount <= 1 {
                String::new()
            } else {
                let mut max_idx = 0usize;
                if let Some(arr) = r["dir"]["resources"].as_array() {
                    for (i, item) in arr.iter().enumerate() {
                        let idx = extract_resource_file_index(item, i);
                        if idx > max_idx {
                            max_idx = idx;
                        }
                    }
                    if max_idx == 0 && arr.len() > 1 {
                        max_idx = arr.len() - 1;
                    }
                } else {
                    max_idx = fcount.saturating_sub(1);
                }
                format!("0-{max_idx}")
            };
            (resolved_name, fsize, fcount, sub)
        } else {
            let fallback_name = custom_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| crate::hub::extract_candidate_name(trimmed, None).unwrap_or_else(|| "xunlei_task".into()));
            (fallback_name, 0, 1, String::new())
        };

        self.submit_task_internal(trimmed, &name, file_size, file_count, &sub_idx, save_path)
            .await?;
        Ok((crate::hub::extract_infohash(trimmed), name))
    }

    /// 对 HTTP/HTTPS 公网直链尝试 HEAD / Range 探测文件大小（严格 SSRF 校验 + 禁止跳转）
    async fn probe_http_content_length(&self, uri: &str) -> u64 {
        if !crate::hub::naming::is_public_probe_url(uri) {
            return 0;
        }
        let client = crate::hub::naming::shared_probe_client();
        if let Ok(resp) = client.head(uri).send().await
            && !resp.status().is_redirection()
            && let Some(cl) = resp
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
            && cl > 0
        {
            return cl;
        }
        if let Ok(resp) = client
            .get(uri)
            .header(reqwest::header::RANGE, "bytes=0-0")
            .send()
            .await
            && !resp.status().is_redirection()
            && let Some(cr) = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
            && let Some(total) = cr.rsplit('/').next().and_then(|s| s.trim().parse::<u64>().ok())
            && total > 0
        {
            return total;
        }
        0
    }

    async fn submit_task_internal(
        &self,
        uri: &str,
        name: &str,
        file_size: u64,
        file_count: usize,
        sub_file_index: &str,
        save_path: Option<&str>,
    ) -> Result<(), AppError> {
        let pan_auth = self.get_pan_auth().await;
        let tok_ref = pan_auth.as_deref();
        let download_dir = self.get_download_dir(tok_ref).await;
        let device_id = self.get_device_id(tok_ref).await.unwrap_or_default();
        let has_scoped_save = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|sp| {
                let def = self.cfg.save_path.trim().trim_end_matches('/');
                sp.trim_end_matches('/') != def
            });
        let parent_folder_id = if !device_id.is_empty() {
            match self.resolve_parent_folder_id(tok_ref, &device_id, save_path).await {
                Ok(id) => id,
                Err(e) if has_scoped_save => return Err(e),
                Err(_) => String::new(),
            }
        } else if has_scoped_save {
            return Err(AppError::Forbidden("迅雷设备未就绪，无法解析指定隔离目录".into()));
        } else {
            String::new()
        };

        let effective_size = if file_size > 0 {
            file_size
        } else {
            self.probe_http_content_length(uri).await
        };

        let cfg_save = self.cfg.save_path.trim();
        let fallback_dir = if !cfg_save.is_empty() {
            if cfg_save.ends_with('/') { cfg_save.to_string() } else { format!("{cfg_save}/") }
        } else {
            "/data/".to_string()
        };
        let target = if !device_id.is_empty() {
            device_id.clone()
        } else {
            download_dir
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback_dir)
        };

        // params 严格保持 map[string]string（所有值均为字符串，避免固件反序列化 500）
        let mut params = serde_json::Map::new();
        params.insert("url".into(), Value::String(uri.to_string()));
        params.insert("target".into(), Value::String(target));
        params.insert("name".into(), Value::String(name.to_string()));
        params.insert("file_size".into(), Value::String(effective_size.to_string()));
        params.insert("file_count".into(), Value::String(file_count.max(1).to_string()));
        params.insert("total_file_count".into(), Value::String(file_count.max(1).to_string()));
        // omitempty 规则：仅当单文件且索引为 0 时省略 sub_file_index；多文件种子单选索引 0 必须保留
        let sub_trimmed = sub_file_index.trim();
        if !sub_trimmed.is_empty() && (file_count > 1 || sub_trimmed != "0") {
            params.insert("sub_file_index".into(), Value::String(sub_trimmed.to_string()));
        }
        if !parent_folder_id.is_empty() {
            params.insert("parent_folder_id".into(), Value::String(parent_folder_id));
        }

        let mut body = serde_json::Map::new();
        body.insert("type".into(), Value::String("user#download-url".into()));
        body.insert("name".into(), Value::String(name.to_string()));
        body.insert("file_name".into(), Value::String(name.to_string()));
        body.insert("file_size".into(), Value::String(effective_size.to_string()));
        if !device_id.is_empty() {
            body.insert("space".into(), Value::String(device_id));
        }
        body.insert("params".into(), Value::Object(params));
        let payload = Value::Object(body);

        let mut cur_auth = pan_auth;
        let mut resp = {
            let t_ref = cur_auth.as_deref();
            let primary_ep = self.pan_url("/drive/v1/task", "", t_ref);
            let mut r = self
                .apply_auth(self.client.post(&primary_ep).json(&payload), t_ref)
                .send()
                .await
                .map_err(|e| AppError::Internal(format!("迅雷服务不可达: {e}")))?;
            if r.status().as_u16() == 404 {
                let legacy_ep = self.pan_url("/api/v1/tasks", "", t_ref);
                r = self
                    .apply_auth(self.client.post(&legacy_ep).json(&payload), t_ref)
                    .send()
                    .await
                    .map_err(|e| AppError::Internal(format!("迅雷服务不可达: {e}")))?;
            }
            r
        };
        if matches!(resp.status().as_u16(), 401 | 402) {
            self.invalidate_token_if_matches(cur_auth.as_deref()).await;
            if let Some(new_tok) = self.get_pan_auth().await {
                cur_auth = Some(new_tok);
                let t_ref = cur_auth.as_deref();
                let primary_ep = self.pan_url("/drive/v1/task", "", t_ref);
                resp = self
                    .apply_auth(self.client.post(&primary_ep).json(&payload), t_ref)
                    .send()
                    .await
                    .map_err(|e| AppError::Internal(format!("迅雷服务不可达: {e}")))?;
                if resp.status().as_u16() == 404 {
                    let legacy_ep = self.pan_url("/api/v1/tasks", "", t_ref);
                    resp = self
                        .apply_auth(self.client.post(&legacy_ep).json(&payload), t_ref)
                        .send()
                        .await
                        .map_err(|e| AppError::Internal(format!("迅雷服务不可达: {e}")))?;
                }
            }
        }

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let parsed_val = serde_json::from_str::<Value>(&text).ok();
        if let Some(ref val) = parsed_val {
            let err_code = val["error"].as_str().unwrap_or("").trim();
            let err_desc = val["error_description"]
                .as_str()
                .or_else(|| val["message"].as_str())
                .unwrap_or("")
                .trim();
            if err_code == "task_daily_create_limit"
                || err_code.contains("daily_create_limit")
                || err_code.contains("daily_limit")
                || err_desc.contains("任务数已用完")
                || err_desc.contains("额度已用完")
                || err_desc.contains("每日限")
            {
                return Err(AppError::BadRequest(
                    "迅雷今日免费下载额度已用完（非会员每日限 3 个任务），请明日再试或开通迅雷会员".into(),
                ));
            }
            if !err_code.is_empty() || !err_desc.is_empty() {
                if !status.is_success()
                    && (err_code == "unauthenticated"
                        || err_code == "unauthorized"
                        || err_code.contains("not_login"))
                {
                    return Err(AppError::BadRequest("迅雷未登录或登录已过期，请先在设置中扫码登录".into()));
                }
                let detail = if !err_desc.is_empty() { err_desc } else { err_code };
                return Err(AppError::BadRequest(format!("迅雷添加任务失败: {detail}")));
            }
        }
        if status.is_success() {
            return Ok(());
        }
        if matches!(status.as_u16(), 401..=403) {
            return Err(AppError::BadRequest("迅雷未登录或登录已过期，请先在设置中扫码登录".into()));
        }
        Err(AppError::BadRequest(format!(
            "迅雷添加任务失败 ({}): {}",
            status,
            text.chars().take(160).collect::<String>()
        )))
    }

    pub async fn add_batch(
        &self,
        uris: &[String],
        save_path: Option<&str>,
    ) -> Result<(usize, usize), AppError> {
        self.ensure_logged_in().await?;
        let mut ok = 0usize;
        let mut failed = 0usize;
        let mut last_err: Option<AppError> = None;
        for u in uris {
            let trimmed = u.trim();
            if trimmed.is_empty() {
                continue;
            }
            match self.add_with_name(trimmed, save_path, None).await {
                Ok(_) => ok += 1,
                Err(e) => {
                    failed += 1;
                    last_err = Some(e);
                }
            }
        }
        if ok == 0
            && let Some(e) = last_err
        {
            return Err(e);
        }
        Ok((ok, failed))
    }

    async fn load_bt_torrent_index(bt_dir: std::path::PathBuf) -> Vec<(std::path::PathBuf, String, String)> {
        if !bt_dir.is_dir() {
            return Vec::new();
        }
        tokio::task::spawn_blocking(move || {
            let mut found = Vec::new();
            for (p, bytes) in crate::torrent::scan_torrent_files(&bt_dir, 4 * 1024 * 1024) {
                let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if let Some((ih, title)) = crate::torrent::extract_torrent_info(&bytes, fname) {
                    found.push((p, ih, title));
                }
            }
            found
        })
        .await
        .unwrap_or_default()
    }

    async fn snapshot_delete_targets_with_ctx(
        &self,
        id: &str,
        raw_task: Option<&Value>,
        bt_index: &[(std::path::PathBuf, String, String)],
        tok_ref: Option<&str>,
    ) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
        let mut targets: Vec<std::path::PathBuf> = Vec::new();
        let mut roots: Vec<std::path::PathBuf> = Vec::new();
        let save_dir = self.cfg.save_path.trim();
        if !save_dir.is_empty() {
            roots.push(std::path::PathBuf::from(save_dir));
        }
        if let Some(t) = raw_task
            && let Ok(files) = self.list_files_for_task(id, t, tok_ref).await
        {
            let save_root_path = (!save_dir.is_empty()).then(|| std::path::Path::new(save_dir));
            for f in files {
                if let Some(p) = f.disk_path {
                    // 严格校验上游返回的 RealPath 位于下载目录之内，防恶意路径越界删除
                    if let Some(sr) = save_root_path
                        && !crate::hub::path_within_root(&p, sr)
                    {
                        continue;
                    }
                    if !targets.iter().any(|t| t == &p) {
                        targets.push(p);
                    }
                }
            }
        }
        if let Some(sr) = (!save_dir.is_empty()).then(|| std::path::Path::new(save_dir))
            && let Some(t) = raw_task
        {
            let task_name = t["name"]
                .as_str()
                .or_else(|| t["file_name"].as_str())
                .unwrap_or("")
                .to_string();
            let task_ih = t["params"]["url"]
                .as_str()
                .and_then(crate::hub::extract_infohash);
            let task_save_raw = t["params"]["real_path"]
                .as_str()
                .and_then(|p| std::path::Path::new(p).parent())
                .map(|p| p.to_path_buf());
            let base_dir = if let Some(ref sp) = task_save_raw
                && crate::hub::path_within_root(sp, sr)
            {
                if !roots.iter().any(|r| r == sp) {
                    roots.push(sp.clone());
                }
                sp.as_path()
            } else {
                sr
            };
            if targets.is_empty()
                && let Some(clean_name) = crate::hub::sanitize_single_segment(&task_name)
            {
                targets.push(base_dir.join(clean_name));
            }
            let bt_dir = sr.join(".bt");
            if !bt_index.is_empty() && !roots.iter().any(|r| r == &bt_dir) {
                roots.push(bt_dir);
            }
            for (p, ih, title) in bt_index {
                let matched = task_ih
                    .as_deref()
                    .is_some_and(|th| th.eq_ignore_ascii_case(ih))
                    || (task_ih.is_none()
                        && title.trim().eq_ignore_ascii_case(task_name.trim()));
                if matched && !targets.iter().any(|x| x == p) {
                    targets.push(p.clone());
                }
            }
        }
        (targets, roots)
    }

    async fn action_with_ctx(
        &self,
        id: &str,
        act: &str,
        delete_files: bool,
        raw_task: Option<&Value>,
        bt_index: &[(std::path::PathBuf, String, String)],
        fallback_space: &str,
    ) -> Result<(), AppError> {
        let mut pan_auth = self.get_pan_auth().await;
        let (task_space, task_type) = if let Some(t) = raw_task {
            (
                t["space"].as_str().unwrap_or("").trim().to_string(),
                t["type"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("user#download-url")
                    .to_string(),
            )
        } else {
            (fallback_space.to_string(), "user#download-url".into())
        };
        let effective_space = if !task_space.is_empty() { task_space } else { fallback_space.to_string() };

        match act {
            "pause" | "resume" | "retry" => {
                let target_phase = if act == "pause" { "pause" } else { "running" };
                let spec = format!(r#"{{"phase":"{target_phase}"}}"#);
                let payload = json!({
                    "space": effective_space,
                    "type": task_type,
                    "id": id,
                    "set_params": {
                        "spec": spec
                    }
                });
                let mut url = self.pan_url("/drive/v1/task", "", pan_auth.as_deref());
                let mut resp = self
                    .apply_auth(self.client.patch(&url).json(&payload), pan_auth.as_deref())
                    .send()
                    .await
                    .map_err(|e| AppError::Internal(format!("迅雷服务不可达: {e}")))?;
                if matches!(resp.status().as_u16(), 401 | 402) {
                    self.invalidate_token_if_matches(pan_auth.as_deref()).await;
                    if let Some(new_tok) = self.get_pan_auth().await {
                        pan_auth = Some(new_tok);
                        url = self.pan_url("/drive/v1/task", "", pan_auth.as_deref());
                        resp = self
                            .apply_auth(self.client.patch(&url).json(&payload), pan_auth.as_deref())
                            .send()
                            .await
                            .map_err(|e| AppError::Internal(format!("迅雷服务不可达: {e}")))?;
                    }
                }
                if !resp.status().is_success() {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    return Err(AppError::BadRequest(format!(
                        "迅雷任务操作失败 ({}): {}",
                        status,
                        text.chars().take(120).collect::<String>()
                    )));
                }
                Ok(())
            }
            "delete" => {
                let (targets, roots) = if delete_files {
                    self.snapshot_delete_targets_with_ctx(id, raw_task, bt_index, pan_auth.as_deref()).await
                } else {
                    (Vec::new(), Vec::new())
                };

                // 迅雷 3.21.0 官方协议：
                // - 勾选“同时删除本地文件”：PATCH /drive/v1/task (set_params.spec = {"phase":"delete"})
                // - 仅删除任务记录：DELETE /drive/v1/tasks?space=<space>&task_ids=<id>
                if delete_files {
                    let payload = json!({
                        "space": effective_space,
                        "type": task_type,
                        "id": id,
                        "set_params": {
                            "spec": r#"{"phase":"delete"}"#
                        }
                    });
                    let mut patch_url = self.pan_url("/drive/v1/task", "", pan_auth.as_deref());
                    let mut patch_resp = self
                        .apply_auth(self.client.patch(&patch_url).json(&payload), pan_auth.as_deref())
                        .send()
                        .await;
                    if let Ok(ref r) = patch_resp
                        && matches!(r.status().as_u16(), 401 | 402)
                    {
                        self.invalidate_token_if_matches(pan_auth.as_deref()).await;
                        if let Some(new_tok) = self.get_pan_auth().await {
                            pan_auth = Some(new_tok);
                            patch_url = self.pan_url("/drive/v1/task", "", pan_auth.as_deref());
                            patch_resp = self
                                .apply_auth(self.client.patch(&patch_url).json(&payload), pan_auth.as_deref())
                                .send()
                                .await;
                        }
                    }
                    if let Ok(resp) = patch_resp
                        && (resp.status().is_success() || matches!(resp.status().as_u16(), 404 | 409))
                    {
                        if !targets.is_empty() {
                            crate::hub::spawn_zero_residue_cleanup(targets, roots);
                        }
                        return Ok(());
                    }
                }

                let qs = format!("space={}&task_ids={}", url_encode(&effective_space), url_encode(id));
                let mut url = self.pan_url("/drive/v1/tasks", &qs, pan_auth.as_deref());
                let mut resp = self
                    .apply_auth(self.client.delete(&url), pan_auth.as_deref())
                    .send()
                    .await
                    .map_err(|e| AppError::Internal(format!("迅雷服务不可达: {e}")))?;
                if matches!(resp.status().as_u16(), 401 | 402) {
                    self.invalidate_token_if_matches(pan_auth.as_deref()).await;
                    if let Some(new_tok) = self.get_pan_auth().await {
                        pan_auth = Some(new_tok);
                        url = self.pan_url("/drive/v1/tasks", &qs, pan_auth.as_deref());
                        resp = self
                            .apply_auth(self.client.delete(&url), pan_auth.as_deref())
                            .send()
                            .await
                            .map_err(|e| AppError::Internal(format!("迅雷服务不可达: {e}")))?;
                    }
                }
                let code = resp.status().as_u16();
                if !resp.status().is_success() {
                    if code == 404 || code == 409 {
                        if delete_files && !targets.is_empty() {
                            crate::hub::spawn_zero_residue_cleanup(targets, roots);
                        }
                        return Ok(());
                    }
                    if code == 402 {
                        return Err(AppError::BadRequest(
                            "迅雷固件拒绝删除该任务（HTTP 402），请在迅雷面板或手机 App 中删除".into(),
                        ));
                    }
                    let text = resp.text().await.unwrap_or_default();
                    return Err(AppError::BadRequest(format!(
                        "迅雷删除任务失败 (HTTP {}): {}",
                        code,
                        text.chars().take(120).collect::<String>()
                    )));
                }
                if delete_files && !targets.is_empty() {
                    crate::hub::spawn_zero_residue_cleanup(targets, roots);
                }
                Ok(())
            }
            _ => Err(AppError::BadRequest("未知操作".into())),
        }
    }

    pub async fn action_with_opts(
        &self,
        id: &str,
        act: &str,
        delete_files: bool,
    ) -> Result<(), AppError> {
        let pan_auth = self.get_pan_auth().await;
        let fallback_space = self.get_device_id(pan_auth.as_deref()).await.unwrap_or_default();
        let all_tasks = self.fetch_tasks_json().await.unwrap_or_default();
        let raw_task = all_tasks.iter().find(|v| {
            v["id"].as_str() == Some(id) || v["id"].as_i64().map(|n| n.to_string()).as_deref() == Some(id)
        });
        let bt_index = if act == "delete" && delete_files && !self.cfg.save_path.trim().is_empty() {
            Self::load_bt_torrent_index(std::path::Path::new(self.cfg.save_path.trim()).join(".bt")).await
        } else {
            Vec::new()
        };
        self.action_with_ctx(id, act, delete_files, raw_task, &bt_index, &fallback_space).await
    }

    pub async fn batch_action(
        &self,
        ids: &[String],
        act: &str,
        delete_files: bool,
    ) -> (usize, usize) {
        if ids.is_empty() {
            return (0, 0);
        }
        let mut pan_auth = self.get_pan_auth().await;
        let fallback_space = self.get_device_id(pan_auth.as_deref()).await.unwrap_or_default();
        let all_tasks = self.fetch_tasks_json().await.unwrap_or_default();
        let mut task_map: HashMap<String, &Value> = HashMap::with_capacity(all_tasks.len());
        for t in &all_tasks {
            let tid = t["id"]
                .as_str()
                .map(String::from)
                .or_else(|| t["id"].as_i64().map(|n| n.to_string()))
                .unwrap_or_default();
            if !tid.is_empty() {
                task_map.insert(tid, t);
            }
        }

        // 仅删任务不删文件时，按顶层 space 分组走单次 DELETE /drive/v1/tasks?space=...&task_ids=a&task_ids=b
        if act == "delete" && !delete_files {
            let mut groups: HashMap<String, Vec<String>> = HashMap::new();
            for id in ids {
                let sp = task_map
                    .get(id)
                    .and_then(|t| t["space"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| fallback_space.clone());
                groups.entry(sp).or_default().push(id.clone());
            }

            let mut ok = 0usize;
            let mut failed = 0usize;
            for (sp, group_ids) in groups {
                for chunk in group_ids.chunks(50) {
                    let mut q = format!("space={}", url_encode(&sp));
                    for gid in chunk {
                        q.push_str("&task_ids=");
                        q.push_str(&url_encode(gid));
                    }
                    let mut url = self.pan_url("/drive/v1/tasks", &q, pan_auth.as_deref());
                    let mut res = self.apply_auth(self.client.delete(&url), pan_auth.as_deref()).send().await;
                    if let Ok(ref r) = res
                        && matches!(r.status().as_u16(), 401 | 402)
                    {
                        self.invalidate_token_if_matches(pan_auth.as_deref()).await;
                        if let Some(new_tok) = self.get_pan_auth().await {
                            pan_auth = Some(new_tok);
                            url = self.pan_url("/drive/v1/tasks", &q, pan_auth.as_deref());
                            res = self.apply_auth(self.client.delete(&url), pan_auth.as_deref()).send().await;
                        }
                    }
                    match res {
                        Ok(resp) if resp.status().is_success() || matches!(resp.status().as_u16(), 404 | 409) => {
                            ok += chunk.len();
                        }
                        _ => {
                            failed += chunk.len();
                        }
                    }
                }
            }
            return (ok, failed);
        }

        let bt_index = if act == "delete" && delete_files && !self.cfg.save_path.trim().is_empty() {
            Self::load_bt_torrent_index(std::path::Path::new(self.cfg.save_path.trim()).join(".bt")).await
        } else {
            Vec::new()
        };
        let mut ok = 0usize;
        let mut failed = 0usize;
        for id in ids {
            let raw_task = task_map.get(id).copied();
            match self
                .action_with_ctx(id, act, delete_files, raw_task, &bt_index, &fallback_space)
                .await
            {
                Ok(()) => ok += 1,
                Err(_) => failed += 1,
            }
        }
        (ok, failed)
    }

    pub async fn list_files(&self, id: &str) -> Result<Vec<TaskFileEntry>, AppError> {
        let items = self.fetch_tasks_json().await?;
        let Some(t) = items
            .into_iter()
            .find(|v| v["id"].as_str() == Some(id) || v["id"].as_i64().map(|n| n.to_string()).as_deref() == Some(id))
        else {
            return Ok(Vec::new());
        };
        let pan_auth = self.get_pan_auth().await;
        self.list_files_for_task(id, &t, pan_auth.as_deref()).await
    }

    async fn list_files_for_task(
        &self,
        id: &str,
        t: &Value,
        tok_ref: Option<&str>,
    ) -> Result<Vec<TaskFileEntry>, AppError> {
        let space = t["space"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or(self.get_device_id(tok_ref).await)
            .unwrap_or_default();
        let file_id = t["file_id"].as_str().unwrap_or("").trim();
        let save_dir = self.cfg.save_path.trim();
        let task_status = map_phase(t["phase"].as_str().unwrap_or(""));
        let task_prog = parse_f64_any(&t["progress"]).clamp(0.0, 100.0);
        let task_done = task_status == "completed" || task_prog >= 99.9;
        let task_speed = if task_status == "downloading" {
            parse_u64_any(&t["params"]["speed"]).max(parse_u64_any(&t["speed"]))
        } else {
            0
        };

        // 实测迅雷 3.21.0 无 /drive/v1/tasks/{id}/files（返回 402），官方前端通过 /drive/v1/files/{file_id} 与 parent_id={file_id} 获取任务文件
        if !file_id.is_empty() && !space.is_empty() {
            let meta_ep = self.pan_url(
                &format!("/drive/v1/files/{}", url_encode(file_id)),
                &format!("space={}", url_encode(&space)),
                tok_ref,
            );
            if let Ok(resp) = self.apply_auth(self.fast_client.get(&meta_ep), tok_ref).send().await
                && resp.status().is_success()
                && let Ok(meta) = resp.json::<Value>().await
            {
                if meta["kind"].as_str() == Some("drive#folder") {
                    const MAX_DEPTH: usize = 4;
                    const MAX_FILES: usize = 500;
                    let mut raw_inspect = Vec::new();
                    let mut meta_rows: Vec<(usize, String, u64, f64, Option<std::path::PathBuf>)> = Vec::new();
                    let mut queue: std::collections::VecDeque<(String, String, usize)> = std::collections::VecDeque::new();
                    queue.push_back((file_id.to_string(), String::new(), 0));
                    while let Some((folder_id, prefix, depth)) = queue.pop_front() {
                        if meta_rows.len() >= MAX_FILES {
                            break;
                        }
                        let mut page_tok = String::new();
                        for _ in 0..5 {
                            if meta_rows.len() >= MAX_FILES {
                                break;
                            }
                            let mut q = format!(
                                "parent_id={}&space={}&limit=200&with=folder_size&with={}",
                                url_encode(&folder_id),
                                url_encode(&space),
                                url_encode(&format!("taskID.{id}"))
                            );
                            if !page_tok.is_empty() {
                                q.push_str(&format!("&page_token={}", url_encode(&page_tok)));
                            }
                            let children_ep = self.pan_url("/drive/v1/files", &q, tok_ref);
                            let Ok(cr) = self.apply_auth(self.fast_client.get(&children_ep), tok_ref).send().await else {
                                break;
                            };
                            if !cr.status().is_success() {
                                break;
                            }
                            let Ok(cval) = cr.json::<Value>().await else {
                                break;
                            };
                            if let Some(arr) = cval["files"].as_array() {
                                for f in arr {
                                    let base_name = f["name"].as_str().unwrap_or("file").trim();
                                    let rel_name = if prefix.is_empty() {
                                        base_name.to_string()
                                    } else {
                                        format!("{prefix}/{base_name}")
                                    };
                                    if f["kind"].as_str() == Some("drive#folder") {
                                        if depth < MAX_DEPTH
                                            && let Some(sub_id) = f["id"].as_str().map(str::trim).filter(|s| !s.is_empty())
                                        {
                                            queue.push_back((sub_id.to_string(), rel_name, depth + 1));
                                        }
                                        continue;
                                    }
                                    if meta_rows.len() >= MAX_FILES {
                                        break;
                                    }
                                    let idx = meta_rows.len();
                                    let fsize = parse_u64_any(&f["size"]).max(parse_u64_any(&f["file_size"]));
                                    let real_p = f["params"]["RealPath"].as_str().map(str::trim).filter(|p| !p.is_empty());
                                    let disk_path = real_p
                                        .map(std::path::PathBuf::from)
                                        .or_else(|| (!save_dir.is_empty()).then(|| std::path::PathBuf::from(save_dir).join(&rel_name)));
                                    let f_phase = f["phase"].as_str().unwrap_or("");
                                    let f_prog = if task_done || f_phase == "PHASE_TYPE_COMPLETE" {
                                        100.0
                                    } else {
                                        let p = parse_f64_any(&f["params"]["progress"]);
                                        if p > 0.0 { p.clamp(0.0, 100.0) } else { task_prog }
                                    };
                                    raw_inspect.push(InspectFile::new(idx, rel_name.clone(), fsize));
                                    meta_rows.push((idx, rel_name, fsize, f_prog, disk_path));
                                }
                            }
                            let next = cval["next_page_token"].as_str().unwrap_or("").trim();
                            if next.is_empty() {
                                break;
                            }
                            page_tok = next.to_string();
                        }
                    }
                    if !raw_inspect.is_empty() {
                        let classified = crate::filter::classify_and_filter(raw_inspect);
                        let entries: Vec<TaskFileEntry> = meta_rows
                            .into_iter()
                            .zip(classified)
                            .map(|((idx, fname, fsize, f_prog, disk_path), cls)| TaskFileEntry {
                                index: idx,
                                name: fname,
                                size: fsize,
                                progress: f_prog,
                                // 迅雷多文件任务无单文件实时速率，避免把主任务速率伪造为单文件速率
                                dl_speed: 0,
                                category: cls.category,
                                is_ad: cls.is_ad,
                                seen_complete: None,
                                local_mount: None,
                                local_path: None,
                                disk_path,
                            })
                            .collect();
                        return Ok(entries);
                    }
                } else if meta["kind"].as_str() == Some("drive#file") {
                    let fname = meta["name"]
                        .as_str()
                        .or_else(|| t["file_name"].as_str())
                        .or_else(|| t["name"].as_str())
                        .unwrap_or(id)
                        .to_string();
                    let fsize = parse_u64_any(&meta["size"]).max(parse_u64_any(&t["file_size"]));
                    let real_p = meta["params"]["RealPath"]
                        .as_str()
                        .or_else(|| t["params"]["real_path"].as_str())
                        .map(str::trim)
                        .filter(|p| !p.is_empty());
                    let disk_path = real_p
                        .map(std::path::PathBuf::from)
                        .or_else(|| (!save_dir.is_empty()).then(|| std::path::PathBuf::from(save_dir).join(&fname)));
                    let classified = crate::filter::classify_and_filter(vec![InspectFile::new(0, fname.clone(), fsize)]);
                    let (category, is_ad) = classified
                        .into_iter()
                        .next()
                        .map(|c| (c.category, c.is_ad))
                        .unwrap_or_else(|| ("other".into(), false));
                    return Ok(vec![TaskFileEntry {
                        index: 0,
                        name: fname,
                        size: fsize,
                        progress: if task_done { 100.0 } else { task_prog },
                        dl_speed: task_speed,
                        category,
                        is_ad,
                        seen_complete: None,
                        local_mount: None,
                        local_path: None,
                        disk_path,
                    }]);
                }
            }
        }

        let name = t["name"]
            .as_str()
            .or_else(|| t["file_name"].as_str())
            .unwrap_or(id)
            .to_string();
        let size = parse_u64_any(&t["file_size"]).max(parse_u64_any(&t["params"]["total_file_size"]));
        let real_p = t["params"]["real_path"].as_str().map(str::trim).filter(|p| !p.is_empty());
        let disk_path = real_p
            .map(std::path::PathBuf::from)
            .or_else(|| (!save_dir.is_empty()).then(|| std::path::PathBuf::from(save_dir).join(&name)));
        let classified = crate::filter::classify_and_filter(vec![InspectFile::new(0, name.clone(), size)]);
        let (category, is_ad) = classified
            .into_iter()
            .next()
            .map(|c| (c.category, c.is_ad))
            .unwrap_or_else(|| ("other".into(), false));
        Ok(vec![TaskFileEntry {
            index: 0,
            name,
            size,
            progress: if task_done { 100.0 } else { task_prog },
            dl_speed: task_speed,
            category,
            is_ad,
            seen_complete: None,
            local_mount: None,
            local_path: None,
            disk_path,
        }])
    }
}

fn is_logged_in_payload(val: &Value, has_account: bool) -> bool {
    has_account
        || val["logged_in"].as_bool() == Some(true)
        || val["is_login"].as_bool() == Some(true)
        || val["user"]["id"].as_str().is_some_and(|s| !s.is_empty())
        || val["uid"].as_str().is_some_and(|s| !s.is_empty())
        || val["user_id"].as_str().is_some_and(|s| !s.is_empty())
}

pub(crate) fn map_phase(raw: &str) -> String {
    match raw.to_ascii_uppercase().as_str() {
        "PHASE_TYPE_RUNNING" | "RUNNING" | "DOWNLOADING" | "ACTIVE" => "downloading".into(),
        "PHASE_TYPE_COMPLETE" | "COMPLETE" | "COMPLETED" | "DONE" => "completed".into(),
        "PHASE_TYPE_PAUSED" | "PAUSED" | "STOPPED" => "paused".into(),
        "PHASE_TYPE_ERROR" | "ERROR" | "FAILED" => "error".into(),
        "PHASE_TYPE_CHECKING" | "CHECKING" | "VERIFYING" => "checking".into(),
        "PHASE_TYPE_PENDING" | "PENDING" | "WAITING" | "QUEUED" => "queued".into(),
        _ => "queued".into(),
    }
}

pub(crate) fn finalize_xunlei_status_progress(
    status: &mut String,
    progress: &mut f64,
    total_size: u64,
    explicit_done: u64,
    raw_dl_speed: u64,
) {
    if *status == "downloading"
        && total_size > 0
        && raw_dl_speed == 0
        && (*progress >= 99.95 || explicit_done >= total_size)
    {
        *status = "checking".into();
    }
    if *status == "completed" {
        *progress = 100.0;
    } else {
        *progress = progress.clamp(0.0, 99.9);
    }
}

fn parse_u64_any(v: &Value) -> u64 {
    v.as_u64()
        .or_else(|| v.as_i64().filter(|&n| n >= 0).map(|n| n as u64))
        .or_else(|| v.as_f64().filter(|&n| n >= 0.0).map(|n| n as u64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        .unwrap_or(0)
}

fn parse_f64_any(v: &Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        .unwrap_or(0.0)
}

fn extract_user_name(val: &Value) -> Option<String> {
    let candidates = [
        val["nickname"].as_str(),
        val["nick_name"].as_str(),
        val["name"].as_str(),
        val["phone"].as_str(),
        val["user"]["nickname"].as_str(),
        val["user"]["nick_name"].as_str(),
        val["user"]["name"].as_str(),
        val["data"]["nickname"].as_str(),
        val["data"]["name"].as_str(),
    ];
    candidates
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(String::from)
}

fn extract_user_avatar(val: &Value) -> Option<String> {
    let candidates = [
        val["avatar"].as_str(),
        val["portrait_url"].as_str(),
        val["head_img"].as_str(),
        val["user"]["picture"].as_str(),
        val["picture"].as_str(),
        val["user"]["avatar"].as_str(),
        val["user"]["portrait_url"].as_str(),
        val["user"]["head_img"].as_str(),
        val["data"]["avatar"].as_str(),
        val["data"]["portrait_url"].as_str(),
    ];
    candidates
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| s.starts_with("http://") || s.starts_with("https://") || s.starts_with("data:image/"))
        .map(String::from)
}

fn extract_vip_label(val: &Value) -> Option<String> {
    if let Some(s) = val["user"]["vip"]["label"]
        .as_str()
        .or_else(|| val["vip"]["label"].as_str())
        .or_else(|| val["vip_label"].as_str())
        && !s.trim().is_empty()
    {
        return Some(s.trim().to_string());
    }
    let level = parse_u64_any(&val["user"]["vip"]["level"])
        .max(parse_u64_any(&val["vip"]["level"]))
        .max(parse_u64_any(&val["vip_level"]));
    if level > 0 {
        Some(format!("VIP{level}"))
    } else if val["user"]["vip"]["is_vip"].as_bool() == Some(true)
        || val["vip"]["is_vip"].as_bool() == Some(true)
    {
        Some("VIP".into())
    } else {
        None
    }
}



/// 规避 Go protobuf omitempty 陷阱（file_index: 0 不返回）：优先从 id 后缀 `.N` 提取索引
fn extract_resource_file_index(item: &Value, fallback: usize) -> usize {
    if let Some(id_str) = item["id"].as_str()
        && let Some((_, tail)) = id_str.rsplit_once('.')
        && let Ok(n) = tail.parse::<usize>()
    {
        return n;
    }
    if !item["file_index"].is_null() {
        return parse_u64_any(&item["file_index"]) as usize;
    }
    fallback
}

fn normalize_uri_scheme(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(colon) = trimmed.find(':') {
        let scheme = &trimmed[..colon];
        if !scheme.is_empty() && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
            return format!("{}{}", scheme.to_ascii_lowercase(), &trimmed[colon..]);
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::{finalize_xunlei_status_progress, map_phase};

    #[test]
    fn maps_xunlei_phases_including_checking() {
        assert_eq!(map_phase("PHASE_TYPE_CHECKING"), "checking");
        assert_eq!(map_phase("CHECKING"), "checking");
        assert_eq!(map_phase("VERIFYING"), "checking");
        assert_eq!(map_phase("PHASE_TYPE_PENDING"), "queued");
        assert_eq!(map_phase("PHASE_TYPE_ERROR"), "error");
        assert_eq!(map_phase("PHASE_TYPE_COMPLETE"), "completed");
        assert_eq!(map_phase("PHASE_TYPE_RUNNING"), "downloading");
        assert_eq!(map_phase("PHASE_TYPE_PAUSED"), "paused");
    }

    #[test]
    fn finalizes_xunlei_payload_complete_as_checking_capped_below_100() {
        let mut st = "downloading".to_string();
        let mut prog = 100.0;
        finalize_xunlei_status_progress(&mut st, &mut prog, 1000, 1000, 0);
        assert_eq!(st, "checking");
        assert_eq!(prog, 99.9);

        let mut st2 = "downloading".to_string();
        let mut prog2 = 100.0;
        finalize_xunlei_status_progress(&mut st2, &mut prog2, 1000, 1000, 5000);
        assert_eq!(st2, "downloading");
        assert_eq!(prog2, 99.9);

        let mut st3 = "completed".to_string();
        let mut prog3 = 98.0;
        finalize_xunlei_status_progress(&mut st3, &mut prog3, 1000, 980, 0);
        assert_eq!(st3, "completed");
        assert_eq!(prog3, 100.0);
    }
}
