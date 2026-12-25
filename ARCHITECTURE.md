# KoraFS 架构说明

本文档说明 KoraFS 的模块结构、数据流、并发与安全机制，以及构建和部署流程。模块边界与工程规范见 [`BOUNDARIES.md`](./BOUNDARIES.md)。

---

## 1. 项目定位

KoraFS 是一款面向自托管 VPS、家庭服务器与团队 NAS 的**单文件私有云盘**，集成文件管理、三级在线音视频播放与字幕匹配、浏览器端文档与代码预览编辑、四引擎用户态离线下载、HMAC 签名流式分享及独立 WebDAV 服务。

## 2. 核心技术栈

| 层次 | 技术与版本策略 | 用途 |
| :--- | :--- | :--- |
| 后端语言与运行时 | Rust Edition `2024`（Stable）、`Tokio` | 异步高并发服务运行时 |
| HTTP 与 TLS | `Axum 0.8`、`Hyper 1`、`Tower 0.5`、`tower-http 0.6`、`rustls 0.23`、`tokio-rustls 0.26` | REST/SSE/WebDAV 路由、中间件、压缩、原生 HTTPS |
| 数据与认证 | `SQLx 0.8`（SQLite WAL）、`Argon2 0.5`、`jsonwebtoken 9`、`hmac` / `sha2` | 嵌入数据库迁移、密码哈希、JWT 与签名校验 |
| 网络与工具 | `reqwest 0.12`（`rustls-tls`）、`clap 4`、`dashmap 6`、`flate2 1`、`rust-embed 8`、`rcgen 0.13`、`x509-parser 0.16` | 下载器 RPC、字幕检索、CLI、单文件嵌入、自签与证书校验 |
| 前端框架 | `Svelte 5`（Runes）、`TypeScript`、`Vite 8`、`Tailwind CSS v4` | 单页前端应用，支持简体中文、繁体中文与英文 |
| 媒体与文档 | `hls.js`、`PDF.js`、`JSZip`、`read-excel-file` | HLS 播放、PDF/Office/PPTX/CSV 浏览器端解析 |
| 外部按需生态 | `ffmpeg` / `ffprobe`、`7z` / `7za`、qBittorrent / aria2 / Transmission / 迅雷、OnlyOffice | 转码与缩略图、压缩包、离线下载、可选协同办公 |
| CI/CD | GitHub Actions（`ubuntu-latest`、Node `24` LTS、Rust stable） | 持续集成、自动化测试与发布包构建 |

## 3. 整体系统架构

