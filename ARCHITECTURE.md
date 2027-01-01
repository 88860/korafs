# KoraFS 架构说明

本文档说明 KoraFS 的系统架构、模块职责、核心机制、多端与全浏览器兼容设计、安全模型以及远程构建与生产部署流程。模块约束、行为规范与 CI 检查标准见 [`BOUNDARIES.md`](./BOUNDARIES.md)。

---

## 1. 项目定位

KoraFS 是一款面向自托管 VPS、家用服务器与团队 NAS 的**单文件私有云盘**。前后端打包为单一原生可执行文件，无需 Docker 或外部数据库，集成文件管理、三级在线音视频播放与多源指纹字幕、浏览器端文档与代码预览编辑（含可选 OnlyOffice 协同）、四引擎用户态离线下载、HMAC-SHA256 签名流式分享、独立端口 WebDAV、多账号目录隔离 RBAC 与原生 `rustls` HTTPS，内置简体中文（`zh-cn`）、繁体中文（`zh-tw`）与英文（`en`）三语界面。

## 2. 核心技术栈

| 层次 | 技术与版本策略 | 用途 |
| :--- | :--- | :--- |
| 后端语言与运行时 | Rust Edition `2024`（Stable，Resolver `3`）、`Tokio` | 异步并发服务运行时 |
| HTTP 与 TLS | `Axum 0.8`、`Hyper 1`、`Tower 0.5`、`tower-http 0.6`、`rustls 0.23`（`ring` 密码提供者）、`tokio-rustls 0.26` | REST/SSE/WebDAV 路由、中间件、压缩、原生 HTTPS |
| 数据与认证 | `SQLx 0.8`（SQLite WAL）、`Argon2 0.5`、`jsonwebtoken 9`、`hmac` / `sha2` | 嵌入数据库迁移、密码哈希、JWT 与签名校验 |
| 网络与工具 | `reqwest 0.12`（`rustls-tls`）、`clap 4`、`dashmap 6`、`flate2 1`、`rust-embed 8`、`rcgen 0.13`、`x509-parser 0.16` | 下载器 RPC、字幕检索、CLI、单文件嵌入、自签与证书校验 |
| 前端框架 | `Svelte 5`（Runes）、`TypeScript 7`、`Vite 8`、`Tailwind CSS v4` | 双端响应式单页应用与三语词典 |
| 媒体与文档 | `hls.js`、`pdfjs-dist/legacy`、`jszip`、`read-excel-file` | HLS 播放、PDF/Office/PPTX/CSV 浏览器端解析 |
| 外部按需生态 | `ffmpeg` / `ffprobe`、`7z` / `7za`、qBittorrent / aria2 / Transmission / 迅雷、OnlyOffice | 转码与缩略图、压缩包、离线下载、可选协同办公 |
| CI/CD | GitHub Actions（`ubuntu-latest`、Rust stable、Node.js `24` LTS） | 静态校验、前后端测试、无头浏览器回归与发布包构建 |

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

- 单向依赖 DAG：业务 Crate 之间无横向依赖，仅共同依赖 `korafs-core` 与 `korafs-auth`。
- 子状态投影：全部 HTTP Handler 通过 Axum `FromRef<AppState>` 提取所需子状态（`CoreState`、`Arc<HlsManager>`、`Arc<ThumbManager>`、`Arc<SubtitleManager>`、`Arc<WebDavManager>`、`Arc<DownloaderHub>`、`Arc<TlsManager>`），避免直接耦合 `State<AppState>`。

## 4. Rust 后端结构

