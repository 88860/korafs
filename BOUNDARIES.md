# KoraFS 模块边界与工程规范

本文档定义 KoraFS 各模块的职责边界、产品与安全约束、多端与全浏览器兼容标准、远程构建与部署要求，以及 CI 自动化检查矩阵。系统设计与模块详情见 [`ARCHITECTURE.md`](./ARCHITECTURE.md)。

---

## 一、模块职责与边界

| 领域 | 边界与约束 | 校验方式 |
| :--- | :--- | :--- |
| 1. **后端模块** | 7 个 Crate 保持单向 DAG（`korafs-{fs,media,office,downloader}` 仅依赖 `korafs-core` 与 `korafs-auth`）；Handler 经 `FromRef` 提取子状态，不直接接收 `State<AppState>`；`korafs-server` 二进制 Crate 内部顶层符号统一使用 `pub(crate)`。 | `scripts/ci-verify-source.mjs`, `cargo clippy` |
| 2. **前端模块** | 组件统一使用 Svelte 5 Runes；保持既有布局、样式、动效与交互行为一致（`UI-01`）；异步回调在 `await` 后检查销毁标志；平台与合成器特征统一复用 `platform.ts`，数值/时间/扩展名格式化统一复用 `format.ts`。 | `svelte-check`, `scripts/ci-verify-source.mjs`, `scripts/ci-ui-regression.mjs` |
| 3. **API 边界** | 保持 `/api/v1/*` 路径、方法、参数、响应结构与状态码兼容；`Range` 对空文件与 `bytes=-0` 严格返回 `416`；`/api/v1/fs/text` 读取目录返回 `400`；`/api/v1/fs/archive/entry` 恒返回 `404`；`/api/v1/health`（鉴权）与 `/api/v1/public/ui` 返回实际版本；内部错误经 `AppError` 脱敏返回。 | Rust tests, `scripts/ci-ui-regression.mjs` |
| 4. **数据库边界** | `crates/korafs-core/migrations/0001_init.sql` 保持原内容不变（保障 SQLx checksum 一致），后续表结构变更通过新增递增迁移完成；`:memory:` 测试库使用单连接内存日志；数据库查询异常时不触发磁盘缩略图清理。 | `scripts/ci-verify-source.mjs`（SHA-256 校验） |
| 5. **文件系统边界** | 文件读写统一经过 `korafs-core::sandbox` 校验（拦截 `..`、`\0`、软链接逃逸、`.git`/`.env`/`.korafs_*`/`.korafs-meta`）；分片合并校验或重命名失败且分片目录仍在时自动恢复 `upload_sessions` 行；`delete_batch` 去重嵌套路径并在取消时恢复已移入项；流式分享 ZIP 无临时文件落盘。 | `korafs-core`/`korafs-fs` 单元测试 |
| 6. **权限边界** | 支持 `admin` / 普通读写 / `readonly` 三级 RBAC；只读账号禁止写操作、访问隐藏项及创建/修改/删除分享（后端返回 `403`）；普通读写账号默认不可见隐藏项；密码变更后旧 JWT 即刻失效（`401`）；登录限流按 `(ip)` 与 `(ip\0username)` 双维度在 Argon2 校验前原子计数。 | `korafs-auth` 测试, `scripts/ci-ui-regression.mjs` |
| 7. **用户数据边界** | 升级、卸载（`--uninstall` / `--uninstall-all`）与部署脚本不得删除用户网盘数据目录；生产环境变更前备份配置、数据库、TLS 证书与下载器登录态。 | `uninstall.rs` 测试 |
| 8. **后台任务边界** | 复制、移动、批量删除、压缩、解压统一经 `korafs-fs/src/tasks.rs` 写入 `tasks` 表；状态与进度更新携带 `AND status='running'`，终态不被覆写；临时产物清理跳过 `core.task_tokens` 活跃任务前缀。 | `korafs-fs` 单元测试 |
| 9. **媒体处理边界** | 三级播放决策（直出 → Remux → 转码）与 A/V 同步参数保持兼容；`MAX_HLS_SESSIONS = 4` 原子准入；`ffprobe` 与预览帧受有界信号量（`probe_workers` / `min(2, cpus)`）与单飞去重限制；`.m3u8` `no-cache` + `HEAD` 且分片完整支持 Range `206`/`416`；直出视频启用 Linux `POSIX_FADV_SEQUENTIAL` 并刷新活跃流时间戳；鉴权媒体响应 `Cache-Control: private`；转码结束或空闲回收 `ffmpeg`；缩略图排除下载中与外部临时文件；移动端硬件视频 Underlay 环境关闭视频上方浮层模糊。 | `korafs-media` 单元测试 |
| 10. **下载器边界** | 四引擎默认不预装、用户态无 Root 官方静态二进制、仅回环地址允许自动配置与拉起并固定监听 `127.0.0.1` 端口（回环客户端强制 `.no_proxy()` 与连接超时）；默认零做种；600s 去重与多引擎同资源目录/后缀隔离；单飞代次 SWR 快照（`800ms` 快捷等待 + `2.5s` 失败退避 + `180s` 容错）、非终态进度封顶 `99.9%`；`aria2` 路径键内存缓存、`60s` 墓碑与完整三分片/失败回滚；qB/TR 后台 `has_video` 探测与 qB 单飞登录；TR `180s` 自愈冷却；迅雷鉴权单飞、`402`/分页防清空、`protected_roots` 与仅已登录态清理 `.bt`；连带删文件仅精确清理单文件与临时后缀。 | `korafs-downloader` 单元测试 |
| 11. **网络边界** | 反代头仅在来自 `trusted_proxies` 时采信（不采信 `Origin`/`Referer` 推断协议或域名）；字幕与探测 HTTP 客户端启用 `PublicOnlyDnsResolver` 与 `.no_proxy()` 防 SSRF；非管理员下载链接执行协议白名单与 `thunder://` 解包后的 fail-closed 公网 DNS 校验；外部 `User-Agent` 统一为 `korafs_core::build_info::USER_AGENT`。 | `korafs-core`/`korafs-media` 单元测试 |
| 12. **配置边界** | `config.yaml`、`korafs.db` 与 TLS 私钥权限为 `0600`；新增配置字段声明 `#[serde(default)]`；拒绝 `CHANGE_ME` / `replace_with_` 占位符密钥或不足 32 字节的 OnlyOffice JWT 密钥；全部写入经 `config_write_lock()` 串行化并先落盘后提交内存 `live_config`；WebDAV 仅在成功启动或禁用时落盘。 | `korafs-core` 配置测试 |
| 13. **日志边界** | 统一输出至 `systemd-journald`（`tracing`）；主程序与四款下载器不写入无上限独立 `.log` 文件；日志与源码不得包含密码、JWT 密钥、私钥、令牌或私有部署主机信息。 | `scripts/ci-verify-source.mjs` |
| 14. **资源管理边界** | 异步外部命令配置超时、`kill_on_drop(true)` 与 `Stdio::null()`；迅雷 `xlp` 进程挂载异步 `child.wait()` 回收；内存映射与缓存设有容量上限或定期淘汰；前端 `onDestroy` 清理定时器、中断请求、取消 PDF 渲染任务并释放 Blob URL。 | 代码审查 |
| 15. **测试边界** | Rust 测试、前端测试、静态检查与无头 Chromium 回归统一在 GitHub Actions 中运行；不得删除失败测试或放宽断言来绕过失败。 | `.github/workflows/ci.yml` |
| 16. **部署边界** | 生产部署仅使用经过校验的 GitHub Actions 发布产物（核对 Commit SHA、版本号、`SHA-256`、`ldd` 与 `--version`）；原子替换 `deploy/korafs.service` 实际执行的 `/opt/korafs/korafs` 及 `korafs-owner.service` 使用的 root 属主副本 `/usr/local/bin/korafs`；`deploy/korafs.service` 统一调用 `/usr/local/libexec/korafs/korafs-prepare.sh`。 | `.github/workflows/release.yml` |
| 17. **构建边界** | 禁止在本地开发环境或生产服务器执行项目编译、打包或构建命令；全部编译、测试、静态检查与资源嵌入统一由 GitHub Actions 基于锁文件（`Cargo.lock` / `web/package-lock.json`）在无缓存仍可复现的环境下完成。 | `.github/workflows/ci.yml`, `release.yml` |

