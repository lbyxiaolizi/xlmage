//! PostgreSQL repositories for `role_groups`, `group_strategies`, `users`, `sessions`, and `api_tokens`.

use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use sqlx::{PgPool, Row};
use xlmage_core::CoreError;
use xlmage_core::model::{
    ApiToken, GroupStrategy, NewApiToken, NewRoleGroup, NewSession, NewUser, OwnerScope, Page,
    Pagination, RoleGroup, Session, StorageStrategy, UpdateRoleGroup, UpdateUser, User,
};
use xlmage_core::repo::{ApiTokenRepo, RoleGroupRepo, SessionRepo, UserRepo};
use xlmage_shared::{GUEST_GROUP_ID, PermissionSet, SaveFormat, TimestampMs, UserRole, UserStatus};

use super::repos_storage::map_strategy_row;
use crate::error::{map_delete_error, map_sqlx_error};
use crate::row::{clamp_pagination, parse_enum, to_u8_quality, validate_save_quality};

macro_rules! role_group_cols {
    () => {
        "id, slug, name, is_guest, is_default_user, can_upload, \
        max_file_bytes, allowed_mimes_json, max_concurrency, rate_per_minute, rate_per_hour, \
        rate_per_day, strip_exif, save_format, save_quality, created_at, updated_at"
    };
}

macro_rules! user_cols {
    () => {
        "id, username, email, password_hash, role, group_id, status, created_at, updated_at"
    };
}

macro_rules! session_cols {
    () => {
        "id, user_id, token_hash, csrf_token, expires_at, created_at, last_seen_at"
    };
}

macro_rules! api_token_cols {
    () => {
        "id, user_id, name, token_prefix, token_hash, scopes_json, \
        last_used_at, expires_at, revoked_at, created_at"
    };
}

fn map_role_group_row(row: &PgRow) -> Result<RoleGroup, CoreError> {
    let allowed_mimes: Json<Vec<String>> =
        row.try_get("allowed_mimes_json").map_err(map_sqlx_error)?;
    let save_format_raw: String = row.try_get("save_format").map_err(map_sqlx_error)?;
    let save_quality_raw: i32 = row.try_get("save_quality").map_err(map_sqlx_error)?;
    Ok(RoleGroup {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        slug: row.try_get("slug").map_err(map_sqlx_error)?,
        name: row.try_get("name").map_err(map_sqlx_error)?,
        is_guest: row.try_get("is_guest").map_err(map_sqlx_error)?,
        is_default_user: row.try_get("is_default_user").map_err(map_sqlx_error)?,
        can_upload: row.try_get("can_upload").map_err(map_sqlx_error)?,
        max_file_bytes: row.try_get("max_file_bytes").map_err(map_sqlx_error)?,
        allowed_mimes: allowed_mimes.0,
        max_concurrency: row.try_get("max_concurrency").map_err(map_sqlx_error)?,
        rate_per_minute: row.try_get("rate_per_minute").map_err(map_sqlx_error)?,
        rate_per_hour: row.try_get("rate_per_hour").map_err(map_sqlx_error)?,
        rate_per_day: row.try_get("rate_per_day").map_err(map_sqlx_error)?,
        strip_exif: row.try_get("strip_exif").map_err(map_sqlx_error)?,
        save_format: parse_enum::<SaveFormat>("role_groups.save_format", &save_format_raw)?,
        save_quality: to_u8_quality(i64::from(save_quality_raw))?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
        updated_at: row.try_get("updated_at").map_err(map_sqlx_error)?,
    })
}

fn map_user_row(row: &PgRow) -> Result<User, CoreError> {
    let role_raw: String = row.try_get("role").map_err(map_sqlx_error)?;
    let status_raw: String = row.try_get("status").map_err(map_sqlx_error)?;
    Ok(User {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        username: row.try_get("username").map_err(map_sqlx_error)?,
        email: row.try_get("email").map_err(map_sqlx_error)?,
        password_hash: row.try_get("password_hash").map_err(map_sqlx_error)?,
        role: parse_enum::<UserRole>("users.role", &role_raw)?,
        group_id: row.try_get("group_id").map_err(map_sqlx_error)?,
        status: parse_enum::<UserStatus>("users.status", &status_raw)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
        updated_at: row.try_get("updated_at").map_err(map_sqlx_error)?,
    })
}

