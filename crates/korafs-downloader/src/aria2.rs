use crate::model::DownloadTask;
use korafs_core::config::Aria2Config;
use korafs_core::error::AppError;
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicI64, AtomicU64, Ordering},
    Arc, Mutex, OnceLock,
};

const MAX_ARIA2_HISTORY: usize = 500;
const MAX_ARIA2_PENDING: usize = 128;
const ARIA2_DELETE_TOMBSTONE_TTL: std::time::Duration = std::time::Duration::from_secs(60);
type Aria2HistoryMap = HashMap<PathBuf, Vec<PersistedAria2Task>>;
type Aria2PendingMap = HashMap<PathBuf, Vec<PendingAria2Torrent>>;

static ARIA2_STORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static ARIA2_WRITE_LOCK: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
static ARIA2_HISTORY_CACHE: OnceLock<Mutex<Aria2HistoryMap>> = OnceLock::new();
static ARIA2_PENDING_CACHE: OnceLock<Mutex<Aria2PendingMap>> = OnceLock::new();
static ARIA2_DELETED_GIDS: OnceLock<Mutex<HashMap<String, std::time::Instant>>> = OnceLock::new();
static ARIA2_TMP_SEQ: AtomicI64 = AtomicI64::new(0);
static ARIA2_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

fn aria2_store_lock() -> &'static Mutex<()> {
    ARIA2_STORE_LOCK.get_or_init(|| Mutex::new(()))
}

fn aria2_write_lock() -> &'static Mutex<HashMap<PathBuf, u64>> {
    ARIA2_WRITE_LOCK.get_or_init(|| Mutex::new(HashMap::new()))
}

fn aria2_history_cache() -> &'static Mutex<Aria2HistoryMap> {
    ARIA2_HISTORY_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn aria2_pending_cache() -> &'static Mutex<Aria2PendingMap> {
    ARIA2_PENDING_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn aria2_deleted_gids() -> &'static Mutex<HashMap<String, std::time::Instant>> {
    ARIA2_DELETED_GIDS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn mark_aria2_deleted_gids(gids: &[String]) {
    let now = std::time::Instant::now();
    let mut map = aria2_deleted_gids().lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, ts| now.saturating_duration_since(*ts) < ARIA2_DELETE_TOMBSTONE_TTL);
    for g in gids {
        let trimmed = g.trim();
        if !trimmed.is_empty() {
            map.insert(trimmed.to_string(), now);
        }
    }
}

fn unmark_aria2_deleted_gids(gids: &[String]) {
    let mut map = aria2_deleted_gids().lock().unwrap_or_else(|e| e.into_inner());
    for g in gids {
        map.remove(g.trim());
    }
}

fn is_aria2_gid_tombstoned(gid: &str) -> bool {
    let now = std::time::Instant::now();
    let mut map = aria2_deleted_gids().lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, ts| now.saturating_duration_since(*ts) < ARIA2_DELETE_TOMBSTONE_TTL);
    map.contains_key(gid.trim())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct PersistedAria2File {
    index: usize,
    path: String,
    size: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PersistedAria2Task {
    task: DownloadTask,
    #[serde(default)]
    files: Vec<PersistedAria2File>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PendingAria2Torrent {
    gid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    info_hash: Option<String>,
    torrent_b64: String,
    opts: serde_json::Map<String, Value>,
    created_at: i64,
}

fn write_bytes_atomic(path: &std::path::Path, bytes: &[u8], write_ver: u64) {
    let mut written_vers = aria2_write_lock().lock().unwrap_or_else(|e| e.into_inner());
    if written_vers.get(path).copied().is_some_and(|prev| write_ver <= prev) {
        return;
    }
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let seq = ARIA2_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("aria2.json");
    let tmp_path = parent.join(format!("{fname}.tmp.{}.{}", std::process::id(), seq));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_ok = opts
        .open(&tmp_path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, bytes))
        .is_ok();
    if !write_ok {
        let _ = std::fs::remove_file(&tmp_path);
        return;
    }
    if std::fs::rename(&tmp_path, path).is_ok() {
        written_vers.insert(path.to_path_buf(), write_ver);
    } else {
        let _ = std::fs::remove_file(&tmp_path);
    }
}

fn persist_json_snapshot<T: serde::Serialize + ?Sized>(path: &std::path::Path, data: &T) {
    let Ok(bytes) = serde_json::to_vec(data) else {
        return;
    };
    let write_ver = ARIA2_WRITE_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let path_owned = path.to_path_buf();
        handle.spawn_blocking(move || write_bytes_atomic(&path_owned, &bytes, write_ver));
    } else {
        write_bytes_atomic(path, &bytes, write_ver);
    }
}

fn normalize_completed_task(task: &mut DownloadTask) {
    task.status = "completed".into();
    task.progress = 100.0;
    task.dl_speed = 0;
    task.ul_speed = 0;
}

fn load_history_from(path: &std::path::Path) -> Vec<PersistedAria2Task> {
    if let Ok(cache) = aria2_history_cache().lock()
        && let Some(hit) = cache.get(path)
    {
        return hit.clone();
    }
    let loaded = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<PersistedAria2Task>>(&bytes).ok())
        .unwrap_or_default();
    if let Ok(mut cache) = aria2_history_cache().lock() {
        if cache.len() >= 16 {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), loaded.clone());
    }
    loaded
}

fn load_pending_from(path: &std::path::Path) -> Vec<PendingAria2Torrent> {
    if let Ok(cache) = aria2_pending_cache().lock()
        && let Some(hit) = cache.get(path)
    {
        return hit.clone();
    }
    let loaded = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<PendingAria2Torrent>>(&bytes).ok())
        .unwrap_or_default();
    if let Ok(mut cache) = aria2_pending_cache().lock() {
        if cache.len() >= 16 {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), loaded.clone());
    }
    loaded
}

fn store_history_cache(path: &std::path::Path, records: &[PersistedAria2Task]) {
    if let Ok(mut cache) = aria2_history_cache().lock() {
        cache.insert(path.to_path_buf(), records.to_vec());
    }
    persist_json_snapshot(path, records);
}

fn store_pending_cache(path: &std::path::Path, entries: &[PendingAria2Torrent]) {
    if let Ok(mut cache) = aria2_pending_cache().lock() {
        cache.insert(path.to_path_buf(), entries.to_vec());
    }
    persist_json_snapshot(path, entries);
}

fn sync_history_file(
    path: &std::path::Path,
    live_completed: &[PersistedAria2Task],
) -> Vec<PersistedAria2Task> {
    let _guard = aria2_store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut records = load_history_from(path);
    let mut dirty = false;

    let prev_len = records.len();
    records.retain(|rec| rec.task.id.is_empty() || !is_aria2_gid_tombstoned(&rec.task.id));
    if records.len() != prev_len {
        dirty = true;
    }

    for rec in live_completed {
        if !rec.task.id.is_empty() && is_aria2_gid_tombstoned(&rec.task.id) {
            continue;
        }
        let mut norm = rec.task.clone();
        normalize_completed_task(&mut norm);
        let save_trim = norm.save_path.trim();
        let ih_low = norm
            .info_hash
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let existing_idx = records.iter().position(|e| {
            if !norm.id.is_empty() && e.task.id == norm.id {
                return true;
            }
            let same_save_name = e.task.save_path.trim() == save_trim && e.task.name == norm.name;
            if let Some(ref ih) = ih_low
                && e.task
                    .info_hash
                    .as_deref()
                    .is_some_and(|h| h.trim().eq_ignore_ascii_case(ih))
                && same_save_name
            {
                return true;
            }
            same_save_name && norm.total_size > 0 && e.task.total_size == norm.total_size
        });

        if let Some(idx) = existing_idx {
            let ex = &mut records[idx];
            let preserved_created = if ex.task.created_at > 0 {
                ex.task.created_at
            } else {
                norm.created_at
            };
            let preserved_seen = ex.task.seen_complete.or(norm.seen_complete);
            let changed = ex.task.id != norm.id
                || ex.task.name != norm.name
                || ex.task.total_size != norm.total_size
                || ex.task.completed_size != norm.completed_size
                || ex.task.save_path != norm.save_path
                || ex.task.info_hash != norm.info_hash
                || ex.task.status != "completed"
                || (ex.task.progress - 100.0).abs() > f64::EPSILON
                || ex.task.dl_speed != 0
                || ex.task.ul_speed != 0
                || ex.files != rec.files;
            if changed {
                norm.created_at = preserved_created;
                norm.seen_complete = preserved_seen;
                ex.task = norm;
                ex.files = rec.files.clone();
                dirty = true;
            }
        } else {
            records.push(PersistedAria2Task {
                task: norm,
                files: rec.files.clone(),
            });
            dirty = true;
        }
    }

    if records.len() > MAX_ARIA2_HISTORY {
        records.sort_by_key(|a| std::cmp::Reverse(a.task.created_at));
        records.truncate(MAX_ARIA2_HISTORY);
        dirty = true;
    }

    if dirty {
        store_history_cache(path, &records);
    }
    records
}

fn remove_history_from(path: &std::path::Path, gids: &[String]) -> Vec<PersistedAria2Task> {
    if gids.is_empty() {
        return Vec::new();
    }
    let _guard = aria2_store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let records = load_history_from(path);
    if records.is_empty() {
        return Vec::new();
    }
    let mut kept = Vec::with_capacity(records.len());
    let mut removed = Vec::new();
    for rec in records {
        if gids.iter().any(|g| g == &rec.task.id) {
            removed.push(rec);
        } else {
            kept.push(rec);
        }
    }
    if !removed.is_empty() {
        store_history_cache(path, &kept);
    }
    removed
}

fn find_history_task_in(path: &std::path::Path, gid: &str) -> Option<PersistedAria2Task> {
    let _guard = aria2_store_lock().lock().unwrap_or_else(|e| e.into_inner());
    load_history_from(path).into_iter().find(|r| r.task.id == gid)
}

fn upsert_pending_in(path: &std::path::Path, mut entry: PendingAria2Torrent) {
    entry.opts.remove("bt-tracker");
    entry.info_hash = entry
        .info_hash
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let _guard = aria2_store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = load_pending_from(path);
    entries.retain(|e| {
        if !entry.gid.is_empty() && e.gid == entry.gid {
            return false;
        }
        if let Some(ref ih) = entry.info_hash
            && e.info_hash
                .as_deref()
                .is_some_and(|x| x.eq_ignore_ascii_case(ih))
        {
            return false;
        }
        true
    });
    entries.push(entry);
    if entries.len() > MAX_ARIA2_PENDING {
        entries.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        entries.truncate(MAX_ARIA2_PENDING);
    }
    store_pending_cache(path, &entries);
}

fn remove_pending_in(path: &std::path::Path, gids: &[String], info_hashes: &[String]) {
    if gids.is_empty() && info_hashes.is_empty() {
        return;
    }
    let _guard = aria2_store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = load_pending_from(path);
    let before = entries.len();
    if before == 0 {
        return;
    }
    entries.retain(|e| {
        if gids.iter().any(|g| !g.is_empty() && g == &e.gid) {
            return false;
        }
        if let Some(ref ih) = e.info_hash
            && info_hashes.iter().any(|h| !h.is_empty() && h.eq_ignore_ascii_case(ih))
        {
            return false;
        }
        true
    });
    if entries.len() != before {
        store_pending_cache(path, &entries);
    }
}

fn find_pending_opts_in(
    path: &std::path::Path,
    gid: &str,
    info_hash: Option<&str>,
) -> Option<serde_json::Map<String, Value>> {
    let _guard = aria2_store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let ih = info_hash.map(str::trim).filter(|s| !s.is_empty());
    load_pending_from(path)
        .into_iter()
        .find(|e| {
            (!gid.is_empty() && e.gid == gid)
                || (ih.is_some()
                    && e.info_hash
                        .as_deref()
                        .is_some_and(|x| x.eq_ignore_ascii_case(ih.unwrap_or(""))))
        })
        .map(|e| e.opts)
}

fn collect_persisted_delete_targets(
    rec: &PersistedAria2Task,
    targets: &mut Vec<PathBuf>,
    roots: &mut Vec<PathBuf>,
) {
    let dir_str = rec.task.save_path.trim();
    let dir_path = (!dir_str.is_empty()).then(|| PathBuf::from(dir_str));
    if let Some(ref dp) = dir_path {
        roots.push(dp.clone());
    }
    for f in &rec.files {
        let p_str = f.path.trim();
        if p_str.is_empty() || p_str.starts_with('[') {
            continue;
        }
        targets.push(PathBuf::from(p_str));
    }
    if rec.files.is_empty()
        && let Some(ref dp) = dir_path
        && !rec.task.name.trim().is_empty()
        && !rec.task.name.starts_with('[')
    {
        targets.push(dp.join(rec.task.name.trim()));
    }
    if let Some(ref dp) = dir_path
        && let Some(ih) = rec
            .task
            .info_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        targets.push(dp.join(format!("{ih}.aria2")));
    }
}

type InspectedTorrentCache = Arc<Mutex<HashMap<String, (String, Option<PathBuf>, Option<String>)>>>;

struct RetrySpec {
    uris: Vec<String>,
    dir: Option<String>,
    info_hash: Option<String>,
    http_out: Option<String>,
}

const LIST_KEYS: &[&str] = &[
    "gid",
    "status",
    "totalLength",
    "completedLength",
    "downloadSpeed",
    "uploadSpeed",
    "dir",
    "infoHash",
    "bittorrent",
    "seeder",
    "numSeeders",
    "files",
    "errorCode",
    "errorMessage",
    "following",
    "followedBy",
    "verifiedLength",
    "verifyIntegrityPending",
];

struct Aria2InspectGuard {
    engine: Aria2Engine,
    meta_gid: Option<String>,
    torrent_gid: Option<String>,
    stage_dir: Option<PathBuf>,
    armed: bool,
}

