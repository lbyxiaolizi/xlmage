# xlmage 系统设计文档（Architecture & Technical Design）

> **文档状态**：立项架构设计文档（历史基线；当前实现的使用、配置、部署、API、安全与开发文档请以 [文档中心](README.md) 为准）  
> **基准日期**：2026-12-19  
> **适用范围**：`xlmage` 服务端、嵌入式 Web 界面、同二进制 CLI 及双数据库 Schema  
> **许可协议**：**MIT + No Capture License（MITNC-1.1）**（`LicenseRef-MITNC-1.1`，源码可用协议，详见 [LICENSE](../LICENSE)）

---

## 1. 文档元信息与定位边界

### 1.1 已拍板技术决策

| 决策项 | 已确认方案 | 核心约束与备注 |
| :--- | :--- | :--- |
| **前端架构** | **`Leptos 0.8`（路线 ②：混合纯 Rust）** | `askama 0.16.1` 服务端直出公网看图页/分享页/错误页（零 JS/WASM 首屏 + 动态 OG meta）；仅 `/admin` 管理后台与批量上传器采用 **`Leptos 0.8` CSR**（经 `rust-embed 8.14.0` 打入单二进制） |
| **桌面客户端** | **无自研桌面客户端（排除 Tauri）** | 专注服务端 API、后台一键导出配置文件与同二进制 CLI，零插件对接 ShareX / PicGo / PicList / uPic / Typora |
| **数据库** | **`[MVP]` `SQLite + PostgreSQL`（`sqlx 0.9.1`）；`[V1]` 预留 `mysql` feature** | 优先 **`sqlx 0.9.1`**（`transact-rs`，**MSRV `1.94+`**，`SqlSafeStr`）；采用分目录迁移 + `Repository` Trait 实现，禁用 `AnyPool`，**不引入 `sea-orm`**；MySQL 8.0+ / MariaDB 按路线 A 仅做方言死锁规避与可插拔预留（不阻塞 MVP）；附 `sqlx 0.8.x` 旧工具链退路 |
| **许可协议** | **`MITNC-1.1`**（`LicenseRef-MITNC-1.1`） | 源码可用协议（非 OSI 开源），详见仓库根目录 [LICENSE](../LICENSE) |

### 1.2 项目目标与非目标

**目标（Goals）：**
1. **单二进制零依赖默认交付**：`musl` 静态编译 + `mimalloc` + `SQLite`（WAL）+ `moka` 内存缓存 + `rust-embed` 内嵌静态资产，一条命令或轻量容器即刻运行。
2. **多实例多云存储路由**：非单例运行时存储注册表，依托 `opendal 0.60.0` 覆盖本地与国内外主流对象存储/协议，并与 `RoleGroup`（含游客组 `id = 0`）解耦绑定。
3. **安全默认内建**：从源头根除 2026 年主流竞品暴露的路径穿越、URL 抓取 SSRF（含 IPv6 Teredo `2001::/32`）、私密图 oEmbed 泄露、硬编码密钥、弱密码哈希与 SVG 存储型 XSS。
4. **公网秒开与全客户端零插件生态**：公网看图页零 JS/WASM 直出并正确渲染社交卡片（OG / oEmbed），同时原生支持 ShareX `.sxcu`、PicGo、PicList、uPic 与 Typora CLI 契约。
5. **零死开关**：UI 与 Schema 中出现的每个字段与开关在对应阶段必须真实生效，严格按 `[MVP]` / `[V1]` / `[V2]` 增量迁移。

**明确非目标（Non-Goals）：**
- **不做**自研桌面端（Tauri/Electron/Wails）或移动端原生 App。
- **不做**重型社区社交功能（关注、点赞、原生评论系统、Disqus 嵌入、广告位、在线支付/工单 SaaS）。
- **不强依赖** MySQL / MariaDB（`[MVP]` 仅实现 SQLite + PostgreSQL，`[V1]` 按需可选启用 `mysql` feature）。
- **不强依赖**外部 Redis、外部消息队列或系统 `crontab`（单机默认进程内完成缓存、定时 TTL 清理与持久化任务队列）。
- **不启用** `COOP` / `COEP` 响应头（禁止为多线程 `SharedArrayBuffer` 牺牲第三方 CDN/OSS 图片外链加载）。

### 1.3 已核验核心依赖基线表

> 版本基线对齐前期核验报告；具体 patch 号与依赖锁以 M0 PoC 的 `Cargo.lock` 实测为准。

| 领域 | Crate / 工具 | 核验版本基线 | 用途与关键约束 |
| :--- | :--- | :--- | :--- |
| Web 框架 | `axum` / `tower-http` | `0.8.x`（`v0.8.9`, MSRV `1.80`）/ `0.7.1` | 路由、Middleware、流式 Multipart（须显式覆盖默认 2MB 上限） |
| 存储抽象 | `opendal` | `0.60.0` | `default-features = false` 按需启用；七牛 Kodo 走 `services-s3`（Issue #2640 未合入） |
| 数据库 | `sqlx` | `0.9.1`（MSRV `1.94+`, `SqlSafeStr`） | 分目录迁移 + 多实现（`[MVP]` SQLite + PG；`[V1]` 可选 `mysql` 须开 `tls-rustls-*` 并关注 `RUSTSEC-2023-0071`）；若 `< 1.94` 则回退 `0.8.x`（如 `0.8.6`） |
| 图像处理 | `image` / `fast_image_resize` / `zenwebp` / `kamadak-exif` | `0.25.10` / `6.2.0` / `0.5.0` / `0.6.2` | 纯 Rust 默认管线；`image-webp 0.2.5` 仅支持无损编码，有损/动画 WebP 选 `zenwebp`（待 PoC 压测） |
| 高级图像（可选） | `ravif` / `rs-vips`（`vips`） | `0.13.0` / `8.18.1`（`0.2.0`） | `[V1]` 异步 AVIF；`[V2]` `full` 变体 `glibc + libvips`（避开 Alpine musl） |
| 哈希与感知哈希 | `blake3` / `image_hasher` | `1.8.x` / `4.0.0` | 客户端+服务端精确去重（辅以 SHA-256 兼容字段）；`[V1]` 感知哈希相似图 |
| 缓存与队列 | `moka` / `foyer` / `apalis` | `0.12.15` / `0.22.6` / `1.3.0` | MVP：`moka` + DB `jobs` 表；`[V1]` 评估 `foyer` 混合缩略图缓存与 `apalis` |
| API 文档与嵌入 | `utoipa` / `rust-embed` | `6.0.0`（`utoipa-gen 6.0.1`）/ `8.14.0` | OpenAPI 3.x `/api/v1/openapi.json`；基于 `rust-embed` 自写薄 handler 精确控制 `immutable` / `no-cache`（替代较旧的 `axum-embed 0.1.0`） |
| 魔数探测 | `infer`（辅以自定义 APNG/WebP chunk 扫描） | 按 PoC 锁定最新稳定版 | 基于 Magic Bytes 判定 MIME，不信任上传请求 `Content-Type` |
| 服务端 HTML 模板 | `askama`（备选 `maud`） | `0.16.1`（`0.27.0`） | 主选 `askama`（默认 HTML 转义、模板清晰），直出看图页/分享页/OG meta |
| 前端管理台 | `leptos` / `leptos_meta` / `leptos_i18n` / `thaw` | `0.8.x` / `0.8.x` / `0.6.4` / `0.5.0-beta`*(面向 0.8)* | 仅用于 `/admin` CSR（`--cfg=erase_components`）；`thaw` beta 稳定性列为 PoC 检查项 |
| 本地审核（可选） | `ort` | `2.0.0-rc.15` | `[V2]` `load-dynamic` sidecar 镜像，外置 `libonnxruntime`（~15–30 MB）与模型 |

---

## 2. 总体架构与请求流

### 2.1 分层架构图

```mermaid
flowchart TB
    subgraph Clients["客户端与调用方"]
        WebUser["浏览器（公网访客 / 管理员）"]
        Crawler["社交爬虫 / 搜索引擎（OG / oEmbed）"]
        Tools["ShareX / PicGo / PicList / uPic"]
        CLI["xlmage upload CLI（Typora stdout）"]
    end

    subgraph Edge["边缘 / 反向代理层"]
        Proxy["Nginx / Caddy / Cloudflare\n（TLS 终止 + 可信代理头）"]
    end

    subgraph Server["xlmage 单二进制进程（Tokio + mimalloc）"]
        direction TB
        Router["Axum 0.8.9 路由与 Tower-HTTP 0.7.1 层\n（请求 ID / 体积限额 / 禁 COOP-COEP / public_base_url）"]
        Auth["鉴权与限流层\n（Session+CSRF / Bearer / X-API-Key / 游客组 id=0）"]

        subgraph Handlers["入口处理器"]
            SSR["公网直出（Askama 0.16.1）\n/i/:short_id  /s/:code  /oembed"]
            Gateway["分发与鉴权网关\n/r/:short_id[/:variant]"]
            API["REST API（utoipa 6.0）\n/api/v1/*  /api/v1/admin/*"]
            Compat["可选兼容路由（特征门控）\n/compat/smms/*  /compat/lsky/*  /dav/*"]
            SPA["rust-embed 静态托管\n/admin/*（Leptos 0.8 CSR）"]
        end

        subgraph Core["xlmage-core 业务管道"]
            UploadPipe["上传/魔数/动图/哈希/去重"]
            MediaPipe["xlmage-media\n（image Limits + 信号量 + fast_image_resize + zenwebp）"]
            ShareSvc["相册 / 分享 / 短 ID / 删除引用计数"]
            ModSvc["[V1] 审核插件 Trait + 隔离队列"]
            UrlFetch["[V1] URL 转存（SSRF 纵深校验）"]
        end

        subgraph Workers["进程内后台任务"]
            JobWorker["DB jobs Worker（租约回收 + 指数退避）"]
            TTLSched["tokio 定时清理（TTL 过期 / 会话 / 临时文件）"]
        end
    end

    subgraph Infra["存储与数据基础设施"]
        DB["sqlx 0.9.1 Repository\nSQLite（WAL 默认） / PostgreSQL"]
        Cache["moka 0.12.15 进程内缓存\n（会话 / Token / 策略 / 热点元数据）"]
        Storage["opendal 0.60.0 多实例注册表\nLocal / S3兼容(含Kodo) / R2 / OSS / COS\n[V1] OBS / USS / WebDAV / FTP / SFTP"]
    end

    WebUser --> Proxy
    Crawler --> Proxy
    Tools --> Proxy
    CLI --> Proxy
    Proxy --> Router
    Router --> Auth
    Auth --> SSR & Gateway & API & Compat
    Router --> SPA
    SSR & Gateway --> ShareSvc & Cache & DB & Storage
    API & Compat --> UploadPipe & ShareSvc & UrlFetch & ModSvc
    UploadPipe --> MediaPipe & DB & Storage & JobWorker
    JobWorker --> MediaPipe & ModSvc & Storage & DB
    TTLSched --> DB & Storage
```

### 2.2 关键架构不变量

1. **公网链接唯一来源**：所有对外直链、缩略图 URL、`og:image`、oEmbed 响应、`.sxcu` 导出与 CLI 输出统一由显式配置的 **`public_base_url`** 拼接生成；绝不盲信未验证的 `Host` 或 `X-Forwarded-Proto` 请求头。
2. **反代可信边界**：仅当对端 TCP IP 命中 `server.trusted_proxies` CIDR 白名单时，才解析 `X-Forwarded-For` / `Forwarded` 获取客户端真实 IP（用于限流、IP 封禁与审计日志）。
3. **响应头禁区**：全局响应中间件**严禁**下发 `Cross-Origin-Opener-Policy: same-origin` 与 `Cross-Origin-Embedder-Policy: require-corp`，保障管理台预览第三方 CDN/OSS/自定义域名外链图片时不裂图。
4. **单二进制内嵌策略**：`xlmage-web`（Leptos 0.8 CSR）构建产物（`.wasm`、`.js`、`.css`、字体）经 `rust-embed` 打入 `xlmage-server` 的 `.rodata`，默认无需部署 Nginx 静态目录即可启动完整 `/admin`；仅对公网大流量图床建议前置 CDN/反代。
5. **非单例多实例存储**：存储后端实例由 `ArcSwap<HashMap<i64, OperatorEntry>>` 运行时注册表按 `storage_strategies.id` 托管，支持同一厂商添加任意多个 Bucket/区域并热重载。

---

## 3. Cargo Workspace 目录结构与 Crate 划分

### 3.1 目录规划

```text
xlmage/
├── Cargo.toml                         # Workspace 根配置（rust-version = "1.94", profile.release 等）
├── docs/
│   └── design.md                      # 本设计文档
├── migrations/
│   ├── sqlite/                        # SQLite 专属 SQLx 迁移（0001_mvp_init.sql, ...）
│   ├── postgres/                      # PostgreSQL 专属 SQLx 迁移（0001_mvp_init.sql, ...）
│   └── mysql/                         # [V1 可选预留] MySQL 8.0+ / MariaDB 迁移目录（MVP 不建文件）
├── templates/                         # Askama 0.16.1 服务端直出 HTML 模板
│   ├── viewer.html                    # /i/:short_id 看图页（零 JS + 动态 OG）
│   ├── share_album.html               # /s/:code 相册/单图分享页（含密码表单）
│   ├── share_password.html            # 密码校验页
│   └── error.html                     # 404/403/410 统一错误页
├── crates/
│   ├── xlmage-shared/                 # 前后端共享 DTO、错误码、配置 Schema、权限位、短 ID 校验（WASM 安全，零 DB/Tokio 依赖）
│   ├── xlmage-core/                   # 领域模型、业务用例、Repository/Storage/Moderation Trait、上传/去重/状态机/SSRF 规则
│   ├── xlmage-db/                     # sqlx 0.9.1 实现（src/sqlite/、src/postgres/；[V1 可选预留] src/mysql/）与分目录迁移、种子初始化
│   ├── xlmage-storage/                # opendal 0.60.0 多实例注册表、capability() 探测、presign/代理流适配、Key 生成
│   ├── xlmage-media/                  # 魔数检测、动图探测、image::Limits + 信号量、缩放/WebP/EXIF、[V1] ravif/pHash、[V2] vips
│   ├── xlmage-server/                 # Axum 0.8 路由、Middleware、Askama SSR、API/兼容层/WebDAV、DB Worker、moka、rust-embed
│   ├── xlmage-web/                    # Leptos 0.8 CSR（/admin 与上传器）、Thaw、leptos_i18n、Trunk.toml、XHR/OffscreenCanvas
│   ├── xlmage-hasher-wasm/            # 独立轻量单线程 blake3 WASM Worker crate（严禁编入 /admin 主包）
│   └── xlmage-bin/                    # 单二进制入口：clap 子命令（serve / init / migrate / upload / import / keygen）
├── deploy/                            # Dockerfile.minimal / Dockerfile.full / compose 模板 / Nginx & Caddy 示例
└── tests/                             # 跨 Crate 集成测试、双库一致性测试、安全回归集（SSRF/越权/路径穿越/畸形图）
```

### 3.2 依赖方向（严格无环）