fn map_session_row(row: &PgRow) -> Result<Session, CoreError> {
    Ok(Session {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        user_id: row.try_get("user_id").map_err(map_sqlx_error)?,
        token_hash: row.try_get("token_hash").map_err(map_sqlx_error)?,
        csrf_token: row.try_get("csrf_token").map_err(map_sqlx_error)?,
        expires_at: row.try_get("expires_at").map_err(map_sqlx_error)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
        last_seen_at: row.try_get("last_seen_at").map_err(map_sqlx_error)?,
    })
}

fn map_api_token_row(row: &PgRow) -> Result<ApiToken, CoreError> {
    let scopes: Json<PermissionSet> = row.try_get("scopes_json").map_err(map_sqlx_error)?;
    Ok(ApiToken {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        user_id: row.try_get("user_id").map_err(map_sqlx_error)?,
        name: row.try_get("name").map_err(map_sqlx_error)?,
        token_prefix: row.try_get("token_prefix").map_err(map_sqlx_error)?,
        token_hash: row.try_get("token_hash").map_err(map_sqlx_error)?,
        scopes: scopes.0,
        last_used_at: row.try_get("last_used_at").map_err(map_sqlx_error)?,
        expires_at: row.try_get("expires_at").map_err(map_sqlx_error)?,
        revoked_at: row.try_get("revoked_at").map_err(map_sqlx_error)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
    })
}

// ---------------------------------------------------------------------------
// RoleGroupRepo
// ---------------------------------------------------------------------------

pub(crate) struct PgRoleGroupRepo {
    pool: PgPool,
}

impl PgRoleGroupRepo {
    pub(crate) fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl RoleGroupRepo for PgRoleGroupRepo {
    async fn find_by_id(&self, id: i64) -> Result<Option<RoleGroup>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            role_group_cols!(),
            " FROM role_groups WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_role_group_row).transpose()
    }