impl Drop for Aria2InspectGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let engine = self.engine.clone();
        let meta_gid = self.meta_gid.clone();
        let torrent_gid = self.torrent_gid.clone();
        let stage_dir = self.stage_dir.clone();
        tokio::spawn(async move {
            if let Some(ref tg) = torrent_gid {
                let _ = engine.rpc("aria2.forceRemove", vec![json!(tg)]).await;
                let _ = engine.rpc("aria2.removeDownloadResult", vec![json!(tg)]).await;
                if let Ok(mut map) = engine.inspected_torrents.lock() {
                    map.remove(tg);
                }
            }
            if let Some(ref mg) = meta_gid {
                let _ = engine.rpc("aria2.forceRemove", vec![json!(mg)]).await;
                let _ = engine.rpc("aria2.removeDownloadResult", vec![json!(mg)]).await;
            }
            if let Some(sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(&sd);
            }
        });
    }
}

#[derive(Clone)]
pub struct Aria2Engine {
    cfg: Aria2Config,
    client: reqwest::Client,
    created_at_map: Arc<Mutex<HashMap<String, i64>>>,
    seen_complete_map: Arc<Mutex<HashMap<String, i64>>>,
    file_seen_complete_map: Arc<Mutex<HashMap<(String, usize), i64>>>,
    inspected_torrents: InspectedTorrentCache,
    torrent_cache: Arc<Mutex<HashMap<String, String>>>,
    incomplete_files_cache: Arc<Mutex<HashMap<String, Vec<PathBuf>>>>,
    last_ts: Arc<AtomicI64>,
}

impl Aria2Engine {
    pub fn new(cfg: Aria2Config) -> Self {
        let client = crate::common::shared_stateless_client(&cfg.rpc_url);
        Self {
            cfg,
            client,
            created_at_map: Arc::new(Mutex::new(HashMap::new())),
            seen_complete_map: Arc::new(Mutex::new(HashMap::new())),
            file_seen_complete_map: Arc::new(Mutex::new(HashMap::new())),
            inspected_torrents: Arc::new(Mutex::new(HashMap::new())),
            torrent_cache: Arc::new(Mutex::new(HashMap::new())),
            incomplete_files_cache: Arc::new(Mutex::new(HashMap::new())),
            last_ts: Arc::new(AtomicI64::new(0)),
        }
    }

    /// 读取最近一次 `list()` 缓存的未完成单文件落盘路径（零额外 RPC）。
    pub(crate) fn cached_incomplete_paths(&self, gid: &str) -> Option<Vec<PathBuf>> {
        self.incomplete_files_cache
            .lock()
            .ok()
            .and_then(|m| m.get(gid).cloned())
    }

    fn history_path() -> PathBuf {
        crate::provision::state_root().join("aria2-history.json")
    }

    fn pending_path() -> PathBuf {
        crate::provision::state_root().join("aria2-pending.json")
    }

    fn record_pending_torrent(
        &self,
        gid: &str,
        info_hash: Option<&str>,
        torrent_b64: &str,
        opts: &serde_json::Map<String, Value>,
    ) {
        if torrent_b64.trim().is_empty() {
            return;
        }
        let ih = info_hash
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let created_at = chrono::Utc::now().timestamp_millis();
        upsert_pending_in(
            &Self::pending_path(),
            PendingAria2Torrent {
                gid: gid.to_string(),
                info_hash: ih,
                torrent_b64: torrent_b64.to_string(),
                opts: opts.clone(),
                created_at,
            },
        );
    }