```mermaid
flowchart LR
    bin["xlmage-bin"] --> server["xlmage-server"]
    bin --> db["xlmage-db"]
    bin --> storage["xlmage-storage"]
    bin --> core["xlmage-core"]
    server --> core & db & storage & media["xlmage-media"] & shared["xlmage-shared"]
    server -. "rust-embed 静态产物" .-> web["xlmage-web (wasm32)"]
    db --> core & shared
    storage --> core & shared
    media --> core & shared
    core --> shared
    web --> shared
```

> **边界规则**：
> - `xlmage-shared` 必须同时编译通过 `native` 与 `wasm32-unknown-unknown` 目标，严禁引入 `sqlx`、`tokio`、`opendal` 或 `image`。
> - `xlmage-core` 仅依赖 trait，不直接依赖 `sqlx` 或具体云存储 SDK，保障单元测试可通过 Mock 快速执行。
> - `xlmage-bin` 的 `upload` 子命令直接复用 `reqwest` + `xlmage-shared` 契约，**不链接 Server/DB/Media 运行时依赖或通过条件编译隔离**（也可在同一二进制中按子命令惰性初始化配置，绝不在 `upload` 时打开 SQLite 或启动 HTTP 监听）。

### 3.3 Cargo Feature 开关规划

| Feature（根 / crate） | 默认 | 启用阶段 | 说明 |
| :--- | :---: | :---: | :--- |
| `sqlite` | ✅ | `[MVP]` | 编译 `sqlx` SQLite 驱动与 `migrations/sqlite/` |
| `postgres` | ✅ | `[MVP]` | 编译 `sqlx` PostgreSQL 驱动与 `migrations/postgres/`（发行 `minimal` 也可按需单开 `sqlite` 进一步瘦身） |
| `mysql` | ❌ | `[V1]` | 可选预留 MySQL 8.0+ / MariaDB 扩展位（`src/mysql/` + `migrations/mysql/`）；开启 `sqlx-mysql` 时必须配合 `tls-rustls-*`（避免 OpenSSL 破坏 `musl` 静态构建），并关注 `caching_sha2_password` 引入的 `rsa` 依赖告警 **[`RUSTSEC-2023-0071`](https://rustsec.org/advisories/RUSTSEC-2023-0071.html)** |
| `storage-s3` / `storage-r2` / `storage-oss` / `storage-cos` | ✅ | `[MVP]` | 映射 `opendal` 对应 `services-*`（`default-features = false`）；`services-fs` 始终启用 |
| `storage-obs` / `storage-uss` / `storage-webdav` / `storage-ftp` / `storage-sftp` | ❌ | `[V1]` | 按需开启；`services-sftp` 在 `musl` 交叉编译下体积影响需在 PoC 实测 |
| `compat-smms` | ❌ | `[V1]` | 编译 `/compat/smms/api/v2/*` 兼容适配器（启用后还须运行时配置显式打开） |
| `compat-lsky` | ❌ | `[V1]` | 编译 `/compat/lsky/api/v1/*` 与 `/compat/lsky-pro/api/v2/*` 兼容适配器 |
| `webdav-server` | ❌ | `[V1]` | 编译轻量 WebDAV 端点（`/dav/*`），对接 PicList 浏览/批量删 |
| `metrics` | ❌ | `[V1]` | 启用 Prometheus `/metrics` 导出 |
| `avif` | ❌ | `[V1]` | 引入 `ravif 0.13.0` 供异步转码任务使用 |
| `vips` | ❌ | `[V2]` | 切换 `libvips` 管线（`full` 镜像专属，**禁止与 `musl` 静态目标组合**） |
| `ort-nsfw` | ❌ | `[V2]` | 引入 `ort 2.0.0-rc.15`（`load-dynamic`），专供 `nsfw-sidecar` 进程 |

### 3.4 `musl` 与 Release 构建优化

- 目标：`x86_64-unknown-linux-musl` 与 `aarch64-unknown-linux-musl`（`minimal` 镜像）。
- 全局分配器：在 `xlmage-bin` 的 `#[cfg(target_env = "musl")]` 下替换 `#[global_allocator]` 为 `mimalloc`，规避 `musl` 默认 malloc 在多线程图像缓冲分配/释放下的碎片膨胀与性能劣化。
- Release Profile（初始基线，最终以 PoC 对比体积与编译速度微调）：
  - `opt-level = "z"`（或后端吞吐敏感 crate `xlmage-media` 局部覆写 `opt-level = 3`）
  - `lto = "thin"`（对比 `lto = true` 在体积与 CI 耗时间的权衡）
  - `codegen-units = 1`、`strip = "symbols"`、`panic = "abort"`（注：`server` 须评估 `catch_unwind` 中间件需求，若启用 Tower panic 捕获则改用 `panic = "unwind"`）。
- 编译加速：Workspace 拆 crate + `sccache` + `lld`/`mold` 链接器；`xlmage-web` 开发期加 `--cfg=erase_components`。

---

## 4. 核心领域模型与双数据库 Schema 设计（SQLite + PostgreSQL）

### 4.1 关键建模决策

1. **内部主键 vs 公开短 ID**：内部表使用 `BIGINT`（SQLite 为 `INTEGER PRIMARY KEY`，PG 为 `BIGINT GENERATED BY DEFAULT AS IDENTITY`）保证紧凑 B-tree 索引与高效关联；所有对外暴露的图片/相册/分享链接使用 **CSPRNG 生成的 12 位 Base62 `short_id` / `code`**（约 71 bit 熵，防 `+1` 枚举抓取）。`role_groups` 明确保留 **`id = 0` 为游客组（`is_guest = true`）**，全局唯一且不可删除。
2. **逻辑图片（`images`）与物理对象（`storage_objects`）分离**：
   - 支持**同用户 + 同存储策略**内 `blake3` 秒传去重：同一字节内容对应一条 `storage_objects` 记录与多条独立 `images` 记录（各自拥有独立的 `short_id`、`visibility`、`expires_at`、`delete_token_hash`、相册归属）。
   - **严防跨租户侧信道**：默认 `dedup_scope = per_user`。部分唯一索引 `(owner_id, strategy_id, blake3) WHERE owner_id IS NOT NULL AND state = 'active'` **排除 `owner_id IS NULL`（游客上传互不去重）**；不同用户上传同一张图片绝不共享物理对象，避免通过上传耗时/命中特征探测他人是否持有某敏感图。
   - **引用计数安全删除**：`images` 删除仅递减对应 `storage_objects.ref_count`；**仅当 `ref_count` 原子降至 `0`** 时才将物理对象与 `image_variants` 入队物理删除。
3. **无死字段原则**：以下 `[MVP]` DDL 仅包含 MVP 真正读取和执行的列；`[V1]` 与 `[V2]` 所需表/列单独列在第 4.4 节增量迁移中，绝不在 MVP 迁移中提前堆砌空置字段。
4. **时间与时区**：统一存储 **UTC 毫秒级 Unix 时间戳**（或 PG `TIMESTAMPTZ` vs SQLite `TEXT` RFC3339？——选型比较后，**统一采用 `BIGINT` / `INTEGER` UTC Unix 秒或毫秒**最不易踩 SQLite/PG 跨库格式排序与解码坑；此处统一采用 **UTC Unix 毫秒 `BIGINT`（`*_at`）**，API 层统一序列化为 ISO 8601 UTC 字符串，避免 SQLite `TEXT` 字典序受时区/小数位精度差异污染）。

### 4.2 SQLite vs PostgreSQL 类型映射表

| 语义类型 | SQLite 类型 | PostgreSQL 类型 | Rust（`xlmage-core` / `sqlx 0.9.1`） |
| :--- | :--- | :--- | :--- |
| 自增主键（含允许显式插入 `0`） | `INTEGER PRIMARY KEY` | `BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY` | `i64` |
| UTC 时间戳（毫秒） | `INTEGER NOT NULL` | `BIGINT NOT NULL` | `i64`（域层封装为 `TimestampMs`） |
| 布尔值 | `INTEGER NOT NULL`（`CHECK (col IN (0,1))`） | `BOOLEAN NOT NULL` | `bool` |
| 大整数字节数 / 计数 | `INTEGER NOT NULL` | `BIGINT NOT NULL` | `i64` |
| 短/长文本 | `TEXT` | `TEXT` | `String` |
| 结构化 JSON 配置 | `TEXT NOT NULL`（`CHECK (json_valid(col))`） | `JSONB NOT NULL` | `sqlx::types::Json<T>`（SQLite 在 Repo 层显式 serde 校验） |
| 二进制密文 / 哈希 | `BLOB` | `BYTEA` | `Vec<u8>`（或固定十六进制 `TEXT`；哈希选小写 hex `TEXT` 便于索引检索与排查，密文选 `BLOB`/`BYTEA`） |
| 部分唯一索引 | `CREATE UNIQUE INDEX ... WHERE ...` | `CREATE UNIQUE INDEX ... WHERE ...` | SQLite ≥ 3.8.0 与 PG 均原生支持 |

### 4.3 `[MVP]` 完整 DDL

> 以下两套脚本分别为 `migrations/sqlite/0001_mvp_init.sql` 与 `migrations/postgres/0001_mvp_init.sql` 的完整基准，所有表均为 **`[MVP]`**。

#### (A) SQLite（`migrations/sqlite/0001_mvp_init.sql`）

> 连接初始化 PRAGMA（每次建立连接池时在 `after_connect` 中强制执行）：`PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;`。

```sql
-- [MVP] 1. 角色组（id = 0 保留为游客组，全局唯一）
CREATE TABLE role_groups (
    id                 INTEGER PRIMARY KEY,
    slug               TEXT NOT NULL UNIQUE,
    name               TEXT NOT NULL,
    is_guest           INTEGER NOT NULL DEFAULT 0 CHECK (is_guest IN (0, 1)),
    is_default_user    INTEGER NOT NULL DEFAULT 0 CHECK (is_default_user IN (0, 1)),
    can_upload         INTEGER NOT NULL DEFAULT 0 CHECK (can_upload IN (0, 1)),
    max_file_bytes     INTEGER NOT NULL DEFAULT 10485760,          -- 10 MiB
    allowed_mimes_json TEXT NOT NULL CHECK (json_valid(allowed_mimes_json)),
    max_concurrency    INTEGER NOT NULL DEFAULT 3,
    rate_per_minute    INTEGER NOT NULL DEFAULT 10,
    rate_per_hour      INTEGER NOT NULL DEFAULT 60,
    rate_per_day       INTEGER NOT NULL DEFAULT 200,
    strip_exif         INTEGER NOT NULL DEFAULT 1 CHECK (strip_exif IN (0, 1)),
    save_format        TEXT NOT NULL DEFAULT 'original' CHECK (save_format IN ('original', 'webp')),
    save_quality       INTEGER NOT NULL DEFAULT 82 CHECK (save_quality BETWEEN 1 AND 100),
    created_at         INTEGER NOT NULL,
    updated_at         INTEGER NOT NULL
);

CREATE UNIQUE INDEX uq_role_groups_guest ON role_groups (is_guest) WHERE is_guest = 1;
CREATE UNIQUE INDEX uq_role_groups_default_user ON role_groups (is_default_user) WHERE is_default_user = 1;

-- [MVP] 2. 用户表
CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    username      TEXT NOT NULL UNIQUE,
    email         TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,                                    -- Argon2id PHC 字符串
    role          TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('user', 'admin')),
    group_id      INTEGER NOT NULL REFERENCES role_groups (id) ON DELETE RESTRICT,
    status        TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'disabled')),
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE INDEX idx_users_group_id ON users (group_id);

-- [MVP] 3. 管理台 Web 会话（不透明随机令牌哈希，立即吊销，无 JWT 密钥泄漏风险）
CREATE TABLE sessions (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    token_hash  TEXT NOT NULL UNIQUE,                               -- SHA-256 hex
    csrf_token  TEXT NOT NULL,
    expires_at  INTEGER NOT NULL,
    created_at  INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL
);
CREATE INDEX idx_sessions_user_id ON sessions (user_id);
CREATE INDEX idx_sessions_expires_at ON sessions (expires_at);

-- [MVP] 4. API Token（仅保存哈希与展示前缀）
CREATE TABLE api_tokens (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    token_prefix TEXT NOT NULL,                                     -- 例如 "xlm_a1b2c3"
    token_hash   TEXT NOT NULL UNIQUE,                              -- SHA-256 hex（256-bit CSPRNG 令牌，与 sessions/delete_token 统一算法）
    scopes_json  TEXT NOT NULL CHECK (json_valid(scopes_json)),     -- ["upload","read","delete","admin"]
    last_used_at INTEGER,
    expires_at   INTEGER,
    revoked_at   INTEGER,
    created_at   INTEGER NOT NULL
);
CREATE INDEX idx_api_tokens_user_id ON api_tokens (user_id);

-- [MVP] 5. 存储策略（非单例，允许同驱动多实例；敏感凭据 AEAD 密文落库）
CREATE TABLE storage_strategies (
    id               INTEGER PRIMARY KEY,
    name             TEXT NOT NULL UNIQUE,
    driver           TEXT NOT NULL CHECK (driver IN ('local', 's3', 'r2', 'oss', 'cos')),
    config_enc       BLOB NOT NULL,                                 -- ChaCha20-Poly1305: 12B nonce + ciphertext + tag
    key_version      INTEGER NOT NULL DEFAULT 1,
    public_url_base  TEXT,                                          -- 可选 CDN/桶公开域；NULL 时走 /r/:short_id 网关
    url_query_suffix TEXT,                                          -- 可选自定义 URL 参数后缀（如云样式）
    key_template     TEXT NOT NULL DEFAULT '{year}/{month}/{day}/{uuid}.{ext}',
    is_enabled       INTEGER NOT NULL DEFAULT 1 CHECK (is_enabled IN (0, 1)),
    is_default       INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);
CREATE UNIQUE INDEX uq_storage_strategies_default ON storage_strategies (is_default) WHERE is_default = 1;

-- [MVP] 6. 角色组 × 存储策略多对多绑定
CREATE TABLE group_strategies (
    group_id    INTEGER NOT NULL REFERENCES role_groups (id) ON DELETE CASCADE,
    strategy_id INTEGER NOT NULL REFERENCES storage_strategies (id) ON DELETE RESTRICT,
    priority    INTEGER NOT NULL DEFAULT 0,                         -- 越小越优先
    PRIMARY KEY (group_id, strategy_id)
);

-- [MVP] 7. 物理存储对象（支撑租户内安全去重与引用计数物理删除）
CREATE TABLE storage_objects (
    id          INTEGER PRIMARY KEY,
    owner_id    INTEGER REFERENCES users (id) ON DELETE SET NULL,   -- NULL 表示游客，参与隔离不跨请求去重
    strategy_id INTEGER NOT NULL REFERENCES storage_strategies (id) ON DELETE RESTRICT,
    object_key  TEXT NOT NULL,
    blake3      TEXT NOT NULL,                                      -- 64 位小写 hex
    sha256      TEXT NOT NULL,                                      -- 64 位小写 hex
    size_bytes  INTEGER NOT NULL,
    mime        TEXT NOT NULL,
    width       INTEGER,
    height      INTEGER,
    is_animated INTEGER NOT NULL DEFAULT 0 CHECK (is_animated IN (0, 1)),
    ref_count   INTEGER NOT NULL DEFAULT 1 CHECK (ref_count >= 0),
    state       TEXT NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'deleting', 'deleted')),
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    UNIQUE (strategy_id, object_key)
);
-- 严格租户内去重：排除游客(owner_id IS NULL)与删除中/已删除对象，杜绝跨租户存在性侧信道
CREATE UNIQUE INDEX uq_storage_objects_dedup
    ON storage_objects (owner_id, strategy_id, blake3)
    WHERE owner_id IS NOT NULL AND state = 'active';
CREATE INDEX idx_storage_objects_cleanup ON storage_objects (state, ref_count) WHERE ref_count = 0;

-- [MVP] 8. 派生变体（thumb / medium 等，随物理对象共享并级联删除）
CREATE TABLE image_variants (
    id          INTEGER PRIMARY KEY,
    object_id   INTEGER NOT NULL REFERENCES storage_objects (id) ON DELETE CASCADE,
    variant_key TEXT NOT NULL CHECK (variant_key IN ('thumb', 'medium')),
    object_key  TEXT NOT NULL,
    mime        TEXT NOT NULL,
    width       INTEGER NOT NULL,
    height      INTEGER NOT NULL,
    size_bytes  INTEGER NOT NULL,
    created_at  INTEGER NOT NULL,
    UNIQUE (object_id, variant_key)
);

-- [MVP] 9. 相册
CREATE TABLE albums (
    id          INTEGER PRIMARY KEY,
    short_id    TEXT NOT NULL UNIQUE,                               -- CSPRNG Base62
    owner_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    description TEXT,
    visibility  TEXT NOT NULL DEFAULT 'private' CHECK (visibility IN ('public', 'private')),
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
CREATE INDEX idx_albums_owner_id ON albums (owner_id, created_at DESC);

-- [MVP] 10. 逻辑图片记录
-- 提示：SQLite 对已有表修改 CHECK 约束需重建整表，因此此处为 images.state 预留 pending_upload/quarantined，避免 V1 迁移成本；
-- 若 V1 扩展 driver/variant_key/job_type，须编写 SQLite 12 步重建表迁移（或改用应用层强类型枚举 + 非空 TEXT 约束）。
CREATE TABLE images (
    id                INTEGER PRIMARY KEY,
    short_id          TEXT NOT NULL UNIQUE,                         -- 对外唯一短 ID（防枚举）
    object_id         INTEGER NOT NULL REFERENCES storage_objects (id) ON DELETE RESTRICT,
    owner_id          INTEGER REFERENCES users (id) ON DELETE SET NULL,
    original_filename TEXT NOT NULL,                                -- 仅元数据展示，严禁拼路径
    visibility        TEXT NOT NULL DEFAULT 'public' CHECK (visibility IN ('public', 'private')),
    state             TEXT NOT NULL DEFAULT 'active'
                      CHECK (state IN ('pending_upload', 'active', 'quarantined', 'deleting', 'deleted', 'expired')),
    delete_token_hash TEXT UNIQUE,                                  -- 匿名/API delete_hash 的 SHA-256 hex（与 sessions/api_tokens 统一）
    expires_at        INTEGER,                                      -- NULL 表示永久；到期由 TTL 清理器置 expired
    deleted_at        INTEGER,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL
);
CREATE INDEX idx_images_owner_created ON images (owner_id, created_at DESC);
CREATE INDEX idx_images_object_id ON images (object_id);
CREATE INDEX idx_images_state_expires ON images (state, expires_at) WHERE expires_at IS NOT NULL;

-- [MVP] 11. 相册-图片多对多关联
CREATE TABLE album_images (
    album_id   INTEGER NOT NULL REFERENCES albums (id) ON DELETE CASCADE,
    image_id   INTEGER NOT NULL REFERENCES images (id) ON DELETE CASCADE,
    sort_order INTEGER NOT NULL DEFAULT 0,
    added_at   INTEGER NOT NULL,
    PRIMARY KEY (album_id, image_id)
);
CREATE INDEX idx_album_images_image_id ON album_images (image_id);

-- [MVP] 12. 分享链接（单图或相册，支持可选密码与有效期）
CREATE TABLE share_links (
    id            INTEGER PRIMARY KEY,
    code          TEXT NOT NULL UNIQUE,                             -- CSPRNG Base62
    target_type   TEXT NOT NULL CHECK (target_type IN ('image', 'album')),
    target_id     INTEGER NOT NULL,                                 -- 业务层严格校验归属与存在性
    owner_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    password_hash TEXT,                                             -- NULL 表示免密；Argon2id
    expires_at    INTEGER,
    revoked_at    INTEGER,
    created_at    INTEGER NOT NULL
);
CREATE INDEX idx_share_links_target ON share_links (target_type, target_id);
CREATE INDEX idx_share_links_owner ON share_links (owner_id);

-- [MVP] 13. 持久化异步任务表（避免重启丢任务）
CREATE TABLE jobs (
    id           INTEGER PRIMARY KEY,
    job_type     TEXT NOT NULL CHECK (job_type IN ('generate_variants', 'delete_object')),
    payload_json TEXT NOT NULL CHECK (json_valid(payload_json)),
    state        TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'done', 'failed')),
    attempts     INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 5,
    run_after    INTEGER NOT NULL,
    locked_by    TEXT,
    locked_until INTEGER,
    last_error   TEXT,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);
CREATE INDEX idx_jobs_poll ON jobs (state, run_after);
CREATE INDEX idx_jobs_lease ON jobs (state, locked_until) WHERE state = 'running';

-- [MVP] 14. 审计日志
CREATE TABLE audit_logs (
    id           INTEGER PRIMARY KEY,
    actor_id     INTEGER REFERENCES users (id) ON DELETE SET NULL,
    action       TEXT NOT NULL,                                     -- 例如 "strategy.update", "image.delete"
    target_type  TEXT,
    target_id    TEXT,
    client_ip    TEXT,
    details_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(details_json)),
    created_at   INTEGER NOT NULL
);
CREATE INDEX idx_audit_logs_created ON audit_logs (created_at DESC);
CREATE INDEX idx_audit_logs_actor ON audit_logs (actor_id, created_at DESC);

-- [MVP] 15. 系统设置（强类型 struct 校验后再写入）
CREATE TABLE settings (
    key        TEXT PRIMARY KEY,
    value_json TEXT NOT NULL CHECK (json_valid(value_json)),
    updated_by INTEGER REFERENCES users (id) ON DELETE SET NULL,
    updated_at INTEGER NOT NULL
);

-- 默认种子：游客组 id = 0（默认关闭上传！）与普通用户组 id = 1
INSERT INTO role_groups (
    id, slug, name, is_guest, is_default_user, can_upload,
    max_file_bytes, allowed_mimes_json, max_concurrency,
    rate_per_minute, rate_per_hour, rate_per_day,
    strip_exif, save_format, save_quality, created_at, updated_at
) VALUES
(0, 'guest', '游客组', 1, 0, 0, 5242880, '["image/jpeg","image/png","image/gif","image/webp"]', 1, 3, 10, 30, 1, 'original', 82, 0, 0),
(1, 'default', '默认用户组', 0, 1, 1, 20971520, '["image/jpeg","image/png","image/gif","image/webp","image/avif"]', 3, 20, 120, 500, 1, 'original', 85, 0, 0);
```

*(注：`0` 时间戳在服务初始化完成或 `xlmage init` 种子步骤中可替换为当前 UTC 毫秒；`images` 迁移中不预留 `owner_id` 级联删除为 `CASCADE` 而用 `SET NULL`，防止误删用户瞬间破坏未解绑或共享策略统计——删除用户时业务层显式选择“保留/转移”或“批量软删入队”。)*

#### (B) PostgreSQL（`migrations/postgres/0001_mvp_init.sql`）

```sql
-- [MVP] 1. 角色组（id = 0 保留为游客组）
CREATE TABLE role_groups (
    id                 BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    slug               TEXT NOT NULL UNIQUE,
    name               TEXT NOT NULL,
    is_guest           BOOLEAN NOT NULL DEFAULT FALSE,
    is_default_user    BOOLEAN NOT NULL DEFAULT FALSE,
    can_upload         BOOLEAN NOT NULL DEFAULT FALSE,
    max_file_bytes     BIGINT NOT NULL DEFAULT 10485760,
    allowed_mimes_json JSONB NOT NULL,
    max_concurrency    INTEGER NOT NULL DEFAULT 3,
    rate_per_minute    INTEGER NOT NULL DEFAULT 10,
    rate_per_hour      INTEGER NOT NULL DEFAULT 60,
    rate_per_day       INTEGER NOT NULL DEFAULT 200,
    strip_exif         BOOLEAN NOT NULL DEFAULT TRUE,
    save_format        TEXT NOT NULL DEFAULT 'original' CHECK (save_format IN ('original', 'webp')),
    save_quality       INTEGER NOT NULL DEFAULT 82 CHECK (save_quality BETWEEN 1 AND 100),
    created_at         BIGINT NOT NULL,
    updated_at         BIGINT NOT NULL
);

CREATE UNIQUE INDEX uq_role_groups_guest ON role_groups (is_guest) WHERE is_guest = TRUE;
CREATE UNIQUE INDEX uq_role_groups_default_user ON role_groups (is_default_user) WHERE is_default_user = TRUE;

-- [MVP] 2. 用户表
CREATE TABLE users (
    id            BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    username      TEXT NOT NULL UNIQUE,
    email         TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    role          TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('user', 'admin')),
    group_id      BIGINT NOT NULL REFERENCES role_groups (id) ON DELETE RESTRICT,
    status        TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'disabled')),
    created_at    BIGINT NOT NULL,
    updated_at    BIGINT NOT NULL
);
CREATE INDEX idx_users_group_id ON users (group_id);

-- [MVP] 3. 管理台 Web 会话
CREATE TABLE sessions (
    id           BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    user_id      BIGINT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    token_hash   TEXT NOT NULL UNIQUE,
    csrf_token   TEXT NOT NULL,
    expires_at   BIGINT NOT NULL,
    created_at   BIGINT NOT NULL,
    last_seen_at BIGINT NOT NULL
);
CREATE INDEX idx_sessions_user_id ON sessions (user_id);
CREATE INDEX idx_sessions_expires_at ON sessions (expires_at);

-- [MVP] 4. API Token
CREATE TABLE api_tokens (
    id           BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    user_id      BIGINT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    token_prefix TEXT NOT NULL,
    token_hash   TEXT NOT NULL UNIQUE,
    scopes_json  JSONB NOT NULL,
    last_used_at BIGINT,
    expires_at   BIGINT,
    revoked_at   BIGINT,
    created_at   BIGINT NOT NULL
);
CREATE INDEX idx_api_tokens_user_id ON api_tokens (user_id);

-- [MVP] 5. 存储策略
CREATE TABLE storage_strategies (
    id               BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    name             TEXT NOT NULL UNIQUE,
    driver           TEXT NOT NULL CHECK (driver IN ('local', 's3', 'r2', 'oss', 'cos')),
    config_enc       BYTEA NOT NULL,
    key_version      INTEGER NOT NULL DEFAULT 1,
    public_url_base  TEXT,
    url_query_suffix TEXT,
    key_template     TEXT NOT NULL DEFAULT '{year}/{month}/{day}/{uuid}.{ext}',
    is_enabled       BOOLEAN NOT NULL DEFAULT TRUE,
    is_default       BOOLEAN NOT NULL DEFAULT FALSE,
    created_at       BIGINT NOT NULL,
    updated_at       BIGINT NOT NULL
);
CREATE UNIQUE INDEX uq_storage_strategies_default ON storage_strategies (is_default) WHERE is_default = TRUE;

-- [MVP] 6. 角色组 × 存储策略
CREATE TABLE group_strategies (
    group_id    BIGINT NOT NULL REFERENCES role_groups (id) ON DELETE CASCADE,
    strategy_id BIGINT NOT NULL REFERENCES storage_strategies (id) ON DELETE RESTRICT,
    priority    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (group_id, strategy_id)
);

-- [MVP] 7. 物理存储对象
CREATE TABLE storage_objects (
    id          BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    owner_id    BIGINT REFERENCES users (id) ON DELETE SET NULL,
    strategy_id BIGINT NOT NULL REFERENCES storage_strategies (id) ON DELETE RESTRICT,
    object_key  TEXT NOT NULL,
    blake3      TEXT NOT NULL,
    sha256      TEXT NOT NULL,
    size_bytes  BIGINT NOT NULL,
    mime        TEXT NOT NULL,
    width       INTEGER,
    height      INTEGER,
    is_animated BOOLEAN NOT NULL DEFAULT FALSE,
    ref_count   BIGINT NOT NULL DEFAULT 1 CHECK (ref_count >= 0),
    state       TEXT NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'deleting', 'deleted')),
    created_at  BIGINT NOT NULL,
    updated_at  BIGINT NOT NULL,
    UNIQUE (strategy_id, object_key)
);
CREATE UNIQUE INDEX uq_storage_objects_dedup
    ON storage_objects (owner_id, strategy_id, blake3)
    WHERE owner_id IS NOT NULL AND state = 'active';
CREATE INDEX idx_storage_objects_cleanup ON storage_objects (state, ref_count) WHERE ref_count = 0;

-- [MVP] 8. 派生变体
CREATE TABLE image_variants (
    id          BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    object_id   BIGINT NOT NULL REFERENCES storage_objects (id) ON DELETE CASCADE,
    variant_key TEXT NOT NULL CHECK (variant_key IN ('thumb', 'medium')),
    object_key  TEXT NOT NULL,
    mime        TEXT NOT NULL,
    width       INTEGER NOT NULL,
    height      INTEGER NOT NULL,
    size_bytes  BIGINT NOT NULL,
    created_at  BIGINT NOT NULL,
    UNIQUE (object_id, variant_key)
);

-- [MVP] 9. 相册
CREATE TABLE albums (
    id          BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    short_id    TEXT NOT NULL UNIQUE,
    owner_id    BIGINT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    description TEXT,
    visibility  TEXT NOT NULL DEFAULT 'private' CHECK (visibility IN ('public', 'private')),
    created_at  BIGINT NOT NULL,
    updated_at  BIGINT NOT NULL
);
CREATE INDEX idx_albums_owner_id ON albums (owner_id, created_at DESC);

-- [MVP] 10. 逻辑图片记录
-- 提示：SQLite 对已有表修改 CHECK 约束需重建整表，因此此处为 images.state 预留 pending_upload/quarantined，避免 V1 迁移成本；
-- 若 V1 扩展 driver/variant_key/job_type，须编写 SQLite 12 步重建表迁移（或改用应用层强类型枚举 + 非空 TEXT 约束）。
CREATE TABLE images (
    id                BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    short_id          TEXT NOT NULL UNIQUE,
    object_id         BIGINT NOT NULL REFERENCES storage_objects (id) ON DELETE RESTRICT,
    owner_id          BIGINT REFERENCES users (id) ON DELETE SET NULL,
    original_filename TEXT NOT NULL,
    visibility        TEXT NOT NULL DEFAULT 'public' CHECK (visibility IN ('public', 'private')),
    state             TEXT NOT NULL DEFAULT 'active'
                      CHECK (state IN ('pending_upload', 'active', 'quarantined', 'deleting', 'deleted', 'expired')),
    delete_token_hash TEXT UNIQUE,
    expires_at        BIGINT,
    deleted_at        BIGINT,
    created_at        BIGINT NOT NULL,
    updated_at        BIGINT NOT NULL
);
CREATE INDEX idx_images_owner_created ON images (owner_id, created_at DESC);
CREATE INDEX idx_images_object_id ON images (object_id);
CREATE INDEX idx_images_state_expires ON images (state, expires_at) WHERE expires_at IS NOT NULL;

-- [MVP] 11. 相册-图片多对多
CREATE TABLE album_images (
    album_id   BIGINT NOT NULL REFERENCES albums (id) ON DELETE CASCADE,
    image_id   BIGINT NOT NULL REFERENCES images (id) ON DELETE CASCADE,
    sort_order INTEGER NOT NULL DEFAULT 0,
    added_at   BIGINT NOT NULL,
    PRIMARY KEY (album_id, image_id)
);
CREATE INDEX idx_album_images_image_id ON album_images (image_id);

-- [MVP] 12. 分享链接
CREATE TABLE share_links (
    id            BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    code          TEXT NOT NULL UNIQUE,
    target_type   TEXT NOT NULL CHECK (target_type IN ('image', 'album')),
    target_id     BIGINT NOT NULL,
    owner_id      BIGINT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    password_hash TEXT,
    expires_at    BIGINT,
    revoked_at    BIGINT,
    created_at    BIGINT NOT NULL
);
CREATE INDEX idx_share_links_target ON share_links (target_type, target_id);
CREATE INDEX idx_share_links_owner ON share_links (owner_id);

-- [MVP] 13. 持久化异步任务表
CREATE TABLE jobs (
    id           BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    job_type     TEXT NOT NULL CHECK (job_type IN ('generate_variants', 'delete_object')),
    payload_json JSONB NOT NULL,
    state        TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'done', 'failed')),
    attempts     INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 5,
    run_after    BIGINT NOT NULL,
    locked_by    TEXT,
    locked_until BIGINT,
    last_error   TEXT,
    created_at   BIGINT NOT NULL,
    updated_at   BIGINT NOT NULL
);
CREATE INDEX idx_jobs_poll ON jobs (state, run_after);
CREATE INDEX idx_jobs_lease ON jobs (state, locked_until) WHERE state = 'running';

-- [MVP] 14. 审计日志
CREATE TABLE audit_logs (
    id           BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    actor_id     BIGINT REFERENCES users (id) ON DELETE SET NULL,
    action       TEXT NOT NULL,
    target_type  TEXT,
    target_id    TEXT,
    client_ip    TEXT,
    details_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at   BIGINT NOT NULL
);
CREATE INDEX idx_audit_logs_created ON audit_logs (created_at DESC);
CREATE INDEX idx_audit_logs_actor ON audit_logs (actor_id, created_at DESC);

-- [MVP] 15. 系统设置
CREATE TABLE settings (
    key        TEXT PRIMARY KEY,
    value_json JSONB NOT NULL,
    updated_by BIGINT REFERENCES users (id) ON DELETE SET NULL,
    updated_at BIGINT NOT NULL
);

-- 种子数据：显式插入 id = 0 与 id = 1 后同步 identity 序列，防止后续 INSERT 撞主键
INSERT INTO role_groups (
    id, slug, name, is_guest, is_default_user, can_upload,
    max_file_bytes, allowed_mimes_json, max_concurrency,
    rate_per_minute, rate_per_hour, rate_per_day,
    strip_exif, save_format, save_quality, created_at, updated_at
) VALUES
(0, 'guest', '游客组', TRUE, FALSE, FALSE, 5242880, '["image/jpeg","image/png","image/gif","image/webp"]'::jsonb, 1, 3, 10, 30, TRUE, 'original', 82, 0, 0),
(1, 'default', '默认用户组', FALSE, TRUE, TRUE, 20971520, '["image/jpeg","image/png","image/gif","image/webp","image/avif"]'::jsonb, 3, 20, 120, 500, TRUE, 'original', 85, 0, 0);

SELECT setval(pg_get_serial_sequence('role_groups', 'id'), (SELECT MAX(id) FROM role_groups), TRUE);
```

### 4.4 `[V1]` 与 `[V2]` 增量迁移规划（零死字段）

| 阶段 | 迁移表 / 变更 | 新增字段 / 约束 | 启用用途 |
| :---: | :--- | :--- | :--- |
| `[V1]` | `redemption_codes`（新表） | `id, code_hash, quota_bytes, max_uses, used_count, expires_at, created_by, created_at` | 容量扩容码兑换 |
| `[V1]` | `upload_chunks`（新表） | `id, upload_id, owner_id, strategy_id, chunk_index, total_chunks, temp_key, size_bytes, expires_at` | 大文件分片上传 |
| `[V1]` | `ip_bans`（新表） | `id, cidr, reason, expires_at, created_by, created_at` | IPv4/IPv6 网段封禁 |
| `[V1]` | `users` 扩展列 | `extra_quota_bytes`, `used_bytes`, `totp_secret_enc`, `totp_enabled`, `banned_until` | 单用户配额核算、2FA、封禁 |
| `[V1]` | `role_groups` 扩展列 | `disk_quota_bytes`, `rate_per_week`, `rate_per_month`, `allow_url_fetch`, `watermark_json` | 完整配额、周/月限速、水印与转存权限 |
| `[V1]` | `storage_strategies` 扩展列 | `capacity_limit_bytes`, `used_bytes`, `media_filter`, 放宽 `driver` CHECK 新增 `obs`/`uss`/`webdav`/`ftp`/`sftp` *(SQLite 需重建表迁移)* | 容量自动溢出、媒体分流与扩展存储 |
| `[V1]` | `group_strategies` 扩展列 | `overflow_enabled` | 组级溢出控制 |
| `[V1]` | `storage_objects` 扩展列 | `phash`（64-bit integer） | `image_hasher 4.0` 相似图检索 |
| `[V1]` | `images` 扩展列 | `moderation_status`, `moderation_provider`, `moderation_score`, `moderation_note` | 审核隔离/恢复原因追踪 |
| `[V1]` | `image_variants` 约束扩展 | `variant_key` CHECK 新增 `'avif'` *(SQLite 需重建表迁移)* | 异步 AVIF 转码 |
| `[V1]` | `share_links` 扩展列 | `max_views`, `view_count` | 阅后即焚/限次分享 |
| `[V1]` | `jobs` 约束扩展 | `job_type` CHECK 新增 `'transcode_avif'`, `'moderate_image'`, `'fetch_remote_url'`, `'compute_phash'` *(SQLite 需重建表迁移)* | 扩充异步管线 |
| `[V2]` | `external_identities`（新表） | `id, user_id, provider, subject, created_at` | OAuth2 / OIDC |
| `[V2]` | `webauthn_credentials`（新表） | `id, user_id, cred_id, public_key, sign_count, created_at` | Passkeys |
| `[V2]` | `tags` / `image_tags`（新表） | 仅在可选社区/标签模块启用时迁入 | 可选标签与探索 |

### 4.5 `sqlx 0.9.1` 双数据库实现策略（避开 `AnyPool`）

1. **为什么不用 `sqlx::AnyPool`**：丧失编译期检查、必须手动 `install_default_drivers()` 否则 panic、布尔/JSON/BIGINT 跨库解码易运行时错配、`$1` vs `?` 不自动改写。
2. **`Repository` Trait + 可插拔多模块实现**：
   - 在 `xlmage-core` 定义领域仓储 trait（如 `ImageRepo`、`UserRepo`、`StrategyRepo`、`JobRepo`、`ShareRepo`、`AuditRepo`），组合为 `pub trait Database: Send + Sync`。
   - **Trait 签名去方言耦合**：所有方法均采用纯领域语义（如 `claim_next_jobs(...)`、`decrement_object_ref_if_active(...)`、`increment_active_object_ref(...)`），**严禁在 trait 接口或返回契约中暴露 `RETURNING`、占位符（`?` / `$1`）或 `BEGIN IMMEDIATE` 等方言细节**，保证未来 `[V1]` 挂入 `src/mysql/` 时零业务层改动。
   - 在 `xlmage-db` 下拆分 `src/sqlite/`（占位符 `?`、`#[cfg(feature = "sqlite")]`）与 `src/postgres/`（占位符 `$1, $2`、`#[cfg(feature = "postgres")]`），预留 `src/mysql/`（`#[cfg(feature = "mysql")]`）；通过启动配置 `database.url` 前缀（`sqlite:` / `postgres://` / `[V1] mysql://`）实例化对应实现并返回 `Arc<dyn Database>`。
3. **适配 `sqlx 0.9.1` 的 `SqlSafeStr` 破坏性变更**：
   - 所有固定 SQL 使用 `&'static str` 常量传入 `sqlx::query` / `sqlx::query_as`（天然满足 `SqlSafeStr`），**不混用宏 `query!`**，彻底避免 SQLite 与 PostgreSQL 两套 `DATABASE_URL` 冲突。
   - 动态筛选/分页（如图库多条件过滤）一律使用 `sqlx::QueryBuilder::new("SELECT ...")` 绑定参数，严禁 `format!` 拼接用户输入，绝不滥用 `AssertSqlSafe(...)`。
   - SQLite JSON 列读写通过 `serde_json` 强类型转换；PG JSONB 使用 `sqlx::types::Json<T>`。
4. **分目录迁移执行**：
   - `#[cfg(feature = "sqlite")] static SQLITE_MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations/sqlite");`
   - `#[cfg(feature = "postgres")] static PG_MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations/postgres");`
5. **原子领任务差异封装**：
   - PG：`UPDATE jobs SET state = 'running', locked_by = $1, locked_until = $2, attempts = attempts + 1 WHERE id = (SELECT id FROM jobs WHERE state = 'queued' AND run_after <= $3 ORDER BY run_after, id LIMIT 1 FOR UPDATE SKIP LOCKED) RETURNING *`
   - SQLite：**必须通过 `SqlitePool::begin_with("BEGIN IMMEDIATE")`（或持有独占 `PoolConnection`）执行事务**，严禁在 `Pool` 上散跑多条语句导致跨连接错乱；事务内依次 `SELECT id ... LIMIT 1` → `UPDATE ... WHERE id = ? AND state = 'queued' RETURNING *` → `COMMIT`。另注意 SQLite 为单写者模型（推荐 `temp_dir` 与 Local 存储根目录挂载于同一文件系统，避免跨盘移动触发 `EXDEV`）。
6. **旧工具链退路（`sqlx 0.8.x`）**：若目标 CI 或发行打包环境短期内无法升级至 Rust **`1.94+`**，可将 `sqlx` 锁定回 `0.8.x`（如 `0.8.6`），仅需微调 `SqlSafeStr` 相关导入，保持双目录迁移与 `Repository` Trait 结构不变；但默认开发基线仍以 `sqlx 0.9.1`（MSRV `1.94+`）为准。

### 4.6 `[V1]` MySQL 8.0+ / MariaDB 兼容预留规范（路线 A）

> `[MVP]` 迁移保持 SQLite / PostgreSQL 直接落地，不引入 `sea-orm` 与 MySQL 运行时依赖；以下规范作为未来实现 `migrations/mysql/` 与 `src/mysql/` 时的强制映射基准，确保提前避开方言死锁点：

| `[MVP]` SQLite / PG 写法 | MySQL 8.0+ / MariaDB 兼容坑点 | `[V1]` `migrations/mysql/` & `src/mysql/` 规范映射 |
| :--- | :--- | :--- |
| **4 处部分唯一索引**：<br>① `uq_role_groups_guest`<br>② `uq_role_groups_default_user`<br>③ `uq_storage_strategies_default`<br>④ `uq_storage_objects_dedup` | MySQL 与 MariaDB **均不支持** `CREATE UNIQUE INDEX ... WHERE ...` | 改用**可空生成列（Virtual/Stored Generated Column）或可空业务列**建普通 `UNIQUE` 索引（活跃/启用态输出对应值，非活跃/假值输出 `NULL`，利用 MySQL 多 `NULL` 值不冲突语义）；如 `dedup_key = IF(owner_id IS NOT NULL AND state = 'active', CONCAT(owner_id, ':', strategy_id, ':', blake3), NULL)`、`guest_guard = IF(is_guest = 1, 1, NULL)` 等 |
| **`role_groups.id = 0` 游客组种子** | 默认 `SQL_MODE` 下插入 `id = 0` 会被自增主键静默改写为 `1` | 迁移种子语句前显式设置 **`SET SESSION sql_mode = CONCAT(@@sql_mode, ',NO_AUTO_VALUE_ON_ZERO');`**（插入完成后恢复），确保游客组固定为 `id = 0` |
| **InnoDB `TEXT` 索引与默认大小写不敏感 `COLLATE`**（**致命坑**） | `TEXT` 无法直接建 `UNIQUE`/常规索引；默认 `utf8mb4_0900_ai_ci` 忽略大小写，会导致 Base62 `short_id`/`code` 撞键 | 索引列统一用 `VARCHAR(n)`（如 `short_id`/`code` `VARCHAR(32)`、`username`/`email`/`name` `VARCHAR(191)`）；Base62 `short_id`/`code` 显式 **`COLLATE utf8mb4_bin`**；`blake3`/`sha256`/令牌哈希列用 **`CHAR(64) CHARACTER SET ascii COLLATE ascii_bin`** |
| **`UPDATE ... RETURNING`**（`jobs` 抢占与 `ref_count` 递减） | MySQL **8.0 / 8.4 不支持** `UPDATE ... RETURNING`（MariaDB **13.0+** 才支持） | 事务内改写为 **`SELECT ... FOR UPDATE SKIP LOCKED`**（要求 MySQL `>= 8.0.1` 或 MariaDB `>= 10.6`）→ `UPDATE` → 再读结果；由 `Repository` Trait 的领域语义方法屏蔽差异 |
| **`JSON` / `JSONB` 与 `ON CONFLICT`** | MySQL 8 为原生二进制 `JSON`，MariaDB 为 `LONGTEXT` + `json_valid()`；无 `ON CONFLICT` 语法 | 按兼容目标分别处理 JSON 列校验；冲突更新改用 **`ON DUPLICATE KEY UPDATE`**（避开已弃用的 `VALUES(col)`，MySQL 8.0.20+ 用行别名 `AS new`） |
| **时间戳（利好）** | `DATETIME(6)` 存在时区与精度差异坑 | 沿用现有 **`BIGINT` UTC 毫秒时间戳**，天然跨三库一致，无需调整 |

---

## 5. 存储抽象与分发网关设计（`opendal 0.60.0`）

### 5.1 驱动矩阵与 Feature 映射

| 驱动标识 | 阶段 | OpenDAL Feature | 关键说明 |
| :--- | :---: | :--- | :--- |
| `local` | `[MVP]` | `services-fs` | 根目录隔离 + 规范化校验，严禁逃出配置根目录 |
| `s3` | `[MVP]` | `services-s3` | 兼容 AWS S3、MinIO、Backblaze B2、**七牛云 Kodo（S3 兼容端点）** *(注：OpenDAL Issue #2640 独立 `services-kodo` 尚未合入，UI 明确标注兼容限制)*；支持 path-style / region 开关 |
| `r2` | `[MVP]` | `services-r2` | 原生预设（默认签名区域 `auto`，支持 `account_id` / `jurisdiction`） |
| `oss` | `[MVP]` | `services-oss` | 阿里云 OSS 原生 |
| `cos` | `[MVP]` | `services-cos` | 腾讯云 COS 原生 |
| `obs` | `[V1]` | `services-obs` | 华为云 OBS 原生 |
| `uss` | `[V1]` | `services-upyun` | 又拍云 USS 原生 |
| `webdav` | `[V1]` | `services-webdav` | 可配合 AList 等；无原生 `presign` |
| `ftp` | `[V1]` | `services-ftp` | 无原生 `presign`；建议优先 FTPS |
| `sftp` | `[V1]` | `services-sftp` | 无原生 `presign`；PoC 验证 `musl` 交叉编译体积 |

> **编译裁剪**：`opendal = { version = "0.60", default-features = false, features = [...] }`。

### 5.2 多实例运行时注册表与热重载

- `storage_strategies.config_enc` 存储经 `ChaCha20-Poly1305` 加密的强类型配置 JSON；启动时与管理员新增/修改/停用策略后，由 `StrategyRegistry::reload(strategy_id)` 解密构造 `opendal::Operator`（叠加 `RetryLayer`、`TimeoutLayer`、`LoggingLayer`）并原子替换 `ArcSwap<HashMap<i64, OperatorEntry>>` 中对应条目。
- 彻底杜绝类似 Hellohao 的 `static` 单例局限——同一阿里云 OSS 或 S3 厂商可同时启用任意多个 Bucket / 地域实例。

### 5.3 运行时 `capability()` 探测与分片安全

1. **`presign` 自动降级**：每次构造 `OperatorEntry` 时读取 `op.info().capability()` 缓存 `supports_presign_read` / `supports_presign_write`：
   - **支持时**（S3/R2/OSS/COS/OBS 等）：私有图读取可选 307 跳转短效预签名 URL（`expires <= 300s`），或经网关代理流式输出（当开启 `[V1]` Referer 防盗链或自定义域屏蔽桶域名时）。
   - **不支持时**（Local / FTP / SFTP / WebDAV）：**自动降级为后端代理流式输出**（`/r/:short_id` + 短效 HMAC 签名查询参数），绝不向客户端暴露底层账号或触发运行时 panic。
2. **流式上传与 S3 分片清理（含内存预算）**：
   - 使用 `op.writer_with(&object_key).chunk(8 * 1024 * 1024).concurrent(2).content_type(&mime)`（大于 5 MiB 满足 S3 Multipart 非末片下限；`minimal` 镜像默认 `concurrent = 1~2` 控制单路缓冲在 8–16 MiB，避免 `concurrent(4)` 单路 32 MiB 在 3 路并发时膨胀至 96 MiB）。
   - **`minimal` RSS 估算约束**：`总峰值 RSS ≈ 基础运行时(10–30 MiB) + moka(64 MiB 上限) + 上传并发 × chunk × concurrent + decode_concurrency × 单图解码位图(12MP RGBA ≈ 48 MiB)`，须按目标容器内存上限（如 512 MiB）联合配置 `max_concurrency`、`moka` 上限与 `decode_concurrency`。
   - 必须通过 RAII/显式分支保证成功调 `writer.close().await?`，任一环节出错显式调 `writer.abort().await`（并记录警告日志）；同时在文档与管理台提示用户为 S3/R2/OSS/COS 桶配置 **未完成分片生命周期自动清理规则（如 1 天过期）**。

### 5.4 对象 Key 模板、响应头与安全分发

- **Key 模板变量白名单与唯一性硬校验**：仅允许 `{year}`、`{month}`、`{day}`、`{uuid}`（ULID/UUIDv4）、`{blake3_prefix}`、`{ext}`（由魔数推断的标准小写后缀，如 `jpg`/`png`/`webp`/`gif`/`avif`）。**配置校验强制要求模板必须包含 `{uuid}`**（防止 `{year}/{month}/{blake3_prefix}.{ext}` 类碰撞在并发回滚删对象时误删另一条已提交对象）；**严禁引入 `{original_filename}`**，根除路径穿越与特殊字符注入。
- **强制响应头规范**：
  - 写入对象存储与网关代理响应均基于**魔数探测结果与 `storage_objects.mime`** 设置真实 `Content-Type`（`local` 驱动读取亦以 DB `storage_objects.mime` 为准，绝不依赖文件后缀猜测、漏设或硬编码 `image/jpeg`）。
  - 公网不可变内容（`/r/:short_id` 且 `visibility = public`）：`Cache-Control: public, max-age=31536000, immutable` + `ETag: "<blake3>"` + `X-Content-Type-Options: nosniff`。
  - 私密图 / 分享授权图：`Cache-Control: private, no-store`（或带 `Vary: Cookie, Authorization` 的短缓存）+ `X-Content-Type-Options: nosniff`。
  - SVG（仅在管理员显式解除默认禁传后允许）：强加 `Content-Disposition: attachment` 与 `Content-Security-Policy: sandbox; default-src 'none'`，禁止同域内联渲染。
- **动态缩放 URL 与防刷（`[V1]`）**：
  - MVP 仅支持白名单固定变体（`orig`、`thumb`、`medium`）。
  - `[V1]` 动态缩放端点 `/r/:short_id/transform/{sig}/{w}x{h}/{fmt}/{q}` 仅允许 **预设档位白名单** 或 **HMAC-SHA256 签名验证**（密钥由 `master_key` 经 HKDF 域分离派生），拒绝任意宽高参数打爆 CPU/内存。
- **`[V1]` 内置 Referer 防盗链与多存储溢出**：
  - 仅在经 `/r/:short_id` 代理网关流量时生效（空 Referer 策略可配，支持通配符域名白名单）；直链 CDN 场景提示协同在云厂商侧配置。
  - 启用 `capacity_limit_bytes` 后，写入前按 `group_strategies.priority` 跳过已满或 `media_filter` 不匹配的策略，自动溢出至下一个可用活跃策略。

---

## 6. 核心业务流水线与状态机

### 6.1 `[MVP]` 上传流水线（精确步骤与回滚）

```text
Step 1  认证与权限解析：解析 Session/CSRF 或 Bearer/X-API-Key；无凭据则回落至游客组 id=0。
        校验 group.can_upload == true（默认游客组 false → 403）。
Step 2  限流与策略选择：校验滑窗限速（moka 内存计数器：分/时/日；[V1] 加周/月）与单文件上限。
        解析目标 strategy_id（必在 group_strategies 授权集合内且 is_enabled = true，否则 403/400）。
Step 3  流式接收与双哈希：axum 路由显式 DefaultBodyLimit::max(global_max_body) 覆盖默认 2MB。
        以 field.chunk().await 分块写入受控临时文件（UUID 命名，严禁 original_filename），
        边写边 feed blake3::Hasher 与 sha2::Sha256；若累计字节 > group.max_file_bytes 立即中止并删临时文件。
        （客户端预传的 blake3 仅用于前置“秒传预检接口”，绝不跳过本步服务端重算！）
Step 4  魔数 MIME 与安全拦截：读取文件头前 64KB 进行 Magic Bytes 探测（infer/定制规则），不信任客户端 Content-Type。
        拒绝不在 group.allowed_mimes_json 内的类型；默认拦截 image/svg+xml。
Step 5  动图与图像头校验（防解压炸弹）：
        - 探测 GIF 多帧 / PNG acTL chunk（APNG）/ WebP RIFF+ANIM 标记 -> 置 is_animated = true。
        - 读取宽高头（decoder.dimensions() + image::Limits），超像素上限或畸形文件直接拒收（422）。
Step 6  可选元数据剥离 / 转码决策（MVP 轻同步、重异步）：
        - 若非动图且 (group.strip_exif || group.save_format == 'webp')，在受全局 DecodeSemaphore 限制与有界超时内处理；
          **EXIF 扶正顺序硬约束**：必须先经 `kamadak-exif` 读取 `Orientation` 标签并旋转像素至正向（保留或记录 ICC 色彩配置），
          **再执行剥离隐私 EXIF**，严禁未扶正先剥离导致手机竖拍图旋转 90°/180°！
        - JPEG 且 `save_format = 'original'` + `strip_exif = true` 时：MVP 优先无损 JPEG 段剥离（仅移除 APP1 EXIF / GPS / 缩略图段而不重编码 DCT，需 PoC 覆盖验证）；若遇复杂格式或需转向 WebP 则有损重编码。
        - APNG/动画 WebP/超像素阈值图一律原图透传，绝不丢帧。
        - 注：若发生服务端重编码/EXIF 剥离，**重新计算实际落盘字节的 blake3/sha256/size**；因此 `/api/v1/upload/precheck` 仅对未变形直传场景保证原图 `blake3` 命中（当策略会改写字节时，前端提示“当前策略含剥离/转码，将直接上传校验”）。
Step 7  租户内精确去重检查：仅当 owner_id IS NOT NULL 时查询 storage_objects(owner_id, strategy_id, blake3, state='active')。
        - 命中：DB 事务内执行 `UPDATE storage_objects SET ref_count = ref_count + 1, updated_at = ? WHERE id = ? AND state = 'active'`；
          **必须检查 `rows_affected == 1`**（若并发删除刚将对象置为 `deleting`，立即视为未命中回退 Step 8，防止误复活计数！）；
          随后新建独立 images 行（独立 short_id/visibility/expires_at/delete_token_hash），删临时文件，跳转 Step 10。
        - 未命中：进入 Step 8。
Step 8  写入对象存储：按校验含 `{uuid}` 的策略 Key 模板生成 object_key，流式上传至 opendal Writer（带真实 Content-Type）；
        失败则 writer.abort() 并清理临时文件，返回 502。
Step 9  DB 事务提交：插入 storage_objects + images + 插入 jobs('generate_variants')；
        若事务因并发去重唯一索引冲突回滚，删除 Step 8 刚写入的冗余对象（因 Key 必含 `{uuid}` 不会误删已提交对象；或入队 delete_object）并重试一次 Step 7！
Step 10 响应返回：删除临时文件，返回 201 Created（含 short_id / url / thumb_url / medium_url / delete_token / links）。
        （thumb/medium 由后台 Worker 异步生成并写入 image_variants；在生成完成前请求 /r/:short_id/thumb 时，
         携带 Cache-Control: no-store 安全降级返回原图，确保绝不出现 404 裂图且上传接口不被解码堵塞。）
```

> **同步 vs 异步缩略图决策说明**：不在上传请求内强制同步生成 `thumb` 与 `medium`（避免并发大图上传占满 HTTP Worker 与解码信号量）；而是在 Step 9 入队 `generate_variants` 异步生成，并在网关读取未就绪时临时 `no-store` 回退原图。

### 6.2 图片生命周期状态机与引用计数删除

```mermaid
stateDiagram-v2
    [*] --> pending_upload: [V1] 初始化分片上传
    [*] --> active: [MVP] 上传直达提交
    pending_upload --> active: 合并校验完成
    pending_upload --> expired: 分片超时清理
    active --> quarantined: [V1] 自动/人工审核隔离
    quarantined --> active: 管理员复核恢复
    active --> expired: TTL 到期（tokio 定时扫描）
    active --> deleting: 瞬态事务：触发删除（不落盘中间行）
    quarantined --> deleting: 瞬态事务：管理员确认删除
    expired --> deleting: 瞬态事务：清理器物理回收
    deleting --> deleted: 同一 DB 事务递减 ref_count（归零则置 storage_objects=deleting 并入队）
    deleted --> [*]
```

- **物理删除事务规则（不可违背；注：MVP 事务内原子直转 `images.state = 'deleted'`，无持久化的中间 `'deleting'` 行）**：
  1. 原子将 `images.state` 从 `active`/`quarantined`/`expired` 更新为 `deleted`（仅影响行数 = 1 时继续，防并发重复递减 `ref_count`！）。
  2. 同一事务执行 `UPDATE storage_objects SET ref_count = ref_count - 1, updated_at = ? WHERE id = ? RETURNING ref_count`。
  3. 仅当返回的 **`ref_count == 0`** 时，更新 `storage_objects.state = 'deleting'` 并插入 `jobs('delete_object', { object_id })`。
  4. 删除图片或相册时，**同一事务内将指向该 `target_type/target_id` 的有效 `share_links` 置 `revoked_at = now`**（因多态 `target_id` 无 DB 外键，且创建分享链接时必校验 `target_id` 归属当前用户）。
  5. `delete_object` Worker 先删全部 `image_variants.object_key`，再删主 `storage_objects.object_key`（幂等忽略 NotFound），最后更新 `storage_objects.state = 'deleted'` 并删 `image_variants` 行。

### 6.3 `[V1]` URL 远程转存流水线（SSRF 全网段纵深防护）

1. 默认全局关闭（`settings.allow_url_fetch = false`），且须同时满足 `role_groups.allow_url_fetch = true`。
2. URL 预解析：仅允许 `http` 与 `https` 协议，拒绝含 `userinfo`（`user:pass@`）的 URL，端口限制默认白名单（`80`/`443` 或管理员显式扩展）。
3. **连接层 IP 校验（防 DNS Rebinding）**：自建解析器/Connect hook 解析域名全部 A/AAAA 记录后，在建立 TCP 连接前对**实际选中 IP** 校验，**绝不先放行再检查**。
4. **全阻断网段表**：
   - IPv4：`0.0.0.0/8`、`10.0.0.0/8`、`100.64.0.0/10`（CGNAT）、`127.0.0.0/8`（回环）、`169.254.0.0/16`（链路本地/云元数据）、`172.16.0.0/12`、`192.0.0.0/24`、`192.168.0.0/16`、`198.18.0.0/15`、`224.0.0.0/4`（多播）、`240.0.0.0/4`（保留）。
   - IPv6：`::/128`、`::1/128`、`::ffff:0:0/96`（**IPv4-mapped IPv6**，须解包后按 IPv4 表复检）、`64:ff9b::/96`（NAT64）、`fc00::/7`（ULA）、`fe80::/10`（链路本地）、`ff00::/8`（多播）、`2002::/16`（6to4）、**`2001::/32`（Teredo — 吸取 Chevereto `GHSA-2gf7-wwrr-gx2r` 教训）**。
5. **重定向逐跳复检**：禁用 HTTP 客户端自动重定向，手动跟随最多 **3 跳**，每一跳重新执行步骤 2–4。
6. **资源限制与 Header 安全**：总超时 `15s`、连接超时 `5s`、边收边计字节超 `max_file_bytes` 立即中断；可选自定义 `Referer` 严格剔除 `\r`/`\n` 防 CRLF 注入；抓取完成直接汇入第 6.1 节 Step 4–10 复用魔数校验与存储流程。

### 6.4 审核插件 Trait 与异步任务队列

- **`[V1]` 审核插件接口**：
  ```rust
  #[async_trait]
  pub trait ModerationProvider: Send + Sync {
      fn name(&self) -> &'static str;
      async fn check(&self, input: ModerationInput<'_>) -> Result<ModerationVerdict, AppError>;
  }
  // Verdict: Allow | Quarantine { score, reason } | Reject { score, reason }
  ```
  默认仅内置零依赖通用 **HTTP Webhook 适配器**（可对接自建 `nsfwjs` REST 或网关），后续按需扩展阿里/腾讯/百度/Sightengine 适配器；`[V2]` 可通过独立 `nsfw-sidecar` 进程运行 `ort 2.0.0-rc.15`（`load-dynamic`），主二进制不背负 15–30 MB 的 `libonnxruntime`。
- **持久化异步任务队列（`jobs` 表）**：
  - `[MVP]`：进程内启动 N 个 Tokio Worker（默认 `max(1, num_cpus / 2)`，上限可配），通过数据库原子抢占（第 4.5 节），租约 `locked_until = now + 120s`；进程启动与定时扫描回收租约过期且 `state = 'running'` 的任务；失败采用指数退避（`5s * 2^attempts`，加随机抖动，上限 `1h`），超 `max_attempts` 置 `failed` 供管理台一键重试；收到 `SIGTERM` 时停止接新任务并等待当前任务优雅排空（最长 `15s`）。
  - `[V1]`：任务类型扩展至 `transcode_avif` / `moderate_image` / `fetch_remote_url` / `compute_phash` 时，评估平滑接入 **`apalis 1.3.0`**（`apalis-sqlite` / `apalis-postgres`）。

---

## 7. HTTP API 契约与“零插件”生态兼容设计

### 7.1 路由全表

| 分组 | 方法与路径 | 鉴权 | 阶段 | 说明 |
| :--- | :--- | :--- | :---: | :--- |
| **公网直出（SSR）** | `GET /i/:short_id` | 可见性校验 | `[MVP]` | `askama` 零 JS 看图页 + 动态 `og:image`/`twitter:card` |
| | `GET /s/:code`、`POST /s/:code/unlock`、`GET /s/:code/media/:short_id[/:variant]` | 密码 / 分享作用域校验 | `[MVP]` | 分享页与专属媒体出口（签发绑定 `code` 的 HttpOnly Cookie，实时校验 `share_links` 未撤销/未过期且目标归属一致；**`unlock` 走 Argon2id 须按 `IP + code` 严格限流与并发上限防 DoS**） |
| | `GET /oembed?url=...` | **严格同 `/i/`** | `[MVP]` | 私密/隔离/已删图一律返回 `404`（杜绝 `GHSA-63v3-87wv-724j`） |
| **分发网关** | `GET /r/:short_id`、`GET /r/:short_id/:variant` | 可见性 / 签名 | `[MVP]` | `orig`/`thumb`/`medium` 流式代理或短效 presign 307（仅限公开、所有者或管理员） |
| | `GET /r/:short_id/transform/:sig/:spec` | HMAC 签名 | `[V1]` | 预设档位或签名动态缩放 |
| **主 API** | `POST /api/v1/upload` | Bearer / X-API-Key / 游客组 | `[MVP]` | Multipart，兼容字段名 `file`、`image`、`smfile` |
| | `POST /api/v1/upload/precheck` | Bearer / X-API-Key | `[MVP]` | 只读同用户 `blake3` 秒传预检（仅在不会变更字节的直传策略下有效；不写入 DB、**不暴露他人**） |
| | `POST /api/v1/upload/init`、`PUT .../chunks/:n`、`POST .../complete` | 同上 | `[V1]` | 分片上传（绕过反代单请求体上限） |
| | `POST /api/v1/upload/from-url` | 需 `allow_url_fetch` | `[V1]` | SSRF 纵深校验远程抓取转存 |
| | `GET /api/v1/images`、`GET/PATCH/DELETE /api/v1/images/:short_id` | 登录态 / Token | `[MVP]` | 仅能操作本人资源（除非 `admin`） |
| | `DELETE /api/v1/images/by-token/:delete_token`（另有安全确认页 `GET` 见下注） | `delete_token` | `[MVP]` | 匿名/客户端删除凭证（主 API 仅允许 `DELETE` 执行删除） |
| | `GET/POST /api/v1/albums`、`GET/PATCH/DELETE /api/v1/albums/:short_id` | 登录态 / Token | `[MVP]` | 相册增删改查与图片增减 |
| | `POST/GET/DELETE /api/v1/shares`（`/:code`） | 所有者 / 管理员 | `[MVP]` | 生成/吊销带密码或有效期分享链接（创建时强校验 `target_id` 归属） |
| | `GET/POST/DELETE /api/v1/tokens`（`/:id`） | Session / `admin` | `[MVP]` | 签发/吊销 API Token（明文仅创建时返回一次） |
| | `POST /api/v1/auth/login`、`logout`、`GET /api/v1/auth/me` | 公开（限流）/ Session | `[MVP]` | `/admin` 登录、登出与当前用户+CSRF（禁用用户/改密立即全量吊销 `sessions` 并驱逐 `moka` 缓存） |
| | `GET /api/v1/exports/{sharex\|picgo\|upic}`、`POST /api/v1/exports/{target}` | Session / Token | `[MVP]` | `GET` 仅含 `<YOUR_API_TOKEN>` 占位符（服务端无明文 Token）；`POST`（可选 `mint_token=true`）当场签发一枚最小权限（`upload`/`read`/`delete`）新 Token 并一次性打包返回 |
| | `GET /api/v1/openapi.json` | 可选（管理员可关） | `[MVP]` | `utoipa 6.0.0` 生成 OpenAPI 3.x |
| **管理 API** | `GET/POST/PATCH/DELETE /api/v1/admin/strategies`（含 `/test`） | `admin` | `[MVP]` | 多实例存储策略增删改与连通性测试 |
| | `GET/POST/PATCH/DELETE /api/v1/admin/groups` | `admin` | `[MVP]` | 角色组（含 `id=0`）与 `group_strategies` 绑定（校验 `max_file_bytes <= global_max_body_bytes`） |
| | `GET/PATCH /api/v1/admin/users`、`GET /api/v1/admin/audit-logs`、`GET/PUT /api/v1/admin/settings`、`GET /api/v1/admin/jobs`（含重试） | `admin` | `[MVP]` | 用户、审计、设置与异步任务治理 |
| | `GET /api/v1/admin/moderation`、`POST .../:id/{approve\|delete}` | `admin` | `[V1]` | 审核隔离队列 |
| | `POST /api/v1/admin/redemption-codes`、`POST /api/v1/redemption-codes/redeem` | `admin` / 登录 | `[V1]` | 扩容码生成与兑换 |
| **运维与 SPA** | `GET /healthz`、`GET /readyz`、`GET /metrics`（`[V1]` 建议独立内网端口） | 内网/白名单 | `[MVP]` | 存活、DB 连通、Prometheus 指标（默认 `metrics_bind = 127.0.0.1:9090`） |
| | `GET /admin`、`GET /admin/*` | 公开外壳（接口鉴权） | `[MVP]` | `rust-embed` 薄 handler 托管 `Leptos 0.8` CSR（带扩展名缺失资产返 `404` 而非 `index.html`） |
| **兼容层（可选）** | `/compat/smms/api/v2/upload`、`GET /compat/smms/api/v2/delete/:hash` | `compat-smms` 特征 | `[V1]` | **默认独立前缀挂载，防与主 `/api/v1/*` 冲突** |
| | `/compat/lsky/api/v1/*`、`/compat/lsky-pro/api/v2/*` | `compat-lsky` 特征 | `[V1]` | 区分 Lsky 开源 V2（`/api/v1/upload`）与 Pro+（`/api/v2/upload`） |
| | `/dav/*`（`PROPFIND`/`GET`/`PUT`/`DELETE`） | `webdav-server` 特征 | `[V1]` | 轻量 WebDAV 对接 PicList 云端管理 |

> **安全注记**：`GET /api/v1/images/by-token/:delete_token` **绝不直接执行删除**（防止聊天软件/邮件预览爬虫预抓取误删）；若浏览器直接点开 ShareX `DeletionURL`（ShareX 默认发 `GET`），可返回含 CSRF 确认按钮的极简 `askama` HTML 页（点按钮才发 `DELETE`），而在 `.sxcu` 配置中明确标注 `DeletionURL` 确认行为。仅在显式启用 `compat-smms` 时提供其协议规定的 `GET /delete/:hash` 并附速率限制与高熵 Token。

### 7.2 核心上传接口精确契约

**请求**：`POST /api/v1/upload`  
- Headers：`Authorization: Bearer xlm_xxx`（或 `X-API-Key: xlm_xxx`；游客组开启时可省）  
- `Content-Type: multipart/form-data`
  - 文件字段：`file`（兼容别名 `image`、`smfile`）
  - 可选字段：`strategy_id`（整数）、`album_id`（相册 `short_id`）、`visibility`（`public` | `private`，默认 `public`）、`expires_in_seconds`（正整数，如 `86400`）

**成功响应（`201 Created`）**：
```json
{
  "success": true,
  "code": "ok",
  "message": "uploaded",
  "data": {
    "id": "a9K2xP7mQ4nR",
    "url": "https://img.example.com/r/a9K2xP7mQ4nR",
    "viewer_url": "https://img.example.com/i/a9K2xP7mQ4nR",
    "thumbnail_url": "https://img.example.com/r/a9K2xP7mQ4nR/thumb",
    "medium_url": "https://img.example.com/r/a9K2xP7mQ4nR/medium",
    "deletion_url": "https://img.example.com/api/v1/images/by-token/del_9f8a...",
    "delete_hash": "del_9f8a...",
    "filename": "screenshot.png",
    "mime": "image/png",
    "size": 184320,
    "width": 1920,
    "height": 1080,
    "is_animated": false,
    "blake3": "<example-64-hex-placeholder>",
    "sha256": "<example-64-hex-placeholder>",
    "deduplicated": false,
    "visibility": "public",
    "expires_at": null,
    "links": {
      "url": "https://img.example.com/r/a9K2xP7mQ4nR",
      "markdown": "![screenshot.png](https://img.example.com/r/a9K2xP7mQ4nR)",
      "html": "<img src=\"https://img.example.com/r/a9K2xP7mQ4nR\" alt=\"screenshot.png\" />",
      "bbcode": "[img]https://img.example.com/r/a9K2xP7mQ4nR[/img]"
    }
  }
}
```
*(说明：对于 `visibility = private` 的图片，返回的是受鉴权网关 URL，且不提供免鉴权直链；对于无自定义域且 `public_url_base` 为空的策略，亦统一走 `public_base_url + /r/:short_id`。若某策略配了公开 CDN 域且图片为 `public`，`url` 直接返回该 CDN 域路径。)*

### 7.3 RFC 9457 Problem Details 错误体与错误码表

所有 4xx/5xx API 响应统一返回 `Content-Type: application/problem+json`：

```json
{
  "type": "https://xlmage.local/problems/unsupported-media-type",
  "title": "Unsupported Media Type",
  "status": 415,
  "detail": "Magic byte sniffing detected 'image/svg+xml', which is disallowed by policy.",
  "instance": "/api/v1/upload",
  "code": "mime_not_allowed",
  "trace_id": "01JFX..."
}
```

| HTTP | `code` | 触发场景 |
| :-: | :--- | :--- |
| `400` | `invalid_request` / `invalid_strategy` | 参数格式错误、策略未启用 |
| `401` | `unauthorized` | 缺少或无效 Session / Token |
| `403` | `forbidden` / `guest_upload_disabled` / `csrf_invalid` | 越权访问、游客禁传、策略未授权给该角色组、CSRF 失败 |
| `404` | `not_found` | 资源不存在（私密图/已隔离图对外统一返回 404 防枚举存在性） |
| `410` | `expired` | 已过 TTL 过期销毁 |
| `413` | `file_too_large` | 超过 `max_file_bytes` 或请求体上限 |
| `415` | `mime_not_allowed` | 魔数检测类型不在白名单（含默认拦截 SVG） |
| `422` | `invalid_image` / `image_limit_exceeded` / `ssrf_blocked` | 畸形文件、超像素炸弹限制、`[V1]` URL 命中私网/Teredo |
| `429` | `rate_limited` | 滑窗限速命中（附 `Retry-After` 头） |
| `502` | `storage_error` | 对象存储写入/读取故障 |

### 7.4 生态“零插件”兼容分级方案

- **P0（`[MVP]` 必做）**：
  1. **后台一键导出**：`GET` 返回含 `public_base_url` 与 `<YOUR_API_TOKEN>` 占位符（或前端新建 Token 弹窗就地内存填充）；`POST` 支持可选当场签发最小权限（`upload`/`read`/`delete`）新 Token 一次性打包生成 **ShareX `.sxcu`**（`URL: "{json:data.url}"`、`ThumbnailURL: "{json:data.thumbnail_url}"`、`DeletionURL: "{json:data.deletion_url}"`、`FileFormName: "file"`；注：浏览器直接点开 `DeletionURL` 时走确认按钮页而非无确认 `GET` 删除）、**PicGo `web-uploader` JSON**、**uPic Custom 配置**。
  2. **同二进制 Typora CLI**：`xlmage upload <path1> <path2> ...`（读取 `~/.config/xlmage/cli.toml` 或环境变量 `XLMAGE_SERVER_URL` / `XLMAGE_TOKEN`），严格遵守 Typora 契约——**每成功一张按原顺序向 `stdout` 打印 1 行公网 URL**，一切进度/错误日志仅写 `stderr`，任一失败返回非零退出码。
- **P1（`[V1]` 特征门控）**：
  - `compat-smms`：默认挂载 `/compat/smms/api/v2/upload`（字段 `smfile`）与 `/compat/smms/api/v2/delete/:hash`。
  - `compat-lsky`：默认挂载 `/compat/lsky/api/v1/*`（对齐 Lsky 开源 V2，`data.links.url`）与 `/compat/lsky-pro/api/v2/*`（对齐 Lsky Pro+）。
  - *显式冲突警示*：若用户确需在根路径 `/` 兼容旧客户端，须在配置文件显式开启 `compat.mount_at_root = "lsky-v1"`（将接管根 `/api/v1/upload` 并提示与原生 API 格式差异，不可同时接管两者）。**上线前必测**：确认最新 PicGo（S.EE 迁移后）/ PicList / uPic 内置 SM.MS 驱动是否支持改写自定义 Base URL。
- **P2（`[V1]`/`[V2]`）**：`webdav-server` 特征暴露 `/dav/*`（`PROPFIND`/`GET`/`PUT`/`DELETE`，按相册/年月映射只读+上传目录），解锁 PicList 原生云端相册浏览与批量远程删除。

---

## 8. 前端架构设计（`askama 0.16.1` SSR + `Leptos 0.8` CSR）

### 8.1 公网直出 vs 管理端 SPA 严格切分

| 路由域 | 渲染方式 | JS / WASM 体积 | 核心职责与约束 |
| :--- | :--- | :--- | :--- |
| `/i/:short_id` | `askama 0.16.1` SSR | **0 KB** | 秒开原图 `<img>`、尺寸/文件名展示、一键复制按钮可用纯 HTML `<input>`（或可选 `<1KB` 极简脚本）；`<head>` 输出动态转义 `og:title`、`og:image`（缩略图/中图绝对 URL）、`og:image:width`/`height`、`twitter:card=summary_large_image` 与 `<link rel="alternate" type="application/json+oembed">` |
| `/s/:code` | `askama 0.16.1` SSR | **0 KB** | 公开/密码分享单图与相册网格（图片 `src` 统一走 `/s/:code/media/:short_id[/:variant]` 实时校验 `share_links` 有效性），未解锁仅输出密码表单，**严禁在 HTML 源码或 meta 中泄露目标图缩略图/文件名** |
| `/oembed`、`error.html` | Axum JSON / `askama` | **0 KB** | 严格同 `/i/` 可见性鉴权；私密/隔离/过期图返回 404 |
| `/admin/*` | **`Leptos 0.8` CSR**（`rust-embed`） | 长效缓存 WASM | 登录后工作台、批量上传器、瀑布流图库、相册、策略矩阵、设置、导出中心 |

*(注：选用 `askama 0.16.1` 主因为编译期强类型检查、默认 HTML 转义与模板可读性；若后续追求单文件内联无模板目录亦可等价替换 `maud 0.27.0`。)*

### 8.2 `Leptos 0.8` 管理端工程与上传器硬细节

1. **目录与构建**：`crates/xlmage-web` 使用 `Trunk.toml` 构建为静态 `dist/`，输出文件带内容哈希；服务端直接基于 **`rust-embed 8.14.0` 编写薄 Axum handler**（替代 `axum-embed 0.1.0`）实现精细控制：带哈希静态资产返回 `Cache-Control: public, max-age=31536000, immutable`、`index.html` 返回 `no-cache`，**且 `/admin/*` 下缺失的带扩展名资源（`.wasm`/`.js`/`.css`/字体等）必须返回 `404` 而非回退 `index.html`**；开发与 CI 编译启用 `--cfg=erase_components` 与 `wasm-opt`。
2. **组件库与国际化**：
   - `thaw`（`0.5.0-beta` 面向 Leptos 0.8；**PoC 阶段重点评估稳定性**，若 beta 阻碍关键组件则局部使用 Tailwind + 自封装轻量无头组件）。
   - `leptos_i18n 0.6.4`（首发 `zh-CN` / `en-US`，编译期校验翻译 key）。
3. **状态与安全**：
   - `leptos_router 0.8` 管理 `/admin/login`、`/admin/upload`、`/admin/library`、`/admin/albums`、`/admin/shares`、`/admin/strategies`、`/admin/groups`、`/admin/users`、`/admin/audit`、`/admin/jobs`、`/admin/exports`、`/admin/settings`（`[V1]` 加 `/admin/moderation`、`/admin/redemption`）。
   - 认证采用 `HttpOnly; SameSite=Lax; Secure` 会话 Cookie；所有变更类请求自动附带 `GET /api/v1/auth/me` 返回的 `X-CSRF-Token` 请求头，不在 `localStorage` 存长期会话密钥。
4. **上传器实现硬约束（规避已知 WASM/移动端硬坑）**：
   - **拖拽与粘贴**：监听 `DragEvent` / `ClipboardEvent` 收集 `File` 对象队列，支持批量排序与单张取消。
   - **上传进度条**：`fetch()` 不支持上传体进度，必须封装 **`XMLHttpRequest`（`xhr.upload.onprogress`）**。**严禁 `Closure::forget()`**——`Leptos 0.8` 下直接将 `!Send` 的 `Closure` 与 `XmlHttpRequest` 句柄存入 **`StoredValue::new_local`** 组件级队列，在 `onload`/`onerror`/`onabort`/组件销毁时显式移除事件监听并 drop，防止长期驻留工作台内存泄漏。
   - **客户端预压缩（零 WASM 膨胀）**：优先经独立 JS/Worker 胶水调用浏览器原生 **`createImageBitmap` + `OffscreenCanvas`**（可选开关，默认关闭避免破坏原图画质）；**严禁把 Rust `image` crate 编译进首屏主包**。每处理完一张强制调用 **`bitmap.close()`**，且前台预处理并发限制 **`≤ 2`**，避开 iOS Safari/WKWebView **~150–300 MB** 内存杀进程红线。
   - **单线程 `blake3` 秒传预检**：拆分为独立小 crate（如 `crates/xlmage-hasher-wasm`），经 `Trunk` 的 `data-trunk rel="rust" data-type="worker"`（或独立 `wasm-pack --target web` 构建步骤）产出独立 Worker 资源（仅数十 KB 级），**严禁误打入 `/admin` 主 WASM 包**；仅在策略未改变字节且开启“秒传预检”时懒加载调用 `/api/v1/upload/precheck`；**禁用 `SharedArrayBuffer` / Rayon 多线程 WASM**，配合后端绝不下发 COOP/COEP。

### 8.3 包体积预算（参考目标，待 PoC 实测）

| 产物 | 目标预算（Brotli/Gzip） | 优化手段 |
| :--- | :--- | :--- |
| 公网看图页 `/i/:short_id` | HTML `< 10 KB`，**0 KB JS/WASM** | `askama` 静态内联极简 CSS |
| `/admin` 首屏 WASM 主包 | 目标 `≤ 450 KB gzip`（告警阈值 `700 KB`） | `opt-level = "z"`、`lto`、`wasm-opt -Oz`、不引 `image` crate |
| 懒加载 `blake3` Worker | `< 80 KB gzip` | 独立最小 crate 编译 |
| Tailwind CSS | `< 25 KB gzip` | 按模板路径 tree-shake |

### 8.4 核心管理界面线框与交互清单

```text
┌─────────────────────────────────────────────────────────────────────────┐
│ xlmage   [全局搜索 Ctrl/⌘+K]                    [语言] [主题] [用户 ▾] │
├──────────────┬──────────────────────────────────────────────────────────┤
│ ▸ 上传工作台 │  [拖拽 / Ctrl+V 粘贴 / 选择文件]   策略:[R2主桶 ▾]      │
│ ▸ 图库瀑布流 │  相册:[未归档 ▾]  可见性:[公开 ▾]  过期:[永久 ▾]        │
│ ▸ 相册管理   │  [ ] 上传前压缩(原生Canvas)  [ ] 仅秒传预检(blake3)      │
│ ▸ 分享链接   │  ──────────────────────────────────────────────────────  │
│ ▸ 客户端导出 │  • demo.png  [████████░░ 80%]  [取消]                   │
│ ▸ 存储策略   │  • logo.jpg  [完成 · 秒传]  [URL] [MD] [HTML] [BB] [QR] │
│ ▸ 角色组绑定 │                                                          │
│ ▸ 用户/Token │  输出模板：[默认 Markdown ▾]  一键复制全部链接           │
│ ▸ 审核隔离*  │  (* [V1] 启用审核插件后显示，避免空置死菜单)            │
│ ▸ 任务/审计  │                                                          │
│ ▸ 系统设置   │                                                          │
└──────────────┴──────────────────────────────────────────────────────────┘
```

- **必备 UX**：瀑布流视图支持框选/多选批量移动与删除、`Ctrl/⌘+K` 命令面板检索设置项与跳转、输出格式支持自定义占位符模板（`{url}` / `{filename}` / `{markdown}` / `{html}` / `{bbcode}`）并支持一键生成链接二维码。
- **零死菜单原则**：未启用 `[V1]` 功能（审核隔离、扩容码、URL 转存）的页面与开关由编译 feature + 后端能力接口下发动态隐藏。

---

## 9. 安全威胁模型与纵深防御矩阵

| 威胁与真实竞品前车之鉴 | xlmage 防御控制点 | 自动化回归测试断言 |
| :--- | :--- | :--- |
| **路径穿越 / 任意文件覆盖删除**<br>（Hellohao `CVE-2026-145831`、EasyImages `v2.8.7` 修复项 `CVE-2026-117566`*待核 NVD*） | 永不用 `original_filename` 拼任何路径；临时文件/对象 Key 均由 UUID/ULID + 魔数后缀生成；Local 存储经 `opendal` 根目录严格约束 | 上传文件名为 `../../etc/passwd.png` 及 `%2e%2e%2f` 变体，断言临时目录与对象 Key 均不含 `..` 且落盘位置未逃逸 |
| **硬编码密钥 & 密码进 Token**<br>（Hellohao `JWTUtil.java`、Base64 密码 `YWRtaW4=`） | 密码强用 **Argon2id**（随机盐）；`master_key` 启动时从 env/密钥文件加载（缺失且生产模式拒绝启动）；`sessions`/`api_tokens`/`delete_token` 均用 256-bit CSPRNG 不透明随机令牌，DB 统一存 **SHA-256 hex** 哈希（与图片内容 `BLAKE3` 职责分离） | 扫描二进制与源码零默认私钥；断言 DB `password_hash` 必为 `$argon2id$`、禁用用户/改密后旧 Session 立即失效且 Token 查询接口永不回显明文 |
| **未登录 / 越权删图**<br>（Hellohao `/deleImagesByUid` `if (null != user)` 漏检） | 所有写/删路由挂载显式 Extractor（`AuthenticatedUser` / `AdminUser`），默认拒绝；资源查询 SQL 强制带 `AND owner_id = ?`（除非 `role == 'admin'`） | 未登录、普通用户 B 分别尝试删除/修改用户 A 的 `short_id`、`album`、`share`、`token`，全部断言 `401`/`403`/`404` |
| **私密图经缩略图 / oEmbed / 缓存泄露**<br>（Chevereto `GHSA-63v3-87wv-724j`） | `/i/`、`/r/`（含 `thumb`/`medium`）、`/oembed`、`/s/` 共用同一 `authorize_image_read()` 守卫；`moka` 缓存绝不缓存“已鉴权响应体”给匿名者 | 创建 `private` 图片与 `quarantined` 图片，断言匿名访问原图、缩略图、`/oembed` 均返 `404` 且无文件名/尺寸泄露 |
| **URL 抓取 SSRF & IPv6 Teredo 绕过**<br>（Chevereto `CVE-2026-104796` `PR:H`、`GHSA-2gf7-wwrr-gx2r` `2001::/32`） | `[V1]` 默认关闭；连接层绑定校验解析后 IP（禁 `127/8`、`10/8`、`169.254/16`、`::1`、`::ffff:127.0.0.1`、`fc00::/7`、`fe80::/10`、`2002::/16`、**`2001::/32`** 等）；禁用自动重定向并逐跳复检 | 构造指向 `127.0.0.1`、`169.254.169.254`、`[::ffff:127.0.0.1]`、`[2001:0000:...]` 及 `302 -> http://127.0.0.1` 的 URL，断言全部 `422 ssrf_blocked` 且未发出内网请求 |
| **伪造 MIME & SVG 存储型 XSS**<br>（Chevereto `v4.5.8` 修复信任客户端 MIME；EasyImages/Hellohao 放行 SVG） | 忽略上传请求声明的 `Content-Type`，强制 Magic Bytes 探测；默认拒收 `image/svg+xml`；允许时强加 `Content-Disposition: attachment` + CSP `sandbox`；S3/代理全路径回写探测出的真实 `Content-Type` | 上传伪装成 `image/png` 的 HTML/SVG 载荷，断言被 `415` 拒绝；显式开 SVG 后断言响应带 `attachment` 与 `nosniff` |
| **解压炸弹 / 并发 OOM / CPU 炸弹**<br>（Lsky PHP GD/Imagick OOM；动态缩放打爆 CPU） | `image::Limits` + 读头检像素阈值 + 全局 `DecodeSemaphore`；`[V1]` 动态缩放强制预设白名单或 HMAC-SHA256 签名 | 上传 60000×60000 构造炸弹 PNG，断言快速返 `422 image_limit_exceeded` 且 RSS 平稳 |
| **跨租户去重侧信道 & 客户端伪造哈希** | `uq_storage_objects_dedup` 严格限定 `owner_id` 非空且单用户内；客户端预检哈希仅优化传输，服务端落盘强制重算 `blake3` | 用户 A 上传 X 后，用户 B 调用 `precheck(blake3(X))` 断言返回 `hit: false`；伪造哈希上传时断言入库为真实字节哈希 |
| **GET 删除误触 & CSRF** | 管理台 Cookie `SameSite=Lax; HttpOnly; Secure` + 写操作强制 `X-CSRF-Token`；主 API 删除仅 `DELETE` | 无 CSRF 头 POST/DELETE 管理接口断言 `403 csrf_invalid` |
| **反代头伪造 / HTTPS 混用** | 显式 `public_base_url` + `trusted_proxies` 白名单校验 | 非白名单来源伪造 `X-Forwarded-For: 1.2.3.4` 与 `X-Forwarded-Proto: http`，断言被忽略 |

---

## 10. 配置项、密钥管理与部署架构

### 10.1 `xlmage.toml` 参考配置（支持 `XLMAGE__*` 环境变量覆盖）

```toml
[server]
bind = "0.0.0.0:8080"
public_base_url = "https://img.example.com"     # 必填：生产模式缺失拒绝启动
trusted_proxies = ["127.0.0.1/32", "10.0.0.0/8"]
global_max_body_bytes = 52428800                # 50 MiB（覆盖 Axum 默认 2 MiB）
request_timeout_secs = 60

[security]
# 至少 32 字节 Base64，建议通过 XLMAGE__SECURITY__MASTER_KEY_FILE 或 env 注入
# 经 HKDF 派生出策略加密键（ChaCha20-Poly1305）与动态缩放/临时链接 HMAC 键
master_key_file = "/data/master.key"
allow_registration = false                      # 默认关闭开放注册
allow_url_fetch = false                         # [V1] 默认关闭远程 URL 抓取
allow_svg_upload = false                        # 默认禁传 SVG
secure_cookies = true                           # 仅本地 http 调试设 false

[database]
url = "sqlite:///data/xlmage.db?mode=rwc"       # PG 示例: "postgres://user:pass@postgres:5432/xlmage"
max_connections = 8

[media]
temp_dir = "/data/tmp"
decode_concurrency = 2                          # 并发解码信号量上限
max_image_pixels = 50000000                     # 50 MP 防解压炸弹
thumb_max_px = 400
medium_max_px = 1280

[cache]
memory_max_bytes = 67108864                     # moka 64 MiB

[worker]
enabled = true
concurrency = 2
ttl_sweep_interval_secs = 60

[compat]
# [V1] 可选，默认全关
smms_enabled = false
lsky_enabled = false
mount_at_root = "none"                          # "none" | "lsky-v1" | "smms-v2"（慎用，会接管对应主路径）

[telemetry]
log_level = "info"
log_format = "json"                             # "json" | "pretty"
metrics_enabled = false                         # [V1]
metrics_bind = "127.0.0.1:9090"                 # [V1] 默认仅绑定独立内网端口，避免与公网路由混用
```

### 10.2 首次启动初始化向导

1. 首次启动若无管理员且未配置 `master_key`：`xlmage keygen` 生成随机 32 字节密钥；`serve` 模式在首次无管理员时仅输出一次性 CSPRNG 初始化令牌至日志（20 分钟有效），访问 `/admin/setup?token=...` 创建管理员、配置默认本地存储策略与确认 `public_base_url`（亦可纯 CLI `xlmage init --admin-email ...` 无头自动化部署）。
2. 初始化完成后**默认保持**：游客上传关闭（`role_groups[0].can_upload = false`）、开放注册关闭、URL 抓取关闭、SVG 禁传。
3. 密钥轮换预留：`storage_strategies.key_version` 支持后续平滑重加密旧密钥数据。
4. 令牌哈希与吊销约定：`sessions`、`api_tokens`、`delete_token` 均采用 256-bit CSPRNG 不透明随机令牌并在 DB 统一存 **SHA-256 hex**（`blake3` 专用于图片内容哈希）；禁用用户或修改密码时同事务删除其全部 `sessions` 并立即驱逐 `moka` 缓存。

### 10.3 分层镜像与 Docker Compose 模板

| 镜像变体 | 基础镜像与构建 | 阶段 | 目标体积与适用场景 |
| :--- | :--- | :---: | :--- |
| **`minimal`（默认）** | `x86_64/aarch64-unknown-linux-musl` + `mimalloc` → `scratch` / `alpine` | `[MVP]` | 参考 ~15–35 MB 级（待 PoC 实测）；轻量 VPS、NAS、单机开箱即用 |
| **`full`** | Debian slim / Ubuntu **glibc** + 动态链接 **`libvips`**（`--features vips`），**避开 Alpine musl** | `[V2]` | 参考 ~100–200 MB+；高并发 4K/8K 大图与 JXL/AVIF 专业图库 |
| **`nsfw-sidecar`** | Debian/Ubuntu + `ort 2.0.0-rc.15`（`load-dynamic`）+ 外置 `.so` 与 ONNX 模型 | `[V2]` | 独立容器内网调用，不污染主镜像体积 |

**SQLite 单容器开箱即用（`deploy/compose.sqlite.yml`）：**
```yaml
services:
  xlmage:
    image: ghcr.io/<org>/xlmage:minimal
    restart: unless-stopped
    ports:
      - "127.0.0.1:8080:8080"
    environment:
      XLMAGE__SERVER__PUBLIC_BASE_URL: "https://img.example.com"
      XLMAGE__DATABASE__URL: "sqlite:///data/xlmage.db?mode=rwc"
      XLMAGE__SECURITY__MASTER_KEY_FILE: "/data/master.key"
    volumes:
      - ./data:/data
    read_only: true
    tmpfs:
      - /tmp
    security_opt:
      - no-new-privileges:true
```

**PostgreSQL 生产部署（`deploy/compose.postgres.yml`）：**
```yaml
services:
  postgres:
    image: postgres:17-alpine
    restart: unless-stopped
    environment:
      POSTGRES_DB: xlmage
      POSTGRES_USER: xlmage
      POSTGRES_PASSWORD_FILE: /run/secrets/pg_password
    volumes:
      - pgdata:/var/lib/postgresql/data
    secrets:
      - pg_password
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U xlmage -d xlmage"]
      interval: 5s
      timeout: 3s
      retries: 10

  xlmage:
    image: ghcr.io/<org>/xlmage:minimal
    restart: unless-stopped
    depends_on:
      postgres:
        condition: service_healthy
    ports:
      - "127.0.0.1:8080:8080"
    environment:
      XLMAGE__SERVER__PUBLIC_BASE_URL: "https://img.example.com"
      # 从同目录 .env 提供 PG_PASS（务必与 ./secrets/pg_password.txt 一致）；
      # 或在 xlmage-bin 中支持 XLMAGE__DATABASE__PASSWORD_FILE 直接挂载 docker secret。
      XLMAGE__DATABASE__URL: "postgres://xlmage:${PG_PASS}@postgres:5432/xlmage"
      XLMAGE__SECURITY__MASTER_KEY_FILE: "/data/master.key"
    volumes:
      - ./data:/data
    security_opt:
      - no-new-privileges:true

volumes:
  pgdata:
secrets:
  pg_password:
    file: ./secrets/pg_password.txt
```

### 10.4 反向代理配置示例

**Nginx：**
```nginx
server {
    listen 443 ssl http2;
    server_name img.example.com;

    client_max_body_size 60m;          # 略大于 global_max_body_bytes
    proxy_request_buffering off;       # 流式透传上传至 Axum
    proxy_read_timeout 120s;
    proxy_send_timeout 120s;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        # 注意：不要添加 COOP / COEP 头！
    }
}
```

**Caddy：**
```caddyfile
img.example.com {
    request_body {
        max_size 60MB
    }
    reverse_proxy 127.0.0.1:8080
}
```

---

## 11. 可观测性、测试策略与 PoC 验收标准

### 11.1 日志与监控

- **结构化日志（`tracing`）**：每次请求注入 `trace_id`（ULID）；**脱敏黑名单**严禁打印：`Authorization`、`X-API-Key`、`Cookie`、`password`、`master_key`、`config_enc` 解密值、以及 `/r/...` / `/by-token/...` 的完整签名参数与删除令牌。
- **探针**：`GET /healthz`（进程存活，永远快速 200）；`GET /readyz`（执行 `SELECT 1` 验证 DB 连接池就绪，异常返 503）。
- **`[V1]` Prometheus `/metrics`**：默认关闭且建议仅绑内网；暴露 `xlmage_uploads_total{status,strategy_id}`、`xlmage_upload_bytes_total`、`xlmage_upload_duration_seconds`、`xlmage_decode_queue_inflight`、`xlmage_jobs_pending{job_type}`、`xlmage_storage_errors_total{driver}`（禁用 `short_id`/`user_id`/`ip` 作为 label 防基数爆炸）。

### 11.2 分层测试策略

1. **单元测试**：短 ID 熵与格式、魔数/动图检测（APNG `acTL`、WebP `RIFF/ANIM`、GIF）、Key 模板白名单、AEAD 加解密、HKDF 子密钥域分离、`SSRF` 全网段拦截表。
2. **双库集成测试（CI 矩阵）**：同一套契约测试集分别在 **SQLite（临时文件 WAL）** 与 **PostgreSQL（测试容器）** 上跑通全部迁移、原子去重竞争、`ref_count` 归零删除、任务租约抢占与恢复、分享密码与 `id = 0` 游客组约束。
3. **安全回归套件**：第 9 章表格全部断言逐条自动化（含路径穿越、越权、私密图 oEmbed、伪造 MIME、SVG 头、炸弹图、SSRF Teredo `2001::/32` 与重定向跳转）。
4. **客户端联调 E2E**：导入导出后的 `.sxcu`、以 Typora CLI 契约检验 `stdout` 仅含 URL 且行号严格对齐输入参数顺序、验证公网 `/i/:short_id` HTML 零 `<script>` 且含合法 OG 标签。

### 11.3 开工前 5 项 PoC 基准（Go / No-Go 验收表）

> 严格对应前期调研报告待实测边界，全部通过或拍板替代方案后再全面铺开功能开发：

| # | PoC 验证项 | 实测方式 | Go（通过）标准 | 未通过时的预案 |
| :-: | :--- | :--- | :--- | :--- |
| 1 | **`musl` 单二进制体积与 10 并发 12MP 内存峰值** | `x86_64-unknown-linux-musl` + `mimalloc` + `opt-level="z"` + `lto` 编译最小组合（`axum + opendal + sqlx + image + zenwebp + rust-embed`）；压测 10 并发 12MP JPEG 缩放 | 镜像压缩体积与 RSS 峰值可控、无 OOM 与严重内存碎片 | 调低默认 `decode_concurrency`（如 `1`），或 `full` 变体提前引入 `libvips` |
| 2 | **`zenwebp 0.5.0` 生产稳定性** | 用畸形图片 Fuzz/回归集 + 动画 WebP 样本对比 `webpx`（`libwebp`）压缩率、耗时与崩溃率 | 零 panic/UB、压缩率与速度达到可接受基线 | 以 `webpx`（C 依赖）作为可选 feature 回退，默认透传复杂 WebP |
| 3 | **单一 Workspace 锁依赖兼容性** | 验证 `rust 1.94+` 下 `sqlx 0.9.1` + `axum 0.8.9` + `tower-http 0.7.1` + `utoipa 6.0.0` + `leptos 0.8.x` + **`thaw 0.5.0-beta`** + `leptos_i18n 0.6.4` 无版本冲突 | `cargo check` 与 `trunk build` 全绿 | 若 `thaw` beta 阻塞则改 Tailwind + 轻量自封装组件；若工具链 `< 1.94` 则 `sqlx` 回退 `0.8.x` |
| 4 | **`opendal 0.60.0` 多云细粒度能力矩阵** | 实测 Local / R2 / OSS / COS / 七牛 Kodo（S3 兼容）下 `presign_write`、自定义域名、分片上传、CORS 与 `Content-Type`/`Cache-Control` 透传（及 `services-sftp` 对 `musl` 交叉编译影响） | 全目标流式写入与 `Content-Type` 透传正确，七牛兼容边界写入用户文档 | 针对某家 SDK 特异行为在 `xlmage-storage` 加轻量适配分支 |
| 5 | **移动端 WebView 与 WASM 兼容** | 低配 iOS Safari / 微信内置浏览器实测 `OffscreenCanvas` 缩放 + 单线程 `blake3` WASM Worker + 加载第三方无 CORS 头外链图 | 无外链裂图（无 COOP/COEP）、并发上传不触发页面 OOM 重载 | 默认关闭客户端预压缩或将并发降为 `1`（串行） |

---

## 12. 分阶段实施计划（MVP → V1 → V2）

| 里程碑 | 核心任务与交付物 | 依赖前置 | 退出验收口径 |
| :--- | :--- | :--- | :--- |
| **M0：PoC 验证与脚手架** | 确认开源协议（TBD）、建 Workspace、跑通第 11.3 节 5 项 PoC、固化 `Cargo.lock` 与 CI 矩阵（`sqlite` + `postgres`） | 本文档审阅通过 | 5 项 PoC 均有实测报告与 Go/替代结论 |
| **M1：核心领域与双库底座** | `xlmage-shared` / `xlmage-core` / `xlmage-db`（`0001_mvp_init.sql` 双库迁移、`Repository` 双实现、`RoleGroup id=0` 种子、Argon2id、AEAD 凭据加密、`sessions`/`api_tokens`） | M0 | 双库集成测试全绿；`xlmage keygen` 与初始化向导可跑通 |
| **M2：存储与上传/处理流水线** | `xlmage-storage`（`opendal 0.60` 注册表 + Local/S3/R2/OSS/COS）+ `xlmage-media`（魔数/动图/`Limits`/信号量/`fast_image_resize`/`zenwebp`/EXIF）+ 6.1 上传流水线 + `jobs` Worker + TTL 清理 + 引用计数物理删 | M1 | 上传/去重/TTL/删除并发压测与畸形图/炸弹图测试全绿 |
| **M3：API、直出页与 P0 生态** | `axum 0.8` 路由、RFC 9457、`utoipa 6.0` OpenAPI、`askama` 看图页/分享页/oEmbed、分发网关、安全回归套件、导出 `.sxcu`/PicGo/uPic、`xlmage upload` CLI（Typora） | M2 | ShareX 与 Typora 真实端到端上传/删除跑通；第 9 章 MVP 安全回归全绿 |
| **M4：`Leptos 0.8` `/admin` 与 MVP 发布** | `xlmage-web`（登录、上传器［XHR 进度 + `OffscreenCanvas` + `blake3` Worker］、瀑布流、相册、分享、策略×组矩阵、导出中心、`Ctrl/⌘+K`、i18n）+ `rust-embed` 单二进制 + `minimal` Docker 镜像与文档 | M3 | 移动端/桌面端无裂图、无内存泄漏、单容器 SQLite 与 PG Compose 双验证上线（**MVP v0.1**） |
| **V1（v0.5 治理与扩展）** | 单用户配额与扩容码、周/月限速、IP 封禁、2FA (TOTP)、分片上传、容量自动溢出与媒体分流、URL 转存（完整 SSRF）、动态缩放签名与 Referer 防盗链、OBS/USS/WebDAV/FTP/SFTP、`apalis 1.3` 评估、`ravif` AVIF、`image_hasher` pHash、`foyer` 混合缓存、审核 Trait + 隔离队列、P1 `compat-smms`/`compat-lsky`（测通改域名后）、P2 WebDAV、`--dry-run` Bulk Importer、`/metrics`；按社区需求可选启用 **`mysql` feature** 与 **MySQL 8.0+ / MariaDB 双 CI 矩阵** | M4 | 全量新增安全/SSRF/配额回归通过；升级迁移平滑无损 |
| **V2（v1.0 高并发与可选模块）** | `full` 变体（Debian/Ubuntu glibc + `libvips`）、`nsfw-sidecar`（`ort 2.0.0-rc.15` `load-dynamic`）、OAuth2/OIDC/Passkeys、可选 FFmpeg 视频预览、可选标签/探索模块（默认关） | V1 | 三档镜像独立构建与基准测试达标 |

---

## 附录：设计引用的主要核验来源

- `axum 0.8` / `tower-http 0.7`：https://crates.io/crates/axum ｜ https://crates.io/crates/tower-http
- `opendal 0.60.0`（含 Issue #2640 七牛 Kodo 边界）：https://github.com/apache/opendal/releases/tag/v0.60.0 ｜ https://opendal.apache.org/services/
- `sqlx 0.9` / `image` / `fast_image_resize` / `zenwebp` / `kamadak-exif` / `ravif` / `vips`：https://crates.io/crates/sqlx ｜ https://crates.io/crates/image ｜ https://crates.io/crates/fast_image_resize ｜ https://github.com/imazen/zenwebp ｜ https://crates.io/crates/kamadak-exif ｜ https://crates.io/crates/ravif ｜ https://docs.rs/vips
- `blake3` / `image_hasher` / `apalis` / `moka` / `foyer` / `utoipa` / `ort` / `askama` / `maud`：https://crates.io/crates/blake3 ｜ https://crates.io/crates/image_hasher ｜ https://crates.io/crates/apalis ｜ https://github.com/moka-rs/moka ｜ https://crates.io/crates/foyer ｜ https://crates.io/crates/utoipa ｜ https://crates.io/crates/ort ｜ https://crates.io/crates/askama ｜ https://crates.io/crates/maud
- `leptos 0.8` / `leptos_i18n` / `thaw` / Web API：https://crates.io/crates/leptos ｜ https://crates.io/crates/leptos_i18n ｜ https://crates.io/crates/thaw ｜ https://developer.mozilla.org/en-US/docs/Web/API/OffscreenCanvas ｜ https://developer.mozilla.org/en-US/docs/Web/API/crossOriginIsolated
- 安全教训基准：https://nvd.nist.gov/vuln/detail/CVE-2026-145831 ｜ https://www.vulncheck.com/advisories/chevereto-before-ssrf-via-image-uploadtowebsite ｜ https://github.com/chevereto/chevereto/releases/tag/5.0.1 ｜ https://github.com/chevereto/chevereto/releases/tag/4.5.8
