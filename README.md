# xlmage

基于 **Rust（Axum 0.8 + OpenDAL 0.60 + SQLx 0.9）** 与 **Leptos 0.8（WASM CSR）** 的单二进制自托管图床。默认零依赖（SQLite WAL + 本地磁盘）开箱即用，支持 PostgreSQL 与多实例对象存储热重载，采用 StyleKit「瑞士国际风格」（`swiss-style`）设计语言。

- **版本**：`v0.1.0`
- **工具链**：固定 `rustc 1.100.1`（[rust-toolchain.toml](rust-toolchain.toml)），MSRV `>= 1.95`
- **协议**：**MIT + No Capture License（MITNC-1.1）**（`LicenseRef-MITNC-1.1`，源码可用协议，详见 [LICENSE](LICENSE)）
- **文档**：架构与规范见 [docs/design.md](docs/design.md) ｜ 实测基准与编译配置说明见 [docs/benchmarks.md](docs/benchmarks.md)

## 核心特性

### 完整动态前台 + 零 JS SSR 出口 + 管理控制台
- **动态前台（Leptos 0.8 CSR）**：
  - `/`：交互式上传工作台（拖拽 / 点击 / `Ctrl/⌘+V` 粘贴、多图并发 `≤ 2`、XHR 进度条、可选 `OffscreenCanvas` 预压缩、`blake3` 秒传预检与免重传秒传提交、过期 TTL 选择、实时公开精选预览）。
  - `/explore`：公共广场（关键词搜索、格式筛选、排序、分页、居中灯箱 `←`/`→`/`Escape`，受后台 `allow_public_gallery` 实时开关控制）。
  - `/history`：游客本地上传历史（`localStorage` 持久化，支持多格式复制与真实 `delete_token` 远端删除）。
  - `/login`、`/register`：统一登录与自助注册（默认关闭开放注册，受 `allow_registration` 实时开关控制，IP 限流 + Argon2id + 自动绑定默认用户组）。
  - `/api-docs`：公开接口文档、实时 `curl` / Typora CLI 示例、免登录导出占位符版 ShareX `.sxcu` / PicGo / uPic 配置与 RFC 9457 错误码表。
- **零 `<script>` Askama SSR**：`/i/{short_id}`（OpenGraph / Twitter 卡片）、`/s/{code}`（单图 / 相册密码分享）、`/oembed`、`/api/v1/images/by-token/{token}`（删除确认页），以及无 JS 游客上传降级 `POST /upload`。
- **管理控制台（`/admin/*`）**：首启初始化向导、概览仪表盘、批量上传器、图库详情抽屉、相册、分享链接、API Token 与客户端导出中心、多实例存储策略（`ArcSwap` 无锁热重载）、角色组（含游客组 `id=0`）与策略绑定矩阵、用户管理、异步任务队列、审计日志、系统设置与 `Ctrl/⌘+K` 命令面板。
- **单二进制交付**：`rust-embed` 内嵌全部前端 WASM 产物与独立单线程 `blake3` 哈希 Worker（`/hasher/worker.js`），零外网字体 / CDN 依赖，不开启 `COOP`/`COEP`（避免拦截第三方外链图片）。

### 秒传预检与上传一致性
- **前端流式哈希 + 真正免重传秒传**：登录用户在非字节变更策略下，先由独立 `blake3` WASM Worker 计算摘要并请求只读 `POST /api/v1/upload/precheck`；命中后直接调用 `POST /api/v1/upload/instant` 完成秒传提交，跳过完整文件 XHR 上传；策略启用 EXIF 剥离 / WebP 转码等字节变更规则时前置返回 `409 Conflict` 并自动回退完整上传。
- **严格租户隔离与完整不变量**：`POST /api/v1/upload/instant` 要求已登录态 + CSRF 校验（Session）+ `Permission::Upload` + 限流与并发配额，仅查询**当前调用者本人**在目标存储策略下的 `active` 对象，对不存在、跨租户与游客对象统一返回 `404`（无存在性侧信道），并复用统一配额 / MIME / SVG / 过期时间 / 审计日志流程。
- **分层暂存与原子事务**：`<= 4 MiB` 小图纯内存快路径处理，`> 4 MiB` 自动溢写临时文件并由单次 RAII `TempFileGuard`（`cleanup` + `Drop` 兜底）清理；建图、对象去重引用计数与可选 `album_id` 绑定在**单个数据库事务**内原子提交或回滚（SQLite & PostgreSQL，PG 使用 `FOR UPDATE` 防并发删除竞态）。

