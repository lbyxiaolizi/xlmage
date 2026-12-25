//! PostgreSQL repositories for `storage_strategies`, `storage_objects`, and `image_variants`.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use xlmage_core::CoreError;
use xlmage_core::model::{
    DecrementRefOutcome, ImageVariant, NewImageVariant, NewStorageObject, NewStorageStrategy,
    StorageObject, StorageStrategy, UpdateStorageStrategy,
};
use xlmage_core::repo::{ImageVariantRepo, StorageObjectRepo, StorageStrategyRepo};
use xlmage_shared::{StorageDriver, StorageObjectState, TimestampMs, VariantKey};

use crate::error::{map_delete_error, map_sqlx_error, map_strategy_error};
use crate::row::{clamp_limit, parse_enum, parse_key_template};

macro_rules! strategy_cols {
    () => {
        "id, name, driver, config_enc, key_version, public_url_base, \
        url_query_suffix, key_template, is_enabled, is_default, created_at, updated_at"
    };
}

macro_rules! object_cols {
    () => {
        "id, owner_id, strategy_id, object_key, blake3, sha256, size_bytes, \
        mime, width, height, is_animated, ref_count, state, created_at, updated_at"
    };
}

macro_rules! variant_cols {
    () => {
        "id, object_id, variant_key, object_key, mime, width, height, size_bytes, created_at"
    };
}

pub(crate) fn map_strategy_row(row: &PgRow) -> Result<StorageStrategy, CoreError> {
    let driver_raw: String = row.try_get("driver").map_err(map_sqlx_error)?;
    let key_tpl_raw: String = row.try_get("key_template").map_err(map_sqlx_error)?;
    Ok(StorageStrategy {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        name: row.try_get("name").map_err(map_sqlx_error)?,
        driver: parse_enum::<StorageDriver>("storage_strategies.driver", &driver_raw)?,
        config_enc: row.try_get("config_enc").map_err(map_sqlx_error)?,
        key_version: row.try_get("key_version").map_err(map_sqlx_error)?,
        public_url_base: row.try_get("public_url_base").map_err(map_sqlx_error)?,
        url_query_suffix: row.try_get("url_query_suffix").map_err(map_sqlx_error)?,
        key_template: parse_key_template("storage_strategies.key_template", key_tpl_raw)?,
        is_enabled: row.try_get("is_enabled").map_err(map_sqlx_error)?,
        is_default: row.try_get("is_default").map_err(map_sqlx_error)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
        updated_at: row.try_get("updated_at").map_err(map_sqlx_error)?,
    })
}

pub(crate) fn map_object_row(row: &PgRow) -> Result<StorageObject, CoreError> {
    let state_raw: String = row.try_get("state").map_err(map_sqlx_error)?;
    Ok(StorageObject {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        owner_id: row.try_get("owner_id").map_err(map_sqlx_error)?,
        strategy_id: row.try_get("strategy_id").map_err(map_sqlx_error)?,
        object_key: row.try_get("object_key").map_err(map_sqlx_error)?,
        blake3: row.try_get("blake3").map_err(map_sqlx_error)?,
        sha256: row.try_get("sha256").map_err(map_sqlx_error)?,
        size_bytes: row.try_get("size_bytes").map_err(map_sqlx_error)?,
        mime: row.try_get("mime").map_err(map_sqlx_error)?,
        width: row.try_get("width").map_err(map_sqlx_error)?,
        height: row.try_get("height").map_err(map_sqlx_error)?,
        is_animated: row.try_get("is_animated").map_err(map_sqlx_error)?,
        ref_count: row.try_get("ref_count").map_err(map_sqlx_error)?,
        state: parse_enum::<StorageObjectState>("storage_objects.state", &state_raw)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
        updated_at: row.try_get("updated_at").map_err(map_sqlx_error)?,
    })
}

fn map_variant_row(row: &PgRow) -> Result<ImageVariant, CoreError> {
    let key_raw: String = row.try_get("variant_key").map_err(map_sqlx_error)?;
    Ok(ImageVariant {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        object_id: row.try_get("object_id").map_err(map_sqlx_error)?,
        variant_key: parse_enum::<VariantKey>("image_variants.variant_key", &key_raw)?,
        object_key: row.try_get("object_key").map_err(map_sqlx_error)?,
        mime: row.try_get("mime").map_err(map_sqlx_error)?,
        width: row.try_get("width").map_err(map_sqlx_error)?,
        height: row.try_get("height").map_err(map_sqlx_error)?,
        size_bytes: row.try_get("size_bytes").map_err(map_sqlx_error)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
    })
}

// ---------------------------------------------------------------------------
// StorageStrategyRepo
// ---------------------------------------------------------------------------

pub(crate) struct PgStorageStrategyRepo {
    pool: PgPool,
}