    async fn find_by_slug(&self, slug: &str) -> Result<Option<RoleGroup>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            role_group_cols!(),
            " FROM role_groups WHERE slug = $1"
        ))
        .bind(slug)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_role_group_row).transpose()
    }

    async fn find_guest(&self) -> Result<Option<RoleGroup>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            role_group_cols!(),
            " FROM role_groups WHERE is_guest = TRUE"
        ))
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_role_group_row).transpose()
    }

    async fn find_default_user(&self) -> Result<Option<RoleGroup>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            role_group_cols!(),
            " FROM role_groups WHERE is_default_user = TRUE"
        ))
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_role_group_row).transpose()
    }

    async fn list_all(&self) -> Result<Vec<RoleGroup>, CoreError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            role_group_cols!(),
            " FROM role_groups ORDER BY id ASC"
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        rows.iter().map(map_role_group_row).collect()
    }

    async fn create(&self, input: NewRoleGroup) -> Result<RoleGroup, CoreError> {
        let save_quality = validate_save_quality(input.config.save_quality)?;
        let row = sqlx::query(concat!(
            "INSERT INTO role_groups (
                slug, name, is_guest, is_default_user, can_upload, max_file_bytes,
                allowed_mimes_json, max_concurrency, rate_per_minute, rate_per_hour,
                rate_per_day, strip_exif, save_format, save_quality, created_at, updated_at
            ) VALUES ($1, $2, FALSE, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
            RETURNING ",
            role_group_cols!()
        ))
        .bind(&input.slug)
        .bind(&input.name)
        .bind(input.is_default_user)
        .bind(input.config.can_upload)
        .bind(input.config.max_file_bytes)
        .bind(Json(&input.config.allowed_mimes))
        .bind(input.config.max_concurrency)
        .bind(input.config.rate_per_minute)
        .bind(input.config.rate_per_hour)
        .bind(input.config.rate_per_day)
        .bind(input.config.strip_exif)
        .bind(input.config.save_format.as_str())
        .bind(save_quality)
        .bind(input.now_ms)
        .bind(input.now_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        map_role_group_row(&row)
    }

    async fn update(
        &self,
        id: i64,
        patch: UpdateRoleGroup,
        now_ms: TimestampMs,
    ) -> Result<Option<RoleGroup>, CoreError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx_error)?;
        let existing_row = sqlx::query(concat!(
            "SELECT ",
            role_group_cols!(),
            " FROM role_groups WHERE id = $1 FOR UPDATE"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        let Some(existing_row) = existing_row else {
            return Ok(None);
        };
        let existing = map_role_group_row(&existing_row)?;

        let cfg = patch.config.unwrap_or_else(|| existing.config());
        let slug = patch.slug.unwrap_or(existing.slug);
        let name = patch.name.unwrap_or(existing.name);
        let is_default_user = patch.is_default_user.unwrap_or(existing.is_default_user);
        if existing.is_guest && is_default_user {
            return Err(CoreError::InvalidRequest(
                "guest role group cannot be the default user group".to_string(),
            ));
        }
        let save_quality = validate_save_quality(cfg.save_quality)?;

        let updated_row = sqlx::query(concat!(
            "UPDATE role_groups SET
                slug = $1, name = $2, is_default_user = $3, can_upload = $4, max_file_bytes = $5,
                allowed_mimes_json = $6, max_concurrency = $7, rate_per_minute = $8,
                rate_per_hour = $9, rate_per_day = $10, strip_exif = $11, save_format = $12,
                save_quality = $13, updated_at = $14
            WHERE id = $15
            RETURNING ",
            role_group_cols!()
        ))
        .bind(&slug)
        .bind(&name)
        .bind(is_default_user)
        .bind(cfg.can_upload)
        .bind(cfg.max_file_bytes)
        .bind(Json(&cfg.allowed_mimes))
        .bind(cfg.max_concurrency)
        .bind(cfg.rate_per_minute)
        .bind(cfg.rate_per_hour)
        .bind(cfg.rate_per_day)
        .bind(cfg.strip_exif)
        .bind(cfg.save_format.as_str())
        .bind(save_quality)
        .bind(now_ms)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(Some(map_role_group_row(&updated_row)?))
    }

    async fn delete(&self, id: i64) -> Result<bool, CoreError> {
        if id == GUEST_GROUP_ID {
            return Err(CoreError::Conflict(
                "cannot delete reserved guest role group".to_string(),
            ));
        }
        let result = sqlx::query("DELETE FROM role_groups WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_delete_error)?;
        Ok(result.rows_affected() > 0)
    }

    async fn list_strategies_for_group(
        &self,
        group_id: i64,
    ) -> Result<Vec<(StorageStrategy, i32)>, CoreError> {
        let rows = sqlx::query(
            "SELECT
                s.id, s.name, s.driver, s.config_enc, s.key_version,
                s.public_url_base, s.url_query_suffix, s.key_template,
                s.is_enabled, s.is_default, s.created_at, s.updated_at,
                gs.priority
            FROM group_strategies gs
            INNER JOIN storage_strategies s ON s.id = gs.strategy_id
            WHERE gs.group_id = $1
            ORDER BY gs.priority ASC, gs.strategy_id ASC",
        )
        .bind(group_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_error)?;

        rows.iter()
            .map(|row| {
                let strategy = map_strategy_row(row)?;
                let priority: i32 = row.try_get("priority").map_err(map_sqlx_error)?;
                Ok((strategy, priority))
            })
            .collect()
    }

    async fn list_bindings_for_group(&self, group_id: i64) -> Result<Vec<GroupStrategy>, CoreError> {
        let rows = sqlx::query(
            "SELECT group_id, strategy_id, priority
            FROM group_strategies
            WHERE group_id = $1
            ORDER BY priority ASC, strategy_id ASC",
        )
        .bind(group_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_error)?;

        rows.iter()
            .map(|row| {
                Ok(GroupStrategy {
                    group_id: row.try_get("group_id").map_err(map_sqlx_error)?,
                    strategy_id: row.try_get("strategy_id").map_err(map_sqlx_error)?,
                    priority: row.try_get("priority").map_err(map_sqlx_error)?,
                })
            })
            .collect()
    }

    async fn list_all_bindings(&self) -> Result<Vec<GroupStrategy>, CoreError> {
        let rows = sqlx::query(
            "SELECT group_id, strategy_id, priority
            FROM group_strategies
            ORDER BY group_id ASC, priority ASC, strategy_id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_error)?;

        rows.iter()
            .map(|row| {
                Ok(GroupStrategy {
                    group_id: row.try_get("group_id").map_err(map_sqlx_error)?,
                    strategy_id: row.try_get("strategy_id").map_err(map_sqlx_error)?,
                    priority: row.try_get("priority").map_err(map_sqlx_error)?,
                })
            })
            .collect()
    }

    async fn set_group_strategies(
        &self,
        group_id: i64,
        bindings: &[(i64, i32)],
    ) -> Result<(), CoreError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx_error)?;
        let exists: Option<i64> =
            sqlx::query_scalar("SELECT id FROM role_groups WHERE id = $1 FOR UPDATE")
                .bind(group_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
        if exists.is_none() {
            return Err(CoreError::NotFound("role group not found".to_string()));
        }

        sqlx::query("DELETE FROM group_strategies WHERE group_id = $1")
            .bind(group_id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

        for &(strategy_id, priority) in bindings {
            sqlx::query(
                "INSERT INTO group_strategies (group_id, strategy_id, priority) VALUES ($1, $2, $3)",
            )
            .bind(group_id)
            .bind(strategy_id)
            .bind(priority)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
        }

        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(())
    }

    async fn is_strategy_allowed_for_group(
        &self,
        group_id: i64,
        strategy_id: i64,
    ) -> Result<bool, CoreError> {
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT 1
            FROM group_strategies gs
            INNER JOIN storage_strategies s ON s.id = gs.strategy_id
            WHERE gs.group_id = $1 AND gs.strategy_id = $2 AND s.is_enabled = TRUE
            LIMIT 1",
        )
        .bind(group_id)
        .bind(strategy_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        Ok(found.is_some())
    }
}

// ---------------------------------------------------------------------------
// UserRepo
// ---------------------------------------------------------------------------

pub(crate) struct PgUserRepo {
    pool: PgPool,
}

impl PgUserRepo {
    pub(crate) fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl UserRepo for PgUserRepo {
    async fn find_by_id(&self, id: i64) -> Result<Option<User>, CoreError> {
        let row = sqlx::query(concat!("SELECT ", user_cols!(), " FROM users WHERE id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_error)?;
        row.as_ref().map(map_user_row).transpose()
    }

    async fn find_by_username(&self, username: &str) -> Result<Option<User>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            user_cols!(),
            " FROM users WHERE username = $1"
        ))
        .bind(username)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_user_row).transpose()
    }

    async fn find_by_email(&self, email: &str) -> Result<Option<User>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            user_cols!(),
            " FROM users WHERE email = $1"
        ))
        .bind(email)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_user_row).transpose()
    }

    async fn count_admins(&self) -> Result<i64, CoreError> {
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin'")
            .fetch_one(&self.pool)
            .await
            .map_err(map_sqlx_error)
    }

    async fn list(&self, pagination: Pagination) -> Result<Page<User>, CoreError> {
        let (limit, offset) = clamp_pagination(pagination.limit, pagination.offset);
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await
            .map_err(map_sqlx_error)?;

        let rows = sqlx::query(concat!(
            "SELECT ",
            user_cols!(),
            " FROM users ORDER BY id ASC LIMIT $1 OFFSET $2"
        ))
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        let items = rows
            .iter()
            .map(map_user_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page::new(items, total))
    }

    async fn create(&self, input: NewUser) -> Result<User, CoreError> {
        let row = sqlx::query(concat!(
            "INSERT INTO users (
                username, email, password_hash, role, group_id, status, created_at, updated_at
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            RETURNING ",
            user_cols!()
        ))
        .bind(&input.username)
        .bind(&input.email)
        .bind(&input.password_hash)
        .bind(input.role.as_str())
        .bind(input.group_id)
        .bind(input.status.as_str())
        .bind(input.now_ms)
        .bind(input.now_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        map_user_row(&row)
    }

    async fn update(
        &self,
        id: i64,
        patch: UpdateUser,
        now_ms: TimestampMs,
    ) -> Result<Option<User>, CoreError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx_error)?;
        let existing_row = sqlx::query(concat!(
            "SELECT ",
            user_cols!(),
            " FROM users WHERE id = $1 FOR UPDATE"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        let Some(existing_row) = existing_row else {
            return Ok(None);
        };
        let existing = map_user_row(&existing_row)?;

        let username = patch.username.unwrap_or(existing.username);
        let email = patch.email.unwrap_or(existing.email);
        let role = patch.role.unwrap_or(existing.role);
        let group_id = patch.group_id.unwrap_or(existing.group_id);
        let status = patch.status.unwrap_or(existing.status);

        let updated_row = sqlx::query(concat!(
            "UPDATE users SET
                username = $1, email = $2, role = $3, group_id = $4, status = $5, updated_at = $6
            WHERE id = $7
            RETURNING ",
            user_cols!()
        ))
        .bind(&username)
        .bind(&email)
        .bind(role.as_str())
        .bind(group_id)
        .bind(status.as_str())
        .bind(now_ms)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(Some(map_user_row(&updated_row)?))
    }

    async fn update_password_and_revoke_sessions(
        &self,
        user_id: i64,
        password_hash: &str,
        now_ms: TimestampMs,
    ) -> Result<u64, CoreError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx_error)?;
        let updated =
            sqlx::query("UPDATE users SET password_hash = $1, updated_at = $2 WHERE id = $3")
                .bind(password_hash)
                .bind(now_ms)
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
        if updated.rows_affected() == 0 {
            return Err(CoreError::NotFound("user not found".to_string()));
        }
        let revoked = sqlx::query("DELETE FROM sessions WHERE user_id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(revoked.rows_affected())
    }

    async fn disable_and_revoke_sessions(
        &self,
        user_id: i64,
        now_ms: TimestampMs,
    ) -> Result<u64, CoreError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx_error)?;
        let updated =
            sqlx::query("UPDATE users SET status = 'disabled', updated_at = $1 WHERE id = $2")
                .bind(now_ms)
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
        if updated.rows_affected() == 0 {
            return Err(CoreError::NotFound("user not found".to_string()));
        }
        let revoked = sqlx::query("DELETE FROM sessions WHERE user_id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(revoked.rows_affected())
    }
}

