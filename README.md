<div align="center">

# KoraFS

**自托管单文件私有云盘 — 文件管理、在线音视频、文档预览编辑、WebDAV 与离线下载**

[![Release](https://img.shields.io/github/v/release/88860/korafs?style=flat-square&color=2563eb)](https://github.com/88860/korafs/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/88860/korafs/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/88860/korafs/actions/workflows/ci.yml)
[![Version](https://img.shields.io/badge/Version-1.0.0-16a34a?style=flat-square)](https://github.com/88860/korafs/releases/tag/v1.0.0)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![Svelte](https://img.shields.io/badge/Svelte-5-ff3e00?style=flat-square&logo=svelte)](https://svelte.dev/)
[![Platform](https://img.shields.io/badge/Platform-Linux%20amd64-111827?style=flat-square&logo=linux)](https://github.com/88860/korafs/releases)
[![License](https://img.shields.io/github/license/88860/korafs?style=flat-square)](LICENSE)

[简体中文](README.md) · [English](README_EN.md) · [架构文档](ARCHITECTURE.md) · [工程边界](BOUNDARIES.md)

</div>

KoraFS 是一款面向 VPS、家用服务器与 NAS 的单文件自托管私有云盘。前后端打包为单个原生可执行文件，无需 Docker 或外部数据库，支持 **简体中文 / 繁體中文 / English** 三语界面。

---

## 界面预览

内置 **6 套深/浅色半透明毛玻璃主题**（碳墨深空、素瓷净白、黑曜琥珀、雾凇冷灰、石墨靛蓝、典藏暖纸），支持自定义壁纸、毛玻璃透明度调节与 **5 种登录页样式**。

### PC 桌面端

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/files.png" alt="KoraFS PC 端文件管理（碳墨深空 · 毛玻璃多文件预览）" />
      <br /><sub>桌面端主界面 · 碳墨深空</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/files-light.png" alt="KoraFS PC 端文件管理（素瓷净白 · 毛玻璃多文件预览）" />
      <br /><sub>桌面端主界面 · 素瓷净白</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/settings.png" alt="KoraFS PC 端设置中心" />
      <br /><sub>设置中心（6 套透明主题、玻璃透明度滑块与二级抽屉）</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/downloader.png" alt="KoraFS PC 端离线下载控制台" />
      <br /><sub>离线下载控制台（按需托管 qBittorrent / aria2 / Transmission / 迅雷）</sub>
    </td>
  </tr>
  <tr>
    <td align="center" colspan="2">
      <img src="docs/screenshots/login.png" alt="KoraFS 登录界面" width="68%" />
      <br /><sub>登录页</sub>
    </td>
  </tr>
</table>

### 移动端

<table>
  <tr>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile.png" alt="KoraFS 移动端文件管理（深色透明主题）" width="210" />
      <br /><sub>移动端 · 碳墨深空</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-light.png" alt="KoraFS 移动端文件管理（浅色透明主题）" width="210" />
      <br /><sub>移动端 · 素瓷净白</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-settings.png" alt="KoraFS 移动端设置中心" width="210" />
      <br /><sub>移动端 · 设置中心</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-downloader.png" alt="KoraFS 移动端离线下载" width="210" />
      <br /><sub>移动端 · 离线下载</sub>
    </td>
  </tr>
</table>

---

## 快速部署

### 一键安装（Linux x86_64 / amd64）

```bash
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh | sudo bash
```

安装脚本自动校验 GitHub Releases 官方 `SHA-256`，补齐运行依赖（`ffmpeg` / `7z`），初始化配置并注册 `systemd` 系统服务。完成后终端输出访问地址与 `OsRng` 生成的随机管理员密码。

### 自定义目录、端口与部署期原生 HTTPS

```bash
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh \
  | sudo KORAFS_DATA_DIR=/data KORAFS_PORT=8090 KORAFS_ADMIN=admin bash

curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh \
  | sudo KORAFS_TLS_CERT=/etc/letsencrypt/live/example.com/fullchain.pem \
         KORAFS_TLS_KEY=/etc/letsencrypt/live/example.com/privkey.pem \
         KORAFS_HTTPS_PORT=8443 \
         KORAFS_TLS_REDIRECT=1 bash
```

| 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `KORAFS_DATA_DIR` | `/data` | 网盘存储根目录（升级与卸载时始终完整保留） |
| `KORAFS_PORT` | `8090` | HTTP 监听端口 |
| `KORAFS_PUBLIC` | `1` | `1` 公开监听；`0` 仅监听 `127.0.0.1`（反代推荐） |
| `KORAFS_ADMIN` | `admin` | 初始管理员用户名 |
| `KORAFS_PASS` | 自动随机生成 | 留空则自动生成随机密码 |
| `KORAFS_VERSION` | `latest` | 指定版本（例如 `v1.0.0`） |
| `KORAFS_TLS_CERT` / `KORAFS_TLS_KEY` | 空 | 原生 HTTPS PEM 证书链与私钥路径（`0600` 导入） |
| `KORAFS_HTTPS_PORT` | `8443` | 原生 HTTPS 监听端口 |
| `KORAFS_TLS_REDIRECT` | `0` | `1` 自动将 HTTP 重定向至 HTTPS |

### 升级与卸载

```bash
# 升级至最新版本（保留配置、数据库与网盘数据）
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh | sudo bash

# 仅卸载 KoraFS 主程序（保留网盘数据）
sudo /opt/korafs/korafs --config /opt/korafs/config.yaml --uninstall --yes

# 卸载 KoraFS 及全部已托管下载器（保留网盘数据目录）
sudo /opt/korafs/korafs --config /opt/korafs/config.yaml --uninstall-all --yes
```

---

## 核心特性

1. **文件管理**：吸顶毛玻璃工具栏、宫格/列表双视图、递归搜索、分类型属性面板、分片断点续传、可取消后台任务中心、原子回收、7z 在线浏览解压、HTTP Range 与 `X-Accel-Redirect`。
2. **在线音视频与字幕匹配**：`Direct Play → Remux → HLS 硬件/软件转码`（NVENC/QSV/VAAPI/RKMPP/V4L2M2M/VideoToolbox）、空闲进程回收、多源指纹字幕匹配（迅雷 CID、Shooter MD5、OpenSubtitles `moviehash`、SubtitleCat 等）。
3. **文档与代码预览编辑**：浏览器端预览与编辑 Markdown（GFM）、代码、DOCX、XLSX、CSV、PPTX 与 PDF，支持可选 OnlyOffice 扩展。
4. **离线下载管理**：默认不预装下载器，按需在用户态托管 qBittorrent / aria2 / Transmission / 迅雷（回环监听）、600s 去重隔离、公共 Tracker 热缓存、PT 私有种子保护与默认零做种。
5. **文件分享与 WebDAV**：HMAC-SHA256 签名分享（多文件/目录流式打包单 ZIP，无临时文件落盘）与独立端口 WebDAV 服务。
6. **多用户权限与传输安全**：Argon2id、`HttpOnly` JWT 会话指纹吊销、目录沙箱与软链接逃逸拦截、SVG/HTML 预览 `CSP: sandbox`、原生 `rustls` HTTPS 热重载。

---

## 构建、测试与发布说明

持续集成、测试与发布构建由 GitHub Actions 定义：

- **CI 工作流**（`.github/workflows/ci.yml`，`KoraFS CI`）：代码规范检查、前后端测试、单二进制构建与浏览器端集成测试。
- **发布工作流**（`.github/workflows/release.yml`，`KoraFS Release`）：推送标签 `vX.Y.Z` 后自动打包发布 `korafs-linux-amd64`、`korafs-linux-amd64.tar.gz`、`SHA256SUMS.txt` 与 `BUILD_MANIFEST.json`。
- **部署产物**：请从 GitHub Releases 或 Actions Artifact 获取发布包，校验 `SHA-256` 后部署。

完整架构与工程边界见 [`ARCHITECTURE.md`](ARCHITECTURE.md)、[`BOUNDARIES.md`](BOUNDARIES.md) 与 [`config.example.yaml`](config.example.yaml)。

---

## 技术栈与开源致谢

| 类别 | 项目 | 用途 |
| --- | --- | --- |
| **Rust 后端** | [Axum](https://github.com/tokio-rs/axum) · [Tokio](https://tokio.rs/) · [Tower](https://github.com/tower-rs/tower) · [Hyper](https://hyper.rs/) | 异步 HTTP 服务、路由与中间件 |
| **存储与安全** | [SQLx](https://github.com/launchbadge/sqlx) · [SQLite](https://www.sqlite.org/) · [rustls](https://github.com/rustls/rustls) · [Argon2](https://github.com/RustCrypto/password-hashes) · [jsonwebtoken](https://github.com/Keats/jsonwebtoken) | 嵌入式数据库、原生 TLS 与鉴权加密 |
| **前端架构** | [Svelte 5](https://svelte.dev/) · [Vite](https://vite.dev/) · [Tailwind CSS v4](https://tailwindcss.com/) · [TypeScript](https://www.typescriptlang.org/) | 双端响应式 Web 应用 |
| **影音与文档** | [hls.js](https://github.com/video-dev/hls.js) · [PDF.js](https://mozilla.github.io/pdf.js/) · [JSZip](https://stuk.github.io/jszip/) · [read-excel-file](https://gitlab.com/catamphetamine/read-excel-file) | HLS 播放与浏览器端文档解析 |
| **按需外部生态** | [FFmpeg](https://ffmpeg.org/) · [7-Zip](https://www.7-zip.org/) · [qBittorrent](https://www.qbittorrent.org/) · [aria2](https://aria2.github.io/) · [Transmission](https://transmissionbt.com/) · [OnlyOffice](https://www.onlyoffice.com/) | 转码缩略图、归档、离线下载与协同办公 |

## 免责声明

KoraFS 仅用于合法授权的自有数据管理。第三方字幕源、Tracker 列表与按需下载引擎由各自社区维护。软件按「现状（AS IS）」提供，请在生产环境做好独立备份。

## 开源协议

基于 [MIT License](LICENSE) 开源。
