# Contributing to KoraFS

## 1. 模块边界
- 业务 Crate 仅允许依赖 `korafs-core`（以及必要的 `korafs-auth`），严禁业务 Crate 之间循环或横向耦合。
- 所有 Axum Handler 统一通过 `FromRef` 提取子状态，不直接依赖 `korafs-server::AppState`。

## 2. 数据库平滑升级规范（严禁破坏校验和）
- `crates/korafs-core/migrations/0001_init.sql` 为 v1.0.0 冻结基线，**发布后严禁修改**。
- 后续所有表结构变更必须新增顺序编号迁移文件（如 `0002_<feature>.sql`、`0003_<feature>.sql`），由 `sqlx::migrate!` 自动完成无损升级，禁止在 `db.rs` 中堆叠运行时 `ALTER TABLE` 补丁。

## 3. 配置前向兼容规范
- `crates/korafs-core/src/config.rs` 新增任意配置项时，必须声明 `#[serde(default)]` 或 `#[serde(default = "...")]`，保证旧版 `config.yaml` 可直接升级启动。

## 4. 命名规范
- Crate：`korafs-<domain>`；二进制与默认数据库：`korafs` / `./data/korafs.db`。
- 数据库表、字段与 Rust 模块：`snake_case`；索引统一命名 `idx_<table>_<column>`。
- API 路由：统一挂载 `/api/v1/<resource>`；前端组件 `PascalCase.svelte`，状态 Store `<name>.svelte.ts`，工具函数 `camelCase.ts`。

## 5. 发布前检查
- 提交或打包前执行 `cd web && npm run build` 与 `cargo build --release -p korafs-server`，确保 0 警告通过。
