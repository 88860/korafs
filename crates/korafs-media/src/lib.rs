pub mod decision;
pub mod hls;
pub mod hwaccel;
pub mod probe;
pub mod subtitle;
pub mod thumb;
mod watcher;

#[derive(Clone, Copy)]
pub(crate) enum SubprocessPriority {
    BackgroundIdle,
    ForegroundLow,
    TranscodeSoft,
}

/// 在 Linux 子进程 fork 后 exec 前下调 CPU nice 与磁盘 I/O 调度优先级（异步信号安全，容器无权时静默降级）
pub(crate) fn apply_subprocess_priority(
    cmd: &mut tokio::process::Command,
    prio: SubprocessPriority,
) {
    #[cfg(target_os = "linux")]
    {
        let (nice_val, ioprio_val): (libc::c_int, Option<libc::c_long>) = match prio {
            SubprocessPriority::BackgroundIdle => (15, Some(3 << 13)),
            SubprocessPriority::ForegroundLow => (10, Some((2 << 13) | 7)),
            SubprocessPriority::TranscodeSoft => (2, None),
        };
        unsafe {
            cmd.pre_exec(move || {
                let _ = libc::setpriority(libc::PRIO_PROCESS, 0, nice_val);
                if let Some(ioprio) = ioprio_val {
                    const WHO_PROC: libc::c_long = 1;
                    const SELF_PID: libc::c_long = 0;
                    let _ = libc::syscall(libc::SYS_ioprio_set, WHO_PROC, SELF_PID, ioprio);
                }
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (cmd, prio);
    }
}
