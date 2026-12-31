# 部署与运维指南

## 部署方式选择

| 场景 | 推荐方案 | 说明 |
| :--- | :--- | :--- |
| 个人 / 轻量 VPS | 单二进制 + SQLite + 本地磁盘 | 零外部依赖，内存占用低，维护最简单 |
| 中高并发 / 多实例 | Docker Compose + PostgreSQL + 对象存储 | 支持高并发写入与无状态水平扩展（媒体与上传临时目录走对象存储/本地卷） |

> **极简镜像与发布产物**：[deploy/Dockerfile.minimal](../deploy/Dockerfile.minimal)（三阶段 `musl` + `scratch`，非 root `65532:65532`，内置 `HEALTHCHECK`）已在 Linux 环境完成端到端构建与冒烟实测（**`10.3 MB` content / `29.4 MB` disk**，`29,386,990 B` 未压缩，覆盖 `SQLite` + `PostgreSQL` + `S3`/`R2`/`OSS`/`COS` + 内嵌 WASM）。仓库的 [.github/workflows/release.yml](../.github/workflows/release.yml) 在推送 `v*` 标签或手动触发时自动构建多架构二进制归档（`x86_64-unknown-linux-musl`、`aarch64-unknown-linux-musl`、`aarch64-apple-darwin` + `SHA256SUMS`）并向 GHCR 推送多架构镜像（`linux/amd64,linux/arm64`）。

---

## 方式一：单二进制裸机部署（推荐配合 `systemd`）

### 1. 准备目录与配置文件

建议将数据库、临时目录 `temp_dir` 与本地存储根目录放在**同一文件系统 / 挂载盘**下，避免上传落盘移动时触发跨设备 `EXDEV` 错误。

```bash
sudo useradd --system --home /var/lib/xlmage --shell /usr/sbin/nologin xlmage
sudo mkdir -p /var/lib/xlmage/data/tmp /var/lib/xlmage/data/storage /etc/xlmage
sudo chown -R xlmage:xlmage /var/lib/xlmage

# 生成默认配置与 256-bit master_key（文件权限 0600）
sudo -u xlmage /usr/local/bin/xlmage init --output /etc/xlmage/xlmage.toml
sudo chmod 600 /etc/xlmage/xlmage.toml
```

编辑 `/etc/xlmage/xlmage.toml`，确认至少修改以下项：
- `server.public_base_url`：设为真实对外访问地址（如 `"https://img.example.com"`）。
- `server.trusted_proxies`：仅保留前置反向代理的 IP/CIDR。
- `database.url`：`"sqlite:///var/lib/xlmage/data/xlmage.db?mode=rwc"`。
- `media.temp_dir`：`"/var/lib/xlmage/data/tmp"`。
- 若使用纯 HTTP 本地测试环境，将 `security.secure_cookies = false`；生产 HTTPS 必须保持 `true`。

### 2. 配置 `systemd` 服务

创建 `/etc/systemd/system/xlmage.service`：

```ini
[Unit]
Description=xlmage image hosting server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=xlmage
Group=xlmage
ExecStart=/usr/local/bin/xlmage serve --config /etc/xlmage/xlmage.toml
Restart=on-failure
RestartSec=3
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ReadWritePaths=/var/lib/xlmage
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
```

