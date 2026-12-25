# KoraFS 模块边界与工程规范

本文档说明 KoraFS 各模块的职责边界、安全与兼容性约束，以及 CI 自动化检查项。架构说明见 [`ARCHITECTURE.md`](./ARCHITECTURE.md)。

---

## 一、模块职责与边界

| 领域 | 边界与约束 | 校验方式 |
| :--- | :--- | :--- |
| 1. **后端模块** | 7 个 Crate 保持单向 DAG（`korafs-{fs,media,office,downloader}` 仅依赖 `korafs-core` 与 `korafs-auth`）；Handler 通过 `FromRef` 提取子状态，不直接接收 `State<AppState>`；二进制 Crate 内部符号统一 `pub(crate)`。 | `scripts/ci-verify-source.mjs`, `cargo clippy` |
| 2. **前端模块** | 组件统一使用 Svelte 5 Runes；保持既有布局、样式、动效与交互行为一致（`UI-01`）；异步回调在 `await` 后检查组件销毁状态。 | `svelte-check`, `scripts/ci-verify-source.mjs`, `scripts/ci-ui-regression.mjs` |
| 3. **API 边界** | 保持 `/api/v1/*` 路径、方法、参数、响应结构与状态码兼容；`/api/v1/fs/archive/entry` 恒返回 `404`；`/api/v1/health` 与 `/api/v1/public/ui` 返回实际版本；内部错误经 `AppError` 脱敏返回。 | Rust tests, `scripts/ci-ui-regression.mjs` |
| 4. **数据库边界** | `crates/korafs-core/migrations/0001_init.sql` 作为已发布初始迁移保持不变（保证 SQLx checksum 一致），后续表结构变更通过新增递增迁移完成；数据库查询报错时不触发磁盘清理。 | `scripts/ci-verify-source.mjs`（SHA-256 校验） |
| 5. **文件系统边界** | 文件读写统一经过 `korafs-core::sandbox` 校验（拦截 `..`、`\0`、软链接逃逸、`.git`/`.env`/`.korafs_*`/`.korafs-meta`）；原子覆盖与临时目录清理不得误删新建或未复制文件；流式分享 ZIP 无临时落盘。 | `korafs-core`/`korafs-fs` 单元测试 |
| 6. **权限边界** | 只读账号不可执行写操作或访问隐藏文件（后端返回 `403`）；普通读写账号默认不可见隐藏项；密码变更后旧 JWT 即刻失效（`401`）；权限撤销同步清理分享、票据与未完成分片。 | `korafs-auth` 测试, `scripts/ci-ui-regression.mjs` |
| 7. **用户数据边界** | 升级、卸载（`--uninstall` / `--uninstall-all`）与部署脚本不得删除用户网盘数据目录；生产环境变更前建议备份数据库、配置、TLS 证书与下载器登录态。 | `uninstall.rs` 测试 |
| 8. **后台任务边界** | 复制、移动、批量删除、压缩、解压统一通过 `korafs-fs/src/tasks.rs` 写入 `tasks` 表；进度与状态更新带 `AND status='running'`，终态不被取消或延迟刷新覆写。 | `korafs-fs` 单元测试 |
| 9. **媒体处理边界** | 三级播放决策（直出 → Remux → 转码）与 A/V 同步参数保持兼容；`MAX_HLS_SESSIONS = 4` 原子准入；`ffprobe` 与字幕提取受有界信号量限制；转码结束或空闲超时回收 `ffmpeg`；缩略图排除下载中文件。 | `korafs-media` 单元测试 |
| 10. **下载器边界** | 四引擎默认不预装、用户态无 Root 静态二进制、仅监听 `127.0.0.1` 固定端口；默认零做种且 PT 私有种子不注入公共 Tracker；600s 去重隔离、单飞容错快照、Drop-safe 元数据/标签清理、非终态进度封顶 `99.9%`。 | `korafs-downloader` 单元测试 |
| 11. **网络边界** | 反代头仅在来自 `trusted_proxies` 时采信；字幕与探测 HTTP 客户端启用 `PublicOnlyDnsResolver` 与 `.no_proxy()` 防 SSRF；外部 `User-Agent` 统一为 `korafs_core::build_info::USER_AGENT`。 | `korafs-core`/`korafs-media` 单元测试 |
| 12. **配置边界** | `config.yaml`、`korafs.db` 与 TLS 私钥权限为 `0600`；新增配置字段声明 `#[serde(default)]`；拒绝 `CHANGE_ME` / `replace_with_` 占位符密钥或空 OnlyOffice JWT 密钥。 | `korafs-core` 配置测试 |
| 13. **日志边界** | 统一输出至 `systemd-journald`（`tracing`）；主程序与四款下载器不写入无上限独立 `.log` 文件；日志与源码不得包含密码、JWT 密钥、私钥或真实环境凭据。 | `scripts/ci-verify-source.mjs` |
| 14. **资源管理边界** | 异步外部命令配置超时、`kill_on_drop(true)` 与 `Stdio::null()`；内存映射与缓存设有容量上限或定期淘汰；前端 `onDestroy` 清理定时器、中断请求并释放 Blob URL。 | 代码审查 |
| 15. **测试边界** | Rust 测试、前端测试、静态检查与无头 Chromium 回归统一在 GitHub Actions 中运行；不得删除失败测试或放宽断言来绕过失败。 | `.github/workflows/ci.yml` |
| 16. **部署边界** | 生产部署使用经过校验的 GitHub Actions 发布产物（核对 Commit SHA、版本号、`SHA-256`、`ldd` 与 `--version`）；`deploy/korafs.service` 统一调用 `deploy/korafs-prepare.sh`。 | `.github/workflows/release.yml` |
| 17. **构建边界** | 构建、打包、内嵌资源与校验统一由 GitHub Actions 基于锁文件（`Cargo.lock` / `web/package-lock.json`）完成，无缓存环境下可重复构建。 | `.github/workflows/ci.yml`, `release.yml` |