```mermaid
graph TD
    SRV["korafs-server (二进制入口: HTTP/TLS、路由、更新、CLI、卸载、守护)"]
    FS["korafs-fs (文件 CRUD、属性、上传、流式 ZIP、任务仓库、归档、搜索、WebDAV)"]
    MED["korafs-media (探测、播放决策、硬件加速、HLS、指纹字幕、缩略图、inotify)"]
    OFF["korafs-office (OnlyOffice 配置签发、原文件代理、JWT 回调保存)"]
    DL["korafs-downloader (四引擎适配、bencode 种子解析、无 Root 供应、容错快照)"]
    AUTH["korafs-auth (Argon2、JWT、会话指纹、HMAC 分享签名、多账号 RBAC)"]
    CORE["korafs-core (build_info、配置、SQLite、沙箱、HTTP 流、反代解析、错误)"]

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

- 单向模块依赖（DAG）：业务 Crate 之间不互相依赖。
- 状态投影采用 Axum `FromRef<AppState>`：`CoreState`、`Arc<HlsManager>`、`Arc<ThumbManager>`、`Arc<SubtitleManager>`、`Arc<WebDavManager>`、`Arc<DownloaderHub>`、`Arc<TlsManager>`。

## 4. Rust 后端结构

| Crate | 核心模块 | 职责 |
| :--- | :--- | :--- |
| `korafs-core` | `build_info.rs` | 构建与版本元数据（`PKG_VERSION`、`APP_VERSION`、`USER_AGENT`、`git_sha()`、`build_time()`、`build_target()`、`version_summary()`） |
| | `config.rs` | YAML 配置模型、`#[serde(default)]` 前向兼容、占位符密钥拒收、`0600` 原子落盘 |
| | `context.rs` | `CoreState`、反代头与 `RequestPeerInfo` 信任校验、动态外部 URL 解析、磁盘空间查询 |
| | `db.rs` | SQLite WAL 连接池、`sqlx::migrate!` 自动迁移、孤立缩略图清理 |
| | `error.rs` | 统一 `AppError` 与 HTTP 状态码/JSON 错误体映射（内部错误脱敏日志） |
| | `http_stream.rs` | `STREAM_READ_BUFFER_SIZE`（256 KiB）、HTTP Range、`X-Accel-Redirect`、乐观锁版本头 |
| | `net.rs` | 公网/私网 IP、回环 URL 校验与受信任代理判定 |
| | `sandbox.rs` | `MountTable`、路径规范化、祖先只读继承、软链接逃逸拦截、保留段阻断 |
| | `migrations/0001_init.sql` | 初始数据库 Schema（增量迁移基线） |
| `korafs-auth` | `password.rs` | Argon2id 密码哈希与异步 `spawn_blocking` 校验 |
| | `jwt.rs` | `AuthUser` Extractor、JWT 签发/验签、密码指纹即时吊销、`HttpOnly` Cookie |
| | `share_sign.rs` | HMAC-SHA256 分享签名、过期与防篡改校验 |
| | `handlers.rs` | 登录/登出/个人信息/管理员多账号 CRUD 与权限撤销清理 |
| `korafs-fs` | `tasks.rs` | 后台任务仓库与 `/api/v1/tasks*` 控制器（`create_task`、`update_task`、`list_tasks`、`get_task`、`cancel_task`、`cleanup_stale_tasks`、`remove_stale_tmp_artifacts`） |
| | `ops/{mod,listing,properties,transfer}.rs` | 目录列表与 `DirSummaryCache`、全格式属性探测、删除/复制/移动/重命名/文本读写 |
| | `upload.rs` | 1-RTT 直传与分片断点续传上传会话 |
| | `archive.rs` | 7z 压缩包浏览、Zip-Slip 清洗、异步压缩/解压任务引擎 |
| | `stream.rs` | 鉴权下载、一次性直链票据（`/dl/{ticket}`）、账号隔离分享与 `/d/{token}` 下载 |
| | `zip_stream.rs` | 基于查表 CRC32 的流式单 ZIP 打包器（支持 Range 切片） |
| | `search.rs` | 沙箱约束的递归文件名检索 |
| | `webdav.rs` | 独立端口 WebDAV 服务器与热重载 |
| `korafs-media` | `probe.rs` | 受 `probe_workers` 信号量限流的 `ffprobe` 解析与缓存 |
| | `decision.rs` | `DirectPlay` / `DirectStreamRemux` / `Transcode` 三级决策引擎 |
| | `hwaccel.rs` | NVENC / QSV / VAAPI / AMF / RKMPP / V4L2M2M / VideoToolbox 探测与超时保护 |
| | `hls.rs` | 原子准入控制（`MAX_HLS_SESSIONS = 4`）、A/V 同步转码、预览帧、`try_wait` 僵尸回收 |
| | `thumb.rs` | 单飞去重前台优先缩略图管线、下载器活跃路径隔离、损坏熔断 |
| | `watcher.rs` | Linux `inotify` 监听、防抖合并与子树归并 |
| | `subtitle/{mod,provider,query,transform}.rs` | 多源指纹字幕检索、SSRF 防护、格式保留解压、编码归一与 WebVTT 变换 |
| `korafs-office` | `onlyoffice.rs` | OnlyOffice 文档配置签发、原文件流代理与严格 JWT 声明校验回调 |
| `korafs-downloader` | `model.rs` | 统一 `DownloadTask` / `InspectFile` / `TaskFileEntry` 与扩展名分类 |
| | `common.rs` | 四引擎共用目录解析、文件速度分摊等纯函数辅助 |
| | `torrent.rs` | 纯 Rust Bencode + SHA-1 + UTF-8 `.torrent` 元数据解析 |
| | `hub/{mod,access,naming,handlers}.rs` | 单飞容错快照、600s 去重隔离、权限隔离、`zero_residue` 清理、`/api/v1/downloads*` |
| | `provision/{mod,detect,status,install,lifecycle}.rs` | 用户态无 Root 静态二进制探测、安装、更新、卸载与进程守护 |
| | `qb.rs` / `aria2.rs` / `transmission.rs` / `xunlei.rs` | 四引擎 RPC 适配（含 `aria2` 内存持久化缓存、删除墓碑与 qB/TR/迅雷安全守卫） |
| | `filter.rs` / `trackers.rs` | 广告文件过滤与带单飞锁的公共 Tracker 热缓存 |
| `korafs-server` | `main.rs` | 引导启动、双栈监听绑定、优雅停机（保存 aria2、停 WebDAV/TLS、杀 HLS） |
| | `cli.rs` | `clap` CLI、`OsRng` 随机密码生成、管理员初始化与 `--version` 构建信息 |
| | `state.rs` | `AppState` 与 `FromRef` 投影实现 |
| | `security.rs` | 安全响应头、路径穿越/双重编码扫描器拦截 |
| | `tls.rs` | 原生 `rustls` HTTPS 监听、证书验证、自签与原子热重载 |
| | `janitor.rs` | 过期分享/票据/分片/临时产物/WAL 截断与活跃下载路径同步守护 |
| | `uninstall.rs` | 卸载向导（清理运行文件与托管组件，保留用户存储目录） |
| | `routes/{mod,settings,update,downloaders,tls,xunlei_proxy,events,static_assets}.rs` | 模块化 HTTP/SSE/代理/内嵌 SPA 路由装配 |

