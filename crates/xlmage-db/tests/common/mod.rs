//! Shared dialect-agnostic repository contract suite run against both SQLite and PostgreSQL.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;
use tokio::sync::Barrier;
use xlmage_core::CoreError;
use xlmage_core::model::{
    AuditLogFilter, DecrementRefOutcome, DeleteImageOutcome, ImageFilter, JobFailureOutcome,
    JobPayload, NewAlbum, NewApiToken, NewAuditLog, NewImageRecord, NewImageVariant, NewJob,
    NewRoleGroup, NewSession, NewShareLink, NewStorageObject, NewStorageStrategy, NewUser,
    Pagination, RestoreImageOutcome, UpdateAlbum, UpdateImageRecord, UpdateRoleGroup,
    UpdateStorageStrategy, UpdateUser,
};
use xlmage_core::repo::Database;
use xlmage_shared::{
    AlbumVisibility, DEFAULT_USER_GROUP_ID, GUEST_GROUP_ID, ImageState, ImageVisibility, JobState,
    JobType, KeyTemplate, Permission, PermissionSet, RoleGroupConfig, SaveFormat, ShareCode,
    ShareTargetType, ShortId, StorageDriver, StorageObjectState, UserRole, UserStatus, VariantKey,
};

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_seq() -> u64 {
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

fn make_short_id(prefix: &str) -> ShortId {
    ShortId::parse(format!("{prefix}{:08}", next_seq())).expect("valid short id")
}

fn make_share_code(prefix: &str) -> ShareCode {
    ShareCode::parse(format!("{prefix}{:08}", next_seq())).expect("valid share code")
}

fn make_hex(tag: u8) -> String {
    format!("{tag:02x}{:062x}", next_seq())
}

fn make_strategy_input(name: &str, is_default: bool, is_enabled: bool, now: i64) -> NewStorageStrategy {
    NewStorageStrategy {
        name: name.to_string(),
        driver: StorageDriver::Local,
        config_enc: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 42],
        key_version: 1,
        public_url_base: Some("https://cdn.example.com".to_string()),
        url_query_suffix: None,
        key_template: KeyTemplate::default(),
        is_enabled,
        is_default,
        now_ms: now,
    }
}

fn make_object_input(
    owner_id: Option<i64>,
    strategy_id: i64,
    object_key: &str,
    blake3: &str,
    now: i64,
) -> NewStorageObject {
    NewStorageObject {
        owner_id,
        strategy_id,
        object_key: object_key.to_string(),
        blake3: blake3.to_string(),
        sha256: make_hex(0xaa),
        size_bytes: 12_345,
        mime: "image/png".to_string(),
        width: Some(800),
        height: Some(600),
        is_animated: false,
        now_ms: now,
    }
}

fn make_image_input(
    object_id: i64,
    owner_id: Option<i64>,
    filename: &str,
    visibility: ImageVisibility,
    expires_at: Option<i64>,
    now: i64,
) -> NewImageRecord {
    NewImageRecord {
        short_id: make_short_id("img"),
        object_id,
        owner_id,
        original_filename: filename.to_string(),
        visibility,
        state: ImageState::Active,
        delete_token_hash: Some(make_hex(0xdd)),
        expires_at,
        now_ms: now,
    }
}

