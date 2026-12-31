# API、网关与 CLI 参考

服务运行时若开启 `openapi_enabled`（默认开启），可直接访问 `GET /api/v1/openapi.json` 获取 OpenAPI `3.1` 描述文档，或在前端 `/api-docs` 页面查看交互示例与客户端配置导出。

## 鉴权与权限

### 鉴权方式
1. **浏览器会话（Cookie + CSRF）**：登录成功后下发 `xlmage_session`（`HttpOnly` + `SameSite` + 可配置 `Secure`）。所有变更接口（`POST`/`PUT`/`PATCH`/`DELETE`）必须同时携带 `X-CSRF-Token` 请求头。
2. **API Token**：通过 `Authorization: Bearer <token>` 或 `X-API-Key: <token>` 传递。API Token 不依赖 Cookie，无需 `X-CSRF-Token`。
3. **游客访问**：未认证请求按游客组（`id = 0`）策略评估（默认禁止上传）。删除凭证页使用独立的 `xlmage_del_csrf` Cookie 保护表单确认。

### 权限 Scope（API Token）

| Scope | 含义 |
| :--- | :--- |
| `upload` | 上传、预检、秒传提交、远程 URL 抓取与预签名直传 |
| `read` | 读取本人图片、统计概览、相册与导出信息 |
| `delete` | 删除与回收站恢复本人图片 |
| `manage_albums` | 创建、修改、删除相册及增删相册图片 |
| `manage_shares` | 创建与撤销分享链接 |
| `admin` | 访问 `/api/v1/admin/*`（同时要求账号角色本身为管理员） |

---

## 响应格式与错误码

### 成功信封（`ApiResponse<T>`）

```json
{
  "success": true,
  "code": "ok",
  "message": "ok",
  "data": {}
}
```

分页接口的 `data` 结构为 `PageResponse<T>`（默认 `page=1`、`page_size=24`）：

```json
{
  "items": [],
  "total": 0,
  "page": 1,
  "page_size": 24,
  "total_pages": 0
}
```

### 错误响应（RFC 9457）

所有 API 错误统一返回 `Content-Type: application/problem+json`，并附带 `x-trace-id` 响应头；触发限流时额外返回 `Retry-After`（秒）。

```json
{
  "type": "https://xlmage.local/problems/rate-limited",
  "title": "Too Many Requests",
  "status": 429,
  "detail": "rate limited; retry after 12s",
  "instance": "/api/v1/upload",
  "code": "rate_limited",
  "trace_id": "..."
}
```

| `code` | HTTP | 说明 |
| :--- | :---: | :--- |
| `invalid_request` | `400` | 请求参数或格式非法 |
| `invalid_strategy` | `400` | 存储策略无效或未启用 |
| `unauthorized` | `401` | 未认证或凭证失效 |
| `forbidden` | `403` | 角色或 Token Scope 权限不足 |
| `guest_upload_disabled` | `403` | 游客组未开启上传 |
| `csrf_invalid` | `403` | 缺失或无效的 `X-CSRF-Token` |
| `not_found` | `404` | 资源不存在或无权访问（私密/跨租户统一返回 `404` 防枚举） |
| `conflict` | `409` | 状态冲突（如秒传策略变更、上报大小不一致、唯一约束冲突） |
| `expired` | `410` | 图片或分享已过期 |
| `file_too_large` | `413` | 超过全局或角色组文件体积上限 |
| `mime_not_allowed` | `415` | 魔数 MIME 不在允许列表（或 SVG 未开启） |
| `invalid_image` | `422` | 图像损坏或非合法图像 |
| `image_limit_exceeded` | `422` | 超出像素/尺寸解码限额 |
| `ssrf_blocked` | `422` | 出站 URL 被 SSRF 防护拦截 |
| `rate_limited` | `429` | 超过速率限制（附 `Retry-After`） |
| `internal_error` | `500` | 服务端内部错误 |
| `storage_error` | `502` | 对象存储后端读写错误 |
| `service_unavailable` | `503` | 服务暂不可用 |

---

## 媒体分发网关与 SSR 路由

### 分发网关（`GET` / `HEAD`）
- `/r/{short_id}`：返回原图字节流。
- `/r/{short_id}/{variant}`：返回衍生变体（`thumb` 或 `medium`）；变体尚未生成完毕或跳过生成（如 SVG）时临时回退原图并返回 `Cache-Control: private, no-store`。

