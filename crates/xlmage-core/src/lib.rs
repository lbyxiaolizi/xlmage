//! Domain models, repository/storage/media/moderation traits, config, rate limiter,
//! and security primitives for xlmage.
//!
//! Strict boundary: no `sqlx`, `opendal`, `axum`, or `image` dependencies.

pub use xlmage_shared;
pub use xlmage_shared::{DEFAULT_USER_GROUP_ID, GUEST_GROUP_ID, TimestampMs};

pub mod config;
pub mod error;
pub mod media;
pub mod model;
pub mod moderation;
pub mod rate_limit;
pub mod repo;
pub mod security;
pub mod storage;

pub use config::{
    AppConfig, CacheConfig, CompatConfig, DatabaseConfig, LogFormat, MediaConfig, MountAtRoot,
    SecurityConfig, ServerConfig, TelemetryConfig, WorkerConfig, decode_master_key_base64,
};
pub use error::CoreError;
pub use media::{
    DEFAULT_MAX_IMAGE_ALLOC_BYTES, DEFAULT_MAX_IMAGE_DIMENSION, DEFAULT_MAX_IMAGE_PIXELS,
    DetectedMedia, GeneratedVariant, ImageDimensions, MediaLimits, MediaProcessor,
    PrecomputedHashes, ProcessImageOptions, ProcessedImage, VariantSpec,
};
pub use model::{
    Album, AlbumImage, ApiToken, AuditLog, AuditLogFilter, DecrementRefOutcome, DeleteImageOutcome,
    GroupStrategy, ImageFilter, ImageRecord, ImageVariant, ImageWithObject, Job, JobFailureOutcome,
    JobPayload, MimeStats, NewAlbum, NewApiToken, NewAuditLog, NewImageRecord, NewImageVariant,
    NewJob, NewRoleGroup, NewSession, NewShareLink, NewStorageObject, NewStorageStrategy, NewUser,
    OwnerScope, Page, Pagination, RestoreImageOutcome, RoleGroup, Session, Setting, ShareLink,
    StorageObject, StorageStatsOverview, StorageStrategy, StrategyStats, UpdateAlbum,
    UpdateImageRecord, UpdateRoleGroup, UpdateStorageStrategy, UpdateUser, User,
};
pub use moderation::{ModerationInput, ModerationProvider, ModerationVerdict, NoopModerationProvider};
pub use rate_limit::{
    DEFAULT_RATE_LIMIT_MAX_KEYS, RateLimitDecision, RateLimitQuota, RateLimitWindow, RateLimiter,
};
pub use repo::{
    AlbumRepo, ApiTokenRepo, AuditLogRepo, Database, ImageRepo, ImageVariantRepo,
    JOB_BACKOFF_BASE_MS, JOB_BACKOFF_MAX_MS, JobRepo, Repositories, RoleGroupRepo, SessionRepo,
    SettingsRepo, ShareLinkRepo, StorageObjectRepo, StorageStrategyRepo, UserRepo,
    compute_job_backoff_ms,
};
pub use security::{
    KeyContext, KeyTemplateContext, OutboundUrlPolicy, SecretBox, TrustedProxies, blake3_hex,
    check_safe_outbound_url, constant_time_eq, generate_base62, generate_master_key,
    generate_master_key_base64, generate_object_uuid, generate_opaque_token, generate_share_code,
    generate_short_id, generate_trace_id, hash_password, hex_encode_lower, is_forbidden_ip,
    is_forbidden_ipv4, is_forbidden_ipv6, join_public_url, normalize_public_base_url,
    render_key_template, sha256_hex, token_display_prefix, validate_resolved_addrs,
    verify_password, verify_token_hash,
};
pub use storage::{
    ByteStream, ObjectMetadata, PresignedUrl, PutObjectRequest, StorageBackend, StorageCapability,
    StorageRegistry,
};

use std::time::{SystemTime, UNIX_EPOCH};

