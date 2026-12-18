# KoraFS 工程边界、安全红线与交付门禁规范（BOUNDARIES）

本文档是 **KoraFS** 的权威工程约束基线，定义权限安全、部署运维、UI 冻结与动效性能、媒体转码、缩略图调度、四引擎下载器、版本发布及代码质量的**强制边界与验收门禁**。系统架构设计与模块拓扑请独立参阅 [`ARCHITECTURE.md`](./ARCHITECTURE.md)。

## 修订与治理原则

1. **单一事实来源（Single Source of Truth）**：本文档须与代码实现严格同步；随架构演进与需求变更，条款应及时补充、合并、精简或退役，杜绝过时或自相矛盾的规则堆积。
2. **分级约束**：
   - **`P0 红线`**：涉及安全隔离、数据完整性、UI 冻结与发布一致性的不可违背底线，任何违反均直接阻断合并与发布。
   - **`P1 强约束`**：涉及性能预算、跨端一致性、容错体验与工程规范的强制标准，变更须经完整回归验证。
3. **门禁必过**：所有提交与 Release 发布前必须 100% 通过第 7 节自动化静态检查、单元测试与防回退核对。

## 1. 安全隔离、网络与部署运维（`SEC`）

| 编号 | 级别 | 边界条款 | 强制落点 |
| :--- | :--- | :--- | :--- |
| **`SEC-01`** | `P0` | **高熵初始化与即时会话吊销**：首次初始化默认生成高熵随机管理员密码，严禁在代码、脚本、配置模板或测试中硬编码个人密码；生产环境建议密码长度 ≥ 12 位。修改密码后旧 JWT 须通过密码指纹立即失效。 | `korafs-server/src/cli.rs`, `korafs-auth/src/jwt.rs` |
| **`SEC-02`** | `P0` | **沙箱下沉的最小权限隔离**：只读账号严禁一切写操作（上传、新建、重命名、移动、删除、压缩/解压、隐藏切换）及查看隐藏项，后端沙箱统一返回 `403`；普通读写账号默认关闭隐藏项访问，仅由管理员按账号显式授权。所有鉴权必须下沉至 `korafs-core::sandbox`，禁止仅靠前端隐藏控件。 | `korafs-core/src/sandbox.rs`, `korafs-fs/src/ops/` |
| **`SEC-03`** | `P0` | **路径逃逸与敏感目录拦截**：文件、媒体、压缩包、搜索与上传路径必须经规范化及软链接真实路径校验，彻底拦截 `..` 目录穿越、空字节（`\0`）、Zip-Slip 及内部敏感目录（`.git`、`.env`、`.korafs_*`）。 | `korafs-core/src/sandbox.rs`, `korafs-fs/src/archive.rs` |
| **`SEC-04`** | `P0` | **凭据隔离与密钥强度**：登录态强制 `HttpOnly` Cookie，严禁向前端泄露明文密码、私钥或宿主机敏感路径；`auth.jwt_secret`、`auth.share_hmac_secret`（及启用 OnlyOffice 时的 `office.jwt_secret`）须为 ≥ 32 字节（64 位十六进制）独立高熵密钥；生产环境以低权限账号（`korafs`）运行，`config.yaml`、`data/korafs.db` 与 TLS 私钥权限严格为 `0600`。 | `korafs-core/src/config.rs`, `korafs-auth/src/jwt.rs`, `korafs-server/src/tls.rs` |
| **`SEC-05`** | `P1` | **原生 TLS 热重载与应急回退**：支持通过 `config.yaml`（`server.tls`）、`deploy/install.sh` 环境变量及管理员接口 `/api/v1/settings/tls/*` 配置或上传 PEM 证书链与私钥，内存中校验公私钥匹配后以 `0600` 权限落盘并无重启热生效；支持 HTTP 307/308 跳转与 `--disable-tls` CLI 应急恢复。 | `korafs-server/src/tls.rs`, `korafs-server/src/routes/tls.rs`, `deploy/install.sh` |
| **`SEC-06`** | `P1` | **反代全链路兼容与回环默认绑定**：公网部署推荐经 Nginx / Caddy / Traefik 终结 TLS 1.2/1.3（启用 HSTS），主服务与四款下载器默认仅监听 `127.0.0.1` 回环；`deploy/nginx.conf` 显式声明 `listen 80 default_server;` 与 `listen [::]:80 default_server;`。分享链接、直链票据、WebDAV 地址、OnlyOffice 回调与 HTTPS 跳转统一基于反代头（`Origin` / `X-Forwarded-*` / `Forwarded` / `CF-Visitor` / `Referer`）动态解析外部协议与主机，静默兼容 IPv4/IPv6。 | `korafs-core/src/context.rs`, `deploy/nginx.conf` |
| **`SEC-07`** | `P1` | **自动赋权、统一日志与零残留卸载**：`deploy/korafs.service` 严禁在 `ExecStartPre` 中内联复杂 shell，统一调用 `deploy/korafs-prepare.sh` 安装依赖（`ffmpeg`/`ffprobe`/`7z`）、建目录并赋属主权限；`nginx.conf`、`Dockerfile`、`docker-compose.yml` 统一默认端口 `8090`；`--init-admin` 同时支持 `USER:PASS` 与 `USER -P PASS`。主程序与下载器严禁在磁盘产生无上限独立 `.log` 文件（`korafs.service` 与迅雷 `xlp` 接入 `journald`，qBittorrent 禁用 `FileLogger`，aria2 与 Transmission 零独立日志）。`--uninstall` / `--uninstall-all` 须在移除服务与 `userdel korafs` 前解析 systemd 单元与 `/etc/passwd` 中的服务账号 HOME，跨 HOME 清理程序、配置与下载器残留，且**绝不删除用户存储目录中的业务文件**。 | `deploy/korafs.service`, `deploy/korafs-prepare.sh`, `korafs-server/src/uninstall.rs` |