网关行为：
- 公开且已就绪对象返回 `ETag` 与强缓存头，命中 `If-None-Match` 返回 `304 Not Modified`。
- 支持零 I/O `HEAD`、`Content-Length` 与 `Accept-Ranges: bytes`。
- 支持单范围字节请求：`206 Partial Content` / `416 Range Not Satisfiable`；同时遵循 RFC 9110 §13.1.5 `If-Range` 强 ETag 校验（不匹配、弱 ETag 或 HTTP-date 回退完整 `200 OK`）。
- 公开非 SVG 就绪对象在后端支持原生预签名时返回短时 `307 Temporary Redirect`；私密图、分享媒体与 SVG 强制代理输出并附带安全头。

### 探针、SSR 与前端页面路由
| 方法 | 路径 | 说明 |
| :--- | :--- | :--- |
| `GET` | `/healthz` | 存活探针 |
| `GET` | `/readyz` | 就绪探针 |
| `GET` | `/i/{short_id}` | 零 JS 图片详情页（含 OpenGraph / Twitter 卡片） |
| `GET` | `/s/{code}` | 零 JS 分享页（单图或相册，支持密码门禁） |
| `POST` | `/s/{code}/unlock` | 提交分享密码解锁 |
| `GET` | `/s/{code}/media/{short_id}` | 分享上下文原图代理 |
| `GET` | `/s/{code}/media/{short_id}/{variant}` | 分享上下文变体代理 |
| `GET` | `/oembed` | oEmbed 1.0 响应（仅公开可读资源） |
| `POST` | `/upload` | 无 JS 表单上传降级入口 |
| `GET` | `/`, `/explore`, `/history`, `/login`, `/register`, `/api-docs` | 动态前台单页应用入口 |
| `GET` | `/admin`, `/admin/`, `/admin/{*path}` | 管理控制台与静态资源 |

---

## REST API 路由总览（`/api/v1/*`）

### 1. 元信息、初始化与认证
| 方法 | 路径 | 鉴权 | 说明 |
| :--- | :--- | :--- | :--- |
| `GET` | `/api/v1/openapi.json` | 公开（受开关控制） | OpenAPI `3.1` 规范 |
| `GET` | `/api/v1/setup/status` | 公开 | 查询是否已完成首次初始化 |
| `POST` | `/api/v1/setup/init` | `setup_token` | 创建首个管理员与初始存储策略 |
| `POST` | `/api/v1/auth/login` | 公开 | 登录并建立会话 Cookie |
| `POST` | `/api/v1/auth/register` | 公开（受开关控制） | 自助注册 |
| `POST` | `/api/v1/auth/logout` | 会话 + CSRF | 登出并吊销会话 |
| `POST` | `/api/v1/auth/password` | 会话 + CSRF（拒绝 API Token） | 自助修改密码：校验旧密码（错误 `401`），要求新密码 `8..=256` 字节且与旧密码不同（否则 `400`），原子吊销旧会话并签发新会话与新 CSRF，已有 API Token 保持有效；返回 `AuthMeResponse` 并审计 `auth.password_change` |
| `GET` | `/api/v1/auth/me` | 已认证 | 获取当前用户、角色组与 CSRF 信息 |
| `GET` | `/api/v1/settings/public` | 公开 | 获取可公开展示的站点能力开关 |
| `GET` | `/api/v1/stats/overview` | `read` | 存储与去重统计概览（`?scope=me\|global`；管理员默认 `global`，普通用户默认 `me` 且请求 `global` 返回 `403`；返回 `Cache-Control: private, no-store` 与按策略/MIME 汇总的活跃图片逻辑字节、物理字节、去重节省量/比例及回收站/过期计数） |
| `GET` | `/api/v1/tokens` | 已认证 | 列出本人 API Token |
| `POST` | `/api/v1/tokens` | 已认证（会话需 CSRF） | 创建 API Token（明文仅创建时返回一次） |
| `DELETE` | `/api/v1/tokens/{id}` | 已认证（会话需 CSRF） | 吊销 API Token |

