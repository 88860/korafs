# KoraFS 系统架构与工程设计规范（ARCHITECTURE）

本文档定义 **KoraFS** 的系统架构、工作区依赖分层、模块化目录拓扑、核心子系统数据流与运行时机制。本文档侧重于**系统如何设计与协作**；项目不可逾越的安全红线、UI 冻结约束与交付验收门禁请独立参阅 [`BOUNDARIES.md`](./BOUNDARIES.md)。

---

## 1. 架构概览与设计哲学

KoraFS 是一款面向自托管与家庭/团队 NAS 场景的单二进制文件管理、媒体串流、在线办公、WebDAV 与四引擎离线下载平台，核心架构遵循四项工程原则：

1. **单二进制零外部运行依赖**：后端基于 Rust（`Axum 0.8` + `Tokio` + `SQLx/SQLite` + `rustls`），前端基于 `Svelte 5` + `Vite` + `Tailwind CSS`，编译期通过 `rust-embed` 将前端构建产物嵌入 `korafs` 主程序，部署仅需单一可执行文件与一份 `config.yaml`。
2. **严格有向无环（DAG）分层解耦**：以 Cargo Workspace 按业务域切分 7 个 Crate，业务域 Crate 仅向下依赖 `korafs-core`（及必要的 `korafs-auth`），严禁业务 Crate 之间横向或循环依赖；所有 Axum Handler 均通过 `FromRef` 提取最小子状态，彻底隔离全局 `AppState`。
3. **全链路用户态无 Root 化**：主服务以独立低权限系统用户（`korafs`）运行；四款下载器（qBittorrent / aria2 / Transmission / 迅雷）统一以官方静态二进制在用户态 `~/.local/bin/` 安装、更新与卸载，零 `apt`/`dnf`/`sudo` 依赖。
4. **高性能流式 I/O 与前端零抖动渲染**：大文件传输、多文件/目录打包分享（`zip_stream.rs`）、HLS 分片与 SSE 事件推送均采用异步流式管道；前端通过 Backdrop Root 隔离、固定高度骨架与移动端软键盘三条件锁屏，确保零毛玻璃闪变与零布局跳动（Zero CLS）。

---

## 2. 工作区 Crate 依赖拓扑与分层设计

```mermaid
graph TD
    SRV["korafs-server (Binary: HTTP/TLS 网关、路由装配、CLI/卸载、后台守护)"]
    FS["korafs-fs (文件系统 CRUD、属性探测、分片上传、流式 ZIP、WebDAV、任务引擎)"]
    MED["korafs-media (三级转码决策、硬件加速、HLS 会话、指纹字幕、inotify 缩略图)"]
    OFF["korafs-office (OnlyOffice JWT 回调与原始文档代理)"]
    DL["korafs-downloader (四引擎适配、无 Root 供应、去重隔离、快照缓存)"]
    AUTH["korafs-auth (Argon2 密码、JWT 会话、HMAC 分享签名、多账号 RBAC)"]
    CORE["korafs-core (配置模型、SQLite 连接池与迁移、路径沙箱、反代头解析、统一错误)"]

    SRV --> FS
    SRV --> MED
    SRV --> OFF
    SRV --> DL
    SRV --> AUTH
    SRV --> CORE

    FS --> AUTH
    FS --> CORE
    MED --> AUTH
    MED --> CORE
    OFF --> AUTH
    OFF --> CORE
    DL --> AUTH
    DL --> CORE
    AUTH --> CORE
```

### 2.1 状态投影机制（`FromRef` Pattern）

`crates/korafs-server/src/state.rs` 聚合全局 `AppState`，并通过 `axum::extract::FromRef<AppState>` 向下投影 7 个独立子状态句柄：