---

## 二、核心工程约束

### 1. 安全隔离、网络与部署运维（`SEC`）
- **`SEC-01` (`P0`)**：首次初始化通过 `OsRng` 无偏生成随机管理员密码；严禁硬编码个人密码；修改密码后旧 JWT 通过密码哈希指纹即刻失效（`401`）。
- **`SEC-02` (`P0`)**：只读账号不可执行写操作、访问隐藏项或管理分享（`403`）；普通读写账号默认关闭隐藏项访问；分享下载保留创建者 `allow_hidden` 权限。
- **`SEC-03` (`P0`)**：文件、媒体、压缩包、搜索与上传路径经规范化与软链接真实路径校验，阻断 `..`、`\0`、Zip-Slip、7z `@listfile` 注入、目录软链接打包及 `.git`/`.env`/`.korafs_*`/`.korafs-meta`。
- **`SEC-04` (`P0`)**：`HttpOnly` Cookie 鉴权；`auth.jwt_secret`、`auth.share_hmac_secret`（及启用 OnlyOffice 时的 `office.jwt_secret`）须为独立随机密钥（≥32 字节并拒绝占位符）；登录限流按 `(ip)` + `(ip\0username)` 双维度在哈希前原子递增；主动注销递增 `users.session_version` 使旧 JWT 立即失效；状态变更请求校验 `Sec-Fetch-Site` 与 `Origin`；敏感文件权限 `0600`。
- **`SEC-05` (`P1`)**：原生 `rustls` HTTPS 支持证书配置、上传、自签、`TLS_OP_LOCK` 串行热重载、HTTP 307/308 跳转与 `--disable-tls` 应急恢复。
- **`SEC-06` (`P1`)**：仅采信 `trusted_proxies` 内的转发头；公网推荐经 Nginx / Caddy / Traefik 终结 TLS 1.2/1.3（启用 HSTS），`deploy/nginx.conf` 声明 `default_server`；主服务与下载器默认监听 `127.0.0.1` 回环。
- **`SEC-07` (`P1`)**：特权执行的 `/usr/local/bin/korafs` 与 `/usr/local/libexec/korafs/korafs-prepare.sh` 归 `root:root` 所有，运行主目录 `/opt/korafs` 与主程序 `/opt/korafs/korafs` 归 `korafs:korafs` 所有以支持原子配置写入与在线更新；`korafs.service` 经 `korafs-prepare.sh`（降权创建运行子目录且不跟随软链接）调用 `/usr/local/bin/korafs --secure-runtime`（`openat2` 禁止符号链接）准备依赖与敏感文件权限，`korafs-owner.service` 以 root 受限能力事件驱动地把可写挂载下任意方式落盘的条目归属运行账号（不启用 `ProtectHome=yes` 以兼容 `/home` 挂载，守护二进制必须是 root 属主的 `/usr/local/bin/korafs`）；统一 `journald` 日志避免 `.log` 膨胀；`--uninstall` / `--uninstall-all` 清理运行文件且完整保留用户业务数据目录。
- **`SEC-08` (`P0`)**：SVG/HTML/JS 预览响应强制 `CSP: sandbox` + `nosniff`；仓库源码、配置模板与文档不得出现私有主机别名、测试域名、个人密码或访问令牌；所有外部字幕检索与非管理员下载 URL 均启用公网 DNS fail-closed SSRF 防护。

