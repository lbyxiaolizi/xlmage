//! SQLite repositories for `albums`, `album_images`, `images`, and `share_links`.

use std::collections::HashMap;

use async_trait::async_trait;
use sqlx::sqlite::SqliteRow;
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};
use xlmage_core::CoreError;
use xlmage_core::model::{
    Album, AlbumImage, DeleteImageOutcome, ImageFilter, ImageRecord, ImageWithObject, Job,
    JobPayload, MimeStats, NewAlbum, NewImageRecord, NewJob, NewShareLink, NewStorageObject,
    OwnerScope, Page, Pagination, RestoreImageOutcome, ShareLink, StorageObject,
    StorageStatsOverview, StrategyStats, UpdateAlbum, UpdateImageRecord,
};
use xlmage_core::repo::{AlbumRepo, ImageRepo, ShareLinkRepo};
use xlmage_shared::{
    AlbumVisibility, ImageSort, ImageState, ImageVisibility, JobType, ShareTargetType, ShortId,
    StorageDriver, StorageObjectState, TimestampMs,
};

const SQLITE_IN_BATCH_SIZE: usize = 500;

async fn find_short_ids_in_batches(
    pool: &SqlitePool,
    select_prefix: &'static str,
    col_label: &'static str,
    ids: &[i64],
) -> Result<HashMap<i64, ShortId>, CoreError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(SQLITE_IN_BATCH_SIZE) {
        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(select_prefix);
        let mut sep = qb.separated(", ");
        for &id in chunk {
            sep.push_bind(id);
        }
        sep.push_unseparated(")");
        let rows = qb
            .build()
            .fetch_all(pool)
            .await
            .map_err(map_sqlx_error)?;
        for row in rows {
            let id: i64 = row.try_get("id").map_err(map_sqlx_error)?;
            let raw: String = row.try_get("short_id").map_err(map_sqlx_error)?;
            out.insert(id, parse_short_id(col_label, raw)?);
        }
    }
    Ok(out)
}

use super::begin_immediate;
use super::repos_ops::map_job_row;
use super::repos_storage::map_object_row;
use crate::error::map_sqlx_error;
use crate::row::{
    bind_variant_job_object_id, clamp_limit, clamp_pagination, escape_like_pattern, parse_enum,
    parse_share_code, parse_short_id, to_json_string, validate_mvp_image_visibility,
};

macro_rules! album_cols {
    () => {
        "id, short_id, owner_id, name, description, visibility, created_at, updated_at"
    };
}

macro_rules! image_cols {
    () => {
        "id, short_id, object_id, owner_id, original_filename, visibility, \
        state, delete_token_hash, expires_at, deleted_at, created_at, updated_at"
    };
}

macro_rules! image_object_join_cols {
    () => {
        "i.id AS i_id, i.short_id AS i_short_id, i.object_id AS i_object_id, \
        i.owner_id AS i_owner_id, i.original_filename AS i_original_filename, \
        i.visibility AS i_visibility, i.state AS i_state, \
        i.delete_token_hash AS i_delete_token_hash, i.expires_at AS i_expires_at, \
        i.deleted_at AS i_deleted_at, i.created_at AS i_created_at, i.updated_at AS i_updated_at, \
        o.id AS o_id, o.owner_id AS o_owner_id, o.strategy_id AS o_strategy_id, \
        o.object_key AS o_object_key, o.blake3 AS o_blake3, o.sha256 AS o_sha256, \
        o.size_bytes AS o_size_bytes, o.mime AS o_mime, o.width AS o_width, o.height AS o_height, \
        o.is_animated AS o_is_animated, o.ref_count AS o_ref_count, o.state AS o_state, \
        o.created_at AS o_created_at, o.updated_at AS o_updated_at"
    };
}

macro_rules! share_cols {
    () => {
        "id, code, target_type, target_id, owner_id, password_hash, \
        expires_at, revoked_at, created_at"
    };
}

fn map_album_row(row: &SqliteRow) -> Result<Album, CoreError> {
    let short_id_raw: String = row.try_get("short_id").map_err(map_sqlx_error)?;
    let vis_raw: String = row.try_get("visibility").map_err(map_sqlx_error)?;
    Ok(Album {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        short_id: parse_short_id("albums.short_id", short_id_raw)?,
        owner_id: row.try_get("owner_id").map_err(map_sqlx_error)?,
        name: row.try_get("name").map_err(map_sqlx_error)?,
        description: row.try_get("description").map_err(map_sqlx_error)?,
        visibility: parse_enum::<AlbumVisibility>("albums.visibility", &vis_raw)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
        updated_at: row.try_get("updated_at").map_err(map_sqlx_error)?,
    })
}

fn map_image_row(row: &SqliteRow) -> Result<ImageRecord, CoreError> {
    let short_id_raw: String = row.try_get("short_id").map_err(map_sqlx_error)?;
    let vis_raw: String = row.try_get("visibility").map_err(map_sqlx_error)?;
    let state_raw: String = row.try_get("state").map_err(map_sqlx_error)?;
    Ok(ImageRecord {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        short_id: parse_short_id("images.short_id", short_id_raw)?,
        object_id: row.try_get("object_id").map_err(map_sqlx_error)?,
        owner_id: row.try_get("owner_id").map_err(map_sqlx_error)?,
        original_filename: row.try_get("original_filename").map_err(map_sqlx_error)?,
        visibility: parse_enum::<ImageVisibility>("images.visibility", &vis_raw)?,
        state: parse_enum::<ImageState>("images.state", &state_raw)?,
        delete_token_hash: row.try_get("delete_token_hash").map_err(map_sqlx_error)?,
        expires_at: row.try_get("expires_at").map_err(map_sqlx_error)?,
        deleted_at: row.try_get("deleted_at").map_err(map_sqlx_error)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
        updated_at: row.try_get("updated_at").map_err(map_sqlx_error)?,
    })
}