| Crate | 核心模块 | 职责 |
| :--- | :--- | :--- |
| `korafs-core` | `build_info.rs` | 单一版本与构建元数据来源（`PKG_VERSION`、`APP_VERSION`、`USER_AGENT`、`git_sha()`、`build_time()`、`build_target()`、`version_summary()`） |
| | `config.rs` | YAML 配置模型、`#[serde(default)]` 前向兼容、占位符密钥拒收、`0600` 原子落盘 |
| | `context.rs` | `CoreState`、受信任反代头与 `RequestPeerInfo` 校验、`resolve_server_base_url`、磁盘空间查询 |
| | `db.rs` | SQLite WAL 连接池、`:memory:` 测试连接池适配、`sqlx::migrate!` 自动迁移、孤立缩略图清理 |
| | `error.rs` | 统一 `AppError` 与 HTTP 状态码/JSON 错误体映射（内部错误仅写入服务端日志） |
| | `http_stream.rs` | `STREAM_READ_BUFFER_SIZE`（256 KiB）、HTTP Range（`206`/`416`）、`X-Accel-Redirect`、`serve_resolved_optimal` 与 `serve_file_read_optimal_for_user`、乐观锁版本头 |
| | `net.rs` | 公网/私网 IP、回环 URL 校验与受信任代理 CIDR 判定 |
| | `sandbox.rs` | `MountTable`、`clean_relative`、`is_forbidden_segment`、`resolve_for_user` / `resolve_read_for_user` / `resolve_logical_leaf_for_user` / `effective_readonly_for_user`、`canonicalize_nearest_existing`、软链接逃逸拦截 |
| | `migrations/0001_init.sql` | 初始数据库 Schema（增量迁移基线，共 6 张表） |
| `korafs-auth` | `password.rs` | Argon2id 密码哈希与 `spawn_blocking` 异步校验 |
| | `jwt.rs` | `AuthUser` Extractor、JWT 签发/验签、密码哈希指纹即时吊销、`HttpOnly` Cookie |
| | `share_sign.rs` | HMAC-SHA256 分享签名、过期与防篡改校验 |
| | `handlers.rs` | 登录（双维度限流）、登出、个人信息、管理员多账号 CRUD 与权限撤销清理 |
| `korafs-fs` | `tasks.rs` | 后台任务仓库与 `/api/v1/tasks*` 控制器（`create_task`、`update_task`、`list_tasks`、`get_task`、`cancel_task`、`cleanup_stale_tasks`、`remove_stale_tmp_artifacts`） |
| | `ops/{mod,listing,properties,transfer}.rs` | 目录列表与 `DirSummaryCache`、全格式属性探测、去重删除与恢复、复制/移动/重命名/文本读写与 `default_conflict_overwrite` |
| | `upload.rs` | 小文件 1-RTT 直传、大文件分片断点续传、冲突前置校验与合并失败会话恢复 |
| | `archive.rs` | `7z` 压缩包在线浏览、Zip-Slip 清洗、目录软链接拦截、异步压缩/解压任务引擎 |
| | `stream.rs` | 鉴权下载、一次性直链票据（`/dl/{ticket}`）、账号隔离分享与 `/d/{token}` 下载（非阻塞 `tokio::fs::metadata`） |
| | `zip_stream.rs` | 基于查表 CRC32 的纯内存流式单 ZIP 打包器（无临时文件，支持 Range 切片） |
| | `search.rs` | 沙箱约束的递归文件名检索 |
| | `webdav.rs` | 独立端口 WebDAV 服务（热启停、Basic Auth、迭代 `COPY` 与 `/dav` 严格前缀解码） |
| `korafs-media` | `probe.rs` | 受 `probe_workers` 信号量限流的 `ffprobe` 解析与缓存 |
| | `decision.rs` | `DirectPlay` / `DirectStreamRemux` / `Transcode` 三级决策引擎 |
| | `hwaccel.rs` | NVENC / QSV / VAAPI / AMF / RKMPP / V4L2M2M / VideoToolbox 5s 超时探测、真实 DRI 设备节点缓存与软件回退 |
| | `hls.rs` | 原子准入控制（`MAX_HLS_SESSIONS = 4`）、A/V 同步转码、首分片异常感知、`.m3u8` `HEAD`/禁缓存、分片 Range `206`/`416`、预览帧、`try_wait` 僵尸回收 |
| | `thumb.rs` | 前台优先单飞去重缩略图管线、下载器活跃路径隔离、损坏熔断 |
| | `watcher.rs` | Linux `inotify` 监听、防抖合并与子树归并 |
| | `subtitle/{mod,provider,query,transform}.rs` | 多源指纹字幕检索、`PublicOnlyDnsResolver` + `.no_proxy()` SSRF 防护、格式保留解压、编码归一与 WebVTT 变换 |
| `korafs-office` | `onlyoffice.rs` | OnlyOffice 文档配置签发（含 `user_root` 的 `doc_key_hash`）、原文件代理与严格 JWT 验签回调 |
| `korafs-downloader` | `model.rs` | 统一 `DownloadTask` / `InspectFile` / `TaskFileEntry` 与零分配 `VIDEO_EXTS` 扩展名分类 |
| | `common.rs` | 四引擎共用 `is_loopback_url`、`build_engine_client`、`shared_stateless_client`、`canonical_engine`、`resolve_optional_dir`、`url_encode_component`、`file_mtime_ms`、`resolve_effective_dir`、`allocate_file_dl_speed`、`decode_base64_lenient`、`is_bt_uri` |
| | `torrent.rs` | 纯 Rust Bencode + SHA-1 + UTF-8 `.torrent` 元数据解析与 `scan_torrent_files` 扫描 |
| | `hub/{mod,access,naming,handlers}.rs` | 独立代次单飞 SWR 容错快照（`800ms` 快捷等待 + `2.5s` 失败退避）、有界 `active_download_paths`、600s 去重隔离、权限隔离、`validate_download_url_for_user`、精确零残留清理、`/api/v1/downloads*` |
| | `provision/{mod,detect,status,install,lifecycle}.rs` | 用户态无 Root 官方静态二进制探测、同目录原子替换安装/更新、卸载与 `xlp` 进程回收（统一 `inspect_engine_status` 与镜像下载器） |
| | `qb.rs` / `aria2.rs` / `transmission.rs` / `xunlei.rs` | 四引擎 RPC 适配（`aria2` 路径键内存缓存 + 写锁异步落盘 + `60s` 墓碑与完整三分片校验、qB v4/v5 兼容 + 单飞登录 + 异步 `has_video`、TR 共享客户端 + 批量路径 + `180s` 自愈冷却、迅雷鉴权单飞 + `402`/分页防清空 + 目录保护与 `.bt` 清理守卫） |
| | `filter.rs` / `trackers.rs` | 广告文件过滤（`LazyLock` 预编译正则）与 `AtomicBool` 单飞公共 Tracker 热缓存 |
| `korafs-server` | `main.rs` | 引导启动、双栈监听绑定、优雅停机（保存 aria2、停 WebDAV/TLS、回收 HLS、截断 WAL） |
| | `cli.rs` | `clap` CLI、`OsRng` 无偏随机密码生成、管理员初始化与 `--version` 构建信息 |
| | `state.rs` | `AppState` 与 `FromRef` 投影实现 |
| | `security.rs` | 安全响应头、路径穿越/双重编码扫描器拦截 |
| | `tls.rs` | 原生 `rustls` HTTPS 监听、`TLS_OP_LOCK` 串行化证书验证、自签与原子热重载 |
| | `janitor.rs` | 过期分享/票据/分片/临时产物（保护活跃 `task_tokens`）/WAL 截断与活跃下载路径同步守护 |
| | `uninstall.rs` | 卸载向导（清理运行文件与托管组件，完整保留用户存储目录） |
| | `routes/{mod,settings,update,downloaders,tls,xunlei_proxy,events,static_assets}.rs` | 模块化 HTTP/SSE/代理/在线更新（含 `302` 回退）/内嵌 SPA 路由装配 |

## 5. Svelte 前端结构与多端交互体系

### 5.1 目录与模块结构

| 目录 / 文件 | 模块 | 职责 |
| :--- | :--- | :--- |
| `web/index.html` | HTML 壳 | `color-scheme`、`viewport-fit=cover`、`interactive-widget=resizes-content`、首屏主题与壁纸尺寸锁预设、固定背景层 `#korafs-bg-layer` |
| `web/src/main.ts` | 入口 | `Promise.withResolvers` / `Object.hasOwn` 兼容垫片、触屏壁纸尺寸锁（`100lvh` 探针 + `data-kb-open` 检测）、挂载 `App.svelte` |
| `web/src/App.svelte` | 根壳层 | Hash 路由同步、`pageshow` BFCache 复核、版本变更自动单次刷新、跨平台返回调度、`:root[data-media-playing]` 联动、全局浮层装配 |
| `web/src/app.css` | 样式基线 | Tailwind v4、六套毛玻璃主题变量、固定背景层样式、`--ease-spring` 动效、`prefers-reduced-motion` |
| `web/src/shared/api/client.ts` | API 客户端 | 统一 `fetch`、Cookie 鉴权、401 通知、标准化错误模型 |
| `web/src/shared/stores/` | `app.svelte.ts` / `tasks.svelte.ts` / `uploads.svelte.ts` | Svelte 5 Runes 全局状态、`CloseWatcher` 单哨兵生命周期、双层同步缓存、后台任务轮询（含 `sessionGen`）、分片上传队列 |
| `web/src/shared/i18n/` | `index.svelte.ts` + `locales/{zh-cn,zh-tw,en}.ts` | 三语词典与错误模式翻译（键与 `{placeholder}` 占位符严格一致） |
| `web/src/shared/actions/` | `backdrop.ts` / `portal.ts` / `thumb.ts` | 遮罩关闭、Portal 顶层 `document.body` 挂载、共享 `IntersectionObserver` + O(1) 引用计数 Blob 缩略图队列与播放期暂停/恢复 |
| `web/src/shared/components/` | `ActivitySpinner`, `FileIcon`, `ImageViewer`, `TaskCenter`, `TopMenuButton`, `UserAvatar` | 跨模块复用 UI 基础组件 |
| `web/src/shared/utils/` | `clipboard.ts`, `format.ts`, `platform.ts`, `shortcuts.ts`, `spreadsheet.ts`, `useDndScrolling.ts`, `viewport.ts` | 剪贴板、数值与时间格式化、跨终端平台与合成器特征识别、快捷键编辑态识别、电子表格纯工具与懒加载、拖拽滚动、视口高度锁定缓存 |
| `web/src/modules/` | `auth/Login.svelte`, `fs/{FileBrowser,ArchiveModal,DragLayer}.svelte`, `player/MediaPlayer.svelte`, `office/{DocumentWorkspace,StaleVersionConfirm,markdown}.*`, `downloader/DownloaderPanel.svelte`, `settings/SettingsPage.svelte` | 六大业务模块（全部基于 Svelte 5 Runes） |