| 投影状态类型 | 所属 Crate | 职责范围 |
| :--- | :--- | :--- |
| `CoreState` | `korafs-core` | 挂载表 `MountTable`、静态/热更新 `Config`、SQLite 连接池、限流/去重 `DashMap`、任务取消令牌、`fs_events` 广播通道 |
| `Arc<HlsManager>` | `korafs-media` | HLS 转码会话表、ffmpeg 子进程句柄、心跳时间与空闲回收 |
| `Arc<ThumbManager>` | `korafs-media` | 前台优先缩略图队列、并发控制、活跃下载路径黑名单、inotify 监听状态 |
| `Arc<SubtitleManager>` | `korafs-media` | 多源字幕并发检索、指纹计算缓存与结果评分 |
| `Arc<WebDavManager>` | `korafs-fs` | 独立端口 WebDAV 服务生命周期与配置热重载 |
| `Arc<DownloaderHub>` | `korafs-downloader` | 四引擎客户端实例、25s 容错快照缓存、120s 提交去重台账、活跃下载事件通知 |
| `Arc<TlsManager>` | `korafs-server` | 原生 `rustls` TLS 监听器、PEM 证书校验与无重启热重载 |

---

## 3. 模块化代码目录映射

### 3.1 后端 Rust Workspace（`crates/`）