fn map_image_with_object_row(row: &SqliteRow) -> Result<ImageWithObject, CoreError> {
    let i_short_id_raw: String = row.try_get("i_short_id").map_err(map_sqlx_error)?;
    let i_vis_raw: String = row.try_get("i_visibility").map_err(map_sqlx_error)?;
    let i_state_raw: String = row.try_get("i_state").map_err(map_sqlx_error)?;
    let o_state_raw: String = row.try_get("o_state").map_err(map_sqlx_error)?;

    let image = ImageRecord {
        id: row.try_get("i_id").map_err(map_sqlx_error)?,
        short_id: parse_short_id("images.short_id", i_short_id_raw)?,
        object_id: row.try_get("i_object_id").map_err(map_sqlx_error)?,
        owner_id: row.try_get("i_owner_id").map_err(map_sqlx_error)?,
        original_filename: row.try_get("i_original_filename").map_err(map_sqlx_error)?,
        visibility: parse_enum::<ImageVisibility>("images.visibility", &i_vis_raw)?,
        state: parse_enum::<ImageState>("images.state", &i_state_raw)?,
        delete_token_hash: row.try_get("i_delete_token_hash").map_err(map_sqlx_error)?,
        expires_at: row.try_get("i_expires_at").map_err(map_sqlx_error)?,
        deleted_at: row.try_get("i_deleted_at").map_err(map_sqlx_error)?,
        created_at: row.try_get("i_created_at").map_err(map_sqlx_error)?,
        updated_at: row.try_get("i_updated_at").map_err(map_sqlx_error)?,
    };

    let object = StorageObject {
        id: row.try_get("o_id").map_err(map_sqlx_error)?,
        owner_id: row.try_get("o_owner_id").map_err(map_sqlx_error)?,
        strategy_id: row.try_get("o_strategy_id").map_err(map_sqlx_error)?,
        object_key: row.try_get("o_object_key").map_err(map_sqlx_error)?,
        blake3: row.try_get("o_blake3").map_err(map_sqlx_error)?,
        sha256: row.try_get("o_sha256").map_err(map_sqlx_error)?,
        size_bytes: row.try_get("o_size_bytes").map_err(map_sqlx_error)?,
        mime: row.try_get("o_mime").map_err(map_sqlx_error)?,
        width: row.try_get("o_width").map_err(map_sqlx_error)?,
        height: row.try_get("o_height").map_err(map_sqlx_error)?,
        is_animated: row.try_get("o_is_animated").map_err(map_sqlx_error)?,
        ref_count: row.try_get("o_ref_count").map_err(map_sqlx_error)?,
        state: parse_enum::<StorageObjectState>("storage_objects.state", &o_state_raw)?,
        created_at: row.try_get("o_created_at").map_err(map_sqlx_error)?,
        updated_at: row.try_get("o_updated_at").map_err(map_sqlx_error)?,
    };

    Ok(ImageWithObject { image, object })
}

fn map_share_row(row: &SqliteRow) -> Result<ShareLink, CoreError> {
    let code_raw: String = row.try_get("code").map_err(map_sqlx_error)?;
    let target_raw: String = row.try_get("target_type").map_err(map_sqlx_error)?;
    Ok(ShareLink {
        id: row.try_get("id").map_err(map_sqlx_error)?,
        code: parse_share_code("share_links.code", code_raw)?,
        target_type: parse_enum::<ShareTargetType>("share_links.target_type", &target_raw)?,
        target_id: row.try_get("target_id").map_err(map_sqlx_error)?,
        owner_id: row.try_get("owner_id").map_err(map_sqlx_error)?,
        password_hash: row.try_get("password_hash").map_err(map_sqlx_error)?,
        expires_at: row.try_get("expires_at").map_err(map_sqlx_error)?,
        revoked_at: row.try_get("revoked_at").map_err(map_sqlx_error)?,
        created_at: row.try_get("created_at").map_err(map_sqlx_error)?,
    })
}

fn push_image_filters(qb: &mut QueryBuilder<Sqlite>, filter: &ImageFilter) {
    qb.push(" WHERE 1 = 1");
    if let Some(owner_id) = filter.owner_id {
        qb.push(" AND i.owner_id = ").push_bind(owner_id);
    }
    if let Some(visibility) = filter.visibility {
        qb.push(" AND i.visibility = ")
            .push_bind(visibility.as_str().to_string());
    }
    if let Some(state) = filter.state {
        qb.push(" AND i.state = ")
            .push_bind(state.as_str().to_string());
    }
    if let Some(album_id) = filter.album_id {
        qb.push(" AND EXISTS (SELECT 1 FROM album_images ai WHERE ai.album_id = ")
            .push_bind(album_id)
            .push(" AND ai.image_id = i.id)");
    }
    if let Some(strategy_id) = filter.strategy_id {
        qb.push(" AND o.strategy_id = ").push_bind(strategy_id);
    }
    if let Some(ref needle) = filter.filename_contains
        && !needle.is_empty()
    {
        let escaped = escape_like_pattern(needle);
        qb.push(" AND LOWER(i.original_filename) LIKE LOWER(")
            .push_bind(escaped)
            .push(") ESCAPE '\\'");
    }
    if filter.exclude_deleted {
        qb.push(" AND i.state != 'deleted'");
    }
    if let Some(now_ms) = filter.unexpired_at_ms {
        qb.push(" AND (i.expires_at IS NULL OR i.expires_at > ")
            .push_bind(now_ms)
            .push(")");
    }
    if let Some(ref mime) = filter.mime_eq {
        qb.push(" AND o.mime = ").push_bind(mime.clone());
    }
    if filter.animated_only {
        qb.push(" AND o.is_animated = 1");
    }
}

fn image_sort_order_by(sort: ImageSort) -> &'static str {
    match sort {
        ImageSort::Newest => " ORDER BY i.created_at DESC, i.id DESC LIMIT ",
        ImageSort::Oldest => " ORDER BY i.created_at ASC, i.id ASC LIMIT ",
        ImageSort::SizeDesc => " ORDER BY o.size_bytes DESC, i.id DESC LIMIT ",
        ImageSort::SizeAsc => " ORDER BY o.size_bytes ASC, i.id ASC LIMIT ",
    }
}

// ---------------------------------------------------------------------------
// AlbumRepo
// ---------------------------------------------------------------------------

pub(crate) struct SqliteAlbumRepo {
    read_pool: SqlitePool,
    write_pool: SqlitePool,
}

impl SqliteAlbumRepo {
    pub(crate) fn new(read_pool: SqlitePool, write_pool: SqlitePool) -> Self {
        Self { read_pool, write_pool }
    }
}