### 5.2 跨终端平台与合成器识别（`web/src/shared/utils/platform.ts`）

所有平台差异判定统一收口于 `platform.ts`，避免各组件重复编写 UA 正则：

- **iOS / iPadOS（`isIosTouchEnv` / `isIosTouchDevice`）**：匹配 `iPhone|iPad|iPod` 以及桌面 UA 模式的 iPadOS（`Macintosh` + `maxTouchPoints > 1`）。
- **触屏移动与平板终端（`isTouchMobileEnv` / `isMobileDevice`）**：匹配主指针 `(pointer: coarse)`、iOS/iPadOS、`Android`/`HarmonyOS`/`OpenHarmony`/`ArkWeb`（排除非触屏 `PC; OpenHarmony`）或 `userAgentData.platform`。
- **`CloseWatcher` 返回接管环境（`isAndroidCloseWatcherEnv` / `isAndroidCloseWatcherSupported`）**：要求运行时存在 `window.CloseWatcher`，排除 iOS/iPadOS、Windows（含二合一触控笔记本）、macOS、ChromeOS 与非触屏 `PC; OpenHarmony`，覆盖：
  - Android / HarmonyOS / 纯血鸿蒙 `OpenHarmony`（`ArkWeb`）手机与平板；
  - 开启「桌面版网站」模式（UA 伪装为 `X11; Linux x86_64`、`userAgentData.platform` 为 `"Linux"`）且主指针为 `pointer: coarse`、`maxTouchPoints > 0` 的安卓/鸿蒙平板、折叠屏与手机。
- **硬件视频 Underlay 合成保护环境（`usesMobileUnderlayCompositorEnv` / `usesMobileUnderlayCompositor`）**：排除 iOS/iPadOS、Windows、macOS 与 ChromeOS，覆盖全部 Android、HarmonyOS、`OpenHarmony` / `ArkWeb` 及处于「桌面版网站」触控态（`Linux` + `maxTouchPoints > 0` 且满足 `pointer: coarse` 或 `any-pointer: coarse`）的设备，用于启用播放器的无模糊浮窗防闪烁保护。

### 5.3 跨平台返回手势与路由导航

- **Hash 路由与 BFCache 恢复**：`#/files`、`#/downloads`、`#/settings`（含子面板段）均通过 `history.replaceState` 实时同步，刷新页面停留在当前位置且不制造多余历史记录；`pageshow`（`e.persisted`）触发时自动复核会话鉴权状态、版本更新与返回哨兵。
- **Android / HarmonyOS / `OpenHarmony`（支持 `CloseWatcher`）**：采用**单一活跃 `CloseWatcher` 哨兵**接管系统侧滑返回（任意时刻最多存活 `1` 个实例，触发 `onclose` 后同步重装）：
  - 不向历史栈压入 `history.pushState`，消除 Chromium 原生导航过渡的整页截图翻页动画；
  - 不挂载 `24px` 边缘 `touchstart` 拦截，避免与系统手势冲突；
  - 支持连续无点击侧滑逐级回退（上传冲突 → 任务面板 → 欢迎公告 → 图片查看器 → 播放器 → 文档工作区 → 设置子面板 → 取消列表多选 → 上级目录 → 回到文件主视图）；
  - 处于根目录且无浮层时，首次侧滑弹出「再按一次返回退出」提示并卸载哨兵 `2.2s`（期间再次侧滑直接交由系统退出，超时后自动重装哨兵）。
- **iOS / iPadOS（WebKit）**：在 `App.svelte`、`DocumentWorkspace.svelte` 与 `ImageViewer.svelte` 的左右 `24px` 边缘使用非被动 `touchstart.preventDefault()` 抑制 Safari / WKWebView 原生翻页快照动画，配合 `history.pushState` 逐级回退。
- **桌面端与旧版安卓**：桌面端（含 Windows 二合一触控笔记本与非触屏 `PC; OpenHarmony`）不启用 `CloseWatcher`，避免按 `Escape` 误退目录；不支持 `CloseWatcher` 的旧版安卓自动回退至 `history.pushState` 并在 `hasUAVisualTransition` 为真时抑制页面自身重复过渡动画。

### 5.4 主题、自定义壁纸与触屏视口尺寸锁

- **个性化外观**：内置 6 套深/浅色半透明毛玻璃主题（`carbon_dark`、`porcelain_light`、`obsidian_ember`、`slate_mist`、`graphite_indigo`、`warm_linen`）与自定义色板；毛玻璃不透明度支持 `20%–100%`（默认 `68%`）；背景模式支持 `dots`、`grid`、`custom`（历史值 `kora_grid` 自动归一为 `grid`）；内置 6 款站点图标与自定义图标上传；支持 `folded`（默认）、`vivid`、`minimal`、`pastel` 四套文件图标主题。
- **登录页样式与单层预览**：内置 `focused`、`split`、`elevated`、`clock`、`minimal` 5 种登录页样式；设置中心实时预览期间联动 `appStore.loginPreviewActive` 隐藏底层设置弹窗与任务浮层、保持单一壁纸图层无重影，预览切换栏固定「退出预览」按钮并双向同步深浅主题。
- **独立固定壁纸层**：自定义壁纸渲染于独立 `<div id="korafs-bg-layer"><img id="korafs-bg-img" /><div class="korafs-bg-scrim"></div></div>`，不使用 `body::before` 或 `contain: strict`，确保 iOS Safari、iOS Edge、Android 与桌面全浏览器稳定呈现并避免滚动重绘闪烁。
- **触屏视口尺寸锁（`viewport.ts` + `main.ts`）**：触屏端通过隐藏 `100lvh` 探针与按 `${w}x${min(sw,sh)}x${max(sw,sh)}` 分桶的 `localStorage`（`korafs_bg_lock_v1`，上限 `6` 桶）锁定 `--bg-lock-w` / `--bg-lock-h`；冷启动地址栏展开重开与软键盘弹出时背景尺寸零缩放跳动，横竖屏旋转或浮窗宽度变化自动重算，高度低于缓存 `72%`（如上下分屏）时自动放行避免过度拉伸，桌面端不写锁定变量。检测到软键盘开启时在 `:root` 标记 `data-kb-open` 以自动隐藏带 `.k-kb-hide` 的底部浮层。

### 5.5 同步缓存水合、固定几何布局与门户浮层

