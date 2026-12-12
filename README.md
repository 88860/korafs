<div align="center">

# KoraFS

**基于 Rust + Svelte 5 的单二进制私有文件管理、音视频播放、内置 WebDAV 与四引擎离线下载服务**

<p>
  <a href="README.md"><img src="https://img.shields.io/badge/语言-简体中文-2563EB?style=for-the-badge" alt="简体中文" /></a>
  <a href="README_EN.md"><img src="https://img.shields.io/badge/Language-English-475569?style=for-the-badge" alt="English" /></a>
</p>

<p>
  <img src="https://img.shields.io/badge/Rust-2024_Edition-000000?style=flat-square&logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Tokio-Multi--Thread-18181B?style=flat-square&logo=rust&logoColor=orange" alt="Tokio" />
  <img src="https://img.shields.io/badge/Axum-0.8-2563EB?style=flat-square&logo=rust&logoColor=white" alt="Axum" />
  <img src="https://img.shields.io/badge/SQLite-WAL-003B57?style=flat-square&logo=sqlite&logoColor=white" alt="SQLite" />
  <img src="https://img.shields.io/badge/Svelte-5-FF3E00?style=flat-square&logo=svelte&logoColor=white" alt="Svelte 5" />
  <img src="https://img.shields.io/badge/Vite-8-646CFF?style=flat-square&logo=vite&logoColor=white" alt="Vite" />
  <img src="https://img.shields.io/badge/Tailwind_CSS-4-06B6D4?style=flat-square&logo=tailwindcss&logoColor=white" alt="Tailwind CSS" />
  <img src="https://img.shields.io/badge/Dual--Stack-IPv4_%2B_IPv6-0284C7?style=flat-square" alt="Dual-Stack IPv4 + IPv6" />
</p>
<p>
  <img src="https://img.shields.io/badge/FFmpeg-NVENC_%7C_QSV_%7C_VAAPI_%7C_RKMPP-007808?style=flat-square&logo=ffmpeg&logoColor=white" alt="FFmpeg" />
  <img src="https://img.shields.io/badge/ArtPlayer-HLS.js-0A84FF?style=flat-square&logo=html5&logoColor=white" alt="ArtPlayer" />
  <img src="https://img.shields.io/badge/7--Zip-Archive_Stream-F59E0B?style=flat-square&logo=files&logoColor=white" alt="7-Zip" />
  <img src="https://img.shields.io/badge/WebDAV-RFC_4918_Dual--Stack-4F46E5?style=flat-square&logo=icloud&logoColor=white" alt="WebDAV" />
  <img src="https://img.shields.io/badge/qBittorrent-v4%2Fv5-2F67BA?style=flat-square&logo=qbittorrent&logoColor=white" alt="qBittorrent" />
  <img src="https://img.shields.io/badge/aria2-JSON--RPC-10B981?style=flat-square&logo=gnu&logoColor=white" alt="aria2" />
  <img src="https://img.shields.io/badge/Transmission-4.x_RPC-B91C1C?style=flat-square" alt="Transmission" />
  <img src="https://img.shields.io/badge/Xunlei-Native_Host-0369A1?style=flat-square" alt="Xunlei Native" />
  <img src="https://img.shields.io/badge/License-MIT-0EA5E9?style=flat-square" alt="MIT License" />
</p>

</div>

KoraFS 是一个基于 Rust（Axum + Tokio + SQLite）与 Svelte 5 构建的单二进制私有文件管理、音视频播放、WebDAV 与四引擎离线下载服务。前端静态资源在编译期通过 `rust-embed` 内嵌进服务端二进制文件，部署时无需额外托管前端站点，全链路原生支持 **IPv4 + IPv6 双栈**与**双栈 DNS**。

## 核心功能

### 1. 文件管理与传输
- **目录与文件操作**：支持目录浏览、关键词搜索、新建目录、重命名、复制、移动、删除及文本/代码在线读写；批量复制、移动与删除支持异步任务进度跟踪与取消回退（暂存机制避免中途残留）。
- **上传机制**：小文件走 1-RTT 原子直传；大文件走分片断点续传，服务端按偏移并发写入单文件并在完成时零拷贝 `rename` 落盘，支持同名冲突策略（询问、覆盖、自动重命名、跳过）。
- **压缩包处理**：支持基于 `7z` 的压缩包零落盘列表与单文件流式预览，以及异步解压（含密码校验与符号链接清理）和打包压缩。
- **分享与直链下载**：支持单文件与文件夹流式 ZIP（Store 模式 + Byte-Range 断点续传）下载；支持 HMAC 签名分享链接（可配置有效期与下载次数上限）和滑动有效期直链票据。

