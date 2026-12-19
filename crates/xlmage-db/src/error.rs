//! Mapping of `sqlx::Error` into client-safe `xlmage_core::CoreError`.

use sqlx::error::ErrorKind;
use xlmage_core::CoreError;

/// Context for foreign key error mapping so `ON DELETE RESTRICT` maps to `Conflict`
/// while invalid parent references on write map to `InvalidRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorContext {
    Write,
    Delete,
    StorageStrategy,
}

pub(crate) fn map_sqlx_error(err: sqlx::Error) -> CoreError {
    map_sqlx_error_with_context(err, ErrorContext::Write)
}

pub(crate) fn map_delete_error(err: sqlx::Error) -> CoreError {
    map_sqlx_error_with_context(err, ErrorContext::Delete)
}

pub(crate) fn map_strategy_error(err: sqlx::Error) -> CoreError {
    map_sqlx_error_with_context(err, ErrorContext::StorageStrategy)
}

pub(crate) fn map_sqlx_error_with_context(err: sqlx::Error, ctx: ErrorContext) -> CoreError {
    match err {
        sqlx::Error::RowNotFound => CoreError::NotFound("record not found".to_string()),
        sqlx::Error::Database(db_err) => {
            let kind = db_err.kind();
            let code = db_err.code();
            let constraint = db_err.constraint().unwrap_or("");
            let msg_lower = db_err.message().to_ascii_lowercase();
            // SQLite reports `ON DELETE RESTRICT` as SQLITE_CONSTRAINT_TRIGGER (code 1811)
            // with message "FOREIGN KEY constraint failed", which sqlx-sqlite maps to `Other`.
            let is_sqlite_fk_restrict = kind == ErrorKind::Other
                && code.as_deref() == Some("1811")
                && msg_lower.contains("foreign key constraint failed");
            match kind {
                ErrorKind::UniqueViolation => {
                    if ctx == ErrorContext::StorageStrategy
                        && (constraint == "uq_storage_strategies_default"
                            || msg_lower.contains("uq_storage_strategies_default")
                            || msg_lower.contains("storage_strategies.is_default"))
                    {
                        CoreError::Conflict("default storage strategy already exists".to_string())
                    } else if constraint == "uq_role_groups_default_user"
                        || msg_lower.contains("uq_role_groups_default_user")
                        || msg_lower.contains("role_groups.is_default_user")
                    {
                        CoreError::Conflict("default user role group already exists".to_string())
                    } else {
                        tracing::debug!(error = %db_err, "database unique constraint violation");
                        CoreError::Conflict("resource already exists".to_string())
                    }
                }
                ErrorKind::ForeignKeyViolation => {
                    tracing::debug!(error = %db_err, ?ctx, "database foreign key constraint violation");
                    match ctx {
                        ErrorContext::Delete => CoreError::Conflict(
                            "resource is still referenced by another record".to_string(),
                        ),
                        ErrorContext::Write | ErrorContext::StorageStrategy => {
                            CoreError::InvalidRequest("referenced resource does not exist".to_string())
                        }
                    }
                }
                ErrorKind::Other if is_sqlite_fk_restrict => {
                    tracing::debug!(error = %db_err, ?ctx, "sqlite ON DELETE RESTRICT violation");
                    match ctx {
                        ErrorContext::Delete => CoreError::Conflict(
                            "resource is still referenced by another record".to_string(),
                        ),
                        ErrorContext::Write | ErrorContext::StorageStrategy => {
                            CoreError::InvalidRequest("referenced resource does not exist".to_string())
                        }
                    }
                }
                ErrorKind::CheckViolation | ErrorKind::NotNullViolation => {
                    tracing::debug!(error = %db_err, "database check/not-null constraint violation");
                    CoreError::InvalidRequest("database constraint violated".to_string())
                }
                _ => {
                    tracing::error!(error = %db_err, "unexpected database error");
                    CoreError::Database(db_err.to_string())
                }
            }
        }
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => {
            tracing::error!(error = %err, "database pool unavailable");
            CoreError::ServiceUnavailable("database pool unavailable".to_string())
        }
        other => {
            tracing::error!(error = %other, "database operation failed");
            CoreError::Database(other.to_string())
        }
    }
}

pub(crate) fn map_migrate_error(err: sqlx::migrate::MigrateError) -> CoreError {
    tracing::error!(error = %err, "database migration failed");
    CoreError::Database(format!("migration failed: {err}"))
}