- **首帧同步水合**：文件 `viewMode`、离线下载引擎列表（`korafs_dl_engines_v1`）、默认目录（`korafs_root_dir_v1`）及会话内存任务快照均在组件挂载首帧同步读取（退出登录或切换会话时统一清空），避免网格/列表闪切或异步接口返回后顶动页面。
- **固定高度与单行筛选栏**：离线下载筛选栏全端锁定 `h-8`（`32px`）单行不换行（`>=768px` 右侧内联展示 `全部 / qB / aria2 / TR / 迅雷` 5 个胶囊；`<768px` 右侧收敛为毛玻璃下拉触发器并在启用筛选时高亮主题色，点击通过 `use:portal` 弹出各引擎任务计数与选中状态菜单）；设置页顶栏导航、WebDAV 顶行（`复制` 按钮常驻、不可用时禁用）、下载器卡片底栏（`h-9`）、播放器副标题（`h-[16.5px]` 固定槽位）、PDF 缩放/下载按钮及各类弹窗加载态均预留固定几何尺寸。
- **Portal 顶层挂载与右键菜单定位**：主弹窗、下拉菜单、上下文菜单、图片查看器与播放器经 `use:portal` 挂载至 `document.body`（Toast 位于 `z-[95]`/`z-[125]`），规避祖先 `transform`/`filter`/`backdrop-filter` 堆叠陷阱；右键/长按菜单先隐藏测量真实尺寸并结合 `visualViewport` 一次定位，避免移动端边缘跳闪；底部磁盘容量胶囊留在主工作区内，确保打开弹窗时被遮罩正常压暗。

## 6. 单二进制构建方式

前端通过 `vite build` 编译至 `web/dist/`（`web/vite.config.ts` 采用原生 ESM JSON 导入与动态懒加载分包），随后 Rust 编译期由 `rust-embed` 将 `web/dist/` 完整嵌入 `korafs` 可执行文件。发布构建执行 `cargo build --release --locked -p korafs-server`（开启 `opt-level = 3`、`lto = "thin"`、`codegen-units = 1`、`strip = true`）。

## 7. 静态资源嵌入方式

`crates/korafs-server/src/routes/static_assets.rs` 使用 `#[derive(RustEmbed)]` 封装 `web/dist/`。带内容哈希的静态资源下发 `Cache-Control: immutable`；`.mjs`/`.js` 显式返回 `Content-Type: text/javascript; charset=utf-8`、`Content-Length` 并支持 `HEAD` 空响应体（确保 WebKit 与各引擎 ES Module Worker 正常加载）；`index.html` 禁止强缓存并动态注入主题初始变量与版本探测元数据；非 `/api`、`/d`、`/dl`、`/webman` 路径回退至 SPA 入口。

## 8. API 架构

全部业务接口位于 `/api/v1/*`：`/health`（鉴权返回 `version`/`commit`/`built_at`/`target`）、`/public/{ui,bg,icon}`（`/public/ui` 返回公开主题与 `app_version`）、`/auth/*`、`/admin/users*`、`/settings*`（含 `webdav`/`tls`/`downloaders`）、`/system/update*`、`/mounts`、`/fs/*`（CRUD/搜索/属性/文本读写/直传/分片/归档/缩略图/SSE）、`/tasks*`、`/shares*`、`/media/{probe,preview,hls/*,subtitle/*}`、`/office/*`、`/downloads*`。

- 公开下载路由：`/d/{token}`（HMAC 签名分享）与 `/dl/{ticket}`（一次性直链票据）。
- 迅雷面板反代：`/webman/*`（直接从原始 `req.uri().path()` 提取路径，完整保留百分号编码）。
- HTTP Range 与缓存头：下载与媒体流支持 `Accept-Ranges: bytes`、`206 Partial Content`、`X-Accel-Redirect` 与乐观锁版本头；空文件与 `bytes=-0` 严格返回 `416 Range Not Satisfiable`。
- `/api/v1/fs/archive/entry` 恒返回 `404`。

## 9. SQLite 数据层

启用 `WAL` 与 `busy_timeout`，每 5 分钟由 `janitor` 执行非阻塞 `PRAGMA wal_checkpoint(PASSIVE)`（仅优雅停机或在线更新切换时执行 `TRUNCATE`）；内存测试库（`:memory:`）自动切换为单连接 `SqliteJournalMode::Memory` 并跳过文件 `chmod`。初始表结构定义于 `crates/korafs-core/migrations/0001_init.sql`（`users`、`shares`、`direct_tickets`、`thumb_cache`、`upload_sessions`、`tasks`），并由 `0002_indexes_and_sessions.sql` 增补查询索引、`users.session_version` 会话版本号及 `upload_sessions.conflict`/`state` 字段。已发布迁移文件保持不变，后续变更通过新增递增迁移文件完成。数据库查询报错时不执行磁盘缩略图清理。

## 10. 文件系统层

- **目录浏览与属性**：`ops/listing.rs` 维护按 `(PathBuf, show_hidden)` 索引的 `DirSummaryCache` 并沿祖先链级联失效；支持宫格/列表视图、排序、全局递归搜索与分类型元数据属性面板。移动端列表多选框叠加在图标框内并隐藏行尾按钮占位，保持文件名零横向位移，顶部固定多选操作栏。
- **上传与断点续传**：`upload.rs` 支持小文件 1-RTT 直传与大文件分片断点续传；`init_upload` 将目标冲突检测前置于断点续传；`complete_upload` 原子抢占会话并拒绝覆盖同名目录，若合并校验或重命名失败且分片目录仍在则通过 `INSERT OR IGNORE` 恢复 `upload_sessions` 行；前端新一轮上传自动清空已完成旧计数并保留未处理失败项。
- **编辑与删除**：`read_text` 拒绝目录（`400`），`save_text` 自动建立父目录、清理缩略图并支持基于 `mtime`/`size` 的乐观锁冲突检测（`409`，前端提供另存副本/强制覆盖/重新加载三选弹窗）；`delete_batch` 去重嵌套路径并原子移入 `.korafs_trash_*`，取消任务时自动恢复已搬移项。
- **归档与流式打包**：`archive.rs` 基于 `7z` 实现在线目录浏览与异步压缩/解压（拦截目录软链接与 Zip-Slip）；`zip_stream.rs` 对多文件与目录分享执行纯内存 Slice-by-8 CRC32（`256 KiB` 缓冲 + Range `partition_point` 快跳）流式单 ZIP 打包，不落盘临时文件；前端多文件下载首项采用同步 `<a>` 触发以保留 iOS Safari 瞬态用户手势。

## 11. 用户权限体系

支持三种角色：`admin`（管理员）、普通读写账号、只读账号（`readonly`）。每个非管理员账号可绑定独立 `root_dir` 与显式 `allow_hidden` 开关；只读账号禁止写操作、访问隐藏文件以及创建/修改/删除分享（后端统一返回 `403`）；权限撤销即时取消后台任务、清理隐藏分享/直链票据与未完成分片上传临时目录。

## 12. 认证与会话体系