### 2. 音视频极速播放与字幕
- **本地/已下载视频极速起播**：专注于已完成视频文件的起播速度与编解码兼容性——`MP4` / `WebM` / `MOV` 等浏览器原生格式零等待直出建连，后台并行 `ffprobe` 获取音轨、字幕与码率元数据；不兼容的封装或编码自动无缝切换至 HLS 切片封装（remux）或转码。
- **硬件加速转码**：`hwaccel: auto` 自动探测宿主机 `NVENC` / `QSV` / `VAAPI` / `RKMPP` / `VideoToolbox`，硬件启动失败时自动回退至多线程软件编码；闲置 HLS 会话自动回收。
- **前端按需加载与统一视觉**：`ArtPlayer` 与 `hls.js` 独立分包按需加载，播放器浮层面板与进度条自动同步全站主题色与毛玻璃圆角风格；播放器控制界面固定使用简体中文。
- **多源字幕支持**：支持内封字幕按需抽取、本地同目录外挂字幕自动发现与 UTF-8 编码规范化、实时时间轴偏移，以及在线字幕搜索与转换（内置 `SubtitleCat`、`Shooter`、`OpenSubtitles`、`Xunlei`，可选配置 `SubDL`、`Assrt`）。

### 3. 四引擎离线下载与一键自动配置
- **四下载器统一接入与版本直更**：完整支持 **qBittorrent**（兼容 v4.x / v5.x）、**aria2**（1.37+ JSON-RPC）、**Transmission**（兼容 4.x+ RPC）以及 **迅雷**（宿主机直装 `xlp`，无需 Docker）。下载器设置界面实时展示各引擎当前已安装版本，支持一键检测上游最新版本、原地零残留直接更新（不保留旧备份）以及一键彻底卸载（清除进程、程序与配置缓存，保留用户已下载文件）。
- **默认零预装、勾选即装即配**：
  - 项目默认部署**不预装、也不开启**任何下载器；当所有下载器均未开启时，离线下载添加任务会明确提示未配置下载器并引导一键跳转设置页。
  - 在「设置 -> 下载器调用设置」勾选启用任意下载器后，卡片即时显示「安装中...」并自动完成宿主机直装与配置，完成后显示「安装成功」停留 2 秒随即切换为「已启用」（刷新页面后仅展示「已启用」），自动完成：
    1. 默认下载目录统一绑定为项目管理的存储根目录；
    2. 全部下载器 WebUI / RPC 默认仅绑定本机回环地址（`127.0.0.1` / `::1`），**绝不对外开放 Web 端口**；
    3. 全部下载器启用**原生双栈（IPv4 + IPv6）**与**双栈 DNS**；
    4. 为 **qBittorrent / aria2 / Transmission** 默认开启并自动拉取最新公共 Trackers（迅雷无需 Trackers）。
- **迅雷账号配置与多方式登录**：在下载器设置中启用迅雷后，可直接配置保存迅雷账号，并在弹窗内切换**扫码登录**、**手机验证码登录**、**账号密码登录**或经 KoraFS 管理员鉴权回环代理的**原生登录窗口**（无需对外暴露 2345 端口）。
- **智能协议路由与多引擎同名自动避让**：粘贴链接时自动识别各引擎支持的协议并择优匹配已启用下载器（`thunder://`/`ed2k://`/`flashget://`/`qqdl://` → 迅雷；`magnet:`/`.torrent` → qBittorrent / Transmission / aria2 / 迅雷；`http(s)://`/`ftp://`/`sftp://` → aria2 / 迅雷 / qBittorrent / Transmission）。若同一任务被多个下载器同时下载或目标目录已存在同名文件，系统自动在扩展名前追加下载器简写后缀（`_qb`、`_aria2`、`_tr`、`_xl`）防止覆盖冲突。
- **多文件磁力进度与可靠批量下载**：
  - 多文件磁力/种子支持入库前选文件，并在任务文件列表中实时展示每个单文件的**下载进度**与**下载速度**；**仅当文件下载完成后才显示「打开」按钮**。
  - 批量 HTTP 下载内置浏览器 UA、自动重试、超时保护与同站点并发控制；任务列表提供 `全部` / `下载中` / `已完成` / `错误` 状态筛选，出错任务支持单条重试与多选批量重试；全选后取消勾选部分任务执行批量删除时严格仅删除实际勾选条目。

