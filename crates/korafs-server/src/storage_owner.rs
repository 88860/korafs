//! 存储属主守护：由 `korafs-owner.service` 以 root 受限能力运行，事件驱动地把可写挂载下
//! 任意方式落盘（scp / rsync / cp -a / mv / 下载器）的条目归属服务账号。
//!
//! 所有路径均经 `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` 相对挂载根解析，属主与权限
//! 修改只作用于已打开的 inode，不跟随任何符号链接，也不会越出挂载根。

use korafs_core::config::Config;
use std::collections::HashMap;
use std::convert::Infallible;
use std::ffi::{CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const WATCH_MASK: u32 = libc::IN_CREATE
    | libc::IN_MOVED_TO
    | libc::IN_MOVED_FROM
    | libc::IN_ATTRIB
    | libc::IN_ONLYDIR
    | libc::IN_MASK_ADD;
const CONFIG_MASK: u32 = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_ONLYDIR | libc::IN_MASK_ADD;

const PROTECTED_ROOTS: &[&str] = &[
    "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64", "/var", "/home", "/opt", "/proc", "/sys", "/dev",
    "/boot", "/root", "/run", "/tmp", "/srv", "/snap", "/nix",
];

const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
const RESOLVE_NO_SYMLINKS: u64 = 0x04;
const RESOLVE_BENEATH: u64 = 0x08;

/// `struct open_how`（linux/openat2.h）
#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

fn is_protected(path: &Path) -> bool {
    path == Path::new("/") || PROTECTED_ROOTS.iter().any(|root| path.starts_with(root))
}

fn lookup_account(name: &str) -> io::Result<(libc::uid_t, libc::gid_t)> {
    let c_name = CString::new(name)?;
    let pw = unsafe { libc::getpwnam(c_name.as_ptr()) };
    if pw.is_null() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("system account '{name}' not found")));
    }
    let (uid, gid) = unsafe { ((*pw).pw_uid, (*pw).pw_gid) };
    if uid == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "storage owner must not be root"));
    }
    Ok((uid, gid))
}

/// 从 `/` 逐级无软链接安全打开绝对路径（任一分量含软链接或越界即拒绝）
fn open_abs_no_symlinks(path: &Path, require_dir: bool) -> io::Result<OwnedFd> {
    if !path.is_absolute()
        || path.components().any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "path must be clean absolute"));
    }
    let slash_fd = unsafe {
        libc::open(
            c"/".as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if slash_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let slash = unsafe { OwnedFd::from_raw_fd(slash_fd) };
    let rel = path.strip_prefix("/").unwrap_or(path);
    if rel.as_os_str().is_empty() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "root path rejected"));
    }
    let mut flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    if require_dir {
        flags |= libc::O_DIRECTORY;
    }
    let c_rel = CString::new(rel.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid path"))?;
    let how = OpenHow {
        flags: flags as u64,
        mode: 0,
        resolve: RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS,
    };
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            slash.as_raw_fd() as libc::c_long,
            c_rel.as_ptr(),
            &how as *const OpenHow,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// 读取配置中全部可写挂载的安全根目录（不以 root 创建目录、不跟随任何中间软链接）
fn load_roots(config_path: &Path) -> Vec<PathBuf> {
    let Some(cfg) = Config::load_raw(config_path) else {
        tracing::warn!("Cannot read {}; storage ownership guard idle", config_path.display());
        return Vec::new();
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    for mount in cfg.mounts.iter().filter(|m| !m.readonly) {
        if !mount.path.is_absolute()
            || mount.path.components().any(|c| matches!(c, std::path::Component::ParentDir))
            || is_protected(&mount.path)
        {
            continue;
        }
        let Ok(fd) = open_root(&mount.path) else {
            continue;
        };
        let Ok(real) = std::fs::read_link(fd_path(&fd)) else {
            continue;
        };
        if is_protected(&real) || roots.iter().any(|r| real.starts_with(r)) {
            continue;
        }
        roots.retain(|r| !r.starts_with(&real));
        roots.push(real);
    }
    roots
}

fn open_root(path: &Path) -> io::Result<OwnedFd> {
    if is_protected(path) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "protected path rejected"));
    }
    let fd = open_abs_no_symlinks(path, true)?;
    let real = std::fs::read_link(fd_path(&fd))?;
    if is_protected(&real) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "resolved path is protected"));
    }
    Ok(fd)
}

