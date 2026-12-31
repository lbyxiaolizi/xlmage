# 配置参考

`xlmage` 的配置分为两部分：

1. **启动期静态配置**：通过 `xlmage.toml` 与 `XLMAGE__*` 环境变量加载，决定监听地址、公网 URL、数据库、主密钥、媒体与缓存限额、后台任务及日志行为。
2. **运行时动态策略**：存储在数据库中的 `settings`（站点开关）与 `role_groups`（上传配额、速率、格式与处理策略），通过 `/admin` 或管理 API 实时生效。

## 加载顺序与环境变量规则

1. **默认值**：未提供配置文件时使用代码内置默认配置。
2. **TOML 文件**：通过 `xlmage serve --config <path>`（或 `xlmage migrate --config <path>`）读取。
3. **环境变量覆盖**：格式为 `XLMAGE__<SECTION>__<KEY>`（全大写、双下划线分隔），优先级高于 TOML 文件。
   - 布尔值接受 `true`/`1`/`yes`/`on` 与 `false`/`0`/`no`/`off`（大小写不敏感）。
   - `XLMAGE__SERVER__TRUSTED_PROXIES` 按**英文逗号分隔的 CIDR 字符串**解析（例如 `127.0.0.1/32,10.0.0.0/8`），**不要**传 JSON 数组格式。
   - 未知的 `XLMAGE__*` 变量会被忽略。
4. **规范化与校验**：启动时会规范化 `server.public_base_url` 并执行严格校验；任一不变量失败都会拒绝启动。

> **主密钥加载优先级**：若同时配置了 `security.master_key` 与 `security.master_key_file`，当前实现优先读取内联 `security.master_key`；未设置时才读取 `security.master_key_file` 文件内容。生产环境建议只配置其中之一，并优先使用权限 `0600` 的密钥文件或安全注入的环境变量。

## 静态配置全量参考

### `[server]`

| 配置项 | 环境变量 | 类型 | 默认值 | 校验规则与说明 |
| :--- | :--- | :--- | :--- | :--- |
| `bind` | `XLMAGE__SERVER__BIND` | `string` | `"0.0.0.0:8080"` | 不可为空 |
| `public_base_url` | `XLMAGE__SERVER__PUBLIC_BASE_URL` | `string` | `""`（必填） | 启动时**必填**且必须为合法 `http(s)` URL；所有对外直链、缩略图 URL、`og:image`、oEmbed、导出配置均以此为唯一来源，不盲信 `Host` 或 `X-Forwarded-Proto` |
| `trusted_proxies` | `XLMAGE__SERVER__TRUSTED_PROXIES` | `string[]`（Env 为逗号分隔） | `["127.0.0.1/32", "10.0.0.0/8"]` | 合法 CIDR 列表；仅当 TCP 对端 IP 命中白名单时才信任代理转发头获取真实客户端 IP |
| `global_max_body_bytes` | `XLMAGE__SERVER__GLOBAL_MAX_BODY_BYTES` | `u64` | `52428800`（50 MiB） | 必须 `> 0`；前置反代的请求体上限应略大于此值（推荐 `60m` / `60MB`） |
| `request_timeout_secs` | `XLMAGE__SERVER__REQUEST_TIMEOUT_SECS` | `u64` | `60` | 必须 `> 0` |
| `max_in_flight_requests` | `XLMAGE__SERVER__MAX_IN_FLIGHT_REQUESTS` | `usize` | `1024` | 全局在途 HTTP 请求上限；饱和时非探针请求快速返回 `503` + `Retry-After: 1`（`/healthz`、`/readyz` 始终豁免）；设 `0` 表示不限制 |

### `[security]`

| 配置项 | 环境变量 | 类型 | 默认值 | 校验规则与说明 |
| :--- | :--- | :--- | :--- | :--- |
| `master_key` | `XLMAGE__SECURITY__MASTER_KEY` | `Option<string>` | `None` | Base64 编码，解码后至少 `32` 字节；Debug 日志中自动脱敏为 `[REDACTED]` |
| `master_key_file` | `XLMAGE__SECURITY__MASTER_KEY_FILE` | `Option<path>` | `None` | 包含 Base64 主密钥的文件路径（推荐 `chmod 600`）；`serve` 启动时 `master_key` 与 `master_key_file` 至少须提供一项 |
| `allow_registration` | `XLMAGE__SECURITY__ALLOW_REGISTRATION` | `bool` | `false` | 初始/回退注册开关；初始化后以数据库 `settings` 中的运行时设置为准 |
| `allow_svg_upload` | `XLMAGE__SECURITY__ALLOW_SVG_UPLOAD` | `bool` | `false` | 初始/全局 SVG 上传总开关；为 `false` 时，角色组策略不允许加入 `image/svg+xml` |
| `secure_cookies` | `XLMAGE__SECURITY__SECURE_COOKIES` | `bool` | `true` | 会话 Cookie 是否附带 `Secure` 属性；仅在本地纯 HTTP 调试时设为 `false` |
| `allow_url_fetch` | `XLMAGE__SECURITY__ALLOW_URL_FETCH` | `bool` | `false` | **已生效（默认关闭）**：远程 URL 抓取静态总开关；须同时开启后台系统设置中的 `allow_url_fetch`，`POST /api/v1/upload/from-url` 才会放行（双开关防御） |