### 2. 界面一致性、动效性能与多端适配（`UI`）
- **`UI-01` (`P0`)**：保持全站布局、配色、毛玻璃样式、动效曲线与交互行为一致，避免非预期的界面与交互变更。
- **`UI-02` (`P0`)**：六套内置主题、自定义壁纸与登录页启用真实半透明毛玻璃（`glass_opacity` `20%–100%`，默认 `68%`）；CSS 源码中 `-webkit-backdrop-filter` 必须位于标准 `backdrop-filter` 之前；不在毛玻璃祖先节点施加 `opacity` 动画破坏透底效果；登录页预览保持单壁纸图层无重影，隐藏底层弹窗与任务浮层并固定「退出预览」。
- **`UI-03` (`P1`)**：`.glass-toolbar` 不对 `backdrop-filter` 过渡插值；高频列表/宫格卡片收窄为 `transition-colors`；遵守 `prefers-reduced-motion`（含播放器关键帧与加载条）。
- **`UI-04` (`P1`)**：页面切换、目录进退（`8px` 轻升淡入，禁止水平翻页特效）、抽屉与弹窗统一采用 `--ease-spring` GPU 合成动画；视口居中 `ActivitySpinner` 单实例。
- **`UI-05` (`P1`)**：跨平台返回导航统一分流：Android / HarmonyOS / 纯血鸿蒙 `OpenHarmony`（`ArkWeb`）与开启「桌面版网站」的粗指针触屏端在支持 `CloseWatcher` 时使用**单一活跃 `CloseWatcher` 哨兵**（不写 `history.pushState`、不挂 `24px` 边缘拦截，根页首次侧滑提示再按一次退出并卸载哨兵 `2.2s`）；iOS/iPadOS 保留 `24px` 非被动 `touchstart.preventDefault()` 抑制原生快照并配合 `pushState`；桌面端（含 Windows 二合一触控本与非触屏 `PC; OpenHarmony`）不启用 `CloseWatcher` 以保护 `Escape` 键；多选态返回直接取消多选而不退回上级目录。
- **`UI-06` (`P1`)**：自定义壁纸使用独立固定 `#korafs-bg-layer > img#korafs-bg-img`（不使用 `body::before` 或 `contain: strict`）；触屏端通过 `100lvh` 探针与分桶缓存锁定 `--bg-lock-w`/`--bg-lock-h` 防冷启动重开与软键盘缩放跳动（`<72%` 上下分屏放行），桌面端不写锁定变量；`data-kb-open` 激活时自动隐藏底部 `.k-kb-hide` 浮层。
- **`UI-07` (`P1`)**：异步模块首帧同步水合并预留固定几何槽位（离线下载筛选栏锁定 `h-8` `32px` 单行，`>=768px` 内联 5 胶囊、`<768px` 门户下拉；WebDAV `h-[60px]` / 顶行常驻操作按钮；迅雷状态栏 `h-10`；下载器卡片底栏 `h-9`；播放器副标题 `h-[16.5px]`；移动端列表多选框内叠图标保持文件名零位移），实现零异步布局移位；主弹窗、菜单、上下文菜单、图片查看器与播放器均经 `use:portal` 挂载至 `document.body`（Toast 位于 `z-[95]`/`z-[125]`），右键/长按菜单结合 `visualViewport` 预测量一次定位，底部磁盘胶囊留驻主工作区以被弹窗遮罩正常压暗。
- **`UI-08` (`P0`)**：文件夹展示项数与总大小；右键「属性」置末位且分类型展示元数据字段；多文件/目录分享走实时流式单 ZIP；多文件下载首项同步触发 `<a>` 保留 iOS 用户手势；压缩包 `/api/v1/fs/archive/entry` 恒返回 `404`。
- **`UI-09` (`P0`)**：桌面端与移动端常用视口无横向滚动溢出；触屏端文本输入控件字号不小于 `16px`（排除 `range`/`checkbox`/`radio`/`color`/`file`）防止 iOS 自动放大；`zh-cn`、`zh-tw`、`en` 三语词典键与 `{placeholder}` 占位符 100% 一致；BFCache `pageshow` 自动复核鉴权与重连 SSE；`UserAvatar.svelte` 保持极简线条 SVG。

