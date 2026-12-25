//! SQLite repositories for `jobs`, `audit_logs`, and `settings`.

use async_trait::async_trait;
use sqlx::sqlite::SqliteRow;
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};
use xlmage_core::CoreError;
use xlmage_core::model::{
    AuditLog, AuditLogFilter, Job, JobFailureOutcome, NewAuditLog, NewJob, Page, Pagination,
    Setting,
};
use xlmage_core::repo::{AuditLogRepo, JobRepo, SettingsRepo};
use xlmage_shared::{JobState, JobType, TimestampMs};

use super::begin_immediate;
use crate::error::map_sqlx_error;
use crate::row::{clamp_pagination, parse_enum, parse_json_str, to_json_string, truncate_job_error};

macro_rules! job_cols {
    () => {
        "id, job_type, payload_json, state, attempts, max_attempts, run_after, \
        locked_by, locked_until, last_error, created_at, updated_at"
    };
}

macro_rules! audit_cols {
    () => {
        "id, actor_id, action, target_type, target_id, client_ip, details_json, created_at"
    };
}

macro_rules! setting_cols {
    () => {
        "key, value_json, updated_by, updated_at"
    };
}

pub(crate) fn map_job_row(row: &SqliteRow) -> Result<Job, CoreError> {
    let type_raw: String = row.try_get("job_type").map_err(map_sqlx_error)?;
    let state_raw: String = row.try_get("state").map_err(map_sqlx_error)?;
    let payload_raw: String = row.try_get("payload_json").map_err(map_sqlx_error)?;
    Ok(Job {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        job_type: parse_enum::<JobType>("jobs.job_type", &type_raw)?,
        payload_json: parse_json_str("jobs.payload_json", &payload_raw)?,
        state: parse_enum::<JobState>("jobs.state", &state_raw)?,
        attempts: row.try_get("attempts").map_err(map_sqlx_error)?,
        max_attempts: row.try_get("max_attempts").map_err(map_sqlx_error)?,
        run_after: row.try_get("run_after").map_err(map_sqlx_error)?,
        locked_by: row.try_get("locked_by").map_err(map_sqlx_error)?,
        locked_until: row.try_get("locked_until").map_err(map_sqlx_error)?,
        last_error: row.try_get("last_error").map_err(map_sqlx_error)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
        updated_at: row.try_get("updated_at").map_err(map_sqlx_error)?,
    })
}

fn map_audit_row(row: &SqliteRow) -> Result<AuditLog, CoreError> {
    let details_raw: String = row.try_get("details_json").map_err(map_sqlx_error)?;
    Ok(AuditLog {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        actor_id: row.try_get("actor_id").map_err(map_sqlx_error)?,
        action: row.try_get("action").map_err(map_sqlx_error)?,
        target_type: row.try_get("target_type").map_err(map_sqlx_error)?,
        target_id: row.try_get("target_id").map_err(map_sqlx_error)?,
        client_ip: row.try_get("client_ip").map_err(map_sqlx_error)?,
        details_json: parse_json_str("audit_logs.details_json", &details_raw)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
    })
}

fn map_setting_row(row: &SqliteRow) -> Result<Setting, CoreError> {
    let value_raw: String = row.try_get("value_json").map_err(map_sqlx_error)?;
    Ok(Setting {
        key: row.try_get("key").map_err(map_sqlx_error)?,
        value_json: parse_json_str("settings.value_json", &value_raw)?,
        updated_by: row.try_get("updated_by").map_err(map_sqlx_error)?,
        updated_at: row.try_get("updated_at").map_err(map_sqlx_error)?,
    })
}

fn push_audit_filters(qb: &mut QueryBuilder<Sqlite>, filter: &AuditLogFilter) {
    qb.push(" WHERE 1 = 1");
    if let Some(actor_id) = filter.actor_id {
        qb.push(" AND actor_id = ").push_bind(actor_id);
    }
    if let Some(ref action) = filter.action {
        qb.push(" AND action = ").push_bind(action.clone());
    }
    if let Some(ref target_type) = filter.target_type {
        qb.push(" AND target_type = ")
            .push_bind(target_type.clone());
    }
    if let Some(ref target_id) = filter.target_id {
        qb.push(" AND target_id = ").push_bind(target_id.clone());
    }
}