登录采用 Argon2id（`spawn_blocking`）校验并签发 `HttpOnly` JWT Cookie。JWT 载荷包含密码哈希指纹与会话版本号 `sv`，修改密码或主动注销（递增 `users.session_version`）后旧 Cookie 即刻失效并返回 `401`；状态变更请求统一校验 `Sec-Fetch-Site` 与 `Origin`。`AuthUser` 与 SSE 鉴权经 `CoreState::auth_cache`（10 秒 TTL、上限 512 条）复用用户信息，减少高磁盘 I/O 下 Range/HLS 请求对 SQLite 连接池的争抢；改密、改权或删号在事务提交后立即调用 `invalidate_auth_cache()` 写穿失效。登录限流采用 `(ip)` 与 `(ip\0username)` 双维度原子递增计数（在 Argon2 校验前执行），登录成功仅清零当前账户计数并将 IP 计数减 1，防止低权账号成功登录清零 IP 级爆破计数。公开分享使用独立 `share_hmac_secret` 计算 HMAC-SHA256 签名并校验过期时间与下载次数上限。

## 13. 文件沙箱

所有路径操作统一经过 `korafs-core/src/sandbox.rs`：`MountTable` 在加载与更新挂载点时预计算并缓存各挂载根真实路径（`canon_mounts`），避免高频请求重复 `canonicalize()`；`clean_relative` 拦截 `..` 与 `\0`；`is_forbidden_segment` 阻断 `.git`、`.env`、`.korafs_*` 与 `.korafs-meta`；`resolve_for_user`、`resolve_read_for_user`、`resolve_logical_leaf_for_user` 与 `effective_readonly_for_user` 执行规范化、软链接逃逸检测及只读继承；尚未创建的隔离根目录通过 `canonicalize_nearest_existing` 回溯规范化最近存在祖先以继承只读属性。

## 14. 后台任务系统

`korafs-fs/src/tasks.rs` 统一管理删除、复制、移动、压缩与解压任务的创建、进度更新与取消。所有更新 SQL 均携带 `AND status='running'`，终态（`done`/`failed`/`cancelled`）不可被覆写。`remove_stale_tmp_artifacts` 跳过 `core.task_tokens` 内的活跃任务前缀；服务重启时 `cleanup_stale_tasks` 统一收敛残留任务并清理 `.korafs_tmp_*` / `.korafs_trash_*` 孤儿产物。

## 15. 事件推送机制

`routes/events.rs` 通过 `CoreState::fs_events` 广播频道提供 `/api/v1/fs/events` SSE 实时流，下发 `X-Accel-Buffering: no`，并在 `RecvError::Lagged` 时重新校验会话撤销状态（复用 `auth_cache` 写穿缓存）。`watcher.rs` 对同目录文件系统通知执行 `300ms` 前后缘防抖合并，避免高频写入风暴冲击 SSE 与前端；前端文件浏览器在 `visibilitychange` 与 `pageshow` 时自动重连断线的 SSE 流，并在视频播放期间暂存刷新标记至关闭播放器后一次性补刷。

## 16. 媒体处理与在线播放器系统

### 16.1 服务端探测、转码与 HLS 流

- `probe.rs` 通过受 `config.media.probe_workers`（钳制至 `[1, cpus]`）限流的信号量调用 `ffprobe`；`decision.rs` 执行 `DirectPlay → DirectStreamRemux → Transcode` 三级决策。`scan_external_subtitles` 按 `(parent_dir, dir_mtime)` 缓存字幕文件列表（上限 256 目录），避免大目录每次探测全量 `read_dir`。
- `hwaccel.rs` 对探测命令施加 5 秒超时与 `Stdio::null()`，覆盖 NVENC / QSV / VAAPI / AMF / RKMPP / V4L2M2M / VideoToolbox 并缓存真实探测到的 DRI 设备节点，异常时自动回退 CPU `libx264`。
- Remux 启用 `-noaccurate_seek`、`-avoid_negative_ts make_non_negative`、`-muxdelay 0 -muxpreload 0`、`-af aresample=async=1000`；首次 Remux 不强加 `+genpts` 以兼容含 B 帧封装，回退时启用。
- `hls.rs` 通过 `admission: Mutex<()>` 强制原子 `MAX_HLS_SESSIONS = 4`；启动前校验 `full.is_file()`；等待首分片与轮询后续分片时通过 `try_wait()` 及时感知子进程异常退出；2 核及以下宿主机 CPU 软编自动应用 `nice +2` 保留 HTTP 调度余量；`.m3u8` 设置 `Cache-Control: no-cache, no-store, must-revalidate`、`Content-Length` 并支持 `HEAD`；非 `use_x_accel` 模式下分片完整支持 `Accept-Ranges: bytes`、`206 Partial Content` 与 `416 Range Not Satisfiable`（兼容 iOS/macOS Safari 原生 HLS）；鉴权媒体缓存头为 `private`；定时 `try_wait()` 回收空闲会话与临时目录。
- 直出视频/音频打开（`http_stream.rs`）在 `spawn_blocking` 中合并 `open`/`seek`，并在 Linux 上调用 `posix_fadvise(POSIX_FADV_SEQUENTIAL)` 强化并发写盘场景下的顺序预读；所有直出媒体与 HLS 活跃访问统一刷新 `CoreState::last_media_stream_at`。
- 进度条预览帧（`/api/v1/media/preview`）限制并发为 `[1, min(2, cpus)]`、单进程 `-threads 1`、同键单飞 `Notify` 去重、`-noaccurate_seek -probesize 1M -analyzeduration 1M` 快速抽帧（仅在空输出/未找到流时回退一次常规探测）并下调子进程 CPU/I/O 优先级（`nice +10` / `IOPRIO_CLASS_BE:7`）。

### 16.2 前端播放器（`MediaPlayer.svelte`）

