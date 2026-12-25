mod access;
mod handlers;
pub(crate) mod naming;

use crate::aria2::Aria2Engine;
use crate::model::DownloadTask;
use crate::qb::QbEngine;
use crate::transmission::TransmissionClient;
use crate::xunlei::XunleiClient;
use korafs_core::config::DownloadersConfig;
use korafs_core::error::AppError;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::watch;

struct EngineCacheEntry {
    tasks: Vec<DownloadTask>,
    updated_at: std::time::Instant,
    fresh_until: Option<std::time::Instant>,
}

enum EngineClient {
    Qb(QbEngine),
    Aria2(Aria2Engine),
    Transmission(TransmissionClient),
    Xunlei(XunleiClient),
}

impl EngineClient {
    async fn list(&self) -> Result<Vec<DownloadTask>, AppError> {
        match self {
            Self::Qb(c) => c.list().await,
            Self::Aria2(c) => c.list().await,
            Self::Transmission(c) => c.list().await,
            Self::Xunlei(c) => c.list().await,
        }
    }
}

type InFlightMap = HashMap<&'static str, (u64, watch::Receiver<bool>)>;

pub use access::{path_accessible_for_user, path_within_root, user_effective_root, verify_task_access};
pub(crate) use access::{
    cleanup_meta_stage_dir, make_meta_stage_dir, sanitize_rel_path, sanitize_single_segment,
    spawn_zero_residue_cleanup,
};
pub use handlers::{
    add_task, add_torrent, batch_add_tasks, batch_control_tasks, commit_download, control_task,
    get_defaults, inspect_link, inspect_torrent, list_engines, list_task_files, list_tasks,
    xunlei_auth_status, xunlei_logout, AddDownloadReq, BatchAddDownloadReq, BatchControlReq,
    BatchTaskItem, CommitDownloadReq, ControlQuery, FileRenameItem, InspectLinkReq,
    ListDownloadsQuery, TorrentDownloadReq,
};
use naming::strip_known_engine_suffix;
pub use naming::{append_engine_suffix, engine_short_suffix, pick_best_engine_for_url};
pub(crate) use naming::{
    append_engine_suffix_for_dir, append_engine_suffix_for_file, extract_candidate_name,
    extract_infohash,
};
#[cfg(test)]
pub(crate) use naming::has_cross_engine_conflict;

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

type RecentSubmission = (String, Option<String>, Option<String>, std::time::Instant);

pub struct DownloaderHub {
    inner: RwLock<HubInner>,
    task_cache: Arc<RwLock<HashMap<&'static str, EngineCacheEntry>>>,
    in_flight: Arc<Mutex<InFlightMap>>,
    engine_gens: Arc<Mutex<HashMap<&'static str, u64>>>,
    recent_submissions: RwLock<Vec<RecentSubmission>>,
    activity_notify: tokio::sync::Notify,
}

impl DownloaderHub {
    pub fn new(cfg: &DownloadersConfig) -> Self {
        Self {
            inner: RwLock::new(HubInner::from_cfg(cfg)),
            task_cache: Arc::new(RwLock::new(HashMap::new())),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            engine_gens: Arc::new(Mutex::new(HashMap::new())),
            recent_submissions: RwLock::new(Vec::new()),
            activity_notify: tokio::sync::Notify::new(),
        }
    }

    pub fn record_submission(&self, engine: &str, hash: Option<&str>, name: Option<&str>) {
        let now = std::time::Instant::now();
        let h = hash.map(|s| s.to_ascii_lowercase()).filter(|s| !s.is_empty());
        let n = name
            .map(strip_known_engine_suffix)
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        if h.is_none() && n.is_none() {
            return;
        }
        if let Ok(mut g) = self.recent_submissions.write() {
            g.retain(|(_, _, _, ts)| ts.elapsed() < std::time::Duration::from_secs(600));
            g.push((engine.to_string(), h, n, now));
        }
    }