## 2. UI 冻结、动效性能与多端适配（`UI`）

| 编号 | 级别 | 边界条款 | 强制落点 |
| :--- | :--- | :--- | :--- |
| **`UI-01`** | `P0` | **UI 视觉与结构冻结**：全站布局、DOM 结构、配色、毛玻璃质感、动效曲线与播放器外观已正式定稿，**未经用户明确指令严禁改动任何 UI 结构或视觉样式**；日常维护仅限缺陷修复、性能优化、逻辑解耦与后端增强。 | `web/src/**/*.svelte`, `web/src/app.css` |
| **`UI-02`** | `P0` | **真实毛玻璃与零透明度跳变**：`.glass-panel`、`.glass-toolbar`、`.glass-float`、六套内置主题（`carbon_dark`、`porcelain_light`、`obsidian_ember`、`slate_mist`、`graphite_indigo`、`warm_linen`）、自定义配色/壁纸及登录页统一启用真实半透明毛玻璃，由 `glass_opacity`（20%–100%，默认 72%）一致调控；CSS 源码中 `-webkit-backdrop-filter` 必须位于标准 `backdrop-filter` 之前以防压缩裁切。**严禁**在任何毛玻璃节点祖先容器上施加 `opacity < 1`、`transform` 或 `filter` 动画（防止生成 Backdrop Root 导致高透闪变），进场动画必须直挂叶子表面节点。 | `web/src/app.css`, `web/src/shared/actions/portal.ts` |
| **`UI-03`** | `P1` | **渲染性能预算**：`.glass-toolbar` 严禁对 `backdrop-filter` 做过渡插值（仅过渡 `background-color` / `border-color` / `box-shadow`）；高频列表/宫格卡片（`.k-cv-card`、`.k-cv-dl-card`）严禁使用 Tailwind 裸 `transition`（收窄为 `transition-colors`）；禁止为静态类常驻 `will-change`；遵守 `prefers-reduced-motion`。 | `web/src/app.css`, `FileBrowser.svelte`, `DownloaderPanel.svelte` |
| **`UI-04`** | `P1` | **统一弹簧动效与视口居中加载态**：页面切换、目录前进/后退（`16px` 水平轻滑）、二级抽屉切换、查看器/播放器与弹窗统一采用 `--ease-spring`（`cubic-bezier(0.22, 1, 0.36, 1)`，200–240ms）纯 GPU 合成动画（仅动 `opacity` 与 `transform`）；二级抽屉首次打开由外层单次进场，禁止内外双叠加。主视图级 `ActivitySpinner` 统一固定视口正中央（`fixed inset-0 z-10`、`h-7 w-7`），杜绝同页双转圈。 | `web/src/app.css`, `ActivitySpinner.svelte` |
| **`UI-05`** | `P1` | **零异步布局跳动（Zero CLS）与移动端软键盘保护**：异步数据返回严禁顶动页面布局——设置页「WebDAV」锁定 `h-[60px]`、「分享管理/账号管理」采用固定高度摘要卡 + 二级抽屉、「迅雷」状态栏锁定 `h-10`、下载页筛选轨锁定单行 `h-8`。自定义壁纸由独立 `body::before`（`contain: strict` + `translateZ(0)`）承载；移动端通过三条件软键盘检测（`pointer: coarse` + 宽度未变 + 可编辑聚焦 + 视口高度骤降 ≥ 120px，rAF 合帧，横竖屏复位）锁定 `--bg-lock-h` 并挂载 `data-kb-open`，自动淡出避让底部浮层（`.k-kb-hide`）。 | `SettingsPage.svelte`, `DownloaderPanel.svelte`, `app.svelte.ts`, `app.css` |
| **`UI-06`** | `P1` | **吸顶工具栏、精简入口与角色头像**：顶部 `.glass-toolbar` 在主滚动容器内 `sticky top-0` 吸顶，顶栏三点与新建下拉菜单统一经 Portal 挂载至顶层；顶栏三点菜单与设置页右上角不放置多余深浅色切换按钮；`UserAvatar.svelte` 统一使用光学居中的极简线条内联 SVG（管理员为人像配右下角齿轮，普通用户为圆头弧肩）。 | `TopMenuButton.svelte`, `UserAvatar.svelte`, `SettingsPage.svelte` |
| **`UI-07`** | `P0` | **文件浏览、流式分享、属性元数据与文档渲染**：文件夹同时展示项数与总大小；右键/长按菜单中「属性」置末位，隐藏开关收敛于「属性」弹窗，多选菜单不附带 `(N)`。多文件/文件夹分享走端到端实时流式单 ZIP（`zip_stream.rs`），不落盘临时包。右键「属性」按文件类型严格隔离元数据字段（图片禁音视频字段、音频禁视频字段、文件夹带上限保护递归统计）。删除/压缩/解压/复制/移动统一走 `/api/v1/tasks`，已终态（`done`/`failed`）任务禁止被取消覆写。压缩包弹窗严禁单文件预览且 `/api/v1/fs/archive/entry` 恒返回 `404`。Markdown 完整支持 GFM 表格/任务列表与安全 URL 过滤；PPTX 按 `presentation.xml` + `_rels` 真实顺序渲染。 | `korafs-fs/src/ops/`, `zip_stream.rs`, `archive.rs`, `DocumentWorkspace.svelte`, `markdown.ts` |
| **`UI-08`** | `P0` | **零横向溢出与 100% 三语对齐**：`375×812`、`390×844` 与 `1440×900` 视口下全站横向溢出必须为 `0px`、无控件裁切；慢状态模块异步加载不阻塞首屏。`zh-CN`、`zh-TW`、`en` 三语词典键集合 100% 一致，零硬编码单语文案、零孤立废弃键。 | `web/src/shared/i18n/locales/*.ts`, `web/src/**/*.svelte` |

