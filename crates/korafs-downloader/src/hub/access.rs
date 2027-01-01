use super::DownloaderHub;
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;

#[derive(Debug, Clone)]
pub(crate) enum UserScope {
    Admin,
    Scoped(std::path::PathBuf),
}

pub(crate) fn user_scope(core: &CoreState, user: &AuthUser) -> Result<UserScope, AppError> {
    if user.is_admin() {
        return Ok(UserScope::Admin);
    }
    let raw = if !user.root_dir.trim().is_empty() {
        std::path::PathBuf::from(user.root_dir.trim())
    } else {
        core.mounts
            .list_mounts()
            .into_iter()
            .next()
            .map(|m| m.path)
            .ok_or_else(|| AppError::Forbidden("当前账号未分配可用存储目录".into()))?
    };
    Ok(UserScope::Scoped(std::fs::canonicalize(&raw).unwrap_or(raw)))
}

/// 逐段解析路径并严格拦截软链接逃逸与悬空软链接（不允许跟随软链接越界）
fn resolve_no_dangling_symlink(path: &std::path::Path) -> Option<std::path::PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    let mut cur = std::path::PathBuf::new();
    let mut depth_links = 0usize;
    let mut pending: std::collections::VecDeque<std::ffi::OsString> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::RootDir => {
                cur.push("/");
                None
            }
            std::path::Component::Prefix(p) => {
                cur.push(p.as_os_str());
                None
            }
            std::path::Component::CurDir => None,
            std::path::Component::ParentDir => Some(std::ffi::OsString::from("..")),
            std::path::Component::Normal(s) => Some(s.to_os_string()),
        })
        .collect();
    if !path.is_absolute() {
        cur = std::env::current_dir().ok()?;
    }
    while let Some(seg) = pending.pop_front() {
        if seg == ".." {
            return None;
        }
        let next = cur.join(&seg);
        match std::fs::symlink_metadata(&next) {
            Ok(meta) if meta.file_type().is_symlink() => {
                depth_links += 1;
                if depth_links > 16 {
                    return None;
                }
                let target = std::fs::read_link(&next).ok()?;
                // 悬空软链接直接拒绝，杜绝写入/绕过沙箱
                if !next.exists() {
                    return None;
                }
                let joined = if target.is_absolute() {
                    target
                } else {
                    cur.join(target)
                };
                let canon = std::fs::canonicalize(&joined).ok()?;
                cur = canon;
            }
            Ok(_) => {
                cur = next;
            }
            Err(_) => {
                cur = next;
                while let Some(rest) = pending.pop_front() {
                    if rest == ".." {
                        return None;
                    }
                    cur.push(rest);
                }
                break;
            }
        }
    }
    Some(cur)
}

fn canonicalize_deepest(path: &std::path::Path) -> Option<std::path::PathBuf> {
    resolve_no_dangling_symlink(path)
}

pub fn path_within_root(path: &std::path::Path, root: &std::path::Path) -> bool {
    let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let Some(check_path) = canonicalize_deepest(path) else {
        return false;
    };
    check_path.starts_with(&root_canon)
}

/// 除沙箱目录包含校验外，额外拦截系统保留段（.git/.env/.korafs_*）以及无隐藏权限用户的隐藏目录任务
pub fn path_accessible_for_user(path: &std::path::Path, root: &std::path::Path, allow_hidden: bool) -> bool {
    let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let Some(p_canon) = canonicalize_deepest(path) else {
        return false;
    };
    let Ok(rel) = p_canon.strip_prefix(&root_canon) else {
        return false;
    };
    for comp in rel.components() {
        if let std::path::Component::Normal(s) = comp {
            let seg = s.to_string_lossy();
            if korafs_core::sandbox::is_forbidden_segment(&seg) {
                return false;
            }
            if !allow_hidden && seg.starts_with('.') {
                return false;
            }
        }
    }
    true
}

/// 判断路径是否为归属当前用户可访问目录下的 `.korafs-meta/<stage_dir>` 选片暂存目录
pub fn is_user_meta_stage_path(path: &std::path::Path, root: &std::path::Path, allow_hidden: bool) -> bool {
    let Some(p_canon) = canonicalize_deepest(path) else {
        return false;
    };
    let Some(meta_parent) = p_canon.parent() else {
        return false;
    };
    if meta_parent.file_name().and_then(|n| n.to_str()) != Some(".korafs-meta") {
        return false;
    }
    let Some(base_dir) = meta_parent.parent() else {
        return false;
    };
    path_accessible_for_user(base_dir, root, allow_hidden)
}

