use crate::config::MountConfig;
use crate::error::AppError;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::RwLock;

struct MountTableInner {
    mounts: HashMap<String, MountConfig>,
    ordered: Vec<MountConfig>,
}

pub struct MountTable {
    inner: RwLock<MountTableInner>,
}

impl MountTable {
    pub fn from_config(list: &[MountConfig]) -> Self {
        let mounts = list.iter().cloned().map(|m| (m.name.clone(), m)).collect();
        Self {
            inner: RwLock::new(MountTableInner {
                mounts,
                ordered: list.to_vec(),
            }),
        }
    }

    pub fn replace_mounts(&self, list: &[MountConfig]) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.ordered = list.to_vec();
        guard.mounts = list.iter().cloned().map(|m| (m.name.clone(), m)).collect();
    }

    pub fn set_root(&self, root_path: PathBuf) {
        self.replace_mounts(&[MountConfig {
            name: "root".into(),
            path: root_path,
            nginx_internal_prefix: "/_internal/root".into(),
            readonly: false,
        }]);
    }

    pub fn list_mounts(&self) -> Vec<MountConfig> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).ordered.clone()
    }

    pub fn get(&self, name: &str) -> Result<MountConfig, AppError> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = guard.mounts.get(name) {
            return Ok(m.clone());
        }
        // 单根目录部署或前端传入默认别名时自动映射到主目录
        let allow_fallback = name.is_empty() || name == "root" || name == "default" || guard.ordered.len() == 1;
        if allow_fallback
            && let Some(first) = guard.ordered.first()
        {
            return Ok(first.clone());
        }
        Err(AppError::NotFound(format!("Mount '{name}' not found")))
    }

    pub fn resolve_for_user(
        &self,
        mount_name: &str,
        rel: &str,
        user_root_dir: &str,
        user_readonly: bool,
        allow_hidden: bool,
    ) -> Result<(MountConfig, PathBuf, String), AppError> {
        let mut mount = if !user_root_dir.trim().is_empty() {
            MountConfig {
                name: if mount_name.is_empty() { "root".into() } else { mount_name.to_string() },
                path: PathBuf::from(user_root_dir.trim()),
                nginx_internal_prefix: "/_internal/root".into(),
                readonly: user_readonly,
            }
        } else {
            self.get(mount_name)?
        };
        if user_readonly {
            mount.readonly = true;
        }
        let cleaned = clean_relative(rel)?;
        if !allow_hidden && has_hidden_segment(&cleaned) {
            return Err(AppError::Forbidden("Hidden items access denied".into()));
        }
        let canon_root = mount.path.canonicalize().unwrap_or_else(|_| mount.path.clone());
        let full = mount.path.join(&cleaned);
        if full.exists() {
            let canon_full = full.canonicalize()?;
            if !canon_full.starts_with(&canon_root) {
                return Err(AppError::Forbidden("Access denied".into()));
            }
            return Ok((mount, canon_full, cleaned));
        }

        // 目标尚不存在时，逐级回溯最近已存在的祖先目录并执行 canonicalize()，彻底封死软链接逃逸
        let mut cursor = full.as_path();
        let mut tail_parts: Vec<std::ffi::OsString> = Vec::new();
        while !cursor.exists() {
            if let Some(name) = cursor.file_name() {
                tail_parts.push(name.to_os_string());
            }
            let Some(parent) = cursor.parent() else {
                return Err(AppError::Forbidden("Access denied".into()));
            };
            cursor = parent;
        }
        let canon_ancestor = cursor.canonicalize()?;
        if !canon_ancestor.starts_with(&canon_root) {
            return Err(AppError::Forbidden("Access denied".into()));
        }
        let mut rebuilt = canon_ancestor;
        for seg in tail_parts.into_iter().rev() {
            rebuilt.push(seg);
        }
        Ok((mount, rebuilt, cleaned))
    }
}

pub fn has_hidden_segment(rel: &str) -> bool {
    rel.split(['/', '\\']).any(|seg| !seg.is_empty() && seg != "." && seg != ".." && seg.starts_with('.'))
}

pub fn is_forbidden_segment(seg: &str) -> bool {
    let low = seg.to_ascii_lowercase();
    low == ".git"
        || low == ".env"
        || low.starts_with(".env.")
        || low == ".korafs_uploads"
        || low.starts_with(".korafs_tmp_")
        || low.starts_with(".korafs_trash_")
}

