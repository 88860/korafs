use crate::thumb::{is_media_candidate, should_skip_dir_name, strip_downloader_sidecar};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub(crate) enum FsChangeEvent {
    /// 媒体文件写入关闭、移入或下载器伴随锁文件被删除，进入稳定性防抖队列
    MediaCandidate(PathBuf),
    /// 文件或目录被删除或移出，立即清理对应缩略图缓存
    PathRemoved(PathBuf),
    /// 内核事件队列溢出，触发一次防抖全量对账
    QueueOverflow,
}

pub(crate) type FsNotifyCallback = std::sync::Arc<dyn Fn(&Path) + Send + Sync>;

pub(crate) struct WatcherHandle {
    pub rx: mpsc::Receiver<FsChangeEvent>,
    /// 当非 Linux、挂载点为网络/FUSE 文件系统，或目录数超过 inotify 监听上限时，启用静默窗口兜底
    pub needs_disk_fallback: bool,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[cfg(target_os = "linux")]
    wake_fd: i32,
    #[cfg(target_os = "linux")]
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        #[cfg(target_os = "linux")]
        {
            if self.wake_fd >= 0 {
                let val: u64 = 1;
                unsafe {
                    let _ = libc::write(
                        self.wake_fd,
                        &val as *const u64 as *const libc::c_void,
                        std::mem::size_of::<u64>(),
                    );
                }
            }
            if let Some(jh) = self.join_handle.take() {
                let _ = jh.join();
            }
            if self.wake_fd >= 0 {
                unsafe {
                    libc::close(self.wake_fd);
                }
                self.wake_fd = -1;
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn start_mount_watcher(
    mount_roots: Vec<PathBuf>,
    excluded_paths: Vec<PathBuf>,
    fs_notify: Option<FsNotifyCallback>,
) -> WatcherHandle {
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    const MAX_WATCHES: usize = 16_384;
    const WATCH_MASK: u32 = libc::IN_CLOSE_WRITE
        | libc::IN_MOVED_TO
        | libc::IN_MOVED_FROM
        | libc::IN_DELETE
        | libc::IN_CREATE
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF
        | libc::IN_DONT_FOLLOW
        | libc::IN_ONLYDIR
        | libc::IN_EXCL_UNLINK;

    let (tx, rx) = mpsc::channel::<FsChangeEvent>(4096);

    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if fd < 0 {
        tracing::warn!("inotify_init1 failed, falling back to quiet-window disk watcher");
        return WatcherHandle {
            rx,
            needs_disk_fallback: true,
            stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            wake_fd: -1,
            join_handle: None,
        };
    }
    let wake_fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };

    let mut wd_to_path: HashMap<i32, PathBuf> = HashMap::new();
    let mut path_to_wd: HashMap<PathBuf, i32> = HashMap::new();
    let mut needs_fallback = false;

    for root in &mount_roots {
        if is_network_or_fuse_fs(root) {
            tracing::info!(
                "Mount {} is on a network/FUSE filesystem; enabling quiet-window fallback alongside inotify",
                root.display()
            );
            needs_fallback = true;
        }
        if !add_watch_tree(
            fd,
            root,
            &excluded_paths,
            WATCH_MASK,
            MAX_WATCHES,
            &mut wd_to_path,
            &mut path_to_wd,
            None,
        ) {
            needs_fallback = true;
        }
    }

    tracing::info!(
        "Thumbnail inotify watcher active on {} directories (fallback={})",
        wd_to_path.len(),
        needs_fallback
    );

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_flag = stop.clone();
    let spawn_res = std::thread::Builder::new()
        .name("korafs-inotify".into())
        .spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            let header_size = std::mem::size_of::<libc::inotify_event>();
            let mut overflow_notified = false;
            const FS_NOTIFY_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);
            let mut last_fs_notify: HashMap<PathBuf, std::time::Instant> = HashMap::new();
            let mut pending_fs_notify: HashMap<PathBuf, std::time::Instant> = HashMap::new();
            let mut last_prune = std::time::Instant::now();

            loop {
                if stop_flag.load(std::sync::atomic::Ordering::Relaxed) || tx.is_closed() {
                    break;
                }
                let poll_timeout_ms = pending_fs_notify
                    .values()
                    .min()
                    .map(|deadline| {
                        deadline
                            .saturating_duration_since(std::time::Instant::now())
                            .as_millis()
                            .clamp(10, 500) as libc::c_int
                    })
                    .unwrap_or(500);
                let mut pfds = [
                    libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let nfds = if wake_fd >= 0 { 2 } else { 1 };
                let pr = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, poll_timeout_ms) };
                if stop_flag.load(std::sync::atomic::Ordering::Relaxed) || tx.is_closed() {
                    break;
                }
                if let Some(ref notify) = fs_notify {
                    flush_pending_fs_notify(notify, &mut last_fs_notify, &mut pending_fs_notify);
                }
                if pr == 0 {
                    if overflow_notified && tx.try_send(FsChangeEvent::QueueOverflow).is_ok() {
                        overflow_notified = false;
                    }
                    continue;
                }
                if pr < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if (pfds[0].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) == 0 {
                    continue;
                }
                let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if n <= 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted
                        || err.kind() == std::io::ErrorKind::WouldBlock
                    {
                        continue;
                    }
                    break;
                }