### `[database]`

| 配置项 | 环境变量 | 类型 | 默认值 | 校验规则与说明 |
| :--- | :--- | :--- | :--- | :--- |
| `url` | `XLMAGE__DATABASE__URL` | `string` | `"sqlite:///data/xlmage.db?mode=rwc"` | 必须以 `sqlite:`、`postgres://` 或 `postgresql://` 开头；SQLite 自动启用读写分离连接池、`WAL` 与 `foreign_keys` |
| `max_connections` | `XLMAGE__DATABASE__MAX_CONNECTIONS` | `u32` | `8` | 必须 `>= 1` |

### `[media]`

| 配置项 | 环境变量 | 类型 | 默认值 | 校验规则与说明 |
| :--- | :--- | :--- | :--- | :--- |
| `temp_dir` | `XLMAGE__MEDIA__TEMP_DIR` | `path` | `"/data/tmp"` | 上传超过 `4 MiB` 时溢写临时文件的目录；建议与本地存储根目录位于同一文件系统/挂载卷，避免跨卷 `EXDEV` 与额外拷贝 |
| `decode_concurrency` | `XLMAGE__MEDIA__DECODE_CONCURRENCY` | `usize` | `2` | 必须 `>= 1`；全局并发解码信号量上限，低内存主机建议设为 `1` |
| `max_image_pixels` | `XLMAGE__MEDIA__MAX_IMAGE_PIXELS` | `u64` | `50000000`（50 MP） | 必须 `> 0`；防解压炸弹像素上限 |
| `thumb_max_px` | `XLMAGE__MEDIA__THUMB_MAX_PX` | `u32` | `400` | 必须 `> 0` 且 `<= medium_max_px` |
| `medium_max_px` | `XLMAGE__MEDIA__MEDIUM_MAX_PX` | `u32` | `1280` | 必须 `>= thumb_max_px` |

### `[cache]`

| 配置项 | 环境变量 | 类型 | 默认值 | 校验规则与说明 |
| :--- | :--- | :--- | :--- | :--- |
| `memory_max_bytes` | `XLMAGE__CACHE__MEMORY_MAX_BYTES` | `u64` | `67108864`（64 MiB） | 进程内 `moka` 热缓存预算（仅公开且 `<= 512 KiB` 的媒体对象可进入字节缓存） |

### `[worker]`

| 配置项 | 环境变量 | 类型 | 默认值 | 校验规则与说明 |
| :--- | :--- | :--- | :--- | :--- |
| `enabled` | `XLMAGE__WORKER__ENABLED` | `bool` | `true` | 是否启动进程内异步任务 Worker（变体生成、对象删除与 TTL 过期清理） |
| `concurrency` | `XLMAGE__WORKER__CONCURRENCY` | `usize` | `2` | `enabled = true` 时必须 `>= 1` |
| `ttl_sweep_interval_secs` | `XLMAGE__WORKER__TTL_SWEEP_INTERVAL_SECS` | `u64` | `60` | `enabled = true` 时必须 `> 0`；过期图片扫描间隔 |
| `delete_grace_period_secs` | `XLMAGE__WORKER__DELETE_GRACE_PERIOD_SECS` | `u64` | `3600` | 软删除宽限期（回收站可恢复窗口，秒）；设 `0` 则删除后立即入队物理对象清理 |

### `[telemetry]`

| 配置项 | 环境变量 | 类型 | 默认值 | 校验规则与说明 |
| :--- | :--- | :--- | :--- | :--- |
| `log_level` | `XLMAGE__TELEMETRY__LOG_LEVEL` | `string` | `"info"` | `tracing-subscriber` 过滤表达式；若进程设置了 `RUST_LOG`，优先级更高 |
| `log_format` | `XLMAGE__TELEMETRY__LOG_FORMAT` | `"json"` \| `"pretty"` | `"json"` | 输出至 `stderr` |
| `metrics_enabled` | `XLMAGE__TELEMETRY__METRICS_ENABLED` | `bool` | `false` | **已生效（默认关闭，无需额外 feature）**：开启后在独立监听器暴露 Prometheus `0.0.4` `/metrics`（含 `xlmage_http_in_flight_requests` 与 `xlmage_load_shed_rejections_total`）；公网主路由始终返回 `404` |
| `metrics_bind` | `XLMAGE__TELEMETRY__METRICS_BIND` | `string` | `"127.0.0.1:9090"` | **已生效**：独立指标监听地址，默认仅绑回环接口，严禁与公网主路由混用 |

