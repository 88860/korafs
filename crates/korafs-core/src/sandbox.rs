use crate::config::MountConfig;
use crate::error::AppError;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::RwLock;

struct MountTableInner {
    mounts: HashMap<String, MountConfig>,
    canon_mounts: HashMap<String, PathBuf>,
    ordered: Vec<MountConfig>,
}

fn build_canon_map(list: &[MountConfig]) -> HashMap<String, PathBuf> {
    list.iter()
        .map(|m| (m.name.clone(), m.path.canonicalize().unwrap_or_else(|_| m.path.clone())))
        .collect()
}

pub struct MountTable {
    inner: RwLock<MountTableInner>,
}

impl MountTable {
    pub fn from_config(list: &[MountConfig]) -> Self {
        let mounts = list.iter().cloned().map(|m| (m.name.clone(), m)).collect();
        let canon_mounts = build_canon_map(list);
        Self {
            inner: RwLock::new(MountTableInner {
                mounts,
                canon_mounts,
                ordered: list.to_vec(),
            }),
        }
    }

    pub fn canonical_path(&self, name: &str) -> Option<PathBuf> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .canon_mounts
            .get(name)
            .cloned()
    }

    pub fn set_mounts(&self, list: &[MountConfig]) {
        let canon_mounts = build_canon_map(list);
        let ordered = list.to_vec();
        let mounts = ordered.iter().cloned().map(|m| (m.name.clone(), m)).collect();
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.ordered = ordered;
        guard.mounts = mounts;
        guard.canon_mounts = canon_mounts;
    }

    pub fn list_mounts(&self) -> Vec<MountConfig> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).ordered.clone()
    }

    pub fn primary_root_path(&self) -> Option<PathBuf> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .ordered
            .first()
            .map(|m| m.path.clone())
    }

    pub fn get(&self, name: &str) -> Result<MountConfig, AppError> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = guard.mounts.get(name) {
            return Ok(m.clone());
        }
        // 严禁把包含 "dir:" / 路径分隔符的伪造挂载名静默回退到主目录
        if name.starts_with("dir:") || name.contains(':') || name.contains('/') || name.contains('\\') {
            return Err(AppError::NotFound(format!("Mount '{name}' not found")));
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

    fn resolve_mount_for_user(
        &self,
        mount_name: &str,
        user_root_dir: &str,
        user_readonly: bool,
    ) -> Result<MountConfig, AppError> {
        let mut mount = if !user_root_dir.trim().is_empty() {
            let root_path = PathBuf::from(user_root_dir.trim());
            let canon_user_root = canonicalize_nearest_existing(&root_path);
            // 若隔离目录位于某个只读挂载之下，强制继承只读属性，防止越权写入
            let parent_readonly = {
                let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
                guard.ordered.iter().any(|m| {
                    if !m.readonly {
                        return false;
                    }
                    let m_canon = guard
                        .canon_mounts
                        .get(&m.name)
                        .cloned()
                        .unwrap_or_else(|| canonicalize_nearest_existing(&m.path));
                    canon_user_root.starts_with(&m_canon)
                })
            };
            MountConfig {
                name: if mount_name.is_empty() || mount_name.starts_with("dir:") {
                    "root".into()
                } else {
                    mount_name.to_string()
                },
                path: root_path,
                nginx_internal_prefix: "/_internal/root".into(),
                readonly: user_readonly || parent_readonly,
            }
        } else {
            self.get(mount_name)?
        };
        if user_readonly {
            mount.readonly = true;
        }
        Ok(mount)
    }

    pub fn effective_readonly_for_user(&self, user_root_dir: &str, user_readonly: bool) -> bool {
        self.resolve_mount_for_user("root", user_root_dir, user_readonly)
            .map(|m| m.readonly)
            .unwrap_or(user_readonly)
    }

    pub fn resolve_for_user(
        &self,
        mount_name: &str,
        rel: &str,
        user_root_dir: &str,
        user_readonly: bool,
        allow_hidden: bool,
    ) -> Result<(MountConfig, PathBuf, String), AppError> {
        let allow_hidden = allow_hidden && !user_readonly;
        self.resolve_for_user_inner(mount_name, rel, user_root_dir, user_readonly, allow_hidden)
    }

    /// 只读读取解析（分享 / 直链票据）：返回只读 MountConfig，但不抹除创建者已校验过的 allow_hidden 权限
    pub fn resolve_read_for_user(
        &self,
        mount_name: &str,
        rel: &str,
        user_root_dir: &str,
        allow_hidden: bool,
    ) -> Result<(MountConfig, PathBuf, String), AppError> {
        self.resolve_for_user_inner(mount_name, rel, user_root_dir, true, allow_hidden)
    }

    fn resolve_for_user_inner(
        &self,
        mount_name: &str,
        rel: &str,
        user_root_dir: &str,
        user_readonly: bool,
        allow_hidden: bool,
    ) -> Result<(MountConfig, PathBuf, String), AppError> {
        let mount = self.resolve_mount_for_user(mount_name, user_root_dir, user_readonly)?;
        let cleaned = clean_relative(rel)?;
        if !allow_hidden && has_hidden_segment(&cleaned) {
            return Err(AppError::Forbidden("Hidden items access denied".into()));
        }
        let canon_root = if user_root_dir.trim().is_empty() {
            self.canonical_path(&mount.name)
                .unwrap_or_else(|| mount.path.canonicalize().unwrap_or_else(|_| mount.path.clone()))
        } else {
            mount.path.canonicalize().unwrap_or_else(|_| mount.path.clone())
        };
        if cleaned.is_empty() {
            return Ok((mount, canon_root, cleaned));
        }

        // 逐级通过 symlink_metadata 校验每一段：彻底封堵悬空软链写入逃逸与仓内软链绕过隐藏/禁止目录拦截
        let segments: Vec<&str> = cleaned.split('/').collect();
        let mut cur = canon_root.clone();
        let mut hit_not_found = false;
        for (i, seg) in segments.iter().enumerate() {
            let next = cur.join(seg);
            match std::fs::symlink_metadata(&next) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    let target_canon = next
                        .canonicalize()
                        .map_err(|_| AppError::Forbidden("Access denied".into()))?;
                    verify_canonical_inside(&target_canon, &canon_root, allow_hidden)?;
                    cur = target_canon;
                }
                Ok(_) => {
                    cur = next;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    hit_not_found = true;
                    for rem in &segments[i..] {
                        cur.push(rem);
                    }
                    break;
                }
                Err(e) => return Err(e.into()),
            }
        }

        if !hit_not_found
            && let Ok(canon_full) = cur.canonicalize()
        {
            verify_canonical_inside(&canon_full, &canon_root, allow_hidden)?;
            return Ok((mount, canon_full, cleaned));
        }
        if !cur.starts_with(&canon_root) {
            return Err(AppError::Forbidden("Access denied".into()));
        }
        Ok((mount, cur, cleaned))
    }

    /// 解析逻辑叶节点路径（仅校验父目录链路，不跟随叶节点本身的软链，供删除/重命名/移动安全处理软链与悬空软链）
    pub fn resolve_logical_leaf_for_user(
        &self,
        mount_name: &str,
        rel: &str,
        user_root: &str,
        user_readonly: bool,
        allow_hidden: bool,
    ) -> Result<(MountConfig, PathBuf, PathBuf, String), AppError> {
        let allow_hidden = allow_hidden && !user_readonly;
        let mount = self.resolve_mount_for_user(mount_name, user_root, user_readonly)?;
        let cleaned = clean_relative(rel)?;
        if cleaned.is_empty() {
            return Err(AppError::Forbidden("禁止直接操作根目录".into()));
        }
        if !allow_hidden && has_hidden_segment(&cleaned) {
            return Err(AppError::Forbidden("Hidden items access denied".into()));
        }
        let canon_root = if user_root.trim().is_empty() {
            self.canonical_path(&mount.name)
                .unwrap_or_else(|| mount.path.canonicalize().unwrap_or_else(|_| mount.path.clone()))
        } else {
            mount.path.canonicalize().unwrap_or_else(|_| mount.path.clone())
        };
        let (parent_rel, leaf) = match cleaned.rsplit_once('/') {
            Some((p, l)) => (p, l),
            None => ("", cleaned.as_str()),
        };
        let parent_full = if parent_rel.is_empty() {
            canon_root.clone()
        } else {
            let (_, pf, _) =
                self.resolve_for_user(mount_name, parent_rel, user_root, user_readonly, allow_hidden)?;
            pf
        };
        let logical = parent_full.join(leaf);
        if logical == canon_root || !logical.starts_with(&canon_root) {
            return Err(AppError::Forbidden("Access denied".into()));
        }
        Ok((mount, canon_root, logical, cleaned))
    }
}