#[async_trait]
impl AlbumRepo for SqliteAlbumRepo {
    async fn find_by_id(&self, id: i64) -> Result<Option<Album>, CoreError> {
        let row = sqlx::query(concat!("SELECT ", album_cols!(), " FROM albums WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;
        row.as_ref().map(map_album_row).transpose()
    }

    async fn find_by_short_id(&self, short_id: &str) -> Result<Option<Album>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            album_cols!(),
            " FROM albums WHERE short_id = ?"
        ))
        .bind(short_id)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_album_row).transpose()
    }

    async fn list_for_owner(
        &self,
        owner_id: i64,
        pagination: Pagination,
    ) -> Result<Page<Album>, CoreError> {
        let (limit, offset) = clamp_pagination(pagination.limit, pagination.offset);
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM albums WHERE owner_id = ?")
            .bind(owner_id)
            .fetch_one(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;

        let rows = sqlx::query(concat!(
            "SELECT ",
            album_cols!(),
            " FROM albums
            WHERE owner_id = ?
            ORDER BY created_at DESC, id DESC
            LIMIT ? OFFSET ?"
        ))
        .bind(owner_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        let items = rows
            .iter()
            .map(map_album_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page::new(items, total))
    }

    async fn count_images(&self, album_id: i64) -> Result<i64, CoreError> {
        sqlx::query_scalar(
            "SELECT COUNT(*)
            FROM album_images ai
            INNER JOIN images i ON i.id = ai.image_id
            WHERE ai.album_id = ? AND i.state != 'deleted'",
        )
        .bind(album_id)
        .fetch_one(&self.read_pool)
        .await
        .map_err(map_sqlx_error)
    }

    async fn count_images_batch(
        &self,
        album_ids: &[i64],
    ) -> Result<HashMap<i64, i64>, CoreError> {
        if album_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut counts = HashMap::new();
        for chunk in album_ids.chunks(SQLITE_IN_BATCH_SIZE) {
            let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
                "SELECT ai.album_id, COUNT(*) AS cnt \
                FROM album_images ai \
                INNER JOIN images i ON i.id = ai.image_id \
                WHERE i.state != 'deleted' AND ai.album_id IN (",
            );
            let mut sep = qb.separated(", ");
            for &id in chunk {
                sep.push_bind(id);
            }
            sep.push_unseparated(") GROUP BY ai.album_id");
            let rows = qb
                .build()
                .fetch_all(&self.read_pool)
                .await
                .map_err(map_sqlx_error)?;
            for row in rows {
                let album_id: i64 = row.try_get("album_id").map_err(map_sqlx_error)?;
                let cnt: i64 = row.try_get("cnt").map_err(map_sqlx_error)?;
                counts.insert(album_id, cnt);
            }
        }
        Ok(counts)
    }

    async fn find_short_ids_by_ids(&self, ids: &[i64]) -> Result<HashMap<i64, ShortId>, CoreError> {
        find_short_ids_in_batches(
            &self.read_pool,
            "SELECT id, short_id FROM albums WHERE id IN (",
            "albums.short_id",
            ids,
        )
        .await
    }

    async fn create(&self, input: NewAlbum) -> Result<Album, CoreError> {
        let row = sqlx::query(concat!(
            "INSERT INTO albums (
                short_id, owner_id, name, description, visibility, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?)
            RETURNING ",
            album_cols!()
        ))
        .bind(input.short_id.as_str())
        .bind(input.owner_id)
        .bind(&input.name)
        .bind(&input.description)
        .bind(input.visibility.as_str())
        .bind(input.now_ms)
        .bind(input.now_ms)
        .fetch_one(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        map_album_row(&row)
    }

    async fn update(
        &self,
        id: i64,
        owner_scope: OwnerScope,
        patch: UpdateAlbum,
        now_ms: TimestampMs,
    ) -> Result<Option<Album>, CoreError> {
        let mut tx = begin_immediate(&self.write_pool).await?;
        let existing_row = match owner_scope {
            Some(owner_id) => {
                sqlx::query(concat!(
                    "SELECT ",
                    album_cols!(),
                    " FROM albums WHERE id = ? AND owner_id = ?"
                ))
                .bind(id)
                .bind(owner_id)
                .fetch_optional(&mut *tx)
                .await
            }
            None => {
                sqlx::query(concat!("SELECT ", album_cols!(), " FROM albums WHERE id = ?"))
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await
            }
        }
        .map_err(map_sqlx_error)?;

        let Some(existing_row) = existing_row else {
            return Ok(None);
        };
        let existing = map_album_row(&existing_row)?;

        let name = patch.name.unwrap_or(existing.name);
        let description = patch.description.unwrap_or(existing.description);
        let visibility = patch.visibility.unwrap_or(existing.visibility);

        let updated_row = sqlx::query(concat!(
            "UPDATE albums SET name = ?, description = ?, visibility = ?, updated_at = ?
            WHERE id = ?
            RETURNING ",
            album_cols!()
        ))
        .bind(&name)
        .bind(&description)
        .bind(visibility.as_str())
        .bind(now_ms)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(Some(map_album_row(&updated_row)?))
    }

    async fn delete_and_revoke_shares(
        &self,
        album_id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError> {
        let mut tx = begin_immediate(&self.write_pool).await?;
        let res = match owner_scope {
            Some(owner_id) => {
                sqlx::query("DELETE FROM albums WHERE id = ? AND owner_id = ?")
                    .bind(album_id)
                    .bind(owner_id)
                    .execute(&mut *tx)
                    .await
            }
            None => {
                sqlx::query("DELETE FROM albums WHERE id = ?")
                    .bind(album_id)
                    .execute(&mut *tx)
                    .await
            }
        }
        .map_err(map_sqlx_error)?;

        if res.rows_affected() == 0 {
            return Ok(false);
        }

        sqlx::query(
            "UPDATE share_links SET revoked_at = ?
            WHERE target_type = 'album' AND target_id = ? AND revoked_at IS NULL",
        )
        .bind(now_ms)
        .bind(album_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(true)
    }

    async fn add_images(
        &self,
        album_id: i64,
        image_ids: &[i64],
        now_ms: TimestampMs,
    ) -> Result<u64, CoreError> {
        if image_ids.is_empty() {
            return Ok(0);
        }
        let mut tx = begin_immediate(&self.write_pool).await?;
        let mut next_order: i32 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sort_order) + 1, 0) FROM album_images WHERE album_id = ?",
        )
        .bind(album_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

        let mut inserted = 0_u64;
        for &image_id in image_ids {
            let res = sqlx::query(
                "INSERT INTO album_images (album_id, image_id, sort_order, added_at)
                VALUES (?, ?, ?, ?)
                ON CONFLICT (album_id, image_id) DO NOTHING",
            )
            .bind(album_id)
            .bind(image_id)
            .bind(next_order)
            .bind(now_ms)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
            if res.rows_affected() > 0 {
                inserted += res.rows_affected();
                next_order = next_order.saturating_add(1);
            }
        }
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(inserted)
    }

    async fn remove_image(&self, album_id: i64, image_id: i64) -> Result<bool, CoreError> {
        let res = sqlx::query("DELETE FROM album_images WHERE album_id = ? AND image_id = ?")
            .bind(album_id)
            .bind(image_id)
            .execute(&self.write_pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() > 0)
    }

    async fn remove_images(&self, album_id: i64, image_ids: &[i64]) -> Result<u64, CoreError> {
        if image_ids.is_empty() {
            return Ok(0);
        }
        let mut tx = begin_immediate(&self.write_pool).await?;
        let mut removed = 0_u64;
        for &image_id in image_ids {
            let res = sqlx::query("DELETE FROM album_images WHERE album_id = ? AND image_id = ?")
                .bind(album_id)
                .bind(image_id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
            removed += res.rows_affected();
        }
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(removed)
    }

    async fn list_album_links(&self, album_id: i64) -> Result<Vec<AlbumImage>, CoreError> {
        let rows = sqlx::query(
            "SELECT album_id, image_id, sort_order, added_at
            FROM album_images
            WHERE album_id = ?
            ORDER BY sort_order ASC, added_at ASC, image_id ASC",
        )
        .bind(album_id)
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        rows.iter()
            .map(|row| {
                Ok(AlbumImage {
                    album_id: row.try_get("album_id").map_err(map_sqlx_error)?,
                    image_id: row.try_get("image_id").map_err(map_sqlx_error)?,
                    sort_order: row.try_get("sort_order").map_err(map_sqlx_error)?,
                    added_at: row.try_get("added_at").map_err(map_sqlx_error)?,
                })
            })
            .collect()
    }

    async fn list_album_ids_for_image(&self, image_id: i64) -> Result<Vec<i64>, CoreError> {
        sqlx::query_scalar(
            "SELECT album_id FROM album_images WHERE image_id = ? ORDER BY album_id ASC",
        )
        .bind(image_id)
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)
    }

    async fn list_short_ids_for_image(&self, image_id: i64) -> Result<Vec<ShortId>, CoreError> {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT a.short_id
            FROM album_images ai
            INNER JOIN albums a ON a.id = ai.album_id
            WHERE ai.image_id = ?
            ORDER BY a.id ASC",
        )
        .bind(image_id)
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        rows.into_iter()
            .map(|raw| parse_short_id("albums.short_id", raw))
            .collect()
    }

    async fn list_images(
        &self,
        album_id: i64,
        pagination: Pagination,
    ) -> Result<Page<ImageWithObject>, CoreError> {
        let (limit, offset) = clamp_pagination(pagination.limit, pagination.offset);
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
            FROM album_images ai
            INNER JOIN images i ON i.id = ai.image_id
            WHERE ai.album_id = ? AND i.state != 'deleted'",
        )
        .bind(album_id)
        .fetch_one(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;

        let rows = sqlx::query(concat!(
            "SELECT ",
            image_object_join_cols!(),
            " FROM album_images ai
            INNER JOIN images i ON i.id = ai.image_id
            INNER JOIN storage_objects o ON o.id = i.object_id
            WHERE ai.album_id = ? AND i.state != 'deleted'
            ORDER BY ai.sort_order ASC, ai.added_at ASC, i.id ASC
            LIMIT ? OFFSET ?"
        ))
        .bind(album_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        let items = rows
            .iter()
            .map(map_image_with_object_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page::new(items, total))
    }
}