启动并查看首次初始化令牌：

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now xlmage
sudo journalctl -u xlmage -n 50
```

---

## 方式二：Docker Compose 部署

仓库在 [deploy/](../deploy/) 提供两套 Compose 模板：
- SQLite 单机：[deploy/compose.sqlite.yml](../deploy/compose.sqlite.yml)
- PostgreSQL 生产：[deploy/compose.postgres.yml](../deploy/compose.postgres.yml)

准备密钥与环境变量（以 `deploy/` 为工作目录）：

```bash
cd deploy
cp .env.example .env
mkdir -p ./data/tmp ./secrets
openssl rand -base64 32 > ./data/master.key
chmod 600 ./data/master.key
chown -R 65532:65532 ./data
```

若使用 `compose.postgres.yml`，还需生成数据库密码并确保 `.env` 中 `PG_PASS` 与 `./secrets/pg_password.txt` 一致：

```bash
openssl rand -hex 24 > ./secrets/pg_password.txt
chmod 600 ./secrets/pg_password.txt
```

> **提示**：编辑 `.env` 时，`XLMAGE__SERVER__TRUSTED_PROXIES` 应填写**逗号分隔 CIDR**（例如 `127.0.0.1/32,10.0.0.0/8,172.16.0.0/12`），而不是 JSON 数组。

启动服务：

```bash
docker compose -f compose.sqlite.yml up -d
# 或 PostgreSQL：
docker compose -f compose.postgres.yml up -d
```

---

## 反向代理配置（HTTPS 终止）

仓库提供了开箱参考模板：[deploy/nginx.conf.example](../deploy/nginx.conf.example) 与 [deploy/Caddyfile.example](../deploy/Caddyfile.example)。

部署反向代理时务必确认以下 4 点：
1. **请求体上限**：设置为略大于 `server.global_max_body_bytes`（默认 50 MiB，推荐 Nginx `client_max_body_size 60m;` / Caddy `max_size 60MB`）。
2. **流式透传**：关闭上传缓冲（Nginx `proxy_request_buffering off;`），避免大文件在反代与后端双重落盘。
3. **可信代理头**：正确透传 `X-Forwarded-For` 并确保反代所在网段已加入 `server.trusted_proxies`，否则限流与审计日志会记录为反代 IP。
4. **禁止注入 `COOP`/`COEP`**：不要添加 `Cross-Origin-Opener-Policy` 或 `Cross-Origin-Embedder-Policy`，否则浏览器会拦截来自第三方对象存储/CDN 的图片外链。

---

## 首次启动初始化

当数据库中尚无管理员账号时，服务启动会在日志（`stderr`）中打印一次性 `setup_token`。访问：

```text
https://img.example.com/admin/setup?token=<setup_token>
```

完成管理员账号创建与初始存储策略配置。初始化完成后，`/admin/setup` 与 `POST /api/v1/setup/init` 自动关闭。

---

## 多实例对象存储配置与热重载

可在 `/admin` 控制台（或 `/api/v1/admin/strategies`）配置多个存储实例并通过 `ArcSwap` 无锁热重载，无需重启服务。创建前可调用连通性测试接口探测后端能力（包括是否支持原生 `presign_get`）。

### 各驱动字段对照（`StorageDriverConfig`）

| 驱动 (`driver`) | 必填字段 | 可选字段 | 说明 |
| :--- | :--- | :--- | :--- |
| `local` | `root` | — | 本地目录路径；建议与 `media.temp_dir` 同卷 |
| `s3` | `bucket`, `region`, `access_key_id`, `secret_access_key` | `endpoint`, `root`, `session_token`, `path_style` | 兼容 AWS S3、MinIO、Backblaze B2 及七牛 Kodo 的 S3 兼容端点（MinIO 等通常需 `path_style: true`） |
| `r2` | `account_id`, `bucket`, `access_key_id`, `secret_access_key` | `jurisdiction`, `root` | Cloudflare R2 |
| `oss` | `bucket`, `endpoint`, `access_key_id`, `access_key_secret` | `root` | 阿里云 OSS |
| `cos` | `bucket`, `endpoint`, `secret_id`, `secret_key` | `root` | 腾讯云 COS |

通用策略选项：
- `public_url_base`：公开图片绑定的自定义域名或 CDN 地址（留空时统一回落至 `server.public_base_url + /r/{short_id}`）。
- `url_query_suffix`：拼接在公开 CDN URL 末尾的处理参数（如图片样式后缀）。
- `key_template`：对象路径模板（强制不包含原始文件名，防止路径穿越与特殊字符问题）。
- `is_enabled` / `is_default`：启用状态与默认策略标记。

> **安全边界**：私密图、分享受保护图及 SVG 文件**始终**经由应用网关代理流式返回，不会下发预签名重定向，确保权限撤销与 `sandbox` CSP / `attachment` 响应头始终生效。
>
> **预签名直传（`presign_put`）浏览器端要求**：若未来或自定义前端直接从浏览器向 S3 / R2 / OSS / COS 执行预签名 `PUT`，必须在对应存储桶配置允许来源站点的 **CORS**（允许 `PUT` 与 `Content-Type` / `Cache-Control` 等签名请求头），并将目标对象存储域名加入前端响应的 CSP `connect-src` 白名单（当前内嵌静态资源的 `ADMIN_CSP` 默认为 `connect-src 'self'`）。纯服务端/CLI 客户端调用无此限制。

---

## 运维操作

### 高并发调优

- **全局过载保护**：默认 `server.max_in_flight_requests = 1024`（`0` 关闭），饱和时快速返回 `503` + `Retry-After: 1`，并始终豁免 `/healthz` 与 `/readyz` 存活/就绪探针。
- **全链路单飞合并**：图片元数据、缩略图就绪状态（含 2 秒待生成负缓存）、角色组策略绑定、系统设置、会话/令牌鉴权、渲染后首页及公开小对象均在进程内合并并发冷启动回源，避免缓存击穿；令牌 `last_used_at` 异步去抖写入，用户禁用或改密通过 epoch 计数 O(1) 立即失效。
- **连接池与异步任务**：SQLite 读写分离连接池分别配置 `15s` / `10s` 获取超时，PostgreSQL 连接池配置 `10s` 获取超时、`300s` 空闲回收与 `1800s` 最大连接生命周期（池耗尽统一映射为 `503`）；云存储 HTTP 客户端默认启用每主机最多 `64` 条长连接复用、`TCP_NODELAY` 与保活探测；仅单个 Worker 执行租约回收，多图批量删除并发唤醒全部空闲 Worker 并行清理变体。

### Prometheus 指标抓取（可选，默认关闭）

在配置中启用 `[telemetry]` 后，服务端会在**独立内网端口**（绝不与公网主路由共用）启动指标服务；公网主端口访问 `GET /metrics` 始终返回 `404`。

```toml
[telemetry]
metrics_enabled = true
metrics_bind = "127.0.0.1:9090" # 若跨容器抓取，请绑定内网网卡地址并限制防火墙访问
```

Prometheus 抓取示例（指标明细见 [api.md](api.md#prometheus-metrics独立监听器)）：

```yaml
scrape_configs:
  - job_name: xlmage
    scrape_interval: 15s
    static_configs:
      - targets: ["127.0.0.1:9090"]
