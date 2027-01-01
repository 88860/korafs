use clap::Parser;
use korafs_core::config::Config;
use std::net::SocketAddr;

#[derive(Parser, Debug)]
#[command(
    name = "korafs",
    version = korafs_core::build_info::PKG_VERSION,
    long_version = korafs_core::build_info::version_summary(),
    about = "KoraFS File, Media, WebDAV & Download Server"
)]
pub(crate) struct Cli {
    /// Path to YAML configuration file (auto-initialized with loopback 127.0.0.1:8090 if missing)
    #[arg(short, long, default_value = "config.yaml")]
    pub(crate) config: String,
    /// Expose Web UI on all network interfaces; defaults to loopback 127.0.0.1
    #[arg(long)]
    pub(crate) public: bool,
    /// Override Web listening port (e.g. 9999)
    #[arg(short = 'p', long)]
    pub(crate) port: Option<u16>,
    /// Override full listen address (e.g. [::]:9999, 0.0.0.0:9999, or 127.0.0.1:8090)
    #[arg(short = 'l', long)]
    pub(crate) listen: Option<String>,
    /// Override managed root directory path (e.g. /mnt/data)
    #[arg(short = 'd', long = "dir")]
    pub(crate) dir: Option<String>,
    /// Configure administrator username and start server
    #[arg(short = 'u', long)]
    pub(crate) username: Option<String>,
    /// Configure administrator password
    #[arg(short = 'P', long)]
    pub(crate) password: Option<String>,
    /// Initialize administrator account and exit immediately
    #[arg(long)]
    pub(crate) init_admin: Option<String>,
    /// Cleanly uninstall KoraFS only (keeps installed downloaders & user storage files)
    #[arg(long)]
    pub(crate) uninstall: bool,
    /// Cleanly uninstall KoraFS AND all 4 downloaders with zero residue (keeps user storage files)
    #[arg(long)]
    pub(crate) uninstall_all: bool,
    /// Combine with --uninstall to also uninstall all 4 downloaders
    #[arg(long)]
    pub(crate) with_downloaders: bool,
    /// Skip interactive confirmation prompt when uninstalling
    #[arg(short = 'y', long)]
    pub(crate) yes: bool,
    /// Run the storage ownership guard as root for ACCOUNT (managed by korafs-owner.service)
    #[arg(long, value_name = "ACCOUNT", hide = true)]
    pub(crate) own_storage: Option<String>,
    /// Safely tighten runtime config/database/TLS key ownership and modes without following symlinks
    #[arg(long, value_name = "ACCOUNT", hide = true)]
    pub(crate) secure_runtime: Option<String>,
    /// Emergency switch: disable native HTTPS (TLS) in config and boot in HTTP mode
    #[arg(long)]
    pub(crate) disable_tls: bool,
}

pub(crate) fn generate_random_password(len: usize) -> String {
    const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    const LIMIT: usize = 256 - (256 % CHARSET.len());
    let mut out = String::with_capacity(len);
    while out.len() < len {
        for &b in uuid::Uuid::new_v4().as_bytes() {
            if out.len() >= len {
                break;
            }
            if (b as usize) < LIMIT {
                out.push(CHARSET[(b as usize) % CHARSET.len()] as char);
            }
        }
    }
    out
}

pub(crate) fn parse_init_admin_spec(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let Some((u, p)) = trimmed.split_once(':') {
        let u = u.trim();
        let p = p.trim();
        if !u.is_empty() && !p.is_empty() {
            return (u.to_string(), Some(p.to_string()));
        }
    }
    (trimmed.to_string(), None)
}