async fn lock_album_tx(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    album_id: i64,
) -> Result<(), CoreError> {
    let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM albums WHERE id = ?")
        .bind(album_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    if exists.is_none() {
        return Err(CoreError::NotFound("album not found".to_string()));
    }
    Ok(())
}

async fn insert_album_image_tx(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    album_id: i64,
    image_id: i64,
    now_ms: TimestampMs,
) -> Result<(), CoreError> {
    let next_order: i32 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(sort_order) + 1, 0) FROM album_images WHERE album_id = ?",
    )
    .bind(album_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_sqlx_error)?;

    sqlx::query(
        "INSERT INTO album_images (album_id, image_id, sort_order, added_at)
        VALUES (?, ?, ?, ?)
        ON CONFLICT (album_id, image_id) DO NOTHING",
    )
    .bind(album_id)
    .bind(image_id)
    .bind(next_order)
    .bind(now_ms)
    .execute(&mut **tx)
    .await
    .map_err(map_sqlx_error)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// ImageRepo
// ---------------------------------------------------------------------------

pub(crate) struct SqliteImageRepo {
    read_pool: SqlitePool,
    write_pool: SqlitePool,
}

impl SqliteImageRepo {
    pub(crate) fn new(read_pool: SqlitePool, write_pool: SqlitePool) -> Self {
        Self { read_pool, write_pool }
    }
}