fn clean_relative(rel: &str) -> Result<String, AppError> {
    if rel.contains('\0') {
        return Err(AppError::Forbidden("Invalid path".into()));
    }
    let trimmed = rel.trim_start_matches('/').trim_start_matches('\\');
    let mut parts = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(s) => {
                let seg = s.to_string_lossy().into_owned();
                if seg.contains('\\') || seg == ".." || is_forbidden_segment(&seg) {
                    return Err(AppError::Forbidden("Invalid path".into()));
                }
                parts.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AppError::Forbidden("Invalid path".into()));
            }
        }
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("korafs_sandbox_test_{}_{}", tag, uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("alice")).unwrap();
        std::fs::create_dir_all(dir.join("bob")).unwrap();
        std::fs::write(dir.join("parent_secret.txt"), "secret").unwrap();
        std::fs::write(dir.join("alice/ok.txt"), "ok").unwrap();
        dir
    }

    #[test]
    fn resolve_for_user_blocks_traversal_and_forbidden_segments() {
        let base = mk_temp_root("basic");
        let alice = base.join("alice");
        let tbl = MountTable::from_config(&[MountConfig {
            name: "root".into(),
            path: base.clone(),
            nginx_internal_prefix: "/_internal/root".into(),
            readonly: false,
        }]);
        let alice_str = alice.to_string_lossy().to_string();

        // Valid file inside user root
        let (m, full, clean) = tbl.resolve_for_user("root", "ok.txt", &alice_str, true, false).unwrap();
        assert!(m.readonly);
        assert_eq!(clean, "ok.txt");
        assert!(full.ends_with("ok.txt"));

        // Traversal, null byte, backslash, and forbidden internal segments
        for bad in [
            "../parent_secret.txt",
            "sub/../../parent_secret.txt",
            r"a\b",
            "ok.txt\0.jpg",
            ".git/config",
            ".env",
            ".env.local",
            ".korafs_uploads/abc",
            ".korafs_tmp_123",
            ".korafs_trash_123",
        ] {
            assert!(
                tbl.resolve_for_user("root", bad, &alice_str, false, true).is_err(),
                "expected rejection for path: {bad}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_for_user_blocks_symlink_escape() {
        let base = mk_temp_root("symlink");
        let alice = base.join("alice");
        let link_file = alice.join("escape_file.txt");
        let link_dir = alice.join("escape_dir");
        std::os::unix::fs::symlink(base.join("parent_secret.txt"), &link_file).unwrap();
        std::os::unix::fs::symlink(&base, &link_dir).unwrap();

        let tbl = MountTable::from_config(&[MountConfig {
            name: "root".into(),
            path: base.clone(),
            nginx_internal_prefix: "/_internal/root".into(),
            readonly: false,
        }]);
        let alice_str = alice.to_string_lossy().to_string();

        assert!(tbl.resolve_for_user("root", "escape_file.txt", &alice_str, false, true).is_err());
        assert!(tbl.resolve_for_user("root", "escape_dir/parent_secret.txt", &alice_str, false, true).is_err());
        assert!(tbl.resolve_for_user("root", "escape_dir/new_nonexistent.txt", &alice_str, false, true).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_for_user_enforces_hidden_access() {
        let base = mk_temp_root("hidden");
        let alice = base.join("alice");
        std::fs::create_dir_all(alice.join(".secret_dir")).unwrap();
        std::fs::write(alice.join(".secret_file"), "s").unwrap();
        std::fs::write(alice.join(".secret_dir/inside.txt"), "s").unwrap();
        let tbl = MountTable::from_config(&[MountConfig {
            name: "root".into(),
            path: base.clone(),
            nginx_internal_prefix: "/_internal/root".into(),
            readonly: false,
        }]);
        let alice_str = alice.to_string_lossy().to_string();

        assert!(tbl.resolve_for_user("root", ".secret_file", &alice_str, false, false).is_err());
        assert!(tbl.resolve_for_user("root", ".secret_dir/inside.txt", &alice_str, true, false).is_err());
        assert!(tbl.resolve_for_user("root", ".secret_file", &alice_str, false, true).is_ok());
        assert!(tbl.resolve_for_user("root", ".secret_dir/inside.txt", &alice_str, false, true).is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }
}
