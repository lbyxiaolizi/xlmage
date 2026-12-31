# xlmage

基于 **Rust（Axum 0.8 + OpenDAL 0.60 + SQLx 0.9）** 与 **Leptos 0.8（WASM CSR）** 的单二进制自托管图床。默认零依赖（SQLite WAL + 本地磁盘）开箱即用，支持 PostgreSQL 与多实例对象存储热重载，采用瑞士国际风格（Swiss International Style）极简界面。

- **版本**：`v0.1.0`
- **工具链**：Rust `1.100.1`（[rust-toolchain.toml](rust-toolchain.toml)），MSRV `>= 1.95`
- **协议**：**MIT + No Capture License（MITNC-1.1）**（`LicenseRef-MITNC-1.1`，源码可用协议，详见 [LICENSE](LICENSE)）
- **文档**：[文档中心](docs/README.md) ｜ [配置](docs/configuration.md) ｜ [部署运维](docs/deployment.md) ｜ [API 与 CLI](docs/api.md) ｜ [安全模型](docs/security.md) ｜ [开发指南](docs/development.md) ｜ [基准测试](docs/benchmarks.md)

## 核心特性

### 动态前台、无 JS 出口与管理后台
- **动态前台**：
  - `/`：上传工作台，支持拖拽、点击与剪贴板粘贴上传、并发控制、实时进度条、可选客户端预压缩、秒传预检与免重传秒传提交、远程 URL 抓取上传栏（双开关开启后可见）、过期时间（TTL）设置及公开精选预览。
  - `/explore`：公共广场，支持关键词搜索、格式筛选、排序、分页与灯箱浏览（受后台公开广场开关实时控制）。
  - `/history`：游客本地上传历史，支持多格式链接复制与凭证删除。
  - `/login`、`/register`：登录与自助注册（默认关闭开放注册，受后台开关实时控制）。
  - `/api-docs`：公开 API 文档与主流客户端配置导出。
- **零 JavaScript SSR 出口**：`/i/{short_id}`（OpenGraph / Twitter 预览卡片）、`/s/{code}`（单图 / 相册密码分享）、`/oembed`、删除确认页，以及无 JS 上传降级 `POST /upload`。
- **管理控制台（`/admin/*`）**：首启初始化向导、含存储占用/去重收益/策略与 MIME 分布图表的概览仪表盘（支持全局与个人视角切换）、批量上传、图库管理与回收站批量恢复、相册、分享链接、API Token 与客户端导出、多实例存储策略热重载、角色组（含游客组）与策略绑定矩阵、用户管理与自助修改密码（自动吊销其他会话并轮换凭证）、异步任务队列、审计日志、系统设置与 `Ctrl/⌘+K` 命令面板。
- **单二进制交付**：内嵌全部前端 WASM 产物与本地哈希 Worker，零外网字体或 CDN 依赖，不开启 `COOP`/`COEP`（避免拦截第三方外链图片）。

### 秒传、直传、兼容层与媒体管线
- **秒传预检与租户隔离**：登录用户在非字节变更策略下先在浏览器端计算内容摘要，预检命中后直接提交秒传，跳过完整文件重传；启用 EXIF 剥离或 WebP 转码等变更规则时自动回退正常上传。秒传严格限定在调用者本人及当前目标策略范围内，不存在跨租户哈希探测或信息泄露。
- **远程 URL 抓取与预签名直传**：可选开启经 SSRF 纵深防护的远程 URL 抓取（静态配置与后台开关双重门禁，逐跳重定向校验与 DNS 固定）；支持原生预签名 PUT 的对象存储后端可使用 HMAC 票据签发直传地址，并在完成阶段由服务端回源校验魔数、尺寸上限、哈希与防重放。
- **回收站与删除宽限期**：图片删除默认进入可配置的宽限期（默认 `3600` 秒），期内支持单张与批量原子恢复（并发去重冲突与物理删除中状态均有安全保护；已撤销的分享链接保持撤销状态）。
- **生态兼容层（默认关闭）**：内置可选的 Lsky Pro v1 与 SM.MS v2 兼容接口，复用原生上传、统计与宽限期软删管线，便于直接对接既有第三方图床客户端。
- **分层上传与事务一致性**：小文件走纯内存快路径处理，大文件自动溢写临时文件并在结束或异常时自动清理；建图、去重引用计数与相册关联在同一数据库事务内原子提交或回滚。
- **高性能分发网关与可观测性**：
  - 内嵌静态资源启动期预计算摘要与 `.gz` 预压缩产物，零拷贝直接响应；动态首页支持内存缓存与 `304` 协商，资源版本哈希与 SRI 同步刷新避免升级白屏。
  - 公开小对象进入内存热缓存，元数据、待生成变体、鉴权凭据、系统设置与渲染后首页均支持并发冷请求单飞合并（错误不缓存，超限对象流式旁路）；内置全局并发背压过载保护（饱和返回 `503` 并豁免健康探针）与云存储 HTTP 长连接池复用。
  - 支持零 I/O `HEAD`、`Content-Length`、`Accept-Ranges: bytes`、字节范围请求（`206` / `416`）与强 ETag `If-Range` 校验；支持对象存储后端时可对公开非 SVG 对象下发短时预签名 `307` 重定向。
  - 可选开启独立内网监听端口的 Prometheus `/metrics` 导出（默认关闭，公网主路由返回 `404`），暴露请求计数、耗时直方图、在途请求数、限流与过载拒绝、网关缓存命中与后台任务执行等低基数指标。
