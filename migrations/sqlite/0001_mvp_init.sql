-- xlmage [MVP] SQLite 初始迁移（对照 docs/design.md 第 4.3(A) 节，共 15 张表，无 [V1]/[V2] 死字段）
-- 注意：严禁在此迁移文件内执行 PRAGMA journal_mode = WAL / PRAGMA foreign_keys = ON 等连接级 PRAGMA，
-- 因 sqlx::migrate! 默认在事务内运行迁移脚本（journal_mode=WAL 在事务内会报错，foreign_keys=ON 在事务内无效）。
-- 请在 SqlitePoolOptions::after_connect 中为每条连接强制执行：
--   PRAGMA foreign_keys = ON;
--   PRAGMA journal_mode = WAL;
--   PRAGMA synchronous = NORMAL;
--   PRAGMA busy_timeout = 5000;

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
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    token_hash   TEXT NOT NULL UNIQUE,                              -- SHA-256 hex
    csrf_token   TEXT NOT NULL,
    expires_at   INTEGER NOT NULL,
    created_at   INTEGER NOT NULL,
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
