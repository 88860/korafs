mod listing;
mod properties;
mod transfer;

use serde::{Deserialize, Serialize};

pub use listing::{
    get_disk_usage, invalidate_dir_cache_for, list_dir, mkdir, read_text, rename, save_text,
    toggle_hidden,
};
pub(crate) use listing::verify_optimistic_lock;
pub use properties::get_properties;
pub use transfer::{copy_item, delete_batch, delete_item, move_item, transfer_batch};
pub(crate) use transfer::{
    is_cross_device_err, remove_any, replace_path_safely, unique_non_conflicting_path,
};

#[derive(Deserialize)]
pub struct ListQuery {
    pub mount: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub show_hidden: bool,
}

#[derive(Serialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_hidden: bool,
    pub size: u64,
    pub mtime: i64,
    pub mime: String,
    pub item_count: Option<u64>,
}


#[derive(Deserialize)]
pub struct DiskQuery {
    #[serde(default = "default_root_mount")]
    pub mount: String,
}
fn default_root_mount() -> String { "root".into() }


#[derive(Deserialize)]
pub struct PathPayload { pub mount: String, pub path: String }

#[derive(Deserialize)]
pub struct BatchDeletePayload {
    pub mount: String,
    pub paths: Vec<String>,
}

#[derive(Deserialize)]
pub struct RenamePayload { pub mount: String, pub from: String, pub to: String }

pub(crate) fn default_conflict_overwrite() -> String { "overwrite".into() }

#[derive(Deserialize)]
pub struct TransferPayload {
    pub src_mount: String,
    pub src_path: String,
    pub dst_mount: String,
    pub dst_path: String,
    #[serde(default = "default_conflict_overwrite")]
    pub conflict: String,
}

#[derive(Deserialize)]
pub struct BatchTransferItem {
    pub src_path: String,
    pub dst_path: String,
}

#[derive(Deserialize)]
pub struct BatchTransferPayload {
    pub mode: String, // "move" | "copy"
    pub src_mount: String,
    pub dst_mount: String,
    pub items: Vec<BatchTransferItem>,
    #[serde(default = "default_conflict_overwrite")]
    pub conflict: String,
}


#[derive(Deserialize)]
pub struct SaveTextPayload {
    pub mount: String,
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub expected_version: Option<String>,
    #[serde(default)]
    pub expected_mtime: Option<i64>,
    #[serde(default)]
    pub force: bool,
}


/// 批量隐藏或取消隐藏文件/文件夹（Linux/NAS 原生 dotfile 语义：name <-> .name）
/// 权限：仅限管理员及读写用户在自身授权目录内操作，只读用户强制拒绝；系统保留目录 (.korafs_*, .git, .env) 禁止操作
#[derive(Deserialize)]
pub struct ToggleHiddenPayload {
    pub mount: String,
    pub paths: Vec<String>,
    pub hidden: bool,
}

#[derive(Deserialize)]
pub struct PropertiesPayload {
    pub mount: String,
    pub paths: Vec<String>,
}


