/// Single source of truth for KoraFS version, build metadata, and User-Agent.
pub const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const APP_VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
pub const USER_AGENT: &str = concat!("KoraFS/", env!("CARGO_PKG_VERSION"));

pub fn app_version() -> &'static str {
    match option_env!("KORAFS_VERSION") {
        Some(v) if v.starts_with('v') => v,
        _ => APP_VERSION,
    }
}

pub fn git_sha() -> &'static str {
    option_env!("KORAFS_GIT_SHA")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("unknown")
}

pub fn build_time() -> &'static str {
    option_env!("KORAFS_BUILD_TIME")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("unknown")
}

pub fn build_target() -> &'static str {
    option_env!("KORAFS_BUILD_TARGET")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(std::env::consts::ARCH)
}

pub fn version_summary() -> &'static str {
    static SUMMARY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SUMMARY.get_or_init(|| {
        format!(
            "{} (commit={}, built_at={}, target={})",
            app_version(),
            git_sha(),
            build_time(),
            build_target()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_info_constants_stay_consistent() {
        assert_eq!(APP_VERSION, format!("v{PKG_VERSION}"));
        assert_eq!(USER_AGENT, format!("KoraFS/{PKG_VERSION}"));
        assert!(app_version().starts_with('v'));
        assert!(version_summary().contains(app_version()));
    }
}