pub(super) fn strip_root_display(path: &std::path::Path, root: &std::path::Path) -> String {
    let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let p_canon = canonicalize_deepest(path).unwrap_or_else(|| path.to_path_buf());
    p_canon
        .strip_prefix(&root_canon)
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

pub async fn verify_task_access(
    core: &CoreState,
    hub: &DownloaderHub,
    user: &AuthUser,
    engine: &str,
    id: &str,
) -> Result<(), AppError> {
    let root = match user_scope(core, user)? {
        UserScope::Admin => return Ok(()),
        UserScope::Scoped(p) => p,
    };
    let static_engine: &'static str = match engine {
        "qb" => "qb",
        "aria2" => "aria2",
        "transmission" => "transmission",
        "xunlei" => "xunlei",
        _ => return Err(AppError::BadRequest("未知下载引擎".into())),
    };
    let tasks = hub
        .list_engine_resilient(static_engine, std::time::Duration::from_secs(5))
        .await;
    let matched = tasks
        .into_iter()
        .find(|t| t.id == id)
        .ok_or_else(|| AppError::Forbidden("无权访问权限目录之外的下载任务".into()))?;
    let sp = std::path::Path::new(&matched.save_path);
    let allow_hidden = user.can_access_hidden();
    if !path_accessible_for_user(sp, &root, allow_hidden) && !is_user_meta_stage_path(sp, &root, allow_hidden) {
        return Err(AppError::Forbidden("无权访问权限目录之外的下载任务".into()));
    }
    Ok(())
}

pub(super) fn check_not_readonly_mount(core: &CoreState, target: &std::path::Path) -> Result<(), AppError> {
    if target.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(AppError::Forbidden("下载保存路径不允许包含上级目录跳转".into()));
    }
    let Some(canon_target) = canonicalize_deepest(target) else {
        return Err(AppError::Forbidden("无法解析目标存储目录路径".into()));
    };
    for m in core.mounts.list_mounts() {
        if !m.readonly {
            continue;
        }
        let m_canon = std::fs::canonicalize(&m.path).unwrap_or(m.path);
        if canon_target.starts_with(&m_canon) {
            return Err(AppError::Forbidden("目标存储目录为只读权限，禁止写入下载任务".into()));
        }
    }
    Ok(())
}

pub(super) fn resolve_user_save_path(core: &CoreState, user: &AuthUser, requested: Option<&str>) -> Result<Option<String>, AppError> {
    let req_trimmed = requested.map(str::trim).filter(|s| !s.is_empty());
    let root_canon = match user_scope(core, user)? {
        UserScope::Admin => {
            if let Some(raw) = req_trimmed {
                check_not_readonly_mount(core, std::path::Path::new(raw))?;
            }
            return Ok(req_trimmed.map(String::from));
        }
        UserScope::Scoped(p) => p,
    };
    let Some(raw) = req_trimmed else {
        check_not_readonly_mount(core, &root_canon)?;
        return Ok(Some(root_canon.to_string_lossy().into_owned()));
    };
    if raw == "/" || raw == "." {
        check_not_readonly_mount(core, &root_canon)?;
        return Ok(Some(root_canon.to_string_lossy().into_owned()));
    }
    let raw_path = std::path::Path::new(raw);
    if raw_path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(AppError::Forbidden("下载保存路径不允许包含上级目录跳转".into()));
    }
    let candidate = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        root_canon.join(raw_path)
    };
    if !path_accessible_for_user(&candidate, &root_canon, user.can_access_hidden()) {
        return Err(AppError::Forbidden("无权将下载任务保存到权限目录之外或隐藏目录".into()));
    }
    let resolved = canonicalize_deepest(&candidate).unwrap_or(candidate);
    check_not_readonly_mount(core, &resolved)?;
    Ok(Some(resolved.to_string_lossy().into_owned()))
}