### `[compat]`（可选生态兼容层，默认全关）

已内置编译，无需额外 Cargo feature，全部路由复用原生上传、统计与宽限期软删安全管线。

| 配置项 | 环境变量 | 类型 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- | :--- |
| `smms_enabled` | `XLMAGE__COMPAT__SMMS_ENABLED` | `bool` | `false` | 开启后挂载 `/compat/smms/api/v2/*` |
| `lsky_enabled` | `XLMAGE__COMPAT__LSKY_ENABLED` | `bool` | `false` | 开启后挂载 `/compat/lsky/api/v1/*` |
| `mount_at_root` | `XLMAGE__COMPAT__MOUNT_AT_ROOT` | `"none"` \| `"lsky-v1"` \| `"smms-v2"` | `"none"` | 将对应兼容层额外挂载到根路径；若对应 `*_enabled` 为 `false` 则忽略并打印告警 |

> **警告（`mount_at_root = "lsky-v1"`）**：启用且 `lsky_enabled = true` 时，服务端会用 Lsky Pro v1 处理器**原地替换** 4 个原生 `/api/v1` 路由（`POST /api/v1/tokens`、`POST /api/v1/upload`、`GET /api/v1/images`、`DELETE /api/v1/images/{short_id}`）并挂载 `GET /api/v1/profile`，这会导致原生 `/admin` SPA 的对应功能失效。推荐保持 `mount_at_root = "none"`，在客户端将基础地址设为 `https://<domain>/compat/lsky/api/v1`。
>
> `mount_at_root = "smms-v2"`（且 `smms_enabled = true`）会在 `/api/v2/*` 挂载 SM.MS 兼容路由，与原生 `/api/v1/*` 无冲突。

> 参考配置文件模板见 [deploy/xlmage.toml.example](../deploy/xlmage.toml.example)。

---

## 运行时动态策略（数据库）

### 系统设置（`settings`）

通过 `GET /api/v1/admin/settings` 与 `PUT /api/v1/admin/settings` 读写，公开安全子集通过 `GET /api/v1/settings/public` 暴露给前端门户：

| 字段 | 类型 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `site_name` | `string` | `"xlmage"` | 站点名称 |
| `site_description` | `Option<string>` | `null` | 站点简介 |
| `allow_registration` | `bool` | `false` | 是否允许自助注册 |
| `allow_svg_upload` | `bool` | `false` | 是否允许上传 SVG（启用后强制 `attachment` + `sandbox` CSP） |
| `allow_public_gallery` | `bool` | `true` | 是否开放 `/explore` 与 `GET /api/v1/public/images` |
| `openapi_enabled` | `bool` | `true` | 是否开放 `GET /api/v1/openapi.json` |
| `allow_url_fetch` | `bool` | `false` | 远程 URL 抓取运行时开关（**双门禁**：须与静态 `security.allow_url_fetch = true` 同时开启才会放行；`GET /api/v1/settings/public` 暴露该运行时值） |

### 角色组策略（`RoleGroupConfig`）

系统初始化时内置游客组（`id = 0`）与默认注册用户组（`id = 1`）。每个角色组可绑定一个或多个启用的存储策略（`PUT /api/v1/admin/groups/{id}/strategies`）。

| 字段 | 类型 | 游客组默认（`id = 0`） | 注册用户默认（`id = 1`） | 校验与说明 |
| :--- | :--- | :--- | :--- | :--- |
| `can_upload` | `bool` | `false` | `true` | 默认关闭游客上传 |
| `max_file_bytes` | `i64` | `5242880`（5 MiB） | `20971520`（20 MiB） | 必须 `> 0` 且 `<= server.global_max_body_bytes` |
| `allowed_mimes` | `string[]` | 默认常见位图列表 | 默认常见位图列表 | 不可为空；未开启 `allow_svg_upload` 时禁止包含 `image/svg+xml` |
| `max_concurrency` | `i32` | `1` | `3` | 必须 `>= 1`；单用户/游客并发上传许可数 |
| `rate_per_minute` | `i32` | `3` | `20` | 必须 `>= 0` |
| `rate_per_hour` | `i32` | `10` | `120` | 必须 `>= 0` |
| `rate_per_day` | `i32` | `30` | `500` | 必须 `>= 0` |
| `strip_exif` | `bool` | `true` | `true` | 扶正方向后剥离元数据（开启时视为“字节变更策略”，跳过免重传秒传） |
| `save_format` | `"original"` \| `"webp"` | `"original"` | `"original"` | 设为 `"webp"` 时视为“字节变更策略”，跳过免重传秒传 |
| `save_quality` | `u8` | `82` | `85` | 范围 `1..=100` |
