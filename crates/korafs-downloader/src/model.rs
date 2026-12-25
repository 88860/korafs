use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadTask {
    pub id: String,
    pub engine: String, // "qb" | "aria2" | "transmission" | "xunlei"
    pub name: String,
    pub status: String, // "downloading" | "seeding" | "paused" | "completed" | "error"
    pub progress: f64,  // 0.0 ~ 100.0
    pub total_size: u64,
    pub completed_size: u64,
    pub dl_speed: u64,
    pub ul_speed: u64,
    pub save_path: String,
    #[serde(default)]
    pub has_video: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_complete: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_hash: Option<String>,
}

pub fn is_video_filename(name: &str) -> bool {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.trim().to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "ts" | "m2ts" | "flv" | "wmv" | "m4v" | "mpg" | "mpeg" | "rmvb" | "3gp" | "vob"
    )
}

pub fn has_known_non_video_ext(name: &str) -> bool {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.trim().to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "iso" | "img"
            | "exe" | "msi" | "dmg" | "pkg" | "deb" | "rpm" | "apk" | "ipa"
            | "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "epub" | "mobi"
            | "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a"
            | "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg"
            | "srt" | "ass" | "ssa" | "vtt" | "nfo" | "torrent"
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectFile {
    pub index: usize,        // qB 为 0-based，aria2 为 1-based，由引擎统一透传
    pub name: String,
    pub size: u64,
    pub category: String,    // video | subtitle | audio | archive | image | ad | other
    pub is_ad: bool,
    pub recommended: bool,   // 智能去广告默认勾选建议
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectResult {
    pub engine: String,
    pub task_id: String,     // qB 为 hash，aria2 为 gid，直链为 "direct"
    pub title: String,
    pub is_magnet: bool,
    pub files: Vec<InspectFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskFileEntry {
    pub index: usize,
    pub name: String,
    pub size: u64,
    pub progress: f64,
    #[serde(default)]
    pub dl_speed: u64,
    pub category: String,
    pub is_ad: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_complete: Option<i64>,
    #[serde(default)]
    pub local_mount: Option<String>,
    #[serde(default)]
    pub local_path: Option<String>,
    #[serde(skip)]
    pub disk_path: Option<std::path::PathBuf>,
}
