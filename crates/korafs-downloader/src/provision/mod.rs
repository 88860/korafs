mod detect;
mod install;
mod lifecycle;
mod status;

use serde::Serialize;
use std::sync::OnceLock;
use std::time::Duration;

const USER_AGENT: &str = korafs_core::build_info::USER_AGENT;

pub(super) fn http_probe_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(500))
            .timeout(Duration::from_millis(800))
            .no_proxy()
            .build()
            .unwrap_or_default()
    })
}

pub(super) fn http_api_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(12))
            .user_agent(USER_AGENT)
            .build()
            .unwrap_or_default()
    })
}

pub(super) fn http_no_redir_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(USER_AGENT)
            .build()
            .unwrap_or_default()
    })
}

pub(super) fn http_download_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(120))
            .user_agent(USER_AGENT)
            .build()
            .unwrap_or_default()
    })
}

#[cfg(test)]
use detect::{detect_install_method, InstallMethod};
pub(crate) use detect::state_root;
pub use install::{fetch_latest_versions, prepare_xunlei_dsm_env_if_root};
#[cfg(test)]
use install::matches_xunlei_asset_name;
pub use lifecycle::{
    apply_and_provision_enabled, auto_provision_enabled, cleanup_orphan_torrent_metadata,
    install_and_enable_engine, uninstall_all_engines_cli_with_homes, uninstall_engine,
    update_engine,
};
pub use status::{inspect_single_status, inspect_statuses, is_dir_writable};
pub(crate) use status::resolve_writable_save_path;