/// 以 root 无软链接竞争地收紧核心配置文件、数据库与 TLS 私钥权限（0600，属主为运行账号）
pub(crate) fn secure_runtime_files(config_path: &Path, account: &str) -> io::Result<()> {
    let (uid, gid) = lookup_account(account)?;
    let abs_cfg = std::path::absolute(config_path)?;
    let home = abs_cfg.parent().unwrap_or(Path::new("/opt/korafs"));
    let targets = [
        abs_cfg.clone(),
        home.join("data/korafs.db"),
        home.join("data/korafs.db-wal"),
        home.join("data/korafs.db-shm"),
        home.join("data/tls/key.pem"),
    ];
    for target in targets {
        let fd = match open_abs_no_symlinks(&target, false) {
            Ok(fd) => fd,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => continue,
            Err(e) => {
                tracing::warn!("Skipping runtime file {} ({})", target.display(), e);
                continue;
            }
        };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            continue;
        }
        if st.st_mode & libc::S_IFMT != libc::S_IFREG {
            tracing::warn!("Skipping non-regular runtime file {}", target.display());
            continue;
        }
        if (st.st_uid != uid || st.st_gid != gid)
            && unsafe { libc::fchownat(fd.as_raw_fd(), c"".as_ptr(), uid, gid, libc::AT_EMPTY_PATH) } != 0
        {
            tracing::warn!("fchown {} failed: {}", target.display(), io::Error::last_os_error());
        }
        if st.st_mode & 0o777 != 0o600
            && let Err(e) = std::fs::set_permissions(fd_path(&fd), std::fs::Permissions::from_mode(0o600))
        {
            tracing::warn!("chmod 0600 {} failed: {}", target.display(), e);
        }
    }
    Ok(())
}