pub(crate) async fn upsert_admin(
    pool: &sqlx::SqlitePool,
    username: &str,
    password: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let hash = korafs_auth::password::hash_password(password)?;
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO users (username, password_hash, role, root_dir, readonly, allow_hidden, created_at) VALUES (?1,?2,'admin','',0,1,?3)
         ON CONFLICT(username) DO UPDATE SET password_hash=excluded.password_hash, role='admin', root_dir='', readonly=0, allow_hidden=1",
    )
    .bind(username)
    .bind(&hash)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) fn print_startup_summary(
    cfg: &Config,
    config_path: &str,
    bound_addr: SocketAddr,
    is_dual_stack: bool,
    admin_cred: Option<(&str, &str, bool)>,
) {
    let port = bound_addr.port();
    let mode_label = if is_dual_stack {
        "公开网络监听"
    } else if bound_addr.ip().is_loopback() {
        "仅本机回环（推荐配合 Nginx/Caddy 反代）"
    } else {
        "公开网络监听"
    };
    let access_url = if is_dual_stack {
        format!("http://[::]:{port}  /  http://<服务器IP>:{port}")
    } else {
        format!("http://{bound_addr}")
    };
    let root_dir = cfg
        .mounts
        .first()
        .map(|m| m.path.display().to_string())
        .unwrap_or_else(|| "./data/files".into());

    let qb = &cfg.downloaders.qbittorrent;
    let qb_line = if qb.enabled && !qb.url.trim().is_empty() {
        format!(
            "已启用 | 地址: {} | 账号: {} | 密码: {} | 保存目录: {}",
            qb.url.trim(),
            if qb.username.trim().is_empty() {
                "(免密/本地)"
            } else {
                qb.username.trim()
            },
            if qb.password.trim().is_empty() {
                "(空/本地免密)"
            } else {
                "(已设置)"
            },
            if qb.save_path.trim().is_empty() {
                "(默认)"
            } else {
                qb.save_path.trim()
            }
        )
    } else if qb.enabled {
        "已开启但未配置地址（请在 设置 → 下载器调用设置 中填写）".into()
    } else {
        "未启用".into()
    };

    let aria = &cfg.downloaders.aria2;
    let aria_line = if aria.enabled && !aria.rpc_url.trim().is_empty() {
        format!(
            "已启用 | RPC: {} | 密钥: {} | 保存目录: {}",
            aria.rpc_url.trim(),
            if aria.secret.trim().is_empty() {
                "(无)"
            } else {
                "(已设置)"
            },
            if aria.save_path.trim().is_empty() {
                "(默认)"
            } else {
                aria.save_path.trim()
            }
        )
    } else if aria.enabled {
        "已开启但未配置 RPC 地址（请在 设置 → 下载器调用设置 中填写）".into()
    } else {
        "未启用".into()
    };

    let webdav_line = if cfg.webdav.enabled {
        format!(
            "已启用 | 端口: {} | 账号: {} | 密码: {} | 目录: {} | 模式: {}",
            cfg.webdav.port,
            cfg.webdav.username.trim(),
            if cfg.webdav.password.trim().is_empty() {
                "(未设置)"
            } else {
                "(已设置)"
            },
            if cfg.webdav.root_dir.trim().is_empty() {
                root_dir.as_str()
            } else {
                cfg.webdav.root_dir.trim()
            },
            if cfg.webdav.readonly { "只读" } else { "读写" }
        )
    } else {
        "未启用".into()
    };

    println!("\n============================================================");
    println!("  KoraFS {} 启动成功", korafs_core::build_info::app_version());
    println!("------------------------------------------------------------");
    println!("  监听模式 : {mode_label}");
    println!("  访问地址 : {access_url}");
    println!("  监听端口 : {port}");
    println!("  托管目录 : {root_dir}");
    println!("  配置文件 : {config_path}");
    if let Some((user, pass, is_random)) = admin_cred {
        if is_random {
            println!(
                "  管理员   : {user}  |  随机密码: {pass}  (请妥善保存，可登录后修改)"
            );
        } else {
            println!("  管理员   : {user}  |  密码: (已通过命令行参数配置，省略明文输出)");
        }
    } else {
        println!("  管理员   : 使用现有数据库账号登录");
    }
    println!("------------------------------------------------------------");
    let tr = &cfg.downloaders.transmission;
    let tr_line = if tr.enabled && !tr.rpc_url.trim().is_empty() {
        format!(
            "已启用 | RPC: {} | 保存目录: {}",
            tr.rpc_url.trim(),
            if tr.save_path.trim().is_empty() {
                root_dir.as_str()
            } else {
                tr.save_path.trim()
            }
        )
    } else if tr.enabled {
        "已开启（待应用自动配置）".into()
    } else {
        "未启用".into()
    };
    let xl = &cfg.downloaders.xunlei;
    let xl_line = if xl.enabled && !xl.url.trim().is_empty() {
        format!(
            "已启用 | 本机地址: {} | 保存目录: {}",
            xl.url.trim(),
            if xl.save_path.trim().is_empty() {
                root_dir.as_str()
            } else {
                xl.save_path.trim()
            }
        )
    } else if xl.enabled {
        "已开启（待应用自动配置）".into()
    } else {
        "未启用".into()
    };
    println!("  qBittorrent : {qb_line}");
    println!("  aria2       : {aria_line}");
    println!("  Transmission: {tr_line}");
    println!("  迅雷    : {xl_line}");
    println!("  WebDAV      : {webdav_line}");
    println!("============================================================\n");
}

#[cfg(test)]
mod tests {
    use super::parse_init_admin_spec;

    #[test]
    fn supports_user_colon_pass_and_plain_user() {
        assert_eq!(
            parse_init_admin_spec("admin:ExamplePass123"),
            ("admin".to_string(), Some("ExamplePass123".to_string()))
        );
        assert_eq!(
            parse_init_admin_spec("admin:p:a:s:s"),
            ("admin".to_string(), Some("p:a:s:s".to_string()))
        );
        assert_eq!(
            parse_init_admin_spec("admin"),
            ("admin".to_string(), None)
        );
    }
}
