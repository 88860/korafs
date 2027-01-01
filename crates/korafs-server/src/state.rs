use axum::extract::FromRef;
use dashmap::DashMap;
use korafs_core::{config::Config, context::CoreState, sandbox::MountTable};
use korafs_downloader::hub::DownloaderHub;
use korafs_fs::webdav::WebDavManager;
use korafs_media::{hls::HlsManager, subtitle::SubtitleManager, thumb::ThumbManager};
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) core: CoreState,
    pub(crate) hls: Arc<HlsManager>,
    pub(crate) thumbs: Arc<ThumbManager>,
    pub(crate) webdav: Arc<WebDavManager>,
    pub(crate) subtitles: Arc<SubtitleManager>,
    pub(crate) downloaders: Arc<DownloaderHub>,
    pub(crate) tls: Arc<crate::tls::TlsManager>,
}

impl AppState {
    pub(crate) fn new(config: Arc<Config>, config_path: PathBuf, db: SqlitePool) -> Self {
        let core = CoreState {
            mounts: Arc::new(MountTable::from_config(&config.mounts)),
            config: config.clone(),
            config_path,
            live_config: Arc::new(RwLock::new((*config).clone())),
            db,
            dl_dedup: Arc::new(DashMap::new()),
            task_tokens: Arc::new(DashMap::new()),
            login_limiter: Arc::new(DashMap::new()),
            link_limiter: Arc::new(DashMap::new()),
            auth_cache: Arc::new(DashMap::new()),
            auth_cache_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_media_stream_at: Arc::new(std::sync::atomic::AtomicI64::new(0)),
            fs_events: tokio::sync::broadcast::channel::<String>(256).0,
            shutdown_token: tokio_util::sync::CancellationToken::new(),
        };
        Self {
            hls: Arc::new(HlsManager::new(config.media.clone())),
            thumbs: Arc::new(ThumbManager::new(config.media.clone())),
            webdav: Arc::new(WebDavManager::new()),
            subtitles: Arc::new(SubtitleManager::new(&config.subtitles)),
            downloaders: Arc::new(DownloaderHub::new(&config.downloaders)),
            tls: Arc::new(crate::tls::TlsManager::new()),
            core,
        }
    }
}

impl FromRef<AppState> for CoreState {
    fn from_ref(s: &AppState) -> Self {
        s.core.clone()
    }
}
impl FromRef<AppState> for Arc<HlsManager> {
    fn from_ref(s: &AppState) -> Self {
        s.hls.clone()
    }
}
impl FromRef<AppState> for Arc<ThumbManager> {
    fn from_ref(s: &AppState) -> Self {
        s.thumbs.clone()
    }
}
impl FromRef<AppState> for Arc<WebDavManager> {
    fn from_ref(s: &AppState) -> Self {
        s.webdav.clone()
    }
}
impl FromRef<AppState> for Arc<SubtitleManager> {
    fn from_ref(s: &AppState) -> Self {
        s.subtitles.clone()
    }
}
impl FromRef<AppState> for Arc<DownloaderHub> {
    fn from_ref(s: &AppState) -> Self {
        s.downloaders.clone()
    }
}

impl FromRef<AppState> for Arc<crate::tls::TlsManager> {
    fn from_ref(s: &AppState) -> Self {
        s.tls.clone()
    }
}
