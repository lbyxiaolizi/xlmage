# 安全模型与加固指南

`xlmage` 采用“默认安全（Secure by Default）”设计，在上传解析、存储凭据保护、跨租户隔离、媒体分发与 HTTP 边界上均内置防护机制。

## 默认安全基线

| 入口 / 能力 | 默认状态 | 原因 |
| :--- | :--- | :--- |
| 游客上传（`role_groups[0].can_upload`） | 关闭 | 防止匿名滥用与存储耗尽 |
| 开放自助注册（`allow_registration`） | 关闭 | 避免未受控账号注册 |
| SVG 上传（`allow_svg_upload`） | 关闭 | 防止存储型 XSS |
| 远程 URL 抓取（`allow_url_fetch`） | 关闭（当前 `v0.1.0` 未接入入口） | 规避 SSRF 与内网探测风险 |
| `security.secure_cookies` | 开启 | 确保会话 Cookie 仅经 HTTPS 传输 |

## 认证与密码学

- **密码哈希**：用户密码与分享访问密码采用 `Argon2id` 哈希存储。
- **主密钥派生**：至少 `32` 字节的 Base64 随机主密钥经 `HKDF-SHA256` 派生独立子密钥（如存储凭据加密与签名上下文），内存缓冲区使用 `Zeroizing` 并在 `Debug` 输出中强制脱敏。
- **存储凭据加密**：各存储策略的访问密钥均通过 `ChaCha20-Poly1305` 加密后存入数据库；管理端读取接口仅返回不含密钥明文的脱敏摘要（`has_credentials`）。
- **不透明令牌落盘**：会话令牌、API Token、删除凭证均仅在数据库保存 `SHA-256 hex` 摘要，明文仅在签发时返回一次；校验使用常量时间比较。
- **双重提交 CSRF**：基于 `xlmage_session` Cookie 的全部写操作均要求携带与会话绑定的 `X-CSRF-Token`；无 JS 删除确认表单使用独立的 `xlmage_del_csrf` Cookie 校验。
- **API Token 最小权限**：Token 必须显式授予对应 Scope（`upload` / `read` / `delete` / `manage_albums` / `manage_shares` / `admin`），且 `admin` Scope 仍须配合管理员账号角色方可生效。

## 上传与媒体处理防线

- **魔数校验**：仅依据文件头魔数（`infer` 与动图 chunk 扫描）判定真实 MIME，不信任请求头或文件扩展名。
- **SVG 严格隔离**：即便显式开启 SVG 上传，分发网关始终强制下发：
  - `Content-Disposition: attachment`
  - `Content-Security-Policy: sandbox; default-src 'none'`
  - 始终通过应用网关代理返回，禁止预签名重定向绕过安全头。
- **防炸弹图 OOM**：解码前执行读头尺寸限额（`media.max_image_pixels`，默认 50 MP），并通过全局并发解码信号量（`media.decode_concurrency`）限制峰值内存。
- **元数据剥离**：按 EXIF `Orientation` 扶正像素后无损剥离 JPEG/PNG/WebP 元数据，防止泄露拍摄定位、设备信息等隐私。
- **无原始文件名对象路径**：存储对象 Key 由受控模板生成且禁止包含用户提交的原始文件名，从根源消除路径穿越与编码混淆。
- **分层暂存与清理**：小文件内存快路径处理，大文件溢写到 `media.temp_dir` 后由单次 RAII 机制清理（含取消/异常路径）。

## 隐私、枚举防护与租户隔离

- **统一 `404` 防枚举**：未授权读取私密图、不存在资源或他人的对象在 `/r/{short_id}`、`/i/{short_id}`、`/oembed` 及秒传提交中均统一返回 `404 Not Found`，避免通过状态码差异探测资源存在性。
- **秒传跨租户隔离**：
  - `POST /api/v1/upload/precheck` 严格只读且需要认证。
  - `POST /api/v1/upload/instant` 在查询去重索引前先拦截字节变更策略（`409`），随后**仅检索调用者本人在目标策略下的 `active` 对象**；他人的哈希、游客对象与不存在对象全部返回相同的 `404`。
- **防共享缓存泄露**：私密图与分享受保护资源始终返回 `Cache-Control: private, no-store` 与 `Vary: Cookie, Authorization`，且**绝不进入**进程内公开对象字节热缓存。
- **删除令牌脱敏**：错误响应与审计路径中的 `/api/v1/images/by-token/{token}` 自动脱敏为 `[REDACTED]`。
- **零 `<script>` SSR 页面**：看图页、分享页、删除确认页与 HTML 错误页默认 HTML 转义，不含内联业务脚本，降低 XSS 攻击面。

## HTTP 与网络边界

- **唯一公网 URL 来源**：所有对外直链、预览卡片、导出模板均严格拼接自显式配置的 `server.public_base_url`，不信任未校验的 `Host` 或 `X-Forwarded-Proto`。
- **可信反代白名单**：仅当 TCP 对端 IP 命中 `server.trusted_proxies` CIDR 时，才解析 `X-Forwarded-For` / `Forwarded` 获取客户端 IP 用于限流与审计。
- **全局与分片限流**：按角色组配置并发上限与分钟/小时/天速率窗口，分片滑动窗口限流器降低高并发下的锁竞争，超限返回 `429` 与 `Retry-After`。
- **禁止 `COOP`/`COEP`**：应用不注入跨源隔离响应头，避免阻断用户配置的对象存储或第三方 CDN 图片外链。

## 生产加固检查清单

- [ ] `server.public_base_url` 已设置为生产 `https://` 域名
- [ ] `security.secure_cookies = true` 且前置反向代理已完成 TLS 终止
- [ ] `security.master_key_file` 权限为 `0600`，且已与数据库分开安全备份
- [ ] `server.trusted_proxies` 仅包含实际反向代理 IP/CIDR
- [ ] 除非确有业务需求，保持 `allow_registration = false`、`allow_svg_upload = false` 与游客上传关闭
- [ ] 定期轮换 API Token，并按最小权限分配 Scope
- [ ] `media.temp_dir` 与本地存储位于同一挂载卷，磁盘空间与数据库定期备份并演练恢复