### 2. 上传、秒传、URL 抓取与预签名直传
| 方法 | 路径 | 鉴权 | 说明 |
| :--- | :--- | :--- | :--- |
| `POST` | `/api/v1/upload` | 登录或游客（受组策略控制） | `multipart/form-data` 上传图片 |
| `POST` | `/api/v1/upload/precheck` | 已认证 | 只读 `blake3` 秒传预检 |
| `POST` | `/api/v1/upload/instant` | 已认证 + `upload` | 预检命中后直接提交秒传（跳过重传原文件） |
| `POST` | `/api/v1/upload/from-url` | 已认证 + CSRF + `upload`（禁用游客） | 经 SSRF 纵深防御的远程 URL 抓取上传；须同时开启 `security.allow_url_fetch` 与后台 `settings.allow_url_fetch`（否则 `403`）；逐跳校验最多 5 次重定向并流式限额落盘，返回 `UploadDataDto` |
| `POST` | `/api/v1/upload/presign` | 已认证 + CSRF + `upload` | 签发 900s 预签名直传 `PUT` URL 与 HMAC 完成票据（仅限非字节变更策略与支持 `presign_put` 的后端，否则 `409`；拒绝含 `{blake3_prefix}` 的键模板 `409` 与 `unlisted` 可见性 `400`） |
| `POST` | `/api/v1/upload/presign/complete` | 已认证 + CSRF + `upload` | 校验 HMAC 票据（篡改 `403`、过期 `410`、归属不符 `403`），`head()` 检查体积并流式回源验证魔数 MIME、尺寸限额与哈希，去重或失败时自动清理冗余对象；重复提交同票据返回 `409` |

**预检请求与响应（`POST /api/v1/upload/precheck`）**

```json
// Request
{
  "blake3": "<64-char hex>",
  "strategy_id": null,
  "size": 192283
}

// Response.data
{
  "hit": true,
  "policy_mutates_bytes": false
}
```

**秒传提交请求（`POST /api/v1/upload/instant`）**

```json
{
  "blake3": "<64-char hex>",
  "filename": "photo.png",
  "strategy_id": null,
  "album_id": null,
  "visibility": "public",
  "expires_in_seconds": null,
  "size": 192283
}
```

安全前提与返回行为：
- 若当前角色组启用了字节变更策略（如 `strip_exif = true` 或 `save_format = "webp"`），接口在查询去重索引前直接返回 `409 Conflict`。
- 仅查询**当前调用者本人**在目标存储策略下的 `active` 对象；不存在、跨租户对象与游客对象均统一返回 `404 Not Found`。
- 成功后返回 `201 Created` 与标准 `UploadDataDto`（`deduplicated: true`），并记录审计日志。

**`POST /api/v1/upload/from-url` 请求示例**

```json
{
  "url": "https://example.com/photo.png",
  "filename": null,
  "strategy_id": null,
  "album_id": null,
  "visibility": "public",
  "expires_in_seconds": null
}
```

**`POST /api/v1/upload/presign` 与 `/complete` 请求/响应示例**

```json
// POST /api/v1/upload/presign Request
{
  "filename": "photo.png",
  "mime": "image/png",
  "size": 192283,
  "strategy_id": null,
  "album_id": null,
  "visibility": "public",
  "expires_in_seconds": null
}

// Response.data
{
  "upload_url": "https://<bucket>.<endpoint>/...",
  "method": "PUT",
  "headers": {
    "Content-Type": "image/png",
    "Cache-Control": "public, max-age=31536000, immutable"
  },
  "upload_ticket": "<payload_b64>.<hmac_sig_b64>",
  "expires_at": "2026-12-31T08:15:00Z"
}

// POST /api/v1/upload/presign/complete Request
{ "upload_ticket": "<payload_b64>.<hmac_sig_b64>" }
```

**`curl` 上传示例**

```bash
curl -sS -X POST "https://img.example.com/api/v1/upload" \
  -H "Authorization: Bearer $XLMAGE_TOKEN" \
  -F "file=@./photo.png"
```