---

## 二、核心工程约束

### 1. 安全隔离、网络与部署运维（`SEC`）
- **`SEC-01` (`P0`)**：首次初始化通过 `OsRng` 生成随机管理员密码；不得硬编码个人密码；修改密码后旧 JWT 通过密码指纹即刻失效。
- **`SEC-02` (`P0`)**：只读账号不可执行写操作或查看隐藏项（沙箱层返回 `403`）；普通读写账号默认关闭隐藏项访问。
- **`SEC-03` (`P0`)**：文件、媒体、压缩包、搜索与上传路径经规范化与软链接真实路径校验，阻断 `..`、`\0`、Zip-Slip、7z `@listfile` 注入及 `.git`/`.env`/`.korafs_*`/`.korafs-meta`。
- **`SEC-04` (`P0`)**：`HttpOnly` Cookie 鉴权；`auth.jwt_secret`、`auth.share_hmac_secret`（及启用 OnlyOffice 时的 `office.jwt_secret`）须为独立随机密钥（≥32 字节并拒绝占位符）；敏感文件权限 `0600`。
- **`SEC-05` (`P1`)**：支持原生 `rustls` HTTPS 证书配置、上传、自签、热重载、HTTP 307/308 跳转与 `--disable-tls` 应急恢复。
- **`SEC-06` (`P1`)**：公网推荐经 Nginx / Caddy / Traefik 终结 TLS 1.2/1.3（启用 HSTS），`deploy/nginx.conf` 声明 `default_server`；主服务与下载器默认监听 `127.0.0.1` 回环。
- **`SEC-07` (`P1`)**：`korafs.service` 通过 `korafs-prepare.sh` 准备依赖与安全属主（不跟随符号链接）；统一 `journald` 日志避免 `.log` 膨胀；`--uninstall` / `--uninstall-all` 清理运行文件且保留用户业务文件。

### 2. 界面一致性、动效性能与多端适配（`UI`）
- **`UI-01` (`P0`)**：保持全站布局、配色、毛玻璃样式、动效曲线与交互行为一致，避免非预期的界面与交互变更。
- **`UI-02` (`P0`)**：六套内置主题、自定义壁纸与登录页启用真实半透明毛玻璃（`glass_opacity` 20%–100%，默认 `68%`）；CSS 源码中 `-webkit-backdrop-filter` 必须位于标准 `backdrop-filter` 之前；不在毛玻璃祖先节点施加动画造成透明度跳变。
- **`UI-03` (`P1`)**：`.glass-toolbar` 不对 `backdrop-filter` 过渡插值；高频列表/宫格卡片收窄为 `transition-colors`；遵守 `prefers-reduced-motion`（含播放器关键帧与加载条）。
- **`UI-04` (`P1`)**：页面切换、目录进退（`8px` 轻升淡入，不使用水平翻页）、抽屉与弹窗统一采用 `--ease-spring` GPU 合成动画；视口居中 `ActivitySpinner` 单实例。
- **`UI-05` (`P1`)**：异步模块固定高度避免布局跳动（WebDAV `h-[60px]`、迅雷状态栏 `h-10`、下载筛选轨 `h-8`）；移动端背景锁定 `--bg-lock-w`/`--bg-lock-h` 防软键盘缩放，检测 `data-kb-open` 隐藏底部浮层，边缘滑动返回拦截原生翻页特效。
- **`UI-06` (`P1`)**：`.glass-toolbar` 吸顶、顶栏下拉经 Portal 挂载至顶层；`UserAvatar.svelte` 保持极简线条 SVG。
- **`UI-07` (`P0`)**：文件夹展示项数与总大小；右键「属性」置末位且分类型展示元数据字段；多文件/目录分享走实时流式单 ZIP；压缩包 `/api/v1/fs/archive/entry` 恒返回 `404`；Markdown GFM 安全渲染；PPTX 按真实幻灯片顺序渲染。
- **`UI-08` (`P0`)**：桌面端与移动端常用视口无横向滚动溢出；`zh-cn`、`zh-tw`、`en` 三语词典键与占位符保持一致。