impl PgStorageStrategyRepo {
    pub(crate) fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl StorageStrategyRepo for PgStorageStrategyRepo {
    async fn find_by_id(&self, id: i64) -> Result<Option<StorageStrategy>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            strategy_cols!(),
            " FROM storage_strategies WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_strategy_row).transpose()
    }

    async fn find_by_name(&self, name: &str) -> Result<Option<StorageStrategy>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            strategy_cols!(),
            " FROM storage_strategies WHERE name = $1"
        ))
        .bind(name)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_strategy_row).transpose()
    }

    async fn find_default(&self) -> Result<Option<StorageStrategy>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            strategy_cols!(),
            " FROM storage_strategies WHERE is_default = TRUE"
        ))
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_strategy_row).transpose()
    }

    async fn list_all(&self) -> Result<Vec<StorageStrategy>, CoreError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            strategy_cols!(),
            " FROM storage_strategies ORDER BY is_default DESC, id ASC"
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        rows.iter().map(map_strategy_row).collect()
    }

    async fn list_enabled(&self) -> Result<Vec<StorageStrategy>, CoreError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            strategy_cols!(),
            " FROM storage_strategies
            WHERE is_enabled = TRUE
            ORDER BY is_default DESC, id ASC"
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        rows.iter().map(map_strategy_row).collect()
    }

    async fn create(&self, input: NewStorageStrategy) -> Result<StorageStrategy, CoreError> {
        let row = sqlx::query(concat!(
            "INSERT INTO storage_strategies (
                name, driver, config_enc, key_version, public_url_base, url_query_suffix,
                key_template, is_enabled, is_default, created_at, updated_at
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
            RETURNING ",
            strategy_cols!()
        ))
        .bind(&input.name)
        .bind(input.driver.as_str())
        .bind(&input.config_enc)
        .bind(input.key_version)
        .bind(&input.public_url_base)
        .bind(&input.url_query_suffix)
        .bind(input.key_template.as_str())
        .bind(input.is_enabled)
        .bind(input.is_default)
        .bind(input.now_ms)
        .bind(input.now_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(map_strategy_error)?;
        map_strategy_row(&row)
    }

    async fn update(
        &self,
        id: i64,
        patch: UpdateStorageStrategy,
        now_ms: TimestampMs,
    ) -> Result<Option<StorageStrategy>, CoreError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx_error)?;
        let existing_row = sqlx::query(concat!(
            "SELECT ",
            strategy_cols!(),
            " FROM storage_strategies WHERE id = $1 FOR UPDATE"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        let Some(existing_row) = existing_row else {
            return Ok(None);
        };
        let existing = map_strategy_row(&existing_row)?;

        let name = patch.name.unwrap_or(existing.name);
        let driver = patch.driver.unwrap_or(existing.driver);
        let config_enc = patch.config_enc.unwrap_or(existing.config_enc);
        let key_version = patch.key_version.unwrap_or(existing.key_version);
        let public_url_base = patch.public_url_base.unwrap_or(existing.public_url_base);
        let url_query_suffix = patch.url_query_suffix.unwrap_or(existing.url_query_suffix);
        let key_template = patch.key_template.unwrap_or(existing.key_template);
        let is_enabled = patch.is_enabled.unwrap_or(existing.is_enabled);
        let is_default = patch.is_default.unwrap_or(existing.is_default);

        let updated_row = sqlx::query(concat!(
            "UPDATE storage_strategies SET
                name = $1, driver = $2, config_enc = $3, key_version = $4, public_url_base = $5,
                url_query_suffix = $6, key_template = $7, is_enabled = $8, is_default = $9,
                updated_at = $10
            WHERE id = $11
            RETURNING ",
            strategy_cols!()
        ))
        .bind(&name)
        .bind(driver.as_str())
        .bind(&config_enc)
        .bind(key_version)
        .bind(&public_url_base)
        .bind(&url_query_suffix)
        .bind(key_template.as_str())
        .bind(is_enabled)
        .bind(is_default)
        .bind(now_ms)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_strategy_error)?;
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(Some(map_strategy_row(&updated_row)?))
    }

    async fn delete(&self, id: i64) -> Result<bool, CoreError> {
        let res = sqlx::query("DELETE FROM storage_strategies WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_delete_error)?;
        Ok(res.rows_affected() > 0)
    }
}

// ---------------------------------------------------------------------------
// StorageObjectRepo
// ---------------------------------------------------------------------------

pub(crate) struct PgStorageObjectRepo {
    pool: PgPool,
}

impl PgStorageObjectRepo {
    pub(crate) fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl StorageObjectRepo for PgStorageObjectRepo {
    async fn find_by_id(&self, id: i64) -> Result<Option<StorageObject>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            object_cols!(),
            " FROM storage_objects WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_object_row).transpose()
    }