| Crate | 模块路径 | 职责边界 |
| :--- | :--- | :--- |
| **`korafs-core`** | `config.rs` | YAML 配置结构定义、`#[serde(default)]` 前向兼容、首次自动初始化与 `0600` 权限落盘 |
| | `context.rs` | `CoreState` 定义、反代头（`Origin`/`X-Forwarded-*`/`Forwarded`/`CF-Visitor`）动态 URL 与客户端 IP 解析、磁盘空间查询 |
| | `db.rs` | SQLite WAL 连接池初始化、`sqlx::migrate!` 自动迁移、孤立缩略图清理 |
| | `sandbox.rs` | `MountTable` 挂载管理、路径规范化、软链接真实路径逃逸拦截、只读与隐藏项权限下沉校验 |
| | `http_stream.rs` | HTTP Range 断点续传响应构造、Nginx `X-Accel-Redirect` URI 编码 |
| | `error.rs` | 统一 `AppError` 枚举与 HTTP 状态码/JSON 错误体映射 |
| | `migrations/0001_init.sql` | v1.0.0 冻结基线 Schema（用户、分享、直链票据、上传会话、后台任务、缩略图索引） |
| **`korafs-auth`** | `password.rs` | Argon2id 密码哈希与校验 |
| | `jwt.rs` | `AuthUser` Axum Extractor、JWT 签发/验证、密码指纹吊销机制、`HttpOnly` Cookie 读写 |
| | `share_sign.rs` | HMAC-SHA256 分享下载签名与防篡改/过期校验 |
| | `handlers.rs` | 登录/登出/个人信息/管理员多账号 CRUD 与头像格式探测 |
| **`korafs-fs`** | `ops/mod.rs` | 文件操作统一对外导出与请求/响应 DTO 定义 |
| | `ops/listing.rs` | 目录列表、`DirSummaryCache` 项数/大小缓存及级联失效、磁盘用量、新建/重命名/隐藏切换、文本读写 |
| | `ops/properties.rs` | 右键「属性」全格式元数据探测（图片/EXIF、视频/音频 `ffprobe`、ZIP/7z 压缩包、PDF 页数、文件夹递归上限统计） |
| | `ops/transfer.rs` | 单项与批量删除（校验后原子移入 `.korafs_trash_`）、跨设备安全复制/移动（`CopyTracker` 进度追踪与可取消任务） |
| | `upload.rs` | 小文件 1-RTT 直传（`PUT /fs/upload/direct`）与大文件分片断点续传会话管理 |
| | `stream.rs` | 鉴权直链下载、一次性直链票据（`/dl/{ticket}`）、账号隔离分享 CRUD 与公开下载（`/d/{token}`） |
| | `zip_stream.rs` | 多文件与文件夹分享端到端实时流式单 ZIP 打包器（纯内存 CRC32 头部计算，零临时落盘文件） |
| | `archive.rs` | 压缩包目录浏览、Zip-Slip 路径清洗、后台压缩/解压任务引擎与取消回退清理 |
| | `search.rs` | 沙箱约束下的文件名检索 |
| | `webdav.rs` | 独立端口 WebDAV 服务管理器（支持只读/读写热切换与目录缓存失效联动） |
| **`korafs-media`** | `probe.rs` | `ffprobe` 媒体流信息解析（视频/音频/内封字幕轨道元数据） |
| | `decision.rs` | 三级播放策略决策引擎（`DirectPlay` → `DirectStreamRemux` → `Transcode`） |
| | `hwaccel.rs` | 多平台硬件加速探测与回退链（NVENC / QSV / VAAPI / AMF / RKMPP / V4L2M2M / VideoToolbox → libx264） |
| | `hls.rs` | HLS 会话管理、A/V 同步加固参数、进度条预览帧提取与空闲超时 `ffmpeg` 进程回收器 |
| | `thumb.rs` | 事件驱动缩略图管线、前台优先调度、四下载器活跃文件排除与损坏文件熔断 |
| | `watcher.rs` | `inotify` 实时目录监听与防抖合并（驱动缩略图补刷与 SSE 变更广播） |
| | `subtitle/{mod,query,provider}.rs` | 电影指纹计算（迅雷 3×20KB SHA-1 CID / Shooter MD5 / OpenSubtitles `moviehash`）、番号/季集解析、SSRF 防护与多源打分 |
| **`korafs-office`** | `onlyoffice.rs` | OnlyOffice Document Server 编辑器配置签发、原文件流代理与来源校验回调保存 |
| **`korafs-downloader`** | `model.rs` | 四引擎统一 `DownloadTask` 与任务文件数据模型 |
| | `hub/mod.rs` | `DownloaderHub` 核心状态、客户端热重载、25s 按引擎容错快照缓存、120s 去重台账 |
| | `hub/access.rs` | 用户根目录隔离校验、保存路径解析、磁力元数据暂存目录与零残留清理守卫 |
| | `hub/naming.rs` | 协议自动路由、跨引擎冲突检测、保留扩展名的引擎后缀隔离与 URL/Base64 规范化 |
| | `hub/handlers.rs` | `/api/v1/downloads/*` 全量 HTTP 控制器（查询、预检、提交、批量控制、迅雷登录态） |
| | `provision/mod.rs` | 供应层统一 DTO 与测试套件 |
| | `provision/detect.rs` | 二进制探测（`~/.local/bin` / 进程 / systemd 单元）、安装方式识别与 SemVer 解析 |
| | `provision/status.rs` | 四引擎运行状态巡检、端口连通性与可写目录回退解析 |
| | `provision/install.rs` | GitHub Release 版本检索、四引擎官方静态二进制下载/纯 Rust ZIP 解压、迅雷 DSM 兼容环境初始化 |
| | `provision/lifecycle.rs` | 开机自动拉起、保存应用、一键安装/升级/零残留卸载（跨 HOME 清理）与孤儿种子元数据清理 |
| | `qb.rs` / `aria2.rs` / `transmission.rs` / `xunlei.rs` | 四款下载器协议适配器（含零做种默认、Drop-safe 元数据清理与 `seen_complete` 映射） |
| | `filter.rs` / `trackers.rs` | 种子广告文件特征过滤器与公共 Tracker 异步预热缓存 |
| **`korafs-server`** | `main.rs` | 服务引导入口：配置加载、双栈套接字绑定、子系统启动与优雅停机（保存 aria2 会话、停 TLS、杀 HLS） |
| | `cli.rs` | `clap` CLI 参数定义、高熵随机密码生成、`--init-admin` 解析、管理员初始化与启动摘要输出 |
| | `janitor.rs` | 7×24 后台定期清理守护（过期分享/票据/上传分片/孤儿临时目录/缩略图/WAL 截断）与活跃下载路径同步 |
| | `uninstall.rs` | 零残留卸载向导（systemd 单元与 `/etc/passwd` 多 HOME 解析、Nginx 站点与 DSM 环境清理） |
| | `state.rs` | `AppState` 装配与 `FromRef` 投影实现 |
| | `security.rs` | 安全响应头与扫描器探针拦截中间件（阻断敏感路径与双重编码探测） |
| | `tls.rs` | 原生 `rustls` HTTPS 监听器、PEM 证书/私钥匹配验证、自签名签发与热重载 |
| | `routes/mod.rs` | 声明式 `/api/v1` 路由表、智能压缩谓词 `KoraCompressPredicate` 与中间件栈装配 |
| | `routes/settings.rs` | 公开 UI 配置、系统设置 CRUD、自定义壁纸/图标上传与服务、WebDAV 设置、宿主机目录浏览、版本检查 |
| | `routes/downloaders.rs` | 下载器连接测试、状态巡检、应用配置、版本查询及单引擎安装/更新/卸载路由 |
| | `routes/tls.rs` | HTTPS 证书管理接口与 HTTP→HTTPS 307 自动跳转中间件 |
| | `routes/xunlei_proxy.rs` | 仅限管理员的迅雷 WebUI 回环反代与二维码登录成功桥接脚本注入 |
| | `routes/events.rs` | 文件系统变更 SSE 实时推送流（含隔离目录脱敏与 `X-Accel-Buffering: no`） |
| | `routes/static_assets.rs` | `rust-embed` 内嵌 SPA 静态资源与历史路由回退服务 |