- **合成隔离与多端浮窗防闪烁**：播放器固定深色主题，通过 `use:portal` 挂载于 `document.body` 并启用 `isolation: isolate`；播放期间在 `:root` 标记 `data-media-playing` 以隐藏底层 `#korafs-bg-layer`（不隐藏滚动容器以免 iOS Safari / 鸿蒙 `scrollTop` 归零，关闭后恢复）；默认隐藏态 `.cinema-center-btn` 设为 `visibility: hidden` 且禁用 `backdrop-filter`（仅 `.is-visible` 启用模糊），消除中心常驻离屏模糊通道；在 `usesMobileUnderlayCompositor()` 命中的环境（Android、HarmonyOS、`OpenHarmony`/`ArkWeb` 及桌面版网站触控模式）标记 `data-android="true"`，改用纯透明度淡入 `.cinema-android-in` 并关闭视频上方全部浮层的 `backdrop-filter`（高密度半透明深色底替代），避免浮窗/自由小窗缩放下与硬件视频 Underlay 争抢合成产生分段闪烁；`<video>` 保留 `playsInline` 与 `webkit-playsinline="true"`，不附带干扰非微信浮窗尺寸的 `x5-video-player-*` 属性。
- **高负载与交互流畅性**：挂载期间通过 `suspendThumbs()` 全面挂起缩略图排队并让 `FileBrowser` / `DownloaderPanel` 暂缓 SSE/轮询刷新（冻结传入的播放列表快照），关闭后恢复；进度条轨道与滑块圆点全部采用 `scaleX`/`translate3d` 纯 GPU 合成，拖动、几何同步与触屏手势通过缓存 `Rect` 与 `requestAnimationFrame` 合批更新；控制栏隐藏时跳过 `currentSec` 高频更新并在显示/暂停/开菜单时同步；统计定时器按 `showStats || isBufferingLoad` 门控；偏好写入去抖（`250ms`），续播记录缓存于内存并降频落盘；断点续播 MP4 同样走 `canFastDirectPlay` 秒起播；HLS Seek / 切轨复用已缓存 `probe` 并以 `keepalive` 异步非阻塞释放旧会话，缓冲恢复不重复弹出控制栏，预览帧请求附加 `priority: 'low'`、动态分桶并在 Seek 提交时立即中止；HLS.js 缓冲收紧为 `maxBufferLength: 20` / `maxMaxBufferLength: 60` / `backBufferLength: 15`。
- **视口几何与软键盘判定**：`syncVideoGeometry()` 监听 `ResizeObserver`、`window` 与 `visualViewport` `resize`，仅在真实软键盘激活（`data-kb-open` 或可编辑元素聚焦）且同宽缩高时锁定舞台高度，彻底消除 Android/鸿蒙浮窗与 iPadOS 分屏/台前调度缩放时的高度误锁。
- **倍速、手势与播放特性**：长按进入临时倍速（支持左右滑动无级切换），下滑触发阻尼位移与横向液态 `scaleX` 进度填充，松手锁定倍速；长按态（`boost`）、锁定态（`locked`）、解锁态（`unlock`）与顶部提示统一采用 `h-9`（`36px`）`rounded-full` 同构单行胶囊（`.cinema-speed-pill`），锁定确认框展示 `1.3s` 后自动隐藏，随后锁定胶囊严格随 `controlsVisible`（进度条/控制栏）同步显隐，支持再次长按或直接点击胶囊解锁。同时支持 PC 键盘左右键连按累加与长按预览缩略图快进、触屏横滑快进与左右半屏亮度/音量调节、画中画（PiP）、剧集自动连播、断点续播、原生 HLS `EVENT` 流 `videoEl.seekable` 回退、防误触锁屏以及锚定真实视频画面底部安全基线的自研字幕层（iOS 原生全屏自动切换原生 `<track>`）。

## 17. 字幕引擎

`subtitle/` 融合迅雷 3×20KB SHA-1 CID、Shooter 4 段 MD5 与 OpenSubtitles 64-bit `moviehash`，结合时长、季集与番号联合打分；`strip_known_media_ext` 保护无扩展名带点片名，排除 `1900–2039` 年份与 `SEASON`/`TRACK`/`EPISODE`/`DISK`/`MOVIE`/`RUNNER` 等通用词误判；支持 `zh-cn`/`zh-tw`/`en`/`ja`/`ko`/`all` 多语检索，手动搜索词重新解析年份/季集并支持 Wikidata 多语标签桥接；解压 `.zip`/`.gz`（允许 Subdl `.zip`）并保留 `.ass`/`.ssa`/`.srt`/`.vtt` 真实扩展名，按目标语种识别字符编码统一转为 UTF-8 WebVTT；时间轴偏移校验有限浮点数；`local://` 强制扩展名白名单与 `15 MiB` 上限；内置与自定义客户端统一挂载 `PublicOnlyDnsResolver` 与 `.no_proxy()` 阻断 SSRF 与 DNS Rebinding。

## 18. 缩略图系统

`thumb.rs` 与 `watcher.rs` 构成事件驱动 + 前台双优先级管线：并发上限严格遵循 `config.thumb_workers.clamp(1, cpus)`，后台回填另设 `bg_sem(1)` 单并发限制并经 `pre_exec` 设置 Linux `nice +15` + `IOPRIO_CLASS_IDLE`（前台按需 `nice +10` + `IOPRIO_CLASS_BE:7`）；规范化排除路径防止相对 `thumbs_dir` 自触发死循环；通过 `DashMap<String, Arc<Notify>>` + RAII 守卫合并同键并发渲染请求；后台协调协程独立消费 `inotify` 事件与删除清理，并在活跃 HLS 或近 15 秒内有直出视频流（`last_media_stream_at`）时主动退让；通过 `DownloaderHub::active_download_paths()` 与扩展临时后缀（含 `.aria2`/`.!qB`/`.xltd`/`.part`/`.td`/`.td.cfg`/`.tmp`/`.crdownload`/`.download`/`.downloading` 及 `.tmp.*`）彻底跳过下载中文件；普通失败写入 `5 分钟` `failed_cooldown` 冷却缓存并返回 `425` 避免反复重试；SVG 缩略图强制 `CSP: sandbox` 与 `nosniff`；鉴权响应头为 `Cache-Control: private`；前端在播放视频时调用引用计数 `suspendThumbs()` 全面挂起请求（并附带 `priority: 'low'`），关闭播放器后由 `resumeThumbs()` 恢复。

## 19. 文档预览编辑与协同办公

- **Markdown 与代码**：Markdown 支持 GFM（标题、列表、任务框、表格、代码块）并严格转义 HTML、过滤 `javascript:`/`vbscript:`/`data:text/html`/`//` 等危险协议；代码与文本支持在线编辑、乐观锁保存与 `409` 冲突恢复（`StaleVersionConfirm.svelte`）。
- **表格与 Office 文档**：CSV/TSV 与 `.xlsx` 经 `spreadsheet.ts`（零顶层重依赖耦合）动态按需分包解析与导出；DOCX、PPTX（按真实幻灯片顺序提取 `<p:sp>` 形状文本，卸载时释放 Blob URL）基于 `jszip` 在浏览器端渲染。
- **PDF**：采用 `pdfjs-dist/legacy/build/pdf.mjs` 与 `pdf.worker.min.mjs?url`；在缺失 `Promise.withResolvers` 或 `Array.prototype.toSpliced` 的旧版内核上，模块级单例 `getCompatPdfWorkerSrc()` 自动注入 Blob ES Module 垫片；基于单个 `IntersectionObserver`（`rootMargin: '800px 0px'`）按视口懒渲染并回收距当前页 >5 页的 Canvas；翻页/缩放/销毁主动取消在途渲染任务防止竞态。
- **OnlyOffice 协同**：`korafs-office/src/onlyoffice.rs` 通过 `resolve_server_base_url` 生成外部回调地址，将 `user_root` 纳入 `doc_key_hash` 实现多用户文档隔离，并在保存回调时严格校验 ≥32 字节的 `office.jwt_secret` 签名。

## 20. 下载器统一管理

`korafs-downloader` 以 `DownloaderHub` 统一托管四款用户态无 Root 官方静态二进制引擎（`127.0.0.1` 固定回环端口：qBittorrent `8080`、Transmission `9090`、aria2 `6060`、迅雷 `7070`），默认零预装：