                let n = n as usize;
                let mut offset = 0usize;
                while offset + header_size <= n {
                    let ev = unsafe {
                        std::ptr::read_unaligned(buf.as_ptr().add(offset) as *const libc::inotify_event)
                    };
                    let name_len = ev.len as usize;
                    let name_start = offset + header_size;
                    let name_end = (name_start + name_len).min(n);
                    offset = name_end;

                    let mask = ev.mask;
                    if (mask & libc::IN_Q_OVERFLOW) != 0 {
                        send_nonblocking(&tx, FsChangeEvent::QueueOverflow, &mut overflow_notified);
                        continue;
                    }

                    if (mask & libc::IN_IGNORED) != 0 {
                        if let Some(old_path) = wd_to_path.remove(&ev.wd)
                            && path_to_wd.get(&old_path) == Some(&ev.wd)
                        {
                            path_to_wd.remove(&old_path);
                        }
                        continue;
                    }

                    let Some(dir_path) = wd_to_path.get(&ev.wd).cloned() else {
                        continue;
                    };

                    if (mask & libc::IN_MOVE_SELF) != 0 {
                        remove_subtree_watches(fd, &dir_path, &mut wd_to_path, &mut path_to_wd);
                        wd_to_path.remove(&ev.wd);
                        unsafe {
                            libc::inotify_rm_watch(fd, ev.wd);
                        }
                        send_nonblocking(&tx, FsChangeEvent::PathRemoved(dir_path.clone()), &mut overflow_notified);
                        continue;
                    }
                    if (mask & libc::IN_DELETE_SELF) != 0 {
                        if let Some(old_path) = wd_to_path.remove(&ev.wd)
                            && path_to_wd.get(&old_path) == Some(&ev.wd)
                        {
                            path_to_wd.remove(&old_path);
                        }
                        send_nonblocking(&tx, FsChangeEvent::PathRemoved(dir_path.clone()), &mut overflow_notified);
                        continue;
                    }

                    let name_slice = &buf[name_start..name_end];
                    let nul_pos = name_slice.iter().position(|&b| b == 0).unwrap_or(name_slice.len());
                    if nul_pos == 0 {
                        continue;
                    }
                    let name_os = OsStr::from_bytes(&name_slice[..nul_pos]);
                    let full_path = dir_path.join(name_os);
                    if is_excluded(&full_path, &excluded_paths) {
                        continue;
                    }

                    let is_dir = (mask & libc::IN_ISDIR) != 0;
                    if (mask & (libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_CLOSE_WRITE)) != 0
                        && let Some(ref notify) = fs_notify
                    {
                        record_fs_notify(
                            &dir_path,
                            notify,
                            &mut last_fs_notify,
                            &mut pending_fs_notify,
                            &mut last_prune,
                            FS_NOTIFY_DEBOUNCE,
                        );
                    }

                    if (mask & (libc::IN_DELETE | libc::IN_MOVED_FROM)) != 0 {
                        if !is_dir && let Some(target_media) = strip_downloader_sidecar(&full_path) {
                            // 下载器控制文件（如 .aria2 / .xltd.cfg）删除意味着目标文件或 BT 目录刚下载完成
                            if is_media_candidate(&target_media) {
                                send_nonblocking(&tx, FsChangeEvent::MediaCandidate(target_media), &mut overflow_notified);
                            } else if target_media.is_dir() {
                                let mut stack = vec![(target_media, 0usize)];
                                while let Some((d, depth)) = stack.pop() {
                                    if depth > 4 {
                                        continue;
                                    }
                                    if let Ok(rd) = std::fs::read_dir(&d) {
                                        for ent in rd.flatten() {
                                            let p = ent.path();
                                            if let Ok(ft) = ent.file_type() {
                                                if ft.is_symlink() {
                                                    continue;
                                                }
                                                if ft.is_dir() {
                                                    let n = ent.file_name().to_string_lossy().into_owned();
                                                    if !should_skip_dir_name(&n) {
                                                        stack.push((p, depth + 1));
                                                    }
                                                } else if ft.is_file() && is_media_candidate(&p) {
                                                    send_nonblocking(&tx, FsChangeEvent::MediaCandidate(p), &mut overflow_notified);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        if is_dir {
                            remove_subtree_watches(fd, &full_path, &mut wd_to_path, &mut path_to_wd);
                            send_nonblocking(&tx, FsChangeEvent::PathRemoved(full_path), &mut overflow_notified);
                        } else if is_media_candidate(&full_path) {
                            // 非媒体文件（日志、临时文件、文本等）删除无缩略图缓存，直接忽略避免批量删除风暴
                            send_nonblocking(&tx, FsChangeEvent::PathRemoved(full_path), &mut overflow_notified);
                        }
                        continue;
                    }

                    if is_dir && (mask & (libc::IN_CREATE | libc::IN_MOVED_TO)) != 0 {
                        let dir_name = name_os.to_string_lossy();
                        if !should_skip_dir_name(&dir_name)
                            && !add_watch_tree(
                                fd,
                                &full_path,
                                &excluded_paths,
                                WATCH_MASK,
                                MAX_WATCHES,
                                &mut wd_to_path,
                                &mut path_to_wd,
                                Some(&tx),
                            )
                        {
                            send_nonblocking(&tx, FsChangeEvent::QueueOverflow, &mut overflow_notified);
                        }
                        continue;
                    }

                    if !is_dir && (mask & (libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO)) != 0
                        && is_media_candidate(&full_path)
                    {
                        send_nonblocking(&tx, FsChangeEvent::MediaCandidate(full_path), &mut overflow_notified);
                    }
                }
                if let Some(ref notify) = fs_notify {
                    flush_pending_fs_notify(notify, &mut last_fs_notify, &mut pending_fs_notify);
                }
            }

            unsafe {
                libc::close(fd);
            }
        });

    let join_handle = match spawn_res {
        Ok(jh) => Some(jh),
        Err(_) => {
            unsafe {
                libc::close(fd);
            }
            needs_fallback = true;
            None
        }
    };

    WatcherHandle {
        rx,
        needs_disk_fallback: needs_fallback,
        stop,
        wake_fd,
        join_handle,
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn start_mount_watcher(
    _mount_roots: Vec<PathBuf>,
    _excluded_paths: Vec<PathBuf>,
    _fs_notify: Option<FsNotifyCallback>,
) -> WatcherHandle {
    let (_tx, rx) = mpsc::channel::<FsChangeEvent>(16);
    WatcherHandle {
        rx,
        needs_disk_fallback: true,
        stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    }
}

#[cfg(target_os = "linux")]
fn is_excluded(path: &Path, excluded: &[PathBuf]) -> bool {
    excluded.iter().any(|ex| path.starts_with(ex))
}

#[cfg(target_os = "linux")]
fn is_network_or_fuse_fs(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_path.as_ptr(), &mut st) } != 0 {
        return false;
    }
    let ftype = st.f_type as u64;
    matches!(
        ftype,
        0x6969          // NFS_SUPER_MAGIC
            | 0xFF534D42 // CIFS_MAGIC_NUMBER
            | 0xFE534D42 // SMB2_MAGIC_NUMBER
            | 0x65735546 // FUSE_SUPER_MAGIC
            | 0x01021997 // V9FS_MAGIC
    )
}

#[cfg(target_os = "linux")]
#[expect(clippy::too_many_arguments)]
fn add_watch_tree(
    fd: i32,
    root: &Path,
    excluded: &[PathBuf],
    mask: u32,
    max_watches: usize,
    wd_to_path: &mut std::collections::HashMap<i32, PathBuf>,
    path_to_wd: &mut std::collections::HashMap<PathBuf, i32>,
    emit_existing_media: Option<&mpsc::Sender<FsChangeEvent>>,
) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let mut all_ok = true;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        if depth > 16 || is_excluded(&dir, excluded) {
            continue;
        }
        if wd_to_path.len() >= max_watches && !path_to_wd.contains_key(&dir) {
            all_ok = false;
            continue;
        }
        if let Ok(c_path) = CString::new(dir.as_os_str().as_bytes()) {
            let wd = unsafe { libc::inotify_add_watch(fd, c_path.as_ptr(), mask) };
            if wd >= 0 {
                if let Some(old_path) = wd_to_path.insert(wd, dir.clone())
                    && old_path != dir
                    && path_to_wd.get(&old_path) == Some(&wd)
                {
                    path_to_wd.remove(&old_path);
                }
                if let Some(prev_wd) = path_to_wd.insert(dir.clone(), wd)
                    && prev_wd != wd
                {
                    wd_to_path.remove(&prev_wd);
                }
            } else {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ENOSPC) {
                    tracing::warn!("Reached fs.inotify.max_user_watches limit; enabling fallback");
                    all_ok = false;
                }
                continue;
            }
        }

        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            let Ok(ft) = ent.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let p = ent.path();
            if ft.is_dir() {
                let name = ent.file_name().to_string_lossy().into_owned();
                if !should_skip_dir_name(&name) {
                    stack.push((p, depth + 1));
                }
            } else if ft.is_file()
                && let Some(tx) = emit_existing_media
                && is_media_candidate(&p)
                && tx.try_send(FsChangeEvent::MediaCandidate(p)).is_err()
            {
                all_ok = false;
            }
        }
    }
    all_ok
}