### 高性能分发与媒体管线
- **静态资源零拷贝交付**：`static_assets.rs` 对 `rust-embed` 借用数据使用 `Bytes::from_static` 零拷贝，启动期预计算 `ETag` 与 `.gz` sidecar，并缓存已注入元信息的 `index.html`；`snippets/*` 与 `hasher/*` 返回 `no-cache` + `ETag`（`304`），构建脚本自动刷新哈希与 `sha384` SRI，避免升级白屏。
- **网关热缓存、请求合并与完整 Range**：
  - 公开且 `<= 512 KiB` 的对象进入 `moka` RAM 热缓存，并通过 `try_get_with` **合并并发冷启动回源**（错误不缓存、超限流式旁路）。
  - 零 I/O `HEAD`、`Content-Length`、`Accept-Ranges: bytes`、单范围 `206 Partial Content` / `416`、以及遵循 RFC 9110 §13.1.5 强 ETag 校验的 `If-Range`（不匹配、弱 ETag 或 HTTP-date 自动回退完整 `200 OK`）。
  - 公开非 SVG 就绪对象在支持原生预签名的后端可下发短时 `307` 重定向，否则代理流式透传；模块按类型安全建模（`AccessMode` / `DeliveryMode` / `MediaRequest`）。
- **纯 Rust 媒体管线与 Worker 一致性**：
  - `infer` 魔数探测、动图（GIF / APNG `acTL` / 动画 WebP）原图透传 + 首帧静态缩略图、`image::Limits` + 全局解码信号量防炸弹图 OOM、EXIF `Orientation` 扶正后无损剥离元数据、`fast_image_resize` + `zenwebp 0.5`。
  - **单次解码双变体**（同时产出 `thumb` 与 `medium`）+ `tokio::sync::Notify` 实时唤醒 Worker。
  - **防孤儿变体与租约心跳**：捕获 `find_by_id` 错误及事务错误清理已上传对象；`upsert_batch_returning_replaced` 在单事务内原子更新变体并返回被覆盖的旧 `object_key` 供提交后清理；执行期间由 `LeaseRenewalGuard` 定期调用 `renew_lease` 续期租约。
- **双数据库与限流**：`SQLite` 读写分离连接池（逐连接 `WAL` + `foreign_keys` + `BEGIN IMMEDIATE`）与 `PostgreSQL`（`FOR UPDATE SKIP LOCKED`），附带性能覆盖 / 部分索引迁移 `0002_perf_indexes.sql`；分片滑动窗口限流器降低全局锁竞争；`Cargo.toml` 仅对 CPU 密集型 crate（编解码、压缩、哈希、密码学）启用 `opt-level = 3`，兼顾体积与吞吐。

### 多实例存储与安全基线
- **OpenDAL 0.60 多实例存储**：支持 `Local`、`S3` 兼容（MinIO / B2 / Kodo 等）、`Cloudflare R2`、`阿里云 OSS`、`腾讯云 COS`，对象 Key 强制不含原始文件名。
- **安全默认值**：默认关闭游客上传、开放注册、SVG 上传与远程 URL 抓取（开启 SVG 后强制 `attachment` + `sandbox` CSP）；`Argon2id` 密码、`ChaCha20-Poly1305` + `HKDF-SHA256` 凭据加密、全表不透明令牌 `SHA-256 hex`、统一鉴权防私密图枚举、双重提交 CSRF、可信反代 IP 解析、RFC 9457 错误体与 `utoipa 6.0` OpenAPI `3.1`。

## 基准性能摘要

以下数据取自 [docs/benchmarks.md](docs/benchmarks.md)（Apple M5 Pro / 18 核 / `rustc 1.100.1`，内嵌真实 release WASM 产物，使用仓库内 [scripts/bench.sh](scripts/bench.sh) 实测）。对比全量 `opt-level = "z"` 与早期 `a7899c0`（I/O crate 也开 `opt-level = 3`），当前 `scoped-cpu-only` 配置将 stripped 二进制体积缩减至 **`19,077,600 B`（`18.19 MiB`，较 `a7899c0` `-2.50%`）**：