- **供应与生命周期**：仅当目标地址为回环地址时允许自动写入配置并拉起本地守护进程；升级采用同目录临时文件 + `0755` + `spawn_blocking` 原子 `rename`；删除路径统一使用 `symlink_metadata()` 防止跟随软链接；前台迅雷 `xlp` 进程挂载异步 `child.wait()` 回收任务。
- **解析与隔离下载**：纯 Rust `torrent.rs` 统一解析 `.torrent`（含 UTF-8 字段）；支持磁力、HTTP/FTP/`thunder://`（非管理员强制解包校验协议白名单与 fail-closed 公网 DNS 校验），先解析选集再下载或直接添加均支持。维护 `600s` 提交去重与多引擎同资源目录/后缀隔离，四引擎可同时下载同一 BT 或直链资源并各自独立落盘；预检与隔离临时任务通过 Drop-safe 守卫自动清理任务、`korafs_inspect_*`/`korafs_iso_*` 标签（调用 `deleteTags`）与 `.korafs-meta` 目录；默认零做种；Tracker 刷新受 `AtomicBool` 单飞锁保护。
- **快照稳定与精准清理**：`hub/mod.rs` 维护按引擎独立代次的单飞快照、`180s` 容错缓存与 SWR 快返回（已有未失效快照时仅等待 `800ms`，异常后执行 `2.5s` 退避），`active_download_paths` 复用 4s 缓存、零额外 aria2 RPC、单次批量 TR 查询与有界并发 qB 查询并在单次 `spawn_blocking` 中规范化路径；非终态进度封顶 `99.9%`；`aria2` 使用路径键内存缓存 + 写锁异步落盘 + `60s` `ARIA2_DELETED_GIDS` 删除墓碑 + `followedBy` 联动清理（守护进程删除失败时中止本地清理并回滚墓碑）；qBittorrent 兼容 v4/v5 并使用单飞登录与后台 `has_video` 探测；Transmission 共享无状态客户端与后台 `has_video` 探测，自愈重启保留 `180s` 冷却保护；迅雷鉴权单飞、`402` 与分页失败防清空缓存，遍历嵌套目录并在已登录态下才清理孤儿 `.bt`。连带删除文件时仅精确收集单文件路径及 `.aria2`/`.!qB`/`.part`/`.xltd`/`.td`/`.td.cfg` 残留，并始终将存储根、隔离用户目录根、`task.save_path` 及 `.bt` 目录纳入 `protected_roots`。

## 21. WebDAV

`korafs-fs/src/webdav.rs` 提供独立端口 WebDAV 服务（支持热启停与只读/读写切换），实现大小写不敏感 Basic Auth、ETag、`/dav` 严格前缀解码、`PUT /` 逃逸拦截、符号链接安全的 `DELETE`/`MOVE`、受深度与条目上限保护的迭代 `COPY` 及目录缓存失效联动。

## 22. 文件分享

支持单文件、多文件与目录级分享；多文件与目录通过 `zip_stream.rs` 流式输出单个 ZIP（`PK\x03\x04`）。下载与读取使用 `resolve_read_for_user` + `serve_file_read_optimal_for_user` 保留创建者 `allow_hidden` 权限；仅在目标文件确实 `NotFound` 时自动清理失效分享行；`purge_shares_for_path` 严格按 `mount` 列及 `"dir:<user_root>"` 前缀精准失效。

## 23. HTTPS/TLS

原生 `rustls`（TLS 1.2/1.3）支持部署期导入或 Web 管理页上传 PEM 证书与私钥，或签发自签名证书。所有变更由 `TLS_OP_LOCK` 串行化，内存校验公私钥匹配后以 `0600` 原子写入（失败自动清理 `.tmp` 与新建文件），支持无重启热重载、HTTP→HTTPS 307/308 跳转与 `--disable-tls` 应急回退。

## 24. 配置管理

`config.yaml` 以 `0600` 权限保存；`Config` 字段统一声明 `#[serde(default)]` 保证前向兼容。加载时强制校验密钥强度（拒绝 `CHANGE_ME` / `replace_with_` 占位符，要求 `jwt_secret != share_hmac_secret`，启用 OnlyOffice 时强制 ≥32 字节 `office.jwt_secret`）。运行时变更经全局 `config_write_lock()` 串行化，先在 `spawn_blocking` 持久化成功后再更新内存 `live_config`；WebDAV 配置仅在成功启动或禁用时落盘。

## 25. 日志系统

后端统一使用 `tracing` / `tracing-subscriber` 输出至 `stdout`/`stderr`，由 `systemd-journald` 托管轮转；主程序与四款下载器全部禁止生成无上限独立 `.log` 文件。内部错误通过 `AppError` 脱敏，仅在服务端日志打印细节。

## 26. 进程管理

主服务由 `systemd` 以低权限 `korafs:korafs`（`UMask=0077`、`CAP_NET_BIND_SERVICE`、`NoNewPrivileges=yes`）托管，特权执行的 `/usr/local/bin/korafs` 与 `/usr/local/libexec/korafs/korafs-prepare.sh` 归 `root:root` 所有，运行主目录 `/opt/korafs` 与主程序 `/opt/korafs/korafs` 归 `korafs:korafs` 所有以支持原子配置写入与在线更新（启动前脚本降权创建用户子目录且不跟随软链接）；`ExecStartPre=+/usr/local/libexec/korafs/korafs-prepare.sh` 负责依赖与目录权限准备并调用 `/usr/local/bin/korafs --secure-runtime` 以 `openat2(RESOLVE_NO_SYMLINKS)` 收紧敏感文件属主和权限；`korafs-owner.service` 以 root 运行 `/usr/local/bin/korafs --own-storage korafs`（仅保留 `CAP_CHOWN`/`CAP_FOWNER`/`CAP_DAC_READ_SEARCH`，断网、`ProtectSystem=full`，不启用 `ProtectHome=yes` 以兼容 `/home` 挂载），启动时全量补齐一次，之后以 inotify 事件驱动（新建、移入、属性变更）把可写挂载下任意方式落盘的条目归属服务账号并补齐属主读写位；全部路径经 `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` 相对挂载根解析，不跟随符号链接、不越出挂载根，空闲时零开销，配置中挂载变化时自动重建监听。所有 `ffmpeg`/`ffprobe`/`7z` 子进程配置 `kill_on_drop(true)` 与 `Stdio::null()`；迅雷 `xlp` 进程挂载异步 `child.wait()` 回收任务。

## 27. 错误处理

`korafs-core/src/error.rs` 集中定义 `AppError` 枚举（`BadRequest`、`Unauthorized`、`Forbidden`、`NotFound`、`Conflict`、`StaleVersion`、`Internal` 等），统一序列化为 `{ "code": "...", "message": "..." }` JSON 并记录未预期内部错误。

## 28. 并发模型

全部重 CPU（Argon2 哈希）、阻塞磁盘持久化（配置/aria2 状态/卸载/目录递归）及 `std::fs` 操作通过 `tokio::task::spawn_blocking` 或异步 `tokio::fs` 执行；全局配置写入使用 `tokio::sync::Mutex::const_new(())` 串行化而不阻塞并发读；热路径正则与静态白名单统一使用 `std::sync::LazyLock` 预编译；外部探测（`ffprobe`、字幕提取、缩略图）受有界 `Semaphore` 与单飞去重保护。