/// 相对挂载根安全打开条目：任一路径分量为符号链接或越出挂载根时返回错误
fn open_beneath(root: &OwnedFd, rel: &Path) -> io::Result<OwnedFd> {
    let rel = if rel.as_os_str().is_empty() { Path::new(".") } else { rel };
    let c_rel = CString::new(rel.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid path"))?;
    let how = OpenHow {
        flags: (libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS,
    };
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd() as libc::c_long,
            c_rel.as_ptr(),
            &how as *const OpenHow,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn fd_path(fd: &OwnedFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

struct Guard {
    inotify: OwnedFd,
    uid: libc::uid_t,
    gid: libc::gid_t,
    roots: Vec<(PathBuf, OwnedFd)>,
    wd_to_path: HashMap<i32, PathBuf>,
    path_to_wd: HashMap<PathBuf, i32>,
    watch_limit_warned: bool,
}

impl Guard {
    fn new(uid: libc::uid_t, gid: libc::gid_t, roots: &[PathBuf]) -> io::Result<Self> {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let roots = roots
            .iter()
            .filter_map(|r| match open_root(r) {
                Ok(fd) => Some((r.clone(), fd)),
                Err(e) => {
                    tracing::warn!("Cannot open mount {}: {}", r.display(), e);
                    None
                }
            })
            .collect();
        Ok(Self {
            inotify: unsafe { OwnedFd::from_raw_fd(fd) },
            uid,
            gid,
            roots,
            wd_to_path: HashMap::new(),
            path_to_wd: HashMap::new(),
            watch_limit_warned: false,
        })
    }

    fn add_watch(&self, path: &Path, mask: u32) -> io::Result<i32> {
        let c_path = CString::new(path.as_os_str().as_bytes())?;
        let wd = unsafe { libc::inotify_add_watch(self.inotify.as_raw_fd(), c_path.as_ptr(), mask) };
        if wd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(wd)
    }

    /// 修正单个条目的属主与属主读写位；返回已打开的句柄及是否为目录
    fn repair(&self, root: usize, rel: &Path) -> Option<(OwnedFd, bool)> {
        let fd = match open_beneath(&self.roots[root].1, rel) {
            Ok(fd) => fd,
            Err(e) => {
                if !matches!(
                    e.raw_os_error(),
                    Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR | libc::EXDEV)
                ) {
                    tracing::warn!(
                        "open {} failed: {}",
                        self.roots[root].0.join(rel).display(),
                        e
                    );
                }
                return None;
            }
        };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ENOENT) {
                tracing::warn!(
                    "fstat {} failed: {}",
                    self.roots[root].0.join(rel).display(),
                    err
                );
            }
            return None;
        }
        let kind = st.st_mode & libc::S_IFMT;
        if (st.st_uid != self.uid || st.st_gid != self.gid)
            && unsafe { libc::fchownat(fd.as_raw_fd(), c"".as_ptr(), self.uid, self.gid, libc::AT_EMPTY_PATH) } != 0
        {
            tracing::warn!(
                "chown {} failed: {}",
                self.roots[root].0.join(rel).display(),
                io::Error::last_os_error()
            );
        }
        let (need, mode_mask) = match kind {
            libc::S_IFDIR => (0o700, 0o7777),
            libc::S_IFREG => (0o600, 0o1777),
            _ => (0, 0),
        };
        if st.st_mode & need != need
            && let Err(e) = std::fs::set_permissions(
                fd_path(&fd),
                std::fs::Permissions::from_mode((st.st_mode | need) & mode_mask),
            )
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(
                "chmod {} failed: {}",
                self.roots[root].0.join(rel).display(),
                e
            );
        }
        Some((fd, kind == libc::S_IFDIR))
    }

    /// 修正整棵子树并为其中全部目录建立监听
    fn adopt_tree(&mut self, root: usize, rel: PathBuf) {
        let mut stack = vec![rel];
        while let Some(rel) = stack.pop() {
            let Some((fd, true)) = self.repair(root, &rel) else {
                continue;
            };
            let abs = self.roots[root].0.join(&rel);
            match self.add_watch(&fd_path(&fd), WATCH_MASK) {
                Ok(wd) => {
                    if let Some(old) = self.wd_to_path.insert(wd, abs.clone())
                        && old != abs
                    {
                        self.path_to_wd.remove(&old);
                    }
                    self.path_to_wd.insert(abs, wd);
                }
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => {
                    if !self.watch_limit_warned {
                        self.watch_limit_warned = true;
                        tracing::warn!("Reached fs.inotify.max_user_watches; new directories beyond the limit are repaired on restart only");
                    }
                }
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {}
                Err(e) => {
                    tracing::warn!("watch {} failed: {}", abs.display(), e);
                }
            }
            let Ok(entries) = std::fs::read_dir(fd_path(&fd)) else {
                continue;
            };
            stack.extend(entries.flatten().map(|ent| rel.join(ent.file_name())));
        }
    }

    fn adopt_all(&mut self) {
        for root in 0..self.roots.len() {
            self.adopt_tree(root, PathBuf::new());
        }
    }

    fn forget_tree(&mut self, prefix: &Path) {
        let stale: Vec<(PathBuf, i32)> = self
            .path_to_wd
            .iter()
            .filter(|(p, _)| p.starts_with(prefix))
            .map(|(p, wd)| (p.clone(), *wd))
            .collect();
        for (path, wd) in stale {
            self.path_to_wd.remove(&path);
            self.wd_to_path.remove(&wd);
            unsafe { libc::inotify_rm_watch(self.inotify.as_raw_fd(), wd) };
        }
    }

    fn locate(&self, abs: &Path) -> Option<(usize, PathBuf)> {
        self.roots
            .iter()
            .enumerate()
            .find_map(|(i, (root, _))| abs.strip_prefix(root).ok().map(|rel| (i, rel.to_path_buf())))
    }

    /// 阻塞等待内核事件；配置中的挂载集合变化时返回，由调用方重建守护
    fn run(&mut self, config_path: &Path, config_wd: i32, roots: &[PathBuf]) -> io::Result<()> {
        let config_name = config_path.file_name().unwrap_or_default();
        let header = std::mem::size_of::<libc::inotify_event>();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = unsafe { libc::read(self.inotify.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            let n = n as usize;
            let mut offset = 0;
            let mut rescan = false;
            let mut config_changed = false;
            while offset + header <= n {
                let ev: libc::inotify_event = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(offset).cast()) };
                let name_start = offset + header;
                let name_end = (name_start + ev.len as usize).min(n);
                offset = name_end;
                let raw_name = &buf[name_start..name_end];
                let name = OsStr::from_bytes(&raw_name[..raw_name.iter().position(|&b| b == 0).unwrap_or(raw_name.len())]);

                if ev.mask & libc::IN_Q_OVERFLOW != 0 {
                    rescan = true;
                    continue;
                }
                if ev.wd == config_wd && name == config_name && ev.mask & (libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO) != 0 {
                    config_changed = true;
                }
                if ev.mask & libc::IN_IGNORED != 0 {
                    if let Some(path) = self.wd_to_path.remove(&ev.wd) {
                        self.path_to_wd.remove(&path);
                    }
                    continue;
                }
                let Some(dir) = self.wd_to_path.get(&ev.wd).cloned() else {
                    continue;
                };
                let path = if name.is_empty() { dir } else { dir.join(name) };
                if ev.mask & libc::IN_MOVED_FROM != 0 {
                    if ev.mask & libc::IN_ISDIR != 0 {
                        self.forget_tree(&path);
                    }
                    continue;
                }
                let Some((root, rel)) = self.locate(&path) else {
                    continue;
                };
                if ev.mask & libc::IN_ISDIR != 0 && ev.mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 {
                    self.adopt_tree(root, rel);
                } else {
                    self.repair(root, &rel);
                }
            }
            if config_changed && load_roots(config_path) != roots {
                return Ok(());
            }
            if rescan {
                tracing::warn!("inotify queue overflow; rescanning all mounts");
                self.adopt_all();
            }
        }
    }
}