#[cfg(target_os = "linux")]
fn remove_subtree_watches(
    fd: i32,
    prefix: &Path,
    wd_to_path: &mut std::collections::HashMap<i32, PathBuf>,
    path_to_wd: &mut std::collections::HashMap<PathBuf, i32>,
) {
    let to_remove: Vec<(PathBuf, i32)> = path_to_wd
        .iter()
        .filter(|(p, _)| p.starts_with(prefix))
        .map(|(p, &wd)| (p.clone(), wd))
        .collect();
    for (p, wd) in to_remove {
        path_to_wd.remove(&p);
        wd_to_path.remove(&wd);
        unsafe {
            libc::inotify_rm_watch(fd, wd);
        }
    }
}

#[cfg(target_os = "linux")]
fn send_nonblocking(tx: &mpsc::Sender<FsChangeEvent>, ev: FsChangeEvent, overflow_pending: &mut bool) {
    if *overflow_pending {
        match tx.try_send(FsChangeEvent::QueueOverflow) {
            Ok(()) => *overflow_pending = false,
            Err(mpsc::error::TrySendError::Full(_)) => return,
            Err(mpsc::error::TrySendError::Closed(_)) => return,
        }
    }
    match tx.try_send(ev) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(_)) => {
            *overflow_pending = true;
            if tx.try_send(FsChangeEvent::QueueOverflow).is_ok() {
                *overflow_pending = false;
            }
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {}
    }
}