// ---------------------------------------------------------------------------
// JobRepo
// ---------------------------------------------------------------------------

pub(crate) struct SqliteJobRepo {
    read_pool: SqlitePool,
    write_pool: SqlitePool,
}

impl SqliteJobRepo {
    pub(crate) fn new(read_pool: SqlitePool, write_pool: SqlitePool) -> Self {
        Self { read_pool, write_pool }
    }
}

#[async_trait]
impl JobRepo for SqliteJobRepo {
    async fn enqueue(&self, input: NewJob) -> Result<Job, CoreError> {
        let payload_json = to_json_string("jobs.payload_json", &input.payload_json)?;
        let row = sqlx::query(concat!(
            "INSERT INTO jobs (
                job_type, payload_json, state, attempts, max_attempts, run_after,
                created_at, updated_at
            ) VALUES (?, ?, 'queued', 0, ?, ?, ?, ?)
            RETURNING ",
            job_cols!()
        ))
        .bind(input.job_type.as_str())
        .bind(&payload_json)
        .bind(input.max_attempts.max(1))
        .bind(input.run_after)
        .bind(input.now_ms)
        .bind(input.now_ms)
        .fetch_one(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        map_job_row(&row)
    }

    async fn claim_next_jobs(
        &self,
        worker_id: &str,
        limit: usize,
        lease_ms: i64,
        now_ms: TimestampMs,
    ) -> Result<Vec<Job>, CoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let capped_limit = limit.min(500) as i64;
        let locked_until = now_ms.saturating_add(lease_ms.max(1));