## 5. Svelte 前端结构

| 目录 | 模块 | 职责 |
| :--- | :--- | :--- |
| `web/src/main.ts` | 入口 | 移动端软键盘 `--bg-lock-w`/`--bg-lock-h` 与边缘手势抑制、挂载 `App.svelte` |
| `web/src/App.svelte` | 根壳层 | 路由/视图切换、版本变更自动刷新、全局浮层装配 |
| `web/src/app.css` | 样式基线 | Tailwind v4、六套毛玻璃主题变量、弹簧动效、`prefers-reduced-motion` |
| `web/src/shared/api/client.ts` | API 客户端 | 统一 `fetch`、Cookie 鉴权、401 通知、标准化错误模型 |
| `web/src/shared/stores/` | `app.svelte.ts` / `tasks.svelte.ts` / `uploads.svelte.ts` | Svelte 5 Runes 全局状态、后台任务轮询（含 `sessionGen`）、分片上传队列 |
| `web/src/shared/i18n/` | `index.svelte.ts` + `locales/{zh-cn,zh-tw,en}.ts` | 三语词典与错误模式翻译 |
| `web/src/shared/actions/` | `backdrop.ts` / `portal.ts` / `thumb.ts` | Portal 顶层挂载、双优先级缩略图加载队列 |
| `web/src/shared/components/` | `ActivitySpinner`, `FileIcon`, `ImageViewer`, `TaskCenter`, `TopMenuButton`, `UserAvatar` | 跨模块复用 UI 基础组件 |
| `web/src/shared/utils/` | `clipboard.ts`, `shortcuts.ts`, `spreadsheet.ts`, `useDndScrolling.ts`, `viewport.ts` | 剪贴板、快捷键编辑态识别、电子表格解析、拖拽滚动与视口锁定 |
| `web/src/modules/` | `auth/Login.svelte`, `fs/{FileBrowser,ArchiveModal,DragLayer}.svelte`, `player/MediaPlayer.svelte`, `office/{DocumentWorkspace,StaleVersionConfirm,markdown}.*`, `downloader/DownloaderPanel.svelte`, `settings/SettingsPage.svelte` | 六大业务模块（基于 Svelte 5 Runes） |

## 6. 单二进制构建方式

前端通过 `vite build` 编译至 `web/dist/`，随后 Rust 编译期由 `rust-embed` 将 `web/dist/` 完整嵌入 `korafs` 可执行文件。发布构建参数为 `cargo build --release --locked -p korafs-server`（开启 `opt-level = 3`、`lto = "thin"`、`codegen-units = 1`、`strip = true`）。

## 7. 静态资源嵌入方式

`crates/korafs-server/src/routes/static_assets.rs` 使用 `#[derive(RustEmbed)]` 封装 `web/dist/`。带哈希的静态资源下发 `Cache-Control: immutable`，`index.html` 禁止强缓存并动态注入主题初始变量与版本探测元数据；非 `/api`、`/d`、`/dl`、`/webman` 路径回退至 SPA 入口。

## 8. API 架构

全部业务接口位于 `/api/v1/*`：`/health`（含 `version`/`commit`/`built_at`/`target`）、`/public/{ui,bg,icon}`、`/auth/*`、`/admin/users*`、`/settings*`（含 `webdav`/`tls`/`downloaders`）、`/system/update*`、`/mounts`、`/fs/*`（CRUD/搜索/属性/直传/分片/归档/缩略图/SSE）、`/tasks*`、`/shares*`、`/media/{probe,preview,hls/*,subtitle/*}`、`/office/*`、`/downloads*`。公开下载位于 `/d/{token}` 与 `/dl/{ticket}`。`/api/v1/fs/archive/entry` 恒返回 `404`。