#[cfg(target_os = "linux")]
fn record_fs_notify(
    dir: &Path,
    notify: &FsNotifyCallback,
    last: &mut std::collections::HashMap<PathBuf, std::time::Instant>,
    pending: &mut std::collections::HashMap<PathBuf, std::time::Instant>,
    last_prune: &mut std::time::Instant,
    debounce: std::time::Duration,
) {
    let now = std::time::Instant::now();
    if last.len() > 1024
        && !last.contains_key(dir)
        && now.duration_since(*last_prune) >= std::time::Duration::from_secs(10)
    {
        *last_prune = now;
        last.retain(|_, ts| now.duration_since(*ts) < std::time::Duration::from_secs(60));
    }
    match last.get(dir).copied() {
        Some(prev) if now.duration_since(prev) < debounce => {
            pending.entry(dir.to_path_buf()).or_insert(prev + debounce);
        }
        _ => {
            notify(dir);
            last.insert(dir.to_path_buf(), now);
            pending.remove(dir);
        }
    }
}

#[cfg(target_os = "linux")]
fn flush_pending_fs_notify(
    notify: &FsNotifyCallback,
    last: &mut std::collections::HashMap<PathBuf, std::time::Instant>,
    pending: &mut std::collections::HashMap<PathBuf, std::time::Instant>,
) {
    if pending.is_empty() {
        return;
    }
    let now = std::time::Instant::now();
    let ready: Vec<PathBuf> = pending
        .iter()
        .filter(|(_, due)| now >= **due)
        .map(|(p, _)| p.clone())
        .collect();
    for dir in ready {
        pending.remove(&dir);
        notify(&dir);
        last.insert(dir, now);
    }
}