## 3. 媒体播放、转码与字幕（`MED`）

| 编号 | 级别 | 边界条款 | 强制落点 |
| :--- | :--- | :--- | :--- |
| **`MED-01`** | `P0` | **三级播放决策与 Seek 音画同步**：严格遵循 **原生直出 → 硬件转码（NVENC/QSV/VAAPI/AMF/RKMPP/V4L2M2M/VideoToolbox）→ 软件转码兜底**；`DirectStreamRemux` 必须保障关键帧对齐与 Seek 音画同步（`-fflags +genpts+discardcorrupt`、`-muxdelay 0 -muxpreload 0`、`-noaccurate_seek` 仅用于 Remux、`-avoid_negative_ts make_non_negative`、`-af aresample=async=1000`）。 | `korafs-media/src/decision.rs`, `hwaccel.rs`, `hls.rs` |
| **`MED-02`** | `P1` | **播放模式联动与转码会话回收**：服务端转码/重封装时前端准确高亮「服务器转码」，不可原画直连时禁用「原画直连」；HLS 转码会话具备空闲超时自动回收（默认 30s），杜绝僵尸 `ffmpeg` 进程。 | `korafs-media/src/hls.rs`, `MediaPlayer.svelte` |
| **`MED-03`** | `P0` | **沉浸播放与权威指纹字幕（防 SSRF）**：视频播放与图片预览时必须隐藏右下角磁盘容量胶囊；在线字幕结合文件指纹（迅雷 CID、Shooter MD5、OpenSubtitles `moviehash`）、时长与季集/番号打分（排除 `1900–2039` 年份误判），仅在权威识别时预填原版片名，否则置空；外部字幕下载 URL 强制校验防 SSRF。 | `korafs-media/src/subtitle/`, `MediaPlayer.svelte` |