    fn cache_torrent_b64(&self, info_hash: Option<&str>, b64: &str) {
        let Some(ih) = info_hash.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) else {
            return;
        };
        if b64.is_empty() {
            return;
        }
        if let Ok(mut g) = self.torrent_cache.lock() {
            if g.len() >= 128 && !g.contains_key(&ih) {
                let keys: Vec<String> = g.keys().take(g.len() / 2).cloned().collect();
                for k in keys {
                    g.remove(&k);
                }
            }
            g.insert(ih, b64.to_string());
        }
    }

    fn get_cached_torrent_b64(&self, info_hash: &str) -> Option<String> {
        let ih = info_hash.trim().to_ascii_lowercase();
        if ih.is_empty() {
            return None;
        }
        self.torrent_cache.lock().ok().and_then(|g| g.get(&ih).cloned())
    }

    fn evict_cached_torrent(&self, info_hash: Option<&str>) {
        if let Some(ih) = info_hash.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty())
            && let Ok(mut g) = self.torrent_cache.lock()
        {
            g.remove(&ih);
        }
    }

    pub(crate) fn find_matching_torrent_files(dir: &std::path::Path, info_hash: &str) -> Vec<PathBuf> {
        let target = info_hash.trim().to_ascii_lowercase();
        if target.is_empty() {
            return Vec::new();
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_file() {
                continue;
            }
            let is_torrent = p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("torrent"));
            if !is_torrent {
                continue;
            }
            let stem_match = p
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(&target));
            if stem_match {
                out.push(p);
                continue;
            }
            let Ok(meta) = ent.metadata() else {
                continue;
            };
            if meta.len() > 4 * 1024 * 1024 {
                continue;
            }
            let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if let Ok(bytes) = std::fs::read(&p)
                && let Some((ih, _)) = crate::torrent::extract_torrent_info(&bytes, fname)
                && ih.eq_ignore_ascii_case(&target)
            {
                out.push(p);
            }
        }
        out
    }

    pub fn inspected_info_hash(&self, gid: &str) -> Option<String> {
        self.inspected_torrents
            .lock()
            .ok()
            .and_then(|m| m.get(gid).and_then(|(_, _, h)| h.clone()))
    }

    async fn has_existing_info_hash(&self, info_hash: &str) -> bool {
        let target = info_hash.trim();
        if target.is_empty() {
            return false;
        }
        if let Ok(list) = self.list().await {
            return list.iter().any(|t| {
                t.info_hash
                    .as_deref()
                    .is_some_and(|ih| ih.eq_ignore_ascii_case(target))
            });
        }
        false
    }

    fn read_saved_torrent_b64(stage_dir: &std::path::Path, info_hash: Option<&str>) -> Option<String> {
        if let Some(h) = info_hash.filter(|s| !s.is_empty()) {
            for candidate in [format!("{}.torrent", h.to_ascii_lowercase()), format!("{}.torrent", h.to_ascii_uppercase())] {
                let p = stage_dir.join(candidate);
                if let Ok(bytes) = std::fs::read(&p)
                    && !bytes.is_empty()
                {
                    return Some(base64::engine::general_purpose::STANDARD.encode(bytes));
                }
            }
        }
        if let Ok(rd) = std::fs::read_dir(stage_dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
                    && let Ok(bytes) = std::fs::read(&path)
                    && !bytes.is_empty()
                {
                    return Some(base64::engine::general_purpose::STANDARD.encode(bytes));
                }
            }
        }
        None
    }

    pub(crate) fn build_index_outs(
        files: &[(usize, String)],
        target_title: Option<&str>,
        conflict_isolate: bool,
        renames: &[crate::hub::FileRenameItem],
    ) -> Vec<String> {
        if files.is_empty() {
            return Vec::new();
        }
        let rename_map: HashMap<usize, String> = renames
            .iter()
            .filter_map(|r| {
                let clean = crate::hub::sanitize_rel_path(&r.new_path)?;
                if clean == r.old_path {
                    return None;
                }
                Some((r.index, clean))
            })
            .collect();

        let is_single_file = files.len() == 1 && !files[0].1.contains('/');
        let common_root: Option<String> = if is_single_file {
            None
        } else {
            let first_seg = files[0].1.split('/').next().unwrap_or("").to_string();
            if !first_seg.is_empty()
                && files
                    .iter()
                    .all(|(_, p)| p.starts_with(&format!("{first_seg}/")))
            {
                Some(first_seg)
            } else {
                None
            }
        };

        let clean_title = target_title.and_then(crate::hub::sanitize_single_segment);
        let desired_root: Option<String> = if is_single_file {
            let orig_file = &files[0].1;
            let base = clean_title.clone().unwrap_or_else(|| orig_file.clone());
            let final_name = if conflict_isolate {
                crate::hub::append_engine_suffix_for_file(&base, "aria2")
            } else {
                base
            };
            if final_name != *orig_file {
                Some(final_name)
            } else {
                None
            }
        } else {
            let orig_dir = common_root.as_deref().unwrap_or("");
            let base = clean_title
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| if !orig_dir.is_empty() { Some(orig_dir.to_string()) } else { None });
            let final_dir = match (base, conflict_isolate) {
                (Some(b), true) => Some(crate::hub::append_engine_suffix_for_dir(&b, "aria2")),
                (Some(b), false) => Some(b),
                (None, true) => Some("download-aria2".to_string()),
                (None, false) => None,
            };
            match final_dir {
                Some(fd) if fd != orig_dir => Some(fd),
                _ => None,
            }
        };

        let mut outs = Vec::new();
        for (idx, orig_rel) in files {
            let mut cur = rename_map.get(idx).cloned().unwrap_or_else(|| orig_rel.clone());
            if let Some(ref dr) = desired_root {
                if is_single_file {
                    if !rename_map.contains_key(idx) {
                        cur = dr.clone();
                    } else if conflict_isolate {
                        cur = crate::hub::append_engine_suffix_for_file(&cur, "aria2");
                    }
                } else if let Some(ref cr) = common_root {
                    let prefix = format!("{cr}/");
                    if let Some(rest) = cur.strip_prefix(&prefix) {
                        cur = format!("{dr}/{rest}");
                    } else if !cur.starts_with(&format!("{dr}/")) {
                        cur = format!("{dr}/{cur}");
                    }
                } else if !cur.starts_with(&format!("{dr}/")) {
                    cur = format!("{dr}/{cur}");
                }
            }
            if cur != *orig_rel || desired_root.is_some() {
                outs.push(format!("{idx}={cur}"));
            }
        }
        outs
    }

    fn resolve_seen_complete(&self, gid: &str, v: &Value, is_seeder: bool, status: &str) -> Option<i64> {
        let num_seeders = v["numSeeders"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let now_ms = chrono::Utc::now().timestamp_millis();
        if num_seeders > 0 || is_seeder {
            if let Ok(mut map) = self.seen_complete_map.lock() {
                if map.len() > 4096 && !map.contains_key(gid) {
                    let excess = map.len() / 2;
                    let mut keys: Vec<(String, i64)> = map.iter().map(|(k, &v)| (k.clone(), v)).collect();
                    keys.sort_by_key(|(_, v)| *v);
                    for (k, _) in keys.into_iter().take(excess) {
                        map.remove(&k);
                    }
                }
                map.insert(gid.to_string(), now_ms);
            }
            return Some(now_ms);
        }
        if let Ok(map) = self.seen_complete_map.lock()
            && let Some(&ts) = map.get(gid)
        {
            return Some(ts);
        }
        if status == "completed" {
            let file_mtime = v["files"][0]["path"]
                .as_str()
                .filter(|p| !p.is_empty() && !p.starts_with("[METADATA]"))
                .map(|p| crate::common::file_mtime_ms(std::path::Path::new(p)))
                .filter(|&ms| ms > 0)
                .map(|ms| ms as i64);
            let ts = file_mtime.unwrap_or(now_ms);
            if let Ok(mut map) = self.seen_complete_map.lock() {
                if map.len() > 4096 && !map.contains_key(gid) {
                    let excess = map.len() / 2;
                    let mut keys: Vec<(String, i64)> = map.iter().map(|(k, &v)| (k.clone(), v)).collect();
                    keys.sort_by_key(|(_, v)| *v);
                    for (k, _) in keys.into_iter().take(excess) {
                        map.remove(&k);
                    }
                }
                map.insert(gid.to_string(), ts);
            }
            return Some(ts);
        }
        None
    }

    fn next_created_ts(&self) -> i64 {
        let now = chrono::Utc::now().timestamp_millis();
        loop {
            let prev = self.last_ts.load(Ordering::SeqCst);
            let next = now.max(prev + 1);
            if self.last_ts.compare_exchange(prev, next, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return next;
            }
        }
    }

    fn record_created(&self, gid: &str) -> i64 {
        let ts = self.next_created_ts();
        if !gid.is_empty()
            && let Ok(mut map) = self.created_at_map.lock()
        {
            if map.len() > 4096 && !map.contains_key(gid) {
                let excess = map.len() / 2;
                let mut keys: Vec<(String, i64)> = map.iter().map(|(k, &v)| (k.clone(), v)).collect();
                keys.sort_by_key(|(_, v)| *v);
                for (k, _) in keys.into_iter().take(excess) {
                    map.remove(&k);
                }
            }
            map.insert(gid.to_string(), ts);
        }
        ts
    }

    fn resolve_created_at(&self, v: &Value, gid: &str, fallback_order: i64) -> i64 {
        if let Ok(map) = self.created_at_map.lock() {
            if let Some(&ts) = map.get(gid) {
                return ts;
            }
            if let Some(parent_gid) = v["following"].as_str()
                && let Some(&pts) = map.get(parent_gid)
            {
                drop(map);
                let ts = pts + 1;
                if let Ok(mut m) = self.created_at_map.lock() {
                    m.insert(gid.to_string(), ts);
                }
                return ts;
            }
        }
        // 对于服务启动前已存在的任务，优先读取磁盘文件修改时间，否则按队列顺序赋予稳定基准时间戳
        let disk_ts = v["files"][0]["path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok().or_else(|| m.created().ok()))
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(fallback_order);
        if !gid.is_empty()
            && let Ok(mut map) = self.created_at_map.lock()
        {
            map.insert(gid.to_string(), disk_ts);
        }
        disk_ts
    }

    async fn rpc(&self, method: &str, mut params: Vec<Value>) -> Result<Value, AppError> {
        if !self.cfg.secret.is_empty() {
            params.insert(0, json!(format!("token:{}", self.cfg.secret)));
        }
        let body = json!({ "jsonrpc": "2.0", "id": "korafs", "method": method, "params": params });
        let resp: Value = self.client.post(&self.cfg.rpc_url).json(&body).send().await
            .map_err(|e| AppError::BadRequest(format!("aria2 服务未连接或超时: {e}")))?
            .json().await.map_err(|e| AppError::BadRequest(format!("aria2 响应解析失败: {e}")))?;
        if let Some(err) = resp.get("error") {
            let msg = err["message"].as_str().unwrap_or("aria2 RPC 请求失败");
            return Err(AppError::BadRequest(format!("aria2 错误: {msg}")));
        }
        Ok(resp["result"].clone())
    }

    fn map_item(&self, v: &Value, fallback_order: i64) -> DownloadTask {
        let total = v["totalLength"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let completed = v["completedLength"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let raw_path = v["files"][0]["path"].as_str().unwrap_or("");
        let has_bt_info = v["bittorrent"]["info"].is_object();
        let has_info_hash = v["infoHash"].as_str().is_some_and(|h| !h.is_empty());
        let is_meta = raw_path.starts_with("[METADATA]") || (has_info_hash && !has_bt_info);
        let dir_str = v["dir"].as_str().unwrap_or("").trim_end_matches('/');
        let disk_top = if !is_meta && !raw_path.is_empty() && !dir_str.is_empty() {
            raw_path
                .strip_prefix(dir_str)
                .map(|s| s.trim_start_matches('/'))
                .and_then(|rel| rel.split('/').next())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let bt_info_name = v["bittorrent"]["info"]["name"].as_str().filter(|s| !s.is_empty());
        let name = match (disk_top, bt_info_name) {
            (Some(dt), Some(bn)) if dt != bn => dt,
            (_, Some(bn)) => bn,
            (Some(dt), None) => dt,
            _ => v["files"][0]["path"]
                .as_str()
                .and_then(|p| p.rsplit('/').next())
                .filter(|s| !s.is_empty())
                .or_else(|| v["files"][0]["uris"][0]["uri"].as_str().and_then(|u| u.rsplit('/').next()).filter(|s| !s.is_empty()))
                .unwrap_or("aria2-task"),
        }.to_string();
        let is_seeder = v["seeder"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("true"))
            || v["seeder"].as_bool().unwrap_or(false);
        let (status, progress, error_message) = map_aria2_status_and_error(v, total, completed, is_meta, is_seeder);
        let has_video = v["files"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .any(|f| f["path"].as_str().is_some_and(crate::model::is_video_filename))
            })
            .unwrap_or(false)
            || crate::model::is_video_filename(&name);
        let gid = v["gid"].as_str().unwrap_or("");
        let created_at = self.resolve_created_at(v, gid, fallback_order);
        let seen_complete = self.resolve_seen_complete(gid, v, is_seeder, status);
        let dl_speed = if status == "downloading" {
            v["downloadSpeed"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0)
        } else {
            0
        };
        let ul_speed = if status == "downloading" || status == "seeding" {
            v["uploadSpeed"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0)
        } else {
            0
        };
        DownloadTask {
            id: gid.into(),
            engine: "aria2".into(),
            name,
            status: status.into(),
            progress,
            total_size: total,
            completed_size: completed,
            dl_speed,
            ul_speed,
            save_path: v["dir"].as_str().unwrap_or("").into(),
            has_video,
            created_at,
            seen_complete,
            error_message,
            info_hash: v["infoHash"].as_str().filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase()),
        }
    }

    fn make_list_call(&self, method: &str, mut extra: Vec<Value>) -> Value {
        let mut params = Vec::with_capacity(extra.len() + 2);
        if !self.cfg.secret.is_empty() {
            params.push(json!(format!("token:{}", self.cfg.secret)));
        }
        params.append(&mut extra);
        params.push(json!(LIST_KEYS));
        json!({ "methodName": method, "params": params })
    }

    pub async fn list(&self) -> Result<Vec<DownloadTask>, AppError> {
        let mut all = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut incomplete_snapshot: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let mut live_completed: Vec<PersistedAria2Task> = Vec::new();
        let mut fallback_seq: i64 = 1;
        let mut push_unique = |arr: &[Value]| {
            for v in arr {
                if v["status"].as_str() == Some("removed") {
                    continue;
                }
                if let Some(g) = v["gid"].as_str()
                    && is_aria2_gid_tombstoned(g)
                {
                    continue;
                }
                // 元数据任务已完成并自动生成正式磁力任务（followedBy 非空）时，隐藏旧的 [METADATA] 占位项
                let is_followed_meta = v["followedBy"].as_array().is_some_and(|a| !a.is_empty())
                    && (v["files"][0]["path"].as_str().unwrap_or("").starts_with("[METADATA]")
                        || (v["infoHash"].as_str().is_some_and(|h| !h.is_empty()) && !v["bittorrent"]["info"].is_object()));
                if is_followed_meta {
                    continue;
                }
                let item = self.map_item(v, fallback_seq);
                fallback_seq += 1;
                if !item.id.is_empty() && seen.insert(item.id.clone()) {
                    if item.status != "completed" && item.status != "seeding" {
                        let inc_paths: Vec<PathBuf> = v["files"]
                            .as_array()
                            .map(|farr| {
                                farr.iter()
                                    .filter(|f| f["selected"].as_str() != Some("false"))
                                    .filter_map(|f| {
                                        let len: u64 = f["length"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
                                        let done: u64 = f["completedLength"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
                                        if len > 0 && done >= len {
                                            return None;
                                        }
                                        let p = f["path"].as_str().map(str::trim).unwrap_or("");
                                        if p.is_empty() || p.starts_with('[') { None } else { Some(PathBuf::from(p)) }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if !inc_paths.is_empty() {
                            incomplete_snapshot.insert(item.id.clone(), inc_paths);
                        }
                    }
                    if item.status == "completed" && !item.name.starts_with("[METADATA]") {
                        let files: Vec<PersistedAria2File> = v["files"]
                            .as_array()
                            .map(|farr| {
                                farr.iter()
                                    .filter(|f| f["selected"].as_str() != Some("false"))
                                    .filter_map(|f| {
                                        let p = f["path"].as_str().map(str::trim).unwrap_or("");
                                        if p.is_empty() || p.starts_with('[') {
                                            return None;
                                        }
                                        let index = f["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1);
                                        let size = f["length"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
                                        Some(PersistedAria2File { index, path: p.to_string(), size })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if item.total_size > 0 || !files.is_empty() {
                            live_completed.push(PersistedAria2Task {
                                task: item.clone(),
                                files,
                            });
                        }
                    }
                    all.push(item);
                }
            }
        };
        const PAGE: usize = 1000;
        const MAX_ITEMS: usize = 5000;
        let init_calls = vec![
            self.make_list_call("aria2.tellActive", vec![]),
            self.make_list_call("aria2.tellWaiting", vec![json!(0), json!(PAGE)]),
            self.make_list_call("aria2.tellStopped", vec![json!(0), json!(PAGE)]),
        ];
        let results = self
            .multicall(init_calls)
            .await
            .ok_or_else(|| AppError::BadRequest("aria2 查询任务列表失败".into()))?;
        if results.len() != 3 {
            return Err(AppError::BadRequest("aria2 查询任务列表不完整".into()));
        }
        let mut need_more_waiting = false;
        let mut need_more_stopped = false;
        for (idx, item) in results.iter().enumerate() {
            let Some(arr) = item.as_array().and_then(|outer| outer.first()).and_then(|v| v.as_array()) else {
                return Err(AppError::BadRequest("aria2 部分任务队列响应异常".into()));
            };
            push_unique(arr);
            if idx == 1 && arr.len() >= PAGE {
                need_more_waiting = true;
            } else if idx == 2 && arr.len() >= PAGE {
                need_more_stopped = true;
            }
        }
        for (method, need_more) in [
            ("aria2.tellWaiting", need_more_waiting),
            ("aria2.tellStopped", need_more_stopped),
        ] {
            if !need_more {
                continue;
            }
            let mut offset = PAGE;
            while offset < MAX_ITEMS {
                match self
                    .rpc(method, vec![json!(offset), json!(PAGE), json!(LIST_KEYS)])
                    .await
                {
                    Ok(Value::Array(arr)) => {
                        let got = arr.len();
                        push_unique(&arr);
                        if got < PAGE {
                            break;
                        }
                        offset += got;
                    }
                    _ => {
                        return Err(AppError::BadRequest("aria2 任务分页拉取失败".into()));
                    }
                }
            }
        }
        if let Ok(mut inc) = self.incomplete_files_cache.lock() {
            *inc = incomplete_snapshot;
        }
        let persisted = sync_history_file(&Self::history_path(), &live_completed);
        if !live_completed.is_empty() {
            let done_gids: Vec<String> = live_completed.iter().map(|r| r.task.id.clone()).collect();
            let done_hashes: Vec<String> = live_completed
                .iter()
                .filter_map(|r| r.task.info_hash.as_deref().map(|s| s.to_ascii_lowercase()))
                .collect();
            remove_pending_in(&Self::pending_path(), &done_gids, &done_hashes);
        }
        let live_save_names: std::collections::HashSet<(String, String)> = all
            .iter()
            .map(|t| (t.save_path.trim().to_string(), t.name.clone()))
            .collect();
        let live_hashes: std::collections::HashSet<String> = all
            .iter()
            .filter_map(|t| t.info_hash.as_deref().map(|h| h.trim().to_ascii_lowercase()))
            .filter(|h| !h.is_empty())
            .collect();
        for mut rec in persisted {
            if rec.task.id.is_empty() || seen.contains(&rec.task.id) {
                continue;
            }
            if live_save_names.contains(&(rec.task.save_path.trim().to_string(), rec.task.name.clone())) {
                continue;
            }
            if rec
                .task
                .info_hash
                .as_deref()
                .is_some_and(|ih| live_hashes.contains(&ih.trim().to_ascii_lowercase()))
            {
                continue;
            }
            normalize_completed_task(&mut rec.task);
            seen.insert(rec.task.id.clone());
            all.push(rec.task);
        }
        Ok(all)
    }

    /// 立即通过 JSON-RPC 同步默认保存目录与元数据策略（无需重启 aria2）
    pub async fn sync_save_path(&self) {
        let save_dir = self.cfg.save_path.trim();
        if save_dir.is_empty() {
            return;
        }
        let _ = self
            .rpc(
                "aria2.changeGlobalOption",
                vec![json!({
                    "dir": save_dir,
                    "bt-save-metadata": "false",
                    "rpc-save-upload-metadata": "false",
                    "bt-remove-unselected-file": "true",
                    "seed-time": "0",
                })],
            )
            .await;
    }

    pub async fn test_connection(&self) -> Result<String, String> {
        let res = self.rpc("aria2.getVersion", vec![]).await.map_err(|e| e.to_string())?;
        let ver = res["version"].as_str().unwrap_or("unknown");
        Ok(format!("aria2 v{ver}"))
    }

    /// 主动将当前任务列表刷写到 aria2.session，防止断电或进程异常退出丢失任务
    pub(crate) async fn save_session(&self) {
        let _ = self.rpc("aria2.saveSession", vec![]).await;
    }

    /// 退出/在线更新前同步持久化已完成历史与 aria2.session
    pub async fn flush_state(&self) {
        let _ = self.list().await;
        self.save_session().await;
    }

    /// aria2c 新启动后恢复尚未完成的 base64 addTorrent 任务，依赖 .aria2 分片校验断点续传
    pub async fn restore_pending_torrents(&self) {
        let pending = {
            let _guard = aria2_store_lock().lock().unwrap_or_else(|e| e.into_inner());
            load_pending_from(&Self::pending_path())
        };
        if pending.is_empty() {
            return;
        }
        let history = {
            let _guard = aria2_store_lock().lock().unwrap_or_else(|e| e.into_inner());
            load_history_from(&Self::history_path())
        };
        let live = self.list().await.unwrap_or_default();
        let tracker_str = self.sync_trackers().await;

        let mut done_gids = std::collections::HashSet::new();
        let mut done_hashes = std::collections::HashSet::new();
        for rec in &history {
            if !rec.task.id.is_empty() {
                done_gids.insert(rec.task.id.clone());
            }
            if let Some(ref ih) = rec.task.info_hash {
                done_hashes.insert(ih.trim().to_ascii_lowercase());
            }
        }
        let mut live_gids = std::collections::HashSet::new();
        let mut live_hashes = std::collections::HashSet::new();
        for t in &live {
            if !t.id.is_empty() {
                live_gids.insert(t.id.clone());
            }
            if let Some(ref ih) = t.info_hash {
                live_hashes.insert(ih.trim().to_ascii_lowercase());
            }
        }

        let mut gid_updates_by_hash: HashMap<String, String> = HashMap::new();
        let mut gid_updates_by_gid: HashMap<String, String> = HashMap::new();
        let mut changed = false;
        for entry in pending {
            let ih_low = entry
                .info_hash
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let already_done = (!entry.gid.is_empty() && done_gids.contains(&entry.gid))
                || ih_low.as_ref().is_some_and(|ih| done_hashes.contains(ih));
            if already_done {
                changed = true;
                continue;
            }
            let already_live = (!entry.gid.is_empty() && live_gids.contains(&entry.gid))
                || ih_low.as_ref().is_some_and(|ih| live_hashes.contains(ih));
            if already_live {
                continue;
            }

            let mut opts = entry.opts.clone();
            opts.insert("bt-save-metadata".into(), json!("false"));
            opts.insert("rpc-save-upload-metadata".into(), json!("false"));
            opts.insert("seed-time".into(), json!("0"));
            opts.insert("file-allocation".into(), json!("trunc"));
            opts.insert("check-integrity".into(), json!("true"));
            opts.insert("auto-file-renaming".into(), json!("false"));
            if let Some(ref tr) = tracker_str {
                opts.insert("bt-tracker".into(), json!(tr));
            } else {
                opts.remove("bt-tracker");
            }
            if let Ok(res) = self
                .rpc(
                    "aria2.addTorrent",
                    vec![json!(&entry.torrent_b64), json!([]), Value::Object(opts)],
                )
                .await
            {
                if let Some(new_gid) = res.as_str().filter(|s| !s.is_empty()) {
                    if entry.gid != new_gid {
                        if let Some(ref ih) = ih_low {
                            gid_updates_by_hash.insert(ih.clone(), new_gid.to_string());
                        } else if !entry.gid.is_empty() {
                            gid_updates_by_gid.insert(entry.gid.clone(), new_gid.to_string());
                        }
                        changed = true;
                    }
                    self.record_created(new_gid);
                    live_gids.insert(new_gid.to_string());
                }
                if let Some(ref ih) = ih_low {
                    live_hashes.insert(ih.clone());
                }
                self.cache_torrent_b64(ih_low.as_deref(), &entry.torrent_b64);
            }
        }

        if changed {
            let _guard = aria2_store_lock().lock().unwrap_or_else(|e| e.into_inner());
            let mut latest = load_pending_from(&Self::pending_path());
            latest.retain(|e| {
                let ih = e
                    .info_hash
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                let is_done = (!e.gid.is_empty() && done_gids.contains(&e.gid))
                    || ih.as_ref().is_some_and(|h| done_hashes.contains(h));
                !is_done
            });
            for e in &mut latest {
                let ih = e
                    .info_hash
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                if let Some(new_gid) = ih.as_ref().and_then(|h| gid_updates_by_hash.get(h)) {
                    e.gid = new_gid.clone();
                } else if let Some(new_gid) = gid_updates_by_gid.get(&e.gid) {
                    e.gid = new_gid.clone();
                }
            }
            store_pending_cache(&Self::pending_path(), &latest);
        }
        self.save_session().await;
    }

    /// 每次添加新任务前实时拉取最新 trackers 并同步到 aria2 全局 bt-tracker，同时返回逗号分隔串供单任务直传
    pub async fn sync_trackers(&self) -> Option<String> {
        let trackers = if self.cfg.auto_trackers { crate::trackers::fetch_latest_trackers_fast().await } else { Vec::new() };
        if trackers.is_empty() {
            return None;
        }
        let joined = crate::trackers::join_for_aria2(&trackers);
        let me = self.clone();
        let bg = joined.clone();
        tokio::spawn(async move {
            let _ = me
                .rpc("aria2.changeGlobalOption", vec![json!({ "bt-tracker": bg })])
                .await;
        });
        Some(joined)
    }

    fn apply_http_safe_opts(opts: &mut serde_json::Map<String, Value>) {
        // 使用通用浏览器 User-Agent 与合理重试/连接策略，大幅减少批量 HTTP 下载遭遇源站 403/429/瞬断报错
        opts.insert(
            "user-agent".into(),
            json!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"),
        );
        opts.insert("max-tries".into(), json!("5"));
        opts.insert("retry-wait".into(), json!("3"));
        opts.insert("connect-timeout".into(), json!("20"));
        opts.insert("timeout".into(), json!("30"));
        opts.insert("max-connection-per-server".into(), json!("4"));
        opts.insert("split".into(), json!("4"));
        opts.insert("auto-file-renaming".into(), json!("true"));
        opts.insert("allow-overwrite".into(), json!("false"));
    }

    pub async fn add(&self, uri: &str, save_path: Option<&str>, out: Option<&str>) -> Result<(), AppError> {
        let is_bt = crate::common::is_bt_uri(uri);
        let tracker_str = if is_bt { self.sync_trackers().await } else { None };
        let mut opts = serde_json::Map::new();
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });
        let clean_out = out.map(str::trim).filter(|s| !s.is_empty());
        if is_bt {
            if let Some(ih) = crate::hub::extract_infohash(uri)
                && self.has_existing_info_hash(&ih).await
            {
                return Err(AppError::BadRequest("该种子任务已存在于 aria2 下载列表中".into()));
            }
            if let (Some(base_dir), Some(iso_name)) = (dir, clean_out) {
                // 跨引擎冲突：先在隐藏暂存目录拉取磁力元数据并保存 .torrent，拿到真实文件列表后立即用 index-out 改名落盘到 base_dir
                let stage_dir = crate::hub::make_meta_stage_dir(base_dir, "a2");
                if let Some(ref sd) = stage_dir {
                    opts.insert("dir".into(), json!(sd.to_string_lossy()));
                } else {
                    opts.insert("dir".into(), json!(base_dir));
                }
                opts.insert("pause-metadata".into(), json!("true"));
                opts.insert("bt-save-metadata".into(), json!("true"));
                opts.insert("rpc-save-upload-metadata".into(), json!("false"));
                opts.insert("seed-time".into(), json!("0"));
                if let Some(ref tr) = tracker_str {
                    opts.insert("bt-tracker".into(), json!(tr));
                }
                let res = match self.rpc("aria2.addUri", vec![json!([uri]), Value::Object(opts)]).await {
                    Ok(v) => v,
                    Err(e) => {
                        if let Some(ref sd) = stage_dir {
                            crate::hub::cleanup_meta_stage_dir(sd);
                        }
                        return Err(e);
                    }
                };
                if let Some(meta_gid) = res.as_str() {
                    self.record_created(meta_gid);
                    if let Some(sd) = stage_dir {
                        let eng = self.clone();
                        let meta_gid_s = meta_gid.to_string();
                        let target_dir = base_dir.to_string();
                        let tr_clone = tracker_str.clone();
                        let iso_title = iso_name.to_string();
                        tokio::spawn(async move {
                            eng.finalize_isolated_magnet(&meta_gid_s, &sd, &target_dir, Some(&iso_title), tr_clone.as_deref()).await;
                        });
                    }
                } else if let Some(ref sd) = stage_dir {
                    crate::hub::cleanup_meta_stage_dir(sd);
                }
                return Ok(());
            }
            if let Some(d) = dir {
                opts.insert("dir".into(), json!(d));
            }
            opts.insert("file-allocation".into(), json!("trunc"));
            opts.insert("bt-save-metadata".into(), json!("false"));
            opts.insert("rpc-save-upload-metadata".into(), json!("false"));
            opts.insert("seed-time".into(), json!("0"));
            if let Some(ref tr) = tracker_str {
                opts.insert("bt-tracker".into(), json!(tr));
            }
        } else {
            if let Some(d) = dir { opts.insert("dir".into(), json!(d)); }
            opts.insert("file-allocation".into(), json!("trunc"));
            Self::apply_http_safe_opts(&mut opts);
            if let Some(name) = clean_out {
                opts.insert("out".into(), json!(name));
            }
        }
        let res = self.rpc("aria2.addUri", vec![json!([uri]), Value::Object(opts)]).await?;
        if let Some(gid) = res.as_str() {
            self.record_created(gid);
        }
        self.save_session().await;
        Ok(())
    }

    async fn finalize_isolated_magnet(
        &self,
        meta_gid: &str,
        stage_dir: &std::path::Path,
        target_dir: &str,
        target_title: Option<&str>,
        tracker_str: Option<&str>,
    ) {
        let mut tell_err_streak = 0usize;
        // 前 3 分钟按 500ms 轮询，之后放缓至 5s（最长再等待 12 分钟），避免慢速磁力被静默遗弃在暂存目录
        for iter in 0..504 {
            match self.rpc("aria2.tellStatus", vec![json!(meta_gid)]).await {
                Ok(st) => {
                    tell_err_streak = 0;
                    if let Some(gid2) = st["followedBy"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
                        let _ = self.rpc("aria2.removeDownloadResult", vec![json!(meta_gid)]).await;
                        let st2 = self.rpc("aria2.tellStatus", vec![json!(gid2)]).await.unwrap_or(Value::Null);
                        let info_hash = st2["infoHash"].as_str();
                        let dir_prefix = st2["dir"].as_str().unwrap_or("").trim_end_matches('/');
                        let mut rel_files: Vec<(usize, String)> = Vec::new();
                        if let Ok(Value::Array(arr)) = self.rpc("aria2.getFiles", vec![json!(gid2)]).await {
                            for v in arr {
                                let idx = v["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1);
                                let raw_path = v["path"].as_str().unwrap_or("");
                                let rel = if !dir_prefix.is_empty() {
                                    raw_path.strip_prefix(dir_prefix).map(|s| s.trim_start_matches('/')).unwrap_or(raw_path)
                                } else {
                                    raw_path
                                };
                                if !rel.is_empty() {
                                    rel_files.push((idx, rel.to_string()));
                                }
                            }
                        }
                        let mut saved_b64 = None;
                        for _ in 0..20 {
                            if let Some(b) = Self::read_saved_torrent_b64(stage_dir, info_hash) {
                                saved_b64 = Some(b);
                                break;
                            }
                            if !dir_prefix.is_empty()
                                && let Some(b) = Self::read_saved_torrent_b64(std::path::Path::new(dir_prefix), info_hash)
                            {
                                saved_b64 = Some(b);
                                break;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        }
                        if let Some(tb64) = saved_b64 {
                            self.cache_torrent_b64(info_hash, &tb64);
                            let index_outs = Self::build_index_outs(&rel_files, target_title, true, &[]);
                            let mut opts = serde_json::Map::new();
                            opts.insert("dir".into(), json!(target_dir));
                            opts.insert("file-allocation".into(), json!("trunc"));
                            opts.insert("bt-save-metadata".into(), json!("false"));
                            opts.insert("rpc-save-upload-metadata".into(), json!("false"));
                            opts.insert("seed-time".into(), json!("0"));
                            if !index_outs.is_empty() {
                                opts.insert("index-out".into(), json!(index_outs));
                            }
                            if let Some(tr) = tracker_str {
                                opts.insert("bt-tracker".into(), json!(tr));
                            }
                            let pending_opts = opts.clone();
                            let _ = self.rpc("aria2.forceRemove", vec![json!(gid2)]).await;
                            let _ = self.rpc("aria2.removeDownloadResult", vec![json!(gid2)]).await;
                            if let Ok(res) = self.rpc("aria2.addTorrent", vec![json!(tb64), json!([]), Value::Object(opts)]).await
                                && let Some(new_gid) = res.as_str()
                            {
                                crate::hub::cleanup_meta_stage_dir(stage_dir);
                                self.record_created(new_gid);
                                self.record_pending_torrent(new_gid, info_hash, &tb64, &pending_opts);
                                self.save_session().await;
                            } else {
                                // addTorrent 失败时记录 pending 以便重启恢复，并保留 stage_dir 避免元数据丢失
                                self.record_pending_torrent("", info_hash, &tb64, &pending_opts);
                            }
                            return;
                        }
                        // 兜底：若未能读到 .torrent，直接恢复
                        let _ = self.action(gid2, "resume").await;
                        return;
                    }
                    if matches!(st["status"].as_str(), Some("error") | Some("removed")) {
                        crate::hub::cleanup_meta_stage_dir(stage_dir);
                        return;
                    }
                }
                Err(_) => {
                    tell_err_streak += 1;
                    if iter >= 10 && tell_err_streak >= 5 {
                        crate::hub::cleanup_meta_stage_dir(stage_dir);
                        return;
                    }
                }
            }
            let sleep_ms = if iter < 360 { 500 } else { 5000 };
            tokio::time::sleep(std::time::Duration::from_millis(sleep_ms)).await;
        }
    }

    /// 通过 system.multicall 分批提交数百/数千条下载链接，大幅降低网络往返延迟
    pub async fn add_batch(&self, urls: &[String], save_path: Option<&str>) -> Result<(usize, usize), AppError> {
        let has_bt = urls.iter().any(|u| crate::common::is_bt_uri(u));
        let tracker_str = if has_bt { self.sync_trackers().await } else { None };
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });
        let mut http_opts = serde_json::Map::new();
        http_opts.insert("file-allocation".into(), json!("trunc"));
        if let Some(d) = dir {
            http_opts.insert("dir".into(), json!(d));
        }
        Self::apply_http_safe_opts(&mut http_opts);
        let http_opts_val = Value::Object(http_opts);

        let mut bt_opts = serde_json::Map::new();
        bt_opts.insert("file-allocation".into(), json!("trunc"));
        bt_opts.insert("bt-save-metadata".into(), json!("false"));
        bt_opts.insert("rpc-save-upload-metadata".into(), json!("false"));
        bt_opts.insert("seed-time".into(), json!("0"));
        if let Some(d) = dir {
            bt_opts.insert("dir".into(), json!(d));
        }
        if let Some(ref tr) = tracker_str {
            bt_opts.insert("bt-tracker".into(), json!(tr));
        }
        let bt_opts_val = Value::Object(bt_opts);

        let mut added = 0usize;
        let mut failed = 0usize;

        for chunk in urls.chunks(100) {
            let calls: Vec<Value> = chunk
                .iter()
                .map(|u| {
                    let chosen_opts = if crate::common::is_bt_uri(u) { bt_opts_val.clone() } else { http_opts_val.clone() };
                    let mut params = vec![json!([u]), chosen_opts];
                    if !self.cfg.secret.is_empty() {
                        params.insert(0, json!(format!("token:{}", self.cfg.secret)));
                    }
                    json!({ "methodName": "aria2.addUri", "params": params })
                })
                .collect();
            let body = json!({
                "jsonrpc": "2.0",
                "id": "korafs-batch",
                "method": "system.multicall",
                "params": [calls],
            });
            match self.client.post(&self.cfg.rpc_url).json(&body).send().await {
                Ok(resp) => match resp.json::<Value>().await {
                    Ok(val) => {
                        if let Some(results) = val["result"].as_array() {
                            for item in results {
                                if let Some(arr) = item.as_array() {
                                    if let Some(gid) = arr.first().and_then(|v| v.as_str()) {
                                        self.record_created(gid);
                                    }
                                    added += 1;
                                } else {
                                    failed += 1;
                                }
                            }
                        } else {
                            failed += chunk.len();
                        }
                    }
                    Err(_) => failed += chunk.len(),
                },
                Err(_) => failed += chunk.len(),
            }
        }
        if added > 0 {
            self.save_session().await;
        }
        Ok((added, failed))
    }

    pub async fn add_torrent_base64(&self, torrent_b64: &str, save_path: Option<&str>, conflict_subdir: Option<&str>) -> Result<(), AppError> {
        let tracker_str = self.sync_trackers().await;
        let mut opts = serde_json::Map::new();
        opts.insert("file-allocation".into(), json!("trunc"));
        opts.insert("bt-save-metadata".into(), json!("false"));
        opts.insert("rpc-save-upload-metadata".into(), json!("false"));
        opts.insert("seed-time".into(), json!("0"));
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });
        if let Some(d) = dir {
            opts.insert("dir".into(), json!(d));
        }
        let parsed_torrent = base64::engine::general_purpose::STANDARD
            .decode(torrent_b64.trim())
            .ok()
            .and_then(|bytes| {
                crate::torrent::parse_torrent_metadata(&bytes, "upload.torrent")
                    .ok()
                    .map(|p| {
                        let ih = (p.info_hash.len() >= 32).then(|| p.info_hash.clone());
                        (p, ih)
                    })
            });
        if let Some((_, Some(ref ih))) = parsed_torrent
            && self.has_existing_info_hash(ih).await
        {
            return Err(AppError::BadRequest("该种子任务已存在于 aria2 下载列表中".into()));
        }
        if let Some(sub) = conflict_subdir.map(str::trim).filter(|s| !s.is_empty())
            && let Some((ref parsed, _)) = parsed_torrent
        {
            let rel_files: Vec<(usize, String)> = parsed
                .files
                .iter()
                .enumerate()
                .map(|(i, f)| (i + 1, f.name.clone()))
                .collect();
            let index_outs = Self::build_index_outs(&rel_files, Some(sub), true, &[]);
            if !index_outs.is_empty() {
                opts.insert("index-out".into(), json!(index_outs));
            }
        }
        if let Some(ref tr) = tracker_str {
            opts.insert("bt-tracker".into(), json!(tr));
        }
        let pending_opts = opts.clone();
        let res = self.rpc("aria2.addTorrent", vec![json!(torrent_b64), json!([]), Value::Object(opts)])
            .await?;
        let created_gid = res.as_str().unwrap_or("");
        if !created_gid.is_empty() {
            self.record_created(created_gid);
        }
        if let Some((_, Some(ref ih))) = parsed_torrent {
            self.cache_torrent_b64(Some(ih), torrent_b64);
            self.record_pending_torrent(created_gid, Some(ih), torrent_b64, &pending_opts);
        } else {
            self.record_pending_torrent(created_gid, None, torrent_b64, &pending_opts);
        }
        self.save_session().await;
        Ok(())
    }

    pub async fn inspect_torrent_base64(
        &self,
        torrent_b64: &str,
        filename: &str,
        save_path: Option<&str>,
    ) -> Result<(String, String, Vec<crate::model::InspectFile>), AppError> {
        let parsed_ih = base64::engine::general_purpose::STANDARD
            .decode(torrent_b64.trim())
            .ok()
            .and_then(|bytes| crate::torrent::extract_torrent_info(&bytes, filename).map(|(h, _)| h));
        if let Some(ref ih) = parsed_ih
            && self.has_existing_info_hash(ih).await
        {
            return Err(AppError::BadRequest("该种子任务已存在于 aria2 下载列表中".into()));
        }
        let tracker_str = self.sync_trackers().await;
        let mut opts = serde_json::Map::new();
        opts.insert("pause".into(), json!("true"));
        opts.insert("bt-save-metadata".into(), json!("false"));
        opts.insert("rpc-save-upload-metadata".into(), json!("false"));
        if let Some(ref tr) = tracker_str {
            opts.insert("bt-tracker".into(), json!(tr));
        }
        let dir = crate::common::resolve_optional_dir(save_path, &self.cfg.save_path);
        let stage_dir = dir.as_deref().and_then(|d| crate::hub::make_meta_stage_dir(d, "a2"));
        let mut guard = Aria2InspectGuard {
            engine: self.clone(),
            meta_gid: None,
            torrent_gid: None,
            stage_dir: stage_dir.clone(),
            armed: true,
        };
        if let Some(ref sd) = stage_dir {
            opts.insert("dir".into(), json!(sd.to_string_lossy()));
        } else if let Some(ref d) = dir {
            opts.insert("dir".into(), json!(d));
        }
        let gid = self
            .rpc("aria2.addTorrent", vec![json!(torrent_b64), json!([]), Value::Object(opts)])
            .await?
            .as_str()
            .unwrap_or("")
            .to_string();
        if gid.is_empty() {
            return Err(AppError::BadRequest("aria2 无法解析该种子文件".into()));
        }
        guard.torrent_gid = Some(gid.clone());
        self.record_created(&gid);
        let st = self.rpc("aria2.tellStatus", vec![json!(&gid)]).await.unwrap_or(Value::Null);
        let ih = parsed_ih.or_else(|| st["infoHash"].as_str().filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase()));
        if let Ok(mut map) = self.inspected_torrents.lock() {
            if map.len() > 512 {
                let keys: Vec<String> = map.keys().take(map.len() / 2).cloned().collect();
                for k in keys {
                    map.remove(&k);
                }
            }
            map.insert(gid.clone(), (torrent_b64.to_string(), stage_dir.clone(), ih));
        }
        let dir_prefix = st["dir"].as_str().unwrap_or("").trim_end_matches('/');
        let fallback_title = filename.trim_end_matches(".torrent");
        let title = st["bittorrent"]["info"]["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(if fallback_title.is_empty() { &gid } else { fallback_title })
            .to_string();
        if let Ok(Value::Array(arr)) = self.rpc("aria2.getFiles", vec![json!(&gid)]).await {
            let files = arr
                .iter()
                .map(|v| {
                    let raw_path = v["path"].as_str().unwrap_or("file");
                    let rel_name = if !dir_prefix.is_empty() {
                        raw_path.strip_prefix(dir_prefix).map(|s| s.trim_start_matches('/')).unwrap_or(raw_path)
                    } else {
                        raw_path
                    };
                    crate::model::InspectFile::new(
                        v["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1),
                        rel_name.into(),
                        v["length"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                    )
                })
                .collect();
            guard.armed = false;
            return Ok((gid, title, files));
        }
        Err(AppError::BadRequest("未能读取 aria2 种子文件列表".into()))
    }

    pub(crate) async fn action(&self, gid: &str, act: &str) -> Result<(), AppError> {
        self.action_with_opts(gid, act, false).await
    }

    pub async fn action_with_opts(&self, gid: &str, act: &str, delete_files: bool) -> Result<(), AppError> {
        match act {
            "pause" => { if self.rpc("aria2.forcePause", vec![json!(gid)]).await.is_err() { let _ = self.rpc("aria2.pause", vec![json!(gid)]).await; } }
            "resume" => { self.rpc("aria2.unpause", vec![json!(gid)]).await?; }
            "retry" => {
                let st = self.rpc("aria2.tellStatus", vec![json!(gid)]).await?;
                let spec = Self::extract_retry_spec(&st)
                    .ok_or_else(|| AppError::BadRequest("该任务缺少可重试的原始下载链接".into()))?;
                let is_bt = spec.info_hash.is_some() || spec.uris.iter().any(|u| crate::common::is_bt_uri(u));
                let tracker_str = if is_bt { self.sync_trackers().await } else { None };
                let mut opts = serde_json::Map::new();
                opts.insert("file-allocation".into(), json!("trunc"));
                if let Some(ref d) = spec.dir {
                    opts.insert("dir".into(), json!(d));
                }
                if is_bt {
                    opts.insert("bt-save-metadata".into(), json!("false"));
                    opts.insert("rpc-save-upload-metadata".into(), json!("false"));
                    opts.insert("seed-time".into(), json!("0"));
                    if let Some(prev_opts) = find_pending_opts_in(&Self::pending_path(), gid, spec.info_hash.as_deref()) {
                        for k in ["select-file", "index-out"] {
                            if let Some(v) = prev_opts.get(k) {
                                opts.insert(k.into(), v.clone());
                            }
                        }
                    }
                    if let Some(ref tr) = tracker_str {
                        opts.insert("bt-tracker".into(), json!(tr));
                    }
                } else {
                    Self::apply_http_safe_opts(&mut opts);
                    if let Some(ref out_name) = spec.http_out {
                        opts.insert("out".into(), json!(out_name));
                    }
                }
                let _ = self.rpc("aria2.forceRemove", vec![json!(gid)]).await;
                let _ = self.rpc("aria2.removeDownloadResult", vec![json!(gid)]).await;
                let saved_tb64 = self.resolve_torrent_b64(spec.info_hash.as_deref(), spec.dir.as_deref());
                let pending_opts = opts.clone();
                let res = if let Some(ref tb64) = saved_tb64 {
                    self.rpc("aria2.addTorrent", vec![json!(tb64), json!([]), Value::Object(opts)]).await?
                } else {
                    self.rpc("aria2.addUri", vec![json!(spec.uris), Value::Object(opts)]).await?
                };
                if let Some(new_gid) = res.as_str() {
                    self.record_created(new_gid);
                    if let Some(ref tb64) = saved_tb64 {
                        let old_gids = vec![gid.to_string()];
                        let old_hashes: Vec<String> = spec.info_hash.iter().cloned().collect();
                        remove_pending_in(&Self::pending_path(), &old_gids, &old_hashes);
                        self.record_pending_torrent(new_gid, spec.info_hash.as_deref(), tb64, &pending_opts);
                    }
                }
            }
            "delete" => {
                let mut targets: Vec<std::path::PathBuf> = Vec::new();
                let mut roots: Vec<std::path::PathBuf> = Vec::new();
                let mut all_gids: Vec<String> = vec![gid.to_string()];
                if !self.cfg.save_path.trim().is_empty() {
                    roots.push(std::path::PathBuf::from(self.cfg.save_path.trim()));
                }
                if let Some((_, Some(sd), _)) = self.inspected_torrents.lock().ok().and_then(|mut m| m.remove(gid)) {
                    if let Some(meta_p) = sd.parent()
                        && let Some(base_p) = meta_p.parent()
                    {
                        roots.push(base_p.to_path_buf());
                    }
                    targets.push(sd);
                }
                let mut live_found = false;
                let mut rm_hashes: Vec<String> = Vec::new();
                if let Ok(st) = self.rpc("aria2.tellStatus", vec![json!(gid)]).await {
                    live_found = true;
                    if let Some(ih) = st["infoHash"].as_str().filter(|s| !s.is_empty()) {
                        rm_hashes.push(ih.to_ascii_lowercase());
                    }
                    self.evict_cached_torrent(st["infoHash"].as_str());
                    if let Some(arr) = st["followedBy"].as_array() {
                        for v in arr {
                            if let Some(fg) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                                && !all_gids.iter().any(|x| x == fg)
                            {
                                all_gids.push(fg.to_string());
                            }
                        }
                    }
                    if delete_files {
                        Self::collect_delete_targets(&st, &mut targets, &mut roots, &mut all_gids);
                    }
                }
                // 记录 60s 删除墓碑后再执行 forceRemove + removeDownloadResult（含 followedBy 子任务），杜绝并发 list() 复活已删任务
                mark_aria2_deleted_gids(&all_gids);
                let calls = self.make_delete_calls(&all_gids);
                let is_not_found_res = |r: &Result<Value, AppError>| {
                    r.as_ref()
                        .is_err_and(|e| e.to_string().to_ascii_lowercase().contains("not found"))
                };
                let mut daemon_failed = false;
                if let Some(res_arr) = self.multicall(calls).await {
                    daemon_failed = !Self::multicall_delete_ok(&res_arr, all_gids.len());
                } else {
                    let fr = self.rpc("aria2.forceRemove", vec![json!(gid)]).await;
                    let rr = self.rpc("aria2.removeDownloadResult", vec![json!(gid)]).await;
                    if fr.is_err()
                        && rr.is_err()
                        && !(is_not_found_res(&fr) && is_not_found_res(&rr))
                    {
                        daemon_failed = true;
                    }
                }
                if live_found && daemon_failed {
                    unmark_aria2_deleted_gids(&all_gids);
                    return Err(AppError::BadRequest("aria2 删除任务失败".into()));
                }
                let removed_hist = remove_history_from(&Self::history_path(), &all_gids);
                if let Ok(mut fm) = self.file_seen_complete_map.lock() {
                    fm.retain(|(g, _), _| !all_gids.iter().any(|x| x == g));
                }
                for rec in &removed_hist {
                    if let Some(ref ih) = rec.task.info_hash
                        && !ih.trim().is_empty()
                    {
                        rm_hashes.push(ih.trim().to_ascii_lowercase());
                    }
                    if delete_files && !live_found {
                        collect_persisted_delete_targets(rec, &mut targets, &mut roots);
                    }
                }
                remove_pending_in(&Self::pending_path(), &all_gids, &rm_hashes);
                self.save_session().await;
                if !targets.is_empty() {
                    crate::hub::spawn_zero_residue_cleanup(targets, roots);
                }
            }
            _ => return Err(AppError::BadRequest("未知操作".into())),
        }
        Ok(())
    }

    fn collect_delete_targets(
        st: &Value,
        targets: &mut Vec<std::path::PathBuf>,
        roots: &mut Vec<std::path::PathBuf>,
        extra_gids: &mut Vec<String>,
    ) {
        if let Some(arr) = st["followedBy"].as_array() {
            for v in arr {
                if let Some(fg) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                    && !extra_gids.iter().any(|x| x == fg)
                {
                    extra_gids.push(fg.to_string());
                }
            }
        }
        let dir_str = st["dir"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let dir_path = dir_str.map(std::path::PathBuf::from);
        if let Some(ref dp) = dir_path {
            if let Some(parent) = dp.parent()
                && parent.file_name().and_then(|n| n.to_str()) == Some(".korafs-meta")
            {
                if let Some(base) = parent.parent() {
                    roots.push(base.to_path_buf());
                }
                targets.push(dp.clone());
            } else {
                roots.push(dp.clone());
            }
        }
        if let Some(files) = st["files"].as_array() {
            for f in files {
                if let Some(p_str) = f["path"].as_str().map(str::trim)
                    && !p_str.is_empty()
                    && !p_str.starts_with('[')
                {
                    targets.push(std::path::PathBuf::from(p_str));
                }
            }
        }
        // 仅清理真实 files[*].path 与 infoHash 元数据控制文件，禁止按原始未改名 bittorrent.info.name 拼路径误删其他任务
        if let Some(ref dp) = dir_path
            && let Some(ih) = st["infoHash"].as_str().map(str::trim).filter(|s| !s.is_empty())
        {
            targets.push(dp.join(format!("{ih}.torrent")));
            targets.push(dp.join(format!("{ih}.aria2")));
            for tp in Self::find_matching_torrent_files(dp, ih) {
                if !targets.iter().any(|t| t == &tp) {
                    targets.push(tp);
                }
            }
        }
    }

    fn extract_retry_spec(st: &Value) -> Option<RetrySpec> {
        let dir = st["dir"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let info_hash = st["infoHash"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let mut uris = Vec::new();
        let mut http_out: Option<String> = None;
        if let Some(files) = st["files"].as_array() {
            if info_hash.is_none()
                && files.len() == 1
                && let Some(raw_p) = files[0]["path"].as_str().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with('['))
                && let Some(fname) = std::path::Path::new(raw_p).file_name().and_then(|n| n.to_str())
                && !fname.is_empty()
            {
                http_out = Some(fname.to_string());
            }
            for f in files {
                if let Some(arr) = f["uris"].as_array() {
                    for u in arr {
                        if let Some(uri) = u["uri"].as_str().map(str::trim).filter(|s| !s.is_empty())
                            && !uris.iter().any(|x| x == uri)
                        {
                            uris.push(uri.to_string());
                        }
                    }
                }
            }
        }
        if uris.is_empty()
            && let Some(ref ih) = info_hash
        {
            uris.push(format!("magnet:?xt=urn:btih:{ih}"));
        }
        if uris.is_empty() {
            None
        } else {
            Some(RetrySpec {
                uris,
                dir,
                info_hash,
                http_out,
            })
        }
    }

    async fn multicall(&self, calls: Vec<Value>) -> Option<Vec<Value>> {
        if calls.is_empty() {
            return Some(Vec::new());
        }
        let body = json!({
            "jsonrpc": "2.0",
            "id": "korafs-batch-ctrl",
            "method": "system.multicall",
            "params": [calls],
        });
        let resp = self.client.post(&self.cfg.rpc_url).json(&body).send().await.ok()?;
        let val = resp.json::<Value>().await.ok()?;
        val["result"].as_array().cloned()
    }

    fn resolve_torrent_b64(&self, info_hash: Option<&str>, dir: Option<&str>) -> Option<String> {
        let ih = info_hash?;
        self.get_cached_torrent_b64(ih).or_else(|| {
            dir.and_then(|d| {
                Self::find_matching_torrent_files(std::path::Path::new(d), ih)
                    .into_iter()
                    .next()
                    .and_then(|p| std::fs::read(p).ok())
                    .filter(|b| !b.is_empty())
                    .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
            })
        })
    }

    fn make_call(&self, method: &str, gid: &str) -> Value {
        let mut params = vec![json!(gid)];
        if !self.cfg.secret.is_empty() {
            params.insert(0, json!(format!("token:{}", self.cfg.secret)));
        }
        json!({ "methodName": method, "params": params })
    }

    fn make_delete_calls(&self, all_gids: &[String]) -> Vec<Value> {
        let mut calls = Vec::with_capacity(all_gids.len() * 2);
        for g in all_gids {
            calls.push(self.make_call("aria2.forceRemove", g));
        }
        for g in all_gids {
            calls.push(self.make_call("aria2.removeDownloadResult", g));
        }
        calls
    }

    fn multicall_delete_ok(res_arr: &[Value], n: usize) -> bool {
        if res_arr.len() != n * 2 {
            return false;
        }
        let is_not_found = |v: &Value| {
            v["message"]
                .as_str()
                .is_some_and(|m| m.to_ascii_lowercase().contains("not found"))
        };
        (0..n).all(|i| {
            let fr = &res_arr[i];
            let rr = &res_arr[n + i];
            fr.is_array() || rr.is_array() || (is_not_found(fr) && is_not_found(rr))
        })
    }

    /// 批量控制/删除数千条 aria2 任务（使用 system.multicall，毫秒级完成）
    pub async fn batch_action(&self, gids: &[String], act: &str, delete_files: bool) -> (usize, usize) {
        let mut succeeded = 0usize;
        let mut failed = 0usize;
        for chunk in gids.chunks(100) {
            match act {
                "pause" => {
                    let calls = chunk.iter().map(|g| self.make_call("aria2.forcePause", g)).collect();
                    if let Some(res) = self.multicall(calls).await {
                        for item in res {
                            if item.is_array() { succeeded += 1; } else { failed += 1; }
                        }
                    } else {
                        failed += chunk.len();
                    }
                }
                "resume" => {
                    let calls = chunk.iter().map(|g| self.make_call("aria2.unpause", g)).collect();
                    if let Some(res) = self.multicall(calls).await {
                        for item in res {
                            if item.is_array() { succeeded += 1; } else { failed += 1; }
                        }
                    } else {
                        failed += chunk.len();
                    }
                }
                "retry" => {
                    let status_calls = chunk.iter().map(|g| self.make_call("aria2.tellStatus", g)).collect();
                    let Some(status_results) = self.multicall(status_calls).await else {
                        failed += chunk.len();
                        continue;
                    };
                    let mut specs: Vec<(String, RetrySpec)> = Vec::new();
                    for (gid, res) in chunk.iter().zip(status_results) {
                        if let Some(st) = res.as_array().and_then(|a| a.first())
                            && let Some(spec) = Self::extract_retry_spec(st)
                        {
                            specs.push((gid.clone(), spec));
                        } else {
                            failed += 1;
                        }
                    }
                    if specs.is_empty() {
                        continue;
                    }
                    let has_bt = specs.iter().any(|(_, spec)| spec.info_hash.is_some() || spec.uris.iter().any(|u| crate::common::is_bt_uri(u)));
                    let tracker_str = if has_bt { self.sync_trackers().await } else { None };
                    let old_gids_to_rm: Vec<String> = specs.iter().map(|(g, _)| g.clone()).collect();
                    let pre_rm_calls = self.make_delete_calls(&old_gids_to_rm);
                    let _ = self.multicall(pre_rm_calls).await;
                    let mut pending_meta: Vec<(Option<String>, serde_json::Map<String, Value>)> = Vec::with_capacity(specs.len());
                    let add_calls: Vec<Value> = specs
                        .iter()
                        .map(|(old_gid, spec)| {
                            let is_bt = spec.info_hash.is_some() || spec.uris.iter().any(|u| crate::common::is_bt_uri(u));
                            let mut opts = serde_json::Map::new();
                            opts.insert("file-allocation".into(), json!("trunc"));
                            if let Some(ref d) = spec.dir {
                                opts.insert("dir".into(), json!(d));
                            }
                            if is_bt {
                                opts.insert("bt-save-metadata".into(), json!("false"));
                                opts.insert("rpc-save-upload-metadata".into(), json!("false"));
                                opts.insert("seed-time".into(), json!("0"));
                                if let Some(prev_opts) = find_pending_opts_in(&Self::pending_path(), old_gid, spec.info_hash.as_deref()) {
                                    for k in ["select-file", "index-out"] {
                                        if let Some(v) = prev_opts.get(k) {
                                            opts.insert(k.into(), v.clone());
                                        }
                                    }
                                }
                                if let Some(ref tr) = tracker_str {
                                    opts.insert("bt-tracker".into(), json!(tr));
                                }
                                if let Some(tb64) = self.resolve_torrent_b64(spec.info_hash.as_deref(), spec.dir.as_deref()) {
                                    pending_meta.push((Some(tb64.clone()), opts.clone()));
                                    let mut params = vec![json!(tb64), json!([]), Value::Object(opts)];
                                    if !self.cfg.secret.is_empty() {
                                        params.insert(0, json!(format!("token:{}", self.cfg.secret)));
                                    }
                                    return json!({ "methodName": "aria2.addTorrent", "params": params });
                                }
                            } else {
                                Self::apply_http_safe_opts(&mut opts);
                                if let Some(ref out_name) = spec.http_out {
                                    opts.insert("out".into(), json!(out_name));
                                }
                            }
                            pending_meta.push((None, opts.clone()));
                            let mut params = vec![json!(spec.uris), Value::Object(opts)];
                            if !self.cfg.secret.is_empty() {
                                params.insert(0, json!(format!("token:{}", self.cfg.secret)));
                            }
                            json!({ "methodName": "aria2.addUri", "params": params })
                        })
                        .collect();
                    if let Some(add_res) = self.multicall(add_calls).await {
                        let mut any_ok = false;
                        for (((old_gid, spec), (saved_tb64, pending_opts)), item) in specs.iter().zip(pending_meta).zip(add_res) {
                            if let Some(arr) = item.as_array() {
                                any_ok = true;
                                if let Some(new_gid) = arr.first().and_then(|v| v.as_str()) {
                                    self.record_created(new_gid);
                                    if let Some(ref tb64) = saved_tb64 {
                                        let old_hashes: Vec<String> = spec.info_hash.iter().cloned().collect();
                                        remove_pending_in(&Self::pending_path(), std::slice::from_ref(old_gid), &old_hashes);
                                        self.record_pending_torrent(new_gid, spec.info_hash.as_deref(), tb64, &pending_opts);
                                    }
                                }
                                succeeded += 1;
                            } else {
                                failed += 1;
                            }
                        }
                        if any_ok {
                            self.save_session().await;
                        }
                    } else {
                        failed += specs.len();
                    }
                }
                "delete" => {
                    let mut targets: Vec<std::path::PathBuf> = Vec::new();
                    let mut roots: Vec<std::path::PathBuf> = Vec::new();
                    let mut all_gids: Vec<String> = chunk.to_vec();
                    if !self.cfg.save_path.trim().is_empty() {
                        roots.push(std::path::PathBuf::from(self.cfg.save_path.trim()));
                    }
                    if let Ok(mut map) = self.inspected_torrents.lock() {
                        for g in chunk {
                            if let Some((_, Some(sd), _)) = map.remove(g) {
                                if let Some(meta_p) = sd.parent()
                                    && let Some(base_p) = meta_p.parent()
                                {
                                    roots.push(base_p.to_path_buf());
                                }
                                targets.push(sd);
                            }
                        }
                    }
                    let mut live_found_gids = std::collections::HashSet::new();
                    let mut rm_hashes: Vec<String> = Vec::new();
                    let status_calls = chunk.iter().map(|g| self.make_call("aria2.tellStatus", g)).collect();
                    if let Some(results) = self.multicall(status_calls).await {
                        for (g, res) in chunk.iter().zip(results) {
                            if let Some(st) = res.as_array().and_then(|a| a.first()) {
                                live_found_gids.insert(g.clone());
                                if let Some(ih) = st["infoHash"].as_str().filter(|s| !s.is_empty()) {
                                    rm_hashes.push(ih.to_ascii_lowercase());
                                }
                                self.evict_cached_torrent(st["infoHash"].as_str());
                                if delete_files {
                                    Self::collect_delete_targets(st, &mut targets, &mut roots, &mut all_gids);
                                } else if let Some(arr) = st["followedBy"].as_array() {
                                    for v in arr {
                                        if let Some(fg) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                                            && !all_gids.iter().any(|x| x == fg)
                                        {
                                            all_gids.push(fg.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // 记录 60s 删除墓碑后再批量 forceRemove + removeDownloadResult，杜绝并发 list() 复活已删任务
                    mark_aria2_deleted_gids(&all_gids);
                    let calls = self.make_delete_calls(&all_gids);
                    if let Some(res_arr) = self.multicall(calls).await {
                        if !Self::multicall_delete_ok(&res_arr, all_gids.len()) && !live_found_gids.is_empty() {
                            unmark_aria2_deleted_gids(&all_gids);
                            failed += chunk.len();
                            continue;
                        }
                        succeeded += chunk.len();
                    } else {
                        if !live_found_gids.is_empty() {
                            unmark_aria2_deleted_gids(&all_gids);
                        }
                        failed += chunk.len();
                        continue;
                    }
                    let removed_hist = remove_history_from(&Self::history_path(), &all_gids);
                    if let Ok(mut fm) = self.file_seen_complete_map.lock() {
                        fm.retain(|(g, _), _| !all_gids.iter().any(|x| x == g));
                    }
                    for rec in &removed_hist {
                        if let Some(ref ih) = rec.task.info_hash
                            && !ih.trim().is_empty()
                        {
                            rm_hashes.push(ih.trim().to_ascii_lowercase());
                        }
                        if delete_files && !live_found_gids.contains(&rec.task.id) {
                            collect_persisted_delete_targets(rec, &mut targets, &mut roots);
                        }
                    }
                    remove_pending_in(&Self::pending_path(), &all_gids, &rm_hashes);
                    self.save_session().await;
                    if !targets.is_empty() {
                        crate::hub::spawn_zero_residue_cleanup(targets, roots);
                    }
                }
                _ => {
                    failed += chunk.len();
                }
            }
        }
        (succeeded, failed)
    }

    pub async fn inspect_magnet(&self, magnet: &str, save_path: Option<&str>) -> Result<(String, String, Vec<crate::model::InspectFile>), AppError> {
        if let Some(ih) = crate::hub::extract_infohash(magnet)
            && self.has_existing_info_hash(&ih).await
        {
            return Err(AppError::BadRequest("该种子任务已存在于 aria2 下载列表中".into()));
        }
        let tracker_str = self.sync_trackers().await;
        let mut init_opts = serde_json::Map::new();
        init_opts.insert("pause-metadata".into(), json!("true"));
        init_opts.insert("bt-save-metadata".into(), json!("true"));
        init_opts.insert("rpc-save-upload-metadata".into(), json!("false"));
        if let Some(ref tr) = tracker_str {
            init_opts.insert("bt-tracker".into(), json!(tr));
        }
        let dir = crate::common::resolve_optional_dir(save_path, &self.cfg.save_path);
        let stage_dir = dir.as_deref().and_then(|d| crate::hub::make_meta_stage_dir(d, "a2"));
        if let Some(ref sd) = stage_dir {
            init_opts.insert("dir".into(), json!(sd.to_string_lossy()));
        } else if let Some(ref d) = dir {
            init_opts.insert("dir".into(), json!(d));
        }
        let mut guard = Aria2InspectGuard {
            engine: self.clone(),
            meta_gid: None,
            torrent_gid: None,
            stage_dir: stage_dir.clone(),
            armed: true,
        };
        let meta_gid = self.rpc("aria2.addUri", vec![json!([magnet]), Value::Object(init_opts)]).await?
            .as_str().unwrap_or("").to_string();
        if meta_gid.is_empty() {
            return Err(AppError::BadRequest("aria2 添加磁力失败".into()));
        }
        guard.meta_gid = Some(meta_gid.clone());
        self.record_created(&meta_gid);
        for _ in 0..60 {
            if let Ok(st) = self.rpc("aria2.tellStatus", vec![json!(&meta_gid)]).await {
                if let Some(torrent_gid) = st["followedBy"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
                    let gid2 = torrent_gid.to_string();
                    guard.torrent_gid = Some(gid2.clone());
                    self.record_created(&gid2);
                    let _ = self.rpc("aria2.removeDownloadResult", vec![json!(&meta_gid)]).await;
                    let st2 = self.rpc("aria2.tellStatus", vec![json!(&gid2)]).await.unwrap_or(Value::Null);
                    let dir_prefix = st2["dir"].as_str().unwrap_or("").trim_end_matches('/');
                    let info_hash = st2["infoHash"].as_str();
                    let mut saved_b64 = None;
                    for _ in 0..20 {
                        if let Some(ref sd) = stage_dir
                            && let Some(tb64) = Self::read_saved_torrent_b64(sd, info_hash)
                        {
                            saved_b64 = Some(tb64);
                            break;
                        }
                        if !dir_prefix.is_empty()
                            && let Some(tb64) = Self::read_saved_torrent_b64(std::path::Path::new(dir_prefix), info_hash)
                        {
                            saved_b64 = Some(tb64);
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                    let Some(tb64) = saved_b64 else {
                        return Err(AppError::BadRequest("未能读取磁力种子元数据，请重试".into()));
                    };
                    if let Ok(mut map) = self.inspected_torrents.lock() {
                        if map.len() > 512 {
                            let keys: Vec<String> = map.keys().take(map.len() / 2).cloned().collect();
                            for k in keys {
                                map.remove(&k);
                            }
                        }
                        map.insert(
                            gid2.clone(),
                            (tb64, stage_dir.clone(), info_hash.map(|s| s.to_ascii_lowercase())),
                        );
                    }
                    let title = st2["bittorrent"]["info"]["name"].as_str().unwrap_or(&gid2).to_string();
                    if let Ok(Value::Array(arr)) = self.rpc("aria2.getFiles", vec![json!(&gid2)]).await {
                        let files = arr.iter().map(|v| {
                            let raw_path = v["path"].as_str().unwrap_or("file");
                            let rel_name = if !dir_prefix.is_empty() {
                                raw_path.strip_prefix(dir_prefix).map(|s| s.trim_start_matches('/')).unwrap_or(raw_path)
                            } else {
                                raw_path
                            };
                            crate::model::InspectFile::new(
                                v["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1),
                                rel_name.into(),
                                v["length"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                            )
                        }).collect();
                        guard.armed = false;
                        return Ok((gid2, title, files));
                    }
                }
                if st["status"].as_str() == Some("error") {
                    return Err(AppError::BadRequest("磁力元数据解析失败".into()));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Err(AppError::BadRequest("解析元数据超时".into()))
    }

    pub async fn list_files(&self, gid: &str) -> Result<Vec<crate::model::TaskFileEntry>, AppError> {
        let st = match self
            .rpc(
                "aria2.tellStatus",
                vec![json!(gid), json!(["downloadSpeed", "files", "numSeeders", "seeder", "status"])],
            )
            .await
        {
            Ok(v) => v,
            Err(err) => {
                if let Some(rec) = find_history_task_in(&Self::history_path(), gid) {
                    let raw: Vec<crate::model::InspectFile> = if !rec.files.is_empty() {
                        rec.files
                            .iter()
                            .map(|f| crate::model::InspectFile::new(f.index, f.path.clone(), f.size))
                            .collect()
                    } else if !rec.task.save_path.trim().is_empty() && !rec.task.name.trim().is_empty() {
                        vec![crate::model::InspectFile::new(
                            1,
                            PathBuf::from(rec.task.save_path.trim())
                                .join(rec.task.name.trim())
                                .to_string_lossy()
                                .to_string(),
                            rec.task.total_size,
                        )]
                    } else {
                        Vec::new()
                    };
                    let classified = crate::filter::classify_and_filter(raw);
                    return Ok(classified
                        .into_iter()
                        .map(|f| {
                            let disk_path = (!f.name.is_empty()).then(|| PathBuf::from(&f.name));
                            let display_name = std::path::Path::new(&f.name)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or(&f.name)
                                .to_string();
                            let seen_complete = disk_path
                                .as_deref()
                                .map(crate::common::file_mtime_ms)
                                .filter(|&ms| ms > 0)
                                .map(|ms| ms as i64)
                                .or(rec.task.seen_complete);
                            crate::model::TaskFileEntry {
                                index: f.index,
                                name: display_name,
                                size: f.size,
                                progress: 100.0,
                                dl_speed: 0,
                                category: f.category,
                                is_ad: f.is_ad,
                                seen_complete,
                                local_mount: None,
                                local_path: None,
                                disk_path,
                            }
                        })
                        .collect());
                }
                return Err(err);
            }
        };
        let task_speed = st["downloadSpeed"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let num_seeders = st["numSeeders"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let is_seeder = st["seeder"].as_str().is_some_and(|v| v.eq_ignore_ascii_case("true"))
            || st["seeder"].as_bool().unwrap_or(false);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let task_seen = self.seen_complete_map.lock().ok().and_then(|m| m.get(gid).copied());
        let items = st["files"].as_array().cloned().unwrap_or_default();
        let raw: Vec<crate::model::InspectFile> = items
            .iter()
            .map(|v| {
                crate::model::InspectFile::new(
                    v["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1),
                    v["path"].as_str().unwrap_or("file").into(),
                    v["length"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                )
            })
            .collect();
        let classified = crate::filter::classify_and_filter(raw);
        let mut rem_weights: Vec<u64> = Vec::with_capacity(classified.len());
        let mut total_rem: u128 = 0;
        for (i, f) in classified.iter().enumerate() {
            let selected = items
                .get(i)
                .and_then(|v| v["selected"].as_str())
                .map(|s| s != "false")
                .unwrap_or(true);
            let comp = items
                .get(i)
                .and_then(|v| v["completedLength"].as_str())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let rem = if selected && f.size > comp {
                f.size - comp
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
                let comp = items
                    .get(i)
                    .and_then(|v| v["completedLength"].as_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let prog = if f.size > 0 {
                    (comp as f64 / f.size as f64) * 100.0
                } else {
                    0.0
                };
                let dl_speed = crate::common::allocate_file_dl_speed(task_speed, total_rem, rem_weights[i] as u128);
                let disk_path = if !f.name.is_empty() {
                    Some(std::path::PathBuf::from(&f.name))
                } else {
                    None
                };
                let display_name = std::path::Path::new(&f.name)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&f.name)
                    .to_string();
                let file_done = f.size > 0 && comp >= f.size;
                let seen_complete = if num_seeders > 0 || is_seeder {
                    if let Ok(mut fm) = self.file_seen_complete_map.lock() {
                        if fm.len() >= 4096 && !fm.contains_key(&(gid.to_string(), f.index)) {
                            let excess = fm.len() / 2;
                            let mut keys: Vec<((String, usize), i64)> = fm.iter().map(|(k, &v)| (k.clone(), v)).collect();
                            keys.sort_by_key(|(_, v)| *v);
                            for (k, _) in keys.into_iter().take(excess) {
                                fm.remove(&k);
                            }
                        }
                        fm.insert((gid.to_string(), f.index), now_ms);
                    }
                    Some(now_ms)
                } else if file_done {
                    let cached = self.file_seen_complete_map.lock().ok().and_then(|fm| fm.get(&(gid.to_string(), f.index)).copied());
                    if cached.is_some() {
                        cached
                    } else {
                        let mtime = disk_path
                            .as_deref()
                            .map(crate::common::file_mtime_ms)
                            .filter(|&ms| ms > 0)
                            .map(|ms| ms as i64)
                            .or(task_seen)
                            .unwrap_or(now_ms);
                        if let Ok(mut fm) = self.file_seen_complete_map.lock() {
                            if fm.len() >= 4096 && !fm.contains_key(&(gid.to_string(), f.index)) {
                                let excess = fm.len() / 2;
                                let mut keys: Vec<((String, usize), i64)> = fm.iter().map(|(k, &v)| (k.clone(), v)).collect();
                                keys.sort_by_key(|(_, v)| *v);
                                for (k, _) in keys.into_iter().take(excess) {
                                    fm.remove(&k);
                                }
                            }
                            fm.insert((gid.to_string(), f.index), mtime);
                        }
                        Some(mtime)
                    }
                } else {
                    self.file_seen_complete_map
                        .lock()
                        .ok()
                        .and_then(|fm| fm.get(&(gid.to_string(), f.index)).copied())
                        .or(task_seen)
                };
                crate::model::TaskFileEntry {
                    index: f.index,
                    name: display_name,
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

    pub async fn commit_selected(
        &self,
        gid: &str,
        selected: &[usize],
        save_path: Option<&str>,
        target_title: Option<&str>,
        conflict_isolate: bool,
        renames: &[crate::hub::FileRenameItem],
    ) -> Result<(), AppError> {
        let sel = selected.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });

        let st = self.rpc("aria2.tellStatus", vec![json!(gid)]).await.unwrap_or(Value::Null);
        let dir_prefix = st["dir"].as_str().unwrap_or("").trim_end_matches('/');
        let mut rel_files: Vec<(usize, String)> = Vec::new();
        if let Ok(Value::Array(arr)) = self.rpc("aria2.getFiles", vec![json!(gid)]).await {
            for v in arr {
                let idx = v["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1);
                let raw_path = v["path"].as_str().unwrap_or("");
                let rel = if !dir_prefix.is_empty() {
                    raw_path.strip_prefix(dir_prefix).map(|s| s.trim_start_matches('/')).unwrap_or(raw_path)
                } else {
                    raw_path
                };
                if !rel.is_empty() {
                    rel_files.push((idx, rel.to_string()));
                }
            }
        }
        let index_outs = Self::build_index_outs(&rel_files, target_title, conflict_isolate, renames);

        let cached = self
            .inspected_torrents
            .lock()
            .ok()
            .and_then(|m| m.get(gid).cloned())
            .or_else(|| {
                if !dir_prefix.is_empty() {
                    let info_hash = st["infoHash"].as_str();
                    Self::read_saved_torrent_b64(std::path::Path::new(dir_prefix), info_hash)
                        .map(|b64| (b64, None, info_hash.map(|s| s.to_ascii_lowercase())))
                } else {
                    None
                }
            });
        if let Some((torrent_b64, stage_dir, cached_ih)) = cached {
            let eff_ih = st["infoHash"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase())
                .or(cached_ih);
            let tracker_str = self.sync_trackers().await;
            let mut opts = serde_json::Map::new();
            opts.insert("file-allocation".into(), json!("trunc"));
            if let Some(d) = dir {
                opts.insert("dir".into(), json!(d));
            }
            if !sel.is_empty() {
                opts.insert("select-file".into(), json!(sel));
            }
            if !index_outs.is_empty() {
                opts.insert("index-out".into(), json!(index_outs));
            }
            opts.insert("bt-save-metadata".into(), json!("false"));
            opts.insert("rpc-save-upload-metadata".into(), json!("false"));
            opts.insert("seed-time".into(), json!("0"));
            if let Some(ref tr) = tracker_str {
                opts.insert("bt-tracker".into(), json!(tr));
            }
            self.cache_torrent_b64(eff_ih.as_deref(), &torrent_b64);
            let _ = self.rpc("aria2.forceRemove", vec![json!(gid)]).await;
            let _ = self.rpc("aria2.removeDownloadResult", vec![json!(gid)]).await;
            let pending_opts = opts.clone();
            let res = self
                .rpc("aria2.addTorrent", vec![json!(torrent_b64), json!([]), Value::Object(opts)])
                .await;
            match res {
                Ok(val) => {
                    if let Ok(mut m) = self.inspected_torrents.lock() {
                        m.remove(gid);
                    }
                    if let Some(ref sd) = stage_dir {
                        crate::hub::cleanup_meta_stage_dir(sd);
                    }
                    if let Some(new_gid) = val.as_str() {
                        self.record_created(new_gid);
                        self.record_pending_torrent(new_gid, eff_ih.as_deref(), &torrent_b64, &pending_opts);
                    }
                    self.save_session().await;
                    return Ok(());
                }
                Err(e) => {
                    // 保留 inspected_torrents 与 stage_dir，便于用户重试或重启恢复
                    self.record_pending_torrent("", eff_ih.as_deref(), &torrent_b64, &pending_opts);
                    return Err(e);
                }
            }
        }

        Err(AppError::BadRequest("解析记录已过期，请重新解析".into()))
    }
}

pub(crate) fn translate_aria2_error(code: &str, raw_msg: &str) -> Option<String> {
    let trimmed_code = code.trim();
    let msg = raw_msg.trim();
    let hint = match trimmed_code {
        "" | "0" => return (!msg.is_empty()).then(|| msg.to_string()),
        "1" => "未知错误",
        "2" => "连接超时",
        "3" => "资源不存在 (404)",
        "4" => "未找到资源",
        "5" => "下载速度过慢已中止",
        "6" => "网络连接中断",
        "7" => "存在未完成的下载",
        "8" => "服务器不支持断点续传",
        "9" => "磁盘空间不足",
        "10" => "分片大小不一致",
        "11" => "相同任务正在下载",
        "12" => "相同 BT 任务已存在于下载列表中",
        "13" => "目标文件已存在",
        "14" => "文件重命名失败",
        "15" => "无法打开已有文件（请检查目录权限）",
        "16" => "无法创建或截断文件（请检查权限或只读磁盘）",
        "17" => "文件 I/O 错误",
        "18" => "无法创建下载目录",
        "19" => "域名解析失败",
        "20" => "Metalink 解析失败",
        "21" => "FTP 命令失败",
        "22" => "HTTP 响应异常",
        "23" => "重定向次数过多",
        "24" => "HTTP 认证失败",
        "25" => "Bencode 解析失败（种子已损坏）",
        "26" => "种子文件损坏或缺失必要信息",
        "27" => "磁力链接无效",
        "28" => "下载选项无效",
        "29" => "远端服务器暂时过载",
        "30" => "RPC 请求解析失败",
        "31" => "保留错误",
        "32" => "文件校验和不匹配",
        _ => return Some(if msg.is_empty() { format!("错误码 {trimmed_code}") } else { format!("{msg} (#{trimmed_code})") }),
    };
    if msg.is_empty() {
        Some(hint.to_string())
    } else {
        Some(format!("{hint}: {msg}"))
    }
}

pub(crate) fn map_aria2_status_and_error(
    v: &Value,
    total: u64,
    completed: u64,
    is_meta: bool,
    is_seeder: bool,
) -> (&'static str, f64, Option<String>) {
    let base_prog = if total > 0 {
        (completed as f64 / total as f64 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let has_verified_len = v.get("verifiedLength").and_then(|x| x.as_str()).is_some();
    let verified_len = v["verifiedLength"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let verify_pending = v["verifyIntegrityPending"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("true"))
        || v["verifyIntegrityPending"].as_bool().unwrap_or(false);
    let is_done_bytes = total > 0 && completed >= total && !is_meta;
    let status = match v["status"].as_str().unwrap_or("") {
        "active" if has_verified_len || verify_pending => "checking",
        "active" if is_meta => "metadata",
        "waiting" if has_verified_len || verify_pending => "checking",
        "waiting" if is_meta => "metadata",
        "active" if is_seeder => "seeding",
        "active" if is_done_bytes => "completed",
        "active" => "downloading",
        "waiting" if is_done_bytes => "completed",
        "waiting" => "queued",
        "paused" if has_verified_len || verify_pending => "checking",
        "paused" if is_done_bytes => "completed",
        "paused" => "paused",
        "complete" => "completed",
        _ => "error",
    };
    let progress = if status == "checking" && has_verified_len && total > 0 {
        (verified_len as f64 / total as f64 * 100.0).clamp(0.0, 99.9)
    } else if status == "completed" || status == "seeding" {
        100.0
    } else {
        base_prog.clamp(0.0, 99.9)
    };
    let error_message = if status == "error" {
        translate_aria2_error(
            v["errorCode"].as_str().unwrap_or(""),
            v["errorMessage"].as_str().unwrap_or(""),
        )
    } else {
        None
    };
    (status, progress, error_message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_index_outs_isolates_multifile_folder_and_single_file() {
        let multi = vec![
            (1, "wjz.电影港 www.dygang.me/wjz.1080p.mp4".to_string()),
            (2, "wjz.电影港 www.dygang.me/sub/chs.srt".to_string()),
        ];
        let outs = Aria2Engine::build_index_outs(&multi, None, true, &[]);
        assert_eq!(
            outs,
            vec![
                "1=wjz.电影港 www.dygang.me-aria2/wjz.1080p.mp4",
                "2=wjz.电影港 www.dygang.me-aria2/sub/chs.srt",
            ]
        );

        let single = vec![(1, "1.mp3".to_string())];
        let outs_single = Aria2Engine::build_index_outs(&single, None, true, &[]);
        assert_eq!(outs_single, vec!["1=1-aria2.mp3"]);

        // Flat multi-file torrent without common root folder uses parsed title instead of "download-aria2"
        let flat = vec![
            (1, "ep01.mkv".to_string()),
            (2, "ep02.mkv".to_string()),
        ];
        let outs_flat = Aria2Engine::build_index_outs(&flat, Some("MovieDir"), true, &[]);
        assert_eq!(
            outs_flat,
            vec!["1=MovieDir-aria2/ep01.mkv", "2=MovieDir-aria2/ep02.mkv"]
        );
    }

    #[test]
    fn map_aria2_status_checking_queued_and_errors() {
        use super::map_aria2_status_and_error;
        use serde_json::json;

        let checking = json!({
            "status": "active",
            "verifiedLength": "500",
        });
        let (st, prog, err) = map_aria2_status_and_error(&checking, 1000, 1000, false, false);
        assert_eq!(st, "checking");
        assert!((prog - 50.0).abs() < 0.01);
        assert!(err.is_none());

        let pending_verify = json!({
            "status": "active",
            "verifyIntegrityPending": "true",
        });
        let (st, _, _) = map_aria2_status_and_error(&pending_verify, 1000, 400, false, false);
        assert_eq!(st, "checking");

        let waiting = json!({ "status": "waiting" });
        let (st, _, _) = map_aria2_status_and_error(&waiting, 1000, 0, false, false);
        assert_eq!(st, "queued");

        for (code, needle) in [
            ("12", "已存在"),
            ("13", "已存在"),
            ("15", "权限"),
            ("22", "HTTP"),
            ("24", "认证"),
            ("32", "校验和"),
        ] {
            let err_val = json!({
                "status": "error",
                "errorCode": code,
                "errorMessage": "detail",
            });
            let (st, _, msg) = map_aria2_status_and_error(&err_val, 1000, 0, false, false);
            assert_eq!(st, "error");
            let text = msg.expect("error message should be present");
            assert!(text.contains(needle), "code {code} -> {text} should contain {needle}");
        }
    }

    #[test]
    fn build_index_outs_single_file_iso_isolation() {
        let iso = "zh-cn_windows_11_consumer_editions_version_26h2_updated_dec_2026_x64_dvd_9a9c5aa2.iso";
        let files = vec![(1, iso.to_string())];
        let outs = Aria2Engine::build_index_outs(&files, Some(iso), true, &[]);
        assert_eq!(
            outs,
            vec!["1=zh-cn_windows_11_consumer_editions_version_26h2_updated_dec_2026_x64_dvd_9a9c5aa2-aria2.iso"]
        );
        let iso_suffixed = "zh-cn_windows_11_consumer_editions_version_26h2_updated_dec_2026_x64_dvd_9a9c5aa2-aria2.iso";
        let outs_idem = Aria2Engine::build_index_outs(&files, Some(iso_suffixed), true, &[]);
        assert_eq!(outs_idem, outs);
    }

    #[test]
    fn find_matching_torrent_files_matches_infohash_not_unrelated() {
        let dir = std::env::temp_dir().join(format!("korafs_a2_tor_test_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let make_tor = |name: &str| {
            format!("d4:infod6:lengthi100e4:name{}:{name}12:piece lengthi16384e6:pieces20:01234567890123456789ee", name.len())
                .into_bytes()
        };
        let target_bytes = make_tor("target.iso");
        let (target_ih, _) = crate::torrent::extract_torrent_info(&target_bytes, "t.torrent").unwrap();
        let other_bytes = make_tor("other.iso");

        let match_path = dir.join("arbitrary_sha1_name.torrent");
        let other_path = dir.join("unrelated.torrent");
        std::fs::write(&match_path, &target_bytes).unwrap();
        std::fs::write(&other_path, &other_bytes).unwrap();

        let found = Aria2Engine::find_matching_torrent_files(&dir, &target_ih);
        assert_eq!(found, vec![match_path]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn aria2_history_upsert_dedup_and_delete() {
        let dir = std::env::temp_dir().join(format!("korafs_a2_hist_{}", uuid::Uuid::new_v4().simple()));
        let path = dir.join("aria2-history.json");
        let base_task = DownloadTask {
            id: "gid-1".into(),
            engine: "aria2".into(),
            name: "sample.iso".into(),
            status: "completed".into(),
            progress: 100.0,
            total_size: 1024,
            completed_size: 1024,
            dl_speed: 55,
            ul_speed: 11,
            save_path: "/data".into(),
            has_video: false,
            created_at: 1_700_000_000_000,
            seen_complete: Some(1_700_000_010_000),
            error_message: None,
            info_hash: Some("deadbeef".into()),
        };
        let rec1 = PersistedAria2Task {
            task: base_task.clone(),
            files: vec![PersistedAria2File {
                index: 1,
                path: "/data/sample.iso".into(),
                size: 1024,
            }],
        };
        let saved = sync_history_file(&path, &[rec1]);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].task.dl_speed, 0);
        assert_eq!(saved[0].task.ul_speed, 0);

        let mut dup_task = base_task;
        dup_task.id = "gid-2".into();
        dup_task.created_at = 1_700_000_999_000;
        let rec2 = PersistedAria2Task {
            task: dup_task,
            files: vec![PersistedAria2File {
                index: 1,
                path: "/data/sample.iso".into(),
                size: 1024,
            }],
        };
        let updated = sync_history_file(&path, &[rec2]);
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].task.id, "gid-2");
        assert_eq!(updated[0].task.created_at, 1_700_000_000_000);
        assert!(find_history_task_in(&path, "gid-2").is_some());

        let removed = remove_history_from(&path, &["gid-2".into()]);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].files[0].path, "/data/sample.iso");
        assert!(load_history_from(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn aria2_pending_torrent_roundtrip_and_prune() {
        let dir = std::env::temp_dir().join(format!("korafs_a2_pend_{}", uuid::Uuid::new_v4().simple()));
        let path = dir.join("aria2-pending.json");
        let mut opts = serde_json::Map::new();
        opts.insert("dir".into(), json!("/data"));
        opts.insert("bt-tracker".into(), json!("udp://tracker.example:80/announce"));
        upsert_pending_in(
            &path,
            PendingAria2Torrent {
                gid: "g1".into(),
                info_hash: Some("AABBCCDD".into()),
                torrent_b64: "ZHVtbXk=".into(),
                opts: opts.clone(),
                created_at: 100,
            },
        );
        upsert_pending_in(
            &path,
            PendingAria2Torrent {
                gid: "g2".into(),
                info_hash: Some("aabbccdd".into()),
                torrent_b64: "ZHVtbXky".into(),
                opts,
                created_at: 200,
            },
        );
        let loaded = load_pending_from(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].gid, "g2");
        assert_eq!(loaded[0].info_hash.as_deref(), Some("aabbccdd"));
        assert!(!loaded[0].opts.contains_key("bt-tracker"));

        remove_pending_in(&path, &[], &["AABBCCDD".into()]);
        assert!(load_pending_from(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn aria2_deleted_gid_tombstone_blocks_resurrection() {
        let dir = std::env::temp_dir().join(format!("korafs_a2_tomb_{}", uuid::Uuid::new_v4().simple()));
        let path = dir.join("aria2-history.json");
        let gid = format!("tomb-{}", uuid::Uuid::new_v4().simple());
        mark_aria2_deleted_gids(std::slice::from_ref(&gid));
        let rec = PersistedAria2Task {
            task: DownloadTask {
                id: gid.clone(),
                engine: "aria2".into(),
                name: "deleted.iso".into(),
                status: "completed".into(),
                progress: 100.0,
                total_size: 2048,
                completed_size: 2048,
                dl_speed: 0,
                ul_speed: 0,
                save_path: "/data".into(),
                has_video: false,
                created_at: 1_700_000_000_000,
                seen_complete: None,
                error_message: None,
                info_hash: None,
            },
            files: Vec::new(),
        };
        let saved = sync_history_file(&path, &[rec]);
        assert!(saved.is_empty());
        assert!(load_history_from(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
