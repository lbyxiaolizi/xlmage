# xlmage

基于 **Rust（Axum 0.8 + OpenDAL 0.60 + SQLx 0.9）** 与 **Leptos 0.8（WASM CSR）** 的单二进制自托管图床，默认零依赖（SQLite WAL + 本地磁盘）开箱即用，支持 PostgreSQL 与多实例对象存储，采用 StyleKit「瑞士国际风格」（`swiss-style`）设计语言。

> **当前状态**：MVP `v0.1.0`。开源协议**待定（TBD）**。架构与详细规范见 [docs/design.md](docs/design.md)。

## 核心特性

- **单二进制交付**：`rust-embed` 内嵌前端 WASM 产物与独立单线程 `blake3` 哈希 Worker（`/hasher/worker.js`），不含任何外网字体/CDN 依赖，不开启 `COOP`/`COEP`（避免拦截第三方外链图片）。
- **完整动态前台 + 零 JS SEO 出口**：
  - `/`：交互式上传工作台（拖拽 / 点击 / `Ctrl/⌘+V` 粘贴、多图并发 `≤2`、XHR 进度条、可选 `OffscreenCanvas` 客户端预压缩、`blake3` 秒传预检、过期 TTL 选择、实时公开精选预览）。
  - `/explore`：公共广场（关键词搜索、格式筛选、排序、分页、居中灯箱 `←`/`→`/`Escape`，受后台 `allow_public_gallery` 实时开关控制）。
  - `/history`：游客本地上传历史（`localStorage` 持久化，支持多格式复制与真实 `delete_token` 远端删除）。
  - `/login`、`/register`：前后台一致的登录与自助注册（受 `allow_registration` 实时开关控制，默认关闭，IP 限流 + Argon2id + 绑定默认用户组）。
  - `/api-docs`：公开接口文档、实时 `curl` / Typora CLI 示例、免登录导出占位符版 ShareX `.sxcu` / PicGo / uPic 配置与 RFC 9457 错误码表。
  - **零 `<script>` Askama SSR**：`/i/{short_id}`（OpenGraph / Twitter 卡片）、`/s/{code}`（单图/相册密码分享）、`/oembed`、`/api/v1/images/by-token/{token}`（删除确认页）与 `POST /upload`（无 JS 游客上传降级）。
- **管理控制台（`/admin/*`）**：首启初始化向导、概览仪表盘、批量上传器、图库详情抽屉、相册、分享链接、API Token 与客户端导出中心、多实例存储策略（热重载）、角色组（含游客组 `id=0`）与策略绑定矩阵、用户管理、异步任务队列、审计日志、系统设置与 `Ctrl/⌘+K` 命令面板。
- **双数据库与可扩展预留**：`SQLite`（逐连接 `WAL` + `foreign_keys` + `BEGIN IMMEDIATE`）与 `PostgreSQL`（`FOR UPDATE SKIP LOCKED`），零死字段分目录迁移（15 张 MVP 表）；按路线 A 预留 `[V1]` `mysql` 扩展位。
- **多实例存储（OpenDAL 0.60）**：`Local`、`S3` 兼容（含 MinIO / B2 / 七牛 Kodo 兼容端点）、`Cloudflare R2`、`阿里云 OSS`、`腾讯云 COS`，基于 `ArcSwap` 无锁热重载；支持 `presign` 或代理流式降级，对象 Key 强制不含原始文件名。
- **纯 Rust 媒体管线与安全基线**：
  - `infer` 魔数探测 + SVG 默认禁传（开启后强制 `attachment` + `sandbox` CSP）；
  - GIF / APNG（`acTL`）/ 动画 WebP（`ANIM`/`VP8X`）原图透传、首帧静态缩略图；
  - `image::Limits` 读头限额 + 全局解码信号量防炸弹图 OOM；
  - 先按 EXIF `Orientation` 扶正像素再无损剥离元数据（JPEG/PNG/WebP）；`fast_image_resize` + `zenwebp 0.5`。
  - 默认关闭游客上传 / 开放注册 / 远程 URL 抓取；`Argon2id` 密码、`ChaCha20-Poly1305` + `HKDF-SHA256` 凭据加密、全表不透明令牌 `SHA-256 hex`、统一鉴权防私密图侧信道、CSRF 防护、可信反代 IP 解析、RFC 9457 错误体与 `utoipa 6.0` OpenAPI `3.1`。
  - 静态资源缓存防升级白屏：`snippets/*` 与 `hasher/*` 返回 `no-cache` + `ETag`（`304`），构建脚本自动为 `snippets/` 附加内容哈希查询并重命名改写后的 `xlmage-web-*.js` 与 `boot-*.js`（同步刷新 `sha384` SRI）。

## Workspace 结构