pub(crate) fn make_meta_stage_dir(base_dir: &str, prefix: &str) -> Option<std::path::PathBuf> {
    let base = base_dir.trim();
    if base.is_empty() {
        return None;
    }
    let uid = uuid::Uuid::new_v4().simple();
    let dir = std::path::Path::new(base)
        .join(".korafs-meta")
        .join(format!("{prefix}_{uid}"));
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// 清理隐藏暂存目录（并在 `.korafs-meta` 为空时一并清理）
pub(crate) fn cleanup_meta_stage_dir(stage_dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(stage_dir);
    if let Some(parent) = stage_dir.parent()
        && parent.file_name().and_then(|n| n.to_str()) == Some(".korafs-meta")
    {
        let _ = std::fs::remove_dir(parent);
    }
}

fn normalize_protected_roots(roots: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for r in roots {
        if r.as_os_str().is_empty() {
            continue;
        }
        if !out.iter().any(|x| x == r) {
            out.push(r.clone());
        }
        if let Ok(c) = std::fs::canonicalize(r)
            && !out.iter().any(|x| x == &c)
        {
            out.push(c);
        }
    }
    out
}

fn is_strictly_inside_protected(target: &std::path::Path, roots: &[std::path::PathBuf]) -> bool {
    if target.as_os_str().is_empty() || roots.is_empty() {
        return false;
    }
    if target.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return false;
    }
    // 严格按真实规范路径校验（绝不回退词法 starts_with），彻底封堵通过软链接或 .. 越界删除
    let Some(resolved) = canonicalize_deepest(target) else {
        return false;
    };
    for root in roots {
        if target == root || resolved == *root || root.starts_with(target) || root.starts_with(&resolved) {
            return false;
        }
    }
    roots.iter().any(|root| resolved.starts_with(root) && resolved != *root)
}

/// 同步执行一次零残留清理：删除目标文件/目录、`.aria2`/`.!qB`/`.part` 临时控制文件，并逐级回收变空的任务父目录（绝不触碰受保护根目录）
pub(crate) fn zero_residue_cleanup_once(
    targets: &[std::path::PathBuf],
    protected_roots: &[std::path::PathBuf],
) {
    let roots = normalize_protected_roots(protected_roots);
    if roots.is_empty() {
        return;
    }
    let mut parents_to_prune: Vec<std::path::PathBuf> = Vec::new();
    for target in targets {
        if !is_strictly_inside_protected(target, &roots) {
            continue;
        }
        for sfx in [".aria2", ".!qB", ".part", ".xltd", ".xltd.cfg", ".td", ".td.cfg"] {
            let sidecar = std::path::PathBuf::from(format!("{}{}", target.display(), sfx));
            if is_strictly_inside_protected(&sidecar, &roots)
                && let Ok(m) = std::fs::symlink_metadata(&sidecar)
            {
                if m.is_dir() && !m.file_type().is_symlink() {
                    let _ = std::fs::remove_dir_all(&sidecar);
                } else {
                    let _ = std::fs::remove_file(&sidecar);
                }
            }
        }
        if let Ok(m) = std::fs::symlink_metadata(target) {
            if m.is_dir() && !m.file_type().is_symlink() {
                let _ = std::fs::remove_dir_all(target);
            } else {
                let _ = std::fs::remove_file(target);
            }
        }
        if let Some(parent) = target.parent() {
            parents_to_prune.push(parent.to_path_buf());
        }
    }
    // 从深到浅回收空目录（包含空的 `.korafs-meta`），严格止步于 protected_roots 之前
    parents_to_prune.sort_by(|a, b| {
        b.components()
            .count()
            .cmp(&a.components().count())
            .then_with(|| a.cmp(b))
    });
    parents_to_prune.dedup();
    for start in parents_to_prune {
        let mut cur = start.as_path();
        while is_strictly_inside_protected(cur, &roots) {
            if std::fs::remove_dir(cur).is_err() {
                break;
            }
            match cur.parent() {
                Some(p) => cur = p,
                None => break,
            }
        }
    }
}

/// 异步三段式零残留补清（0ms / 350ms / 1200ms）：不阻塞删除接口返回，并兜底清除下载器释放文件句柄后残留的 `.aria2`/`.!qB`/`.part` 与空目录
pub(crate) fn spawn_zero_residue_cleanup(
    targets: Vec<std::path::PathBuf>,
    protected_roots: Vec<std::path::PathBuf>,
) {
    if targets.is_empty() || protected_roots.is_empty() {
        return;
    }
    tokio::spawn(async move {
        for delay_ms in [0u64, 350, 1200] {
            if delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            let t = targets.clone();
            let r = protected_roots.clone();
            let _ = tokio::task::spawn_blocking(move || zero_residue_cleanup_once(&t, &r)).await;
        }
    });
}


pub(crate) fn sanitize_rel_path(raw: &str) -> Option<String> {
    let normalized = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." {
            continue;
        }
        if s == ".." || s.contains('\0') || korafs_core::sandbox::is_forbidden_segment(s) {
            return None;
        }
        parts.push(s);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

pub(crate) fn sanitize_single_segment(raw: &str) -> Option<String> {
    let s = raw.replace(['/', '\\', '\0'], " ").trim().to_string();
    if s.is_empty() || s == "." || s == ".." || korafs_core::sandbox::is_forbidden_segment(&s) {
        None
    } else {
        Some(s)
    }
}