pub fn verify_canonical_inside(canon_full: &Path, canon_root: &Path, allow_hidden: bool) -> Result<(), AppError> {
    let rel_real = canon_full
        .strip_prefix(canon_root)
        .map_err(|_| AppError::Forbidden("Access denied".into()))?;
    for comp in rel_real.components() {
        if let Component::Normal(s) = comp {
            let seg = s.to_string_lossy();
            if is_forbidden_segment(&seg) {
                return Err(AppError::Forbidden("Access denied".into()));
            }
            if !allow_hidden && seg.starts_with('.') {
                return Err(AppError::Forbidden("Hidden items access denied".into()));
            }
        }
    }
    Ok(())
}

fn canonicalize_nearest_existing(path: &Path) -> PathBuf {
    if let Ok(canon) = path.canonicalize() {
        return canon;
    }
    let mut cur = path;
    let mut tail = Vec::new();
    while let Some(name) = cur.file_name() {
        let Some(parent) = cur.parent() else {
            break;
        };
        tail.push(name.to_os_string());
        if let Ok(mut canon) = parent.canonicalize() {
            for seg in tail.into_iter().rev() {
                canon.push(seg);
            }
            return canon;
        }
        cur = parent;
    }
    path.to_path_buf()
}

pub fn has_hidden_segment(rel: &str) -> bool {
    rel.split(['/', '\\']).any(|seg| !seg.is_empty() && seg != "." && seg != ".." && seg.starts_with('.'))
}