## 9. SQLite 数据层

启用 `WAL` 与 `busy_timeout`，每 5 分钟由 `janitor` 执行 `PRAGMA wal_checkpoint(TRUNCATE)`。初始表结构定义于 `crates/korafs-core/migrations/0001_init.sql`（`users`、`shares`、`direct_tickets`、`thumb_cache`、`upload_sessions`、`tasks`）。已发布迁移文件保持不变，后续变更通过新增递增迁移文件完成。数据库查询出错时不执行磁盘缓存清理。

## 10. 文件系统层

`ops/listing.rs` 维护按 `(PathBuf, show_hidden)` 索引的 `DirSummaryCache` 并沿祖先链级联失效；`ops/transfer.rs` 使用先校验后原子移入 `.korafs_trash_` 的删除机制与可取消复制/移动跟踪器；`upload.rs` 实现小文件 1-RTT 直传与大文件断点续传；`zip_stream.rs` 对多文件与目录分享执行纯内存查表 CRC32 流式打包，不产生临时文件。

## 11. 用户权限体系

支持三种角色：`admin`（管理员）、普通读写账号、只读账号（`readonly`）。每个非管理员账号可绑定独立 `root_dir` 与显式 `allow_hidden` 开关；权限撤销即时取消后台任务、清理隐藏分享/直链票据与分片上传临时目录。

## 12. 认证与会话体系

登录采用 Argon2id 校验并签发 `HttpOnly` JWT Cookie。JWT 载荷包含密码哈希指纹；修改密码后旧 Cookie 立即失效并返回 `401`。公开分享链接使用独立 `share_hmac_secret` 计算 HMAC-SHA256 签名并校验过期时间与下载次数上限。

## 13. 文件沙箱

所有路径操作统一经过 `korafs-core/src/sandbox.rs`：`clean_relative` 拦截 `..` 与 `\0`；`is_forbidden_segment` 阻断 `.git`、`.env`、`.korafs_*` 与 `.korafs-meta`；`resolve_for_user` / `resolve_logical_leaf_for_user` 执行规范化及软链接逃逸检测，并强制只读账号 `allow_hidden = false`。尚未创建的隔离根目录会回溯规范化最近存在祖先以继承只读属性。

## 14. 后台任务系统

`korafs-fs/src/tasks.rs` 统一管理删除、复制、移动、压缩与解压任务的创建、进度更新与取消。所有更新 SQL 均携带 `AND status='running'`，终态（`done`/`failed`/`cancelled`）不可被覆写。服务重启时 `cleanup_stale_tasks` 统一收敛残留任务并清理 `.korafs_tmp_*` / `.korafs_trash_*` 孤儿产物。

## 15. 事件推送机制

`routes/events.rs` 通过 `CoreState::fs_events` 广播频道提供 `/api/v1/fs/events` SSE 实时流，下发 `X-Accel-Buffering: no`，并在 `RecvError::Lagged` 时重新校验会话撤销状态，避免权限变更后继续接收事件。

## 16. 媒体处理系统

`probe.rs` 通过受 `probe_workers` 限流的信号量调用 `ffprobe`；`decision.rs` 执行 `DirectPlay → DirectStreamRemux → Transcode` 三级决策；`hwaccel.rs` 对探测命令施加 5 秒超时与 `Stdio::null()`，覆盖多平台硬解与软解回退；`hls.rs` 通过准入互斥锁强制原子 `MAX_HLS_SESSIONS = 4`，记录子进程退出状态并定期 `try_wait()` 回收空闲会话与临时目录。

## 17. 字幕引擎

`subtitle/` 融合迅雷 3×20KB SHA-1 CID、Shooter 4 段 MD5 与 OpenSubtitles 64-bit `moviehash`，结合时长、季集与番号（排除 `1900–2039` 年份与 `SEASON`/`TRACK` 等通用词）打分。内置与自定义 HTTP 客户端统一启用 `PublicOnlyDnsResolver` 与 `.no_proxy()` 防 SSRF；解压保留 `.ass`/`.ssa` 真实扩展名并拦截空/损坏负载。

## 18. 缩略图系统