### 3. 公开广场、图片、相册、分享与导出
| 方法 | 路径 | 鉴权 | 说明 |
| :--- | :--- | :--- | :--- |
| `GET` | `/api/v1/public/images` | 公开（受开关控制） | 分页查询公共广场图片 |
| `GET` | `/api/v1/public/exports/{target}` | 公开 | 导出占位符版客户端配置（`target`: `sharex` \| `picgo` \| `upic`） |
| `GET` | `/api/v1/images` | `read` | 分页查询本人图片（管理员可查全局） |
| `POST` | `/api/v1/images/batch-update` | `upload` | 批量更新图片可见性 / 过期策略（单次去重后最多 100 项） |
| `POST` | `/api/v1/images/batch-delete` | `delete` | 批量软删图片（进入 `worker.delete_grace_period_secs` 宽限期）、撤销分享并释放对象引用（最多 100 项） |
| `POST` | `/api/v1/images/batch-restore` | `delete` | 批量恢复回收站中的图片（最多 100 项；缺失/无权/非已删/对象不可用或删除进行中项归入 `skipped_ids`） |
| `GET` | `/api/v1/images/{short_id}` | `read` | 获取图片详情、变体与所属相册 |
| `PATCH` | `/api/v1/images/{short_id}` | `upload` / 拥有者 | 更新可见性等属性 |
| `DELETE` | `/api/v1/images/{short_id}` | `delete` | 原子软删图片（进入宽限期）、吊销分享并释放对象引用 |
| `POST` | `/api/v1/images/{short_id}/restore` | `delete` | 宽限期内原子恢复软删图片（返回 `{id, object_reactivated, job_cancelled}`；不存在/非已删/无权返回 `404`；底层对象不可用或删除任务执行中返回 `409`；已撤销的分享链接保持撤销） |
| `GET` | `/api/v1/images/by-token/{token}` | 凭证 | 渲染删除确认页（日志与错误路径自动脱敏为 `[REDACTED]`） |
| `POST` | `/api/v1/images/by-token/{token}/confirm` | 凭证 + 删除 CSRF | 确认页面提交删除 |
| `DELETE` | `/api/v1/images/by-token/{token}` | 凭证 | 直接按删除令牌删除图片 |
| `GET` / `POST` | `/api/v1/albums` | `read` / `manage_albums` | 列出 / 创建相册 |
| `POST` | `/api/v1/albums/batch-update` | `manage_albums` | 批量更新相册可见性（最多 100 项） |
| `POST` | `/api/v1/albums/batch-delete` | `manage_albums` | 批量删除相册并撤销分享，保留图片本体（最多 100 项） |
| `GET` / `PATCH` / `DELETE` | `/api/v1/albums/{short_id}` | `read` / `manage_albums` | 查看 / 更新 / 删除相册 |
| `GET` / `POST` | `/api/v1/albums/{short_id}/images` | `read` / `manage_albums` | 列出 / 批量添加相册图片（单次去重后最多 100 项） |
| `POST` | `/api/v1/albums/{short_id}/images/remove` | `manage_albums` | 批量将图片移出相册（最多 100 项） |
| `DELETE` | `/api/v1/albums/{short_id}/images/{image_short_id}` | `manage_albums` | 从相册移除图片 |
| `GET` / `POST` | `/api/v1/shares` | `read` / `manage_shares` | 列出 / 创建分享链接 |
| `DELETE` | `/api/v1/shares/{code}` | `manage_shares` | 撤销分享链接 |
| `GET` / `POST` | `/api/v1/exports/{target}` | `read` | 导出含当前用户配置的客户端模板（`sharex` \| `picgo` \| `upic`） |

**批量编辑请求与响应示例**

为防止资源枚举，批量接口将不存在或无权访问的 ID 统一归入 `skipped_ids`：

```json
// POST /api/v1/images/batch-update
// expiry.mode: "unchanged" | "clear" | "set_seconds"（配合 seconds > 0）
{
  "image_ids": ["a9K2xP7mQ4nR", "b8L3yQ6nR5pS"],
  "visibility": "private",
  "expiry": { "mode": "set_seconds", "seconds": 86400 }
}

// POST /api/v1/images/batch-delete | POST /api/v1/albums/batch-delete
// POST /api/v1/albums/{short_id}/images/remove （字段名为 image_ids）
{ "image_ids": ["a9K2xP7mQ4nR", "b8L3yQ6nR5pS"] }

// POST /api/v1/albums/batch-update
{ "album_ids": ["c7M4zR5pS6qT"], "visibility": "public" }

// 统一响应 data（BatchOperationResponse）
{
  "requested": 2,
  "succeeded": 1,
  "skipped": 1,
  "succeeded_ids": ["a9K2xP7mQ4nR"],
  "skipped_ids": ["b8L3yQ6nR5pS"]
}
```