### 3.2 前端工程架构（`web/src/`）

| 目录 | 模块文件 | 职责边界 |
| :--- | :--- | :--- |
| **`shared/api`** | `client.ts` | 统一 `fetch` 封装、错误标准化、Cookie 鉴权与 API 类型约定 |
| **`shared/stores`** | `app.svelte.ts` | Svelte 5 Runes 全局状态（会话、主题预设、`glass_opacity`、移动端软键盘状态、视图导航） |
| | `uploads.svelte.ts` | 全局并发上传队列（小文件直传 + 大文件分片断点续传 + 进度追踪） |
| **`shared/i18n`** | `index.svelte.ts` | 语言标准化、`translate()` 插值引擎与后端错误模式匹配翻译 |
| | `locales/{zh-cn,zh-tw,en}.ts` | 独立拆分的三语词典文件（664 个键名 100% 严格对齐） |
| **`shared/actions`** | `backdrop.ts` / `portal.ts` / `thumb.ts` | 弹窗背板、顶层 Portal 挂载（规避 Backdrop Root 模糊失效）、双优先级缩略图加载队列（`MAX_CONCURRENT=6`, `MAX_CACHE=512`） |
| **`shared/components`** | `FileIcon.svelte` / `ImageViewer.svelte` / `ActivitySpinner.svelte` / `TopMenuButton.svelte` / `TaskCenter.svelte` / `UserAvatar.svelte` | 跨模块复用基础组件与统一视口居中加载指示器 |
| **`shared/utils`** | `clipboard.ts` / `spreadsheet.ts` | 剪贴板兼容工具与电子表格解析/导出辅助 |
| **`modules/*`** | `auth/Login.svelte` | 多风格登录视图 |
| | `fs/{FileBrowser,ArchiveModal}.svelte` | 文件列表/宫格视图、右键菜单与全格式属性弹窗、压缩包浏览与解压 |
| | `player/MediaPlayer.svelte` | 三级播放调度播放器、悬停缩略图预览条、音轨/字幕切换与在线字幕检索 |
| | `office/{DocumentWorkspace,markdown}.svelte/.ts` | OnlyOffice 集成、PDF/Office/PPTX 预览与独立纯函数 GFM Markdown 渲染引擎 |
| | `downloader/DownloaderPanel.svelte` | 四引擎统一任务面板、磁力/种子预检与单行固定高度筛选栏 |
| | `settings/SettingsPage.svelte` | 滚动同步设置页、主题外观/壁纸、WebDAV、TLS 证书、二级抽屉式账号与分享管理 |

---

## 4. 端到端请求生命周期与中间件管线

每一条进入 KoraFS 的 HTTP/HTTPS 请求均按严格顺序穿越以下洋葱模型：