`thumb.rs` 与 `watcher.rs` 构成事件驱动 + 前台优先双轨管线：规范化排除路径防止相对 `thumbs_dir` 自触发死循环；通过 `DashMap<String, Arc<Notify>>` 合并同键并发渲染请求；后台协调协程独立消费 `inotify` 事件与删除清理，不被前台退让休眠阻塞；通过 `DownloaderHub::active_download_paths()` 彻底跳过下载中文件。

## 19. 下载器统一管理

`korafs-downloader` 以 `DownloaderHub` 统一托管四款用户态无 Root 静态二进制引擎（`127.0.0.1` 固定回环端口：qB `8080`、TR `9090`、aria2 `6060`、迅雷 `7070`）。`torrent.rs` 统一解析 `.torrent`（支持 UTF-8 字段）；`hub/mod.rs` 维护按引擎独立代次的单飞快照与 180s 容错兜底；`aria2` 使用内存缓存 + 后台落盘 + 删除墓碑避免主循环阻塞与幽灵复活；qB/TR 默认零做种且跳过 PT 私有种子 Tracker 注入。

## 20. WebDAV

`korafs-fs/src/webdav.rs` 提供独立端口 WebDAV 服务（支持热启停与只读/读写切换），实现大小写不敏感 Basic Auth、ETag、`PUT /` 逃逸拦截、符号链接安全的 `DELETE`/`MOVE`、受深度与条目上限保护的迭代 `COPY` 及目录缓存失效联动。

## 21. 文件分享

支持单文件、多文件与目录级分享；多文件与目录通过 `zip_stream.rs` 流式输出单个 ZIP（`PK\x03\x04`）。`purge_shares_for_path` 覆盖管理员操作隔离目录时的 `"dir:<user_root>"` 前缀分享记录。

## 22. HTTPS/TLS

原生 `rustls`（TLS 1.2/1.3）支持部署期导入或 Web 管理页上传 PEM 证书与私钥，或签发自签名证书。所有变更由 `TLS_OP_LOCK` 串行化，内存校验公私钥匹配后以 `0600` 原子写入（出错清理 `.tmp` 与新建文件），支持无重启热重载、HTTP→HTTPS 跳转与 `--disable-tls` 紧急回退。

## 23. 配置管理

`config.yaml` 以 `0600` 权限保存；`Config` 字段统一声明 `#[serde(default)]` 保证前向兼容。加载时强制校验密钥强度（拒绝 `CHANGE_ME` / `replace_with_` 占位符，要求 `jwt_secret != share_hmac_secret`，启用 OnlyOffice 时强制 ≥32 字节 `office.jwt_secret`）。运行时热更新先在 `spawn_blocking` 持久化成功后再提交内存 `live_config`。

## 24. 日志系统

后端统一使用 `tracing` / `tracing-subscriber` 输出至 `stdout`/`stderr`，由 `systemd-journald` 托管轮转；主程序与四款下载器全部禁止生成无上限独立 `.log` 文件。内部错误通过 `AppError` 脱敏，仅在服务端日志打印细节。

## 25. 进程管理

主服务由 `systemd` 以低权限 `korafs:korafs`（`UMask=0077`、`CAP_NET_BIND_SERVICE`）托管；`ExecStartPre=+/opt/korafs/deploy/korafs-prepare.sh` 负责依赖与目录权限准备。所有 `ffmpeg`/`ffprobe`/`7z` 子进程配置 `kill_on_drop(true)` 与 `Stdio::null()`；前台运行的迅雷 `xlp` 进程挂载异步 `child.wait()` 回收任务防止僵尸进程。

## 26. 错误处理

`korafs-core/src/error.rs` 集中定义 `AppError` 枚举（`BadRequest`、`Unauthorized`、`Forbidden`、`NotFound`、`Conflict`、`StaleVersion`、`Internal` 等），统一序列化为 `{ "code": "...", "message": "..." }` JSON 并记录未预期内部错误。

## 27. 并发模型

全部重 CPU（Argon2 哈希）、阻塞磁盘持久化（配置文件/aria2 状态/卸载/目录递归）及 `std::fs` 操作通过 `tokio::task::spawn_blocking` 或异步 `tokio::fs` 执行；全局配置写入使用独立互斥锁避免阻塞并发读；外部探测（`ffprobe`、字幕提取、缩略图）均受有界 `Semaphore` 与单飞去重保护。

## 28. 资源生命周期

优雅停机监听信号或在线更新触发的 `shutdown_token`，依次保存 `aria2` 会话、停止 WebDAV 与原生 TLS、回收全部 HLS `ffmpeg` 子进程、终止 `janitor` 与活跃下载同步协程、执行 SQLite WAL 截断。前端组件在 `onDestroy` 中统一清理定时器、`AbortController`、Blob URL 与事件监听器。