    pub fn has_recent_other_engine_submission(
        &self,
        target_engine: &str,
        hash: Option<&str>,
        norm_name: Option<&str>,
    ) -> bool {
        let Ok(g) = self.recent_submissions.read() else {
            return false;
        };
        for (eng, h, n, ts) in g.iter() {
            if eng == target_engine || ts.elapsed() >= std::time::Duration::from_secs(600) {
                continue;
            }
            if let (Some(rh), Some(eh)) = (hash, h.as_deref())
                && rh.eq_ignore_ascii_case(eh)
            {
                return true;
            }
            if let (Some(rn), Some(en)) = (norm_name, n.as_deref())
                && !rn.is_empty()
                && rn == en
            {
                return true;
            }
        }
        false
    }

    pub fn update_engine_cache(&self, engine: &'static str, tasks: Vec<DownloadTask>) {
        if let Ok(mut g) = self.task_cache.write() {
            let now = std::time::Instant::now();
            g.insert(
                engine,
                EngineCacheEntry {
                    tasks,
                    updated_at: now,
                    fresh_until: Some(now + std::time::Duration::from_millis(1200)),
                },
            );
        }
    }

    pub fn cached_engine_tasks(&self, engine: &'static str, max_age: std::time::Duration) -> Option<Vec<DownloadTask>> {
        let g = self.task_cache.read().ok()?;
        let entry = g.get(engine)?;
        if entry.updated_at.elapsed() <= max_age {
            Some(entry.tasks.clone())
        } else {
            None
        }
    }