```text
Client / Reverse Proxy (Nginx / Caddy / Traefik)
  │
  ├─► [1] TCP Listener (socket2 IPv4+IPv6 双栈 / 回环) 或 Native rustls HTTPS Listener (TLS 1.2/1.3)
  │
  ├─► [2] TraceLayer (结构化请求日志，输出至 stdout -> systemd-journald)
  │
  ├─► [3] security_middleware (安全响应头注入 + 扫描器敏感路径/双重编码探针拦截)
  │
  ├─► [4] https_redirect_middleware (启用原生 HTTPS 且开启跳转时，对非健康检查/ACME 的 HTTP 请求返回 307)
  │
  ├─► [5] CompressionLayer + KoraCompressPredicate (对 JSON/HTML/CSS/JS/SVG 启用 Brotli/Gzip；自动跳过 206 Range、音视频、压缩包、SSE `no-transform`)
  │
  ├─► [6] Axum Router 分发 (/api/v1/* | /d/{token}/* | /dl/{ticket}/* | /webman/* | SPA Fallback)
  │
  ├─► [7] AuthUser Extractor (验证 HttpOnly JWT Cookie 与数据库密码指纹，识别 admin / member / readonly / hidden 权限)
  │
  ├─► [8] Sandbox::resolve_for_user (路径规范化、软链接真实路径逃逸检测、禁止敏感目录、只读与隐藏项强制拦截)
  │
  └─► [9] Domain Handler (通过 FromRef 提取最小子状态执行业务，变更通过 fs_events 广播至 SSE 客户端)
```

---

## 5. 核心子系统深度设计

### 5.1 存储层与 SQLite 平滑演进
- **并发模型**：启用 `WAL`（Write-Ahead Logging）模式与合理 `busy_timeout`，后台 `janitor` 每 5 分钟执行一次 `PRAGMA wal_checkpoint(TRUNCATE)` 防止 WAL 文件无限增长。
- **迁移策略**：`crates/korafs-core/migrations/0001_init.sql` 为 v1.0.0 冻结基线；后续所有 Schema 演进通过新增顺序编号 SQL 文件（`0002_<feature>.sql`）由 `sqlx::migrate!` 自动幂等执行，彻底杜绝运行时手写 `ALTER TABLE` 碎片。

### 5.2 文件系统、流式 ZIP 与后台任务引擎
- **目录统计缓存**：`ops/listing.rs` 维护按 `(PathBuf, show_hidden)` 索引的 `DirSummaryCache`，任何写入/重命名/删除/上传/WebDAV 变更均通过 `invalidate_dir_cache_for` 沿祖先链级联失效，确保目录项数与总大小实时准确。
- **原子回收与后台任务**：批量删除先全量校验权限与存在性，再原子移入 `.korafs_trash_`；复制/移动/压缩/解压统一注册到 `tasks` 表与 `core.task_tokens` 取消令牌表，支持前端实时进度条与取消回滚。异常重启时 `main.rs` 自动将残留 `running` 任务置为 `failed` 并清理孤儿临时目录。
- **零落盘流式 ZIP**：`zip_stream.rs` 面向多文件与文件夹分享，先构造确定性文件清单（尊重隐藏项权限并跳过内部临时目录）精确计算 ZIP 总字节数（支持 `Content-Length`），随后边读边算 CRC32 流式输出，内存占用恒定且不占用额外磁盘空间。

### 5.3 三级媒体播放、A/V 同步与指纹字幕管线
- **播放决策链**：`decision.rs` 结合 `ffprobe` 轨道元数据与浏览器解码能力按优先级选择：
  1. `DirectPlay`：容器与音视频编码浏览器原生兼容，直接 HTTP Range 零拷贝直出。
  2. `DirectStreamRemux`：视频流直通复制（`-c:v copy`），仅重编码不兼容音轨为 48kHz AAC，并启用 `-noaccurate_seek` 关键帧对齐。
  3. `Transcode`：`hwaccel.rs` 按 `HW decode+encode → SW decode+HW encode → SW libx264` 顺序自动降级，覆盖 NVENC / QSV / VAAPI / AMF / RKMPP / V4L2M2M / VideoToolbox。
- **A/V 同步加固与僵尸进程防治**：统一注入 `-fflags +genpts+discardcorrupt`、`-muxdelay 0 -muxpreload 0`、`-avoid_negative_ts make_non_negative`、`-af aresample=async=1000`；`hls::spawn_reaper` 定期回收超过空闲阈值（默认 30s）未收到心跳的转码会话并终止 `ffmpeg` 进程树。
- **多源字幕精准打分**：`subtitle/` 结合视频文件指纹（迅雷 3×20KB SHA-1 CID、Shooter MD5、OpenSubtitles 64-bit `moviehash`）、时长容差、季集与番号（排除 `1900–2039` 年份误判）综合评分；仅在权威命中时预填 `detected_title`，外部下载链接强制执行公网 IP/SSRF 校验。