| 指标 | `all-opt-z` | **`scoped-cpu-only`（当前）** |
| :--- | ---: | ---: |
| Stripped 单二进制体积 | `17.32 MiB` | **`18.19 MiB`** |
| `GET /` `304` identity（`p50` / `req/s`） | `0.055 ms` / `17,223.9` | **`0.063 ms` / `15,159.7`** |
| `GET /xlmage-web-*_bg.wasm` gzip（`p50` / `MiB/s`） | `0.184 ms` / `4,105.09` | **`0.177 ms` / `4,135.71`** |
| `GET /r/small` RAM 热缓存（`p50` / `MiB/s`） | `0.152 ms` / `1,146.54` | **`0.141 ms` / `1,261.34`** |
| `HEAD /r/small`（`p50` / `req/s`） | `0.071 ms` / `13,321.2` | **`0.068 ms` / `13,681.1`** |
| `GET /r/large` `5.04 MiB` 流式（`p50` / `MiB/s`） | `1.632 ms` / `2,971.74` | **`1.238 ms` / `4,093.87`** |
| `1600×1100` WebP 双变体生成（`thumb` + `medium`） | `351.63 ms` | **`162.29 ms`（`2.17×` 更快）** |

本地一键复现基准测试（仅依赖 `bash`、`curl`、Python 3 标准库与 `xlmage` 二进制，退出自动清理进程与临时目录）：

```bash
env PATH="$HOME/.cargo/bin:$PATH" cargo build --release --locked -p xlmage-bin
./scripts/bench.sh --bin ./target/release/xlmage --label local
```

## Workspace 与模块结构

| 路径 | 职责 |
| :--- | :--- |
| `crates/xlmage-shared` | 前后端共享枚举、DTO（含秒传提交）、`RoleGroupConfig`、RFC 9457 错误与校验（零后端依赖） |
| `crates/xlmage-core` | 领域模型、去方言耦合 `Repository` / 存储 / 媒体 Trait、`SecretBox`、Argon2id、SSRF 校验与分片限流 |
| `crates/xlmage-db` | `sqlx 0.9.1` SQLite WAL（读写分离池）与 PostgreSQL 双实现及事务化契约测试 |
| `crates/xlmage-storage` | `opendal 0.60.0` 多实例热重载注册表与安全 Key 校验 |
| `crates/xlmage-media` | 魔数 / SVG 隔离、动图探测、EXIF 扶正与剥离、单次解码双变体缩放与 `zenwebp` 编码 |
| `crates/xlmage-server` | Axum 0.8 路由、REST API、OpenAPI `3.1`、Askama SSR、模块化分发网关 `gateway/{mod,access,cache,conditional,range,response}.rs`、模块化上传管线 `upload/{mod,multipart,staging,service,persistence,response}.rs`、异步 Worker 与 `rust-embed` |
| `crates/xlmage-web` | `Leptos 0.8` CSR 动态前台门户与 `/admin/*` 管理控制台 |
| `crates/xlmage-hasher-wasm` | 独立单线程流式 `blake3` WASM Worker |
| `crates/xlmage-bin` | 单二进制 CLI 入口（`serve` / `init` / `migrate` / `upload` / `keygen` / `healthcheck` / `info`） |
| `migrations/{sqlite,postgres}/` | 分方言数据库迁移（含 `0002_perf_indexes.sql` 覆盖与部分索引） |

## 从源码构建

### 环境要求
- Rust **`1.100.1`**（由 [rust-toolchain.toml](rust-toolchain.toml) 固定；依赖最低要求 `>= 1.95`）
- `wasm32-unknown-unknown` target、`trunk`（`0.22.2`）、`wasm-bindgen-cli`（与 `Cargo.lock` 精确一致：`0.2.130`）、`binaryen`（`wasm-opt`）、`python3`、`openssl`

### 构建步骤

```bash
# 1. 构建前端门户与管理台（输出到 crates/xlmage-web/dist/）
cd crates/xlmage-web && trunk build --release && cd ../..

# 2. 构建独立单线程 blake3 WASM Worker 并平铺拷入 dist/hasher/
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

> 若系统 `PATH` 中 Homebrew `rustc` 排在 `~/.cargo/bin` 之前，请在命令前加 `env PATH="$HOME/.cargo/bin:$PATH"` 以确保使用 `rustup` 管理的固定工具链。

## 快速启动

```bash
# 1. 生成默认安全配置（含随机 256-bit master_key，Unix 权限 0600）
./target/release/xlmage init --output ./xlmage.toml

# 按需修改 ./xlmage.toml 中的 public_base_url（纯本地 HTTP 调试时将 secure_cookies 设为 false）