### 4. 在线办公与内置 WebDAV
- **文档预览与编辑**：内置浏览器端 PDF、表格、Office 文档及 Markdown/代码预览与保存；支持可选对接外部 `OnlyOffice DocumentServer`。
- **内置 WebDAV**：独立监听端口，支持原生双栈绑定、Basic 认证、自定义根目录与只读开关，并提供启动时本机 `OPTIONS` 探活校验。

### 5. 多账号权限隔离与安全设计
- **目录沙箱与角色隔离**：支持管理员（`admin`）、普通读写账号与只读账号（`readonly`），可为账号独立配置 `root_dir`。非管理员账号在文件操作、搜索、压缩/解压、离线下载、HLS 会话与 OnlyOffice 回调中均严格限定在其配置目录内，拒绝符号链接逃逸，且接口不返回宿主机真实路径。
- **只读账号限制**：只读账号禁止一切写操作，且在前端界面隐藏离线下载入口、在后端全部离线下载接口返回 `403`。
- **认证与请求防护**：
  - 密码采用 `Argon2id` 哈希；会话使用 `HttpOnly` + `SameSite=Lax` Cookie 承载 `HS256` JWT，并绑定密码哈希指纹，修改密码后旧会话立即失效。
  - 分享链接与直链票据采用独立签名域的 HMAC-SHA256 校验与常量时间比对。
  - 外部字幕下载执行公网 IP/DNS 校验及受控安全重定向（阻止内网/环回/云元数据 SSRF）；OnlyOffice 回调下载地址锁定为已配置的 `office.server_url` 同源。
  - 内置安全中间件拦截双重编码路径穿越与常见敏感路径探测，并统一输出 `X-Content-Type-Options`、`X-Frame-Options`、`Referrer-Policy`、`Permissions-Policy` 响应头。

### 6. 界面与外观
- 适配桌面端、平板与移动端布局；支持简体中文、繁体中文与英文界面切换。
- 内置 4 套主题预设（`liquid_glass`、`sky_bloom`、`obsidian_pulse`、`mist_veil`），每套主题自动联动对应的 SVG Web 图标；账号头像按管理员/普通用户角色固定展示。

## 项目架构

```text
korafs/
├── crates/
│   ├── korafs-core        # 配置加载、SQLite 迁移、沙箱路径解析、HTTP Range 流式输出
│   ├── korafs-auth        # Argon2id 密码、HS256 JWT 鉴权、多账号管理、HMAC 签名
│   ├── korafs-fs          # 文件管理、搜索、直传/分片上传、7z 归档、流式 ZIP、WebDAV
│   ├── korafs-media       # ffprobe 探测、直出/转码决策、硬件加速 HLS、缩略图、字幕
│   ├── korafs-office      # OnlyOffice 集成与签名回调
│   ├── korafs-downloader  # qBittorrent / aria2 / Transmission / 迅雷四引擎调度与自动配置
│   └── korafs-server      # Axum 双栈路由装配、安全中间件、迅雷回环代理、内嵌前端 SPA、CLI 入口
├── web/                   # Svelte 5 + Vite 前端源码
├── deploy/                # Dockerfile、docker-compose.yml、systemd、Nginx 双栈示例
├── docs/                  # 生产部署安全清单 (SECURITY_DEPLOYMENT.md)
└── config.example.yaml    # 完整配置模板
```

## 快速开始

### 环境依赖
- 构建环境：Rust（Edition 2024）、Node.js 20+
- 运行时可选外部工具：`ffmpeg`、`ffprobe`（音视频探测、缩略图与 HLS 转码）、`7z`（压缩包预览/解压/压缩）
- 可选宿主机下载器（按需自行安装，部署默认不安装）：`qbittorrent-nox`、`aria2c`、`transmission-daemon`、迅雷（`xlp`）

### 从源码构建

```bash
# 1. 构建前端（产物将由 rust-embed 嵌入后端二进制）
cd web
npm install
npm run build
cd ..

# 2. 编译后端 Release 二进制
cargo build --release -p korafs-server
```

生成的单二进制位于 `target/release/korafs`。

### 启动服务

