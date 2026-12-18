<div align="center">

# KoraFS

**轻量级自托管私有云盘 — 单文件部署，集文件管理、影院级在线影音、文档工作台、WebDAV 与离线下载于一体**

[![Release](https://img.shields.io/github/v/release/88860/korafs?style=flat-square&color=2563eb)](https://github.com/88860/korafs/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/88860/korafs/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/88860/korafs/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![Svelte](https://img.shields.io/badge/Svelte-5-ff3e00?style=flat-square&logo=svelte)](https://svelte.dev/)
[![Platform](https://img.shields.io/badge/Platform-Linux%20amd64-111827?style=flat-square&logo=linux)](https://github.com/88860/korafs/releases)
[![License](https://img.shields.io/github/license/88860/korafs?style=flat-square)](LICENSE)

[简体中文](README.md) · [English](README_EN.md)

</div>

KoraFS 是一款面向 VPS、自托管服务器与家用 NAS 的**单二进制私有云盘**。前后端完整打包为单一原生可执行文件，不依赖 Docker、外部数据库或复杂运行时；低内存占用、秒级启动，原生支持 **简体中文 / 繁體中文 / English** 三语界面，为 PC 与移动端提供高度克制、丝滑顺手的交互体验。

---

## 界面预览

全站采用统一极简毛玻璃设计语言，**6 套内置深/浅色主题**（碳墨深空、素瓷净白、黑曜琥珀、雾凇冷灰、石墨靛蓝、典藏暖纸）**默认全面开启半透明磨砂质感与柔光氛围背景**，并支持自定义壁纸、全局玻璃透明度实时调节与 **5 种登录页风格**。

### PC 桌面端

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/files.png" alt="KoraFS PC 端文件管理（碳墨深空 · 毛玻璃多文件预览）" />
      <br /><sub>桌面端主界面 · 碳墨深空（默认柔光透雾主题、无框极简宫格、图片/视频缩略图与居中播放圆标、全格式图标）</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/files-light.png" alt="KoraFS PC 端文件管理（素瓷净白 · 毛玻璃多文件预览）" />
      <br /><sub>桌面端主界面 · 素瓷净白（浅色柔光透雾质感、实时搜索、多格式缩略图宫格与磁盘胶囊）</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/settings.png" alt="KoraFS PC 端设置中心" />
      <br /><sub>设置中心（6 套内置透明主题直选、界面玻璃不透明度实时滑块、滚动高亮侧边锚点与二级抽屉）</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/downloader.png" alt="KoraFS PC 端离线下载控制台" />
      <br /><sub>离线下载控制台（毛玻璃任务卡片、零布局跳动筛选轨道，按需托管 qBittorrent / aria2 / Transmission / 迅雷）</sub>
    </td>
  </tr>
  <tr>
    <td align="center" colspan="2">
      <img src="docs/screenshots/login.png" alt="KoraFS 登录界面" width="68%" />
      <br /><sub>登录页（透雾毛玻璃卡片与柔光氛围背景，支持 5 种风格与品牌徽标定制）</sub>
    </td>
  </tr>
</table>

### 移动端

<table>
  <tr>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile.png" alt="KoraFS 移动端文件管理（深色透明主题）" width="210" />
      <br /><sub>移动端 · 碳墨深空<br />（多格式缩略图与居中播放圆标）</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-light.png" alt="KoraFS 移动端文件管理（浅色透明主题）" width="210" />
      <br /><sub>移动端 · 素瓷净白<br />（浅色磨砂透雾与常驻搜索）</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-settings.png" alt="KoraFS 移动端设置中心" width="210" />
      <br /><sub>移动端 · 设置中心<br />（6 套透明主题与透明度滑块）</sub>
    </td>
    <td align="center" width="25%">
      <img src="docs/screenshots/mobile-downloader.png" alt="KoraFS 移动端离线下载" width="210" />
      <br /><sub>移动端 · 离线下载<br />（多引擎筛选与毛玻璃任务卡）</sub>
    </td>
  </tr>
</table>

---

## 快速部署

### 一键安装（Linux x86_64 / amd64）

执行以下命令即可自动下载预编译单文件、补齐基础依赖（`ffmpeg` / `7z`）、初始化配置并注册 `systemd` 系统服务：

```bash
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh | sudo bash
```

安装完成后终端会自动输出**访问地址**与**高熵随机初始管理员密码**。日常管理（存储目录、账号权限、WebDAV、原生 HTTPS、外观主题、下载器托管）均可在浏览器「设置」页面可视化完成。

### 自定义目录、端口与部署期原生 HTTPS

推荐在部署阶段直接配置原生 `rustls` HTTPS（或由 Nginx / Caddy / Traefik 反向代理终结 TLS）：

```bash
# 自定义数据目录与端口
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh \
  | sudo KORAFS_DATA_DIR=/data KORAFS_PORT=8090 KORAFS_ADMIN=admin bash

# 部署时直接启用原生 HTTPS（自动以 0600 权限导入证书）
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
| `KORAFS_PUBLIC` | `1` | `1` 公开监听所有网卡；`0` 仅监听 `127.0.0.1`（适合 Nginx/Caddy 反代） |
| `KORAFS_ADMIN` | `admin` | 初始管理员用户名 |
| `KORAFS_PASS` | 自动随机生成 | 留空时自动生成高熵随机密码并打印到终端 |
| `KORAFS_VERSION` | `latest` | 指定安装版本（例如 `v1.1.0`） |
| `KORAFS_TLS_CERT` | 空 | 原生 HTTPS PEM 证书链路径（启用 HTTPS 时必填） |
| `KORAFS_TLS_KEY` | 空 | 原生 HTTPS PEM 私钥路径（启用 HTTPS 时必填） |
| `KORAFS_HTTPS_PORT` | `8443` | 原生 HTTPS 监听端口（支持 `443`） |
| `KORAFS_TLS_REDIRECT` | `0` | `1` 自动将 HTTP 重定向至 HTTPS；`0` 允许同时监听 |

### 平滑升级与零残留卸载

```bash
# 平滑升级至最新版本（自动保留配置、数据库与网盘数据）
curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh | sudo bash

# 仅卸载 KoraFS 主程序（保留网盘数据）
sudo /opt/korafs/korafs --config /opt/korafs/config.yaml --uninstall --yes

# 彻底卸载 KoraFS 及全部已安装的下载器（零残留清理服务与缓存，始终保留用户网盘数据目录）
sudo /opt/korafs/korafs --config /opt/korafs/config.yaml --uninstall-all --yes
```

> 完整配置说明与系统工程边界请参阅 [`config.example.yaml`](config.example.yaml) 与 [`BOUNDARIES.md`](BOUNDARIES.md)。

---

## 核心特性

### 1. 双端统一质感与高效文件管理
- **PC / 移动端原生适配**：桌面端配备吸顶毛玻璃顶栏、右键菜单、宫格/列表双视图与实时磁盘容量胶囊；移动端配备常驻搜索框、安全区适配与软键盘防顶起保护（弹起软键盘绝不挤压自定义壁纸或遮挡底部浮层）。
- **丝滑动效与零布局跳动**：全站页面切换、目录前进/后退、设置二级抽屉、图片预览与播放器统一采用弹簧曲线纯 GPU 合成转场；异步数据加载全部锁定容器高度，杜绝界面下顶抖动。
- **全格式属性与后台异步任务**：文件夹实时展示内含项数与总大小；右键「属性」按图片/视频/音频/压缩包/文档/文件夹分类展示专属元数据；复制、移动、批量删除、压缩、解压统一走可取消后台任务并支持原子回收与进度浮窗；支持 `.zip` / `.7z` / `.rar` / `.tar.*` 在线结构浏览与安全解压，以及 4MB 分片断点续传。
- **零拷贝直出优化**：完整支持 HTTP Range 断点续传与可选 Nginx `X-Accel-Redirect` 内部直出。

### 2. 影院级在线影音与指纹字幕匹配
- **自研暗黑影院播放器与三级自适应策略**：内置影院红（`#E50914`）高对比播放控件，自动探测媒体编码并在 **原生直出（Direct Play）→ 无损重混流（Remux）→ 硬件/软件实时 HLS 转码** 间无缝切换；自动检测 **NVENC / QSV / VAAPI / RKMPP / VideoToolbox** 硬件加速，关闭或空闲超时自动回收转码进程与临时分片。
- **多源指纹智能字幕**：结合迅雷 3×20KB SHA-1 CID、Shooter 4 段 MD5、OpenSubtitles 64-bit `moviehash` / IMDb / Stremio v3、SubtitleCat 及可选 SubDL / Assrt / SubHD，配合 `ffprobe` 时长与剧集信息精准打分，支持一键外挂或保存至视频同目录。

### 3. 零依赖在线文档与代码工作台
- **浏览器端开箱即用**：无需额外后端即可直接预览与编辑 **Markdown**（完整 GFM 表格、任务列表与代码块）、**代码与配置文件**、**Word（`.docx`）**、**Excel（`.xlsx` / `.csv`）**、**PowerPoint（`.pptx`）** 与 **PDF**。
- **团队协同扩展**：可在设置中按需接入独立部署的 **OnlyOffice DocumentServer**。

### 4. 四引擎统一离线下载中心
- **默认零预装、按需一键托管**：初始不安装任何下载器、不暴露多余端口；管理员可在「设置 → 下载器管理」按需一键安装/升级/卸载 **qBittorrent**、**aria2**、**Transmission** 与 **本机原生迅雷**（全无 Root 静态二进制回环隔离运行）。
- **稳定容错与多用户隔离**：内置 25 秒按引擎快照容错缓存、120 秒跨引擎同资源自动隔离防冲突、磁力元数据超时 Drop-safe 自动清理、种子广告垃圾文件智能过滤、公共 Tracker 自动预热同步、默认零做种保护，并按用户沙箱根目录严格过滤任务可见性。

### 5. 安全流式分享与内置 WebDAV
- **HMAC-SHA256 签名分享与实时流式 ZIP**：支持为单文件、多文件或整个文件夹创建带密码保护与有效期的分享链接；多文件与目录下载端到端实时流式打包输出单 ZIP，不落盘生成临时压缩包。
- **独立 WebDAV 服务**：内置一键启停的 WebDAV 服务（支持完整文件/目录读写、复制、移动与锁协议），无缝对接 macOS 访达、Windows 资源管理器及 Infuse / VidHub / PotPlayer 等第三方客户端。

### 6. 企业级安全与多账号隔离
- **细粒度权限与目录沙箱**：支持管理员、读写用户、只读用户三种角色，每个账号可绑定独立根目录与隐藏项访问开关，权限校验与软链接穿越拦截全部下沉至后端沙箱层。
- **纵深安全基线**：采用 **Argon2** 密码哈希、**HttpOnly Cookie + JWT 会话指纹**（修改密码后旧会话立即失效）、内联 HTML/SVG/XML/JS 预览强制 `nosniff` 与 `Content-Security-Policy: sandbox` 存储型 XSS 隔离，以及可热生效的原生 **rustls HTTPS**（支持 Web 端证书上传与自签）。

---

## 技术栈与开源致谢

| 类别 | 项目 | 用途 |
| --- | --- | --- |
| **Rust 后端** | [Axum](https://github.com/tokio-rs/axum) · [Tokio](https://tokio.rs/) · [Tower](https://github.com/tower-rs/tower) · [Hyper](https://hyper.rs/) | 异步 HTTP 服务、路由与中间件 |
| **存储与安全** | [SQLx](https://github.com/launchbadge/sqlx) · [SQLite](https://www.sqlite.org/) · [rustls](https://github.com/rustls/rustls) · [Argon2](https://github.com/RustCrypto/password-hashes) · [jsonwebtoken](https://github.com/Keats/jsonwebtoken) | 嵌入式数据库、原生 TLS 与鉴权加密 |
| **构建与运维** | [clap](https://github.com/clap-rs/clap) · [rust-embed](https://github.com/pyrossh/rust-embed) · [reqwest](https://github.com/seanmonstar/reqwest) · [tracing](https://github.com/tokio-rs/tracing) | 单文件静态资源内嵌、CLI 与结构化日志 |
| **前端架构** | [Svelte 5](https://svelte.dev/) · [Vite](https://vite.dev/) · [Tailwind CSS v4](https://tailwindcss.com/) · [TypeScript](https://www.typescriptlang.org/) | 双端响应式 Web 应用、三语词典与主题体系 |
| **影音与文档** | [hls.js](https://github.com/video-dev/hls.js) · [PDF.js](https://mozilla.github.io/pdf.js/) · [JSZip](https://stuk.github.io/jszip/) · [read-excel-file](https://gitlab.com/catamphetamine/read-excel-file) | 自研影院播放器 HLS 流与浏览器文档解析 |
| **按需外部生态** | [FFmpeg](https://ffmpeg.org/) · [7-Zip](https://www.7-zip.org/) · [qBittorrent](https://www.qbittorrent.org/) · [aria2](https://aria2.github.io/) · [Transmission](https://transmissionbt.com/) · [OnlyOffice](https://www.onlyoffice.com/) | 视频转码缩略图、压缩包处理、离线下载与协作办公 |

---

## 免责声明

1. **合法合规使用**：KoraFS 是一款开源的自托管私有云盘与媒体管理工具，仅用于个人或团队在合法授权范围内管理自有数据。用户应严格遵守所在国家及地区的法律法规，**严禁用于存储、传播或下载任何侵权、违禁或非法内容**。
2. **第三方服务与下载引擎**：本软件集成的第三方在线字幕源、公共 Tracker 列表以及按需安装的第三方下载引擎（qBittorrent、aria2、Transmission、迅雷等）均由各自版权方或社区独立维护，KoraFS 不对其可用性、准确性或合规性承担担保责任。
3. **数据安全与责任限制**：本软件按「现状（AS IS）」提供，不附带任何明示或暗示的担保。请在生产环境做好重要数据的独立备份；因配置不当、硬件故障或误操作导致的数据丢失或损失，开发者不承担法律或经济责任。

---

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。