#[async_trait]
impl ImageRepo for SqliteImageRepo {
    async fn find_by_id(&self, id: i64) -> Result<Option<ImageRecord>, CoreError> {
        let row = sqlx::query(concat!("SELECT ", image_cols!(), " FROM images WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;
        row.as_ref().map(map_image_row).transpose()
    }

    async fn find_short_ids_by_ids(&self, ids: &[i64]) -> Result<HashMap<i64, ShortId>, CoreError> {
        find_short_ids_in_batches(
            &self.read_pool,
            "SELECT id, short_id FROM images WHERE id IN (",
            "images.short_id",
            ids,
        )
        .await
    }

    async fn find_by_short_id(&self, short_id: &str) -> Result<Option<ImageRecord>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            image_cols!(),
            " FROM images WHERE short_id = ?"
        ))
        .bind(short_id)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_image_row).transpose()
    }

    async fn find_with_object_by_short_id(
        &self,
        short_id: &str,
    ) -> Result<Option<ImageWithObject>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            image_object_join_cols!(),
            " FROM images i
            INNER JOIN storage_objects o ON o.id = i.object_id
            WHERE i.short_id = ?"
        ))
        .bind(short_id)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_image_with_object_row).transpose()
    }

    async fn find_by_delete_token_hash(
        &self,
        delete_token_hash: &str,
    ) -> Result<Option<ImageRecord>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            image_cols!(),
            " FROM images WHERE delete_token_hash = ?"
        ))
        .bind(delete_token_hash)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_image_row).transpose()
    }

    async fn list(
        &self,
        filter: &ImageFilter,
        pagination: Pagination,
    ) -> Result<Page<ImageWithObject>, CoreError> {
        let (limit, offset) = clamp_pagination(pagination.limit, pagination.offset);

        let mut count_qb: QueryBuilder<Sqlite> = QueryBuilder::new(
            "SELECT COUNT(*) FROM images i INNER JOIN storage_objects o ON o.id = i.object_id",
        );
        push_image_filters(&mut count_qb, filter);
        let total: i64 = count_qb
            .build_query_scalar()
            .fetch_one(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;

        let mut list_qb: QueryBuilder<Sqlite> = QueryBuilder::new(concat!(
            "SELECT ",
            image_object_join_cols!(),
            " FROM images i INNER JOIN storage_objects o ON o.id = i.object_id"
        ));
        push_image_filters(&mut list_qb, filter);
        list_qb
            .push(image_sort_order_by(filter.sort))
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
            .map(map_image_with_object_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page::new(items, total))
    }

    async fn create(&self, input: NewImageRecord) -> Result<ImageRecord, CoreError> {
        validate_mvp_image_visibility(input.visibility)?;
        let row = sqlx::query(concat!(
            "INSERT INTO images (
                short_id, object_id, owner_id, original_filename, visibility, state,
                delete_token_hash, expires_at, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            RETURNING ",
            image_cols!()
        ))
        .bind(input.short_id.as_str())
        .bind(input.object_id)
        .bind(input.owner_id)
        .bind(&input.original_filename)
        .bind(input.visibility.as_str())
        .bind(input.state.as_str())
        .bind(&input.delete_token_hash)
        .bind(input.expires_at)
        .bind(input.now_ms)
        .bind(input.now_ms)
        .fetch_one(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        map_image_row(&row)
    }

    async fn create_with_new_object(
        &self,
        object: NewStorageObject,
        image: NewImageRecord,
        variant_job: Option<NewJob>,
        album_id: Option<i64>,
    ) -> Result<(StorageObject, ImageRecord, Option<Job>), CoreError> {
        validate_mvp_image_visibility(image.visibility)?;
        let mut tx = begin_immediate(&self.write_pool).await?;

        if let Some(aid) = album_id {
            lock_album_tx(&mut tx, aid).await?;
        }

        let obj_row = sqlx::query(
            "INSERT INTO storage_objects (
                owner_id, strategy_id, object_key, blake3, sha256, size_bytes, mime,
                width, height, is_animated, ref_count, state, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 'active', ?, ?)
            RETURNING id, owner_id, strategy_id, object_key, blake3, sha256, size_bytes,
                mime, width, height, is_animated, ref_count, state, created_at, updated_at",
        )
        .bind(object.owner_id)
        .bind(object.strategy_id)
        .bind(&object.object_key)
        .bind(&object.blake3)
        .bind(&object.sha256)
        .bind(object.size_bytes)
        .bind(&object.mime)
        .bind(object.width)
        .bind(object.height)
        .bind(object.is_animated)
        .bind(object.now_ms)
        .bind(object.now_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        let created_object = map_object_row(&obj_row)?;

        let img_row = sqlx::query(concat!(
            "INSERT INTO images (
                short_id, object_id, owner_id, original_filename, visibility, state,
                delete_token_hash, expires_at, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            RETURNING ",
            image_cols!()
        ))
        .bind(image.short_id.as_str())
        .bind(created_object.id)
        .bind(image.owner_id)
        .bind(&image.original_filename)
        .bind(image.visibility.as_str())
        .bind(image.state.as_str())
        .bind(&image.delete_token_hash)
        .bind(image.expires_at)
        .bind(image.now_ms)
        .bind(image.now_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        let created_image = map_image_row(&img_row)?;

        if let Some(aid) = album_id {
            insert_album_image_tx(&mut tx, aid, created_image.id, image.now_ms).await?;
        }

        let created_job = match variant_job {
            Some(job) => {
                // Patch placeholder object_id == 0 for GenerateVariants jobs created alongside a new object.
                let patched_payload = bind_variant_job_object_id(
                    job.job_type,
                    &job.payload_json,
                    created_object.id,
                );
                let payload_json = to_json_string("jobs.payload_json", &patched_payload)?;
                let job_row = sqlx::query(
                    "INSERT INTO jobs (
                        job_type, payload_json, state, attempts, max_attempts, run_after,
                        created_at, updated_at
                    ) VALUES (?, ?, 'queued', 0, ?, ?, ?, ?)
                    RETURNING id, job_type, payload_json, state, attempts, max_attempts,
                        run_after, locked_by, locked_until, last_error, created_at, updated_at",
                )
                .bind(job.job_type.as_str())
                .bind(&payload_json)
                .bind(job.max_attempts.max(1))
                .bind(job.run_after)
                .bind(job.now_ms)
                .bind(job.now_ms)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
                Some(map_job_row(&job_row)?)
            }
            None => None,
        };

        tx.commit().await.map_err(map_sqlx_error)?;
        Ok((created_object, created_image, created_job))
    }

    async fn create_deduplicated_image(
        &self,
        object_id: i64,
        image: NewImageRecord,
        album_id: Option<i64>,
        now_ms: TimestampMs,
    ) -> Result<Option<ImageRecord>, CoreError> {
        validate_mvp_image_visibility(image.visibility)?;
        let mut tx = begin_immediate(&self.write_pool).await?;

        if let Some(aid) = album_id {
            lock_album_tx(&mut tx, aid).await?;
        }

        // Must guard with state = 'active' and assert rows_affected == 1 to avoid resurrecting deleting objects.
        let bumped = sqlx::query(
            "UPDATE storage_objects
            SET ref_count = ref_count + 1, updated_at = ?
            WHERE id = ? AND state = 'active'",
        )
        .bind(now_ms)
        .bind(object_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

        if bumped.rows_affected() != 1 {
            return Ok(None);
        }

        let img_row = sqlx::query(concat!(
            "INSERT INTO images (
                short_id, object_id, owner_id, original_filename, visibility, state,
                delete_token_hash, expires_at, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            RETURNING ",
            image_cols!()
        ))
        .bind(image.short_id.as_str())
        .bind(object_id)
        .bind(image.owner_id)
        .bind(&image.original_filename)
        .bind(image.visibility.as_str())
        .bind(image.state.as_str())
        .bind(&image.delete_token_hash)
        .bind(image.expires_at)
        .bind(image.now_ms)
        .bind(image.now_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        let created_image = map_image_row(&img_row)?;
        if let Some(aid) = album_id {
            insert_album_image_tx(&mut tx, aid, created_image.id, now_ms).await?;
        }
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(Some(created_image))
    }

    async fn update(
        &self,
        id: i64,
        owner_scope: OwnerScope,
        patch: UpdateImageRecord,
        now_ms: TimestampMs,
    ) -> Result<Option<ImageRecord>, CoreError> {
        if let Some(vis) = patch.visibility {
            validate_mvp_image_visibility(vis)?;
        }
        let mut tx = begin_immediate(&self.write_pool).await?;
        let existing_row = match owner_scope {
            Some(owner_id) => {
                sqlx::query(concat!(
                    "SELECT ",
                    image_cols!(),
                    " FROM images WHERE id = ? AND owner_id = ?"
                ))
                .bind(id)
                .bind(owner_id)
                .fetch_optional(&mut *tx)
                .await
            }
            None => {
                sqlx::query(concat!("SELECT ", image_cols!(), " FROM images WHERE id = ?"))
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await
            }
        }
        .map_err(map_sqlx_error)?;

        let Some(existing_row) = existing_row else {
            return Ok(None);
        };
        let existing = map_image_row(&existing_row)?;

        let original_filename = patch
            .original_filename
            .unwrap_or(existing.original_filename);
        let visibility = patch.visibility.unwrap_or(existing.visibility);
        let state = patch.state.unwrap_or(existing.state);
        let expires_at = patch.expires_at.unwrap_or(existing.expires_at);

        let updated_row = sqlx::query(concat!(
            "UPDATE images SET
                original_filename = ?, visibility = ?, state = ?, expires_at = ?, updated_at = ?
            WHERE id = ?
            RETURNING ",
            image_cols!()
        ))
        .bind(&original_filename)
        .bind(visibility.as_str())
        .bind(state.as_str())
        .bind(expires_at)
        .bind(now_ms)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(Some(map_image_row(&updated_row)?))
    }

    async fn soft_delete_with_grace(
        &self,
        image_id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
        delete_grace_ms: i64,
    ) -> Result<DeleteImageOutcome, CoreError> {
        let mut tx = begin_immediate(&self.write_pool).await?;

        let deleted_row = match owner_scope {
            Some(owner_id) => {
                sqlx::query(
                    "UPDATE images
                    SET state = 'deleted', deleted_at = ?, updated_at = ?
                    WHERE id = ? AND owner_id = ?
                      AND state IN ('active', 'quarantined', 'expired')
                    RETURNING object_id",
                )
                .bind(now_ms)
                .bind(now_ms)
                .bind(image_id)
                .bind(owner_id)
                .fetch_optional(&mut *tx)
                .await
            }
            None => {
                sqlx::query(
                    "UPDATE images
                    SET state = 'deleted', deleted_at = ?, updated_at = ?
                    WHERE id = ?
                      AND state IN ('active', 'quarantined', 'expired')
                    RETURNING object_id",
                )
                .bind(now_ms)
                .bind(now_ms)
                .bind(image_id)
                .fetch_optional(&mut *tx)
                .await
            }
        }
        .map_err(map_sqlx_error)?;

        let Some(deleted_row) = deleted_row else {
            return Ok(DeleteImageOutcome::NotFoundOrInvalidState);
        };
        let object_id: i64 = deleted_row.try_get("object_id").map_err(map_sqlx_error)?;

        sqlx::query(
            "UPDATE share_links SET revoked_at = ?
            WHERE target_type = 'image' AND target_id = ? AND revoked_at IS NULL",
        )
        .bind(now_ms)
        .bind(image_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

        let obj_row = sqlx::query(
            "UPDATE storage_objects
            SET
                ref_count = ref_count - 1,
                state = CASE WHEN ref_count = 1 THEN 'deleting' ELSE state END,
                updated_at = ?
            WHERE id = ? AND state = 'active' AND ref_count > 0
            RETURNING ref_count, state",
        )
        .bind(now_ms)
        .bind(object_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

        let run_after = now_ms.saturating_add(delete_grace_ms.max(0));
        let (object_marked_deleting, delete_job_id) = match obj_row {
            Some(row) => {
                let ref_count: i64 = row.try_get("ref_count").map_err(map_sqlx_error)?;
                let state_raw: String = row.try_get("state").map_err(map_sqlx_error)?;
                let state =
                    parse_enum::<StorageObjectState>("storage_objects.state", &state_raw)?;
                if state == StorageObjectState::Deleting && ref_count == 0 {
                    let payload = JobPayload::DeleteObject { object_id };
                    let payload_json = to_json_string("jobs.payload_json", &payload)?;
                    let job_id: i64 = sqlx::query_scalar(
                        "INSERT INTO jobs (
                            job_type, payload_json, state, attempts, max_attempts, run_after,
                            created_at, updated_at
                        ) VALUES (?, ?, 'queued', 0, 5, ?, ?, ?)
                        RETURNING id",
                    )
                    .bind(JobType::DeleteObject.as_str())
                    .bind(&payload_json)
                    .bind(run_after)
                    .bind(now_ms)
                    .bind(now_ms)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(map_sqlx_error)?;
                    (true, Some(job_id))
                } else {
                    (false, None)
                }
            }
            None => {
                tracing::warn!(
                    image_id,
                    object_id,
                    "soft-deleted image referenced inactive or zero-ref storage object"
                );
                (false, None)
            }
        };

        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(DeleteImageOutcome::Deleted {
            image_id,
            object_id,
            object_marked_deleting,
            delete_job_id,
        })
    }

    async fn restore_image(
        &self,
        image_id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
    ) -> Result<RestoreImageOutcome, CoreError> {
        let mut tx = begin_immediate(&self.write_pool).await?;

        let img_row = match owner_scope {
            Some(owner_id) => {
                sqlx::query(
                    "SELECT object_id FROM images
                    WHERE id = ? AND owner_id = ? AND state = 'deleted'",
                )
                .bind(image_id)
                .bind(owner_id)
                .fetch_optional(&mut *tx)
                .await
            }
            None => {
                sqlx::query("SELECT object_id FROM images WHERE id = ? AND state = 'deleted'")
                    .bind(image_id)
                    .fetch_optional(&mut *tx)
                    .await
            }
        }
        .map_err(map_sqlx_error)?;

        let Some(img_row) = img_row else {
            return Ok(RestoreImageOutcome::NotFoundOrInvalidState);
        };
        let object_id: i64 = img_row.try_get("object_id").map_err(map_sqlx_error)?;

        let obj_row = sqlx::query(
            "SELECT owner_id, strategy_id, blake3, state FROM storage_objects WHERE id = ?",
        )
        .bind(object_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        let Some(obj_row) = obj_row else {
            return Ok(RestoreImageOutcome::ObjectUnavailable);
        };
        let obj_owner_id: Option<i64> = obj_row.try_get("owner_id").map_err(map_sqlx_error)?;
        let strategy_id: i64 = obj_row.try_get("strategy_id").map_err(map_sqlx_error)?;
        let blake3: String = obj_row.try_get("blake3").map_err(map_sqlx_error)?;
        let state_raw: String = obj_row.try_get("state").map_err(map_sqlx_error)?;
        let obj_state = parse_enum::<StorageObjectState>("storage_objects.state", &state_raw)?;

        let mut target_object_id = object_id;
        let mut object_reactivated = false;
        let mut job_cancelled = false;

        match obj_state {
            StorageObjectState::Active => {
                let bumped = sqlx::query(
                    "UPDATE storage_objects
                    SET ref_count = ref_count + 1, updated_at = ?
                    WHERE id = ? AND state = 'active'",
                )
                .bind(now_ms)
                .bind(object_id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
                if bumped.rows_affected() != 1 {
                    return Ok(RestoreImageOutcome::ObjectUnavailable);
                }
            }
            StorageObjectState::Deleting => {
                // Guard against uq_storage_objects_dedup BEFORE cancelling obj1's delete job:
                // if the user re-uploaded identical bytes creating active obj2, repoint to obj2
                // and leave obj1 deleting with its delete job untouched.
                let collision_id: Option<i64> = match obj_owner_id {
                    Some(owner) => sqlx::query_scalar(
                        "SELECT id FROM storage_objects
                        WHERE owner_id = ? AND strategy_id = ? AND blake3 = ?
                          AND state = 'active' AND id != ?
                        LIMIT 1",
                    )
                    .bind(owner)
                    .bind(strategy_id)
                    .bind(&blake3)
                    .bind(object_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_sqlx_error)?,
                    None => None,
                };

                if let Some(obj2_id) = collision_id {
                    let bumped = sqlx::query(
                        "UPDATE storage_objects
                        SET ref_count = ref_count + 1, updated_at = ?
                        WHERE id = ? AND state = 'active'",
                    )
                    .bind(now_ms)
                    .bind(obj2_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_sqlx_error)?;
                    if bumped.rows_affected() != 1 {
                        return Ok(RestoreImageOutcome::ObjectUnavailable);
                    }
                    target_object_id = obj2_id;
                } else {
                    let running: Option<i64> = sqlx::query_scalar(
                        "SELECT id FROM jobs
                        WHERE job_type = 'delete_object' AND state = 'running'
                          AND json_extract(payload_json, '$.kind') = 'delete_object'
                          AND CAST(json_extract(payload_json, '$.object_id') AS INTEGER) = ?
                        LIMIT 1",
                    )
                    .bind(object_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_sqlx_error)?;
                    if running.is_some() {
                        return Ok(RestoreImageOutcome::ObjectDeletionInProgress);
                    }

                    let cancelled = sqlx::query(
                        "UPDATE jobs
                        SET state = 'done', last_error = 'cancelled: image restored', updated_at = ?
                        WHERE job_type = 'delete_object' AND state IN ('queued', 'failed')
                          AND json_extract(payload_json, '$.kind') = 'delete_object'
                          AND CAST(json_extract(payload_json, '$.object_id') AS INTEGER) = ?",
                    )
                    .bind(now_ms)
                    .bind(object_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_sqlx_error)?;
                    job_cancelled = cancelled.rows_affected() > 0;

                    let reactivated = sqlx::query(
                        "UPDATE storage_objects
                        SET ref_count = ref_count + 1, state = 'active', updated_at = ?
                        WHERE id = ? AND state = 'deleting'",
                    )
                    .bind(now_ms)
                    .bind(object_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_sqlx_error)?;
                    if reactivated.rows_affected() != 1 {
                        return Ok(RestoreImageOutcome::ObjectUnavailable);
                    }
                    object_reactivated = true;
                }
            }
            StorageObjectState::Deleted => {
                return Ok(RestoreImageOutcome::ObjectUnavailable);
            }
        }

        // Leave previously revoked share_links revoked and keep expires_at untouched.
        sqlx::query(
            "UPDATE images
            SET object_id = ?, state = 'active', deleted_at = NULL, updated_at = ?
            WHERE id = ? AND state = 'deleted'",
        )
        .bind(target_object_id)
        .bind(now_ms)
        .bind(image_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(RestoreImageOutcome::Restored {
            image_id,
            object_id: target_object_id,
            object_reactivated,
            job_cancelled,
        })
    }

    async fn sweep_expired_images(
        &self,
        now_ms: TimestampMs,
        limit: i64,
    ) -> Result<Vec<i64>, CoreError> {
        let mut tx = begin_immediate(&self.write_pool).await?;
        let mut ids: Vec<i64> = sqlx::query_scalar(
            "UPDATE images
            SET state = 'expired', updated_at = ?
            WHERE id IN (
                SELECT id FROM images
                WHERE state = 'active' AND expires_at IS NOT NULL AND expires_at <= ?
                ORDER BY expires_at ASC, id ASC
                LIMIT ?
            ) AND state = 'active'
            RETURNING id",
        )
        .bind(now_ms)
        .bind(now_ms)
        .bind(clamp_limit(limit))
        .fetch_all(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        ids.sort_unstable();
        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(ids)
    }

    async fn list_expired_for_cleanup(&self, limit: i64) -> Result<Vec<i64>, CoreError> {
        sqlx::query_scalar(
            "SELECT id FROM images
            WHERE state = 'expired'
            ORDER BY expires_at ASC, id ASC
            LIMIT ?",
        )
        .bind(clamp_limit(limit))
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)
    }

    async fn get_storage_stats(
        &self,
        owner_scope: OwnerScope,
    ) -> Result<StorageStatsOverview, CoreError> {
        let counts_row = sqlx::query(
            "SELECT
                COUNT(*) AS total_images,
                COALESCE(SUM(CASE WHEN state = 'active' THEN 1 ELSE 0 END), 0) AS active_images,
                COALESCE(SUM(CASE WHEN state = 'deleted' THEN 1 ELSE 0 END), 0) AS deleted_images,
                COALESCE(SUM(CASE WHEN state = 'expired' THEN 1 ELSE 0 END), 0) AS expired_images
            FROM images
            WHERE (?1 IS NULL OR owner_id = ?1)",
        )
        .bind(owner_scope)
        .fetch_one(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;

        let total_images: i64 = counts_row.try_get("total_images").map_err(map_sqlx_error)?;
        let active_images: i64 = counts_row.try_get("active_images").map_err(map_sqlx_error)?;
        let deleted_images: i64 = counts_row
            .try_get("deleted_images")
            .map_err(map_sqlx_error)?;
        let expired_images: i64 = counts_row
            .try_get("expired_images")
            .map_err(map_sqlx_error)?;

        let totals_row = sqlx::query(
            "SELECT
                COALESCE(SUM(o.size_bytes), 0) AS logical_bytes,
                COALESCE((
                    SELECT SUM(so.size_bytes) FROM storage_objects so
                    WHERE so.id IN (
                        SELECT DISTINCT i2.object_id FROM images i2
                        WHERE i2.state = 'active' AND (?1 IS NULL OR i2.owner_id = ?1)
                    )
                ), 0) AS physical_bytes,
                COUNT(DISTINCT i.object_id) AS unique_objects
            FROM images i
            INNER JOIN storage_objects o ON o.id = i.object_id
            WHERE i.state = 'active' AND (?1 IS NULL OR i.owner_id = ?1)",
        )
        .bind(owner_scope)
        .fetch_one(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;

        let logical_bytes: i64 = totals_row.try_get("logical_bytes").map_err(map_sqlx_error)?;
        let physical_bytes: i64 = totals_row
            .try_get("physical_bytes")
            .map_err(map_sqlx_error)?;
        let unique_objects: i64 = totals_row
            .try_get("unique_objects")
            .map_err(map_sqlx_error)?;

        let strategy_rows = sqlx::query(
            "WITH active_imgs AS (
                SELECT i.object_id, o.strategy_id, o.size_bytes
                FROM images i INNER JOIN storage_objects o ON o.id = i.object_id
                WHERE i.state = 'active' AND (?1 IS NULL OR i.owner_id = ?1)
            ), distinct_objs AS (
                SELECT DISTINCT object_id, strategy_id, size_bytes FROM active_imgs
            )
            SELECT
                s.id AS strategy_id, s.name AS strategy_name, s.driver AS driver,
                COUNT(a.object_id) AS image_count,
                (SELECT COUNT(*) FROM distinct_objs d WHERE d.strategy_id = s.id) AS unique_objects,
                COALESCE(SUM(a.size_bytes), 0) AS logical_bytes,
                COALESCE((SELECT SUM(d.size_bytes) FROM distinct_objs d WHERE d.strategy_id = s.id), 0) AS physical_bytes
            FROM storage_strategies s
            LEFT JOIN active_imgs a ON a.strategy_id = s.id
            GROUP BY s.id, s.name, s.driver
            ORDER BY logical_bytes DESC, s.id ASC",
        )
        .bind(owner_scope)
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;

        let mut by_strategy = Vec::with_capacity(strategy_rows.len());
        for row in strategy_rows {
            let driver_raw: String = row.try_get("driver").map_err(map_sqlx_error)?;
            by_strategy.push(StrategyStats {
                strategy_id: row.try_get("strategy_id").map_err(map_sqlx_error)?,
                strategy_name: row.try_get("strategy_name").map_err(map_sqlx_error)?,
                driver: parse_enum::<StorageDriver>("storage_strategies.driver", &driver_raw)?,
                image_count: row.try_get("image_count").map_err(map_sqlx_error)?,
                unique_objects: row.try_get("unique_objects").map_err(map_sqlx_error)?,
                logical_bytes: row.try_get("logical_bytes").map_err(map_sqlx_error)?,
                physical_bytes: row.try_get("physical_bytes").map_err(map_sqlx_error)?,
            });
        }

        let mime_rows = sqlx::query(
            "WITH active_imgs AS (
                SELECT i.object_id, o.mime, o.size_bytes
                FROM images i INNER JOIN storage_objects o ON o.id = i.object_id
                WHERE i.state = 'active' AND (?1 IS NULL OR i.owner_id = ?1)
            ), distinct_objs AS (
                SELECT DISTINCT object_id, mime, size_bytes FROM active_imgs
            )
            SELECT
                a.mime,
                COUNT(*) AS image_count,
                COALESCE(SUM(a.size_bytes), 0) AS logical_bytes,
                COALESCE((SELECT SUM(d.size_bytes) FROM distinct_objs d WHERE d.mime = a.mime), 0) AS physical_bytes
            FROM active_imgs a
            GROUP BY a.mime
            ORDER BY logical_bytes DESC, a.mime ASC
            LIMIT 20",
        )
        .bind(owner_scope)
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;

        let mut by_mime = Vec::with_capacity(mime_rows.len());
        for row in mime_rows {
            by_mime.push(MimeStats {
                mime: row.try_get("mime").map_err(map_sqlx_error)?,
                image_count: row.try_get("image_count").map_err(map_sqlx_error)?,
                logical_bytes: row.try_get("logical_bytes").map_err(map_sqlx_error)?,
                physical_bytes: row.try_get("physical_bytes").map_err(map_sqlx_error)?,
            });
        }

        Ok(StorageStatsOverview {
            total_images,
            active_images,
            deleted_images,
            expired_images,
            unique_objects,
            logical_bytes,
            physical_bytes,
            by_strategy,
            by_mime,
        })
    }
}

// ---------------------------------------------------------------------------
// ShareLinkRepo
// ---------------------------------------------------------------------------

pub(crate) struct SqliteShareLinkRepo {
    read_pool: SqlitePool,
    write_pool: SqlitePool,
}

impl SqliteShareLinkRepo {
    pub(crate) fn new(read_pool: SqlitePool, write_pool: SqlitePool) -> Self {
        Self { read_pool, write_pool }
    }
}

#[async_trait]
impl ShareLinkRepo for SqliteShareLinkRepo {
    async fn find_by_id(&self, id: i64) -> Result<Option<ShareLink>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            share_cols!(),
            " FROM share_links WHERE id = ?"
        ))
        .bind(id)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_share_row).transpose()
    }

    async fn find_by_code(&self, code: &str) -> Result<Option<ShareLink>, CoreError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            share_cols!(),
            " FROM share_links WHERE code = ?"
        ))
        .bind(code)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        row.as_ref().map(map_share_row).transpose()
    }

    async fn list_for_owner(
        &self,
        owner_id: i64,
        pagination: Pagination,
    ) -> Result<Page<ShareLink>, CoreError> {
        let (limit, offset) = clamp_pagination(pagination.limit, pagination.offset);
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM share_links WHERE owner_id = ?")
            .bind(owner_id)
            .fetch_one(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;
        let rows = sqlx::query(concat!(
            "SELECT ",
            share_cols!(),
            " FROM share_links
            WHERE owner_id = ?
            ORDER BY created_at DESC, id DESC
            LIMIT ? OFFSET ?"
        ))
        .bind(owner_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        let items = rows
            .iter()
            .map(map_share_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page::new(items, total))
    }

    async fn list_for_target(
        &self,
        target_type: ShareTargetType,
        target_id: i64,
    ) -> Result<Vec<ShareLink>, CoreError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            share_cols!(),
            " FROM share_links
            WHERE target_type = ? AND target_id = ?
            ORDER BY created_at DESC, id DESC"
        ))
        .bind(target_type.as_str())
        .bind(target_id)
        .fetch_all(&self.read_pool)
        .await
        .map_err(map_sqlx_error)?;
        rows.iter().map(map_share_row).collect()
    }

    async fn create(&self, input: NewShareLink) -> Result<ShareLink, CoreError> {
        let row = sqlx::query(concat!(
            "INSERT INTO share_links (
                code, target_type, target_id, owner_id, password_hash, expires_at, created_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?)
            RETURNING ",
            share_cols!()
        ))
        .bind(input.code.as_str())
        .bind(input.target_type.as_str())
        .bind(input.target_id)
        .bind(input.owner_id)
        .bind(&input.password_hash)
        .bind(input.expires_at)
        .bind(input.now_ms)
        .fetch_one(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        map_share_row(&row)
    }

    async fn revoke(
        &self,
        id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError> {
        let res = match owner_scope {
            Some(owner_id) => {
                sqlx::query(
                    "UPDATE share_links SET revoked_at = ?
                    WHERE id = ? AND owner_id = ? AND revoked_at IS NULL",
                )
                .bind(now_ms)
                .bind(id)
                .bind(owner_id)
                .execute(&self.write_pool)
                .await
            }
            None => {
                sqlx::query(
                    "UPDATE share_links SET revoked_at = ?
                    WHERE id = ? AND revoked_at IS NULL",
                )
                .bind(now_ms)
                .bind(id)
                .execute(&self.write_pool)
                .await
            }
        }
        .map_err(map_sqlx_error)?;
        Ok(res.rows_affected() > 0)
    }

    async fn revoke_all_for_target(
        &self,
        target_type: ShareTargetType,
        target_id: i64,
        now_ms: TimestampMs,
    ) -> Result<u64, CoreError> {
        let res = sqlx::query(
            "UPDATE share_links SET revoked_at = ?
            WHERE target_type = ? AND target_id = ? AND revoked_at IS NULL",
        )
        .bind(now_ms)
        .bind(target_type.as_str())
        .bind(target_id)
        .execute(&self.write_pool)
        .await
        .map_err(map_sqlx_error)?;
        Ok(res.rows_affected())
    }
}