pub fn is_forbidden_segment(seg: &str) -> bool {
    if !seg.starts_with('.') {
        return false;
    }
    seg.eq_ignore_ascii_case(".git")
        || seg.eq_ignore_ascii_case(".env")
        || seg.get(..5).is_some_and(|p| p.eq_ignore_ascii_case(".env."))
        || seg.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(".korafs_"))
        || seg.eq_ignore_ascii_case(".korafs-meta")
}

pub fn is_safe_archive_entry_path(raw: &str) -> bool {
    let normalized = raw.replace('\\', "/");
    if normalized.is_empty()
        || normalized.contains('\0')
        || normalized.starts_with('/')
        || normalized.as_bytes().get(1) == Some(&b':')
    {
        return false;
    }
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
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

    #[cfg(unix)]
    #[test]
    fn resolve_blocks_dangling_symlink_hidden_symlink_and_dir_prefix() {
        let base = mk_temp_root("dangling");
        let alice = base.join("alice");
        std::fs::write(alice.join(".env"), "SECRET=1").unwrap();
        std::fs::write(alice.join(".hidden.txt"), "H").unwrap();
        std::os::unix::fs::symlink(base.join("does_not_exist_outside.txt"), alice.join("dangling_out.txt")).unwrap();
        std::os::unix::fs::symlink(alice.join(".env"), alice.join("public_env_link")).unwrap();
        std::os::unix::fs::symlink(alice.join(".hidden.txt"), alice.join("public_hidden_link")).unwrap();

        let tbl = MountTable::from_config(&[MountConfig {
            name: "root".into(),
            path: base.clone(),
            nginx_internal_prefix: "/_internal/root".into(),
            readonly: true,
        }]);
        let alice_str = alice.to_string_lossy().to_string();

        // Reject forged dir: mount names even on single-mount deployments
        assert!(tbl.get("dir:/etc").is_err());
        // Reject dangling symlink pointing outside sandbox
        assert!(tbl.resolve_for_user("root", "dangling_out.txt", &alice_str, false, true).is_err());
        // Reject intra-root symlink pointing to forbidden .env
        assert!(tbl.resolve_for_user("root", "public_env_link", &alice_str, false, true).is_err());
        // Reject intra-root symlink pointing to hidden file when allow_hidden=false
        assert!(tbl.resolve_for_user("root", "public_hidden_link", &alice_str, false, false).is_err());
        assert!(tbl.resolve_for_user("root", "public_hidden_link", &alice_str, false, true).is_ok());
        // Scoped user under readonly mount inherits readonly=true
        let (m, _, _) = tbl.resolve_for_user("root", "ok.txt", &alice_str, false, false).unwrap();
        assert!(m.readonly);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cached_canonical_mount_root_updates_on_replace() {
        let base1 = mk_temp_root("canon1");
        let base2 = mk_temp_root("canon2");
        let tbl = MountTable::from_config(&[MountConfig {
            name: "root".into(),
            path: base1.clone(),
            nginx_internal_prefix: "/_internal/root".into(),
            readonly: false,
        }]);
        assert_eq!(tbl.canonical_path("root").unwrap(), base1.canonicalize().unwrap());
        let (_, full1, _) = tbl.resolve_for_user("root", "alice/ok.txt", "", false, false).unwrap();
        assert_eq!(full1, base1.canonicalize().unwrap().join("alice/ok.txt"));
        assert!(tbl.resolve_for_user("root", "../etc/passwd", "", false, false).is_err());

        tbl.set_mounts(&[MountConfig {
            name: "root".into(),
            path: base2.clone(),
            nginx_internal_prefix: "/_internal/root".into(),
            readonly: false,
        }]);
        assert_eq!(tbl.canonical_path("root").unwrap(), base2.canonicalize().unwrap());
        let _ = std::fs::remove_dir_all(&base1);
        let _ = std::fs::remove_dir_all(&base2);
    }
}