// ---------------------------------------------------------------------------
// SessionRepo
// ---------------------------------------------------------------------------

pub(crate) struct PgSessionRepo {
    pool: PgPool,
}

impl PgSessionRepo {
    pub(crate) fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl SessionRepo for PgSessionRepo {
    async fn create(&self, input: NewSession) -> Result<Session, CoreError> {
        let row = sqlx::query(concat!(
            "INSERT INTO sessions (
                user_id, token_hash, csrf_token, expires_at, created_at, last_seen_at
            ) VALUES ($1, $2, $3, $4, $5, $6)
            RETURNING ",
            session_cols!()
        ))
        .bind(input.user_id)
        .bind(&input.token_hash)
        .bind(&input.csrf_token)
        .bind(input.expires_at)
        .bind(input.now_ms)
        .bind(input.now_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        map_session_row(&row)
    }

    async fn find_by_token_hash(&self, token_hash: &str) -> Result<Option<Session>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            session_cols!(),
            " FROM sessions WHERE token_hash = $1"
        ))
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_session_row).transpose()
    }

    async fn touch(&self, id: i64, last_seen_at: TimestampMs) -> Result<bool, CoreError> {
        let res = sqlx::query("UPDATE sessions SET last_seen_at = $1 WHERE id = $2")
            .bind(last_seen_at)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() > 0)
    }

    async fn delete_by_id(&self, id: i64) -> Result<bool, CoreError> {
        let res = sqlx::query("DELETE FROM sessions WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() > 0)
    }

    async fn delete_by_token_hash(&self, token_hash: &str) -> Result<bool, CoreError> {
        let res = sqlx::query("DELETE FROM sessions WHERE token_hash = $1")
            .bind(token_hash)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() > 0)
    }

    async fn delete_all_for_user(&self, user_id: i64) -> Result<u64, CoreError> {
        let res = sqlx::query("DELETE FROM sessions WHERE user_id = $1")
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(res.rows_affected())
    }

    async fn purge_expired(&self, now_ms: TimestampMs) -> Result<u64, CoreError> {
        let res = sqlx::query("DELETE FROM sessions WHERE expires_at <= $1")
            .bind(now_ms)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(res.rows_affected())
    }
}