### 3. 媒体播放、浮窗合成与字幕（`MED`）
- **`MED-01` (`P0`)**：三级播放决策（直出 → 硬解/硬编 → 软解兜底）；Remux 启用 `-noaccurate_seek`、`-avoid_negative_ts make_non_negative`、`-muxdelay 0 -muxpreload 0`、`-af aresample=async=1000`（首次 Remux 不强加 `+genpts` 兼容含 B 帧封装，回退时启用）；硬解探测 5s 超时并缓存真实 DRI 设备节点。
- **`MED-02` (`P1`)**：HLS 原子准入上限 `4` 会话，等待与轮询分片实时感知进程退出，`.m3u8` 禁缓存且支持 `HEAD`，分片完整支持 Range `206`/`416`（兼容 Safari 原生 HLS `EVENT` 流与 `videoEl.seekable` 回退）；空闲超时回收且无残留 `ffmpeg`；直出视频开启 Linux `POSIX_FADV_SEQUENTIAL` 并向后台缩略图上报活跃流状态；预览帧单进程 `-threads 1`、低优 `nice/ioprio` 与单飞去重；鉴权媒体与缩略图返回 `Cache-Control: private`。
- **`MED-03` (`P0`)**：播放与图片预览隐藏右下角磁盘胶囊；多源指纹字幕排除年份与通用词误判，保留 `.ass`/`.ssa`/`.srt`/`.vtt` 真实扩展名并按语种智能转 UTF-8 WebVTT，手动搜索重解析年份/季集，`local://` 限制白名单与 `15 MiB`；外部请求强制 `PublicOnlyDnsResolver` + `.no_proxy()` SSRF 防护。
- **`MED-04` (`P1`)**：播放器经 `use:portal` 挂载并开启 `isolation: isolate`，播放期间 `:root[data-media-playing]` 隐藏底层壁纸层（保留滚动容器以保 `scrollTop`），挂起缩略图排队及后台 SSE/轮询刷新；进度条采用 `scaleX` 纯 GPU 合成、`rAF` 拖动与去抖存储；隐藏态 `.cinema-center-btn` 须为 `visibility: hidden` 且禁用 `backdrop-filter`；`usesMobileUnderlayCompositor()` 命中环境（Android、HarmonyOS、`OpenHarmony`/`ArkWeb` 及桌面版网站触控态）标记 `data-android="true"`，关闭视频上方全部浮层模糊并采用纯透明度入场；`<video>` 不附带 `x5-video-player-*`；`syncVideoGeometry()` 仅在真实输入法开启时锁高；长按倍速、下滑锁定、解锁提示与顶中通知统一为 `h-9`（`36px`）`rounded-full` 同构胶囊，锁定确认 `1.3s` 后自动隐藏并严格随控制栏同步显隐。

