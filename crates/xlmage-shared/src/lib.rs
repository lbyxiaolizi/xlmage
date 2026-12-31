//! Shared WASM-safe DTOs, domain enums, error codes, and validation types for xlmage.
//!
//! Strict boundary: zero backend dependencies (`sqlx`, `tokio`, `opendal`, `image`, `axum`, `getrandom`).

pub mod config;
pub mod dto;
pub mod enums;
pub mod error;
pub mod time;
pub mod validation;

pub use config::{
    CosStorageConfig, DEFAULT_GUEST_ALLOWED_MIMES, DEFAULT_USER_ALLOWED_MIMES, LocalStorageConfig,
    OssStorageConfig, R2StorageConfig, RoleGroupConfig, S3StorageConfig, StorageDriverConfig,
    StrategyConfigSummary,
};
pub use dto::{
    AlbumDto, AlbumImageModifyRequest, ApiResponse, ApiTokenDto, AuditLogDto, AuthMeResponse,
    BatchAlbumIdsRequest, BatchImageIdsRequest, BatchOperationResponse, BatchUpdateAlbumsRequest,
    BatchUpdateImagesRequest, ChangePasswordRequest, CompletePresignUploadRequest,
    CreateAlbumRequest,
    CreateApiTokenRequest, CreateRoleGroupRequest,
    CreateShareLinkRequest, CreateStorageStrategyRequest, CreatedApiTokenResponse, CurrentUserDto,
    ExpiryUpdate, ExportRequest, ExportResponse, ExportTarget, GroupStrategyBindingDto,
    HealthResponse, ImageDetailDto, ImageLinksDto, ImageSort, ImageSummaryDto, ImageVariantDto,
    JobDto, ListImagesQuery, LoginRequest, MAX_BATCH_IDS, MimeStatsDto, OEmbedResponse, PageQuery,
    PageResponse, PresignUploadRequest, PresignUploadResponse, PublicImageDto, PublicSettingsDto,
    RegisterRequest, RoleGroupDto, SettingDto, SetupInitializeRequest, SetupInitializeResponse,
    SetupStatusResponse, ShareLinkDto, StorageStatsOverviewDto, StorageStrategyDto,
    StrategyStatsDto, StrategyTestResult, SystemSettings, UnlockShareRequest, UpdateAlbumRequest,
    UpdateImageRequest, UpdateRoleGroupRequest, UpdateSettingRequest, UpdateStorageStrategyRequest,
    UpdateUserRequest, UploadDataDto, UploadFromUrlRequest, UploadInstantRequest,
    UploadPrecheckRequest, UploadPrecheckResponse, UserDto,
};
pub use enums::{
    AlbumVisibility, ImageState, ImageVisibility, JobState, JobType, MediaVariant, Permission,
    PermissionSet, SaveFormat, ShareTargetType, StorageDriver, StorageObjectState, UserRole,
    UserStatus, VariantKey,
};
pub use error::{ApiErrorCode, ErrorCode, ProblemDetails};
pub use time::{TimestampMs, format_timestamp_rfc3339, timestamp_to_ymd};
pub use validation::{
    ALLOWED_KEY_TEMPLATE_VARS, DEFAULT_KEY_TEMPLATE, DEFAULT_SHARE_CODE_LEN, DEFAULT_SHORT_ID_LEN,
    DEFAULT_USER_GROUP_ID, GUEST_GROUP_ID, KeyTemplate, MAX_KEY_TEMPLATE_LEN, MAX_PUBLIC_ID_LEN,
    MIN_PUBLIC_ID_LEN, ShareCode, ShortId, ValidationError, is_svg_mime, is_valid_mime,
    mime_to_extension, sanitize_display_filename, validate_key_template,
};

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    #[test]
    fn health_response_roundtrip() {
        let resp = HealthResponse {
            status: "ok".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        };
        let json = serde_json::to_string(&resp).expect("serialize health response");
        let parsed: HealthResponse =
            serde_json::from_str(&json).expect("deserialize health response");
        assert_eq!(parsed, resp);
    }

    #[test]
    fn enums_match_sql_check_values() {
        assert_eq!(ImageVisibility::Public.as_str(), "public");
        assert_eq!(ImageVisibility::Private.as_str(), "private");
        assert_eq!(ImageVisibility::Unlisted.as_str(), "unlisted");
        assert!(ImageVisibility::Public.is_mvp_db_supported());
        assert!(!ImageVisibility::Unlisted.is_mvp_db_supported());

        for s in [
            "pending_upload",
            "active",
            "quarantined",
            "deleting",
            "deleted",
            "expired",
        ] {
            let parsed = ImageState::from_str(s).expect("parse image state");
            assert_eq!(parsed.as_str(), s);
        }
        assert_eq!(StorageObjectState::Active.as_str(), "active");
        assert_eq!(StorageObjectState::Deleting.as_str(), "deleting");
        assert_eq!(StorageObjectState::Deleted.as_str(), "deleted");

        for s in ["local", "s3", "r2", "oss", "cos"] {
            assert_eq!(StorageDriver::from_str(s).unwrap().as_str(), s);
        }
        assert_eq!(ShareTargetType::Image.as_str(), "image");
        assert_eq!(ShareTargetType::Album.as_str(), "album");
        assert_eq!(JobType::GenerateVariants.as_str(), "generate_variants");
        assert_eq!(JobType::DeleteObject.as_str(), "delete_object");
        for s in ["queued", "running", "done", "failed"] {
            assert_eq!(JobState::from_str(s).unwrap().as_str(), s);
        }
    }

    #[test]
    fn permission_set_roundtrip_and_admin_override() {
        let mut perms = PermissionSet::export_default();
        assert!(perms.contains(Permission::Upload));
        assert!(perms.contains(Permission::Read));
        assert!(perms.contains(Permission::Delete));
        assert!(!perms.contains(Permission::ManageAlbums));

        let json = serde_json::to_string(&perms).unwrap();
        assert_eq!(json, r#"["upload","read","delete"]"#);
        let decoded: PermissionSet = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, perms);

        perms.insert(Permission::Admin);
        assert!(perms.allows(Permission::ManageShares));
        perms.remove(Permission::Upload);
        assert!(!perms.contains(Permission::Upload));
        assert!(perms.allows(Permission::Upload));
    }

    #[test]
    fn role_group_seeds_match_sql_migration() {
        let guest = RoleGroupConfig::guest_seed();
        assert!(!guest.can_upload);
        assert_eq!(guest.max_file_bytes, 5_242_880);
        assert_eq!(guest.max_concurrency, 1);
        assert_eq!(guest.rate_per_minute, 3);
        assert_eq!(guest.rate_per_hour, 10);
        assert_eq!(guest.rate_per_day, 30);
        assert!(guest.strip_exif);
        assert_eq!(guest.save_format, SaveFormat::Original);
        assert_eq!(guest.save_quality, 82);
        assert!(guest.validate(52_428_800, false).is_ok());

        let user = RoleGroupConfig::default_user_seed();
        assert!(user.can_upload);
        assert_eq!(user.max_file_bytes, 20_971_520);
        assert!(user.allows_mime("image/avif"));
        assert!(!guest.allows_mime("image/avif"));
        assert!(user.validate(52_428_800, false).is_ok());
        assert!(user.validate(10_000_000, false).is_err());

        let mut svg_group = user;
        svg_group.allowed_mimes.push("image/svg+xml".to_string());
        assert!(svg_group.validate(52_428_800, false).is_err());
        assert!(svg_group.validate(52_428_800, true).is_ok());
    }

    #[test]
    fn short_id_and_share_code_validation() {
        assert!(ShortId::parse("a9K2xP7mQ4nR").is_ok());
        assert!(ShareCode::parse("Z0b1C2d3E4f5").is_ok());
        assert!(ShortId::parse("short").is_err());
        assert!(ShortId::parse("bad-char-123").is_err());
        assert!(ShortId::parse("../etc/passwd").is_err());
        assert!(ShortId::parse("a".repeat(33)).is_err());
        assert!(serde_json::from_str::<ShortId>(r#""bad/id!""#).is_err());
    }

    #[test]
    fn key_template_validation_rules() {
        assert!(KeyTemplate::parse("{year}/{month}/{day}/{uuid}.{ext}").is_ok());
        assert!(KeyTemplate::parse("uploads/{blake3_prefix}-{uuid}.{ext}").is_ok());

        for bad in [
            "",
            "{year}/{month}/{blake3_prefix}.{ext}", // missing {uuid}
            "/{year}/{uuid}.{ext}",                  // absolute path
            "{year}/{uuid}.{ext}/",                  // trailing slash
            "../{uuid}.{ext}",                       // traversal
            "{year}/../{uuid}.{ext}",                // traversal
            "{year}//{uuid}.{ext}",                  // empty segment
            "{year}/.{uuid}.{ext}",                  // dotfile segment
            "{year}/{original_filename}/{uuid}.png", // forbidden var
            "{year}/{unknown}/{uuid}.{ext}",         // unknown var
            "{year}/{uuid.{ext}",                    // unclosed brace
            "{year}/{uuid}}.{ext}",                  // extra closing brace
            "{year}\\{uuid}.{ext}",                  // backslash
            "{year}/\0{uuid}.{ext}",                 // control char
            "{year}/\n{uuid}.{ext}",                 // newline
            "{year}/ {uuid}.{ext}",                  // space
            "{year}/{uuid}?x=1",                     // query delimiter
            "{year}/{uuid}#frag",                    // fragment delimiter
        ] {
            assert!(
                KeyTemplate::parse(bad).is_err(),
                "expected key_template to be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn problem_details_rfc9457_serialization() {
        let problem = ProblemDetails::new(
            ApiErrorCode::MimeNotAllowed,
            "disallowed mime",
            "/api/v1/upload",
            "01JFX000000000000000000000",
        );
        let value = serde_json::to_value(&problem).unwrap();
        assert_eq!(
            value["type"],
            "https://xlmage.local/problems/mime-not-allowed"
        );
        assert_eq!(value["status"], 415);
        assert_eq!(value["code"], "mime_not_allowed");
        assert_eq!(value["title"], "Unsupported Media Type");
        assert_eq!(value["instance"], "/api/v1/upload");
        assert_eq!(value["trace_id"], "01JFX000000000000000000000");
    }

    #[test]
    fn storage_driver_debug_redacts_secrets() {
        let cfg = StorageDriverConfig::S3(S3StorageConfig {
            bucket: "my-bucket".to_string(),
            region: "us-east-1".to_string(),
            endpoint: None,
            root: None,
            access_key_id: "AKIAEXAMPLE".to_string(),
            secret_access_key: "super-secret-value".to_string(),
            session_token: Some("session-secret".to_string()),
            path_style: false,
        });
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("super-secret-value"));
        assert!(!dbg.contains("session-secret"));
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn timestamp_rfc3339_formatting() {
        assert_eq!(format_timestamp_rfc3339(0), "1970-01-01T00:00:00.000Z");
        // 2026-12-18T18:06:39.123Z
        assert_eq!(
            timestamp_to_ymd(1_797_617_199_123),
            (2026, 12, 18)
        );
        assert_eq!(
            format_timestamp_rfc3339(1_797_617_199_123),
            "2026-12-18T18:06:39.123Z"
        );
    }

    #[test]
    fn sanitize_display_filename_strips_paths_and_controls() {
        assert_eq!(
            sanitize_display_filename("../../etc/passwd.png"),
            "passwd.png"
        );
        assert_eq!(sanitize_display_filename("a\\b\\c\0d.jpg"), "cd.jpg");
        assert_eq!(sanitize_display_filename("..."), "image");
    }

    #[test]
    fn batch_update_expiry_roundtrip() {
        let sid = ShortId::parse("a9K2xP7mQ4nR").unwrap();

        let default_req: BatchUpdateImagesRequest =
            serde_json::from_str(r#"{"image_ids":["a9K2xP7mQ4nR"],"visibility":"private"}"#)
                .unwrap();
        assert_eq!(default_req.expiry, ExpiryUpdate::Unchanged);
        assert_eq!(default_req.visibility, Some(ImageVisibility::Private));

        for expiry in [
            ExpiryUpdate::Unchanged,
            ExpiryUpdate::Clear,
            ExpiryUpdate::SetSeconds { seconds: 3600 },
        ] {
            let req = BatchUpdateImagesRequest {
                image_ids: vec![sid.clone()],
                visibility: None,
                expiry,
            };
            let json = serde_json::to_string(&req).unwrap();
            let back: BatchUpdateImagesRequest = serde_json::from_str(&json).unwrap();
            assert_eq!(back, req);
        }
    }

    #[test]
    fn upload_from_url_request_roundtrip() {
        let sid = ShortId::parse("a9K2xP7mQ4nR").unwrap();
        let req = UploadFromUrlRequest {
            url: "https://example.com/pic.png".to_string(),
            filename: Some("pic.png".to_string()),
            strategy_id: Some(2),
            album_id: Some(sid),
            visibility: Some(ImageVisibility::Private),
            expires_in_seconds: Some(3600),
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: UploadFromUrlRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);

        let minimal: UploadFromUrlRequest =
            serde_json::from_str(r#"{"url":"https://example.com/a.jpg"}"#).unwrap();
        assert_eq!(minimal.url, "https://example.com/a.jpg");
        assert_eq!(minimal.filename, None);
        assert_eq!(minimal.strategy_id, None);
        assert_eq!(minimal.album_id, None);
        assert_eq!(minimal.visibility, None);
        assert_eq!(minimal.expires_in_seconds, None);
    }

    #[test]
    fn presign_upload_dtos_roundtrip() {
        let sid = ShortId::parse("a9K2xP7mQ4nR").unwrap();
        let req = PresignUploadRequest {
            filename: "photo.png".to_string(),
            mime: "image/png".to_string(),
            size: 1024,
            strategy_id: Some(3),
            album_id: Some(sid),
            visibility: Some(ImageVisibility::Public),
            expires_in_seconds: Some(7200),
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: PresignUploadRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);

        let mut headers = std::collections::BTreeMap::new();
        headers.insert("Content-Type".to_string(), "image/png".to_string());
        let resp = PresignUploadResponse {
            upload_url: "https://bucket.example.com/key?sig=abc".to_string(),
            method: "PUT".to_string(),
            headers,
            upload_ticket: "payload.sig".to_string(),
            expires_at: "2026-12-31T08:00:00.000Z".to_string(),
        };
        let rjson = serde_json::to_string(&resp).unwrap();
        let rback: PresignUploadResponse = serde_json::from_str(&rjson).unwrap();
        assert_eq!(rback, resp);

        let complete = CompletePresignUploadRequest {
            upload_ticket: "payload.sig".to_string(),
        };
        let cjson = serde_json::to_string(&complete).unwrap();
        let cback: CompletePresignUploadRequest = serde_json::from_str(&cjson).unwrap();
        assert_eq!(cback, complete);
    }

    #[test]
    fn change_password_request_roundtrip_and_redacts_debug() {
        let req = ChangePasswordRequest {
            current_password: "old-secret-password".to_string(),
            new_password: "new-secret-password".to_string(),
        };
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("old-secret-password"));
        assert!(!dbg.contains("new-secret-password"));
        assert!(dbg.contains("[REDACTED]"));

        let json = serde_json::to_string(&req).unwrap();
        let back: ChangePasswordRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
    }

    #[test]
    fn storage_stats_overview_dto_roundtrip() {
        let dto = StorageStatsOverviewDto {
            scope: "global".to_string(),
            total_images: 12,
            active_images: 10,
            deleted_images: 1,
            expired_images: 1,
            unique_objects: 7,
            logical_bytes: 1000,
            physical_bytes: 750,
            dedup_savings_bytes: 250,
            dedup_ratio_pct: 25.0,
            by_strategy: vec![StrategyStatsDto {
                strategy_id: 1,
                strategy_name: "Local".to_string(),
                driver: StorageDriver::Local,
                image_count: 10,
                unique_objects: 7,
                logical_bytes: 1000,
                physical_bytes: 750,
            }],
            by_mime: vec![MimeStatsDto {
                mime: "image/png".to_string(),
                image_count: 10,
                logical_bytes: 1000,
                physical_bytes: 750,
            }],
        };
        let json = serde_json::to_string(&dto).unwrap();
        let back: StorageStatsOverviewDto = serde_json::from_str(&json).unwrap();
        assert_eq!(back, dto);
    }
}