    async fn find_active_by_dedup(
        &self,
        owner_id: i64,
        strategy_id: i64,
        blake3: &str,
    ) -> Result<Option<StorageObject>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            object_cols!(),
            " FROM storage_objects
            WHERE owner_id = $1 AND strategy_id = $2 AND blake3 = $3 AND state = 'active'
            LIMIT 1"
        ))
        .bind(owner_id)
        .bind(strategy_id)
        .bind(blake3)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_object_row).transpose()
    }

    async fn create(&self, input: NewStorageObject) -> Result<StorageObject, CoreError> {
        let row = sqlx::query(concat!(
            "INSERT INTO storage_objects (
                owner_id, strategy_id, object_key, blake3, sha256, size_bytes, mime,
                width, height, is_animated, ref_count, state, created_at, updated_at
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 1, 'active', $11, $12)
            RETURNING ",
            object_cols!()
        ))
        .bind(input.owner_id)
        .bind(input.strategy_id)
        .bind(&input.object_key)
        .bind(&input.blake3)
        .bind(&input.sha256)
        .bind(input.size_bytes)
        .bind(&input.mime)
        .bind(input.width)
        .bind(input.height)
        .bind(input.is_animated)
        .bind(input.now_ms)
        .bind(input.now_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        map_object_row(&row)
    }

    async fn increment_active_object_ref(
        &self,
        object_id: i64,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError> {
        let res = sqlx::query(
            "UPDATE storage_objects
            SET ref_count = ref_count + 1, updated_at = $1
            WHERE id = $2 AND state = 'active'",
        )
        .bind(now_ms)
        .bind(object_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() == 1)
    }

    async fn decrement_object_ref_if_active(
        &self,
        object_id: i64,
        now_ms: TimestampMs,
    ) -> Result<DecrementRefOutcome, CoreError> {
        let row = sqlx::query(
            "UPDATE storage_objects
            SET
                ref_count = ref_count - 1,
                state = CASE WHEN ref_count = 1 THEN 'deleting' ELSE state END,
                updated_at = $1
            WHERE id = $2 AND state = 'active' AND ref_count > 0
            RETURNING ref_count, state",
        )
        .bind(now_ms)
        .bind(object_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;

        let Some(row) = row else {
            return Ok(DecrementRefOutcome::NotFoundOrInactive);
        };
        let ref_count: i64 = row.try_get("ref_count").map_err(map_sqlx_error)?;
        let state_raw: String = row.try_get("state").map_err(map_sqlx_error)?;
        let state = parse_enum::<StorageObjectState>("storage_objects.state", &state_raw)?;
        if state == StorageObjectState::Deleting && ref_count == 0 {
            Ok(DecrementRefOutcome::MarkedDeleting { object_id })
        } else {
            Ok(DecrementRefOutcome::Decremented { ref_count })
        }
    }

    async fn mark_deleted(&self, object_id: i64, now_ms: TimestampMs) -> Result<bool, CoreError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx_error)?;
        let res = sqlx::query(
            "UPDATE storage_objects
            SET state = 'deleted', updated_at = $1
            WHERE id = $2 AND state = 'deleting' AND ref_count = 0",
        )
        .bind(now_ms)
        .bind(object_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM image_variants WHERE object_id = $1")
            .bind(object_id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(true)
    }

    async fn list_pending_cleanup(&self, limit: i64) -> Result<Vec<StorageObject>, CoreError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            object_cols!(),
            " FROM storage_objects
            WHERE state = 'deleting' AND ref_count = 0
            ORDER BY updated_at ASC, id ASC
            LIMIT $1"
        ))
        .bind(clamp_limit(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        rows.iter().map(map_object_row).collect()
    }
}

// ---------------------------------------------------------------------------
// ImageVariantRepo
// ---------------------------------------------------------------------------

pub(crate) struct PgImageVariantRepo {
    pool: PgPool,
}