### 4. 文档解析与协同办公（`DOC`）
- **`DOC-01` (`P0`)**：Markdown GFM 渲染须转义 HTML 并拦截 `javascript:`/`vbscript:`/`data:text/html`/`//`；文本/代码编辑启用乐观锁（`409` 冲突三选弹窗）；CSV/XLSX/DOCX/PPTX 按需动态分包加载（`spreadsheet.ts` 不静态引入重依赖或 `appStore`），PPTX 按真实幻灯片顺序渲染并在卸载时释放 Blob URL。
- **`DOC-02` (`P0`)**：PDF 统一使用 `pdfjs-dist/legacy/build/*` 并在缺失 `Promise.withResolvers` 或 `Array.prototype.toSpliced` 的旧版内核按需注入单例 Blob ES Module Worker 垫片；服务端对 `.mjs`/`.js` 返回 `text/javascript; charset=utf-8`、`Content-Length` 与 `HEAD` 空体；OnlyOffice 使用 `resolve_server_base_url`、含 `user_root` 的 `doc_key_hash` 与 ≥32 字节 `office.jwt_secret` 回调验签。

### 5. 缩略图与磁盘 I/O 保护（`THM`）
- **`THM-01` (`P1`)**：并发上限钳制于 `[1, cpus]`、后台单并发 `bg_sem(1)` + Linux `nice +15`/`IOPRIO_CLASS_IDLE`（前台 `nice +10`/`BE:7`）、同键单飞 `Notify` 合并、损坏熔断与普通失败 `5 分钟` 冷却返回 `425`，在 HLS 或近 15s 直出视频流期间自动退让；前端播放视频经 `suspendThumbs()` 全面挂起请求（`priority: 'low'`）并在关闭后恢复。
- **`THM-02` (`P0`)**：实时同步四引擎活跃下载路径与临时后缀（含 `.aria2`/`.!qB`/`.xltd`/`.part`/`.td`/`.td.cfg`/`.tmp`/`.crdownload`/`.download`/`.downloading` 及 `.tmp.*`），不对下载中文件触发缩略图。
- **`THM-03` (`P1`)**：删除/重命名/移动/保存联动清理缩略图与缓存；`inotify` 排除 `thumbs_dir` 防自触发、按目录 `300ms` 前后缘防抖归并防事件风暴；事件消费与后台退让休眠解耦；例行 SQLite WAL 检查点采用非阻塞 `PASSIVE`（仅优雅停机/更新时 `TRUNCATE`）。

### 6. 四引擎无 Root 下载器（`DL`）
- **`DL-01` (`P0`)**：qBittorrent（`8080`）、Transmission（`9090`）、aria2（`6060`）、迅雷（`7070`）默认不预装、回环监听、用户态官方静态二进制管理，升级采用同目录临时文件 + `0755` + 原子 `rename`，路径清理不跟随软链接。
- **`DL-02` (`P1`)**：`600s` 提交去重与多引擎同资源目录/后缀隔离（四引擎同时下载同一资源独立完整落盘无冲突）；公共 Tracker 热缓存单飞防惊群；默认零做种。
- **`DL-03` (`P1`)**：按引擎独立代次的单飞 SWR 快照（`800ms` 快捷等待、`2.5s` 失败退避、`180s` 容错兜底）防任务闪烁；回环客户端强制 `.no_proxy()` 与连接超时；精确状态映射与非终态 `99.9%` 进度封顶；`aria2` 路径键内存缓存 + `60s` `ARIA2_DELETED_GIDS` 删除墓碑 + 完整三分片/分页校验 + `followedBy` 联动清理（守护进程删除失败回滚墓碑）；qB 兼容 v4/v5 并执行单飞登录与后台 `has_video` 探测；TR 后台 `has_video` 探测与 `180s` 卡尾自愈冷却；迅雷鉴权单飞、`402` 与分页失败严禁清空任务缓存。
- **`DL-04` (`P0`)**：连带删除文件仅精确清理单文件路径及临时后缀，禁止将共享顶层目录送入 `remove_dir_all`；迅雷 `snapshot_delete_targets` 始终将 `task.save_path` 与 `.bt` 目录纳入 `protected_roots`，且仅在已登录态下清理孤儿 `.bt`。
- **`DL-05` (`P0`)**：磁力元数据预检与隔离临时任务通过 Drop-safe 守卫自动清理任务、`korafs_inspect_*`/`korafs_iso_*` 标签（调用 `deleteTags`）与 `.korafs-meta` 暂存目录。