## 29. 安全设计

主要安全措施：低权限系统账号、路径沙箱与软链接防护、Zip-Slip 清洗、`@listfile` 参数注入阻断、SVG/HTML/JS 预览 `CSP: sandbox` + `nosniff`、SSRF 公网 DNS 校验、安全响应头与双重编码扫描器拦截、`OsRng` 随机初始化密码与 `0600` 敏感文件权限。

## 30. 测试架构

- **Rust 单元与集成测试**（`cargo test --workspace --locked`）：覆盖沙箱、Range、配置校验、JWT 吊销、HMAC 签名、任务终态防护、流式 ZIP、媒体决策、字幕指纹与 SSRF、bencode 解析、缓存代次隔离、TLS 与更新校验。
- **静态检查**（`scripts/ci-verify-source.mjs`）：校验版本一致性、`0001_init.sql` 校验和、Crate 依赖方向、`FromRef` 状态提取、代码规范、三语词典对齐、`-webkit-backdrop-filter` 顺序、Shell 语法与仓库内容检查。
- **前端单元测试**（`web/tests/frontend.test.mjs`）：验证 Markdown GFM/XSS 过滤、电子表格辅助、三语完整性与快捷键识别。
- **无头浏览器集成测试**（`scripts/ci-ui-regression.mjs`）：启动构建产物并用无头 Chromium 覆盖 `375×812`、`390×844`、`1440×900` 核心流程、权限隔离与页面溢出检查。

## 31. GitHub Actions

仓库工作流使用固定主版本：
- `.github/workflows/ci.yml`（`run-name: KoraFS CI`）：代码规范检查、前后端测试与构建、`clippy` 静态检查、二进制检查、无头浏览器集成测试、`BUILD_MANIFEST.json` 与 Artifact 上传。
- `.github/workflows/release.yml`（`run-name: KoraFS Release`）：响应 `v*` 标签与手动触发，完成构建校验后打包并发布 GitHub Release。

## 32. 远程构建

构建与自动化校验运行于 GitHub Actions `ubuntu-latest` 环境（稳定版 Rust 工具链与 Node.js `24` LTS），基于 `Cargo.lock` 与 `web/package-lock.json` 编译 `x86_64-unknown-linux-gnu` 目标二进制。缓存仅用于加速，无缓存环境下同样可完整构建。

## 33. 发布机制

每次正式发布以语义化标签 `vX.Y.Z` 触发 `KoraFS Release`，产物包含：`korafs-linux-amd64`、`korafs-linux-amd64.sha256`、`korafs-linux-amd64.tar.gz`、`korafs-linux-amd64.tar.gz.sha256`、`SHA256SUMS.txt` 与 `BUILD_MANIFEST.json`（含版本号、Commit SHA、目标平台、工具链版本、构建时间与 Run ID）。项目内更新检查与一键在线更新严格跟随 GitHub Releases `/releases/latest`（API 超时/异常自动回退 `302` 重定向解析）。

## 34. 生产环境部署流程

面向主流 Linux（`x86_64` / `systemd`）服务器的标准生产部署流程：升级或变更前先备份 `/opt/korafs/{korafs,config.yaml,data/korafs.db*,data/tls,.config/korafs-downloaders}`（若启用了迅雷则同步备份 `/var/packages/pan-xunlei-com`）→ 从 GitHub Releases 下载正式发布包与校验文件（或执行 `deploy/install.sh`）→ 核对 `SHA-256`、`BUILD_MANIFEST.json`、`ldd` 与 `--version` → 原子替换二进制并同步 `deploy/*` → `systemctl daemon-reload && systemctl restart korafs` → 核验服务日志、健康接口、存储读写、媒体转码、离线下载与多端 UI 状态。

## 35. 版本管理

项目版本号统一维护在 `Cargo.toml` `[workspace.package].version` 与 `web/package.json` `"version"`（及对应锁文件）中，对外发布标签遵循 `vX.Y.Z`。后端通过 `korafs_core::build_info` 汇总编译期 `KORAFS_VERSION` / `KORAFS_GIT_SHA` / `KORAFS_BUILD_TIME` / `KORAFS_BUILD_TARGET`；前端由 Vite `__KORAFS_VERSION__` 注入。已发布的数据库迁移文件 `0001_init.sql` 与第三方依赖版本独立维护。