### 4. 管理接口（`/api/v1/admin/*`，要求管理员角色且 Token 含 `admin` Scope）
| 方法 | 路径 | 说明 |
| :--- | :--- | :--- |
| `GET` / `POST` | `/api/v1/admin/users` | 列出 / 创建用户 |
| `PATCH` | `/api/v1/admin/users/{id}` | 更新用户角色、用户组或状态 |
| `POST` | `/api/v1/admin/users/{id}/password` | 重置用户密码 |
| `GET` / `POST` | `/api/v1/admin/groups` | 列出 / 创建角色组 |
| `PATCH` / `DELETE` | `/api/v1/admin/groups/{id}` | 更新 / 删除角色组 |
| `PUT` | `/api/v1/admin/groups/{id}/strategies` | 设置角色组绑定的存储策略列表 |
| `GET` / `POST` | `/api/v1/admin/strategies` | 列出（脱敏摘要）/ 创建存储策略 |
| `POST` | `/api/v1/admin/strategies/test` | 测试新存储策略配置连通性与能力 |
| `PATCH` / `DELETE` | `/api/v1/admin/strategies/{id}` | 更新（自动热重载）/ 删除存储策略 |
| `POST` | `/api/v1/admin/strategies/{id}/test` | 测试已有存储策略连通性 |
| `GET` | `/api/v1/admin/jobs` | 查看异步任务队列 |
| `POST` | `/api/v1/admin/jobs/{id}/retry` | 手动重试失败任务 |
| `GET` | `/api/v1/admin/audit-logs` | 查询审计日志 |
| `GET` / `PUT` | `/api/v1/admin/settings` | 读取 / 更新运行时系统设置 |

---

## 生态兼容层（默认关闭）

