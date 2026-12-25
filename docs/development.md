# 开发与架构指南

本文档面向参与 `xlmage` 源码构建、功能开发、测试与性能验证的贡献者。

## Workspace 结构与依赖边界

项目包含 9 个 Crate，采用严格的依赖分层：

| Crate | 类型 | 职责与边界约束 |
| :--- | :--- | :--- |
| `xlmage-shared` | 共享库 | 枚举、DTO、`RoleGroupConfig`、`StorageDriverConfig`、RFC 9457 错误与校验；**必须保持 WASM 兼容**（禁止引入 `sqlx`/`tokio`/`opendal`/`image`/`axum`/`getrandom`） |
| `xlmage-core` | 领域层 | 领域模型、存储/数据库/媒体 Trait、配置加载与校验、`SecretBox`、Argon2id、SSRF 校验、分片限流器；不耦合具体 DB/存储/Web 框架 |
| `xlmage-db` | 数据层 | `sqlx 0.9.1` SQLite（WAL、读写分离连接池）与 PostgreSQL（`FOR UPDATE SKIP LOCKED`）实现，内嵌 `migrations/{sqlite,postgres}/` |
| `xlmage-storage` | 存储层 | `opendal 0.60.0` 多实例运行时注册表（`ArcSwap` 热重载）与对象路径安全校验 |
| `xlmage-media` | 媒体层 | 魔数/动图探测、EXIF 扶正与无损剥离、`image::Limits` 解码信号量、单次解码双变体缩放与 `zenwebp` 编码 |
| `xlmage-server` | 服务层 | Axum 0.8 路由、REST API、OpenAPI `3.1`、Askama SSR、分发网关、上传管线、异步 Worker 与 `rust-embed` 资源托管 |
| `xlmage-web` | WASM 前端 | `Leptos 0.8` CSR 动态前台门户与 `/admin/*` 管理控制台（从默认宿主机构建成员中排除，单独以 `wasm32-unknown-unknown` 编译） |
| `xlmage-hasher-wasm` | WASM Worker | 独立单线程流式 `blake3` 计算模块（不得引入 `leptos`/`image` 或后端依赖） |
| `xlmage-bin` | 单二进制入口 | CLI（`serve`/`init`/`migrate`/`upload`/`keygen`/`healthcheck`/`info`）；`upload` 子命令禁止连接数据库或启动服务 |

## 服务端核心模块布局

`crates/xlmage-server/src/` 中两个高复杂度子系统已按职责拆分：

- **分发网关（`gateway/`）**：
  - `mod.rs`：路由入口与核心编排（以强类型 `MediaRequest` / `AccessMode` / `DeliveryMode` 替代布尔标志）
  - `access.rs`：公开缓存快速路径与鉴权解析
  - `cache.rs`：公开小对象 `moka` RAM 字节缓存与 `try_get_with` 并发回源合并
  - `conditional.rs`：`If-None-Match` 与 RFC 9110 §13.1.5 强 ETag `If-Range` 校验
  - `range.rs`：单范围字节 `Range` 解析（`206` / `416`）
  - `response.rs`：响应头组装、`HEAD` 响应与预签名重定向
- **上传管线（`upload/`）**：
  - `mod.rs`：HTTP 入口导出
  - `multipart.rs`：流式 Multipart 提取与字段解析
  - `staging.rs`：`<= 4 MiB` 内存快路径与 `> 4 MiB` 磁盘溢写暂存及单次 RAII 清理
  - `service.rs`：鉴权、限流、策略校验、媒体探测及秒传提交业务编排
  - `persistence.rs`：对象存储上传、原子建图/去重/相册事务与失败回滚清理
  - `response.rs`：URL 构造与 `UploadDataDto` 组装

### 缓存与异步任务要点
- **多级缓存**：公开元数据缓存、变体元数据缓存、公开小对象字节缓存（`<= 512 KiB`，`try_get_with` 防并发击穿）以及启动期零拷贝静态资源 + 预压缩 `.gz` sidecar + 动态注入 `index.html` 缓存。
- **后台 Worker**：通过 `tokio::sync::Notify` 实时唤醒，执行期间由周期心跳续租任务（`renew_lease`）维持租约并在完成/Drop 时终止；变体生成采用单次解码双输出 + 单事务批量 `upsert_batch_returning_replaced`，并在错误或重试覆盖时清理孤儿对象。
- **数据库迁移**：位于根目录 `migrations/sqlite/` 与 `migrations/postgres/`，包含初始表结构 `0001_mvp_init.sql` 与性能索引 `0002_perf_indexes.sql`。新增迁移时须同时维护两套方言文件。