# 2. 启动服务（首次无管理员时，日志会打印一次性 setup_token）
./target/release/xlmage serve --config ./xlmage.toml
```

访问日志提示的 `/admin/setup?token=<setup_token>` 完成管理员账号与初始存储策略初始化：
- 前台与上传工作台：`/`
- 公共广场：`/explore` ｜ 本地历史：`/history` ｜ 接口与客户端导出：`/api-docs`
- 登录 / 注册：`/login`、`/register` ｜ 管理后台：`/admin/`
- 探针：`/healthz`、`/readyz` ｜ OpenAPI：`/api/v1/openapi.json`

## CLI 子命令（`xlmage`）

- `serve [--config <path>]`：启动 HTTP 服务、SSR、分发网关与后台 Worker。
- `init [--config <path>] [--output <path>] [--force]`：生成默认安全 `xlmage.toml`（`0600`）。
- `migrate [--config <path>]`：执行嵌入数据库迁移后退出。
- `upload [--endpoint <url>] [--token <tok>] [--token-env <ENV>] [--config <path>] [--visibility public|private] [--ttl <secs>] [--album <id>] <paths...>`：独立 HTTP 客户端（不连库、不起服务），**兼容 Typora 自定义命令契约**——仅在全部成功后向 `stdout` 逐行输出直链 URL，日志与错误均输出到 `stderr`。
- `keygen`：生成 Base64 编码的 32 字节 `master_key`。
- `healthcheck [--url <http://127.0.0.1:8080/readyz>] [--timeout-secs 5]`：供极简 / `scratch` 容器使用的内置探针。
- `info`：输出版本号、编译期启用的数据库 / 存储特性与 MSRV。

### Typora 自定义命令示例

```bash
XLMAGE_TOKEN=<你的API_Token> /path/to/xlmage upload --endpoint https://img.example.com
```

## 部署模板

[deploy/](deploy/) 目录提供以下参考模板：
- `xlmage.toml.example`、`.env.example`
- `compose.sqlite.yml`、`compose.postgres.yml`（均已通过 `docker compose config` 校验）
- `nginx.conf.example`、`Caddyfile.example`（包含 `60m` / `60MB` 上传体、流式透传、屏蔽公网 `/metrics` 与禁加 `COOP`/`COEP` 提示）
- `Dockerfile.minimal`（三阶段 `musl` + `scratch` 模板；**尚未在 Linux 环境实际执行 `docker build`，首次构建需实测 `aws-lc-sys`/`ring` 静态链接与最终镜像体积**）

## 测试与 CI

仓库内置 GitHub Actions 工作流 [.github/workflows/ci.yml](.github/workflows/ci.yml)，按固定版本 `1.100.1` 并行执行：
- **`backend` 任务**：预拉取 `postgres:17-alpine`、安装 `trunk@0.22.2` 并先构建 `crates/xlmage-web` WASM 产物，随后运行全工作区 `clippy` 与 `cargo test --locked`（含 SQLite/PostgreSQL 契约测试、安全回归与 Gateway / Upload / Worker 边界测试）。
- **`wasm` 任务**：运行 `xlmage-web` 与 `xlmage-hasher-wasm` 的 `wasm32-unknown-unknown` `clippy` 与宿主机单元测试。

本地验证命令（先确保已执行一次 `trunk build --release` 以生成 `crates/xlmage-web/dist/` 供内嵌静态资源测试使用）：

```bash
# Clippy（宿主机 + wasm32）
env PATH="$HOME/.cargo/bin:$PATH" cargo clippy --workspace --all-targets -- -D warnings
env PATH="$HOME/.cargo/bin:$PATH" cargo clippy -p xlmage-web -p xlmage-hasher-wasm --target wasm32-unknown-unknown -- -D warnings

# 测试（后端全量含临时 postgres:17-alpine 容器 + WASM/前端单元测试）
env PATH="$HOME/.cargo/bin:$PATH" cargo test --locked
env PATH="$HOME/.cargo/bin:$PATH" cargo test --locked -p xlmage-web -p xlmage-hasher-wasm
```

## 开源协议

本项目采用 **[MIT + No Capture License (MITNC-1.1)](LICENSE)**（`SPDX-License-Identifier: LicenseRef-MITNC-1.1`，Copyright © 2026 lbyxiaolizi）。

- 对于非受排除方（non-Excluded Party），享有与 MIT 基本一致的使用、复制、修改、合并、发布、分发、再许可与销售权利（须保留版权声明、完整协议文本与 SPDX 标识）。
- **注意**：MITNC-1.1 属于**源码可用协议（Source-Available，非 OSI 认证的传统开源协议）**。协议第 2 条包含 *No Capture* 排除条款及文本与数据挖掘（TDM）权利保留（包括 EU Directive 2019/790 Art. 4(3)），限制受排除的 AI 模型控制组及其关联爬取、训练、评估或分发活动；详情请以 [LICENSE](LICENSE) 完整英文原文为准。
