use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    pub server: ServerConfig,
    pub auth: AuthConfig,
    pub mounts: Vec<MountConfig>,
    #[serde(default)]
    pub media: MediaConfig,
    #[serde(default)]
    pub subtitles: SubtitlesConfig,
    #[serde(default)]
    pub office: OfficeConfig,
    #[serde(default)]
    pub downloaders: DownloadersConfig,
    #[serde(default)]
    pub webdav: WebDavConfig,
    #[serde(default)]
    pub ui: UiConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WebDavConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_webdav_port")]
    pub port: u16,
    #[serde(default)]
    pub root_dir: String,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default = "default_webdav_user")]
    pub username: String,
    #[serde(default)]
    pub password: String,
}
fn default_webdav_port() -> u16 { 4918 }
fn default_webdav_user() -> String { "webdav".into() }

impl Default for WebDavConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: default_webdav_port(),
            root_dir: String::new(),
            readonly: false,
            username: default_webdav_user(),
            password: String::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UiConfig {
    #[serde(default = "default_ui_lang")]
    pub language: String,
    #[serde(default = "default_site_title")]
    pub site_title: String,
    #[serde(default = "default_theme_mode")]
    pub default_theme: String,
    /// 内置完整主题预设：carbon_dark | porcelain_light | obsidian_ember | slate_mist | graphite_indigo | warm_linen | custom
    #[serde(default = "default_theme_preset")]
    pub theme_preset: String,
    /// 登录卡片视觉风格：centered | floating | card | minimal
    #[serde(default)]
    pub login_style: String,
    #[serde(default = "default_accent_color")]
    pub accent_color: String,
    #[serde(default)]
    pub bg_color: String,
    #[serde(default)]
    pub surface_color: String,
    #[serde(default)]
    pub bg_pattern: String,
    #[serde(default)]
    pub bg_custom: String,
    #[serde(default = "default_glass_opacity")]
    pub glass_opacity: u8,
    #[serde(default = "default_icon_pack")]
    pub icon_pack: String,
    #[serde(default)]
    pub site_icon_url: String,
    #[serde(default = "default_site_title")]
    pub login_title: String,
    #[serde(default = "default_login_subtitle")]
    pub login_subtitle: String,
    #[serde(default)]
    pub login_notice: String,
    #[serde(default = "default_login_button")]
    pub login_button_text: String,
}

fn default_ui_lang() -> String { "zh-cn".into() }
fn default_site_title() -> String { "KoraFS".into() }
fn default_theme_mode() -> String { "dark".into() }
fn default_theme_preset() -> String { "carbon_dark".into() }
fn default_accent_color() -> String { "#0a84ff".into() }
fn default_glass_opacity() -> u8 { 68 }
fn default_icon_pack() -> String { "folded".into() }
fn default_login_subtitle() -> String { String::new() }
fn default_login_button() -> String { String::new() }

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            language: default_ui_lang(),
            site_title: default_site_title(),
            default_theme: default_theme_mode(),
            theme_preset: default_theme_preset(),
            login_style: String::new(),
            accent_color: default_accent_color(),
            bg_color: String::new(),
            surface_color: String::new(),
            bg_pattern: String::new(),
            bg_custom: String::new(),
            glass_opacity: default_glass_opacity(),
            icon_pack: default_icon_pack(),
            site_icon_url: String::new(),
            login_title: default_site_title(),
            login_subtitle: default_login_subtitle(),
            login_notice: String::new(),
            login_button_text: default_login_button(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TlsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_tls_cert_path")]
    pub cert_path: String,
    #[serde(default = "default_tls_key_path")]
    pub key_path: String,
    #[serde(default = "default_https_port")]
    pub https_port: u16,
    #[serde(default)]
    pub redirect_http: bool,
}

fn default_tls_cert_path() -> String { "./data/tls/cert.pem".into() }
fn default_tls_key_path() -> String { "./data/tls/key.pem".into() }
fn default_https_port() -> u16 { 8443 }