    fn bump_engine_gen(&self, engine: &str) {
        if let Ok(mut gens) = self.engine_gens.lock() {
            let static_key: &'static str = match engine {
                "qb" => "qb",
                "aria2" => "aria2",
                "transmission" => "transmission",
                "xunlei" => "xunlei",
                _ => return,
            };
            let slot = gens.entry(static_key).or_insert(0);
            *slot = slot.wrapping_add(1);
        }
    }

    pub fn invalidate_engine_cache(&self, engine: &str) {
        self.bump_engine_gen(engine);
        if let Ok(mut infl) = self.in_flight.lock() {
            infl.remove(engine);
        }
        if let Ok(mut g) = self.task_cache.write()
            && let Some(entry) = g.get_mut(engine)
        {
            entry.fresh_until = None;
        }
    }

    pub fn evict_cached_tasks(&self, engine: &str, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        self.bump_engine_gen(engine);
        if let Ok(mut infl) = self.in_flight.lock() {
            infl.remove(engine);
        }
        if let Ok(mut g) = self.task_cache.write()
            && let Some(entry) = g.get_mut(engine)
        {
            entry.tasks.retain(|t| !ids.iter().any(|id| id == &t.id));
            entry.fresh_until = None;
        }
    }

    pub(crate) async fn list_engine_resilient(&self, engine: &'static str, timeout: std::time::Duration) -> Vec<DownloadTask> {
        let client = {
            let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
            match engine {
                "qb" => g.qb.clone().map(EngineClient::Qb),
                "aria2" => g.aria2.clone().map(EngineClient::Aria2),
                "transmission" => g.transmission.clone().map(EngineClient::Transmission),
                "xunlei" => g.xunlei.clone().map(EngineClient::Xunlei),
                _ => None,
            }
        };
        let Some(client) = client else {
            return Vec::new();
        };

        if let Ok(c) = self.task_cache.read()
            && let Some(entry) = c.get(engine)
            && entry.fresh_until.is_some_and(|u| std::time::Instant::now() <= u)
        {
            return entry.tasks.clone();
        }

        let mut rx = {
            let mut infl = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            let start_gen = self
                .engine_gens
                .lock()
                .ok()
                .and_then(|m| m.get(engine).copied())
                .unwrap_or(0);
            if let Some((gen_id, existing_rx)) = infl.get(engine)
                && *gen_id == start_gen
                && !*existing_rx.borrow()
            {
                existing_rx.clone()
            } else {
                let (tx, new_rx) = watch::channel(false);
                infl.insert(engine, (start_gen, new_rx.clone()));
                let task_cache = Arc::clone(&self.task_cache);
                let in_flight = Arc::clone(&self.in_flight);
                let engine_gens = Arc::clone(&self.engine_gens);
                tokio::spawn(async move {
                    struct InFlightGuard {
                        in_flight: Arc<Mutex<InFlightMap>>,
                        engine: &'static str,
                        start_gen: u64,
                        tx: watch::Sender<bool>,
                    }
                    impl Drop for InFlightGuard {
                        fn drop(&mut self) {
                            if let Ok(mut map) = self.in_flight.lock()
                                && map.get(self.engine).is_some_and(|(g, _)| *g == self.start_gen)
                            {
                                map.remove(self.engine);
                            }
                            let _ = self.tx.send(true);
                        }
                    }
                    let _guard = InFlightGuard { in_flight, engine, start_gen, tx };
                    let fetched = tokio::time::timeout(
                        std::time::Duration::from_secs(25),
                        client.list(),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok);
                    let cur_gen = engine_gens
                        .lock()
                        .ok()
                        .and_then(|m| m.get(engine).copied())
                        .unwrap_or(0);
                    if let Some(list) = fetched
                        && cur_gen == start_gen
                        && let Ok(mut c) = task_cache.write()
                    {
                        let now = std::time::Instant::now();
                        c.insert(
                            engine,
                            EngineCacheEntry {
                                tasks: list,
                                updated_at: now,
                                fresh_until: Some(now + std::time::Duration::from_millis(1200)),
                            },
                        );
                    }
                });
                new_rx
            }
        };

        let _ = tokio::time::timeout(timeout, rx.wait_for(|done| *done)).await;
        self.cached_engine_tasks(engine, std::time::Duration::from_secs(180))
            .unwrap_or_default()
    }

    pub fn notify_activity(&self) {
        self.activity_notify.notify_one();
    }

    pub async fn wait_activity(&self) {
        self.activity_notify.notified().await;
    }

    pub fn reload(&self, cfg: &DownloadersConfig) {
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        *g = HubInner::from_cfg(cfg);
        if let Ok(mut gens) = self.engine_gens.lock() {
            for eng in ["qb", "aria2", "transmission", "xunlei"] {
                let slot = gens.entry(eng).or_insert(0);
                *slot = slot.wrapping_add(1);
            }
        }
        if let Ok(mut infl) = self.in_flight.lock() {
            infl.clear();
        }
        if let Ok(mut c) = self.task_cache.write() {
            if g.qb.is_none() { c.remove("qb"); }
            if g.aria2.is_none() { c.remove("aria2"); }
            if g.transmission.is_none() { c.remove("transmission"); }
            if g.xunlei.is_none() { c.remove("xunlei"); }
            for entry in c.values_mut() {
                entry.fresh_until = None;
            }
        }
        self.notify_activity();
    }

    pub fn enabled_engines(&self) -> Vec<&'static str> {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        if g.qb.is_some() { out.push("qb"); }
        if g.aria2.is_some() { out.push("aria2"); }
        if g.transmission.is_some() { out.push("transmission"); }
        if g.xunlei.is_some() { out.push("xunlei"); }
        out
    }

    pub fn save_defaults(&self) -> (String, String, String, String) {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        (
            g.qb_save_path.clone(),
            g.aria2_save_path.clone(),
            g.transmission_save_path.clone(),
            g.xunlei_save_path.clone(),
        )
    }

    pub fn qb(&self) -> Result<QbEngine, AppError> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).qb.clone()
            .ok_or_else(|| AppError::BadRequest("qBittorrent 未启用".into()))
    }

    pub fn aria2(&self) -> Result<Aria2Engine, AppError> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).aria2.clone()
            .ok_or_else(|| AppError::BadRequest("aria2 未启用".into()))
    }

    pub fn transmission(&self) -> Result<TransmissionClient, AppError> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).transmission.clone()
            .ok_or_else(|| AppError::BadRequest("Transmission 未启用".into()))
    }

    pub fn xunlei(&self) -> Result<XunleiClient, AppError> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).xunlei.clone()
            .ok_or_else(|| AppError::BadRequest("迅雷未启用".into()))
    }

    /// 汇总四个下载引擎（qBittorrent / aria2 / Transmission / 迅雷）当前所有未完成文件的精确落盘路径：
    /// - 优先细化到单文件粒度（仅屏蔽 progress < 99.95% 的未完成文件），避免整个下载文件夹内已下好的视频被误挡
    /// - 若单文件列表暂不可用（如磁力元数据阶段），绝不屏蔽整个下载根目录，仅在存在明确非 URL 文件名时回退到单任务路径
    pub async fn active_download_paths(&self) -> Vec<std::path::PathBuf> {
        // 迅雷对所有未完成单文件天然使用 .xltd / .xltd.cfg 并在完成后原子改名，由 thumb.rs 的单文件后缀/伴随检查精准判定，
        // 无需上报目录级路径（避免合集子目录内已下好的视频被误挡）。
        // qBittorrent / Transmission / aria2 可能关闭临时后缀并预分配原文件名，故按单文件进度（progress < 99.95%）精准屏蔽。
        let (qb, aria2, tr) = {
            let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
            (g.qb.clone(), g.aria2.clone(), g.transmission.clone())
        };
        let timeout = std::time::Duration::from_secs(3);
        let file_timeout = std::time::Duration::from_secs(2);
        let (qb_res, a2_res, tr_res) = tokio::join!(
            self.list_engine_resilient("qb", timeout),
            self.list_engine_resilient("aria2", timeout),
            self.list_engine_resilient("transmission", timeout),
        );

        let mut out = Vec::new();
        for task in qb_res.into_iter().chain(a2_res).chain(tr_res) {
            let status = task.status.as_str();
            let is_incomplete = matches!(status, "downloading" | "paused" | "queued" | "checking" | "metadata")
                || (status != "completed" && status != "seeding" && task.progress < 99.95);
            if !is_incomplete {
                continue;
            }
            let dir = task.save_path.trim();
            if dir.is_empty() {
                continue;
            }
            let base = std::path::PathBuf::from(dir);

            let task_files = match task.engine.as_str() {
                "qb" => match &qb {
                    Some(c) => tokio::time::timeout(file_timeout, c.list_files(&task.id)).await.ok().and_then(|r| r.ok()),
                    None => None,
                },
                "aria2" => match &aria2 {
                    Some(c) => tokio::time::timeout(file_timeout, c.list_files(&task.id)).await.ok().and_then(|r| r.ok()),
                    None => None,
                },
                "transmission" => match &tr {
                    Some(c) => tokio::time::timeout(file_timeout, c.list_files(&task.id)).await.ok().and_then(|r| r.ok()),
                    None => None,
                },
                _ => None,
            };

            if let Some(files) = task_files
                && !files.is_empty()
            {
                for f in files {
                    if f.progress >= 99.95 {
                        continue;
                    }
                    let target = match f.disk_path {
                        Some(dp) if !dp.as_os_str().is_empty() => dp,
                        _ => {
                            let rel = f.name.trim().trim_start_matches('/');
                            if rel.is_empty() {
                                continue;
                            }
                            base.join(rel)
                        }
                    };
                    if target.is_dir() {
                        continue;
                    }
                    let canon = std::fs::canonicalize(&target).unwrap_or(target);
                    if !out.contains(&canon) {
                        out.push(canon);
                    }
                }
                continue;
            }

            // 回退路径：无单文件明细时，仅当目标是明确的单文件（绝不屏蔽目录）时才加入屏蔽列表
            let name = task.name.trim();
            let low = name.to_ascii_lowercase();
            let is_url_or_empty = name.is_empty()
                || low.starts_with("magnet:")
                || low.starts_with("http://")
                || low.starts_with("https://")
                || low.starts_with("ftp://")
                || low.starts_with("ed2k://")
                || low.starts_with("thunder://");
            if is_url_or_empty {
                continue;
            }
            let target = if base.file_name().and_then(|n| n.to_str()) == Some(name) {
                base
            } else {
                base.join(name)
            };
            if target.is_dir() {
                continue;
            }
            let canon = std::fs::canonicalize(&target).unwrap_or(target);
            if !out.contains(&canon) {
                out.push(canon);
            }
        }
        out
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use super::access::{strip_root_display, zero_residue_cleanup_once};
    use super::naming::has_engine_suffix;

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
        assert_eq!(append_engine_suffix("1.mp3", "aria2"), "1-aria2.mp3");
        assert_eq!(append_engine_suffix("1-aria2.mp3", "aria2"), "1-aria2.mp3");
        assert_eq!(append_engine_suffix("1.mp4", "qb"), "1-qb.mp4");
        assert_eq!(append_engine_suffix("1.mp4", "transmission"), "1-tr.mp4");
        assert_eq!(append_engine_suffix("1.mp4", "xunlei"), "1-xl.mp4");
        assert_eq!(append_engine_suffix("backup.tar.gz", "qb"), "backup-qb.tar.gz");
        assert_eq!(append_engine_suffix("backup-qb.tar.gz", "qb"), "backup-qb.tar.gz");
        assert_eq!(append_engine_suffix("Season01", "transmission"), "Season01-tr");
        assert_eq!(
            append_engine_suffix_for_dir("wjz.电影港 地址发布页 www.dygang.me 收藏不迷路", "aria2"),
            "wjz.电影港 地址发布页 www.dygang.me 收藏不迷路-aria2"
        );
        assert_eq!(
            append_engine_suffix_for_dir("wjz.电影港 地址发布页 www.dygang.me 收藏不迷路", "transmission"),
            "wjz.电影港 地址发布页 www.dygang.me 收藏不迷路-tr"
        );
        assert_eq!(
            append_engine_suffix_for_dir("wjz.电影港 地址发布页 www.dygang.me 收藏不迷路", "qb"),
            "wjz.电影港 地址发布页 www.dygang.me 收藏不迷路-qb"
        );
        assert_eq!(append_engine_suffix_for_file("1.mp3", "aria2"), "1-aria2.mp3");
        assert_eq!(strip_known_engine_suffix("1-aria2.mp3"), "1.mp3");
        assert_eq!(strip_known_engine_suffix("Season01-tr"), "Season01");
        assert!(has_engine_suffix("1-tr.mp4", "transmission"));
        assert!(has_engine_suffix("Season01-qb", "qb"));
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

    #[test]
    fn zero_residue_cleanup_removes_partial_sidecars_and_empty_dirs_safely() {
        let base = std::env::temp_dir().join(format!(
            "korafs_zero_res_test_{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let keep_sibling = base.join("keep.mp4");
        let single_file = base.join("1-aria2.mp3");
        let single_ctrl = base.join("1-aria2.mp3.aria2");
        let bt_dir = base.join("Movie-qb");
        let bt_partial = bt_dir.join("movie.mkv.!qB");
        let bt_ctrl = base.join("Movie-qb.aria2");
        let stage_dir = base.join(".korafs-meta").join("a2_12345");
        let stage_tor = stage_dir.join("deadbeef.torrent");

        std::fs::create_dir_all(&bt_dir).unwrap();
        std::fs::create_dir_all(&stage_dir).unwrap();
        std::fs::write(&keep_sibling, b"keep").unwrap();
        std::fs::write(&single_file, b"part").unwrap();
        std::fs::write(&single_ctrl, b"ctrl").unwrap();
        std::fs::write(&bt_partial, b"qbpart").unwrap();
        std::fs::write(&bt_ctrl, b"btctrl").unwrap();
        std::fs::write(&stage_tor, b"tor").unwrap();

        // 即使 targets 误含根目录自身，也绝不能删掉受保护根目录
        let targets = vec![
            base.clone(),
            single_file.clone(),
            bt_dir.clone(),
            stage_dir.clone(),
        ];
        zero_residue_cleanup_once(&targets, std::slice::from_ref(&base));

        assert!(base.exists(), "protected root must remain");
        assert!(keep_sibling.exists(), "sibling file must remain");
        assert!(!single_file.exists(), "single file must be deleted");
        assert!(!single_ctrl.exists(), ".aria2 control file must be deleted");
        assert!(!bt_dir.exists(), "task dir with .!qB must be deleted");
        assert!(!bt_ctrl.exists(), "multi-file .aria2 control file must be deleted");
        assert!(!stage_dir.exists(), "meta stage dir must be deleted");
        assert!(!base.join(".korafs-meta").exists(), "empty .korafs-meta must be pruned");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn infohash_and_candidate_name_normalization() {
        // Base32 ("MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U" is 32 chars) -> 40-char lowercase hex
        let b32 = "magnet:?xt=urn:btih:MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U&xdn=wrong&DN=Right+Name.mkv";
        let h = extract_infohash(b32).expect("base32 btih should normalize to hex");
        assert_eq!(h.len(), 40);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(extract_candidate_name(b32, None).as_deref(), Some("Right Name.mkv"));

        // Uppercase hex btih
        let upper = "magnet:?xt=urn:btih:ABCDEF0123456789ABCDEF0123456789ABCDEF01&xdn=ignored";
        assert_eq!(
            extract_infohash(upper).as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef01")
        );
        // xdn= must NOT be parsed as dn=
        assert_eq!(extract_candidate_name(upper, None).as_deref(), Some("magnet_abcdef01"));

        // BT v2 btmh
        let v2_hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let v2 = format!("magnet:?xt=urn:btmh:1220{v2_hash}");
        assert_eq!(extract_infohash(&v2).as_deref(), Some(v2_hash));

        // ed2k filename extraction
        let ed2k = "ed2k://|file|Sample%20Video.mp4|12345|0123456789ABCDEF0123456789ABCDEF|/";
        assert_eq!(extract_candidate_name(ed2k, None).as_deref(), Some("Sample Video.mp4"));
    }

    #[tokio::test]
    async fn cross_engine_conflict_detects_xunlei_xltd_sidecars() {
        let base = std::env::temp_dir().join(format!(
            "korafs_xl_conflict_test_{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&base).unwrap();
        let cfg = DownloadersConfig::default();
        let hub = DownloaderHub::new(&cfg);

        assert!(
            !has_cross_engine_conflict(&hub, "qb", None, Some("Movie.mkv"), base.to_str().unwrap()).await
        );

        std::fs::write(base.join("Movie.mkv.xltd"), b"partial").unwrap();
        assert!(
            has_cross_engine_conflict(&hub, "qb", None, Some("Movie.mkv"), base.to_str().unwrap()).await
        );

        let _ = std::fs::remove_file(base.join("Movie.mkv.xltd"));
        std::fs::write(base.join("Movie.mkv.xltd.cfg"), b"cfg").unwrap();
        assert!(
            has_cross_engine_conflict(&hub, "aria2", None, Some("Movie.mkv"), base.to_str().unwrap()).await
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cache_invalidate_preserves_stale_and_evict_removes_deleted() {
        let cfg = DownloadersConfig::default();
        let hub = DownloaderHub::new(&cfg);
        let mk = |id: &str| crate::model::DownloadTask {
            id: id.into(),
            engine: "transmission".into(),
            name: format!("{id}.iso"),
            status: "downloading".into(),
            progress: 10.0,
            total_size: 1000,
            completed_size: 100,
            dl_speed: 50,
            ul_speed: 0,
            save_path: "/data".into(),
            has_video: false,
            created_at: 1,
            seen_complete: None,
            error_message: None,
            info_hash: None,
        };
        hub.update_engine_cache("transmission", vec![mk("t1"), mk("t2")]);
        let gen0 = hub.engine_gens.lock().unwrap().get("transmission").copied().unwrap_or(0);
        let qb0 = hub.engine_gens.lock().unwrap().get("qb").copied().unwrap_or(0);

        hub.invalidate_engine_cache("transmission");
        assert!(hub.engine_gens.lock().unwrap().get("transmission").copied().unwrap_or(0) > gen0);
        assert_eq!(hub.engine_gens.lock().unwrap().get("qb").copied().unwrap_or(0), qb0);
        let stale = hub
            .cached_engine_tasks("transmission", std::time::Duration::from_secs(120))
            .expect("stale fallback must stay intact");
        assert_eq!(stale.len(), 2);
        assert!(
            hub.task_cache.read().unwrap().get("transmission").unwrap().fresh_until.is_none()
        );

        let gen1 = hub.engine_gens.lock().unwrap().get("transmission").copied().unwrap_or(0);
        hub.evict_cached_tasks("transmission", &["t1".into()]);
        assert!(hub.engine_gens.lock().unwrap().get("transmission").copied().unwrap_or(0) > gen1);
        let after_evict = hub
            .cached_engine_tasks("transmission", std::time::Duration::from_secs(120))
            .expect("remaining task must stay cached");
        assert_eq!(after_evict.len(), 1);
        assert_eq!(after_evict[0].id, "t2");
    }
}