- **纯 Rust 媒体管线**：魔数格式探测、动图（GIF / APNG / 动画 WebP）原图透传并提取首帧缩略图、读头限额与全局解码并发控制防炸弹图 OOM、按 EXIF 方向扶正后无损剥离元数据、单次解码同时生成 `thumb` 与 `medium` 双 WebP 变体；后台任务支持实时唤醒、执行期租约自动续期及失败/覆盖旧变体的孤儿文件清理。
- **双数据库与限流**：SQLite（读写分离连接池、WAL 模式）与 PostgreSQL，配合性能索引与分片滑动窗口限流器，兼顾并发读性能与低锁竞争。

### 存储后端与安全基线
- **多实例存储（OpenDAL 0.60）**：支持本地磁盘、`S3` 兼容（MinIO / B2 / Kodo 等）、`Cloudflare R2`、`阿里云 OSS`、`腾讯云 COS`，无锁热重载，对象路径不含原始文件名。
- **安全默认值**：默认关闭游客上传、开放注册、SVG 上传与远程 URL 抓取（启用 SVG 后强制附件下载与 `sandbox` CSP）；`Argon2id` 密码哈希、敏感凭据加密存储、令牌摘要落盘、统一鉴权防枚举、双重提交 CSRF、可信反代 IP 解析、RFC 9457 错误格式与 OpenAPI `3.1`。

## 基准性能

以下数据取自 [docs/benchmarks.md](docs/benchmarks.md)（Apple M5 Pro / 18 核 / `rustc 1.100.1`，内嵌 release 前端产物）：

| 指标 | 实测结果 |
| :--- | ---: |
| Stripped 单二进制体积 | `18.19 MiB` |
| `GET /` `304`（`p50` / `req/s`） | `0.063 ms` / `15,159.7` |
| `GET /xlmage-web-*_bg.wasm` gzip（`p50` / `MiB/s`） | `0.177 ms` / `4,135.71` |
| `GET /r/small` 内存热缓存（`p50` / `MiB/s`） | `0.141 ms` / `1,261.34` |
| `HEAD /r/small`（`p50` / `req/s`） | `0.068 ms` / `13,681.1` |
| `GET /r/large` `5.04 MiB` 流式（`p50` / `MiB/s`） | `1.238 ms` / `4,093.87` |
| `1600×1100` WebP 双变体生成（`thumb` + `medium`） | `162.29 ms` |

本地复现基准测试（仅依赖 `bash`、`curl`、Python 3 标准库与 `xlmage` 二进制，退出自动清理）：

```bash
cargo build --release --locked -p xlmage-bin
./scripts/bench.sh --bin ./target/release/xlmage --label local
```

## Workspace 结构

| 路径 | 职责 |
| :--- | :--- |
| `crates/xlmage-shared` | 前后端共享枚举、DTO、策略配置、RFC 9457 错误与校验（零后端依赖） |
| `crates/xlmage-core` | 领域模型、存储/数据库/媒体抽象、加密与认证原语、SSRF 校验与限流 |
| `crates/xlmage-db` | `sqlx 0.9.1` SQLite WAL 与 PostgreSQL 双实现及契约测试 |
| `crates/xlmage-storage` | `opendal 0.60.0` 多实例热重载注册表与对象路径校验 |
| `crates/xlmage-media` | 魔数/SVG 隔离、动图探测、EXIF 扶正与剥离、缩放与 WebP 编码 |
| `crates/xlmage-server` | Axum 0.8 路由、REST API、OpenAPI `3.1`、SSR、分发网关、上传管线、异步 Worker 与资源内嵌 |
| `crates/xlmage-web` | `Leptos 0.8` CSR 前台门户与 `/admin/*` 管理控制台 |
| `crates/xlmage-hasher-wasm` | 独立单线程流式 `blake3` WASM Worker |
| `crates/xlmage-bin` | 单二进制 CLI 入口 |
| `migrations/{sqlite,postgres}/` | 分方言数据库迁移 |