## 4. 缩略图与磁盘 I/O 保护（`THM`）

| 编号 | 级别 | 边界条款 | 强制落点 |
| :--- | :--- | :--- | :--- |
| **`THM-01`** | `P1` | **前台优先与损坏文件熔断**：当前浏览目录拥有最高生成优先级（后端 `thumb_workers.max(4)`，前端双优先级队列 `MAX_CONCURRENT=6`、`MAX_CACHE=512`），无人在线时后台低速补全；仅确认为损坏的文件持久化熔断不再重试，瞬时失败受控退避。 | `korafs-media/src/thumb.rs`, `web/src/shared/actions/thumb.ts` |
| **`THM-02`** | `P0` | **四下载器活跃文件排除**：实时同步 qBittorrent、Transmission、aria2、迅雷正在下载的路径与临时后缀（含 `.aria2` sidecar），下载中与损坏文件绝不触发缩略图生成；下载完成后经稳定性退避自动补刷。 | `korafs-media/src/thumb.rs`, `korafs-server/src/janitor.rs` |
| **`THM-03`** | `P1` | **同步清理与事件风暴防护**：文件/目录删除、重命名或移动时同步清理磁盘缩略图、SQLite 记录与前端缓存；批量变更经 `inotify` 防抖合并、子树归并与队列上限防止 CPU / 磁盘 I/O 飙升。 | `korafs-media/src/watcher.rs`, `korafs-core/src/db.rs` |

## 5. 四引擎无 Root 下载器（`DL`）

| 编号 | 级别 | 边界条款 | 强制落点 |
| :--- | :--- | :--- | :--- |
| **`DL-01`** | `P0` | **无 Root 静态二进制与固定回环端口**：qBittorrent（`8080`）、Transmission（`9090`）、aria2（`6060`）、迅雷（`7070`）默认零预装、仅监听 `127.0.0.1`，均以用户态官方静态二进制完成安装/升级/卸载；用户显式指定且支持该协议的引擎必须优先执行。 | `korafs-downloader/src/provision/` |
| **`DL-02`** | `P1` | **120s 去重隔离、Tracker 预热与默认零做种**：120s 内存提交台账结合 `.torrent` bencode SHA-1 `info_hash` 解析，跨引擎同资源自动追加引擎后缀隔离（qBittorrent 同步隔离 `savepath`）。非迅雷三引擎安装即拉取公共 Tracker 并启用后台预热（120s 热缓存，aria2 上限 80 条，Transmission 4.0+ 保留既有 Tracker 且 `"message-level": 1`）；三引擎默认禁止做种（`ratio=0` / `seed-time=0`），完成即直达「已完成」。 | `korafs-downloader/src/hub/`, `trackers.rs`, `qb.rs`, `aria2.rs`, `transmission.rs` |
| **`DL-03`** | `P1` | **25s 容错缓存、精准状态与 `seen_complete`**：`DownloaderHub` 按引擎维护 25s 快照容错缓存，连接/RPC 异常统一映射为可读 `BadRequest`；迅雷 `queued` 展示为「等待中」且删任务联动删本地文件；BT 任务及文件列表返回 `seen_complete`（不支持引擎不显示无效字段）；qBittorrent `pausedUP`/`stoppedUP` 映射为 `completed`，aria2 过滤 `removed`。 | `korafs-downloader/src/hub/mod.rs`, `qb.rs`, `aria2.rs`, `xunlei.rs` |
| **`DL-04`** | `P0` | **Drop-safe 元数据清理与防误杀广告过滤**：磁力元数据解析超时或中断时必须通过 Drop-safe 守卫清理临时 `[METADATA]` 任务与暂存目录，严禁残留僵尸任务；种子广告过滤结合主内容占比、剧集/封面白名单与强弱阈值防误杀。 | `korafs-downloader/src/hub/access.rs`, `filter.rs`, `provision/lifecycle.rs` |

## 6. 架构规范、版本发布与项目内更新（`ARC`）