        let mut tx = begin_immediate(&self.write_pool).await?;
        let rows = sqlx::query(concat!(
            "WITH candidates AS (
                SELECT id FROM jobs
                WHERE state = 'queued' AND run_after <= ?
                ORDER BY run_after ASC, id ASC
                LIMIT ?
            )
            UPDATE jobs
            SET
                state = 'running',
                attempts = attempts + 1,
                locked_by = ?,
                locked_until = ?,
                updated_at = ?
            WHERE id IN (SELECT id FROM candidates) AND state = 'queued'
            RETURNING ",
            job_cols!()
        ))
        .bind(now_ms)
        .bind(capped_limit)
        .bind(worker_id)
        .bind(locked_until)
        .bind(now_ms)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        tx.commit().await.map_err(map_sqlx_error)?;

        let mut jobs = rows
            .iter()
            .map(map_job_row)
            .collect::<Result<Vec<_>, _>>()?;
        jobs.sort_by_key(|j| (j.run_after, j.id));
        Ok(jobs)
    }

    async fn renew_lease(
        &self,
        job_id: i64,
        worker_id: &str,
        now_ms: TimestampMs,
        lease_ms: i64,
    ) -> Result<bool, CoreError> {
        let locked_until = now_ms.saturating_add(lease_ms.max(1));
        let res = sqlx::query(
            "UPDATE jobs
            SET locked_until = ?, updated_at = ?
            WHERE id = ? AND state = 'running' AND locked_by = ?",
        )
        .bind(locked_until)
        .bind(now_ms)
        .bind(job_id)
        .bind(worker_id)
        .execute(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() > 0)
    }

    async fn complete(
        &self,
        job_id: i64,
        worker_id: &str,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError> {
        let res = sqlx::query(
            "UPDATE jobs
            SET state = 'done', locked_by = NULL, locked_until = NULL,
                last_error = NULL, updated_at = ?
            WHERE id = ? AND state = 'running' AND locked_by = ?",
        )
        .bind(now_ms)
        .bind(job_id)
        .bind(worker_id)
        .execute(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() > 0)
    }

    async fn fail_with_backoff(
        &self,
        job_id: i64,
        worker_id: &str,
        error_msg: &str,
        next_run_after: TimestampMs,
        now_ms: TimestampMs,
    ) -> Result<JobFailureOutcome, CoreError> {
        let err_trimmed = truncate_job_error(error_msg);
        let row = sqlx::query(
            "UPDATE jobs
            SET
                state = CASE WHEN attempts < max_attempts THEN 'queued' ELSE 'failed' END,
                run_after = CASE WHEN attempts < max_attempts THEN ? ELSE run_after END,
                locked_by = NULL,
                locked_until = NULL,
                last_error = ?,
                updated_at = ?
            WHERE id = ? AND state = 'running' AND locked_by = ?
            RETURNING state, attempts, run_after",
        )
        .bind(next_run_after)
        .bind(err_trimmed)
        .bind(now_ms)
        .bind(job_id)
        .bind(worker_id)
        .fetch_optional(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;

        let Some(row) = row else {
            return Ok(JobFailureOutcome::NotFound);
        };
        let state_raw: String = row.try_get("state").map_err(map_sqlx_error)?;
        let attempts: i32 = row.try_get("attempts").map_err(map_sqlx_error)?;
        let run_after: TimestampMs = row.try_get("run_after").map_err(map_sqlx_error)?;
        match parse_enum::<JobState>("jobs.state", &state_raw)? {
            JobState::Queued => Ok(JobFailureOutcome::Requeued {
                run_after,
                attempts,
            }),
            JobState::Failed => Ok(JobFailureOutcome::Failed { attempts }),
            _ => Ok(JobFailureOutcome::NotFound),
        }
    }

    async fn requeue_expired_leases(&self, now_ms: TimestampMs) -> Result<u64, CoreError> {
        let res = sqlx::query(
            "UPDATE jobs
            SET state = 'queued', locked_by = NULL, locked_until = NULL,
                run_after = ?, updated_at = ?
            WHERE state = 'running' AND locked_until IS NOT NULL AND locked_until <= ?",
        )
        .bind(now_ms)
        .bind(now_ms)
        .bind(now_ms)
        .execute(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        Ok(res.rows_affected())
    }

    async fn retry_failed(
        &self,
        job_id: i64,
        now_ms: TimestampMs,
    ) -> Result<Option<Job>, CoreError> {
        let row = sqlx::query(concat!(
            "UPDATE jobs
            SET state = 'queued', attempts = 0, run_after = ?, locked_by = NULL,
                locked_until = NULL, last_error = NULL, updated_at = ?
            WHERE id = ? AND state = 'failed'
            RETURNING ",
            job_cols!()
        ))
        .bind(now_ms)
        .bind(now_ms)
        .bind(job_id)
        .fetch_optional(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_job_row).transpose()
    }

    async fn find_by_id(&self, job_id: i64) -> Result<Option<Job>, CoreError> {
        let row = sqlx::query(concat!("SELECT ", job_cols!(), " FROM jobs WHERE id = ?"))
            .bind(job_id)
            .fetch_optional(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;
        row.as_ref().map(map_job_row).transpose()
    }

    async fn list(
        &self,
        state: Option<JobState>,
        job_type: Option<JobType>,
        pagination: Pagination,
    ) -> Result<Page<Job>, CoreError> {
        let (limit, offset) = clamp_pagination(pagination.limit, pagination.offset);

        let mut count_qb: QueryBuilder<Sqlite> =
            QueryBuilder::new("SELECT COUNT(*) FROM jobs WHERE 1 = 1");
        if let Some(s) = state {
            count_qb.push(" AND state = ").push_bind(s.as_str());
        }
        if let Some(t) = job_type {
            count_qb.push(" AND job_type = ").push_bind(t.as_str());
        }
        let total: i64 = count_qb
            .build_query_scalar()
            .fetch_one(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;

        let mut list_qb: QueryBuilder<Sqlite> =
            QueryBuilder::new(concat!("SELECT ", job_cols!(), " FROM jobs WHERE 1 = 1"));
        if let Some(s) = state {
            list_qb.push(" AND state = ").push_bind(s.as_str());
        }
        if let Some(t) = job_type {
            list_qb.push(" AND job_type = ").push_bind(t.as_str());
        }
        list_qb
            .push(" ORDER BY created_at DESC, id DESC LIMIT ")
            .push_bind(limit)
            .push(" OFFSET ")
            .push_bind(offset);

        let rows = list_qb
            .build()
            .fetch_all(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;
        let items = rows
            .iter()
            .map(map_job_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page::new(items, total))
    }
}

// ---------------------------------------------------------------------------
// AuditLogRepo
// ---------------------------------------------------------------------------

pub(crate) struct SqliteAuditLogRepo {
    read_pool: SqlitePool,
    write_pool: SqlitePool,
}

impl SqliteAuditLogRepo {
    pub(crate) fn new(read_pool: SqlitePool, write_pool: SqlitePool) -> Self {
        Self { read_pool, write_pool }
    }
}

#[async_trait]
impl AuditLogRepo for SqliteAuditLogRepo {
    async fn record(&self, entry: NewAuditLog) -> Result<AuditLog, CoreError> {
        let details_json = to_json_string("audit_logs.details_json", &entry.details_json)?;
        let row = sqlx::query(concat!(
            "INSERT INTO audit_logs (
                actor_id, action, target_type, target_id, client_ip, details_json, created_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?)
            RETURNING ",
            audit_cols!()
        ))
        .bind(entry.actor_id)
        .bind(&entry.action)
        .bind(&entry.target_type)
        .bind(&entry.target_id)
        .bind(&entry.client_ip)
        .bind(&details_json)
        .bind(entry.now_ms)
        .fetch_one(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        map_audit_row(&row)
    }

    async fn list(
        &self,
        filter: &AuditLogFilter,
        pagination: Pagination,
    ) -> Result<Page<AuditLog>, CoreError> {
        let (limit, offset) = clamp_pagination(pagination.limit, pagination.offset);

        let mut count_qb: QueryBuilder<Sqlite> =
            QueryBuilder::new("SELECT COUNT(*) FROM audit_logs");
        push_audit_filters(&mut count_qb, filter);
        let total: i64 = count_qb
            .build_query_scalar()
            .fetch_one(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;

        let mut list_qb: QueryBuilder<Sqlite> =
            QueryBuilder::new(concat!("SELECT ", audit_cols!(), " FROM audit_logs"));
        push_audit_filters(&mut list_qb, filter);
        list_qb
            .push(" ORDER BY created_at DESC, id DESC LIMIT ")
            .push_bind(limit)
            .push(" OFFSET ")
            .push_bind(offset);

        let rows = list_qb
            .build()
            .fetch_all(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;
        let items = rows
            .iter()
            .map(map_audit_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page::new(items, total))
    }
}

// ---------------------------------------------------------------------------
// SettingsRepo
// ---------------------------------------------------------------------------

pub(crate) struct SqliteSettingsRepo {
    read_pool: SqlitePool,
    write_pool: SqlitePool,
}

impl SqliteSettingsRepo {
    pub(crate) fn new(read_pool: SqlitePool, write_pool: SqlitePool) -> Self {
        Self { read_pool, write_pool }
    }
}

#[async_trait]
impl SettingsRepo for SqliteSettingsRepo {
    async fn get(&self, key: &str) -> Result<Option<Setting>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            setting_cols!(),
            " FROM settings WHERE key = ?"
        ))
        .bind(key)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_setting_row).transpose()
    }

    async fn list_all(&self) -> Result<Vec<Setting>, CoreError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            setting_cols!(),
            " FROM settings ORDER BY key ASC"
        ))
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        rows.iter().map(map_setting_row).collect()
    }

    async fn set(
        &self,
        key: &str,
        value_json: serde_json::Value,
        updated_by: Option<i64>,
        now_ms: TimestampMs,
    ) -> Result<Setting, CoreError> {
        let value_str = to_json_string("settings.value_json", &value_json)?;
        let row = sqlx::query(concat!(
            "INSERT INTO settings (key, value_json, updated_by, updated_at)
            VALUES (?, ?, ?, ?)
            ON CONFLICT (key) DO UPDATE SET
                value_json = EXCLUDED.value_json,
                updated_by = EXCLUDED.updated_by,
                updated_at = EXCLUDED.updated_at
            RETURNING ",
            setting_cols!()
        ))
        .bind(key)
        .bind(&value_str)
        .bind(updated_by)
        .bind(now_ms)
        .fetch_one(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        map_setting_row(&row)
    }

    async fn delete(&self, key: &str) -> Result<bool, CoreError> {
        let res = sqlx::query("DELETE FROM settings WHERE key = ?")
            .bind(key)
            .execute(&self.write_pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() > 0)
    }
}