#[derive(Debug, Clone, Serialize)]
pub struct DownloaderRuntimeStatus {
    pub engine: String,
    pub enabled: bool,
    pub installed: bool,
    pub install_method: String,
    pub binary_path: Option<String>,
    pub running: bool,
    pub connected: bool,
    pub version: Option<String>,
    pub installed_version: Option<String>,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub save_path: String,
    pub auto_trackers: bool,
    pub loopback_only: bool,
    pub dual_stack: bool,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloaderVersionInfo {
    pub engine: String,
    pub installed_version: Option<String>,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub release_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateEngineResult {
    pub engine: String,
    pub ok: bool,
    pub old_version: Option<String>,
    pub new_version: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProvisionResult {
    pub engine: String,
    pub ok: bool,
    pub installed: bool,
    pub started: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UninstallEngineResult {
    pub engine: String,
    pub ok: bool,
    pub message: String,
    pub removed_items: Vec<String>,
}


#[cfg(test)]
mod tests {
    use super::*;
    use super::detect::{extract_semver_str, parse_semver_tuple};
    use super::lifecycle::prune_orphan_meta_dir;

    #[test]
    fn test_matches_xunlei_release_assets() {
        assert!(matches_xunlei_asset_name("xlp-amd64.tar.gz", "amd64"));
        assert!(matches_xunlei_asset_name("xlp-arm64.tar.gz", "arm64"));
        assert!(!matches_xunlei_asset_name("xlp-amd64.tar.gz", "arm64"));
        assert!(!matches_xunlei_asset_name("xlp-amd64.tar.gz.sha256", "amd64"));
        assert!(!matches_xunlei_asset_name("xlp-darwin-amd64.tar.gz", "amd64"));
    }

    #[test]
    fn test_detect_install_method_variants() {
        assert_eq!(detect_install_method(None, false), InstallMethod::NotInstalled);
        assert_eq!(detect_install_method(None, true), InstallMethod::ExternalService);
        let tmp = std::env::temp_dir().join("korafs_fake_static_qb");
        let _ = std::fs::write(&tmp, b"#!/bin/sh\n");
        let m = detect_install_method(Some(&tmp.to_string_lossy()), false);
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(m, InstallMethod::StaticBinary(tmp));
    }

    #[test]
    fn test_extract_semver_and_compare() {
        assert_eq!(extract_semver_str("qBittorrent v5.0.3"), Some("5.0.3".into()));
        assert_eq!(extract_semver_str("aria2 version 1.37.0"), Some("1.37.0".into()));
        assert!(parse_semver_tuple("5.0.3") > parse_semver_tuple("4.6.7"));
    }

    #[test]
    fn prune_orphan_meta_dir_keeps_live_and_recent_files() {
        let dir = std::env::temp_dir().join(format!("korafs_orphan_meta_test_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let live_hash = "0123456789abcdef0123456789abcdef01234567";
        let dead_hash = "fedcba9876543210fedcba9876543210fedcba98";
        let live_file = dir.join(format!("{live_hash}.torrent"));
        let dead_file = dir.join(format!("{dead_hash}.torrent"));
        let dead_fr = dir.join(format!("{dead_hash}.fastresume"));
        let user_file = dir.join("keep.txt");
        std::fs::write(&live_file, b"live").unwrap();
        std::fs::write(&dead_file, b"dead").unwrap();
        std::fs::write(&dead_fr, b"dead_fr").unwrap();
        std::fs::write(&user_file, b"keep").unwrap();

        let mut live = std::collections::HashSet::new();
        live.insert(live_hash.to_string());

        // min_age_secs = 600: brand new dead files must NOT be deleted yet (protects in-flight adds)
        assert_eq!(prune_orphan_meta_dir(&dir, &live, &["torrent", "fastresume"], 600), 0);
        assert!(dead_file.exists());

        // min_age_secs = 0: stale orphan torrent/fastresume are deleted, live hash & non-meta files are kept
        assert_eq!(prune_orphan_meta_dir(&dir, &live, &["torrent", "fastresume"], 0), 2);
        assert!(live_file.exists());
        assert!(user_file.exists());
        assert!(!dead_file.exists());
        assert!(!dead_fr.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_orphan_xunlei_bt_dir_removes_stale_and_empty_dir() {
        use super::lifecycle::prune_orphan_xunlei_bt_dir;

        let root = std::env::temp_dir().join(format!("korafs_xl_bt_test_{}", uuid::Uuid::new_v4().simple()));
        let bt_dir = root.join(".bt");
        std::fs::create_dir_all(&bt_dir).unwrap();

        let make_tor = |name: &str| {
            format!("d4:infod6:lengthi100e4:name{}:{name}12:piece lengthi16384e6:pieces20:01234567890123456789ee", name.len())
                .into_bytes()
        };
        let stale_bytes = make_tor("stale.iso");
        let (stale_ih, _) = crate::torrent::extract_torrent_info(&stale_bytes, "a.torrent").unwrap();
        let live_bytes = make_tor("live.iso");
        let (live_ih, _) = crate::torrent::extract_torrent_info(&live_bytes, "b.torrent").unwrap();

        let stale_path = bt_dir.join("aaa111.torrent");
        let live_path = bt_dir.join("bbb222.torrent");
        std::fs::write(&stale_path, &stale_bytes).unwrap();
        std::fs::write(&live_path, &live_bytes).unwrap();

        let mut live_hashes = std::collections::HashSet::new();
        live_hashes.insert(live_ih);
        let live_names = std::collections::HashSet::new();

        // Respects min_age_secs
        assert_eq!(prune_orphan_xunlei_bt_dir(&bt_dir, &live_hashes, &live_names, 600), 0);
        assert!(stale_path.exists());
        // Deletes stale while keeping live
        assert_eq!(prune_orphan_xunlei_bt_dir(&bt_dir, &live_hashes, &live_names, 0), 1);
        assert!(!stale_path.exists());
        assert!(live_path.exists());
        assert!(bt_dir.exists());

        // Once live hash is gone, stale file and empty .bt directory are pruned
        assert_ne!(stale_ih, "");
        live_hashes.clear();
        assert_eq!(prune_orphan_xunlei_bt_dir(&bt_dir, &live_hashes, &live_names, 0), 1);
        assert!(!bt_dir.exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