## 从源码构建

### 环境要求
- Rust **`1.100.1`**（由 [rust-toolchain.toml](rust-toolchain.toml) 固定；依赖最低要求 `>= 1.95`）
- `wasm32-unknown-unknown` target、`trunk`（`0.22.2`）、`wasm-bindgen-cli`（`0.2.130`）、`binaryen`（`wasm-opt`）、`python3`、`openssl`

### 构建步骤

```bash
# 1. 构建前端门户与管理台（输出到 crates/xlmage-web/dist/）
cd crates/xlmage-web && trunk build --release && cd ../..

# 2. 构建独立单线程 blake3 WASM Worker 并拷入 dist/hasher/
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
- 公共广场：`/explore` ｜ 本地历史：`/history` ｜ 接口文档：`/api-docs`
- 登录 / 注册：`/login`、`/register` ｜ 管理后台：`/admin/`
- 健康探针：`/healthz`、`/readyz` ｜ OpenAPI：`/api/v1/openapi.json`

## CLI 子命令（`xlmage`）

- `serve [--config <path>]`：启动 HTTP 服务、SSR、分发网关与后台 Worker。
- `init [--config <path>] [--output <path>] [--force]`：生成默认安全 `xlmage.toml`（`0600`）。
- `migrate [--config <path>]`：执行嵌入数据库迁移后退出。
- `upload [--endpoint <url>] [--token <tok>] [--token-env <ENV>] [--config <path>] [--visibility public|private] [--ttl <secs>] [--album <id>] <paths...>`：独立 HTTP 上传客户端（不连库、不起服务）；全部成功后仅向 `stdout` 逐行输出直链 URL，日志与错误均走 `stderr`，便于集成到脚本或外部工具。
- `keygen`：生成 Base64 编码的 32 字节 `master_key`。
- `healthcheck [--url <http://127.0.0.1:8080/readyz>] [--timeout-secs 5]`：内置探针，适用于极简/`scratch` 容器。
- `info`：输出版本号、编译期启用的特性与 MSRV。

### CLI 上传示例

```bash
XLMAGE_TOKEN=<你的API_Token> ./target/release/xlmage upload --endpoint https://img.example.com ./photo.png
```

## 部署模板

[deploy/](deploy/) 目录提供以下参考模板：
- `xlmage.toml.example`、`.env.example`
- `compose.sqlite.yml`、`compose.postgres.yml`
- `nginx.conf.example`、`Caddyfile.example`（包含 `60m` / `60MB` 上传体、流式透传与禁加 `COOP`/`COEP` 提示）
- `Dockerfile.minimal`（三阶段 `musl` + `scratch`，已在 Linux 完成构建与冒烟实测：`10.3 MB` 压缩 / `29.4 MB` 磁盘占用，非 root 运行并内置 `HEALTHCHECK`）

## 测试、CI 与发布

仓库内置 [.github/workflows/ci.yml](.github/workflows/ci.yml) 自动执行前后端 `clippy` 与测试，以及 [.github/workflows/release.yml](.github/workflows/release.yml) 在推送 `v*` 标签或手动触发时构建多架构二进制归档（Linux musl amd64/arm64、macOS arm64，含 `SHA256SUMS`）并推送多架构容器镜像（`linux/amd64,linux/arm64`）至 GHCR。本地运行前请先执行一次 `trunk build --release` 生成前端产物：

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p xlmage-web -p xlmage-hasher-wasm --target wasm32-unknown-unknown -- -D warnings

cargo test --locked
cargo test --locked -p xlmage-web -p xlmage-hasher-wasm
```

## 许可协议

本项目采用 **[MIT + No Capture License (MITNC-1.1)](LICENSE)**（`SPDX-License-Identifier: LicenseRef-MITNC-1.1`，Copyright © 2026 lbyxiaolizi）。

- 非受排除方享有与 MIT 基本一致的使用、复制、修改、合并、发布、分发、再许可与销售权利（须保留版权声明、完整协议文本与 SPDX 标识）。
- **说明**：MITNC-1.1 属于**源码可用协议（Source-Available，非 OSI 认证开源协议）**；第 2 条包含 *No Capture* 排除条款及文本与数据挖掘（TDM）权利保留（含 EU Directive 2019/790 Art. 4(3)）。具体条款请以 [LICENSE](LICENSE) 原文为准。