### 3. 媒体播放、转码与字幕（`MED`）
- **`MED-01` (`P0`)**：三级播放决策（直出 → 硬解/硬编 → 软解兜底）；Remux 启用 `-noaccurate_seek`、`-avoid_negative_ts make_non_negative`、`-muxdelay 0 -muxpreload 0`、`-af aresample=async=1000`（首次 Remux 不强加 `+genpts` 兼容含 B 帧封装，回退时启用）。
- **`MED-02` (`P1`)**：播放模式准确联动；HLS 原子准入上限 4 会话，空闲超时回收且无残留 `ffmpeg`。
- **`MED-03` (`P0`)**：播放与图片预览隐藏右下角磁盘胶囊；多源指纹字幕排除年份误判并保留解压真实格式；外部请求启用 SSRF 防护。

### 4. 缩略图与磁盘 I/O 保护（`THM`）
- **`THM-01` (`P1`)**：前台优先并发调度、同键单飞合并、损坏文件熔断不再高频重试。
- **`THM-02` (`P0`)**：实时同步四引擎活跃下载路径与临时后缀（含 `.aria2`/`.!qB`/`.xltd`/`.part`），不对下载中文件触发缩略图。
- **`THM-03` (`P1`)**：删除/重命名/移动联动清理缩略图与缓存；`inotify` 防抖归并防事件风暴；事件消费与后台退让休眠解耦。

### 5. 四引擎无 Root 下载器（`DL`）
- **`DL-01` (`P0`)**：qBittorrent（`8080`）、Transmission（`9090`）、aria2（`6060`）、迅雷（`7070`）默认不预装、回环监听、用户态官方静态二进制管理。
- **`DL-02` (`P1`)**：600s 提交去重隔离与后缀隔离；公共 Tracker 热缓存（单飞防惊群）；PT 私有种子不注入公共 Tracker；默认零做种。
- **`DL-03` (`P1`)**：按引擎独立代次的单飞快照与 180s 容错兜底；精确状态映射与非终态 `99.9%` 进度封顶；`aria2` 内存缓存 + 删除墓碑防阻塞与幽灵复活；qB 兼容 v4/v5；TR 卡尾自愈保护 180s 冷却；迅雷嵌套目录遍历与删除无残留文件。
- **`DL-04` (`P0`)**：磁力元数据预检与隔离临时任务通过 Drop-safe 守卫自动清理任务、`korafs_inspect_*`/`korafs_iso_*` 标签（调用 `deleteTags`）与 `.korafs-meta` 暂存目录。

### 6. 架构、版本与发布（`ARC`）
- **`ARC-01` (`P0`)**：单向 DAG + `FromRef` 子状态提取。
- **`ARC-02` (`P0`)**：`0001_init.sql` 校验和保持不变；`config.rs` 配置项声明 `#[serde(default)]` 保持前向兼容。
- **`ARC-03` (`P0`)**：GitHub Releases `/releases/latest` 为默认发布源（API 超时/异常/限流自动回退 `302` 重定向解析）；自更新校验 `.sha256`、ELF 魔数后原子替换并优雅重启。
- **`ARC-04` (`P1`)**：品牌名统一 `KoraFS`；工作流 `KoraFS CI` / `KoraFS Release`；UA 统一 `build_info::USER_AGENT`；Actions 使用 Node 24 兼容固定主版本。
- **`ARC-05` (`P1`)**：清理未使用的代码、依赖、样式与多语言键。

---

## 三、CI 自动化检查项

| 检查项 | 执行命令 | 说明 |
| :--- | :--- | :--- |
| 源码与配置检查 | `node scripts/ci-verify-source.mjs` | 版本、迁移文件、模块依赖与多语言词典检查 |
| 前端类型检查 | `cd web && npx svelte-check --tsconfig ./tsconfig.json --threshold warning` | Svelte 与 TypeScript 类型检查 |
| 前端单元测试 | `node --test web/tests/frontend.test.mjs` | 前端工具函数测试 |
| 前端生产构建 | `cd web && npm run build` | 前端打包与样式产物检查 |
| Rust 静态检查 | `cargo clippy --workspace --all-targets --locked -- -D warnings` | Rust 静态代码检查 |
| Rust 测试 | `cargo test --workspace --locked` | Workspace 单元与集成测试 |
| 单二进制构建 | `cargo build --release --locked -p korafs-server` | Release 单二进制构建与动态库检查 |
| 浏览器集成测试 | `node scripts/ci-ui-regression.mjs` | 无头浏览器接口与页面检查 |
| 产物清单与校验 | `sha256sum` + `BUILD_MANIFEST.json` | 发布包校验文件与构建清单生成 |