| 编号 | 级别 | 边界条款 | 强制落点 |
| :--- | :--- | :--- | :--- |
| **`ARC-01`** | `P0` | **严格单向依赖与 `FromRef` 解耦**：业务 Crate（`korafs-fs` / `korafs-media` / `korafs-office` / `korafs-downloader`）仅可依赖 `korafs-core` 及必要的 `korafs-auth`，严禁业务 Crate 横向或循环依赖；Axum Handler 统一通过 `FromRef` 提取子状态，不直接耦合 `AppState`。 | `crates/*/Cargo.toml`, `korafs-server/src/state.rs` |
| **`ARC-02`** | `P0` | **数据库迁移冻结与配置前向兼容**：`0001_init.sql` 为 v1.0.0 冻结基线，禁止修改（防止破坏 SQLx 校验和）；后续表结构变更必须新增递增编号迁移文件（`0002_*.sql`）。`config.rs` 新增字段必须声明 `#[serde(default)]` 或 `#[serde(default = "...")]`，保证旧版 `config.yaml` 无损升级。 | `korafs-core/migrations/`, `korafs-core/src/config.rs` |
| **`ARC-03`** | `P0` | **GitHub Releases 唯一发布源与项目内更新对齐**：正式版本统一通过 `vX.Y.Z` 语义化标签触发 `.github/workflows/release.yml` 构建并发布至 GitHub Releases（附 `korafs-linux-amd64.tar.gz`、独立二进制与 `SHA256SUMS.txt`）。项目内检查更新（`GET /api/v1/system/update`）与一键安装/升级脚本（`deploy/install.sh`）**严格跟随 GitHub Releases（`/releases/latest`）**：优先调用 GitHub Releases API，遭遇 `403`/`429` 限流时自动回退至免限流的 `/releases/latest` 302 重定向解析，绝不回退读取未发布的裸 Git Tag。 | `korafs-server/src/routes/settings.rs`, `.github/workflows/release.yml`, `deploy/install.sh` |
| **`ARC-04`** | `P1` | **全仓库标准化命名与最新 CI 语法**：品牌名统一为 `KoraFS`；工作流 `run-name` 统一为 `KoraFS CI` / `KoraFS Release`；提交信息格式 `KoraFS vX.Y.Z`；对外 HTTP `User-Agent` 统一为 `concat!("KoraFS/", env!("CARGO_PKG_VERSION"))`；GitHub Actions 使用最新 Node 24 兼容版本（`checkout@v7`、`setup-node@v7`、`upload-artifact@v7`、`action-gh-release@v3`）。代码命名：Crate `korafs-<domain>`、Rust 模块/表/字段 `snake_case`、API `/api/v1/<resource>`、Svelte 组件 `PascalCase.svelte`、Store `<name>.svelte.ts`、工具模块 `camelCase.ts`。 | 全仓库、`.github/workflows/` |
| **`ARC-05`** | `P1` | **举一反三、最小化改动与死代码清零**：修复任一缺陷或体验问题时，必须举一反三排查全项目同类实现并一次性根治；交付前必须彻底清理前后端无用代码、废弃配置字段、冗余 `export`、未引用 CSS 类与孤立 i18n 键。 | 全仓库代码审查 |

## 7. 自动化交付门禁与发布前防回退清单

### 7.1 自动化门禁命令（全部必须零错误、零警告通过）

```bash
# 1. 前端类型与组件检查（0 errors, 0 warnings）
cd web && npx svelte-check --threshold error

# 2. 前端生产构建（0 warnings，且产物保留标准 backdrop-filter:blur(）
cd web && npm run build

# 3. 后端全工作区静态检查（全部警告视为错误）
cargo clippy --workspace --all-targets -- -D warnings

# 4. 后端全工作区单元测试
cargo test --workspace
```

### 7.2 发布前防回退核对清单

- [ ] **视觉与性能**：构建 CSS 含标准 `backdrop-filter:blur(`；零毛玻璃透明度跳变；UI 与冻结基线零偏移
- [ ] **布局与移动端**：设置页与下载页异步返回零垂直位移；移动端软键盘不顶壁纸且自动避让底部浮层；`375×812` / `390×844` / `1440×900` 横向溢出 `0px`
- [ ] **国际化与代码洁净**：`zh-CN` / `zh-TW` / `en` 键集合 100% 一致；前后端零死代码、零废弃字段与未引用样式
- [ ] **核心功能与更新**：任务终态防取消覆写、全格式属性无错位、压缩包 `/api/v1/fs/archive/entry` 返回 `404`、多文件流式单 ZIP 分享正常；`/api/v1/system/update` 与 `deploy/install.sh` 严格跟随最新 GitHub Release
- [ ] **安全与部署**：全新部署零权限报错、统一 `journald` 无 `.log` 膨胀、四引擎无 Root 启停正常、`--uninstall-all` 零残留且完整保留用户业务文件
