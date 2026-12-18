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
    file_seen_complete_map: Arc<Mutex<HashMap<String, i64>>>,
    inspected_stage_dirs: Arc<Mutex<HashMap<String, std::path::PathBuf>>>,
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
            file_seen_complete_map: Arc::new(Mutex::new(HashMap::new())),
            inspected_stage_dirs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    async fn rename_root_in_place(
        &self,
        hash: &str,
        orig_title: &str,
        current_paths: &HashMap<usize, String>,
        target_title: Option<&str>,
        conflict_isolate: bool,
    ) -> Result<(), AppError> {
        let is_single = current_paths.len() == 1
            && current_paths.values().next().is_some_and(|p| !p.contains('/'));
        let orig_root = if is_single {
            current_paths.values().next().cloned().unwrap_or_default()
        } else {
            let first_seg = current_paths
                .values()
                .next()
                .and_then(|p| p.split('/').next())
                .unwrap_or("")
                .to_string();
            if !first_seg.is_empty()
                && current_paths.values().all(|p| p.starts_with(&format!("{first_seg}/")))
            {
                first_seg
            } else {
                orig_title.to_string()
            }
        };
        if orig_root.is_empty() {
            return Ok(());
        }
        let clean_title = target_title.and_then(crate::hub::sanitize_single_segment);
        let desired_root = if is_single {
            let base = clean_title.unwrap_or_else(|| orig_root.clone());
            if conflict_isolate {
                crate::hub::append_engine_suffix_for_file(&base, "qb")
            } else {
                base
            }
        } else {
            let base = clean_title.unwrap_or_else(|| orig_root.clone());
            if conflict_isolate {
                crate::hub::append_engine_suffix_for_dir(&base, "qb")
            } else {
                base
            }
        };
        if desired_root.is_empty() || desired_root == orig_root {
            return Ok(());
        }
        let _ = self
            .post_qb_form("/api/v2/torrents/rename", &[("hash", hash), ("name", desired_root.as_str())])
            .await;
        if is_single {
            let _ = self
                .post_qb_form(
                    "/api/v2/torrents/renameFile",
                    &[("hash", hash), ("oldPath", orig_root.as_str()), ("newPath", desired_root.as_str())],
                )
                .await;
        } else {
            let root_prefix = format!("{orig_root}/");
            if current_paths.values().all(|p| p.starts_with(&root_prefix)) {
                let _ = self
                    .post_qb_form(
                        "/api/v2/torrents/renameFolder",
                        &[("hash", hash), ("oldPath", orig_root.as_str()), ("newPath", desired_root.as_str())],
                    )
                    .await;
            }
        }
        Ok(())
    }

    async fn get_qb(&self, path_and_query: &str) -> Result<reqwest::Response, AppError> {
        let base = self.cfg.url.trim_end_matches('/');
        let url = format!("{base}{path_and_query}");
        let mut resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self
                .client
                .get(&url)
                .send()
                .await
                .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        }
        Ok(resp)
    }

    async fn finalize_isolated_magnet(&self, hash: &str, stage_dir: &std::path::Path, target_dir: &str) {
        for _ in 0..180 {
            if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/files?hash={hash}")).await
                && let Ok(items) = r.json::<Vec<serde_json::Value>>().await
                && !items.is_empty()
            {
                let _ = self.action(hash, "pause").await;
                let mut orig_title = String::new();
                if let Ok(ir) = self.get_qb(&format!("/api/v2/torrents/info?hashes={hash}")).await
                    && let Ok(list) = ir.json::<Vec<serde_json::Value>>().await
                    && let Some(info) = list.first()
                {
                    orig_title = info["name"].as_str().unwrap_or("").to_string();
                }
                let mut current_paths = HashMap::new();
                for (i, v) in items.iter().enumerate() {
                    let idx = v["index"].as_u64().map(|n| n as usize).unwrap_or(i);
                    if let Some(name) = v["name"].as_str() {
                        current_paths.insert(idx, name.to_string());
                    }
                }
                let _ = self.rename_root_in_place(hash, &orig_title, &current_paths, None, true).await;
                let moved = self
                    .post_qb_form("/api/v2/torrents/setLocation", &[("hashes", hash), ("location", target_dir)])
                    .await
                    .is_ok_and(|r| r.status().is_success());
                let _ = self.action(hash, "resume").await;
                if moved {
                    let sd_str = stage_dir.to_string_lossy().trim_end_matches('/').to_string();
                    for _ in 0..20 {
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        if let Ok(ir) = self.get_qb(&format!("/api/v2/torrents/info?hashes={hash}")).await
                            && let Ok(list) = ir.json::<Vec<serde_json::Value>>().await
                            && let Some(info) = list.first()
                        {
                            let cur_sp = info["save_path"].as_str().unwrap_or("").trim_end_matches('/');
                            if !cur_sp.is_empty() && cur_sp != sd_str {
                                break;
                            }
                        }
                    }
                    crate::hub::cleanup_meta_stage_dir(stage_dir);
                }
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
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
        let url = format!("{base}{path}");
        self.client
            .post(url)
            .header(reqwest::header::REFERER, format!("{base}/"))
            .header(reqwest::header::ORIGIN, origin)
    }

    async fn post_qb_form(&self, path: &str, params: &[(&str, &str)]) -> Result<reqwest::Response, AppError> {
        let mut resp = self
            .post_qb(path)
            .form(params)
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self
                .post_qb(path)
                .form(params)
                .send()
                .await
                .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        }
        Ok(resp)
    }

    fn build_fields_multipart(fields: &[(&str, String)]) -> (String, Vec<u8>) {
        let boundary = format!("----KoraFSBoundary{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0));
        let mut body = Vec::with_capacity(512);
        for (k, v) in fields {
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes(),
            );
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={boundary}"), body)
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
            .send().await.map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        // qBittorrent v5.x returns HTTP 204 No Content (empty body) when WebUI\LocalHostAuth=false
        let ok = status == reqwest::StatusCode::NO_CONTENT || text.trim() == "Ok.";
        if !ok {
            self.logged_in.store(false, Ordering::Relaxed);
            return Err(AppError::BadRequest(format!(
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
            "export_dir": "",
            "export_dir_fin": "",
            "max_ratio_enabled": true,
            "max_ratio": 0,
            "max_seeding_time_enabled": true,
            "max_seeding_time": 0,
            "max_ratio_act": 0,
        });
        let save_dir = self.cfg.save_path.trim();
        if !save_dir.is_empty() {
            prefs["save_path"] = serde_json::json!(save_dir);
        }
        let _ = self.post_qb("/api/v2/app/setPreferences").form(&[("json", &prefs.to_string())]).send().await;
    }

    /// 每次添加新任务前实时拉取最新 trackers 并写入 qBittorrent 全局自动附加 trackers 配置（qBittorrent v5.x）
    pub async fn sync_trackers(&self) -> Vec<String> {
        let trackers = if self.cfg.auto_trackers { crate::trackers::fetch_latest_trackers_fast().await } else { Vec::new() };
        if trackers.is_empty() {
            return trackers;
        }
        let joined = crate::trackers::join_for_qb(&trackers);
        let this = self.clone();
        tokio::spawn(async move {
            let prefs = serde_json::json!({
                "add_trackers_enabled": true,
                "add_trackers": joined,
            });
            let _ = this.post_qb_form("/api/v2/app/setPreferences", &[("json", &prefs.to_string())]).await;
        });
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

    /// 立即通过 WebUI API 同步默认保存目录与元数据策略（无需重启 qBittorrent）
    pub async fn sync_save_path(&self) {
        let save_dir = self.cfg.save_path.trim();
        if save_dir.is_empty() {
            return;
        }
        let Ok(_) = self.ensure_login().await else { return };
        let prefs = serde_json::json!({
            "save_path": save_dir,
            "temp_path_enabled": false,
            "export_dir": "",
            "export_dir_fin": "",
            "max_ratio_enabled": true,
            "max_ratio": 0,
            "max_seeding_time_enabled": true,
            "max_seeding_time": 0,
            "max_ratio_act": 0,
        });
        let _ = self
            .post_qb_form("/api/v2/app/setPreferences", &[("json", &prefs.to_string())])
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
            .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self.client.get(&url).send().await
                .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        }
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!("qBittorrent 查询列表失败 (HTTP {})", resp.status().as_u16())));
        }
        let items: Vec<serde_json::Value> = resp.json().await.map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;

        let base = self.cfg.url.trim_end_matches('/');
        let mut out = Vec::with_capacity(items.len());
        let mut probe_budget = 16usize;
        for v in items {
            let st = v["state"].as_str().unwrap_or("");
            let st_low = st.to_ascii_lowercase();
            let prog_val = v["progress"].as_f64().unwrap_or(0.0);
            let size_val = v["size"].as_u64().unwrap_or(0);
            let amount_left = v["amount_left"].as_u64().unwrap_or(u64::MAX);
            let is_complete_bytes = prog_val >= 0.9999 || (size_val > 0 && amount_left == 0);
            let status = if st_low.contains("metadl") { "metadata" }
                else if st_low.contains("error") || st == "missingFiles" || st == "unknown" { "error" }
                else if st_low == "stoppedup"
                    || st_low == "pausedup"
                    || ((st_low == "checkingup" || st_low == "moving" || st_low == "checkingresumedata") && is_complete_bytes)
                { "completed" }
                else if st_low.contains("stopped") || st_low == "pauseddl" { "paused" }
                else if st.contains("UP") || st_low == "uploading" { "seeding" }
                else if is_complete_bytes { "completed" }
                else { "downloading" };
            let seen_complete = v["seen_complete"]
                .as_i64()
                .filter(|&t| t > 0)
                .or_else(|| v["completion_on"].as_i64().filter(|&t| t > 0))
                .map(|t| t.saturating_mul(1000));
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
                if let Ok(resp) = self.client.get(format!("{base}/api/v2/torrents/files?hash={hash}")).send().await
                    && let Ok(files) = resp.json::<Vec<serde_json::Value>>().await
                    && !files.is_empty()
                {
                    let found = files.iter().any(|f| {
                        f["name"].as_str().is_some_and(crate::model::is_video_filename)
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
            let info_hash = if hash.len() >= 32 { Some(hash.to_ascii_lowercase()) } else { None };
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
                seen_complete,
                error_message: if status == "error" {
                    Some(if st == "missingFiles" { "文件丢失，可点击重试重新校验".into() } else { format!("状态异常: {st}") })
                } else {
                    None
                },
                info_hash,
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
        let clean_rename = rename.map(str::trim).filter(|s| !s.is_empty());
        let has_single_btih = !urls.contains('\n') && extract_btih(urls).is_some();
        let stage_dir = if clean_rename.is_some() && has_single_btih {
            dir.and_then(|p| crate::hub::make_meta_stage_dir(p, "qb"))
        } else {
            None
        };
        if let Some(ref sd) = stage_dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", sd.to_string_lossy().into_owned()));
        } else if let Some(p) = dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", p.to_string()));
        }
        if let Some(r) = clean_rename {
            fields.push(("rename", r.to_string()));
        }
        let (ctype, body) = Self::build_fields_multipart(&fields);
        let mut resp = self.post_qb("/api/v2/torrents/add")
            .header(reqwest::header::CONTENT_TYPE, ctype.clone())
            .body(body.clone())
            .send().await.map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self.post_qb("/api/v2/torrents/add")
                .header(reqwest::header::CONTENT_TYPE, ctype)
                .body(body)
                .send().await.map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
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
        // 提交成功后在后台异步补挂 trackers；若存在跨引擎冲突则等元数据就绪后原地改目录/单文件名并移回目标目录
        if !urls.contains('\n')
            && let Some(hash) = extract_btih(urls)
        {
            if !trackers.is_empty() {
                let eng = self.clone();
                let trs = trackers.to_vec();
                let h = hash.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    eng.add_trackers_to_torrent(&h, &trs).await;
                });
            }
            if let (Some(sd), Some(target_dir)) = (stage_dir, dir) {
                let eng = self.clone();
                let td = target_dir.to_string();
                tokio::spawn(async move {
                    eng.finalize_isolated_magnet(&hash, &sd, &td).await;
                });
            }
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
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"torrents\"; filename=\"{safe_name}\"\r\nContent-Type: application/x-bittorrent\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(torrent_bytes);
        body.extend_from_slice(b"\r\n");
        for (k, v) in fields {
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes(),
            );
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={boundary}"), body)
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
        let clean_rename = rename.map(str::trim).filter(|s| !s.is_empty());
        let need_isolate = clean_rename.is_some();
        let tag = if need_isolate {
            Some(format!("korafs_iso_{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)))
        } else {
            None
        };
        let mut fields = vec![
            ("stopped", if need_isolate { "true" } else { "false" }.to_string()),
            ("useDownloadPath", "false".to_string()),
            ("contentLayout", "Original".to_string()),
        ];
        if let Some(ref t) = tag {
            fields.push(("tags", t.clone()));
        }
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
        let (ctype, body) = Self::build_torrent_multipart(torrent_bytes, filename, &fields);
        let mut resp = self
            .post_qb("/api/v2/torrents/add")
            .header(reqwest::header::CONTENT_TYPE, ctype.clone())
            .body(body.clone())
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self
                .post_qb("/api/v2/torrents/add")
                .header(reqwest::header::CONTENT_TYPE, ctype)
                .body(body)
                .send()
                .await
                .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        }
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!("qBittorrent 添加种子失败 ({})", resp.status())));
        }
        if let Some(t) = tag {
            for _ in 0..20 {
                if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/info?tag={t}")).await
                    && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
                    && let Some(info) = list.first()
                    && let Some(hash) = info["hash"].as_str()
                    && !hash.is_empty()
                {
                    let orig_title = info["name"].as_str().unwrap_or("");
                    let mut current_paths = HashMap::new();
                    if let Ok(fr) = self.get_qb(&format!("/api/v2/torrents/files?hash={hash}")).await
                        && let Ok(items) = fr.json::<Vec<serde_json::Value>>().await
                    {
                        for (i, v) in items.iter().enumerate() {
                            let idx = v["index"].as_u64().map(|n| n as usize).unwrap_or(i);
                            if let Some(name) = v["name"].as_str() {
                                current_paths.insert(idx, name.to_string());
                            }
                        }
                    }
                    let _ = self.rename_root_in_place(hash, orig_title, &current_paths, clean_rename, true).await;
                    let _ = self.action(hash, "resume").await;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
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
        let tag = format!("korafs_inspect_{}", chrono::Utc::now().timestamp_millis());
        let mut fields = vec![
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
        let stage_dir = dir.and_then(|d| crate::hub::make_meta_stage_dir(d, "qb"));
        struct TorrentInspectGuard {
            engine: QbEngine,
            hash: Option<String>,
            dir: Option<std::path::PathBuf>,
            armed: bool,
        }
        impl Drop for TorrentInspectGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let engine = self.engine.clone();
                let hash = self.hash.clone();
                let dir = self.dir.clone();
                tokio::spawn(async move {
                    if let Some(ref h) = hash {
                        let _ = engine.action_with_opts(h, "delete", true).await;
                        if let Ok(mut map) = engine.inspected_stage_dirs.lock() {
                            map.remove(h);
                        }
                    }
                    if let Some(ref sd) = dir {
                        crate::hub::cleanup_meta_stage_dir(sd);
                    }
                });
            }
        }
        let mut guard = TorrentInspectGuard {
            engine: self.clone(),
            hash: None,
            dir: stage_dir.clone(),
            armed: true,
        };
        if let Some(ref sd) = stage_dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", sd.to_string_lossy().into_owned()));
        } else if let Some(d) = dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", d.to_string()));
        }
        let (ctype, body) = Self::build_torrent_multipart(torrent_bytes, filename, &fields);
        let mut resp = self
            .post_qb("/api/v2/torrents/add")
            .header(reqwest::header::CONTENT_TYPE, ctype.clone())
            .body(body.clone())
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login().await?;
            resp = self
                .post_qb("/api/v2/torrents/add")
                .header(reqwest::header::CONTENT_TYPE, ctype)
                .body(body)
                .send()
                .await
                .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        }
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!("种子文件无法被 qBittorrent 解析 ({})", resp.status())));
        }

        let mut hash = String::new();
        let mut title = filename.trim_end_matches(".torrent").to_string();
        for _ in 0..24 {
            if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/info?tag={tag}")).await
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
        guard.hash = Some(hash.clone());
        if let Some(ref sd) = stage_dir
            && let Ok(mut map) = self.inspected_stage_dirs.lock()
        {
            if map.len() > 512 {
                map.clear();
            }
            map.insert(hash.clone(), sd.clone());
        }
        self.add_trackers_to_torrent(&hash, &trackers).await;
        let _ = self.action(&hash, "pause").await;

        for _ in 0..20 {
            if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/files?hash={hash}")).await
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
                guard.armed = false;
                return Ok((hash, title, files));
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        Err(AppError::BadRequest("未能解析种子内文件列表".into()))
    }

    pub async fn action(&self, id: &str, act: &str) -> Result<(), AppError> {
        self.action_with_opts(id, act, false).await
    }

    pub async fn action_with_opts(&self, id: &str, act: &str, delete_files: bool) -> Result<(), AppError> {
        self.ensure_login().await?;
        let mut cleanup_targets: Vec<std::path::PathBuf> = Vec::new();
        let mut cleanup_roots: Vec<std::path::PathBuf> = Vec::new();
        if act == "delete" {
            if !self.cfg.save_path.trim().is_empty() {
                cleanup_roots.push(std::path::PathBuf::from(self.cfg.save_path.trim()));
            }
            if let Ok(mut map) = self.inspected_stage_dirs.lock() {
                for h in id.split('|') {
                    if let Some(sd) = map.remove(h) {
                        if let Some(meta_p) = sd.parent()
                            && let Some(base_p) = meta_p.parent()
                        {
                            cleanup_roots.push(base_p.to_path_buf());
                        }
                        cleanup_targets.push(sd);
                    }
                }
            }
            if delete_files
                && let Ok(resp) = self.get_qb(&format!("/api/v2/torrents/info?hashes={id}")).await
                && let Ok(list) = resp.json::<Vec<serde_json::Value>>().await
            {
                for item in list {
                    let sp = item["save_path"].as_str().map(str::trim).filter(|s| !s.is_empty());
                    if let Some(s) = sp {
                        let sp_path = std::path::PathBuf::from(s);
                        if let Some(parent) = sp_path.parent()
                            && parent.file_name().and_then(|n| n.to_str()) == Some(".korafs-meta")
                        {
                            if let Some(base_p) = parent.parent() {
                                cleanup_roots.push(base_p.to_path_buf());
                            }
                            cleanup_targets.push(sp_path.clone());
                        } else {
                            cleanup_roots.push(sp_path.clone());
                        }
                    }
                    // 仅按真实磁盘 root_path / content_path 收集删除目标，避免按未改名的展示名误删其他同名文件/目录
                    if let Some(rp) = item["root_path"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        cleanup_targets.push(std::path::PathBuf::from(rp));
                    }
                    if let Some(cp) = item["content_path"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        cleanup_targets.push(std::path::PathBuf::from(cp));
                    }
                }
            }
        }
        let del_flag = if delete_files { "true" } else { "false" };
        let (path, form): (&str, Vec<(&str, &str)>) = match act {
            "pause" => ("/api/v2/torrents/stop", vec![("hashes", id)]),
            "resume" => ("/api/v2/torrents/start", vec![("hashes", id)]),
            "retry" => {
                let _ = self.post_qb_form("/api/v2/torrents/recheck", &[("hashes", id)]).await;
                ("/api/v2/torrents/start", vec![("hashes", id)])
            }
            "delete" => ("/api/v2/torrents/delete", vec![("hashes", id), ("deleteFiles", del_flag)]),
            _ => return Err(AppError::BadRequest("未知操作".into())),
        };
        let resp = self.post_qb_form(path, &form).await?;
        // 删除操作保持幂等：若异常任务或已消失任务返回 404/409 则视为删除成功
        if act == "delete" && (resp.status() == reqwest::StatusCode::NOT_FOUND || resp.status() == reqwest::StatusCode::CONFLICT) {
            if !cleanup_targets.is_empty() {
                crate::hub::spawn_zero_residue_cleanup(cleanup_targets, cleanup_roots);
            }
            return Ok(());
        }
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!("qBittorrent 操作失败 ({})", resp.status())));
        }
        if act == "delete" {
            if let Ok(mut m) = self.video_cache.lock() {
                for h in id.split('|') {
                    m.remove(h);
                }
            }
            if !cleanup_targets.is_empty() {
                crate::hub::spawn_zero_residue_cleanup(cleanup_targets, cleanup_roots);
            }
        }
        Ok(())
    }

    /// 活跃态添加磁力并轮询等待 DHT 元数据，取回全部文件列表后立即暂停供前端勾选及改名
    pub async fn inspect_magnet(&self, magnet: &str, save_path: Option<&str>) -> Result<(String, String, Vec<crate::model::InspectFile>), AppError> {
        self.ensure_login().await?;
        let trackers = self.sync_trackers().await;
        let hash = extract_btih(magnet).ok_or_else(|| AppError::BadRequest("无效的磁力链接哈希".into()))?;
        let existing_info: Vec<serde_json::Value> = match self
            .get_qb(&format!("/api/v2/torrents/info?hashes={hash}"))
            .await
        {
            Ok(r) => r.json::<Vec<serde_json::Value>>().await.unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        struct QbInspectGuard {
            engine: QbEngine,
            hash: String,
            added_torrent: bool,
            stage_dir: Option<std::path::PathBuf>,
            armed: bool,
        }
        impl Drop for QbInspectGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let engine = self.engine.clone();
                let hash = self.hash.clone();
                let added_torrent = self.added_torrent;
                let stage_dir = self.stage_dir.clone();
                tokio::spawn(async move {
                    if added_torrent {
                        let _ = engine.action_with_opts(&hash, "delete", true).await;
                    }
                    if let Ok(mut map) = engine.inspected_stage_dirs.lock() {
                        map.remove(&hash);
                    }
                    if let Some(sd) = stage_dir {
                        crate::hub::cleanup_meta_stage_dir(&sd);
                    }
                });
            }
        }

        let existed = !existing_info.is_empty();
        let mut guard = QbInspectGuard {
            engine: self.clone(),
            hash: hash.clone(),
            added_torrent: false,
            stage_dir: None,
            armed: !existed,
        };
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
            let stage_dir = dir.and_then(|d| crate::hub::make_meta_stage_dir(d, "qb"));
            if let Some(ref sd) = stage_dir {
                form.push(("autoTMM", "false".to_string()));
                form.push(("savepath", sd.to_string_lossy().into_owned()));
                guard.stage_dir = Some(sd.clone());
                if let Ok(mut map) = self.inspected_stage_dirs.lock() {
                    if map.len() > 512 {
                        map.clear();
                    }
                    map.insert(hash.clone(), sd.clone());
                }
            } else if let Some(d) = dir {
                form.push(("autoTMM", "false".to_string()));
                form.push(("savepath", d.to_string()));
            }
            let (ctype, body) = Self::build_fields_multipart(&form);
            let mut resp = self.post_qb("/api/v2/torrents/add")
                .header(reqwest::header::CONTENT_TYPE, ctype.clone())
                .body(body.clone())
                .send().await.map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
            if resp.status() == reqwest::StatusCode::FORBIDDEN {
                self.force_login().await?;
                resp = self.post_qb("/api/v2/torrents/add")
                    .header(reqwest::header::CONTENT_TYPE, ctype)
                    .body(body)
                    .send().await.map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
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
            guard.added_torrent = true;
            self.add_trackers_to_torrent(&hash, &trackers).await;
            let _ = self.action(&hash, "resume").await;
        }

        for _ in 0..60 {
            let resp = self.get_qb(&format!("/api/v2/torrents/files?hash={hash}")).await?;
            if let Ok(items) = resp.json::<Vec<serde_json::Value>>().await
                && !items.is_empty()
            {
                let _ = self.action(&hash, "pause").await;
                let mut title = hash.clone();
                if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/info?hashes={hash}")).await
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
                guard.armed = false;
                return Ok((hash.clone(), title, files));
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Err(AppError::BadRequest("解析元数据超时".into()))
    }

    /// 获取合集种子内的全部文件列表（含单文件进度与下载速度）
    pub async fn list_files(&self, hash: &str) -> Result<Vec<crate::model::TaskFileEntry>, AppError> {
        self.ensure_login().await?;
        let base = self.cfg.url.trim_end_matches('/');
        let (save_dir, task_speed, task_seen_complete) = if let Ok(ir) = self
            .client
            .get(format!("{base}/api/v2/torrents/info?hashes={hash}"))
            .send()
            .await
            && let Ok(infos) = ir.json::<Vec<serde_json::Value>>().await
            && let Some(first) = infos.first()
        {
            let sc = first["seen_complete"]
                .as_i64()
                .filter(|&t| t > 0)
                .or_else(|| first["completion_on"].as_i64().filter(|&t| t > 0))
                .map(|t| t.saturating_mul(1000));
            (
                first["save_path"].as_str().unwrap_or(&self.cfg.save_path).to_string(),
                first["dlspeed"].as_u64().unwrap_or(0),
                sc,
            )
        } else {
            (self.cfg.save_path.clone(), 0, None)
        };
        let resp = self
            .client
            .get(format!("{base}/api/v2/torrents/files?hash={hash}"))
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::NotFound("未找到种子任务".into()));
        }
        let items: Vec<serde_json::Value> = resp.json().await.map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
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
        let now_ms = chrono::Utc::now().timestamp_millis();
        Ok(classified
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let prog = items.get(i).and_then(|v| v["progress"].as_f64()).unwrap_or(0.0) * 100.0;
                let avail = items.get(i).and_then(|v| v["availability"].as_f64()).unwrap_or(-1.0);
                let key = format!("{}:{}", hash, f.index);
                let seen_complete = if avail >= 0.999 || prog >= 99.9 {
                    let ts = if prog >= 99.9 {
                        task_seen_complete.unwrap_or(now_ms)
                    } else {
                        now_ms
                    };
                    if let Ok(mut m) = self.file_seen_complete_map.lock() {
                        m.insert(key, ts);
                    }
                    Some(ts)
                } else {
                    self.file_seen_complete_map
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&key).copied())
                };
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
                    seen_complete,
                    local_mount: None,
                    local_path: None,
                    disk_path,
                }
            })
            .collect())
    }

    #[expect(clippy::too_many_arguments)]
    pub async fn commit_selected(
        &self,
        hash: &str,
        selected: &[usize],
        all_indices: &[usize],
        save_path: Option<&str>,
        title: Option<&str>,
        conflict_isolate: bool,
        renames: &[crate::hub::FileRenameItem],
    ) -> Result<(), AppError> {
        self.ensure_login().await?;
        let _ = self.action(hash, "pause").await;
        let mut orig_title = String::new();
        let mut current_save_path = String::new();
        if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/info?hashes={hash}")).await
            && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
            && let Some(info) = list.first()
        {
            orig_title = info["name"].as_str().unwrap_or("").to_string();
            current_save_path = info["save_path"].as_str().unwrap_or("").trim_end_matches('/').to_string();
        }

        let mut current_paths: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
        if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/files?hash={hash}")).await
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

        // 先在暂存目录内完成根目录/单文件改名，再 setLocation 移入目标目录，彻底避免碰触其他引擎的同名目录
        self.rename_root_in_place(hash, &orig_title, &current_paths, title, conflict_isolate).await?;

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
            let loc_resp = self
                .post_qb_form("/api/v2/torrents/setLocation", &[("hashes", hash), ("location", loc)])
                .await?;
            if !loc_resp.status().is_success() {
                return Err(AppError::BadRequest(format!(
                    "qBittorrent 切换保存目录失败 (HTTP {})",
                    loc_resp.status().as_u16()
                )));
            }
        }
        if let Some(sd) = self.inspected_stage_dirs.lock().ok().and_then(|mut m| m.remove(hash)) {
            let eng = self.clone();
            let h = hash.to_string();
            tokio::spawn(async move {
                let sd_str = sd.to_string_lossy().trim_end_matches('/').to_string();
                for _ in 0..20 {
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    if let Ok(ir) = eng.get_qb(&format!("/api/v2/torrents/info?hashes={h}")).await
                        && let Ok(list) = ir.json::<Vec<serde_json::Value>>().await
                        && let Some(info) = list.first()
                    {
                        let cur_sp = info["save_path"].as_str().unwrap_or("").trim_end_matches('/');
                        if !cur_sp.is_empty() && cur_sp != sd_str {
                            break;
                        }
                    }
                }
                crate::hub::cleanup_meta_stage_dir(&sd);
            });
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