pub async fn run_full_contract_suite(db: Arc<dyn Database>) {
    let base_now: i64 = 1_797_600_000_000;

    // 0. Health check & idempotent migration
    db.ping().await.expect("ping ok");
    db.migrate().await.expect("first migrate ok");
    db.migrate().await.expect("second migrate idempotent");

    // 1. Role groups & seed invariants (guest id = 0, default user id = 1)
    let guest = db
        .role_groups()
        .find_guest()
        .await
        .expect("find_guest")
        .expect("guest seeded");
    assert_eq!(guest.id, GUEST_GROUP_ID);
    assert!(guest.is_guest);
    assert!(!guest.can_upload);
    assert_eq!(guest.max_file_bytes, 5_242_880);

    let default_group = db
        .role_groups()
        .find_default_user()
        .await
        .expect("find_default_user")
        .expect("default group seeded");
    assert_eq!(default_group.id, DEFAULT_USER_GROUP_ID);
    assert!(default_group.is_default_user);
    assert!(default_group.can_upload);

    // Deleting guest group is forbidden
    assert!(matches!(
        db.role_groups().delete(GUEST_GROUP_ID).await,
        Err(CoreError::Conflict(_))
    ));
    // Guest cannot become default user group
    assert!(matches!(
        db.role_groups()
            .update(
                GUEST_GROUP_ID,
                UpdateRoleGroup {
                    is_default_user: Some(true),
                    ..Default::default()
                },
                base_now,
            )
            .await,
        Err(CoreError::InvalidRequest(_))
    ));

    // Creating a new group assigns id >= 2 (verifies PG sequence sync after seed)
    let mut vip_cfg = RoleGroupConfig::default_user_seed();
    vip_cfg.save_format = SaveFormat::Webp;
    vip_cfg.save_quality = 90;
    let vip = db
        .role_groups()
        .create(NewRoleGroup {
            slug: "vip".to_string(),
            name: "VIP".to_string(),
            is_default_user: false,
            config: vip_cfg.clone(),
            now_ms: base_now,
        })
        .await
        .expect("create vip role group");
    assert!(vip.id >= 2, "expected generated role_group id >= 2, got {}", vip.id);
    assert_eq!(vip.save_format, SaveFormat::Webp);
    assert_eq!(vip.save_quality, 90);

    // Duplicate slug -> Conflict
    assert!(matches!(
        db.role_groups()
            .create(NewRoleGroup {
                slug: "vip".to_string(),
                name: "VIP Dup".to_string(),
                is_default_user: false,
                config: vip_cfg.clone(),
                now_ms: base_now,
            })
            .await,
        Err(CoreError::Conflict(_))
    ));
    // Duplicate is_default_user -> Conflict
    assert!(matches!(
        db.role_groups()
            .create(NewRoleGroup {
                slug: "default2".to_string(),
                name: "Default 2".to_string(),
                is_default_user: true,
                config: vip_cfg,
                now_ms: base_now,
            })
            .await,
        Err(CoreError::Conflict(_))
    ));

    let vip_updated = db
        .role_groups()
        .update(
            vip.id,
            UpdateRoleGroup {
                name: Some("VIP Updated".to_string()),
                ..Default::default()
            },
            base_now + 10,
        )
        .await
        .expect("update vip")
        .expect("vip exists");
    assert_eq!(vip_updated.name, "VIP Updated");
    assert_eq!(
        db.role_groups()
            .find_by_slug("vip")
            .await
            .unwrap()
            .unwrap()
            .id,
        vip.id
    );
    assert!(db.role_groups().list_all().await.unwrap().len() >= 3);

    // 2. Storage strategies & uq_storage_strategies_default conflict
    let s1 = db
        .storage_strategies()
        .create(make_strategy_input("local-primary", true, true, base_now))
        .await
        .expect("create s1");
    assert!(s1.is_default);
    assert_eq!(
        db.storage_strategies().find_default().await.unwrap().unwrap().id,
        s1.id
    );

    // Duplicate default -> Conflict
    assert!(matches!(
        db.storage_strategies()
            .create(make_strategy_input("local-dup-default", true, true, base_now))
            .await,
        Err(CoreError::Conflict(_))
    ));
    // Duplicate name -> Conflict
    assert!(matches!(
        db.storage_strategies()
            .create(make_strategy_input("local-primary", false, true, base_now))
            .await,
        Err(CoreError::Conflict(_))
    ));

    let s2 = db
        .storage_strategies()
        .create(make_strategy_input("local-secondary", false, false, base_now))
        .await
        .expect("create s2");
    let s3 = db
        .storage_strategies()
        .create(make_strategy_input("local-tertiary", false, true, base_now))
        .await
        .expect("create s3");

    // Promoting s2 while s1 is default -> Conflict
    assert!(matches!(
        db.storage_strategies()
            .update(
                s2.id,
                UpdateStorageStrategy {
                    is_default: Some(true),
                    ..Default::default()
                },
                base_now + 5,
            )
            .await,
        Err(CoreError::Conflict(_))
    ));
    // Updating s1 with is_default: Some(true) and clearing public_url_base succeeds
    let s1_upd = db
        .storage_strategies()
        .update(
            s1.id,
            UpdateStorageStrategy {
                is_default: Some(true),
                public_url_base: Some(None),
                ..Default::default()
            },
            base_now + 5,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(s1_upd.is_default);
    assert_eq!(s1_upd.public_url_base, None);
    assert_eq!(db.storage_strategies().list_all().await.unwrap().len(), 3);
    assert_eq!(db.storage_strategies().list_enabled().await.unwrap().len(), 2);
    assert_eq!(
        db.storage_strategies().find_by_name("local-tertiary").await.unwrap().unwrap().id,
        s3.id
    );

    // group_strategies binding CRUD & priority ordering
    assert!(matches!(
        db.role_groups().set_group_strategies(999_999, &[(s1.id, 10)]).await,
        Err(CoreError::NotFound(_))
    ));
    db.role_groups()
        .set_group_strategies(vip.id, &[(s3.id, 20), (s1.id, 10), (s2.id, 5)])
        .await
        .expect("bind group strategies");
    let ordered = db.role_groups().list_strategies_for_group(vip.id).await.unwrap();
    let ordered_ids: Vec<i64> = ordered.iter().map(|(s, _)| s.id).collect();
    assert_eq!(ordered_ids, vec![s2.id, s1.id, s3.id]);
    assert_eq!(db.role_groups().list_bindings_for_group(vip.id).await.unwrap().len(), 3);
    // list_all_bindings returns bindings ordered by group_id ASC, priority ASC, strategy_id ASC
    db.role_groups()
        .set_group_strategies(default_group.id, &[(s3.id, 1)])
        .await
        .expect("bind default group strategy");
    let all_bindings = db.role_groups().list_all_bindings().await.unwrap();
    assert_eq!(all_bindings.len(), 4);
    assert_eq!(
        all_bindings
            .iter()
            .map(|b| (b.group_id, b.strategy_id, b.priority))
            .collect::<Vec<_>>(),
        vec![
            (default_group.id, s3.id, 1),
            (vip.id, s2.id, 5),
            (vip.id, s1.id, 10),
            (vip.id, s3.id, 20),
        ]
    );
    // Disabled strategy s2 is NOT allowed; enabled bound s1 IS allowed
    assert!(!db.role_groups().is_strategy_allowed_for_group(vip.id, s2.id).await.unwrap());
    assert!(db.role_groups().is_strategy_allowed_for_group(vip.id, s1.id).await.unwrap());
    // Invalid FK rolls back without wiping existing bindings
    assert!(matches!(
        db.role_groups().set_group_strategies(vip.id, &[(999_999, 1)]).await,
        Err(CoreError::InvalidRequest(_))
    ));
    assert_eq!(db.role_groups().list_bindings_for_group(vip.id).await.unwrap().len(), 3);
    // Duplicate strategy_id in bindings -> Conflict & rolls back
    assert!(matches!(
        db.role_groups().set_group_strategies(vip.id, &[(s1.id, 1), (s1.id, 2)]).await,
        Err(CoreError::Conflict(_))
    ));
    assert_eq!(db.role_groups().list_bindings_for_group(vip.id).await.unwrap().len(), 3);
    // Deleting strategy referenced by group_strategies -> Conflict (ON DELETE RESTRICT)
    let del_s2 = db.storage_strategies().delete(s2.id).await;
    assert!(
        matches!(del_s2, Err(CoreError::Conflict(_))),
        "expected Conflict deleting referenced strategy, got: {del_s2:?}"
    );

    // 3. Users, sessions, atomic password/disable session revocation, api_tokens
    let admin = db
        .users()
        .create(NewUser {
            username: "admin".to_string(),
            email: "admin@example.com".to_string(),
            password_hash: "$argon2id$hash1".to_string(),
            role: UserRole::Admin,
            group_id: default_group.id,
            status: UserStatus::Active,
            now_ms: base_now,
        })
        .await
        .expect("create admin");
    let alice = db
        .users()
        .create(NewUser {
            username: "alice".to_string(),
            email: "alice@example.com".to_string(),
            password_hash: "$argon2id$alice1".to_string(),
            role: UserRole::User,
            group_id: vip.id,
            status: UserStatus::Active,
            now_ms: base_now,
        })
        .await
        .expect("create alice");
    let bob = db
        .users()
        .create(NewUser {
            username: "bob".to_string(),
            email: "bob@example.com".to_string(),
            password_hash: "$argon2id$bob1".to_string(),
            role: UserRole::User,
            group_id: default_group.id,
            status: UserStatus::Active,
            now_ms: base_now,
        })
        .await
        .expect("create bob");

    assert_eq!(db.users().count_admins().await.unwrap(), 1);
    assert_eq!(db.users().find_by_username("alice").await.unwrap().unwrap().id, alice.id);
    assert_eq!(db.users().find_by_email("bob@example.com").await.unwrap().unwrap().id, bob.id);
    assert_eq!(db.users().list(Pagination::new(2, 0)).await.unwrap().total, 3);
    assert_eq!(db.users().list(Pagination::new(2, 0)).await.unwrap().items.len(), 2);

    // Duplicate username / email -> Conflict; invalid group_id -> InvalidRequest
    assert!(matches!(
        db.users()
            .create(NewUser {
                username: "alice".to_string(),
                email: "alice2@example.com".to_string(),
                password_hash: "h".to_string(),
                role: UserRole::User,
                group_id: default_group.id,
                status: UserStatus::Active,
                now_ms: base_now,
            })
            .await,
        Err(CoreError::Conflict(_))
    ));
    assert!(matches!(
        db.users()
            .create(NewUser {
                username: "ghost".to_string(),
                email: "ghost@example.com".to_string(),
                password_hash: "h".to_string(),
                role: UserRole::User,
                group_id: 999_999,
                status: UserStatus::Active,
                now_ms: base_now,
            })
            .await,
        Err(CoreError::InvalidRequest(_))
    ));
    // Role group referenced by alice cannot be deleted
    assert!(matches!(
        db.role_groups().delete(vip.id).await,
        Err(CoreError::Conflict(_))
    ));

    // Sessions: password update & disable revoke ALL user sessions atomically
    let s_a1_hash = make_hex(0x11);
    let s_a2_hash = make_hex(0x12);
    let s_a_exp_hash = make_hex(0x13);
    let s_b1_hash = make_hex(0x14);
    let s_adm_hash = make_hex(0x15);

    let s_a1 = db
        .sessions()
        .create(NewSession {
            user_id: alice.id,
            token_hash: s_a1_hash.clone(),
            csrf_token: "csrf-a1".to_string(),
            expires_at: base_now + 60_000,
            now_ms: base_now,
        })
        .await
        .unwrap();
    db.sessions()
        .create(NewSession {
            user_id: alice.id,
            token_hash: s_a2_hash.clone(),
            csrf_token: "csrf-a2".to_string(),
            expires_at: base_now + 60_000,
            now_ms: base_now,
        })
        .await
        .unwrap();
    db.sessions()
        .create(NewSession {
            user_id: bob.id,
            token_hash: s_a_exp_hash.clone(),
            csrf_token: "csrf-exp".to_string(),
            expires_at: base_now - 1,
            now_ms: base_now - 10_000,
        })
        .await
        .unwrap();
    db.sessions()
        .create(NewSession {
            user_id: bob.id,
            token_hash: s_b1_hash.clone(),
            csrf_token: "csrf-b1".to_string(),
            expires_at: base_now + 60_000,
            now_ms: base_now,
        })
        .await
        .unwrap();
    db.sessions()
        .create(NewSession {
            user_id: admin.id,
            token_hash: s_adm_hash.clone(),
            csrf_token: "csrf-adm".to_string(),
            expires_at: base_now + 60_000,
            now_ms: base_now,
        })
        .await
        .unwrap();

    assert!(db.sessions().touch(s_a1.id, base_now + 500).await.unwrap());
    assert_eq!(db.sessions().purge_expired(base_now).await.unwrap(), 1);
    assert!(db.sessions().find_by_token_hash(&s_a_exp_hash).await.unwrap().is_none());

    let revoked_pw = db
        .users()
        .update_password_and_revoke_sessions(alice.id, "$argon2id$alice2", base_now + 1000)
        .await
        .expect("update password and revoke");
    assert_eq!(revoked_pw, 2);
    assert_eq!(
        db.users().find_by_id(alice.id).await.unwrap().unwrap().password_hash,
        "$argon2id$alice2"
    );
    assert!(db.sessions().find_by_token_hash(&s_a1_hash).await.unwrap().is_none());
    assert!(db.sessions().find_by_token_hash(&s_a2_hash).await.unwrap().is_none());
    assert!(db.sessions().find_by_token_hash(&s_b1_hash).await.unwrap().is_some());
    assert!(matches!(
        db.users()
            .update_password_and_revoke_sessions(999_999, "x", base_now)
            .await,
        Err(CoreError::NotFound(_))
    ));

    // Disable admin revokes admin sessions while keeping count_admins() == 1 (never reopen /setup)
    let revoked_adm = db
        .users()
        .disable_and_revoke_sessions(admin.id, base_now + 2000)
        .await
        .expect("disable admin");
    assert_eq!(revoked_adm, 1);
    assert_eq!(
        db.users().find_by_id(admin.id).await.unwrap().unwrap().status,
        UserStatus::Disabled
    );
    assert_eq!(db.users().count_admins().await.unwrap(), 1);
    assert!(db.sessions().find_by_token_hash(&s_adm_hash).await.unwrap().is_none());
    assert!(db.sessions().find_by_token_hash(&s_b1_hash).await.unwrap().is_some());
    assert!(matches!(
        db.users().disable_and_revoke_sessions(999_999, base_now).await,
        Err(CoreError::NotFound(_))
    ));
    assert_eq!(db.sessions().delete_all_for_user(bob.id).await.unwrap(), 1);

    // Update user
    let bob_upd = db
        .users()
        .update(
            bob.id,
            UpdateUser {
                username: Some("bobby".to_string()),
                ..Default::default()
            },
            base_now + 2500,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bob_upd.username, "bobby");

    // ApiTokenRepo
    let tok_hash = make_hex(0x22);
    let perms = PermissionSet::from_permissions([Permission::Upload, Permission::Read]);
    let tok = db
        .api_tokens()
        .create(NewApiToken {
            user_id: alice.id,
            name: "sharex".to_string(),
            token_prefix: "xlm_abc123".to_string(),
            token_hash: tok_hash.clone(),
            scopes: perms,
            expires_at: None,
            now_ms: base_now,
        })
        .await
        .unwrap();
    assert_eq!(tok.scopes, perms);
    assert!(db.api_tokens().touch_last_used(tok.id, base_now + 300).await.unwrap());
    assert_eq!(
        db.api_tokens().find_by_token_hash(&tok_hash).await.unwrap().unwrap().last_used_at,
        Some(base_now + 300)
    );
    assert_eq!(db.api_tokens().list_for_user(alice.id).await.unwrap().len(), 1);
    // IDOR check: bob cannot revoke alice's token
    assert!(!db.api_tokens().revoke(tok.id, Some(bob.id), base_now + 400).await.unwrap());
    assert!(db.api_tokens().revoke(tok.id, Some(alice.id), base_now + 400).await.unwrap());
    assert!(!db.api_tokens().revoke(tok.id, Some(alice.id), base_now + 500).await.unwrap());

    // 4. Storage objects, per-tenant dedup, deleting-state anti-resurrection, variants
    let guest_blake = make_hex(0x31);
    let _g1 = db
        .storage_objects()
        .create(make_object_input(None, s1.id, "guest/1.png", &guest_blake, base_now))
        .await
        .unwrap();
    // Guest uploads with identical blake3 must NOT trigger dedup conflict
    let _g2 = db
        .storage_objects()
        .create(make_object_input(None, s1.id, "guest/2.png", &guest_blake, base_now))
        .await
        .unwrap();

    let alice_blake = make_hex(0x32);
    let obj_a = db
        .storage_objects()
        .create(make_object_input(Some(alice.id), s1.id, "a/1.png", &alice_blake, base_now))
        .await
        .unwrap();
    // Same blake3 for bob is allowed (strict tenant isolation)
    let _obj_b = db
        .storage_objects()
        .create(make_object_input(Some(bob.id), s1.id, "b/1.png", &alice_blake, base_now))
        .await
        .unwrap();
    // Duplicate active (alice, s1, blake3) -> Conflict
    assert!(matches!(
        db.storage_objects()
            .create(make_object_input(Some(alice.id), s1.id, "a/dup.png", &alice_blake, base_now))
            .await,
        Err(CoreError::Conflict(_))
    ));
    assert_eq!(
        db.storage_objects()
            .find_active_by_dedup(alice.id, s1.id, &alice_blake)
            .await
            .unwrap()
            .unwrap()
            .id,
        obj_a.id
    );
    assert!(
        db.storage_objects()
            .increment_active_object_ref(obj_a.id, base_now + 10)
            .await
            .unwrap()
    );
    assert_eq!(
        db.storage_objects()
            .decrement_object_ref_if_active(obj_a.id, base_now + 20)
            .await
            .unwrap(),
        DecrementRefOutcome::Decremented { ref_count: 1 }
    );
    // Upsert variants before marking deleted
    let v1 = db
        .image_variants()
        .upsert(NewImageVariant {
            object_id: obj_a.id,
            variant_key: VariantKey::Thumb,
            object_key: "a/1_thumb.webp".to_string(),
            mime: "image/webp".to_string(),
            width: 400,
            height: 300,
            size_bytes: 2048,
            now_ms: base_now,
        })
        .await
        .unwrap();
    let v1_upd = db
        .image_variants()
        .upsert(NewImageVariant {
            object_id: obj_a.id,
            variant_key: VariantKey::Thumb,
            object_key: "a/1_thumb_v2.webp".to_string(),
            mime: "image/webp".to_string(),
            width: 400,
            height: 300,
            size_bytes: 1999,
            now_ms: base_now + 5,
        })
        .await
        .unwrap();
    assert_eq!(v1.id, v1_upd.id);
    assert_eq!(v1_upd.size_bytes, 1999);
    assert!(
        db.image_variants()
            .find_by_object_and_key(obj_a.id, VariantKey::Thumb)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(db.image_variants().list_by_object(obj_a.id).await.unwrap().len(), 1);

    // Cannot mark_deleted while active
    assert!(!db.storage_objects().mark_deleted(obj_a.id, base_now + 30).await.unwrap());

    // Decrement 1 -> 0 atomically transitions to deleting
    assert_eq!(
        db.storage_objects()
            .decrement_object_ref_if_active(obj_a.id, base_now + 30)
            .await
            .unwrap(),
        DecrementRefOutcome::MarkedDeleting { object_id: obj_a.id }
    );
    assert_eq!(
        db.storage_objects()
            .decrement_object_ref_if_active(obj_a.id, base_now + 31)
            .await
            .unwrap(),
        DecrementRefOutcome::NotFoundOrInactive
    );
    // CRITICAL anti-resurrection checks on 'deleting' object
    assert!(
        !db.storage_objects()
            .increment_active_object_ref(obj_a.id, base_now + 32)
            .await
            .unwrap()
    );
    assert!(
        db.images()
            .create_deduplicated_image(
                obj_a.id,
                make_image_input(obj_a.id, Some(alice.id), "revive.png", ImageVisibility::Public, None, base_now + 32),
                None,
                base_now + 32,
            )
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db.storage_objects()
            .find_active_by_dedup(alice.id, s1.id, &alice_blake)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db.storage_objects()
            .list_pending_cleanup(10)
            .await
            .unwrap()
            .iter()
            .any(|o| o.id == obj_a.id)
    );
    // Mark deleted clears image_variants rows
    assert!(db.storage_objects().mark_deleted(obj_a.id, base_now + 40).await.unwrap());
    assert_eq!(
        db.storage_objects().find_by_id(obj_a.id).await.unwrap().unwrap().state,
        StorageObjectState::Deleted
    );
    assert!(db.image_variants().list_by_object(obj_a.id).await.unwrap().is_empty());

    // After obj_a is no longer active, alice can upload identical blake3 again!
    let (obj_a2, img_1, var_job) = db
        .images()
        .create_with_new_object(
            make_object_input(Some(alice.id), s1.id, "a/2.png", &alice_blake, base_now + 50),
            make_image_input(0, Some(alice.id), "cat_100%.png", ImageVisibility::Public, None, base_now + 50),
            Some(NewJob::from_payload(
                &JobPayload::GenerateVariants { object_id: 0 },
                3,
                base_now + 50,
                base_now + 50,
            )),
            None,
        )
        .await
        .expect("create_with_new_object");
    let var_job = var_job.expect("variant job created");
    assert_eq!(var_job.payload_json["object_id"].as_i64(), Some(obj_a2.id));
    assert_eq!(img_1.object_id, obj_a2.id);

    // Unlisted visibility rejected in MVP schema
    assert!(matches!(
        db.images()
            .create(make_image_input(obj_a2.id, Some(alice.id), "u.png", ImageVisibility::Unlisted, None, base_now))
            .await,
        Err(CoreError::InvalidRequest(_))
    ));

    // create_with_new_object rolls back storage_objects when image insert fails (duplicate short_id)
    let rollback_blake = make_hex(0x39);
    let mut dup_img = make_image_input(0, Some(alice.id), "dup.png", ImageVisibility::Public, None, base_now + 55);
    dup_img.short_id = img_1.short_id.clone();
    assert!(matches!(
        db.images()
            .create_with_new_object(
                make_object_input(Some(alice.id), s1.id, "a/rollback.png", &rollback_blake, base_now + 55),
                dup_img,
                None,
                None,
            )
            .await,
        Err(CoreError::Conflict(_))
    ));
    assert!(
        db.storage_objects()
            .find_active_by_dedup(alice.id, s1.id, &rollback_blake)
            .await
            .unwrap()
            .is_none()
    );

    // Dedup second logical image onto obj_a2
    let img_2 = db
        .images()
        .create_deduplicated_image(
            obj_a2.id,
            make_image_input(obj_a2.id, Some(alice.id), "dog_photo.png", ImageVisibility::Private, None, base_now + 60),
            None,
            base_now + 60,
        )
        .await
        .unwrap()
        .expect("dedup image created");
    assert_eq!(
        db.storage_objects().find_by_id(obj_a2.id).await.unwrap().unwrap().ref_count,
        2
    );
    // Dedup rollback check on duplicate short_id leaves ref_count == 2
    let mut dup_dedup = make_image_input(obj_a2.id, Some(alice.id), "dup2.png", ImageVisibility::Public, None, base_now + 61);
    dup_dedup.short_id = img_1.short_id.clone();
    assert!(matches!(
        db.images().create_deduplicated_image(obj_a2.id, dup_dedup, None, base_now + 61).await,
        Err(CoreError::Conflict(_))
    ));
    assert_eq!(
        db.storage_objects().find_by_id(obj_a2.id).await.unwrap().unwrap().ref_count,
        2
    );

    // 5. Albums, filtering (LIKE wildcard escaping), Share links, cascade revoke
    let album = db
        .albums()
        .create(NewAlbum {
            short_id: make_short_id("alb"),
            owner_id: alice.id,
            name: "Pets".to_string(),
            description: Some("Cute".to_string()),
            visibility: AlbumVisibility::Private,
            now_ms: base_now,
        })
        .await
        .unwrap();
    let added = db
        .albums()
        .add_images(album.id, &[img_1.id, img_1.id, img_2.id], base_now + 70)
        .await
        .unwrap();
    assert_eq!(added, 2);
    assert_eq!(db.albums().count_images(album.id).await.unwrap(), 2);
    assert_eq!(db.albums().list_album_links(album.id).await.unwrap().len(), 2);
    assert_eq!(db.albums().list_album_ids_for_image(img_1.id).await.unwrap(), vec![album.id]);
    assert_eq!(db.albums().remove_images(album.id, &[]).await.unwrap(), 0);
    assert_eq!(
        db.albums().remove_images(album.id, &[img_1.id, 999_999]).await.unwrap(),
        1
    );
    assert_eq!(db.albums().count_images(album.id).await.unwrap(), 1);
    assert_eq!(
        db.albums().remove_images(album.id, &[img_1.id]).await.unwrap(),
        0
    );
    assert_eq!(
        db.albums().add_images(album.id, &[img_1.id], base_now + 71).await.unwrap(),
        1
    );
    assert_eq!(db.albums().count_images(album.id).await.unwrap(), 2);
    assert_eq!(
        db.albums().list_images(album.id, Pagination::new(10, 0)).await.unwrap().total,
        2
    );
    let album_upd = db
        .albums()
        .update(
            album.id,
            Some(alice.id),
            UpdateAlbum {
                description: Some(None),
                ..Default::default()
            },
            base_now + 75,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(album_upd.description, None);
    assert!(
        db.albums()
            .update(
                album.id,
                Some(bob.id),
                UpdateAlbum {
                    name: Some("Hack".to_string()),
                    ..Default::default()
                },
                base_now + 76,
            )
            .await
            .unwrap()
            .is_none()
    );

    // Atomic album association within upload image transactions (commit & rollback).
    let atomic_blake = make_hex(0x41);
    let (atomic_obj, atomic_img, _) = db
        .images()
        .create_with_new_object(
            make_object_input(Some(alice.id), s1.id, "a/atomic.png", &atomic_blake, base_now + 77),
            make_image_input(0, Some(alice.id), "atomic.png", ImageVisibility::Public, None, base_now + 77),
            None,
            Some(album.id),
        )
        .await
        .expect("atomic create_with_new_object with album");
    assert_eq!(db.albums().list_album_ids_for_image(atomic_img.id).await.unwrap(), vec![album.id]);
    assert_eq!(db.albums().count_images(album.id).await.unwrap(), 3);

    // Missing album_id rolls back storage_objects, images, and jobs atomically.
    let missing_alb_blake = make_hex(0x42);
    let missing_alb_img = make_image_input(
        0,
        Some(alice.id),
        "missing_alb.png",
        ImageVisibility::Public,
        None,
        base_now + 78,
    );
    let missing_alb_short = missing_alb_img.short_id.clone();
    assert!(matches!(
        db.images()
            .create_with_new_object(
                make_object_input(Some(alice.id), s1.id, "a/missing_alb.png", &missing_alb_blake, base_now + 78),
                missing_alb_img,
                Some(NewJob::from_payload(
                    &JobPayload::GenerateVariants { object_id: 0 },
                    3,
                    base_now + 78,
                    base_now + 78,
                )),
                Some(999_999),
            )
            .await,
        Err(CoreError::NotFound(_))
    ));
    assert!(
        db.storage_objects()
            .find_active_by_dedup(alice.id, s1.id, &missing_alb_blake)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db.images()
            .find_by_short_id(missing_alb_short.as_str())
            .await
            .unwrap()
            .is_none()
    );

    // Atomic dedup image + album_id commit & rollback.
    let atomic_dedup_img = db
        .images()
        .create_deduplicated_image(
            atomic_obj.id,
            make_image_input(atomic_obj.id, Some(alice.id), "atomic_dup.png", ImageVisibility::Public, None, base_now + 79),
            Some(album.id),
            base_now + 79,
        )
        .await
        .unwrap()
        .expect("atomic dedup with album");
    assert_eq!(db.storage_objects().find_by_id(atomic_obj.id).await.unwrap().unwrap().ref_count, 2);
    assert_eq!(db.albums().list_album_ids_for_image(atomic_dedup_img.id).await.unwrap(), vec![album.id]);
    assert_eq!(db.albums().count_images(album.id).await.unwrap(), 4);

    let bad_dedup_img = make_image_input(
        atomic_obj.id,
        Some(alice.id),
        "bad_dedup_alb.png",
        ImageVisibility::Public,
        None,
        base_now + 79,
    );
    let bad_dedup_short = bad_dedup_img.short_id.clone();
    assert!(matches!(
        db.images()
            .create_deduplicated_image(atomic_obj.id, bad_dedup_img, Some(999_999), base_now + 79)
            .await,
        Err(CoreError::NotFound(_))
    ));
    assert_eq!(db.storage_objects().find_by_id(atomic_obj.id).await.unwrap().unwrap().ref_count, 2);
    assert!(
        db.images()
            .find_by_short_id(bad_dedup_short.as_str())
            .await
            .unwrap()
            .is_none()
    );

    // Clean up atomic test images so subsequent assertions stay focused on img_1/img_2.
    assert!(matches!(
        db.images().soft_delete_and_release_object(atomic_img.id, Some(alice.id), base_now + 79).await.unwrap(),
        DeleteImageOutcome::Deleted { .. }
    ));
    assert!(matches!(
        db.images().soft_delete_and_release_object(atomic_dedup_img.id, Some(alice.id), base_now + 79).await.unwrap(),
        DeleteImageOutcome::Deleted { .. }
    ));
    assert_eq!(db.albums().count_images(album.id).await.unwrap(), 2);

    // Batch count, JOIN short_ids, and ID->short_id lookup contracts
    let empty_album = db
        .albums()
        .create(NewAlbum {
            short_id: make_short_id("emp"),
            owner_id: alice.id,
            name: "Empty".to_string(),
            description: None,
            visibility: AlbumVisibility::Private,
            now_ms: base_now + 79,
        })
        .await
        .expect("create empty album");
    let second_album = db
        .albums()
        .create(NewAlbum {
            short_id: make_short_id("sec"),
            owner_id: alice.id,
            name: "Second".to_string(),
            description: None,
            visibility: AlbumVisibility::Public,
            now_ms: base_now + 79,
        })
        .await
        .expect("create second album");
    db.albums()
        .add_images(second_album.id, &[img_1.id], base_now + 79)
        .await
        .expect("add img_1 to second album");

    // Empty inputs return empty maps
    assert!(db.albums().count_images_batch(&[]).await.unwrap().is_empty());
    assert!(db.albums().find_short_ids_by_ids(&[]).await.unwrap().is_empty());
    assert!(db.images().find_short_ids_by_ids(&[]).await.unwrap().is_empty());

    // count_images_batch excludes soft-deleted images (atomic_img/atomic_dedup_img) and omits 0-image albums
    let counts = db
        .albums()
        .count_images_batch(&[album.id, empty_album.id, second_album.id, 999_999])
        .await
        .unwrap();
    assert_eq!(counts.get(&album.id).copied(), Some(2));
    assert_eq!(counts.get(&second_album.id).copied(), Some(1));
    assert_eq!(counts.get(&empty_album.id).copied().unwrap_or(0), 0);
    assert!(!counts.contains_key(&empty_album.id));
    assert!(!counts.contains_key(&999_999));

    // Duplicate album IDs are safe in count_images_batch
    let dup_counts = db
        .albums()
        .count_images_batch(&[album.id, album.id])
        .await
        .unwrap();
    assert_eq!(dup_counts.get(&album.id).copied(), Some(2));

    // list_short_ids_for_image returns JOINed short_ids ordered by albums.id ASC
    let mut expected_albums = vec![(album.id, album.short_id.clone()), (second_album.id, second_album.short_id.clone())];
    expected_albums.sort_by_key(|(id, _)| *id);
    assert_eq!(
        db.albums().list_short_ids_for_image(img_1.id).await.unwrap(),
        expected_albums.into_iter().map(|(_, sid)| sid).collect::<Vec<_>>()
    );
    assert!(db.albums().list_short_ids_for_image(999_999).await.unwrap().is_empty());

    // find_short_ids_by_ids maps existing IDs and omits missing IDs
    let album_sids = db
        .albums()
        .find_short_ids_by_ids(&[album.id, empty_album.id, 999_999])
        .await
        .unwrap();
    assert_eq!(album_sids.len(), 2);
    assert_eq!(album_sids.get(&album.id), Some(&album.short_id));
    assert_eq!(album_sids.get(&empty_album.id), Some(&empty_album.short_id));
    assert!(!album_sids.contains_key(&999_999));

    let image_sids = db
        .images()
        .find_short_ids_by_ids(&[img_1.id, img_2.id, 999_999])
        .await
        .unwrap();
    assert_eq!(image_sids.len(), 2);
    assert_eq!(image_sids.get(&img_1.id), Some(&img_1.short_id));
    assert_eq!(image_sids.get(&img_2.id), Some(&img_2.short_id));
    assert!(!image_sids.contains_key(&999_999));

    // LIKE escaping: "100%" matches "cat_100%.png" only, NOT "dog_photo.png"
    let filtered = db
        .images()
        .list(
            &ImageFilter {
                owner_id: Some(alice.id),
                album_id: Some(album.id),
                strategy_id: Some(s1.id),
                filename_contains: Some("100%".to_string()),
                exclude_deleted: true,
                ..Default::default()
            },
            Pagination::new(20, 0),
        )
        .await
        .unwrap();
    assert_eq!(filtered.total, 1);
    assert_eq!(filtered.items[0].image.id, img_1.id);

    // Shares for img_1, img_2, and album
    let sh_img1 = db
        .share_links()
        .create(NewShareLink {
            code: make_share_code("si1"),
            target_type: ShareTargetType::Image,
            target_id: img_1.id,
            owner_id: alice.id,
            password_hash: None,
            expires_at: None,
            now_ms: base_now,
        })
        .await
        .unwrap();
    let sh_img2 = db
        .share_links()
        .create(NewShareLink {
            code: make_share_code("si2"),
            target_type: ShareTargetType::Image,
            target_id: img_2.id,
            owner_id: alice.id,
            password_hash: Some("$argon2id$pw".to_string()),
            expires_at: Some(base_now + 100_000),
            now_ms: base_now,
        })
        .await
        .unwrap();
    let sh_alb = db
        .share_links()
        .create(NewShareLink {
            code: make_share_code("sal"),
            target_type: ShareTargetType::Album,
            target_id: album.id,
            owner_id: alice.id,
            password_hash: None,
            expires_at: None,
            now_ms: base_now,
        })
        .await
        .unwrap();

    // Soft-delete IDOR check
    assert_eq!(
        db.images()
            .soft_delete_and_release_object(img_1.id, Some(bob.id), base_now + 80)
            .await
            .unwrap(),
        DeleteImageOutcome::NotFoundOrInvalidState
    );
    // Soft-delete img_1 (ref_count 2 -> 1): revokes sh_img1 only, keeps obj_a2 active
    assert_eq!(
        db.images()
            .soft_delete_and_release_object(img_1.id, Some(alice.id), base_now + 80)
            .await
            .unwrap(),
        DeleteImageOutcome::Deleted {
            image_id: img_1.id,
            object_id: obj_a2.id,
            object_marked_deleting: false,
            delete_job_id: None,
        }
    );
    assert!(db.share_links().find_by_id(sh_img1.id).await.unwrap().unwrap().revoked_at.is_some());
    assert!(db.share_links().find_by_id(sh_img2.id).await.unwrap().unwrap().revoked_at.is_none());
    assert_eq!(db.albums().count_images(album.id).await.unwrap(), 1);
    // Double delete is rejected idempotently
    assert_eq!(
        db.images()
            .soft_delete_and_release_object(img_1.id, None, base_now + 81)
            .await
            .unwrap(),
        DeleteImageOutcome::NotFoundOrInvalidState
    );

    // Expire img_2 via sweep_expired_images, then soft-delete img_2 (ref_count 1 -> 0 -> deleting + delete_object job)
    db.images()
        .update(
            img_2.id,
            Some(alice.id),
            UpdateImageRecord {
                expires_at: Some(Some(base_now + 90)),
                ..Default::default()
            },
            base_now + 82,
        )
        .await
        .unwrap();
    let swept = db.images().sweep_expired_images(base_now + 90, 10).await.unwrap();
    assert_eq!(swept, vec![img_2.id]);
    assert_eq!(db.images().list_expired_for_cleanup(10).await.unwrap(), vec![img_2.id]);

    let del_2 = db
        .images()
        .soft_delete_and_release_object(img_2.id, None, base_now + 95)
        .await
        .unwrap();
    match del_2 {
        DeleteImageOutcome::Deleted {
            image_id,
            object_id,
            object_marked_deleting,
            delete_job_id,
        } => {
            assert_eq!(image_id, img_2.id);
            assert_eq!(object_id, obj_a2.id);
            assert!(object_marked_deleting);
            let job_id = delete_job_id.expect("delete_object job enqueued");
            let job = db.jobs().find_by_id(job_id).await.unwrap().unwrap();
            assert_eq!(job.job_type, JobType::DeleteObject);
            assert_eq!(job.payload_json["object_id"].as_i64(), Some(obj_a2.id));
        }
        other => panic!("unexpected delete outcome: {other:?}"),
    }
    assert!(db.share_links().find_by_id(sh_img2.id).await.unwrap().unwrap().revoked_at.is_some());
    assert_eq!(
        db.storage_objects().find_by_id(obj_a2.id).await.unwrap().unwrap().state,
        StorageObjectState::Deleting
    );

    // Delete album revokes album share link
    assert!(
        !db.albums()
            .delete_and_revoke_shares(album.id, Some(bob.id), base_now + 100)
            .await
            .unwrap()
    );
    assert!(
        db.albums()
            .delete_and_revoke_shares(album.id, Some(alice.id), base_now + 100)
            .await
            .unwrap()
    );
    assert!(db.share_links().find_by_id(sh_alb.id).await.unwrap().unwrap().revoked_at.is_some());
    assert!(db.albums().find_by_id(album.id).await.unwrap().is_none());

    // 6. Jobs: lease claiming, concurrency disjointness, backoff, retry, expired lease recovery
    let job_now = base_now + 500_000;
    let mut queued_ids = HashSet::new();
    // Claim & complete existing 2 jobs first (var_job + delete_object job)
    let preexisting = db.jobs().claim_next_jobs("setup-worker", 10, 5_000, job_now).await.unwrap();
    for j in preexisting {
        assert!(db.jobs().complete(j.id, "setup-worker", job_now + 10).await.unwrap());
    }

    for i in 0..8 {
        let j = db
            .jobs()
            .enqueue(NewJob::from_payload(
                &JobPayload::GenerateVariants { object_id: 100 + i },
                2,
                job_now,
                job_now,
            ))
            .await
            .unwrap();
        queued_ids.insert(j.id);
    }
    let future_job = db
        .jobs()
        .enqueue(NewJob::from_payload(
            &JobPayload::GenerateVariants { object_id: 999 },
            2,
            job_now + 60_000,
            job_now,
        ))
        .await
        .unwrap();

    // Two concurrent workers race to claim all 8 runnable jobs (must be disjoint!)
    let barrier = Arc::new(Barrier::new(2));
    let db1 = db.clone();
    let db2 = db.clone();
    let b1 = barrier.clone();
    let b2 = barrier.clone();
    let t1 = tokio::spawn(async move {
        b1.wait().await;
        db1.jobs().claim_next_jobs("w1", 5, 1_000, job_now).await.unwrap()
    });
    let t2 = tokio::spawn(async move {
        b2.wait().await;
        db2.jobs().claim_next_jobs("w2", 5, 1_000, job_now).await.unwrap()
    });
    let c1 = t1.await.unwrap();
    let c2 = t2.await.unwrap();
    let ids1: HashSet<i64> = c1.iter().map(|j| j.id).collect();
    let ids2: HashSet<i64> = c2.iter().map(|j| j.id).collect();
    assert!(ids1.is_disjoint(&ids2), "workers claimed overlapping jobs!");
    let union: HashSet<i64> = ids1.union(&ids2).copied().collect();
    assert_eq!(union, queued_ids);
    assert!(!union.contains(&future_job.id));

    // Wrong worker cannot complete or fail
    let first = c1.first().or_else(|| c2.first()).expect("at least one claimed");
    let owner_worker = first.locked_by.as_deref().unwrap();
    assert!(!db.jobs().complete(first.id, "wrong-worker", job_now + 100).await.unwrap());
    assert_eq!(
        db.jobs()
            .fail_with_backoff(first.id, "wrong-worker", "nope", job_now + 2_000, job_now + 100)
            .await
            .unwrap(),
        JobFailureOutcome::NotFound
    );

    // Fail once -> Requeued (attempts 1 < max 2)
    assert_eq!(
        db.jobs()
            .fail_with_backoff(first.id, owner_worker, "boom1", job_now + 5_000, job_now + 100)
            .await
            .unwrap(),
        JobFailureOutcome::Requeued {
            run_after: job_now + 5_000,
            attempts: 1
        }
    );
    // Expire leases on the remaining 7 running jobs -> requeued
    assert_eq!(db.jobs().requeue_expired_leases(job_now + 1_000).await.unwrap(), 7);
    // Re-claim first at job_now + 5_000 -> fail second time -> Failed (attempts 2 == max 2)
    let batch2 = db.jobs().claim_next_jobs("w3", 10, 5_000, job_now + 5_000).await.unwrap();
    let first_retry = batch2.iter().find(|j| j.id == first.id).expect("first ready again");
    assert_eq!(first_retry.attempts, 2);
    assert_eq!(
        db.jobs()
            .fail_with_backoff(first.id, "w3", "boom2", job_now + 99_000, job_now + 5_100)
            .await
            .unwrap(),
        JobFailureOutcome::Failed { attempts: 2 }
    );
    assert_eq!(
        db.jobs()
            .list(Some(JobState::Failed), Some(JobType::GenerateVariants), Pagination::new(10, 0))
            .await
            .unwrap()
            .total,
        1
    );
    let retried = db.jobs().retry_failed(first.id, job_now + 5_200).await.unwrap().unwrap();
    assert_eq!(retried.state, JobState::Queued);
    assert_eq!(retried.attempts, 0);
    assert!(retried.last_error.is_none());

    // 7. Audit logs & Settings
    let a1 = db
        .audit_logs()
        .record(NewAuditLog {
            actor_id: Some(alice.id),
            action: "image.delete".to_string(),
            target_type: Some("image".to_string()),
            target_id: Some(img_1.short_id.to_string()),
            client_ip: Some("203.0.113.10".to_string()),
            details_json: json!({ "reason": "user_request" }),
            now_ms: base_now,
        })
        .await
        .unwrap();
    assert_eq!(a1.details_json["reason"], "user_request");
    let audit_page = db
        .audit_logs()
        .list(
            &AuditLogFilter {
                actor_id: Some(alice.id),
                action: Some("image.delete".to_string()),
                ..Default::default()
            },
            Pagination::new(10, 0),
        )
        .await
        .unwrap();
    assert_eq!(audit_page.total, 1);

    assert!(db.settings().get("site.name").await.unwrap().is_none());
    let set1 = db
        .settings()
        .set("site.name", json!({ "title": "xlmage" }), Some(admin.id), base_now)
        .await
        .unwrap();
    assert_eq!(set1.value_json["title"], "xlmage");
    let set2 = db
        .settings()
        .set("site.name", json!({ "title": "xlmage-v2" }), Some(admin.id), base_now + 1)
        .await
        .unwrap();
    assert_eq!(set2.value_json["title"], "xlmage-v2");
    assert_eq!(db.settings().list_all().await.unwrap().len(), 1);
    assert!(db.settings().delete("site.name").await.unwrap());
    assert!(!db.settings().delete("site.name").await.unwrap());

    // 8. Storage & deduplication analytics overview (active cohort + tenant isolation)
    let stats_user_a = db
        .users()
        .create(NewUser {
            username: "stats_alice".to_string(),
            email: "stats_alice@example.com".to_string(),
            password_hash: "$argon2id$hash".to_string(),
            role: UserRole::User,
            group_id: DEFAULT_USER_GROUP_ID,
            status: UserStatus::Active,
            now_ms: base_now,
        })
        .await
        .unwrap();
    let stats_user_b = db
        .users()
        .create(NewUser {
            username: "stats_bob".to_string(),
            email: "stats_bob@example.com".to_string(),
            password_hash: "$argon2id$hash".to_string(),
            role: UserRole::User,
            group_id: DEFAULT_USER_GROUP_ID,
            status: UserStatus::Active,
            now_ms: base_now,
        })
        .await
        .unwrap();
    let stats_strat = db
        .storage_strategies()
        .create(make_strategy_input("stats-local", false, true, base_now))
        .await
        .unwrap();
    let (s_obj_a, _, _) = db
        .images()
        .create_with_new_object(
            NewStorageObject {
                owner_id: Some(stats_user_a.id),
                strategy_id: stats_strat.id,
                object_key: "stats/a-shared.png".to_string(),
                blake3: make_hex(0xa1),
                sha256: make_hex(0xa2),
                size_bytes: 1200,
                mime: "image/png".to_string(),
                width: Some(10),
                height: Some(10),
                is_animated: false,
                now_ms: base_now,
            },
            make_image_input(
                0,
                Some(stats_user_a.id),
                "shared1.png",
                ImageVisibility::Public,
                None,
                base_now,
            ),
            None,
            None,
        )
        .await
        .unwrap();
    db.images()
        .create_deduplicated_image(
            s_obj_a.id,
            make_image_input(
                s_obj_a.id,
                Some(stats_user_a.id),
                "shared2.png",
                ImageVisibility::Private,
                None,
                base_now,
            ),
            None,
            base_now,
        )
        .await
        .unwrap()
        .expect("dedup image created");
    db.images()
        .create_with_new_object(
            NewStorageObject {
                owner_id: Some(stats_user_b.id),
                strategy_id: stats_strat.id,
                object_key: "stats/b-only.webp".to_string(),
                blake3: make_hex(0xb1),
                sha256: make_hex(0xb2),
                size_bytes: 800,
                mime: "image/webp".to_string(),
                width: Some(10),
                height: Some(10),
                is_animated: false,
                now_ms: base_now,
            },
            make_image_input(
                0,
                Some(stats_user_b.id),
                "b.webp",
                ImageVisibility::Public,
                None,
                base_now,
            ),
            None,
            None,
        )
        .await
        .unwrap();

    let alice_stats = db.images().get_storage_stats(Some(stats_user_a.id)).await.unwrap();
    assert_eq!(alice_stats.total_images, 2);
    assert_eq!(alice_stats.active_images, 2);
    assert_eq!(alice_stats.unique_objects, 1);
    assert_eq!(alice_stats.logical_bytes, 2400);
    assert_eq!(alice_stats.physical_bytes, 1200);
    assert!(alice_stats.logical_bytes >= alice_stats.physical_bytes);
    assert_eq!(alice_stats.by_mime.len(), 1);
    assert_eq!(alice_stats.by_mime[0].mime, "image/png");
    let strat_row = alice_stats
        .by_strategy
        .iter()
        .find(|s| s.strategy_id == stats_strat.id)
        .expect("strategy row present");
    assert_eq!(strat_row.image_count, 2);
    assert_eq!(strat_row.unique_objects, 1);
    assert_eq!(strat_row.logical_bytes, 2400);
    assert_eq!(strat_row.physical_bytes, 1200);

    let global_stats = db.images().get_storage_stats(None).await.unwrap();
    assert!(global_stats.active_images >= 3);
    assert!(global_stats.logical_bytes >= global_stats.physical_bytes);
    assert!(
        global_stats
            .by_mime
            .iter()
            .any(|m| m.mime == "image/webp" && m.physical_bytes >= 800)
    );

    // 9. Delete grace period & atomic trash restore (cancel job, collision repoint, running conflict, unavailable)
    let trash_now = base_now + 900_000;
    let shared_blake3 = make_hex(0xc1);
    let (tr_obj1, tr_img1, _) = db
        .images()
        .create_with_new_object(
            NewStorageObject {
                owner_id: Some(stats_user_a.id),
                strategy_id: stats_strat.id,
                object_key: "trash/one.png".to_string(),
                blake3: shared_blake3.clone(),
                sha256: make_hex(0xc2),
                size_bytes: 777,
                mime: "image/png".to_string(),
                width: Some(8),
                height: Some(8),
                is_animated: false,
                now_ms: trash_now,
            },
            make_image_input(
                0,
                Some(stats_user_a.id),
                "trash1.png",
                ImageVisibility::Public,
                None,
                trash_now,
            ),
            None,
            None,
        )
        .await
        .unwrap();
    let tr_share = db
        .share_links()
        .create(NewShareLink {
            code: make_share_code("trs"),
            target_type: ShareTargetType::Image,
            target_id: tr_img1.id,
            owner_id: stats_user_a.id,
            password_hash: None,
            expires_at: None,
            now_ms: trash_now,
        })
        .await
        .unwrap();

    let tr_del1 = db
        .images()
        .soft_delete_with_grace(tr_img1.id, Some(stats_user_a.id), trash_now, 3_600_000)
        .await
        .unwrap();
    let tr_job1_id = match tr_del1 {
        DeleteImageOutcome::Deleted {
            object_marked_deleting,
            delete_job_id,
            ..
        } => {
            assert!(object_marked_deleting);
            delete_job_id.expect("delete job scheduled")
        }
        other => panic!("unexpected delete outcome: {other:?}"),
    };
    let tr_job1 = db.jobs().find_by_id(tr_job1_id).await.unwrap().unwrap();
    assert_eq!(tr_job1.run_after, trash_now + 3_600_000);
    assert!(
        db.share_links()
            .find_by_id(tr_share.id)
            .await
            .unwrap()
            .unwrap()
            .revoked_at
            .is_some()
    );

    // IDOR restore rejected
    assert_eq!(
        db.images()
            .restore_image(tr_img1.id, Some(stats_user_b.id), trash_now + 10)
            .await
            .unwrap(),
        RestoreImageOutcome::NotFoundOrInvalidState
    );

    // Valid restore reactivates obj1, cancels queued delete_object job, keeps share revoked
    assert_eq!(
        db.images()
            .restore_image(tr_img1.id, Some(stats_user_a.id), trash_now + 20)
            .await
            .unwrap(),
        RestoreImageOutcome::Restored {
            image_id: tr_img1.id,
            object_id: tr_obj1.id,
            object_reactivated: true,
            job_cancelled: true,
        }
    );
    let tr_job1_after = db.jobs().find_by_id(tr_job1_id).await.unwrap().unwrap();
    assert_eq!(tr_job1_after.state, JobState::Done);
    assert_eq!(
        tr_job1_after.last_error.as_deref(),
        Some("cancelled: image restored")
    );
    let tr_obj1_after = db.storage_objects().find_by_id(tr_obj1.id).await.unwrap().unwrap();
    assert_eq!(tr_obj1_after.state, StorageObjectState::Active);
    assert_eq!(tr_obj1_after.ref_count, 1);
    assert!(
        db.share_links()
            .find_by_id(tr_share.id)
            .await
            .unwrap()
            .unwrap()
            .revoked_at
            .is_some(),
        "revoked share links must stay revoked on restore"
    );

    // Delete again and re-upload identical bytes -> collision guard repoints to obj2, leaves obj1 deleting
    let tr_del2 = db
        .images()
        .soft_delete_with_grace(tr_img1.id, Some(stats_user_a.id), trash_now + 30, 3_600_000)
        .await
        .unwrap();
    let tr_job2_id = match tr_del2 {
        DeleteImageOutcome::Deleted { delete_job_id, .. } => delete_job_id.unwrap(),
        other => panic!("unexpected delete outcome: {other:?}"),
    };
    let (tr_obj2, _tr_img2, _) = db
        .images()
        .create_with_new_object(
            NewStorageObject {
                owner_id: Some(stats_user_a.id),
                strategy_id: stats_strat.id,
                object_key: "trash/two.png".to_string(),
                blake3: shared_blake3,
                sha256: make_hex(0xc2),
                size_bytes: 777,
                mime: "image/png".to_string(),
                width: Some(8),
                height: Some(8),
                is_animated: false,
                now_ms: trash_now + 40,
            },
            make_image_input(
                0,
                Some(stats_user_a.id),
                "reupload.png",
                ImageVisibility::Public,
                None,
                trash_now + 40,
            ),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        db.images()
            .restore_image(tr_img1.id, Some(stats_user_a.id), trash_now + 50)
            .await
            .unwrap(),
        RestoreImageOutcome::Restored {
            image_id: tr_img1.id,
            object_id: tr_obj2.id,
            object_reactivated: false,
            job_cancelled: false,
        }
    );
    assert_eq!(
        db.storage_objects().find_by_id(tr_obj1.id).await.unwrap().unwrap().state,
        StorageObjectState::Deleting
    );
    assert_eq!(
        db.jobs().find_by_id(tr_job2_id).await.unwrap().unwrap().state,
        JobState::Queued,
        "obj1 delete job must remain queued when restore repointed to obj2"
    );
    assert_eq!(
        db.storage_objects().find_by_id(tr_obj2.id).await.unwrap().unwrap().ref_count,
        2
    );

    // Running delete_object job blocks restore with ObjectDeletionInProgress
    let (tr_obj3, tr_img3, _) = db
        .images()
        .create_with_new_object(
            NewStorageObject {
                owner_id: Some(stats_user_a.id),
                strategy_id: stats_strat.id,
                object_key: "trash/three.png".to_string(),
                blake3: make_hex(0xc3),
                sha256: make_hex(0xc4),
                size_bytes: 555,
                mime: "image/png".to_string(),
                width: Some(8),
                height: Some(8),
                is_animated: false,
                now_ms: trash_now + 60,
            },
            make_image_input(
                0,
                Some(stats_user_a.id),
                "running.png",
                ImageVisibility::Public,
                None,
                trash_now + 60,
            ),
            None,
            None,
        )
        .await
        .unwrap();
    let tr_del3 = db
        .images()
        .soft_delete_with_grace(tr_img3.id, Some(stats_user_a.id), trash_now + 65, 0)
        .await
        .unwrap();
    let tr_job3_id = match tr_del3 {
        DeleteImageOutcome::Deleted { delete_job_id, .. } => delete_job_id.unwrap(),
        other => panic!("unexpected delete outcome: {other:?}"),
    };
    let claimed = db
        .jobs()
        .claim_next_jobs("trash-w", 10, 60_000, trash_now + 70)
        .await
        .unwrap();
    assert!(claimed.iter().any(|j| j.id == tr_job3_id));
    assert_eq!(
        db.images()
            .restore_image(tr_img3.id, Some(stats_user_a.id), trash_now + 75)
            .await
            .unwrap(),
        RestoreImageOutcome::ObjectDeletionInProgress
    );

    // Physically deleted object returns ObjectUnavailable
    db.storage_objects()
        .mark_deleted(tr_obj3.id, trash_now + 80)
        .await
        .unwrap();
    assert_eq!(
        db.images()
            .restore_image(tr_img3.id, Some(stats_user_a.id), trash_now + 85)
            .await
            .unwrap(),
        RestoreImageOutcome::ObjectUnavailable
    );
}