### 5.4 事件驱动缩略图与磁盘 I/O 防护
- **实时与后台双轨**：`watcher.rs` 基于 Linux `inotify` 监听挂载目录变化，通过防抖合并与子树归并抑制批量写入风暴；前台正在浏览的目录请求通过高优先级通道立即调度（`thumb_workers.max(4)`），系统空闲时由后台补全协程低速巡检。
- **四下载器活跃文件隔离**：`janitor::spawn_active_download_sync` 动态拉取 `DownloaderHub::active_download_paths()` 同步至 `ThumbManager`，叠加临时后缀与 `.aria2` sidecar 检测，彻底跳过下载中文件；文件下载完成后经稳定性退避自动触发补刷。

### 5.5 四引擎无 Root 静态二进制下载中心
- **统一供应层（`provision/`）**：四款引擎均默认零预装、仅监听 `127.0.0.1` 固定端口（`qBittorrent: 8080`、`Transmission: 9090`、`aria2: 6060`、`迅雷/xlp: 7070`），通过官方静态 Release 直接安装至 `~/.local/bin/`，其中 aria2 ZIP 包使用纯 Rust `flate2` 解压。
- **高并发防冲突与容错**：
  - `DownloaderHub` 维护 **120 秒内存提交台账** 与 `.torrent` 真实 bencode SHA-1 `info_hash` 提取，跨引擎并发提交同一资源时自动附加引擎后缀隔离（保留真实文件扩展名，qBittorrent 同步隔离 `savepath`）。
  - 维护按引擎 **25 秒快照容错缓存**，单个引擎短暂 RPC 抖动不拖垮全局列表。
  - 三款 BT 引擎默认关闭做种（`ratio=0` / `seed-time=0`），内置公共 Tracker 120s 热缓存与后台预热，磁力元数据预检阶段使用 Drop-safe 守卫自动清理临时 `[METADATA]` 任务与暂存目录。

### 5.6 前端渲染与交互架构
- **毛玻璃与合成层隔离**：自定义壁纸独立承载于 `body::before`（`contain: strict` + `translateZ(0)`）；顶栏下拉菜单通过 `portal.ts` 挂载至文档顶层，所有进场动画直接作用于叶子表面节点，彻底杜绝祖先 Backdrop Root 引发的毛玻璃透明度闪变。
- **统一弹簧动效与零 CLS 布局**：全站转场统一采用 `--ease-spring`（200–240ms，仅合成 `opacity`/`transform`）；异步模块（WebDAV、分享摘要、账号摘要、迅雷状态、下载器筛选栏）全部锁定固定容器高度，异步数据到达零垂直位移。
- **多端适配与三语解耦**：`app.svelte.ts` 通过三条件零误判检测锁定移动端软键盘弹出时的 `--bg-lock-h` 并自动隐藏底部固定浮层；`web/src/shared/i18n/locales/` 按语言独立拆分三份词典文件，构建时零冗余、易维护。

---

## 6. 部署拓扑与可观测性

- **推荐公网拓扑**：`公网客户端 (HTTPS 443) ──► Nginx / Caddy / Traefik (TLS 1.2/1.3 + HSTS + default_server) ──► KoraFS (127.0.0.1:8090)`；内网直连场景亦可通过原生 `rustls`（默认 `8443`）热加载 PEM 证书，并支持 `--disable-tls` 紧急回退 HTTP。
- **自动化部署与零残留生命周期**：`deploy/korafs.service` 通过 `deploy/korafs-prepare.sh` 自动准备 `ffmpeg`/`ffprobe`/`7z`、运行目录与属主权限；主程序与四款下载器全部禁止写入无上限独立 `.log` 文件，统一由 `systemd-journald` 托管日志轮转；`--uninstall` / `--uninstall-all` 在移除服务账号前跨 HOME 解析并清理所有运行残留，同时严格保护用户存储目录中的业务文件。