### 7. 架构、代码规范、版本与远程构建发布（`ARC`）
- **`ARC-01` (`P0`)**：单向 Crate DAG + `FromRef` 子状态提取 + `korafs-server` 内部顶层符号 `pub(crate)`。
- **`ARC-02` (`P0`)**：`0001_init.sql` 校验和保持不变；`config.rs` 配置项声明 `#[serde(default)]` 保持前向兼容。
- **`ARC-03` (`P0`)**：GitHub Releases `/releases/latest` 为默认发布源（API 超时/异常/限流自动回退 `302` 重定向解析）；自更新校验 `.sha256`、ELF 魔数后原子替换并优雅重启。
- **`ARC-04` (`P1`)**：品牌名统一 `KoraFS`；工作流 `run-name` 携带版本号（`KoraFS CI v1.0.0` / `KoraFS Release vX.Y.Z`）且每次运行结束（`if: always()`）自动清理该工作流的旧构建记录；UA 统一 `build_info::USER_AGENT`；Actions 使用兼容 Node.js `24` 的固定主版本。
- **`ARC-05` (`P1`)**：保持代码整洁，杜绝未使用的代码、依赖、样式、重复实现、Svelte 4 旧语法、`#[allow(dead_code)]`、`todo!()`/`unimplemented!()`、无用多语言键及与技术无关的宣传口号或构建标语；热路径正则统一使用 `std::sync::LazyLock` 预编译。
- **`ARC-06` (`P0`)**：禁止在本地或生产服务器执行项目编译或打包；全部构建、测试、校验与发布资产生成仅在 GitHub Actions 远程环境完成；生产部署须核对 `BUILD_MANIFEST.json` 与 `SHA-256`，并原子更新 `/opt/korafs/korafs` 与 `/usr/local/bin/korafs`。

---

## 三、CI 自动化检查项

| 检查项 | 执行命令 | 说明 |
| :--- | :--- | :--- |
| 源码与边界检查 | `node scripts/ci-verify-source.mjs` | 10 项：编码/LF、Shell 语法、单一版本源、`0001_init.sql` SHA-256、DAG/`FromRef`、`pub(crate)` 与 Svelte 5 Runes、三语词典、`-webkit-backdrop-filter` 顺序、仓库内容规范、分发文件完整性 |
| 前端类型检查 | `cd web && npx svelte-check --tsconfig ./tsconfig.json --threshold warning` | Svelte 与 TypeScript 类型与警告检查（`tsconfig.json`） |
| 前端单元测试 | `node --test web/tests/frontend.test.mjs` | 10 项：Markdown GFM/XSS、电子表格往返与 `.xlsx` ZIP、快捷键、三语一致性、视口锁定与缓存上限、`format.ts`、`platform.ts`（15 种终端组合） |
| 前端生产构建 | `cd web && npm run build` | 前端打包、分包警告拦截与 CSS 产物检查 |
| Rust 静态检查 | `cargo clippy --workspace --all-targets --locked -- -D warnings` | Rust 静态分析（`RUSTFLAGS="-D warnings"`） |
| Rust 测试 | `cargo test --workspace --locked --no-fail-fast` | 全 Workspace 单元与集成测试 |
| 单二进制构建 | `cargo build --release --locked -p korafs-server` | Release 单二进制内嵌构建、`file` / `ldd` / `--version` 校验 |
| 浏览器集成测试 | `node scripts/ci-ui-regression.mjs` | 无头 Chromium API、安全边界与三视口布局回归 |
| 产物清单与校验 | `sha256sum` + `BUILD_MANIFEST.json` | 6 项发布资产、校验清单与构建溯源生成 |