/// 常驻运行存储属主守护（仅在出错时返回）
pub(crate) fn run(config_path: &Path, account: &str) -> io::Result<Infallible> {
    let (uid, gid) = lookup_account(account)?;
    let config_path = std::path::absolute(config_path)?;
    let config_dir = config_path.parent().unwrap_or(Path::new("/")).to_path_buf();
    loop {
        let roots = load_roots(&config_path);
        let mut guard = Guard::new(uid, gid, &roots)?;
        let config_wd = guard.add_watch(&config_dir, CONFIG_MASK)?;
        guard.adopt_all();
        tracing::info!(
            "Storage ownership guard active: {} mount(s), {} directories watched, owner {}",
            guard.roots.len(),
            guard.wd_to_path.len(),
            account
        );
        guard.run(&config_path, config_wd, &roots)?;
        tracing::info!("Mount configuration changed; rebuilding storage ownership guard");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_roots_rejected() {
        for bad in ["/", "/etc", "/etc/passwd", "/opt/korafs", "/tmp/korafs_x", "/srv/data"] {
            assert!(is_protected(Path::new(bad)), "expected {bad} to be protected");
        }
        for ok in ["/data", "/mnt/media"] {
            assert!(!is_protected(Path::new(ok)), "expected {ok} to be allowed");
        }
    }

    #[test]
    fn open_beneath_blocks_symlinks_and_parent_escape() {
        let base = std::env::temp_dir().join(format!("korafs_owner_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub")).expect("create test dirs");
        std::fs::write(base.join("sub/file.txt"), b"ok").expect("create test file");
        std::os::unix::fs::symlink("/etc/hosts", base.join("escape")).expect("create escape symlink");
        std::os::unix::fs::symlink("sub", base.join("dir_lnk")).expect("create dir symlink");

        let root = open_abs_no_symlinks(&base, true).expect("open test root");
        assert!(open_beneath(&root, Path::new("")).is_ok());
        assert!(open_beneath(&root, Path::new("sub/file.txt")).is_ok());
        let escape_fd = open_beneath(&root, Path::new("escape")).expect("open symlink inode");
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::fstat(escape_fd.as_raw_fd(), &mut st) }, 0);
        assert_eq!(st.st_mode & libc::S_IFMT, libc::S_IFLNK);
        assert_eq!(
            open_beneath(&root, Path::new("dir_lnk/file.txt")).unwrap_err().raw_os_error(),
            Some(libc::ELOOP)
        );
        assert_eq!(
            open_beneath(&root, Path::new("..")).unwrap_err().raw_os_error(),
            Some(libc::EXDEV)
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
