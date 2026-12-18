use base64::Engine as _;
use korafs_core::{config::TransmissionConfig, error::AppError};
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::RwLock;

use crate::model::{is_video_filename, DownloadTask, InspectFile, TaskFileEntry};

/// Transmission 4.x+ JSON-RPC 客户端（支持自动 409 Session-Id 握手、自动拉取 Trackers、单文件速率与重试）
#[derive(Clone)]
pub struct TransmissionClient {
    cfg: TransmissionConfig,
    client: Client,
    session_id: Arc<RwLock<String>>,
    seen_complete_map: Arc<Mutex<HashMap<String, i64>>>,
    file_seen_complete_map: Arc<Mutex<HashMap<String, i64>>>,
    inspected_stage_dirs: Arc<Mutex<HashMap<String, std::path::PathBuf>>>,
}

impl TransmissionClient {
    pub fn new(cfg: TransmissionConfig) -> Self {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .unwrap_or_default();
        Self {
            cfg,
            client,
            session_id: Arc::new(RwLock::new(String::new())),
            seen_complete_map: Arc::new(Mutex::new(HashMap::new())),
            file_seen_complete_map: Arc::new(Mutex::new(HashMap::new())),
            inspected_stage_dirs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    async fn rename_root_if_needed(
        &self,
        hash: &str,
        target_title: Option<&str>,
        conflict_isolate: bool,
        renames: &[crate::hub::FileRenameItem],
    ) {
        let Ok(info) = self
            .rpc(
                "torrent-get",
                json!({ "ids": [hash], "fields": ["name", "files"] }),
            )
            .await
        else {
            return;
        };
        let Some(t) = info["torrents"].as_array().and_then(|a| a.first()) else {
            return;
        };
        let files: Vec<String> = t["files"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|f| f["name"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        if files.is_empty() {
            return;
        }
        // 先应用单文件显式改名（Transmission torrent-rename-path 仅接受目标 basename）
        for r in renames {
            let Some(new_rel) = crate::hub::sanitize_rel_path(&r.new_path) else {
                continue;
            };
            let old_rel = files.get(r.index).cloned().unwrap_or_else(|| r.old_path.clone());
            if old_rel.is_empty() || old_rel == new_rel {
                continue;
            }
            if let Some(new_base) = new_rel.rsplit('/').next().filter(|s| !s.is_empty()) {
                let _ = self
                    .rpc(
                        "torrent-rename-path",
                        json!({ "ids": [hash], "path": old_rel, "name": new_base }),
                    )
                    .await;
            }
        }

        let is_single = files.len() == 1 && !files[0].contains('/');
        let orig_root = if is_single {
            files[0].clone()
        } else {
            let first_seg = files[0].split('/').next().unwrap_or("").to_string();
            if !first_seg.is_empty() && files.iter().all(|f| f.starts_with(&format!("{first_seg}/"))) {
                first_seg
            } else {
                t["name"].as_str().unwrap_or("").to_string()
            }
        };
        if orig_root.is_empty() {
            return;
        }

        let clean_title = target_title.and_then(crate::hub::sanitize_single_segment);
        let desired_root = if is_single {
            let base = clean_title.unwrap_or_else(|| orig_root.clone());
            if conflict_isolate {
                crate::hub::append_engine_suffix_for_file(&base, "transmission")
            } else {
                base
            }
        } else {
            let base = clean_title.unwrap_or_else(|| orig_root.clone());
            if conflict_isolate {
                crate::hub::append_engine_suffix_for_dir(&base, "transmission")
            } else {
                base
            }
        };

        if !desired_root.is_empty() && desired_root != orig_root {
            let _ = self
                .rpc(
                    "torrent-rename-path",
                    json!({ "ids": [hash], "path": orig_root, "name": desired_root }),
                )
                .await;
        }
    }

    async fn start_torrent_now(&self, ids: Value) -> Result<(), AppError> {
        if self.rpc("torrent-start-now", json!({ "ids": ids.clone() })).await.is_ok() {
            return Ok(());
        }
        self.rpc("torrent-start", json!({ "ids": ids })).await?;
        Ok(())
    }

    async fn finalize_isolated_magnet(&self, hash: &str, stage_dir: &std::path::Path, target_dir: &str) {
        for _ in 0..180 {
            if let Ok(info) = self
                .rpc(
                    "torrent-get",
                    json!({ "ids": [hash], "fields": ["files", "downloadedEver", "haveValid", "haveUnchecked"] }),
                )
                .await
                && let Some(t) = info["torrents"].as_array().and_then(|a| a.first())
                && t["files"].as_array().is_some_and(|arr| !arr.is_empty())
            {
                    let has_data = t["downloadedEver"].as_u64().unwrap_or(0) > 0
                        || t["haveValid"].as_u64().unwrap_or(0) > 0
                        || t["haveUnchecked"].as_u64().unwrap_or(0) > 0;
                    let _ = self.rpc("torrent-stop", json!({ "ids": [hash] })).await;
                    self.rename_root_if_needed(hash, None, true, &[]).await;
                    let _ = self
                        .rpc(
                            "torrent-set-location",
                            json!({ "ids": [hash], "location": target_dir, "move": has_data }),
                        )
                        .await;
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    let _ = self.start_torrent_now(json!([hash])).await;
                    for _ in 0..6 {
                        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                        if let Ok(st_info) = self
                            .rpc("torrent-get", json!({ "ids": [hash], "fields": ["status", "isFinished", "leftUntilDone"] }))
                            .await
                            && let Some(st) = st_info["torrents"].as_array().and_then(|a| a.first())
                        {
                            let raw_st = st["status"].as_i64().unwrap_or(0);
                            let finished = st["isFinished"].as_bool().unwrap_or(false)
                                || st["leftUntilDone"].as_u64() == Some(0);
                            if raw_st != 0 || finished {
                                break;
                            }
                            let _ = self.start_torrent_now(json!([hash])).await;
                        }
                    }
                crate::hub::cleanup_meta_stage_dir(stage_dir);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        }
    }

    pub fn default_save_path(&self) -> &str {
        self.cfg.save_path.trim()
    }

    fn rpc_url(&self) -> String {
        let u = self.cfg.rpc_url.trim().trim_end_matches('/');
        if u.ends_with("/transmission/rpc") {
            u.to_string()
        } else {
            format!("{u}/transmission/rpc")
        }
    }

    async fn rpc(&self, method: &str, arguments: Value) -> Result<Value, AppError> {
        let url = self.rpc_url();
        if url.is_empty() || url == "/transmission/rpc" {
            return Err(AppError::BadRequest("Transmission RPC 地址未配置".into()));
        }
        let body = json!({
            "method": method,
            "arguments": arguments,
        });

        for attempt in 0..2 {
            let sid = self.session_id.read().await.clone();
            let mut req = self.client.post(&url).json(&body);
            if !sid.is_empty() {
                req = req.header("X-Transmission-Session-Id", sid);
            }
            if !self.cfg.username.trim().is_empty() {
                req = req.basic_auth(self.cfg.username.trim(), Some(self.cfg.password.as_str()));
            }
            let resp = req
                .send()
                .await
                .map_err(|e| AppError::BadRequest(format!("Transmission 连接失败: {e}")))?;

            if resp.status().as_u16() == 409
                && attempt == 0
                && let Some(new_sid) = resp
                    .headers()
                    .get("X-Transmission-Session-Id")
                    .and_then(|v| v.to_str().ok())
            {
                *self.session_id.write().await = new_sid.to_string();
                continue;
            }
            if !resp.status().is_success() {
                return Err(AppError::BadRequest(format!(
                    "Transmission HTTP {}",
                    resp.status()
                )));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| AppError::BadRequest(format!("Transmission 响应解析失败: {e}")))?;
            let res_str = val["result"].as_str().unwrap_or("");
            if res_str != "success" {
                return Err(AppError::BadRequest(format!(
                    "Transmission RPC 错误: {res_str}"
                )));
            }
            return Ok(val["arguments"].clone());
        }

        Err(AppError::BadRequest(
            "Transmission Session 握手失败".into(),
        ))
    }

    /// 立即通过 RPC session-set 同步默认保存目录与种子清理策略（无需重启 Transmission）
    pub async fn sync_save_path(&self) {
        let save_dir = self.cfg.save_path.trim();
        if save_dir.is_empty() {
            return;
        }
        let _ = self
            .rpc(
                "session-set",
                json!({
                    "download-dir": save_dir,
                    "incomplete-dir-enabled": false,
                    "trash-original-torrent-files": true,
                    "seedRatioLimited": true,
                    "seedRatioLimit": 0,
                    "idle-seeding-limit-enabled": true,
                    "idle-seeding-limit": 0,
                }),
            )
            .await;
    }

    pub async fn test_connection(&self) -> Result<String, String> {
        let args = self
            .rpc("session-get", json!({}))
            .await
            .map_err(|e| e.to_string())?;
        let ver = args["version"].as_str().unwrap_or("unknown");
        Ok(format!("Transmission {ver}"))
    }

    fn is_bt_uri(uri: &str) -> bool {
        let low = uri.trim().to_ascii_lowercase();
        low.starts_with("magnet:") || low.ends_with(".torrent")
    }

    /// 同步公共 Trackers 到 Transmission 4.0+ 全局 default-trackers（自动附加到所有公开种子，绝不覆盖私有/原种子 Tracker）
    pub async fn sync_trackers(&self) -> Vec<String> {
        if !self.cfg.auto_trackers {
            return Vec::new();
        }
        let list = crate::trackers::fetch_latest_trackers_fast().await;
        if list.is_empty() {
            return list;
        }
        let joined = list.join("\n");
        let this = self.clone();
        tokio::spawn(async move {
            let _ = this
                .rpc("session-set", json!({ "default-trackers": joined }))
                .await;
        });
        list
    }

    async fn attach_trackers_if_enabled(&self, id_or_hash: Value) {
        if !self.cfg.auto_trackers {
            return;
        }
        let list = self.sync_trackers().await;
        if list.is_empty() {
            return;
        }
        // Transmission 4.x 中 torrent-set.trackerList 为全量替换语义，必须先合并保留种子原有 trackers 避免丢失
        let mut merged_lines: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        if let Ok(args) = self
            .rpc(
                "torrent-get",
                json!({
                    "ids": [id_or_hash.clone()],
                    "fields": ["trackerList", "trackers"],
                }),
            )
            .await
            && let Some(t) = args["torrents"].as_array().and_then(|a| a.first())
        {
            if let Some(existing_str) = t["trackerList"].as_str() {
                for line in existing_str.lines() {
                    let tr = line.trim();
                    if !tr.is_empty() && seen.insert(tr.to_string()) {
                        merged_lines.push(tr.to_string());
                    }
                }
            } else if let Some(arr) = t["trackers"].as_array() {
                for tr_obj in arr {
                    if let Some(ann) = tr_obj["announce"].as_str().map(str::trim)
                        && !ann.is_empty()
                        && seen.insert(ann.to_string())
                    {
                        merged_lines.push(ann.to_string());
                    }
                }
            }
        }
        for tr in &list {
            if seen.insert(tr.clone()) {
                merged_lines.push(tr.clone());
            }
        }
        let tracker_list_str = merged_lines.join("\n\n");
        let _ = self
            .rpc(
                "torrent-set",
                json!({
                    "ids": [id_or_hash],
                    "trackerList": tracker_list_str,
                }),
            )
            .await;
    }

    pub async fn list(&self) -> Result<Vec<DownloadTask>, AppError> {
        let args = self
            .rpc(
                "torrent-get",
                json!({
                    "fields": [
                        "id", "hashString", "name", "status", "percentDone",
                        "metadataPercentComplete", "totalSize", "sizeWhenDone",
                        "leftUntilDone", "desiredAvailable", "isFinished",
                        "doneDate", "activityDate", "rateDownload", "rateUpload",
                        "downloadDir", "addedDate", "error", "errorString", "files"
                    ]
                }),
            )
            .await?;

        let arr = args["torrents"].as_array().cloned().unwrap_or_default();
        let mut out = Vec::with_capacity(arr.len());
        for t in arr {
            let hash = t["hashString"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| t["id"].as_i64().unwrap_or(0).to_string());
            let name = t["name"].as_str().unwrap_or(&hash).to_string();
            let raw_status = t["status"].as_i64().unwrap_or(0);
            let err_code = t["error"].as_i64().unwrap_or(0);
            let err_str = t["errorString"].as_str().unwrap_or("").trim().to_string();
            let pct_done = t["percentDone"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
            let meta_pct = t["metadataPercentComplete"].as_f64().unwrap_or(1.0);
            let total = t["sizeWhenDone"]
                .as_u64()
                .or_else(|| t["totalSize"].as_u64())
                .unwrap_or(0);
            let left = t["leftUntilDone"].as_u64().unwrap_or(0);
            let desired_available = t["desiredAvailable"].as_u64().unwrap_or(0);
            let is_finished = t["isFinished"].as_bool().unwrap_or(false);
            let done_date = t["doneDate"].as_i64().unwrap_or(0);
            let activity_date = t["activityDate"].as_i64().unwrap_or(0);
            let completed = total.saturating_sub(left);
            let dl_speed = t["rateDownload"].as_u64().unwrap_or(0);
            let ul_speed = t["rateUpload"].as_u64().unwrap_or(0);
            let save_path = t["downloadDir"].as_str().unwrap_or("").to_string();
            let created_at = t["addedDate"].as_i64().unwrap_or(0) * 1000;

            // Transmission: 1=tracker warning, 2=tracker error (non-fatal with DHT/PEX/WebSeed), 3=local fatal error
            let is_done_bytes = total > 0 && left == 0 && pct_done >= 0.9999 && meta_pct >= 1.0;
            let status = if err_code >= 3 {
                "error"
            } else if meta_pct < 1.0 && raw_status != 0 {
                "metadata"
            } else {
                match raw_status {
                    0 => {
                        if is_finished || is_done_bytes {
                            "completed"
                        } else {
                            "paused"
                        }
                    }
                    1..=4 => {
                        if is_done_bytes {
                            "completed"
                        } else {
                            "downloading"
                        }
                    }
                    5 | 6 => "seeding",
                    _ => "paused",
                }
            };

            let now_ms = chrono::Utc::now().timestamp_millis();
            let seen_complete = if done_date > 0 {
                let ts = done_date.saturating_mul(1000);
                if let Ok(mut map) = self.seen_complete_map.lock() {
                    map.insert(hash.clone(), ts);
                }
                Some(ts)
            } else if is_done_bytes || is_finished {
                let ts = if activity_date > 0 {
                    activity_date.saturating_mul(1000)
                } else if let Ok(map) = self.seen_complete_map.lock()
                    && let Some(&prev) = map.get(&hash)
                {
                    prev
                } else {
                    now_ms
                };
                if let Ok(mut map) = self.seen_complete_map.lock() {
                    map.entry(hash.clone()).or_insert(ts);
                }
                Some(ts)
            } else if left > 0 && desired_available >= left {
                if let Ok(mut map) = self.seen_complete_map.lock() {
                    map.insert(hash.clone(), now_ms);
                }
                Some(now_ms)
            } else {
                self.seen_complete_map.lock().ok().and_then(|m| m.get(&hash).copied())
            };

            let has_video = t["files"]
                .as_array()
                .map(|fs| {
                    fs.iter().any(|f| {
                        f["name"]
                            .as_str()
                            .map(is_video_filename)
                            .unwrap_or(false)
                    })
                })
                .unwrap_or_else(|| is_video_filename(&name));

            let info_hash = if hash.len() >= 32 { Some(hash.to_ascii_lowercase()) } else { None };
            out.push(DownloadTask {
                id: hash,
                engine: "transmission".into(),
                name,
                status: status.into(),
                progress: pct_done * 100.0,
                total_size: total,
                completed_size: completed,
                dl_speed,
                ul_speed,
                save_path,
                has_video,
                created_at,
                seen_complete,
                error_message: if status == "error" && !err_str.is_empty() {
                    Some(err_str)
                } else {
                    None
                },
                info_hash,
            });
        }
        Ok(out)
    }

    pub async fn add(&self, uri: &str, save_path: Option<&str>) -> Result<(), AppError> {
        self.add_with_name(uri, save_path, None).await
    }

    pub async fn add_with_name(&self, uri: &str, save_path: Option<&str>, custom_name: Option<&str>) -> Result<(), AppError> {
        let mut args = serde_json::Map::new();
        args.insert("filename".into(), json!(uri.trim()));
        args.insert("paused".into(), json!(false));
        let base_dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        let need_isolate = custom_name.map(str::trim).is_some_and(|s| !s.is_empty());
        let stage_dir = if need_isolate {
            base_dir.and_then(|d| crate::hub::make_meta_stage_dir(d, "tr"))
        } else {
            None
        };
        if let Some(ref sd) = stage_dir {
            args.insert("download-dir".into(), json!(sd.to_string_lossy()));
        } else if let Some(d) = base_dir {
            args.insert("download-dir".into(), json!(d));
        }
        let res = self.rpc("torrent-add", Value::Object(args)).await?;
        let added_hash = res["torrent-added"]["hashString"]
            .as_str()
            .or_else(|| res["torrent-duplicate"]["hashString"].as_str())
            .map(String::from);
        if let Some(hash) = added_hash {
            if Self::is_bt_uri(uri) {
                let client = self.clone();
                let h = hash.clone();
                tokio::spawn(async move {
                    client.attach_trackers_if_enabled(json!(h)).await;
                });
            }
            if let (Some(sd), Some(target_dir)) = (stage_dir, base_dir) {
                let client = self.clone();
                let td = target_dir.to_string();
                tokio::spawn(async move {
                    client.finalize_isolated_magnet(&hash, &sd, &td).await;
                });
            }
        }
        Ok(())
    }

    pub async fn add_batch(
        &self,
        urls: &[String],
        save_path: Option<&str>,
    ) -> Result<(usize, usize), AppError> {
        let mut ok = 0usize;
        let mut fail = 0usize;
        for u in urls {
            let trimmed = u.trim();
            if trimmed.is_empty() {
                continue;
            }
            if self.add(trimmed, save_path).await.is_ok() {
                ok += 1;
            } else {
                fail += 1;
            }
        }
        Ok((ok, fail))
    }

    pub async fn add_torrent_bytes(
        &self,
        bytes: &[u8],
        save_path: Option<&str>,
        custom_name: Option<&str>,
    ) -> Result<(), AppError> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let mut args = serde_json::Map::new();
        args.insert("metainfo".into(), json!(b64));
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        let need_isolate = custom_name.map(str::trim).is_some_and(|s| !s.is_empty());
        if need_isolate {
            args.insert("paused".into(), json!(true));
        }
        if let Some(d) = dir {
            args.insert("download-dir".into(), json!(d));
        }
        let res = self.rpc("torrent-add", Value::Object(args)).await?;
        if let Some(hash) = res["torrent-added"]["hashString"]
            .as_str()
            .or_else(|| res["torrent-duplicate"]["hashString"].as_str())
        {
            if need_isolate {
                self.rename_root_if_needed(hash, None, true, &[]).await;
                let _ = self.rpc("torrent-start", json!({ "ids": [hash] })).await;
            }
            self.attach_trackers_if_enabled(json!(hash)).await;
        }
        Ok(())
    }

    pub async fn inspect_magnet(
        &self,
        magnet: &str,
        save_path: Option<&str>,
    ) -> Result<(String, String, Vec<InspectFile>), AppError> {
        let mut args = serde_json::Map::new();
        args.insert("filename".into(), json!(magnet.trim()));
        args.insert("paused".into(), json!(false));
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        let stage_dir = dir.and_then(|d| crate::hub::make_meta_stage_dir(d, "tr"));
        if let Some(ref sd) = stage_dir {
            args.insert("download-dir".into(), json!(sd.to_string_lossy()));
        } else if let Some(d) = dir {
            args.insert("download-dir".into(), json!(d));
        }
        struct TrInspectGuard {
            engine: TransmissionClient,
            hash: Option<String>,
            stage_dir: Option<std::path::PathBuf>,
            armed: bool,
        }
        impl Drop for TrInspectGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let engine = self.engine.clone();
                let hash = self.hash.clone();
                let stage_dir = self.stage_dir.clone();
                tokio::spawn(async move {
                    if let Some(ref h) = hash {
                        let _ = engine
                            .rpc("torrent-remove", json!({ "ids": [h], "delete-local-data": true }))
                            .await;
                        if let Ok(mut map) = engine.inspected_stage_dirs.lock() {
                            map.remove(h);
                        }
                    }
                    if let Some(sd) = stage_dir {
                        crate::hub::cleanup_meta_stage_dir(&sd);
                    }
                });
            }
        }

        let mut guard = TrInspectGuard {
            engine: self.clone(),
            hash: None,
            stage_dir: stage_dir.clone(),
            armed: true,
        };
        let res = self.rpc("torrent-add", Value::Object(args)).await?;
        let is_duplicate = res["torrent-duplicate"]["hashString"].as_str().is_some();
        let hash = res["torrent-added"]["hashString"]
            .as_str()
            .or_else(|| res["torrent-duplicate"]["hashString"].as_str())
            .ok_or_else(|| AppError::Internal("Transmission 未返回任务哈希".into()))?
            .to_string();
        if is_duplicate {
            // 重复任务未占用新建的暂存目录：立即清理空闲暂存目录且不移除原有任务
            guard.armed = false;
            if let Some(ref sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(sd);
            }
        } else {
            guard.hash = Some(hash.clone());
            if let Some(ref sd) = stage_dir
                && let Ok(mut map) = self.inspected_stage_dirs.lock()
            {
                if map.len() > 512 {
                    map.clear();
                }
                map.insert(hash.clone(), sd.clone());
            }
        }
        self.attach_trackers_if_enabled(json!(&hash)).await;

        for _ in 0..60 {
            let info = self
                .rpc(
                    "torrent-get",
                    json!({
                        "ids": [&hash],
                        "fields": ["name", "files", "metadataPercentComplete"]
                    }),
                )
                .await?;
            if let Some(t) = info["torrents"].as_array().and_then(|a| a.first()) {
                let files = t["files"].as_array().cloned().unwrap_or_default();
                if !files.is_empty() {
                    let _ = self.rpc("torrent-stop", json!({ "ids": [&hash] })).await;
                    let title = t["name"].as_str().unwrap_or(&hash).to_string();
                    let raw: Vec<InspectFile> = files
                        .iter()
                        .enumerate()
                        .map(|(i, f)| InspectFile {
                            index: i,
                            name: f["name"].as_str().unwrap_or("file").into(),
                            size: f["length"].as_u64().unwrap_or(0),
                            category: "other".into(),
                            is_ad: false,
                            recommended: true,
                        })
                        .collect();
                    guard.armed = false;
                    return Ok((hash, title, crate::filter::classify_and_filter(raw)));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Err(AppError::BadRequest("Transmission 解析磁力元数据超时".into()))
    }

    pub async fn inspect_torrent_bytes(
        &self,
        bytes: &[u8],
        save_path: Option<&str>,
    ) -> Result<(String, String, Vec<InspectFile>), AppError> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let mut args = serde_json::Map::new();
        args.insert("metainfo".into(), json!(b64));
        args.insert("paused".into(), json!(true));
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        let stage_dir = dir.and_then(|d| crate::hub::make_meta_stage_dir(d, "tr"));
        struct TrTorrentGuard {
            engine: TransmissionClient,
            hash: Option<String>,
            dir: Option<std::path::PathBuf>,
            armed: bool,
        }
        impl Drop for TrTorrentGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let engine = self.engine.clone();
                let hash = self.hash.clone();
                let dir = self.dir.clone();
                tokio::spawn(async move {
                    if let Some(ref h) = hash {
                        let _ = engine
                            .rpc("torrent-remove", json!({ "ids": [h], "delete-local-data": true }))
                            .await;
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
        let mut guard = TrTorrentGuard {
            engine: self.clone(),
            hash: None,
            dir: stage_dir.clone(),
            armed: true,
        };
        if let Some(ref sd) = stage_dir {
            args.insert("download-dir".into(), json!(sd.to_string_lossy()));
        } else if let Some(d) = dir {
            args.insert("download-dir".into(), json!(d));
        }
        let res = self.rpc("torrent-add", Value::Object(args)).await?;
        let is_duplicate = res["torrent-duplicate"]["hashString"].as_str().is_some();
        let hash = res["torrent-added"]["hashString"]
            .as_str()
            .or_else(|| res["torrent-duplicate"]["hashString"].as_str())
            .ok_or_else(|| AppError::Internal("Transmission 未返回种子哈希".into()))?
            .to_string();
        if is_duplicate {
            guard.armed = false;
            if let Some(ref sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(sd);
            }
        } else {
            guard.hash = Some(hash.clone());
            if let Some(ref sd) = stage_dir
                && let Ok(mut map) = self.inspected_stage_dirs.lock()
            {
                if map.len() > 512 {
                    map.clear();
                }
                map.insert(hash.clone(), sd.clone());
            }
        }
        self.attach_trackers_if_enabled(json!(&hash)).await;

        let info = self
            .rpc(
                "torrent-get",
                json!({
                    "ids": [&hash],
                    "fields": ["name", "files"]
                }),
            )
            .await?;
        let t = info["torrents"]
            .as_array()
            .and_then(|a| a.first())
            .ok_or_else(|| AppError::NotFound("未找到种子信息".into()))?;
        let title = t["name"].as_str().unwrap_or(&hash).to_string();
        let raw: Vec<InspectFile> = t["files"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(i, f)| InspectFile {
                index: i,
                name: f["name"].as_str().unwrap_or("file").into(),
                size: f["length"].as_u64().unwrap_or(0),
                category: "other".into(),
                is_ad: false,
                recommended: true,
            })
            .collect();
        guard.armed = false;
        Ok((hash, title, crate::filter::classify_and_filter(raw)))
    }

    #[expect(clippy::too_many_arguments)]
    pub async fn commit_selected(
        &self,
        hash: &str,
        selected: &[usize],
        all_indices: &[usize],
        save_path: Option<&str>,
        target_title: Option<&str>,
        conflict_isolate: bool,
        renames: &[crate::hub::FileRenameItem],
    ) -> Result<(), AppError> {
        let _ = self.rpc("torrent-stop", json!({ "ids": [hash] })).await;
        self.rename_root_if_needed(hash, target_title, conflict_isolate, renames).await;

        let sel: std::collections::HashSet<usize> = selected.iter().copied().collect();
        let unwanted: Vec<usize> = all_indices
            .iter()
            .copied()
            .filter(|i| !sel.contains(i))
            .collect();
        let mut set_args = serde_json::Map::new();
        set_args.insert("ids".into(), json!([hash]));
        if !selected.is_empty() {
            set_args.insert("files-wanted".into(), json!(selected));
        }
        if !unwanted.is_empty() {
            set_args.insert("files-unwanted".into(), json!(unwanted));
        }
        let _ = self.rpc("torrent-set", Value::Object(set_args)).await;
        let final_dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        if let Some(dir) = final_dir {
            let _ = self
                .rpc(
                    "torrent-set-location",
                    json!({ "ids": [hash], "location": dir, "move": false }),
                )
                .await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        self.start_torrent_now(json!([hash])).await?;
        if let Some(sd) = self.inspected_stage_dirs.lock().ok().and_then(|mut m| m.remove(hash)) {
            crate::hub::cleanup_meta_stage_dir(&sd);
        }
        Ok(())
    }

    async fn snapshot_delete_targets(
        &self,
        ids: &[String],
        delete_files: bool,
    ) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
        let mut targets: Vec<std::path::PathBuf> = Vec::new();
        let mut roots: Vec<std::path::PathBuf> = Vec::new();
        if !self.cfg.save_path.trim().is_empty() {
            roots.push(std::path::PathBuf::from(self.cfg.save_path.trim()));
        }
        if let Ok(mut map) = self.inspected_stage_dirs.lock() {
            for h in ids {
                if let Some(sd) = map.remove(h) {
                    if let Some(meta_p) = sd.parent()
                        && let Some(base_p) = meta_p.parent()
                    {
                        roots.push(base_p.to_path_buf());
                    }
                    targets.push(sd);
                }
            }
        }
        if delete_files
            && let Ok(info) = self
                .rpc(
                    "torrent-get",
                    json!({ "ids": ids, "fields": ["downloadDir", "name", "files"] }),
                )
                .await
            && let Some(torrents) = info["torrents"].as_array()
        {
            for t in torrents {
                let Some(dd) = t["downloadDir"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let dd_path = std::path::PathBuf::from(dd);
                if let Some(parent) = dd_path.parent()
                    && parent.file_name().and_then(|n| n.to_str()) == Some(".korafs-meta")
                {
                    if let Some(base_p) = parent.parent() {
                        roots.push(base_p.to_path_buf());
                    }
                    targets.push(dd_path.clone());
                } else {
                    roots.push(dd_path.clone());
                }
                // 仅按实际落盘 files[*].name 构建删除目标，禁止按展示名 name 误删其他同名文件/目录
                if let Some(files) = t["files"].as_array() {
                    for f in files {
                        if let Some(fname) = f["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            let rel = fname.trim_start_matches('/');
                            if let Some((top, _)) = rel.split_once('/')
                                && !top.is_empty()
                            {
                                targets.push(dd_path.join(top));
                            }
                            targets.push(dd_path.join(rel));
                        }
                    }
                }
            }
        }
        (targets, roots)
    }

    pub async fn action_with_opts(
        &self,
        id: &str,
        act: &str,
        delete_files: bool,
    ) -> Result<(), AppError> {
        match act {
            "pause" => {
                self.rpc("torrent-stop", json!({ "ids": [id] })).await?;
            }
            "resume" => {
                self.start_torrent_now(json!([id])).await?;
            }
            "retry" => {
                let _ = self.rpc("torrent-verify", json!({ "ids": [id] })).await;
                let _ = self.rpc("torrent-start-now", json!({ "ids": [id] })).await;
                self.rpc("torrent-start", json!({ "ids": [id] })).await?;
            }
            "delete" => {
                let (targets, roots) = self.snapshot_delete_targets(&[id.to_string()], delete_files).await;
                self.rpc(
                    "torrent-remove",
                    json!({ "ids": [id], "delete-local-data": delete_files }),
                )
                .await?;
                if !targets.is_empty() {
                    crate::hub::spawn_zero_residue_cleanup(targets, roots);
                }
            }
            _ => return Err(AppError::BadRequest("未知操作".into())),
        }
        Ok(())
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
        let (targets, roots) = if act == "delete" {
            self.snapshot_delete_targets(ids, delete_files).await
        } else {
            (Vec::new(), Vec::new())
        };
        let res = match act {
            "pause" => self.rpc("torrent-stop", json!({ "ids": ids })).await,
            "resume" => self.rpc("torrent-start-now", json!({ "ids": ids })).await,
            "retry" => {
                let _ = self.rpc("torrent-verify", json!({ "ids": ids })).await;
                self.rpc("torrent-start", json!({ "ids": ids })).await
            }
            "delete" => {
                self.rpc(
                    "torrent-remove",
                    json!({ "ids": ids, "delete-local-data": delete_files }),
                )
                .await
            }
            _ => Err(AppError::BadRequest("未知操作".into())),
        };
        if res.is_ok() {
            if act == "delete" && !targets.is_empty() {
                crate::hub::spawn_zero_residue_cleanup(targets, roots);
            }
            (ids.len(), 0)
        } else {
            (0, ids.len())
        }
    }

    pub async fn list_files(&self, hash: &str) -> Result<Vec<TaskFileEntry>, AppError> {
        let info = self
            .rpc(
                "torrent-get",
                json!({
                    "ids": [hash],
                    "fields": ["downloadDir", "rateDownload", "files", "fileStats", "availability", "pieceSize", "doneDate"]
                }),
            )
            .await?;
        let t = info["torrents"]
            .as_array()
            .and_then(|a| a.first())
            .ok_or_else(|| AppError::NotFound("未找到 Transmission 任务".into()))?;
        let save_dir = t["downloadDir"].as_str().unwrap_or(&self.cfg.save_path);
        let task_speed = t["rateDownload"].as_u64().unwrap_or(0);
        let piece_size = t["pieceSize"].as_u64().unwrap_or(0);
        let done_date_ms = t["doneDate"].as_i64().filter(|&d| d > 0).map(|d| d.saturating_mul(1000));
        let avail_pieces: Vec<i64> = t["availability"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
            .unwrap_or_default();
        let files = t["files"].as_array().cloned().unwrap_or_default();
        let stats = t["fileStats"].as_array().cloned().unwrap_or_default();

        let raw: Vec<InspectFile> = files
            .iter()
            .enumerate()
            .map(|(i, f)| InspectFile {
                index: i,
                name: f["name"].as_str().unwrap_or("file").into(),
                size: f["length"].as_u64().unwrap_or(0),
                category: "other".into(),
                is_ad: false,
                recommended: true,
            })
            .collect();
        let classified = crate::filter::classify_and_filter(raw);

        let mut rem_weights: Vec<u64> = Vec::with_capacity(classified.len());
        let mut total_rem: u128 = 0;
        for (i, f) in classified.iter().enumerate() {
            let wanted = stats
                .get(i)
                .and_then(|s| s["wanted"].as_bool())
                .unwrap_or(true);
            let done = files
                .get(i)
                .and_then(|v| v["bytesCompleted"].as_u64())
                .unwrap_or(0);
            let rem = if wanted && f.size > done {
                f.size - done
            } else {
                0
            };
            rem_weights.push(rem);
            total_rem += rem as u128;
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut byte_offset: u64 = 0;
        let mut out = Vec::with_capacity(classified.len());
        for (i, f) in classified.into_iter().enumerate() {
            let done = files
                .get(i)
                .and_then(|v| v["bytesCompleted"].as_u64())
                .unwrap_or(0);
            let prog = if f.size > 0 {
                (done as f64 / f.size as f64) * 100.0
            } else {
                0.0
            };
            let file_avail_complete = if f.size > 0 && piece_size > 0 && !avail_pieces.is_empty() {
                let start_p = (byte_offset / piece_size) as usize;
                let end_p = ((byte_offset + f.size - 1) / piece_size) as usize;
                end_p < avail_pieces.len() && avail_pieces[start_p..=end_p].iter().all(|&c| c != 0)
            } else {
                false
            };
            byte_offset = byte_offset.saturating_add(f.size);
            let key = format!("{}:{}", hash, f.index);
            let seen_complete = if prog >= 99.9 || file_avail_complete {
                let ts = if prog >= 99.9 {
                    done_date_ms.unwrap_or(now_ms)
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
                Some(std::path::Path::new(save_dir).join(&f.name))
            } else {
                None
            };
            out.push(TaskFileEntry {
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
            });
        }
        Ok(out)
    }
}