// ---------------------------------------------------------------------------
// ApiTokenRepo
// ---------------------------------------------------------------------------

pub(crate) struct PgApiTokenRepo {
    pool: PgPool,
}

impl PgApiTokenRepo {
    pub(crate) fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl ApiTokenRepo for PgApiTokenRepo {
    async fn create(&self, input: NewApiToken) -> Result<ApiToken, CoreError> {
        let row = sqlx::query(concat!(
            "INSERT INTO api_tokens (
                user_id, name, token_prefix, token_hash, scopes_json, expires_at, created_at
            ) VALUES ($1, $2, $3, $4, $5, $6, $7)
            RETURNING ",
            api_token_cols!()
        ))
        .bind(input.user_id)
        .bind(&input.name)
        .bind(&input.token_prefix)
        .bind(&input.token_hash)
        .bind(Json(&input.scopes))
        .bind(input.expires_at)
        .bind(input.now_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        map_api_token_row(&row)
    }

    async fn find_by_id(&self, id: i64) -> Result<Option<ApiToken>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            api_token_cols!(),
            " FROM api_tokens WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_api_token_row).transpose()
    }

    async fn find_by_token_hash(&self, token_hash: &str) -> Result<Option<ApiToken>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            api_token_cols!(),
            " FROM api_tokens WHERE token_hash = $1"
        ))
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_api_token_row).transpose()
    }

    async fn list_for_user(&self, user_id: i64) -> Result<Vec<ApiToken>, CoreError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            api_token_cols!(),
            " FROM api_tokens
            WHERE user_id = $1
            ORDER BY created_at DESC, id DESC"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        rows.iter().map(map_api_token_row).collect()
    }

    async fn touch_last_used(&self, id: i64, now_ms: TimestampMs) -> Result<bool, CoreError> {
        let res = sqlx::query("UPDATE api_tokens SET last_used_at = $1 WHERE id = $2")
            .bind(now_ms)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() > 0)
    }

    async fn revoke(
        &self,
        id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError> {
        let res = match owner_scope {
            Some(user_id) => {
                sqlx::query(
                    "UPDATE api_tokens SET revoked_at = $1
                    WHERE id = $2 AND user_id = $3 AND revoked_at IS NULL",
                )
                .bind(now_ms)
                .bind(id)
                .bind(user_id)
                .execute(&self.pool)
                .await
            }
            None => {
                sqlx::query(
                    "UPDATE api_tokens SET revoked_at = $1
                    WHERE id = $2 AND revoked_at IS NULL",
                )
                .bind(now_ms)
                .bind(id)
                .execute(&self.pool)
                .await
            }
        }
        .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() > 0)
    }
}