## 29. 资源生命周期

优雅停机监听系统信号或在线更新触发的 `shutdown_token`，依次保存 `aria2` 会话、停止 WebDAV 与原生 TLS、回收全部 HLS `ffmpeg` 子进程、终止 `janitor` 与活跃下载同步协程、执行 SQLite WAL 截断。前端组件在 `onDestroy` 中统一设置销毁标志并清理定时器、`AbortController`、Blob URL、渲染任务、缓存与事件监听器。

## 30. 安全设计

纵深防护覆盖：低权限系统账号、路径沙箱与软链接逃逸防护、Zip-Slip 清洗、`@listfile` 参数注入阻断、SVG/HTML/JS 预览 `CSP: sandbox` + `nosniff`、SSRF 公网 DNS 校验与下载链接协议白名单、受信任反代 `trusted_proxies` 校验（不采信 `Origin`/`Referer` 伪造 HTTPS 或外部主机名）、双维度登录限流、密码指纹会话吊销、安全响应头与双重编码扫描器拦截、`OsRng` 无偏随机初始化密码与 `0600` 敏感文件权限。

## 31. 测试架构

- **Rust 单元与集成测试**（`cargo test --workspace --locked`）：覆盖沙箱、Range `206`/`416`、配置校验、JWT 吊销、HMAC 签名、任务终态防护、分片失败恢复、流式 ZIP、媒体决策、字幕指纹与 SSRF、bencode 解析、缓存代次隔离、墓碑防复活、受保护目录清理、TLS 与更新校验。
- **静态与源码检查**（`scripts/ci-verify-source.mjs`，10 项）：校验 UTF-8/LF、Shell 语法、单一版本源、`0001_init.sql` 校验和、Crate 依赖 DAG 与 `FromRef`、Rust `pub(crate)` 与 Svelte 5 Runes 规范、三语词典 100% 键/占位符对齐、`-webkit-backdrop-filter` 声明顺序、仓库敏感信息/禁止文案检查、必要分发文件完整性。
- **前端单元测试**（`web/tests/frontend.test.mjs`，12 项）：验证 Markdown GFM/XSS 与协议过滤、电子表格往返与 `.xlsx` ZIP 生成、快捷键、三语完整性、视口锁定与缓存上限、`format.ts` 公共格式化工具，以及 `platform.ts` 覆盖 15 种终端组合（Android、旧版 Android、Android 桌面版网站触控/蓝牙鼠标、HarmonyOS 4.x、`OpenHarmony 5.0/6.0` 手机/平板/PC、iPhone/iPadOS、Windows 二合一触屏本、Linux/macOS 桌面、ChromeOS）的判定逻辑。
- **无头浏览器集成测试**（`scripts/ci-ui-regression.mjs`）：启动构建产物并用无头 Chromium 覆盖 `375×812`、`390×844`、`1440×900` 核心流程、权限隔离、安全阻断与页面溢出检查。

## 32. GitHub Actions

仓库工作流使用固定主版本且兼容 Node.js `24`：
- `.github/workflows/ci.yml`（`run-name: KoraFS CI v1.0.0`）：源码校验、前端类型与单测、无警告 Vite 构建、`clippy -D warnings`、Rust 测试、单二进制构建与动态库检查、无头 Chromium 集成回归、`BUILD_MANIFEST.json` 与 Artifact 上传；成功后由 `scripts/ci-prune-runs.mjs` 自动清理该工作流的旧已完成构建记录。
- `.github/workflows/release.yml`（`run-name: KoraFS Release vX.Y.Z`）：响应 `v*` 标签与手动触发，完成全部构建与测试校验后打包并发布 GitHub Release；成功后由 `scripts/ci-prune-runs.mjs` 自动清理该工作流的旧已完成构建记录。

## 33. 远程构建

全部源码检查、类型检查、测试、前端打包与 Rust 二进制编译均在 GitHub Actions `ubuntu-latest` 干净环境基于 `Cargo.lock` 与 `web/package-lock.json` 执行，不在本地开发环境或生产服务器运行项目编译/打包命令。缓存仅用于加速，无缓存条件下同样可完整构建。

## 34. 发布机制

以语义化标签 `vX.Y.Z` 触发 `KoraFS Release`，发布 6 项标准资产：`korafs-linux-amd64`、`korafs-linux-amd64.sha256`、`korafs-linux-amd64.tar.gz`、`korafs-linux-amd64.tar.gz.sha256`、`SHA256SUMS.txt` 与 `BUILD_MANIFEST.json`（含版本号、Commit SHA、目标平台、工具链版本、锁文件与二进制 SHA-256、构建时间与 Run ID）。发布包内含 `korafs`、`config.example.yaml`、`deploy/*`、`README.md`、`README_EN.md`、`LICENSE` 与 `BUILD_MANIFEST.json`。项目内更新检查与一键在线更新严格跟随 GitHub Releases `/releases/latest`（API 超时/限流/异常自动回退 `302` 重定向解析，校验 `.sha256` 与 ELF 魔数后原子替换）。

## 35. 生产环境部署流程

面向主流 Linux（`x86_64` / `systemd`）服务器的标准部署与升级流程：

1. 升级或变更前备份 `/opt/korafs/{korafs,config.yaml,data/korafs.db*,data/tls,.config/korafs-downloaders}`（启用迅雷时同步备份 `/var/packages/pan-xunlei-com`）。
2. 从 GitHub Releases 下载正式发布包、校验文件与 `BUILD_MANIFEST.json`（或执行 `deploy/install.sh`）。
3. 核验 `SHA-256`、`BUILD_MANIFEST.json` 中版本号与 Commit SHA、`ldd` 动态库依赖及 `--version` 输出。
4. 原子替换 `deploy/korafs.service` 实际执行的 `/opt/korafs/korafs`（属主 `korafs:korafs`，权限 `0755`），并同步原子替换存储属主守护使用的 `/usr/local/bin/korafs`（属主 `root:root`，权限 `0755`）。
5. 执行 `systemctl daemon-reload && systemctl restart korafs`，确认服务 `active`，核查日志、`GET /api/v1/health`、存储读写、媒体播放、离线下载与多端界面。

## 36. 版本管理

项目版本号统一维护在 `Cargo.toml` `[workspace.package].version` 与 `web/package.json` `"version"`（及对应锁文件 `Cargo.lock`、`web/package-lock.json`），对外发布标签遵循 SemVer `vX.Y.Z`。后端通过 `korafs_core::build_info` 汇总编译期 `KORAFS_VERSION` / `KORAFS_GIT_SHA` / `KORAFS_BUILD_TIME` / `KORAFS_BUILD_TARGET`；前端通过 Vite `__KORAFS_VERSION__` 注入并在 `visibilitychange` / `pageshow` 检测到服务端 `app_version` 变更时自动执行单次页面刷新。已发布的 `0001_init.sql` 迁移基线与第三方依赖版本独立维护。