impl Default for TlsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cert_path: default_tls_cert_path(),
            key_path: default_tls_key_path(),
            https_port: default_https_port(),
            redirect_http: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerConfig {
    pub listen: String,
    pub db_path: String,
    #[serde(default)]
    pub use_x_accel: bool,
    #[serde(default)]
    pub tls: TlsConfig,
    /// 受信任反向代理 IP/CIDR 列表（留空时仅信任本机回环 127.0.0.1 / ::1）
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AuthConfig {
    pub jwt_secret: String,
    pub share_hmac_secret: String,
    #[serde(default = "default_token_ttl")]
    pub token_ttl_hours: u64,
}
fn default_token_ttl() -> u64 { 168 }

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    #[serde(default = "default_nginx_prefix")]
    pub nginx_internal_prefix: String,
    #[serde(default)]
    pub readonly: bool,
}
fn default_nginx_prefix() -> String { "/_internal/root".into() }

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MediaConfig {
    #[serde(default = "default_ffmpeg")]
    pub ffmpeg_bin: String,
    #[serde(default = "default_ffprobe")]
    pub ffprobe_bin: String,
    #[serde(default = "default_hwaccel")]
    pub hwaccel: String,
    #[serde(default = "default_hls_tmp")]
    pub hls_tmp_dir: PathBuf,
    #[serde(default = "default_hls_timeout")]
    pub hls_idle_timeout_sec: u64,
    #[serde(default = "default_workers")]
    pub probe_workers: usize,
    #[serde(default = "default_thumbs_dir")]
    pub thumbs_dir: PathBuf,
    #[serde(default = "default_thumb_workers")]
    pub thumb_workers: usize,
    #[serde(default = "default_sevenzip")]
    pub sevenzip_bin: String,
    #[serde(default = "default_max_extract_gb")]
    pub max_extract_gb: u64,
}
fn default_ffmpeg() -> String { "ffmpeg".into() }
fn default_ffprobe() -> String { "ffprobe".into() }
fn default_hwaccel() -> String { "auto".into() }
fn default_hls_tmp() -> PathBuf { PathBuf::from("/dev/shm/korafs-hls") }
fn default_hls_timeout() -> u64 { 30 }
fn default_workers() -> usize { 2 }
fn default_thumb_workers() -> usize { 4 }
fn default_thumbs_dir() -> PathBuf { PathBuf::from("./data/thumbs") }
fn default_sevenzip() -> String { "7z".into() }
fn default_max_extract_gb() -> u64 { 50 }

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            ffmpeg_bin: default_ffmpeg(),
            ffprobe_bin: default_ffprobe(),
            hwaccel: default_hwaccel(),
            hls_tmp_dir: default_hls_tmp(),
            hls_idle_timeout_sec: default_hls_timeout(),
            probe_workers: default_workers(),
            thumbs_dir: default_thumbs_dir(),
            thumb_workers: default_thumb_workers(),
            sevenzip_bin: default_sevenzip(),
            max_extract_gb: default_max_extract_gb(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct SubtitlesConfig {
    #[serde(default)]
    pub auto_save_beside_video: bool,
    #[serde(default)]
    pub providers: Vec<SubtitleProviderConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SubtitleProviderConfig {
    LocalRepo { name: String, path: PathBuf },
    Opensubtitles { name: String, #[serde(default)] api_key: String },
    Subdl { name: String, #[serde(default)] api_key: String },
    Assrt { name: String, #[serde(default)] token: String },
    Shooter { name: String },
    Subtitlecat { name: String },
    Subhd { name: String },
    CustomHttp {
        name: String,
        endpoint: String,
        #[serde(default = "default_timeout")]
        timeout_sec: u64,
    },
}
fn default_timeout() -> u64 { 10 }

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct OfficeConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub jwt_secret: String,
}

fn default_true() -> bool { true }

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct DownloadersConfig {
    #[serde(default)]
    pub qbittorrent: QbConfig,
    #[serde(default)]
    pub aria2: Aria2Config,
    #[serde(default)]
    pub transmission: TransmissionConfig,
    #[serde(default)]
    pub xunlei: XunleiConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct QbConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub save_path: String,
    #[serde(default = "default_true")]
    pub auto_trackers: bool,
}

impl Default for QbConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            username: String::new(),
            password: String::new(),
            save_path: String::new(),
            auto_trackers: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Aria2Config {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rpc_url: String,
    #[serde(default)]
    pub secret: String,
    #[serde(default)]
    pub save_path: String,
    #[serde(default = "default_true")]
    pub auto_trackers: bool,
}

impl Default for Aria2Config {
    fn default() -> Self {
        Self {
            enabled: false,
            rpc_url: String::new(),
            secret: String::new(),
            save_path: String::new(),
            auto_trackers: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TransmissionConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rpc_url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub save_path: String,
    #[serde(default = "default_true")]
    pub auto_trackers: bool,
}

impl Default for TransmissionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            rpc_url: String::new(),
            username: String::new(),
            password: String::new(),
            save_path: String::new(),
            auto_trackers: true,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct XunleiConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub save_path: String,
    #[serde(default)]
    pub account: String,
}

impl Config {
    pub fn default_local() -> Self {
        let default_dir = PathBuf::from("./data/files");
        let _ = std::fs::create_dir_all(&default_dir);
        let s1 = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        let s2 = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        Self {
            server: ServerConfig {
                // 默认仅监听本机回环 127.0.0.1:8090，不默认暴露对公 Web 端口
                listen: "127.0.0.1:8090".into(),
                db_path: "./data/korafs.db".into(),
                use_x_accel: false,
                tls: TlsConfig::default(),
                trusted_proxies: Vec::new(),
            },
            auth: AuthConfig {
                jwt_secret: s1,
                share_hmac_secret: s2,
                token_ttl_hours: default_token_ttl(),
            },
            mounts: vec![MountConfig {
                name: "root".into(),
                path: default_dir,
                nginx_internal_prefix: default_nginx_prefix(),
                readonly: false,
            }],
            media: MediaConfig {
                ffmpeg_bin: default_ffmpeg(),
                ffprobe_bin: default_ffprobe(),
                hwaccel: default_hwaccel(),
                hls_tmp_dir: default_hls_tmp(),
                hls_idle_timeout_sec: default_hls_timeout(),
                probe_workers: default_workers(),
                thumbs_dir: default_thumbs_dir(),
                thumb_workers: default_thumb_workers(),
                sevenzip_bin: default_sevenzip(),
                max_extract_gb: default_max_extract_gb(),
            },
            subtitles: SubtitlesConfig::default(),
            office: OfficeConfig::default(),
            downloaders: DownloadersConfig::default(),
            webdav: WebDavConfig::default(),
            ui: UiConfig::default(),
        }
    }

    pub fn load_or_init(path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let p = std::path::Path::new(path);
        if p.exists() {
            return Self::load(path);
        }
        if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        let cfg = Self::default_local();
        let _ = cfg.save(p);
        Ok(cfg)
    }

    /// 仅供卸载流程读取配置路径与挂载信息（跳过密钥强度校验，避免占位密钥导致卸载跳过清理）
    pub fn load_raw_for_uninstall(path: &std::path::Path) -> Option<Self> {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_yaml::from_str(&raw).ok())
    }

    pub fn load(path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let content = std::fs::read_to_string(path)?;
        let cfg: Self = serde_yaml::from_str(&content)?;
        let is_placeholder = |s: &str| {
            let low = s.trim().to_ascii_lowercase();
            low.starts_with("change_me") || low.starts_with("replace_with_")
        };
        if cfg.auth.jwt_secret.len() < 16
            || cfg.auth.share_hmac_secret.len() < 16
            || is_placeholder(&cfg.auth.jwt_secret)
            || is_placeholder(&cfg.auth.share_hmac_secret)
            || cfg.auth.jwt_secret == cfg.auth.share_hmac_secret
        {
            return Err("auth.jwt_secret and auth.share_hmac_secret must be distinct strong random secrets (>= 16 chars, not placeholder)".into());
        }
        if cfg.auth.jwt_secret.len() < 32 || cfg.auth.share_hmac_secret.len() < 32 {
            tracing::warn!("SEC-04: auth.jwt_secret / share_hmac_secret shorter than 32 chars; consider rotating to 64-hex random secrets");
        }
        if cfg.office.enabled
            && (is_placeholder(&cfg.office.jwt_secret) || cfg.office.jwt_secret.trim().len() < 32)
        {
            return Err("office.jwt_secret must be a strong secret (>= 32 chars, not placeholder) when OnlyOffice is enabled".into());
        }
        Ok(cfg)
    }

    pub fn save(&self, path: &std::path::Path) -> Result<(), String> {
        use std::io::Write;
        let yaml = serde_yaml::to_string(self).map_err(|e| e.to_string())?;
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.yaml");
        let tmp = path.with_file_name(format!(".{fname}.tmp.{}", uuid::Uuid::new_v4().simple()));
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp).map_err(|e| e.to_string())?;
        f.write_all(yaml.as_bytes()).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })?;
        f.sync_all().map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })?;
        drop(f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
    }
}