```

### 健康探针
- 存活探针：`GET /healthz`
- 就绪探针：`GET /readyz`（会检查数据库与核心依赖状态）
- 极简容器内置探针：`xlmage healthcheck --url http://127.0.0.1:8080/readyz --timeout-secs 5`（`2xx` 返回退出码 `0`，否则返回 `1`）

### 备份与恢复

必须**成套备份**以下三项内容：
1. **主密钥（`master.key` / `security.master_key`）**：丢失后数据库中已加密的对象存储凭据**无法解密**。
2. **数据库**：
   - SQLite：使用 SQLite 在线备份命令（如 `sqlite3 /data/xlmage.db ".backup '/backup/xlmage.db'"`），避免直接拷贝正在写入的 WAL 文件。
   - PostgreSQL：使用 `pg_dump`。
3. **对象数据**：`local` 驱动备份存储目录；云端对象存储开启桶版本控制或跨区域备份。

### 版本升级与数据库迁移

数据库迁移脚本内嵌在单二进制中。常规升级可直接替换二进制并重启服务；若希望先离线执行迁移再切流，可运行：

```bash
./xlmage migrate --config /etc/xlmage/xlmage.toml
```

---

## 常见故障排查

| 现象 | 常见原因与处理 |
| :--- | :--- |
| 启动直接退出，报 `public_base_url` 错误 | 未显式设置 `server.public_base_url` 或协议不是 `http(s)` |
| 登录后无法保持登录态 | 纯 HTTP 访问但 `security.secure_cookies = true`；生产请启用 HTTPS，本地调试改为 `false` |
| 写请求返回 `403 csrf_invalid` | 使用会话 Cookie 调用变更接口时缺少或传错了 `X-CSRF-Token` 请求头 |
| 上传大文件返回 `413` | 超过了 `server.global_max_body_bytes`、当前角色组 `max_file_bytes` 或前置反代体积上限 |
| 秒传接口返回 `404` 或 `409` | `409` 表示当前角色组启用了字节变更策略（如剥离 EXIF 或转 WebP）或上报大小不一致，客户端会自动回退完整上传；`404` 表示本人当前策略下无匹配的 `active` 对象 |
| 限流/审计中所有用户 IP 相同 | 前置反向代理 IP/网段未加入 `server.trusted_proxies` |
| 本地存储上传报错 `EXDEV` | `media.temp_dir` 与 `local` 存储根目录不在同一挂载点，请迁移到同一文件系统 |
| 外链预览图无法加载 | 检查反向代理是否误加了 `COOP` 或 `COEP` 响应头 |
