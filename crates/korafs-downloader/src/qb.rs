use crate::model::DownloadTask;
use korafs_core::config::QbConfig;
use korafs_core::error::AppError;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct QbEngine {
    cfg: QbConfig,
    client: reqwest::Client,
    logged_in: Arc<AtomicBool>,
    prefs_enforced: Arc<AtomicBool>,
    video_cache: Arc<Mutex<HashMap<String, bool>>>,
}

impl QbEngine {
    pub fn new(cfg: QbConfig) -> Self {
        let client = reqwest::Client::builder()
            .cookie_store(true)
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_default();
        Self {
            cfg,
            client,
            logged_in: Arc::new(AtomicBool::new(false)),
            prefs_enforced: Arc::new(AtomicBool::new(false)),
            video_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn base_origin(&self) -> String {
        let raw = self.cfg.url.trim_end_matches('/');
        if let Ok(u) = reqwest::Url::parse(raw) {
            return u.origin().ascii_serialization();
        }
        raw.to_string()
    }

    fn post_qb(&self, path: &str) -> reqwest::RequestBuilder {
        let base = self.cfg.url.trim_end_matches('/');
        let origin = self.base_origin();
        let url = format!("{}{}", base, path);
        self.client
            .post(url)
            .header(reqwest::header::REFERER, format!("{}/", base))
            .header(reqwest::header::ORIGIN, origin)
    }

    async fn post_qb_form(&self, path: &str, params: &[(&str, &str)]) -> Result<reqwest::Response, AppError> {
        let mut resp = self
            .post_qb(path)
            .form(params)
            .send()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self
                .post_qb(path)
                .form(params)
                .send()
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
        }
        Ok(resp)
    }

    fn build_fields_multipart(fields: &[(&str, String)]) -> (String, Vec<u8>) {
        let boundary = format!("----KoraFSBoundary{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0));
        let mut body = Vec::with_capacity(512);
        for (k, v) in fields {
            body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
            body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n", k, v).as_bytes(),
            );
        }
        body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());
        (format!("multipart/form-data; boundary={}", boundary), body)
    }

    async fn ensure_login(&self) -> Result<(), AppError> {
        if self.logged_in.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.force_login().await
    }