/// Returns the current UTC Unix timestamp in milliseconds.
pub fn now_utc_ms() -> TimestampMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, SocketAddr};
    use std::time::{Duration, Instant};

    use super::*;
    use xlmage_shared::{KeyTemplate, RoleGroupConfig};

    #[test]
    fn guest_group_id_is_zero() {
        assert_eq!(GUEST_GROUP_ID, 0);
        assert_eq!(DEFAULT_USER_GROUP_ID, 1);
    }

    #[test]
    fn secret_box_roundtrip_version_and_domain_separation() {
        let key_b64 = generate_master_key_base64().expect("keygen");
        let box_v1 = SecretBox::from_base64(&key_b64, 1).expect("secret box v1");
        let box_v2 = SecretBox::from_base64(&key_b64, 2).expect("secret box v2");

        let pt = br#"{"driver":"r2","secret_access_key":"top-secret"}"#;
        let ct = box_v1.encrypt(KeyContext::StorageCreds, pt).expect("encrypt");
        let ct2 = box_v1.encrypt(KeyContext::StorageCreds, pt).expect("encrypt");
        assert_ne!(ct, ct2, "fresh random 96-bit nonce must produce distinct ciphertexts");
        assert_eq!(SecretBox::peek_key_version(&ct).unwrap(), 1);

        let dec = box_v1.decrypt(KeyContext::StorageCreds, &ct).expect("decrypt");
        assert_eq!(dec.as_slice(), pt);

        // Domain separation: cross-context decryption MUST fail.
        assert!(box_v1.decrypt(KeyContext::ShareCookie, &ct).is_err());
        assert!(box_v1.decrypt(KeyContext::MediaHmac, &ct).is_err());

        // Key version mismatch MUST fail.
        assert!(box_v2.decrypt(KeyContext::StorageCreds, &ct).is_err());

        // Tampering ciphertext MUST fail.
        let mut tampered = ct.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(box_v1.decrypt(KeyContext::StorageCreds, &tampered).is_err());

        // Derived subkeys differ across contexts.
        assert_ne!(
            box_v1.derive_subkey(KeyContext::StorageCreds).unwrap().as_slice(),
            box_v1.derive_subkey(KeyContext::ShareCookie).unwrap().as_slice()
        );
        assert_ne!(
            box_v1.derive_subkey(KeyContext::ShareCookie).unwrap().as_slice(),
            box_v1.derive_subkey(KeyContext::MediaHmac).unwrap().as_slice()
        );
    }

    #[test]
    fn argon2id_hash_and_verify() {
        let hash = hash_password("correct horse battery staple").expect("argon2id hash");
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery staple", &hash).unwrap());
        assert!(!verify_password("wrong password", &hash).unwrap());
        assert!(verify_password("anything", "not-a-phc-hash").is_err());
    }

    #[test]
    fn opaque_token_sha256_and_constant_time() {
        let token = generate_opaque_token("xlm_", 32).expect("token");
        assert!(token.starts_with("xlm_"));
        assert_eq!(token_display_prefix(&token, 10).len(), 10);

        let digest = sha256_hex(token.as_bytes());
        assert_eq!(digest.len(), 64);
        assert!(verify_token_hash(&token, &digest));
        assert!(!verify_token_hash("xlm_wrong", &digest));
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));

        // Blake3 is reserved for content hashing and differs from SHA-256.
        let content_hash = blake3_hex(b"hello image");
        assert_eq!(content_hash.len(), 64);
        assert_ne!(content_hash, sha256_hex(b"hello image"));
    }

    #[test]
    fn base62_short_id_and_share_code_generators() {
        let s1 = generate_short_id(12).expect("short id 1");
        let s2 = generate_short_id(12).expect("short id 2");
        assert_eq!(s1.len(), 12);
        assert_eq!(s2.len(), 12);
        assert_ne!(s1, s2);
        let c = generate_share_code(16).expect("share code");
        assert_eq!(c.len(), 16);
        assert!(generate_base62(0).unwrap().is_empty());
    }

    #[test]
    fn key_template_renderer_and_traversal_prevention() {
        let tpl = KeyTemplate::parse("{year}/{month}/{day}/{blake3_prefix}-{uuid}.{ext}").unwrap();
        let object_uuid = generate_object_uuid();
        assert_eq!(object_uuid.len(), 36);
        assert_eq!(generate_trace_id().len(), 26);
        let key = render_key_template(
            &tpl,
            &KeyTemplateContext {
                timestamp_ms: 1_797_617_199_123, // 2026-12-18 UTC
                uuid: "01JFXABC1234".to_string(),
                ext: "PNG".to_string(),
                blake3_hex: Some("a1b2c3d4e5f60718293a4b5c".to_string()),
            },
        )
        .expect("render");
        assert_eq!(key, "2026/12/18/a1b2c3d4e5f6-01jfxabc1234.png");

        // Unsafe substituted values must be rejected.
        assert!(render_key_template(
            &tpl,
            &KeyTemplateContext {
                timestamp_ms: 0,
                uuid: "../escape".to_string(),
                ext: "png".to_string(),
                blake3_hex: Some("a1b2c3d4e5f60718".to_string()),
            },
        )
        .is_err());
        assert!(render_key_template(
            &tpl,
            &KeyTemplateContext {
                timestamp_ms: 0,
                uuid: "abc12345".to_string(),
                ext: "png/evil".to_string(),
                blake3_hex: Some("a1b2c3d4e5f60718".to_string()),
            },
        )
        .is_err());
        // Missing required blake3 hash when template uses {blake3_prefix}.
        assert!(render_key_template(
            &tpl,
            &KeyTemplateContext {
                timestamp_ms: 0,
                uuid: "abc12345".to_string(),
                ext: "png".to_string(),
                blake3_hex: None,
            },
        )
        .is_err());
    }

    #[test]
    fn ssrf_blocks_all_forbidden_ipv4_ipv6_and_teredo_ranges() {
        let forbidden = [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.169.254", // AWS/GCP/Azure metadata
            "172.16.0.1",
            "172.31.255.254",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.20.30.40",
            "::127.0.0.1",
            "64:ff9b::127.0.0.1",
            "64:ff9b:1::1",
            "100::1",
            "2001:0000:4136:e378:8000:63bf:3fff:fdd2", // Teredo 2001::/32
            "2001:db8::1",
            "2002:7f00:0001::", // 6to4 encoding 127.0.0.1
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ];
        for raw in forbidden {
            let ip: IpAddr = raw.parse().expect("parse ip");
            assert!(is_forbidden_ip(ip), "expected IP to be blocked: {raw}");
        }

        let allowed = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "172.32.0.1",
            "2606:2800:220:1:248:1893:25c8:1946",
        ];
        for raw in allowed {
            let ip: IpAddr = raw.parse().expect("parse ip");
            assert!(!is_forbidden_ip(ip), "expected IP to be allowed: {raw}");
        }

        let policy = OutboundUrlPolicy::default();
        assert!(check_safe_outbound_url("https://example.com/a.png", &policy).is_ok());
        assert!(check_safe_outbound_url("http://127.0.0.1/a.png", &policy).is_err());
        assert!(check_safe_outbound_url("http://169.254.169.254/latest/meta-data", &policy).is_err());
        assert!(check_safe_outbound_url("http://[::ffff:127.0.0.1]/a.png", &policy).is_err());
        assert!(check_safe_outbound_url("http://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]/a.png", &policy).is_err());
        assert!(check_safe_outbound_url("http://user:pass@example.com/a.png", &policy).is_err());
        assert!(check_safe_outbound_url("file:///etc/passwd", &policy).is_err());
        assert!(check_safe_outbound_url("https://example.com:8443/a.png", &policy).is_err());
        assert!(check_safe_outbound_url("http://localhost/a.png", &policy).is_err());

        let bad_addr: SocketAddr = "127.0.0.1:80".parse().unwrap();
        let good_addr: SocketAddr = "93.184.216.34:443".parse().unwrap();
        assert!(validate_resolved_addrs(&[]).is_err());
        assert!(validate_resolved_addrs(&[good_addr, bad_addr]).is_err());
        assert!(validate_resolved_addrs(&[good_addr]).is_ok());
    }

    #[test]
    fn trusted_proxies_and_public_base_url() {
        let proxies =
            TrustedProxies::parse(&["127.0.0.1/32".to_string(), "10.0.0.0/8".to_string()]).unwrap();
        let untrusted_peer: IpAddr = "203.0.113.9".parse().unwrap();
        let trusted_peer: IpAddr = "10.1.2.3".parse().unwrap();

        // Spoofed header from untrusted peer must be ignored.
        assert_eq!(
            proxies.resolve_client_ip(untrusted_peer, Some("1.2.3.4"), Some("for=5.6.7.8")),
            untrusted_peer
        );
        // Trusted peer walks right-to-left skipping trusted hops.
        assert_eq!(
            proxies.resolve_client_ip(
                trusted_peer,
                Some("9.9.9.9, 1.2.3.4, 10.9.9.9"),
                None
            ),
            "1.2.3.4".parse::<IpAddr>().unwrap()
        );
        // Falls back to RFC 7239 Forwarded header.
        assert_eq!(
            proxies.resolve_client_ip(trusted_peer, None, Some("for=8.8.4.4;proto=https")),
            "8.8.4.4".parse::<IpAddr>().unwrap()
        );

        assert_eq!(
            normalize_public_base_url("https://img.example.com/").unwrap(),
            "https://img.example.com"
        );
        assert!(normalize_public_base_url("ftp://img.example.com").is_err());
        assert!(normalize_public_base_url("https://img.example.com/?a=1").is_err());
        assert_eq!(
            join_public_url("https://img.example.com/", "/r/a9K2xP7mQ4nR").unwrap(),
            "https://img.example.com/r/a9K2xP7mQ4nR"
        );
        assert!(join_public_url("https://img.example.com", "//evil.com").is_err());
        assert!(join_public_url("https://img.example.com", "/r/../admin").is_err());
    }

    #[test]
    fn app_config_parse_env_override_and_validation() {
        let key = generate_master_key_base64().unwrap();
        let toml = r#"
[server]
bind = "127.0.0.1:8080"
public_base_url = "https://img.example.com/"
global_max_body_bytes = 20000000

[security]
allow_registration = false
allow_url_fetch = false
allow_svg_upload = false
"#;
        let envs = vec![
            (
                "XLMAGE__SERVER__PUBLIC_BASE_URL".to_string(),
                "https://cdn.example.com/".to_string(),
            ),
            ("XLMAGE__SECURITY__MASTER_KEY".to_string(), (*key).clone()),
            ("XLMAGE__MEDIA__DECODE_CONCURRENCY".to_string(), "4".to_string()),
        ];

        let cfg = AppConfig::load_from_str_and_env(Some(toml), envs).expect("load cfg");
        assert_eq!(cfg.server.public_base_url, "https://cdn.example.com");
        assert_eq!(cfg.media.decode_concurrency, 4);
        assert!(cfg.validate(true).is_ok());

        // Enforce max_file_bytes <= global_max_body_bytes.
        let group = RoleGroupConfig::default_user_seed(); // 20 MiB > 20_000_000 bytes
        assert!(cfg.validate_role_group_limits(&group).is_err());

        // Missing master key rejected when required.
        let mut missing_key = cfg.clone();
        missing_key.security.master_key = None;
        missing_key.security.master_key_file = None;
        assert!(missing_key.validate(true).is_err());

        // Short master key rejected.
        let mut short_key = cfg;
        short_key.security.master_key = Some("AAAA".to_string());
        assert!(short_key.validate(true).is_err());
    }

    #[test]
    fn rate_limiter_windows_and_bounded_memory() {
        let limiter = RateLimiter::new(3);
        let quota = RateLimitQuota {
            per_minute: 2,
            per_hour: 3,
            per_day: 4,
        };
        let t0 = Instant::now();

        assert_eq!(limiter.check_at("u1", quota, t0), RateLimitDecision::Allowed);
        assert_eq!(limiter.check_at("u1", quota, t0), RateLimitDecision::Allowed);
        assert!(matches!(
            limiter.check_at("u1", quota, t0),
            RateLimitDecision::Limited {
                window: RateLimitWindow::Minute,
                retry_after_secs,
            } if retry_after_secs >= 1
        ));

        // Sliding window prevents boundary burst doubling at t0 + 61s (prev weight 59/60).
        let t_boundary = t0 + Duration::from_secs(61);
        assert!(matches!(
            limiter.check_at("u1", quota, t_boundary),
            RateLimitDecision::Limited {
                window: RateLimitWindow::Minute,
                ..
            }
        ));

        // After two full minute windows (t0 + 121s) the minute window resets cleanly,
        // so the 3rd request passes and the 4th trips the hour window (limit 3).
        let t1 = t0 + Duration::from_secs(121);
        assert_eq!(limiter.check_at("u1", quota, t1), RateLimitDecision::Allowed);
        assert!(matches!(
            limiter.check_at("u1", quota, t1),
            RateLimitDecision::Limited {
                window: RateLimitWindow::Hour,
                ..
            }
        ));

        // Memory bound: inserting more keys than max_keys evicts oldest.
        for i in 0..10 {
            let _ = limiter.check_at(&format!("k{i}"), quota, t1 + Duration::from_secs(i));
        }
        assert!(limiter.tracked_keys() <= 3);
    }

    #[test]
    fn job_backoff_caps_at_one_hour() {
        assert_eq!(compute_job_backoff_ms(0, 0), 5_000);
        assert_eq!(compute_job_backoff_ms(1, 250), 10_250);
        assert_eq!(compute_job_backoff_ms(12, 500), JOB_BACKOFF_MAX_MS);
    }
}