兼容层由 `[compat]` 配置项控制（见 [configuration.md](configuration.md#compat可选生态兼容层默认全关)），全部复用原生上传、统计与软删宽限期安全管线。

### Lsky Pro v1（`compat.lsky_enabled = true`）

默认挂载在 `/compat/lsky/api/v1/*`；若额外开启 `compat.mount_at_root = "lsky-v1"`，将原地替换 4 个原生 `/api/v1` 路由并新增 `GET /api/v1/profile`（会破坏原生 `/admin` SPA，不推荐）。

| 方法 | 路径 | 鉴权 | 说明 |
| :--- | :--- | :--- | :--- |
| `POST` | `/compat/lsky/api/v1/tokens` | 邮箱 + 密码（IP+邮箱限流） | 接受 JSON 或 `application/x-www-form-urlencoded`，签发最小权限 Token（`upload \| read \| delete`，绝不含 `admin`） |
| `GET` | `/compat/lsky/api/v1/profile` | Bearer Token（`read`） | 用户与存储空间概览（`size` 单位为 **KB 浮点**） |
| `POST` | `/compat/lsky/api/v1/upload` | Bearer Token（`upload`） | Multipart 上传，支持 `permission=0`（私密）/ `1`（公开），返回 `size`（KB 浮点）与多格式链接 |
| `GET` | `/compat/lsky/api/v1/images` | Bearer Token（`read`） | Laravel 分页器格式列表（支持 `page`、`per_page`、`album_id`、`q`/`keyword`） |
| `DELETE` | `/compat/lsky/api/v1/images/{key}` | Bearer Token（`delete`） | 按 `short_id` 执行宽限期软删 |

统一响应信封：

```json
{ "status": true, "message": "success", "data": {} }
```

### SM.MS v2（`compat.smms_enabled = true`）

默认挂载在 `/compat/smms/api/v2/*`；若设置 `compat.mount_at_root = "smms-v2"`，同步挂载 `/api/v2/*`（与原生 `/api/v1/*` 无冲突）。

**鉴权请求头差异**：SM.MS 兼容路由接受原始 **`Authorization: <token>`**（不带 `Bearer ` 前缀；同时兼容带 `Bearer ` 的写法），归一化仅局限在 SM.MS 兼容模块内，不影响原生接口。

| 方法 | 路径 | 鉴权 | 说明 |
| :--- | :--- | :--- | :--- |
| `POST` | `/compat/smms/api/v2/upload` | `Authorization: <token>` | 表单字段 `smfile`，`size` 为**字节整数**；去重命中时返回 HTTP `200` + `success: false`、`code: "image_repeated"`、`images: "<url>"` |
| `GET` | `/compat/smms/api/v2/upload_history` | `Authorization: <token>`（`read`） | 数组列表；出于安全考虑，`hash` 字段输出 `short_id`（绝不暴露数据库 `delete_token_hash`） |
| `GET` | `/compat/smms/api/v2/delete/{hash}` | 删除凭证或登录态（`delete`） | 优先按明文删除令牌常量时间校验（免登录），否则按已认证拥有者的 `short_id` 执行宽限期软删 |
| `GET` / `POST` | `/compat/smms/api/v2/profile` | `Authorization: <token>`（`read`） | 返回用户名、邮箱、角色与物理磁盘占用 |

统一响应信封：

```json
{ "success": true, "code": "success", "message": "Upload success.", "data": {}, "RequestId": "..." }
```

---

## Prometheus `/metrics`（独立监听器）

启用 `telemetry.metrics_enabled = true` 后，仅在 `telemetry.metrics_bind`（默认 `127.0.0.1:9090`）提供指标端点；**公网主监听端口访问 `/metrics` 始终返回 `404`**。

- 路径：`GET /metrics`、`HEAD /metrics`
- 响应头：`Content-Type: text/plain; version=0.0.4; charset=utf-8`、`Cache-Control: no-store`、`X-Content-Type-Options: nosniff`
- 指标（全部采用严格受控的低基数标签）：
  - `xlmage_http_requests_total{method,status_class}`（Counter：`GET`/`HEAD`/`POST`/`PUT`/`PATCH`/`DELETE`/`OTHER` × `2xx`/`3xx`/`4xx`/`5xx`）
  - `xlmage_http_request_duration_seconds`（Histogram：`0.001`..`10` 与 `+Inf`）
  - `xlmage_http_in_flight_requests`（Gauge：当前在途 HTTP 请求数）
  - `xlmage_rate_limit_rejections_total`（Counter：HTTP `429` 拒绝次数）
  - `xlmage_load_shed_rejections_total`（Counter：HTTP `503` 全局并发过载拒绝次数）
  - `xlmage_cache_requests_total{cache,result}`（Counter：`public_meta`/`variant_meta`/`media_bytes` × `hit`/`miss`）
  - `xlmage_worker_jobs_total{job_type,result}`（Counter：`generate_variants`/`delete_object` × `succeeded`/`failed`）
  - `xlmage_build_info{version}`（Gauge：`1`）

---

## `xlmage` CLI 参考

单二进制 `xlmage` 集成服务端与独立命令行工具，全部退出码约定为：成功 `0`，失败 `1`。

### 子命令一览

| 子命令 | 说明 |
| :--- | :--- |
| `serve [-c, --config <path>]` | 启动 HTTP 服务、SSR、分发网关与后台 Worker |
| `init [-c, --config <path>] [-o, --output <path>] [-f, --force]` | 生成默认 `xlmage.toml`（含随机 256-bit 主密钥，Unix 权限 `0600`）；`--output` 优先于 `--config`，默认 `xlmage.toml` |
| `migrate [-c, --config <path>]` | 连接数据库、执行嵌入迁移后退出 |
| `upload [options] <paths...>` | 独立 HTTP 上传客户端（不连库、不起服务） |
| `keygen` | 生成 Base64 编码的 32 字节随机主密钥并输出到 `stdout` |
| `healthcheck [--url <url>] [--timeout-secs <n>]` | 发送 GET 探测（默认 `http://127.0.0.1:8080/readyz`，超时 `5` 秒）；`2xx` 返回 `0` |
| `info` | 输出版本号、编译期启用的数据库/存储驱动与 MSRV |

### `xlmage upload` 参数详解

| 参数 | 默认值 | 说明 |
| :--- | :--- | :--- |
| `--endpoint <url>` | 环境变量 `XLMAGE_SERVER_URL` 或配置文件 | 服务端基础地址 |
| `--token <token>` | — | 直接传入 API Token（不推荐，可能暴露在进程列表中） |
| `--token-env <ENV>` | `XLMAGE_TOKEN` | 指定存放 API Token 的环境变量名 |
| `-c, --config <path>` | — | 读取后备配置（`cli.toml` 或 `xlmage.toml`）中的地址/Token |
| `--visibility <public\|private>` | 服务端默认 | 指定上传可见性 |
| `--ttl <secs>` | — | 过期秒数（必须为正整数） |
| `--album <short_id>` | — | 自动归入指定相册 |
| `<paths...>` | 必填 | 按顺序上传的一个或多个本地常规文件路径 |

**输出契约**：仅在全部文件上传成功后，向 `stdout` 逐行输出直链 URL（不含日志、进度条或 ANSI 转义码）；所有日志与错误信息均输出至 `stderr`，便于被脚本或外部工具直接消费。

```bash
XLMAGE_TOKEN=<API_Token> ./target/release/xlmage upload \
  --endpoint https://img.example.com \
  --visibility public \
  ./a.png ./b.webp
```