## 从源码构建

### 工具链要求
- Rust **`1.100.1`**（由 [rust-toolchain.toml](../rust-toolchain.toml) 固定；工作区 MSRV `>= 1.95`）
- `wasm32-unknown-unknown` target
- `trunk` `0.22.2`
- `wasm-bindgen-cli` `0.2.130`（必须与 `Cargo.lock` 精确一致）
- `binaryen`（提供 `wasm-opt`）、`python3`、`openssl`

### 完整构建步骤

```bash
# 1. 构建前端 WASM 产物（输出至 crates/xlmage-web/dist/）
cd crates/xlmage-web && trunk build --release && cd ../..

# 2. 构建独立单线程 blake3 WASM Worker 并放入 dist/hasher/
cargo build --release --locked --target wasm32-unknown-unknown -p xlmage-hasher-wasm
mkdir -p crates/xlmage-web/dist/hasher
wasm-bindgen --target web --no-typescript \
  --out-dir crates/xlmage-web/dist/hasher \
  target/wasm32-unknown-unknown/release/xlmage_hasher_wasm.wasm
wasm-opt -Oz \
  --enable-bulk-memory-opt --enable-nontrapping-float-to-int \
  --enable-sign-ext --enable-mutable-globals \
  crates/xlmage-web/dist/hasher/xlmage_hasher_wasm_bg.wasm \
  -o crates/xlmage-web/dist/hasher/xlmage_hasher_wasm_bg.wasm
cp crates/xlmage-hasher-wasm/worker.js crates/xlmage-web/dist/hasher/worker.js

# 3. 编译内嵌全部前端产物的单二进制
cargo build --release --locked -p xlmage-bin
```

> 说明：`crates/xlmage-web/dist/` 中除 `index.html` 与 `.gitkeep` 外的哈希产物被 `.gitignore` 忽略。每次修改 `xlmage-web` 或 `xlmage-shared` 后，需重新执行 `trunk build --release` 以更新内嵌资源与 `dist/index.html`。

## 测试与静态检查

执行后端全量测试前请确保已完成一次 `trunk build --release`（静态资源预压缩测试会读取 `crates/xlmage-web/dist/` 中生成的 `.wasm` 文件）。PostgreSQL 契约与端到端测试依赖本地 Docker 启动临时 `postgres:17-alpine` 容器。

```bash
# Clippy（宿主机 + wasm32）
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p xlmage-web -p xlmage-hasher-wasm --target wasm32-unknown-unknown -- -D warnings

# 测试
cargo test --locked
cargo test --locked -p xlmage-web -p xlmage-hasher-wasm
```

主要集成与边界测试套件：
- `crates/xlmage-db/tests/{sqlite_contract,postgres_contract}.rs`：双数据库事务、相册原子绑定、变体批量 upsert 与租约续期契约测试。
- `crates/xlmage-server/tests/security_regression.rs`：鉴权、CSRF、私密图防枚举、SVG 隔离与安全基线回归。
- `crates/xlmage-server/tests/gateway_edge.rs`：`<= 512 KiB` RAM 切片、`> 512 KiB` 后端范围流、`If-Range`、末字节请求与并发回源合并。
- `crates/xlmage-server/tests/upload_edge.rs`：`4 MiB` / `4 MiB + 1` 边界、临时文件清理、秒传提交与跨租户隔离。
- `crates/xlmage-server/tests/worker_edge.rs`：异常清理、重试覆盖孤儿文件回收与租约心跳续期。
- `crates/xlmage-server/tests/home_page.rs`：前台门户路由、无 JS SSR 与静态资源预压缩协商。

## CI 与基准测试

- **CI**：[.github/workflows/ci.yml](../.github/workflows/ci.yml) 在固定工具链 `1.100.1` 下并行运行 `backend`（前端构建 + 全量 Clippy + 含 PostgreSQL 容器测试）与 `wasm`（`wasm32` Clippy + 前端与 Worker 单测）。
- **压测与 Release 调优**：使用 [scripts/bench.sh](../scripts/bench.sh) 即可在隔离临时实例上复现静态交付、网关流式/Range、上传与变体生成指标；历史对比与当前 `[profile.release]` 选型依据见 [benchmarks.md](benchmarks.md)。