| Crate | 职责 |
| :--- | :--- |
| `crates/xlmage-shared` | 前后端共享枚举、DTO、`RoleGroupConfig`、RFC 9457 错误与校验（零后端依赖） |
| `crates/xlmage-core` | 领域模型、去方言耦合 `Repository`/存储/媒体/审核 Trait、`SecretBox`、Argon2id、SSRF 校验、配置与限流 |
| `crates/xlmage-db` | `sqlx 0.9.1` SQLite WAL + PostgreSQL 双实现与嵌入迁移 |
| `crates/xlmage-storage` | `opendal 0.60.0` 多实例热重载注册表与安全 Key 校验 |
| `crates/xlmage-media` | 魔数/SVG 隔离、动图探测、EXIF 扶正与无损剥离、缩放与 `zenwebp` 编码 |
| `crates/xlmage-server` | Axum 0.8 路由、REST API、OpenAPI `3.1`、Askama SSR、分发网关、持久化 Worker 与 `rust-embed` |
| `crates/xlmage-web` | `Leptos 0.8` CSR 前台门户与 `/admin/*` 管理控制台 |
| `crates/xlmage-hasher-wasm` | 独立单线程流式 `blake3` WASM Worker |
| `crates/xlmage-bin` | 单二进制 CLI 入口（`serve` / `init` / `migrate` / `upload` / `keygen` / `healthcheck` / `info`） |

## 从源码构建

### 环境要求
- Rust **`>= 1.95`**（见 `rust-toolchain.toml` 与根 `Cargo.toml`；`opendal 0.60.0` 与 `sqlx 0.9.1` 要求）
- `wasm32-unknown-unknown` target、`trunk`（`0.22.2`）、`wasm-bindgen-cli`（须与 `Cargo.lock` 精确一致：`0.2.130`）、`binaryen`（`wasm-opt`）、`python3`、`openssl`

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

> 若系统 `PATH` 中 Homebrew `rustc` 排在 `~/.cargo/bin` 之前，请在上述命令前加 `env PATH="$HOME/.cargo/bin:$PATH"` 以确保使用 `rustup` 管理的 `stable` 工具链。

## 快速启动

```bash
# 1. 生成默认安全配置（含随机 256-bit master_key，Unix 权限 0600）
./target/release/xlmage init --output ./xlmage.toml

# 按需修改 ./xlmage.toml 中的 public_base_url（纯本地 HTTP 调试时将 secure_cookies 改为 false）

# 2. 启动服务（首次无管理员时，日志会打印一次性 setup_token）
./target/release/xlmage serve --config ./xlmage.toml
```

访问日志提示的 `/admin/setup?token=<setup_token>` 完成管理员账号与初始存储策略初始化。完成后：
- 前台主页与上传工作台：`/`
- 公共广场：`/explore` ｜ 本地历史：`/history` ｜ 接口与导出：`/api-docs`
- 登录 / 注册：`/login`、`/register` ｜ 管理后台：`/admin/`
- 探针：`/healthz`、`/readyz` ｜ OpenAPI：`/api/v1/openapi.json`

## CLI 子命令（`xlmage`）

- `serve [--config <path>]`：启动 HTTP 服务、SSR、网关与后台 Worker。
- `init [--config <path>] [--output <path>] [--force]`：生成默认安全 `xlmage.toml`（`0600`）。
- `migrate [--config <path>]`：执行数据库嵌入迁移后退出。
- `upload [--endpoint <url>] [--token <tok>] [--token-env <ENV>] [--config <path>] [--visibility public|private] [--ttl <secs>] [--album <id>] <paths...>`：独立 HTTP 客户端（不连库、不起服务），**严格兼容 Typora 自定义命令契约**——仅在全部成功后向 `stdout` 逐行输出直链 URL，日志与错误均走 `stderr`。
- `keygen`：生成 Base64 编码的 32 字节 `master_key`。
- `healthcheck [--url <http://127.0.0.1:8080/readyz>] [--timeout-secs 5]`：供极简/`scratch` 容器使用的内置探针。
- `info`：输出版本号、编译期启用的数据库/存储特性与 MSRV。

### Typora 自定义命令示例

```bash
XLMAGE_TOKEN=<你的API_Token> /path/to/xlmage upload --endpoint https://img.example.com
```

## 部署模板

[deploy/](deploy/) 目录提供参考模板：
- `xlmage.toml.example`、`.env.example`
- `compose.sqlite.yml`、`compose.postgres.yml`（均已通过 `docker compose config` 校验）
- `nginx.conf.example`、`Caddyfile.example`（包含 `60m`/`60MB` 上传体、流式透传、屏蔽公网 `/metrics` 与禁加 `COOP`/`COEP` 提示）
- `Dockerfile.minimal`（三阶段 `musl` + `scratch` 模板；**尚未在 Linux 环境实际执行 `docker build`，首次构建需实测 `aws-lc-sys`/`ring` 静态链接与最终镜像体积**）

## 测试

```bash
# 后端全量测试（含 SQLite 契约、临时 postgres:17-alpine 容器测试与安全回归）
cargo test --locked

# WASM Worker 与前端纯逻辑单元测试
cargo test --locked -p xlmage-hasher-wasm
cargo test --locked -p xlmage-web
```

## 开源协议

待定（TBD）。
