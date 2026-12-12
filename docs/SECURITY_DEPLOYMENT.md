# KoraFS 生产环境安全部署与交付清单

本清单面向客户生产环境交付，用于确保服务在公网或企业内网部署时的传输安全、凭据强度、最小权限隔离与数据可恢复性。

## 1. 强制启用 HTTPS（TLS 1.2 / 1.3）
- 请勿将 KoraFS HTTP 监听端口直接暴露在公网，应通过 Nginx / Caddy / Traefik 等反向代理终结 TLS 证书。
- 在反向代理层启用 `Strict-Transport-Security`（HSTS），并将 HTTP 80 端口统一 301 重定向至 HTTPS 443。
- 仅在反向代理可信链路中透传 `X-Real-IP`、`X-Forwarded-For`、`X-Forwarded-Proto`，并禁止外部客户端直接访问后端监听端口。

## 2. 替换强随机密钥与初始密码
- 首次部署前，务必在 `config.yaml` 中为 `auth.jwt_secret`、`auth.share_hmac_secret`（以及启用 OnlyOffice 时的 `office.jwt_secret`）生成至少 32 字节（64 位十六进制）的独立高熵随机密钥，例如：
  ```bash
  openssl rand -hex 32
  ```
- 首次启动后立即修改默认管理员密码（建议长度 >= 12 位，包含大小写字母、数字与符号）。修改密码后，系统会自动使该账号所有历史 JWT 会话立即失效。
- 为不同使用者创建独立的受限账号，按需配置专属 `root_dir` 与 `readonly` 权限，避免多人共用管理员账号。

## 3. 宿主机最小权限与网络隔离
- 使用独立低权限系统用户（如 `korafs`）运行服务进程，勿使用 `root` 运行。
- 限制 `config.yaml` 与 SQLite 数据库文件权限为 `0600`（仅服务运行用户可读可写）：
  ```bash
  chmod 600 config.yaml data/korafs.db
  ```
- 若启用 qBittorrent、aria2 或 WebDAV：
  - 将 qBittorrent WebUI 与 aria2 RPC 仅绑定在 `127.0.0.1` 或内网受控地址，切勿直接对公网开放；
  - 若启用 WebDAV，建议通过反向代理套用 HTTPS，并配置独立强密码与最小范围挂载目录。

## 4. 交付前与运维期安全自检
- 每次升级或变更配置前，可直接在源码目录运行内置防御性安全单元测试与静态检查：
  ```bash
  cargo test --workspace
  cargo clippy --workspace --all-targets -- -D warnings
  ```
- 定期备份 `data/korafs.db` 与 `config.yaml`，并定期在生产前环境中对照 OWASP ASVS / Testing Guide 委托具备资质的第三方安全团队开展独立渗透评估。
