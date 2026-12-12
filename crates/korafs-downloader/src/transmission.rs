use base64::Engine as _;
use korafs_core::{config::TransmissionConfig, error::AppError};
use reqwest::Client;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::model::{is_video_filename, DownloadTask, InspectFile, TaskFileEntry};

/// Transmission 4.x+ JSON-RPC 客户端（支持自动 409 Session-Id 握手、自动拉取 Trackers、单文件速率与重试）
#[derive(Clone)]
pub struct TransmissionClient {
    cfg: TransmissionConfig,
    client: Client,
    session_id: Arc<RwLock<String>>,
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
            format!("{}/transmission/rpc", u)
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
                .map_err(|e| AppError::Internal(format!("Transmission 连接失败: {}", e)))?;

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
                return Err(AppError::Internal(format!(
                    "Transmission HTTP {}",
                    resp.status()
                )));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| AppError::Internal(format!("Transmission 响应解析失败: {}", e)))?;
            let res_str = val["result"].as_str().unwrap_or("");
            if res_str != "success" {
                return Err(AppError::BadRequest(format!(
                    "Transmission RPC 错误: {}",
                    res_str
                )));
            }
            return Ok(val["arguments"].clone());
        }

        Err(AppError::Internal(
            "Transmission Session 握手失败".into(),
        ))
    }

    pub async fn test_connection(&self) -> Result<String, String> {
        let args = self
            .rpc("session-get", json!({}))
            .await
            .map_err(|e| e.to_string())?;
        let ver = args["version"].as_str().unwrap_or("unknown");
        Ok(format!("Transmission {}", ver))
    }

    fn is_bt_uri(uri: &str) -> bool {
        let low = uri.trim().to_ascii_lowercase();
        low.starts_with("magnet:") || low.ends_with(".torrent")
    }

    async fn attach_trackers_if_enabled(&self, id_or_hash: Value) {
        if !self.cfg.auto_trackers {
            return;
        }
        let list = crate::trackers::fetch_latest_trackers().await;
        if list.is_empty() {
            return;
        }
        // Transmission 4.x 支持 trackerList，3.x 支持 trackerAdd，依次兼容尝试
        let tracker_list_str = list.join("\n\n");
        let r = self
            .rpc(
                "torrent-set",
                json!({
                    "ids": [id_or_hash.clone()],
                    "trackerList": tracker_list_str,
                }),
            )
            .await;
        if r.is_err() {
            let _ = self
                .rpc(
                    "torrent-set",
                    json!({
                        "ids": [id_or_hash],
                        "trackerAdd": list,
                    }),
                )
                .await;
        }
    }

    pub async fn list(&self) -> Result<Vec<DownloadTask>, AppError> {
        let args = self
            .rpc(
                "torrent-get",
                json!({
                    "fields": [
                        "id", "hashString", "name", "status", "percentDone",
                        "metadataPercentComplete", "totalSize", "sizeWhenDone",
                        "leftUntilDone", "rateDownload", "rateUpload",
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
            let completed = total.saturating_sub(left);
            let dl_speed = t["rateDownload"].as_u64().unwrap_or(0);
            let ul_speed = t["rateUpload"].as_u64().unwrap_or(0);
            let save_path = t["downloadDir"].as_str().unwrap_or("").to_string();
            let created_at = t["addedDate"].as_i64().unwrap_or(0) * 1000;

            // Transmission: 1=tracker warning, 2=tracker error (non-fatal with DHT/PEX/WebSeed), 3=local fatal error
            let status = if err_code >= 3 {
                "error"
            } else if meta_pct < 1.0 && raw_status != 0 {
                "metadata"
            } else {
                match raw_status {
                    0 => {
                        if pct_done >= 0.9999 && total > 0 {
                            "completed"
                        } else {
                            "paused"
                        }
                    }
                    1..=4 => "downloading",
                    5 | 6 => "seeding",
                    _ => "paused",
                }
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
                error_message: if status == "error" && !err_str.is_empty() {
                    Some(err_str)
                } else {
                    None
                },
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
        let base_dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        if let Some(d) = base_dir {
            let effective_dir = if let Some(cn) = custom_name.map(str::trim).filter(|s| !s.is_empty()) {
                let folder = std::path::Path::new(cn)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(cn);
                std::path::Path::new(d).join(folder).to_string_lossy().into_owned()
            } else {
                d.to_string()
            };
            args.insert("download-dir".into(), json!(effective_dir));
        }
        let res = self.rpc("torrent-add", Value::Object(args)).await?;
        let added_id = res["torrent-added"]["hashString"]
            .clone()
            .as_str()
            .map(|s| json!(s))
            .or_else(|| res["torrent-duplicate"]["hashString"].as_str().map(|s| json!(s)));
        if Self::is_bt_uri(uri)
            && let Some(tid) = added_id
        {
            self.attach_trackers_if_enabled(tid).await;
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
        if let Some(d) = dir {
            args.insert("download-dir".into(), json!(d));
        }
        let res = self.rpc("torrent-add", Value::Object(args)).await?;
        if let Some(hash) = res["torrent-added"]["hashString"]
            .as_str()
            .or_else(|| res["torrent-duplicate"]["hashString"].as_str())
        {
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
        if let Some(d) = dir {
            args.insert("download-dir".into(), json!(d));
        }
        let res = self.rpc("torrent-add", Value::Object(args)).await?;
        let hash = res["torrent-added"]["hashString"]
            .as_str()
            .or_else(|| res["torrent-duplicate"]["hashString"].as_str())
            .ok_or_else(|| AppError::Internal("Transmission 未返回任务哈希".into()))?
            .to_string();
        self.attach_trackers_if_enabled(json!(&hash)).await;

        for _ in 0..30 {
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
        if let Some(d) = dir {
            args.insert("download-dir".into(), json!(d));
        }
        let res = self.rpc("torrent-add", Value::Object(args)).await?;
        let hash = res["torrent-added"]["hashString"]
            .as_str()
            .or_else(|| res["torrent-duplicate"]["hashString"].as_str())
            .ok_or_else(|| AppError::Internal("Transmission 未返回种子哈希".into()))?
            .to_string();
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
        Ok((hash, title, crate::filter::classify_and_filter(raw)))
    }

    pub async fn commit_selected(
        &self,
        hash: &str,
        selected: &[usize],
        all_indices: &[usize],
        save_path: Option<&str>,
    ) -> Result<(), AppError> {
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
        if let Some(dir) = save_path.map(str::trim).filter(|s| !s.is_empty()) {
            let _ = self
                .rpc(
                    "torrent-set-location",
                    json!({ "ids": [hash], "location": dir, "move": true }),
                )
                .await;
        }
        self.rpc("torrent-start", json!({ "ids": [hash] })).await?;
        Ok(())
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
                self.rpc("torrent-start", json!({ "ids": [id] })).await?;
            }
            "retry" => {
                let _ = self.rpc("torrent-verify", json!({ "ids": [id] })).await;
                let _ = self.rpc("torrent-start-now", json!({ "ids": [id] })).await;
                self.rpc("torrent-start", json!({ "ids": [id] })).await?;
            }
            "delete" => {
                self.rpc(
                    "torrent-remove",
                    json!({ "ids": [id], "delete-local-data": delete_files }),
                )
                .await?;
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
        let res = match act {
            "pause" => self.rpc("torrent-stop", json!({ "ids": ids })).await,
            "resume" => self.rpc("torrent-start", json!({ "ids": ids })).await,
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
                    "fields": ["downloadDir", "rateDownload", "files", "fileStats"]
                }),
            )
            .await?;
        let t = info["torrents"]
            .as_array()
            .and_then(|a| a.first())
            .ok_or_else(|| AppError::NotFound("未找到 Transmission 任务".into()))?;
        let save_dir = t["downloadDir"].as_str().unwrap_or(&self.cfg.save_path);
        let task_speed = t["rateDownload"].as_u64().unwrap_or(0);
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

        Ok(classified
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let done = files
                    .get(i)
                    .and_then(|v| v["bytesCompleted"].as_u64())
                    .unwrap_or(0);
                let prog = if f.size > 0 {
                    (done as f64 / f.size as f64) * 100.0
                } else {
                    0.0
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
                TaskFileEntry {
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
}