首次运行若未指定现有配置文件，程序会自动生成默认配置（默认仅监听 `127.0.0.1:8080`，所有下载器默认关闭，并生成随机强密钥与初始管理员密码）：

```bash
# 默认仅本机回环监听（推荐配合 Nginx/Caddy 双栈反代启用 HTTPS）
./target/release/korafs --config config.yaml

# 指定公开原生双栈（IPv4 + IPv6）监听端口与管理目录
./target/release/korafs --config config.yaml --public -p 9999 -d /mnt/data

# 启动时初始化或重置管理员账号密码
./target/release/korafs --config config.yaml -u admin -P 'YourStrongPassword123'
```

常用命令行参数：

| 参数 | 说明 |
| --- | --- |
| `-c, --config <PATH>` | 配置文件路径（默认 `config.yaml`） |
| `--public` | 开启全网卡原生双栈监听（`[::]` + `IPV6_V6ONLY=0`）；默认仅监听 `127.0.0.1` |
| `-p, --port <PORT>` | 覆盖监听端口 |
| `-l, --listen <ADDR>` | 覆盖完整监听地址（如 `[::]:9999` 或 `127.0.0.1:8080`） |
| `-d, --dir <PATH>` | 覆盖默认挂载根目录 |
| `-u, --username <USER>` | 设置管理员用户名并启动 |
| `-P, --password <PASS>` | 设置管理员密码 |
| `--init-admin <USER:PASS>` | 初始化管理员账号后立即退出 |
| `--uninstall` | 仅彻底卸载 KoraFS 项目本身（保留已安装的下载器与用户存储文件） |
| `--uninstall-all` | 彻底卸载 KoraFS 项目并连同全部 4 个下载器一起零残留卸载（保留用户存储文件） |
| `--with-downloaders` | 配合 `--uninstall` 使用，连同全部下载器一起卸载 |
| `-y, --yes` | 卸载时跳过交互式确认提示 |

### Docker 与 systemd 部署
- Docker 部署参考 `deploy/Dockerfile` 与 `deploy/docker-compose.yml`（默认镜像不包含 qBittorrent / aria2 等下载器）。
- Linux 服务托管与双栈反代配置参考 `deploy/korafs.service` 与 `deploy/nginx.conf`。
- 生产环境上线前请查阅 [docs/SECURITY_DEPLOYMENT.md](./docs/SECURITY_DEPLOYMENT.md)。

## 验证与测试

```bash
# 静态检查（严格零警告）
cargo clippy --workspace --all-targets -- -D warnings

# 运行全部单元测试（含沙箱隔离、JWT/HMAC、SSRF、下载边界与安全中间件测试）
cargo test --workspace
```

## 开源项目鸣谢

KoraFS 的实现依赖并受益于以下开源项目与社区，特此致谢：

- **后端与运行时**：[Rust](https://www.rust-lang.org/)、[Tokio](https://tokio.rs/)、[Axum](https://github.com/tokio-rs/axum)、[Tower-HTTP](https://github.com/tower-rs/tower-http)、[SQLx](https://github.com/launchbadge/sqlx)、[SQLite](https://www.sqlite.org/)、[Argon2 (RustCrypto)](https://github.com/RustCrypto/password-hashes)、[jsonwebtoken](https://github.com/Keats/jsonwebtoken)、[rust-embed](https://github.com/pyrossh/rust-embed)、[reqwest](https://github.com/seanmonstar/reqwest)、[DashMap](https://github.com/xacrimon/dashmap)
- **前端与文档/媒体渲染**：[Svelte](https://svelte.dev/)、[Vite](https://vite.dev/)、[Tailwind CSS](https://tailwindcss.com/)、[ArtPlayer](https://github.com/zhw2590582/ArtPlayer)、[hls.js](https://github.com/video-dev/hls.js)、[PDF.js](https://mozilla.github.io/pdf.js/)、[JSZip](https://stuk.github.io/jszip/)、[read-excel-file](https://gitlab.com/catamphetamine/read-excel-file)
- **外部工具与生态集成**：[FFmpeg / FFprobe](https://ffmpeg.org/)、[7-Zip](https://www.7-zip.org/)、[qBittorrent](https://www.qbittorrent.org/)、[aria2](https://aria2.github.io/)、[Transmission](https://transmissionbt.com/)、[ONLYOFFICE DocumentServer](https://www.onlyoffice.com/)

## 开源协议

本项目基于 [MIT License](./LICENSE) 开源。