impl PgImageVariantRepo {
    pub(crate) fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl ImageVariantRepo for PgImageVariantRepo {
    async fn upsert(&self, input: NewImageVariant) -> Result<ImageVariant, CoreError> {
        let row = sqlx::query(concat!(
            "INSERT INTO image_variants (
                object_id, variant_key, object_key, mime, width, height, size_bytes, created_at
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ON CONFLICT (object_id, variant_key) DO UPDATE SET
                object_key = EXCLUDED.object_key,
                mime = EXCLUDED.mime,
                width = EXCLUDED.width,
                height = EXCLUDED.height,
                size_bytes = EXCLUDED.size_bytes,
                created_at = EXCLUDED.created_at
            RETURNING ",
            variant_cols!()
        ))
        .bind(input.object_id)
        .bind(input.variant_key.as_str())
        .bind(&input.object_key)
        .bind(&input.mime)
        .bind(input.width)
        .bind(input.height)
        .bind(input.size_bytes)
        .bind(input.now_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        map_variant_row(&row)
    }

    async fn upsert_batch_returning_replaced(
        &self,
        mut inputs: Vec<NewImageVariant>,
    ) -> Result<(Vec<ImageVariant>, Vec<String>), CoreError> {
        if inputs.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        // Acquire locks in deterministic (object_id, variant_key) order to avoid deadlocks.
        inputs.sort_by_key(|v| (v.object_id, v.variant_key.as_str()));

        let mut tx = self.pool.begin().await.map_err(map_sqlx_error)?;
        let mut persisted = Vec::with_capacity(inputs.len());
        let mut candidates = Vec::new();
        let mut seen_replaced = HashSet::new();

        for input in inputs {
            let (variant, existing_key) = upsert_single_in_pg_tx(&mut tx, &input).await?;
            if let Some(old_key) = existing_key
                && old_key != variant.object_key
                && seen_replaced.insert(old_key.clone())
            {
                candidates.push(old_key);
            }
            persisted.push(variant);
        }

        tx.commit().await.map_err(map_sqlx_error)?;

        let mut final_by_slot: HashMap<(i64, VariantKey), &str> = HashMap::new();
        for variant in &persisted {
            final_by_slot.insert(
                (variant.object_id, variant.variant_key),
                variant.object_key.as_str(),
            );
        }
        let active_keys: HashSet<&str> = final_by_slot.into_values().collect();
        let replaced = candidates
            .into_iter()
            .filter(|key| !active_keys.contains(key.as_str()))
            .collect();
        Ok((persisted, replaced))
    }

    async fn find_by_object_and_key(
        &self,
        object_id: i64,
        variant_key: VariantKey,
    ) -> Result<Option<ImageVariant>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            variant_cols!(),
            " FROM image_variants
            WHERE object_id = $1 AND variant_key = $2"
        ))
        .bind(object_id)
        .bind(variant_key.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_variant_row).transpose()
    }

    async fn list_by_object(&self, object_id: i64) -> Result<Vec<ImageVariant>, CoreError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            variant_cols!(),
            " FROM image_variants
            WHERE object_id = $1
            ORDER BY variant_key ASC"
        ))
        .bind(object_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_error)?;
        rows.iter().map(map_variant_row).collect()
    }

    async fn delete_by_object(&self, object_id: i64) -> Result<u64, CoreError> {
        let res = sqlx::query("DELETE FROM image_variants WHERE object_id = $1")
            .bind(object_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(res.rows_affected())
    }
}

/// Inserts a variant row or locks and updates the existing row, returning the true pre-update
/// `object_key` even when two transactions race on an initial INSERT under `READ COMMITTED`.
async fn upsert_single_in_pg_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &NewImageVariant,
) -> Result<(ImageVariant, Option<String>), CoreError> {
    for _ in 0..3 {
        let inserted = sqlx::query(concat!(
            "INSERT INTO image_variants (
                object_id, variant_key, object_key, mime, width, height, size_bytes, created_at
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ON CONFLICT (object_id, variant_key) DO NOTHING
            RETURNING ",
            variant_cols!()
        ))
        .bind(input.object_id)
        .bind(input.variant_key.as_str())
        .bind(&input.object_key)
        .bind(&input.mime)
        .bind(input.width)
        .bind(input.height)
        .bind(input.size_bytes)
        .bind(input.now_ms)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;

        if let Some(row) = inserted {
            return Ok((map_variant_row(&row)?, None));
        }

        let existing_key: Option<String> = sqlx::query_scalar(
            "SELECT object_key FROM image_variants
            WHERE object_id = $1 AND variant_key = $2
            FOR UPDATE",
        )
        .bind(input.object_id)
        .bind(input.variant_key.as_str())
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;

        if let Some(old_key) = existing_key {
            let row = sqlx::query(concat!(
                "UPDATE image_variants SET
                    object_key = $3,
                    mime = $4,
                    width = $5,
                    height = $6,
                    size_bytes = $7,
                    created_at = $8
                WHERE object_id = $1 AND variant_key = $2
                RETURNING ",
                variant_cols!()
            ))
            .bind(input.object_id)
            .bind(input.variant_key.as_str())
            .bind(&input.object_key)
            .bind(&input.mime)
            .bind(input.width)
            .bind(input.height)
            .bind(input.size_bytes)
            .bind(input.now_ms)
            .fetch_one(&mut **tx)
            .await
            .map_err(map_sqlx_error)?;
            return Ok((map_variant_row(&row)?, Some(old_key)));
        }
    }

    Err(CoreError::Conflict(
        "concurrent image variant modification".to_string(),
    ))
}