    async fn force_login(&self) -> Result<(), AppError> {
        let resp = self.post_qb("/api/v2/auth/login")
            .form(&[("username", &self.cfg.username), ("password", &self.cfg.password)])
            .send().await.map_err(|e| AppError::Internal(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        // qBittorrent v5.x returns HTTP 204 No Content (empty body) when WebUI\LocalHostAuth=false
        let ok = status == reqwest::StatusCode::NO_CONTENT || text.trim() == "Ok.";
        if !ok {
            self.logged_in.store(false, Ordering::Relaxed);
            return Err(AppError::Internal(format!(
                "qBittorrent 登录被拒绝 (HTTP {}): {}",
                status.as_u16(),
                text.trim()
            )));
        }
        self.logged_in.store(true, Ordering::Relaxed);
        if !self.prefs_enforced.swap(true, Ordering::Relaxed) {
            self.ensure_no_temp_prefs().await;
        }
        Ok(())
    }

    /// 禁用 qBittorrent 临时目录与 .!qB 临时后缀，确保正在下载任务直接位于目标目录的真实文件夹中
    async fn ensure_no_temp_prefs(&self) {
        let mut prefs = serde_json::json!({
            "temp_path_enabled": false,
            "incomplete_files_ext": false,
            "preallocate_all": false,
        });
        let save_dir = self.cfg.save_path.trim();
        if !save_dir.is_empty() {
            prefs["save_path"] = serde_json::json!(save_dir);
        }
        let _ = self.post_qb("/api/v2/app/setPreferences").form(&[("json", &prefs.to_string())]).send().await;
    }

    /// 每次添加新任务前实时拉取最新 trackers 并写入 qBittorrent 全局自动附加 trackers 配置（兼容 v4.x 与 v5.x）
    async fn sync_trackers(&self) -> Vec<String> {
        let trackers = if self.cfg.auto_trackers { crate::trackers::fetch_latest_trackers().await } else { Vec::new() };
        if trackers.is_empty() {
            return trackers;
        }
        let joined = crate::trackers::join_for_qb(&trackers);
        let prefs = serde_json::json!({
            "add_trackers_enabled": true,
            "add_trackers": joined,
        });
        let _ = self.post_qb_form("/api/v2/app/setPreferences", &[("json", &prefs.to_string())]).await;
        trackers
    }

    async fn add_trackers_to_torrent(&self, hash: &str, trackers: &[String]) {
        if hash.is_empty() || trackers.is_empty() {
            return;
        }
        let joined = crate::trackers::join_for_qb(trackers);
        let _ = self
            .post_qb_form("/api/v2/torrents/addTrackers", &[("hash", hash), ("urls", &joined)])
            .await;
    }

    pub async fn test_connection(&self) -> Result<String, String> {
        self.ensure_login().await.map_err(|e| e.to_string())?;
        let url = format!("{}/api/v2/app/version", self.cfg.url.trim_end_matches('/'));
        let resp = self.client.get(url).send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let ver = resp.text().await.unwrap_or_default();
        Ok(format!("qBittorrent {}", ver.trim()))
    }

    pub async fn list(&self) -> Result<Vec<DownloadTask>, AppError> {
        self.ensure_login().await?;
        let url = format!("{}/api/v2/torrents/info", self.cfg.url.trim_end_matches('/'));
        let mut resp = self.client.get(&url).send().await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self.client.get(&url).send().await
                .map_err(|e| AppError::Internal(e.to_string()))?;
        }
        if !resp.status().is_success() {
            return Err(AppError::Internal(format!("qBittorrent 查询列表失败 (HTTP {})", resp.status().as_u16())));
        }
        let items: Vec<serde_json::Value> = resp.json().await.map_err(|e| AppError::Internal(e.to_string()))?;

        let base = self.cfg.url.trim_end_matches('/');
        let mut out = Vec::with_capacity(items.len());
        let mut probe_budget = 16usize;
        for v in items {
            let st = v["state"].as_str().unwrap_or("");
            let st_low = st.to_ascii_lowercase();
            let prog_val = v["progress"].as_f64().unwrap_or(0.0);
            let status = if st_low.contains("metadl") { "metadata" }
                else if prog_val >= 1.0 && (st_low == "pausedup" || st_low == "stoppedup") { "completed" }
                else if st_low.contains("paused") || st_low.contains("stopped") { "paused" }
                else if st.contains("UP") || st_low == "uploading" { "seeding" }
                else if st_low.contains("error") || st == "missingFiles" || st == "unknown" { "error" }
                else if prog_val >= 1.0 { "completed" }
                else { "downloading" };
            let hash = v["hash"].as_str().unwrap_or("").to_string();
            let name = v["name"].as_str().unwrap_or("torrent").to_string();
            let has_video = if crate::model::is_video_filename(&name) {
                true
            } else if crate::model::has_known_non_video_ext(&name) {
                false
            } else if let Some(cached) = self.video_cache.lock().ok().and_then(|m| m.get(&hash).copied()) {
                cached
            } else if !hash.is_empty() && !st_low.contains("metadl") && v["total_size"].as_i64().unwrap_or(0) > 0 && probe_budget > 0 {
                probe_budget -= 1;
                if let Ok(resp) = self.client.get(format!("{}/api/v2/torrents/files?hash={}", base, hash)).send().await
                    && let Ok(files) = resp.json::<Vec<serde_json::Value>>().await
                    && !files.is_empty()
                {
                    let found = files.iter().any(|f| {
                        f["name"].as_str().map(crate::model::is_video_filename).unwrap_or(false)
                    });
                    if let Ok(mut m) = self.video_cache.lock() {
                        m.insert(hash.clone(), found);
                    }
                    found
                } else {
                    false
                }
            } else {
                false
            };
            out.push(DownloadTask {
                id: hash,
                engine: "qb".into(),
                name,
                status: status.into(),
                progress: (v["progress"].as_f64().unwrap_or(0.0) * 100.0).min(100.0),
                total_size: v["size"].as_u64().unwrap_or(0),
                completed_size: v["completed"].as_u64().unwrap_or(0),
                dl_speed: v["dlspeed"].as_u64().unwrap_or(0),
                ul_speed: v["upspeed"].as_u64().unwrap_or(0),
                save_path: v["save_path"].as_str().unwrap_or("").into(),
                has_video,
                created_at: v["added_on"].as_i64().unwrap_or(0).saturating_mul(1000),
                error_message: if status == "error" {
                    Some(if st == "missingFiles" { "文件丢失，可点击重试重新校验".into() } else { format!("状态异常: {}", st) })
                } else {
                    None
                },
            });
        }
        Ok(out)
    }

    pub async fn add(&self, urls: &str, save_path: Option<&str>, rename: Option<&str>) -> Result<(), AppError> {
        self.ensure_login().await?;
        let trackers = self.sync_trackers().await;
        self.add_with_trackers(urls, save_path, rename, &trackers).await
    }

    async fn add_with_trackers(&self, urls: &str, save_path: Option<&str>, rename: Option<&str>, trackers: &[String]) -> Result<(), AppError> {
        let mut fields = vec![
            ("urls", urls.to_string()),
            ("paused", "false".to_string()),
            ("stopped", "false".to_string()),
            ("useDownloadPath", "false".to_string()),
            ("contentLayout", "Original".to_string()),
        ];
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });
        if let Some(p) = dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", p.to_string()));
        }
        if let Some(r) = rename.map(str::trim).filter(|s| !s.is_empty()) {
            fields.push(("rename", r.to_string()));
        }
        let (ctype, body) = Self::build_fields_multipart(&fields);
        let mut resp = self.post_qb("/api/v2/torrents/add")
            .header(reqwest::header::CONTENT_TYPE, ctype.clone())
            .body(body.clone())
            .send().await.map_err(|e| AppError::Internal(e.to_string()))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self.post_qb("/api/v2/torrents/add")
                .header(reqwest::header::CONTENT_TYPE, ctype)
                .body(body)
                .send().await.map_err(|e| AppError::Internal(e.to_string()))?;
        }
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() || text.trim().eq_ignore_ascii_case("Fails.") {
            return Err(AppError::Internal(format!(
                "qBittorrent 添加任务失败 (HTTP {}): {}",
                status.as_u16(),
                text.trim()
            )));
        }
        // 单条磁力提交后短时核验是否成功入队，若被扩展字段干扰则回退最小参数重试一次
        if !urls.contains('\n')
            && let Some(hash) = extract_btih(urls)
        {
            let check_url = format!("{}/api/v2/torrents/info?hashes={}", self.cfg.url.trim_end_matches('/'), hash);
            let mut found = false;
            for _ in 0..4 {
                if let Ok(r) = self.client.get(&check_url).send().await
                    && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
                    && !list.is_empty()
                {
                    found = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            }
            if !found {
                let mut minimal = vec![("urls", urls.to_string())];
                if let Some(p) = dir {
                    minimal.push(("savepath", p.to_string()));
                }
                let (m_ctype, m_body) = Self::build_fields_multipart(&minimal);
                let _ = self.post_qb("/api/v2/torrents/add")
                    .header(reqwest::header::CONTENT_TYPE, m_ctype)
                    .body(m_body)
                    .send().await;
            }
            self.add_trackers_to_torrent(&hash, trackers).await;
        }
        Ok(())
    }

    /// 批量分块提交下载链接（每批 100 条通过单个 HTTP 请求提交，轻松应对数千条链接）
    pub async fn add_batch(&self, urls: &[String], save_path: Option<&str>) -> Result<(usize, usize), AppError> {
        self.ensure_login().await?;
        let trackers = self.sync_trackers().await;
        if urls.len() == 1 {
            self.add_with_trackers(&urls[0], save_path, None, &trackers).await?;
            return Ok((1, 0));
        }
        let mut added = 0usize;
        let mut failed = 0usize;
        for chunk in urls.chunks(100) {
            let joined = chunk.join("\n");
            match self.add_with_trackers(&joined, save_path, None, &trackers).await {
                Ok(()) => added += chunk.len(),
                Err(_) => failed += chunk.len(),
            }
        }
        Ok((added, failed))
    }

    fn build_torrent_multipart(
        torrent_bytes: &[u8],
        filename: &str,
        fields: &[(&str, String)],
    ) -> (String, Vec<u8>) {
        let boundary = format!("----KoraFSBoundary{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0));
        let mut body = Vec::with_capacity(torrent_bytes.len() + 1024);
        let safe_name = filename.replace(['"', '\r', '\n', '\\', '/'], "_");
        let safe_name = if safe_name.trim().is_empty() { "upload.torrent" } else { safe_name.as_str() };
        body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"torrents\"; filename=\"{}\"\r\nContent-Type: application/x-bittorrent\r\n\r\n",
                safe_name
            )
            .as_bytes(),
        );
        body.extend_from_slice(torrent_bytes);
        body.extend_from_slice(b"\r\n");
        for (k, v) in fields {
            body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
            body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n", k, v).as_bytes(),
            );
        }
        body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());
        (format!("multipart/form-data; boundary={}", boundary), body)
    }

    pub async fn add_torrent_bytes(
        &self,
        torrent_bytes: &[u8],
        filename: &str,
        save_path: Option<&str>,
        rename: Option<&str>,
    ) -> Result<(), AppError> {
        self.ensure_login().await?;
        let _ = self.sync_trackers().await;
        let mut fields = vec![
            ("paused", "false".to_string()),
            ("stopped", "false".to_string()),
            ("useDownloadPath", "false".to_string()),
            ("contentLayout", "Original".to_string()),
        ];
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });
        if let Some(p) = dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", p.to_string()));
        }
        if let Some(r) = rename.map(str::trim).filter(|s| !s.is_empty()) {
            fields.push(("rename", r.to_string()));
        }
        let (ctype, body) = Self::build_torrent_multipart(torrent_bytes, filename, &fields);
        let mut resp = self
            .post_qb("/api/v2/torrents/add")
            .header(reqwest::header::CONTENT_TYPE, ctype.clone())
            .body(body.clone())
            .send()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self
                .post_qb("/api/v2/torrents/add")
                .header(reqwest::header::CONTENT_TYPE, ctype)
                .body(body)
                .send()
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
        }
        if !resp.status().is_success() {
            return Err(AppError::Internal(format!("qBittorrent 添加种子失败 ({})", resp.status())));
        }
        Ok(())
    }

    /// 上传种子文件并暂停加载，毫秒级取回种子内全部文件列表供前端选片改名
    pub async fn inspect_torrent_bytes(
        &self,
        torrent_bytes: &[u8],
        filename: &str,
        save_path: Option<&str>,
    ) -> Result<(String, String, Vec<crate::model::InspectFile>), AppError> {
        self.ensure_login().await?;
        let trackers = self.sync_trackers().await;
        let base = self.cfg.url.trim_end_matches('/');
        let tag = format!("korafs_inspect_{}", chrono::Utc::now().timestamp_millis());
        let mut fields = vec![
            ("paused", "true".to_string()),
            ("stopped", "true".to_string()),
            ("useDownloadPath", "false".to_string()),
            ("contentLayout", "Original".to_string()),
            ("tags", tag.clone()),
        ];
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        if let Some(d) = dir {
            fields.push(("savepath", d.to_string()));
        }
        let (ctype, body) = Self::build_torrent_multipart(torrent_bytes, filename, &fields);
        let mut resp = self
            .post_qb("/api/v2/torrents/add")
            .header(reqwest::header::CONTENT_TYPE, ctype.clone())
            .body(body.clone())
            .send()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self
                .post_qb("/api/v2/torrents/add")
                .header(reqwest::header::CONTENT_TYPE, ctype)
                .body(body)
                .send()
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
        }
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!("种子文件无法被 qBittorrent 解析 ({})", resp.status())));
        }

        let mut hash = String::new();
        let mut title = filename.trim_end_matches(".torrent").to_string();
        for _ in 0..24 {
            if let Ok(r) = self.client.get(format!("{}/api/v2/torrents/info?tag={}", base, tag)).send().await
                && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
                && let Some(first) = list.first()
                && let Some(h) = first["hash"].as_str()
                && !h.is_empty()
            {
                hash = h.to_string();
                if let Some(n) = first["name"].as_str()
                    && !n.is_empty()
                {
                    title = n.to_string();
                }
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        if hash.is_empty() {
            return Err(AppError::BadRequest("未能读取种子任务信息（可能该种子已在下载列表中）".into()));
        }
        self.add_trackers_to_torrent(&hash, &trackers).await;
        let _ = self.action(&hash, "pause").await;

        for _ in 0..20 {
            if let Ok(r) = self.client.get(format!("{}/api/v2/torrents/files?hash={}", base, hash)).send().await
                && let Ok(items) = r.json::<Vec<serde_json::Value>>().await
                && !items.is_empty()
            {
                let files = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| crate::model::InspectFile {
                        index: v["index"].as_u64().map(|n| n as usize).unwrap_or(i),
                        name: v["name"].as_str().unwrap_or("file").into(),
                        size: v["size"].as_u64().unwrap_or(0),
                        category: "other".into(),
                        is_ad: false,
                        recommended: true,
                    })
                    .collect();
                return Ok((hash, title, files));
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        let _ = self.action(&hash, "delete").await;
        Err(AppError::BadRequest("未能解析种子内文件列表".into()))
    }

    pub async fn action(&self, id: &str, act: &str) -> Result<(), AppError> {
        self.action_with_opts(id, act, false).await
    }

    pub async fn action_with_opts(&self, id: &str, act: &str, delete_files: bool) -> Result<(), AppError> {
        self.ensure_login().await?;
        let del_flag = if delete_files { "true" } else { "false" };
        let (paths, form): (&[&str], Vec<(&str, &str)>) = match act {
            "pause" => (&["/api/v2/torrents/stop", "/api/v2/torrents/pause"], vec![("hashes", id)]),
            "resume" => (&["/api/v2/torrents/start", "/api/v2/torrents/resume"], vec![("hashes", id)]),
            "retry" => {
                let _ = self.post_qb_form("/api/v2/torrents/recheck", &[("hashes", id)]).await;
                (&["/api/v2/torrents/start", "/api/v2/torrents/resume"], vec![("hashes", id)])
            }
            "delete" => (&["/api/v2/torrents/delete"], vec![("hashes", id), ("deleteFiles", del_flag)]),
            _ => return Err(AppError::BadRequest("未知操作".into())),
        };
        for (i, path) in paths.iter().enumerate() {
            let resp = self.post_qb_form(path, &form).await?;
            if resp.status() == reqwest::StatusCode::NOT_FOUND && i + 1 < paths.len() {
                continue;
            }
            // 删除操作保持幂等：若异常任务或已消失任务返回 404/409 则视为删除成功
            if act == "delete" && (resp.status() == reqwest::StatusCode::NOT_FOUND || resp.status() == reqwest::StatusCode::CONFLICT) {
                return Ok(());
            }
            if !resp.status().is_success() {
                return Err(AppError::Internal(format!("qBittorrent 操作失败 ({})", resp.status())));
            }
            if act == "delete"
                && let Ok(mut m) = self.video_cache.lock()
            {
                for h in id.split('|') {
                    m.remove(h);
                }
            }
            return Ok(());
        }
        Ok(())
    }

    /// 活跃态添加磁力并轮询等待 DHT 元数据，取回全部文件列表后立即暂停供前端勾选及改名
    pub async fn inspect_magnet(&self, magnet: &str, save_path: Option<&str>) -> Result<(String, String, Vec<crate::model::InspectFile>), AppError> {
        self.ensure_login().await?;
        let trackers = self.sync_trackers().await;
        let hash = extract_btih(magnet).ok_or_else(|| AppError::BadRequest("无效的磁力链接哈希".into()))?;
        let base = self.cfg.url.trim_end_matches('/');
        let existing_info: Vec<serde_json::Value> = match self.client
            .get(format!("{}/api/v2/torrents/info?hashes={}", base, hash))
            .send().await
        {
            Ok(r) => r.json::<Vec<serde_json::Value>>().await.unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let existed = !existing_info.is_empty();
        if let Some(first) = existing_info.first() {
            if let Some(req_root) = save_path.map(str::trim).filter(|s| !s.is_empty()) {
                let existing_sp = first["save_path"].as_str().unwrap_or("");
                let root_p = std::fs::canonicalize(req_root).unwrap_or_else(|_| std::path::PathBuf::from(req_root));
                if !crate::hub::path_within_root(std::path::Path::new(existing_sp), &root_p) {
                    return Err(AppError::Forbidden("该磁力任务已存在于其他目录，当前账号无权访问".into()));
                }
            }
        } else {
            let mut form = vec![
                ("urls", magnet.to_string()),
                ("paused", "false".to_string()),
                ("stopped", "false".to_string()),
                ("useDownloadPath", "false".to_string()),
                ("contentLayout", "Original".to_string()),
            ];
            let dir = save_path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let d = self.cfg.save_path.trim();
                    if d.is_empty() { None } else { Some(d) }
                });
            if let Some(d) = dir {
                form.push(("autoTMM", "false".to_string()));
                form.push(("savepath", d.to_string()));
            }
            let (ctype, body) = Self::build_fields_multipart(&form);
            let mut resp = self.post_qb("/api/v2/torrents/add")
                .header(reqwest::header::CONTENT_TYPE, ctype.clone())
                .body(body.clone())
                .send().await.map_err(|e| AppError::Internal(e.to_string()))?;
            if resp.status() == reqwest::StatusCode::FORBIDDEN {
                self.force_login().await?;
                resp = self.post_qb("/api/v2/torrents/add")
                    .header(reqwest::header::CONTENT_TYPE, ctype)
                    .body(body)
                    .send().await.map_err(|e| AppError::Internal(e.to_string()))?;
            }
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() || text.trim().eq_ignore_ascii_case("Fails.") {
                return Err(AppError::Internal(format!(
                    "qBittorrent 添加磁力失败 (HTTP {}): {}",
                    status.as_u16(),
                    text.trim()
                )));
            }
            self.add_trackers_to_torrent(&hash, &trackers).await;
            let _ = self.action(&hash, "resume").await;
        }

        for _ in 0..80 {
            let resp = self.client
                .get(format!("{}/api/v2/torrents/files?hash={}", base, hash))
                .send().await.map_err(|e| AppError::Internal(e.to_string()))?;
            if let Ok(items) = resp.json::<Vec<serde_json::Value>>().await
                && !items.is_empty()
            {
                let _ = self.action(&hash, "pause").await;
                let mut title = hash.clone();
                if let Ok(r) = self.client.get(format!("{}/api/v2/torrents/info?hashes={}", base, hash)).send().await
                    && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
                    && let Some(name) = list.first().and_then(|v| v["name"].as_str())
                    && !name.is_empty()
                {
                    title = name.to_string();
                }
                let files = items.into_iter().enumerate().map(|(i, v)| crate::model::InspectFile {
                    index: v["index"].as_u64().map(|n| n as usize).unwrap_or(i),
                    name: v["name"].as_str().unwrap_or("file").into(),
                    size: v["size"].as_u64().unwrap_or(0),
                    category: "other".into(),
                    is_ad: false,
                    recommended: true,
                }).collect();
                return Ok((hash.clone(), title, files));
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        if !existed {
            let _ = self.action(&hash, "delete").await;
        }
        Err(AppError::BadRequest("解析元数据超时".into()))
    }

    /// 获取合集种子内的全部文件列表（含单文件进度与下载速度）
    pub async fn list_files(&self, hash: &str) -> Result<Vec<crate::model::TaskFileEntry>, AppError> {
        self.ensure_login().await?;
        let base = self.cfg.url.trim_end_matches('/');
        let (save_dir, task_speed) = if let Ok(ir) = self
            .client
            .get(format!("{}/api/v2/torrents/info?hashes={}", base, hash))
            .send()
            .await
            && let Ok(infos) = ir.json::<Vec<serde_json::Value>>().await
            && let Some(first) = infos.first()
        {
            (
                first["save_path"].as_str().unwrap_or(&self.cfg.save_path).to_string(),
                first["dlspeed"].as_u64().unwrap_or(0),
            )
        } else {
            (self.cfg.save_path.clone(), 0)
        };
        let resp = self
            .client
            .get(format!("{}/api/v2/torrents/files?hash={}", base, hash))
            .send()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::NotFound("未找到种子任务".into()));
        }
        let items: Vec<serde_json::Value> = resp.json().await.map_err(|e| AppError::Internal(e.to_string()))?;
        let raw: Vec<crate::model::InspectFile> = items
            .iter()
            .enumerate()
            .map(|(i, v)| crate::model::InspectFile {
                index: v["index"].as_u64().map(|n| n as usize).unwrap_or(i),
                name: v["name"].as_str().unwrap_or("file").into(),
                size: v["size"].as_u64().unwrap_or(0),
                category: "other".into(),
                is_ad: false,
                recommended: true,
            })
            .collect();
        let classified = crate::filter::classify_and_filter(raw);
        let mut rem_weights: Vec<u64> = Vec::with_capacity(classified.len());
        let mut total_rem: u128 = 0;
        for (i, f) in classified.iter().enumerate() {
            let prio = items.get(i).and_then(|v| v["priority"].as_u64()).unwrap_or(1);
            let frac = items.get(i).and_then(|v| v["progress"].as_f64()).unwrap_or(0.0).clamp(0.0, 1.0);
            let rem = if prio > 0 && frac < 0.9999 {
                ((f.size as f64) * (1.0 - frac)).round() as u64
            } else {
                0
            };
            rem_weights.push(rem);
            total_rem += rem as u128;
        }
        Ok(classified
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let prog = items.get(i).and_then(|v| v["progress"].as_f64()).unwrap_or(0.0) * 100.0;
                let dl_speed = if task_speed > 0 && total_rem > 0 && rem_weights[i] > 0 {
                    ((task_speed as u128 * rem_weights[i] as u128) / total_rem) as u64
                } else {
                    0
                };
                let disk_path = if !save_dir.is_empty() {
                    Some(std::path::Path::new(&save_dir).join(&f.name))
                } else {
                    None
                };
                crate::model::TaskFileEntry {
                    index: f.index,
                    name: f.name,
                    size: f.size,
                    progress: prog,
                    dl_speed,
                    category: f.category,
                    is_ad: f.is_ad,
                    local_mount: None,
                    local_path: None,
                    disk_path,
                }
            })
            .collect())
    }

    pub async fn commit_selected(
        &self,
        hash: &str,
        selected: &[usize],
        all_indices: &[usize],
        save_path: Option<&str>,
        title: Option<&str>,
        renames: &[crate::hub::FileRenameItem],
    ) -> Result<(), AppError> {
        self.ensure_login().await?;
        let _ = self.action(hash, "pause").await;
        let base = self.cfg.url.trim_end_matches('/');

        let mut orig_title = String::new();
        let mut current_save_path = String::new();
        if let Ok(r) = self.client.get(format!("{}/api/v2/torrents/info?hashes={}", base, hash)).send().await
            && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
            && let Some(info) = list.first()
        {
            orig_title = info["name"].as_str().unwrap_or("").to_string();
            current_save_path = info["save_path"].as_str().unwrap_or("").trim_end_matches('/').to_string();
        }

        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });
        if let Some(loc) = dir
            && loc.trim_end_matches('/') != current_save_path
        {
            let _ = self.post_qb_form("/api/v2/torrents/setLocation", &[("hashes", hash), ("location", loc)]).await;
        }

        let mut current_paths: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
        if let Ok(r) = self.client.get(format!("{}/api/v2/torrents/files?hash={}", base, hash)).send().await
            && let Ok(items) = r.json::<Vec<serde_json::Value>>().await
        {
            for (i, v) in items.iter().enumerate() {
                let idx = v["index"].as_u64().map(|n| n as usize).unwrap_or(i);
                if let Some(name) = v["name"].as_str() {
                    current_paths.insert(idx, name.to_string());
                }
            }
        }

        for r in renames {
            let Some(new_rel) = crate::hub::sanitize_rel_path(&r.new_path) else {
                continue;
            };
            let old_rel = current_paths
                .get(&r.index)
                .cloned()
                .unwrap_or_else(|| r.old_path.clone());
            if old_rel.is_empty() || old_rel == new_rel {
                continue;
            }
            let resp = self.post_qb_form(
                "/api/v2/torrents/renameFile",
                &[("hash", hash), ("oldPath", old_rel.as_str()), ("newPath", new_rel.as_str())],
            ).await?;
            if !resp.status().is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(AppError::BadRequest(format!("重命名文件失败: {}", body.trim())));
            }
            current_paths.insert(r.index, new_rel);
        }

        if let Some(new_title) = title.and_then(crate::hub::sanitize_single_segment)
            && new_title != orig_title
        {
            let resp = self.post_qb_form(
                "/api/v2/torrents/rename",
                &[("hash", hash), ("name", new_title.as_str())],
            ).await?;
            if !resp.status().is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(AppError::BadRequest(format!("重命名任务失败: {}", body.trim())));
            }
            let root_prefix = format!("{}/", orig_title);
            if !orig_title.is_empty()
                && !current_paths.is_empty()
                && current_paths.values().all(|p| p.starts_with(&root_prefix))
            {
                let _ = self.post_qb_form(
                    "/api/v2/torrents/renameFolder",
                    &[("hash", hash), ("oldPath", orig_title.as_str()), ("newPath", new_title.as_str())],
                ).await;
            }
        }

        let sel_set: std::collections::HashSet<usize> = selected.iter().copied().collect();
        let skip_ids: Vec<String> = all_indices.iter().filter(|i| !sel_set.contains(i)).map(|i| i.to_string()).collect();
        let keep_ids: Vec<String> = selected.iter().map(|i| i.to_string()).collect();

        if !skip_ids.is_empty() {
            let skip_joined = skip_ids.join("|");
            let _ = self.post_qb_form(
                "/api/v2/torrents/filePrio",
                &[("hash", hash), ("id", &skip_joined), ("priority", "0")],
            ).await;
        }
        if !keep_ids.is_empty() {
            let keep_joined = keep_ids.join("|");
            let _ = self.post_qb_form(
                "/api/v2/torrents/filePrio",
                &[("hash", hash), ("id", &keep_joined), ("priority", "1")],
            ).await;
        }
        self.action(hash, "resume").await
    }
}

fn extract_btih(magnet: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?i)btih:([a-f0-9]{40}|[a-z2-7]{32})").ok()?;
    let cap = re.captures(magnet)?[1].to_string();
    if cap.len() == 40 {
        return Some(cap.to_lowercase());
    }
    base32_to_hex(&cap)
}

fn base32_to_hex(s: &str) -> Option<String> {
    let mut buf = 0u32;
    let mut bits = 0u8;
    let mut bytes = Vec::with_capacity(20);
    for b in s.to_ascii_uppercase().bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        buf = (buf << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buf >> bits) & 0xff) as u8);
        }
    }
    if bytes.len() != 20 {
        return None;
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(40);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    Some(out)
}
