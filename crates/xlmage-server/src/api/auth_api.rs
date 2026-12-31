//! Health probes, setup wizard, authentication, public settings, and API token CRUD.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use xlmage_core::security::{
    generate_opaque_token, hash_password, normalize_public_base_url, sha256_hex,
    token_display_prefix, verify_password,
};
use xlmage_core::{
    CoreError, NewApiToken, NewSession, NewStorageStrategy, NewUser, RateLimitDecision,
    RateLimitQuota, RoleGroup, StorageRegistry, User, now_utc_ms,
};
use xlmage_shared::{
    ApiResponse, AuthMeResponse, ChangePasswordRequest, CreateApiTokenRequest,
    CreatedApiTokenResponse, CurrentUserDto, DEFAULT_USER_GROUP_ID, HealthResponse, KeyTemplate,
    LocalStorageConfig, LoginRequest, Permission, PublicSettingsDto, RegisterRequest,
    SetupInitializeRequest, SetupInitializeResponse, SetupStatusResponse, StorageDriver,
    StorageDriverConfig, UserRole, UserStatus, is_svg_mime,
};

use crate::auth::{
    AuthMethod, build_clear_session_cookie, build_session_cookie, load_guest_group, require_auth,
    require_auth_mut,
};
use crate::error::{AppError, trace_id_from_ext};
use crate::middleware::ClientIp;
use crate::state::{AppState, SESSION_TTL_MS};
use crate::urls::{to_api_token_dto, to_strategy_dto};

/// `GET /healthz` — fast liveness probe (always 200).
pub async fn healthz() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

/// `GET /readyz` — readiness probe executing `SELECT 1` against DB.
pub async fn readyz(State(state): State<AppState>) -> Response {
    match state.db.health_check().await {
        Ok(()) => (
            StatusCode::OK,
            Json(HealthResponse {
                status: "ready".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            }),
        )
            .into_response(),
        Err(err) => {
            tracing::warn!(error = %err, "readiness probe failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(HealthResponse {
                    status: "unavailable".to_string(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                }),
            )
                .into_response()
        }
    }
}

/// `GET /api/v1/setup/status`
pub async fn setup_status(State(state): State<AppState>, ext: axum::http::Extensions) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/setup/status";

    let admin_count = match state.repos.users.count_admins().await {
        Ok(c) => c,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let has_default_strategy = match state.repos.storage_strategies.find_default().await {
        Ok(s) => s.is_some(),
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let has_admin = admin_count > 0;
    Json(ApiResponse::ok(
        "ok",
        SetupStatusResponse {
            initialized: has_admin,
            has_admin,
            has_default_strategy,
            public_base_url: state.config.server.public_base_url.clone(),
        },
    ))
    .into_response()
}

/// `POST /api/v1/setup/init` — atomic one-time first-admin + initial local storage bootstrap.
/// Permanently locks once an admin user exists (409 Conflict).
pub async fn setup_init(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Json(req): Json<SetupInitializeRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/setup/init";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let _guard = state.setup.lock.lock().await;
    let now_ms = now_utc_ms();

    match state.repos.users.count_admins().await {
        Ok(c) if c > 0 => {
            return AppError::from_core(
                CoreError::Conflict("instance is already initialized".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        _ => {}
    }

    if !state.setup.verify(&req.setup_token, now_ms).await {
        return AppError::from_core(
            CoreError::Forbidden("invalid or expired setup token".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let username = req.admin_username.trim().to_string();
    let email = req.admin_email.trim().to_string();
    if username.len() < 2 || username.len() > 64 {
        return AppError::from_core(
            CoreError::InvalidRequest("admin_username must be 2..=64 characters".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    if !email.contains('@') || email.len() > 254 {
        return AppError::from_core(
            CoreError::InvalidRequest("admin_email is invalid".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    if req.admin_password.len() < 8 {
        return AppError::from_core(
            CoreError::InvalidRequest("admin_password must be at least 8 characters".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    if let Some(ref base) = req.public_base_url
        && !base.trim().is_empty()
        && let Err(err) = normalize_public_base_url(base)
    {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    // Validate local storage path BEFORE inserting admin so failure never leaves half-init state.
    let local_cfg = StorageDriverConfig::Local(LocalStorageConfig {
        root: req.local_storage_root.trim().to_string(),
    });
    if let Err(err) = state.storage.test_config(StorageDriver::Local, &local_cfg).await {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    let pw = req.admin_password.clone();
    let password_hash = match state.run_argon2(move || hash_password(&pw)).await {
        Ok(h) => h,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let config_enc = match state.encrypt_strategy_config(&local_cfg) {
        Ok(ct) => ct,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let admin_user = match state
        .repos
        .users
        .create(NewUser {
            username,
            email,
            password_hash,
            role: UserRole::Admin,
            group_id: DEFAULT_USER_GROUP_ID,
            status: UserStatus::Active,
            now_ms,
        })
        .await
    {
        Ok(u) => u,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let strategy = match state
        .repos
        .storage_strategies
        .create(NewStorageStrategy {
            name: "Local Default".to_string(),
            driver: StorageDriver::Local,
            config_enc,
            key_version: state.secret_box.key_version() as i32,
            public_url_base: None,
            url_query_suffix: None,
            key_template: KeyTemplate::default(),
            is_enabled: true,
            is_default: true,
            now_ms,
        })
        .await
    {
        Ok(s) => s,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    if let Err(err) = state
        .repos
        .role_groups
        .set_group_strategies(DEFAULT_USER_GROUP_ID, &[(strategy.id, 0)])
        .await
    {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    if let Err(err) = state.reload_strategy_and_cache(strategy.id).await {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    state.setup.clear().await;
    state
        .record_audit(
            Some(admin_user.id),
            "setup.initialize",
            Some("user"),
            Some(&admin_user.id.to_string()),
            Some(&client_ip),
            serde_json::json!({ "strategy_id": strategy.id }),
        )
        .await;

    let strategy_dto = match to_strategy_dto(&state, &strategy) {
        Ok(dto) => dto,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let resp = SetupInitializeResponse {
        admin_user: CurrentUserDto {
            id: admin_user.id,
            username: admin_user.username,
            email: admin_user.email,
            role: admin_user.role,
            group_id: admin_user.group_id,
            status: admin_user.status,
        },
        default_strategy: strategy_dto,
    };
    (StatusCode::CREATED, Json(ApiResponse::ok("initialized", resp))).into_response()
}

/// `POST /api/v1/auth/login` — verifies Argon2id password under semaphore & rate limit,
/// issues opaque session cookie (`HttpOnly; SameSite=Lax[; Secure]`).
pub async fn login(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Json(req): Json<LoginRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/auth/login";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let rl_key = format!("login:{client_ip}:{}", req.username.trim().to_ascii_lowercase());
    let quota = RateLimitQuota {
        per_minute: 10,
        per_hour: 60,
        per_day: 200,
    };
    if let RateLimitDecision::Limited { retry_after_secs, .. } =
        state.rate_limiter.check(&rl_key, quota)
    {
        return AppError::rate_limited(retry_after_secs, instance, trace_id).into_response();
    }

    let ident = req.username.trim();
    if ident.is_empty() || req.password.is_empty() {
        return AppError::from_core(
            CoreError::Unauthorized("invalid credentials".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let user = if ident.contains('@') {
        state.repos.users.find_by_email(ident).await
    } else {
        state.repos.users.find_by_username(ident).await
    };
    let user = match user {
        Ok(Some(u)) => u,
        Ok(None) => {
            return AppError::from_core(
                CoreError::Unauthorized("invalid credentials".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    if user.status != UserStatus::Active {
        return AppError::from_core(
            CoreError::Unauthorized("account is disabled".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let pw = req.password.clone();
    let phc = user.password_hash.clone();
    let ok = match state.run_argon2(move || verify_password(&pw, &phc)).await {
        Ok(v) => v,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if !ok {
        return AppError::from_core(
            CoreError::Unauthorized("invalid credentials".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let group = match state.role_group(user.group_id).await {
        Ok(Some(g)) => g,
        Ok(None) => {
            return AppError::from_core(
                CoreError::Internal("user role group missing".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    issue_session_response(
        &state,
        user,
        group,
        &client_ip,
        "auth.login",
        StatusCode::OK,
        "logged in",
        instance,
        &trace_id,
    )
    .await
}

/// `POST /api/v1/auth/register` — self-registration gated by `SystemSettings.allow_registration`.
/// Always binds to the configured default non-guest user role group with `UserRole::User`.
pub async fn register(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Json(req): Json<RegisterRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/auth/register";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let settings = match state.system_settings().await {
        Ok(s) => s,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if !settings.allow_registration {
        return AppError::from_core(
            CoreError::Forbidden("registration is disabled".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let rl_key = format!("register:{client_ip}");
    let quota = RateLimitQuota {
        per_minute: 5,
        per_hour: 15,
        per_day: 30,
    };
    if let RateLimitDecision::Limited {
        retry_after_secs, ..
    } = state.rate_limiter.check(&rl_key, quota)
    {
        return AppError::rate_limited(retry_after_secs, instance, trace_id).into_response();
    }

    let username = req.username.trim().to_string();
    let email = req.email.trim().to_string();
    let username_len = username.chars().count();
    if !(2..=64).contains(&username_len)
        || username.contains('@')
        || username.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return AppError::from_core(
            CoreError::InvalidRequest(
                "username must be 2..=64 characters and cannot contain '@', whitespace, or control characters"
                    .to_string(),
            ),
            instance,
            trace_id,
        )
        .into_response();
    }
    let email_valid = email.len() <= 254
        && !email.chars().any(|c| c.is_whitespace() || c.is_control())
        && match email.split_once('@') {
            Some((local, domain)) => !local.is_empty() && !domain.is_empty() && !domain.contains('@'),
            None => false,
        };
    if !email_valid {
        return AppError::from_core(
            CoreError::InvalidRequest("email is invalid".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    let password_len = req.password.len();
    if !(8..=256).contains(&password_len) {
        return AppError::from_core(
            CoreError::InvalidRequest("password must be 8..=256 bytes".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    match state.repos.users.find_by_username(&username).await {
        Ok(Some(_)) => {
            return AppError::from_core(
                CoreError::Conflict("username is already taken".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Ok(None) => {}
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    }
    match state.repos.users.find_by_email(&email).await {
        Ok(Some(_)) => {
            return AppError::from_core(
                CoreError::Conflict("email is already registered".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Ok(None) => {}
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    }

    let group = match state.repos.role_groups.find_default_user().await {
        Ok(Some(g)) if !g.is_guest => g,
        Ok(Some(_)) | Ok(None) => {
            return AppError::from_core(
                CoreError::Internal("default user role group is missing or invalid".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let pw = req.password.clone();
    let password_hash = match state.run_argon2(move || hash_password(&pw)).await {
        Ok(h) => h,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let user = match state
        .repos
        .users
        .create(NewUser {
            username,
            email,
            password_hash,
            role: UserRole::User,
            group_id: group.id,
            status: UserStatus::Active,
            now_ms: now_utc_ms(),
        })
        .await
    {
        Ok(u) => u,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    issue_session_response(
        &state,
        user,
        group,
        &client_ip,
        "auth.register",
        StatusCode::CREATED,
        "registered",
        instance,
        &trace_id,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn issue_session_response(
    state: &AppState,
    user: User,
    group: RoleGroup,
    client_ip: &str,
    audit_action: &str,
    status: StatusCode,
    message: &str,
    instance: &str,
    trace_id: &str,
) -> Response {
    let now_ms = now_utc_ms();
    let expires_at = now_ms.saturating_add(SESSION_TTL_MS);
    let raw_session = match generate_opaque_token("ses_", 32) {
        Ok(t) => t,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let csrf_token = match generate_opaque_token("csrf_", 24) {
        Ok(t) => t,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let token_hash = sha256_hex(raw_session.as_bytes());

    if let Err(err) = state
        .repos
        .sessions
        .create(NewSession {
            user_id: user.id,
            token_hash,
            csrf_token: csrf_token.clone(),
            expires_at,
            now_ms,
        })
        .await
    {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    let cookie = match build_session_cookie(
        &raw_session,
        SESSION_TTL_MS / 1_000,
        state.config.security.secure_cookies,
    ) {
        Ok(c) => c,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    state
        .record_audit(
            Some(user.id),
            audit_action,
            Some("user"),
            Some(&user.id.to_string()),
            Some(client_ip),
            serde_json::json!({}),
        )
        .await;

    let payload = AuthMeResponse {
        user: CurrentUserDto {
            id: user.id,
            username: user.username,
            email: user.email,
            role: user.role,
            group_id: user.group_id,
            status: user.status,
        },
        csrf_token,
        group: group.config(),
    };
    let mut resp = (status, Json(ApiResponse::ok(message, payload))).into_response();
    resp.headers_mut().append(header::SET_COOKIE, cookie);
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    resp
}

/// `POST /api/v1/auth/password` — self-service password change requiring session auth + CSRF.
/// Revokes all existing sessions, invalidates cached auth, and rotates into a fresh session.
pub async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<ChangePasswordRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/auth/password";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.verify_csrf_if_session(&headers) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    if matches!(auth.method, AuthMethod::ApiToken { .. }) {
        return AppError::from_core(
            CoreError::Forbidden("session authentication required to change password".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let new_len = req.new_password.len();
    if !(8..=256).contains(&new_len) {
        return AppError::from_core(
            CoreError::InvalidRequest("new_password must be 8..=256 bytes".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    if req.new_password == req.current_password {
        return AppError::from_core(
            CoreError::InvalidRequest(
                "new_password must differ from current_password".to_string(),
            ),
            instance,
            trace_id,
        )
        .into_response();
    }
    if req.current_password.is_empty() {
        return AppError::from_core(
            CoreError::Unauthorized("current password is incorrect".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let cur = req.current_password;
    let phc = auth.user.password_hash.clone();
    let ok = match state.run_argon2(move || verify_password(&cur, &phc)).await {
        Ok(v) => v,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if !ok {
        return AppError::from_core(
            CoreError::Unauthorized("current password is incorrect".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let new_pw = req.new_password;
    let new_hash = match state.run_argon2(move || hash_password(&new_pw)).await {
        Ok(h) => h,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let now_ms = now_utc_ms();
    if let Err(err) = state
        .repos
        .users
        .update_password_and_revoke_sessions(auth.user.id, &new_hash, now_ms)
        .await
    {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    state.caches.invalidate_user_auth(auth.user.id).await;

    issue_session_response(
        &state,
        auth.user,
        auth.group,
        &client_ip,
        "auth.password_change",
        StatusCode::OK,
        "password updated",
        instance,
        &trace_id,
    )
    .await
}

/// `POST /api/v1/auth/logout` — deletes session, evicts cache, clears cookie.
pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/auth/logout";

    let auth = match require_auth(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.verify_csrf_if_session(&headers) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    if let AuthMethod::Session {
        session_id,
        token_hash,
        ..
    } = &auth.method
    {
        let _ = state.repos.sessions.delete_by_id(*session_id).await;
        state.caches.invalidate_session(token_hash).await;
    }

    let mut resp = Json(ApiResponse::ok("logged out", serde_json::json!({}))).into_response();
    resp.headers_mut().append(
        header::SET_COOKIE,
        build_clear_session_cookie(state.config.security.secure_cookies),
    );
    resp
}

/// `GET /api/v1/auth/me`
pub async fn auth_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/auth/me";

    let auth = match require_auth(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let csrf_token = match &auth.method {
        AuthMethod::Session { csrf_token, .. } => csrf_token.clone(),
        AuthMethod::ApiToken { .. } => String::new(),
    };
    let payload = AuthMeResponse {
        user: CurrentUserDto {
            id: auth.user.id,
            username: auth.user.username,
            email: auth.user.email,
            role: auth.user.role,
            group_id: auth.user.group_id,
            status: auth.user.status,
        },
        csrf_token,
        group: auth.group.config(),
    };
    let mut resp = Json(ApiResponse::ok("ok", payload)).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    resp
}

/// `GET /api/v1/settings/public` — non-secret capability subset for the public portal and `/admin` UI.
pub async fn public_settings(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/settings/public";

    let settings = match state.system_settings().await {
        Ok(s) => s,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let guest = load_guest_group(&state).await.ok();
    let guest_upload_enabled = guest.as_ref().is_some_and(|g| g.can_upload);
    let (guest_max_file_bytes, guest_allowed_mimes) = match guest {
        Some(g) if g.can_upload => {
            let max_bytes =
                (g.max_file_bytes.max(0) as u64).min(state.config.server.global_max_body_bytes);
            let mimes = g
                .allowed_mimes
                .into_iter()
                .filter(|m| settings.allow_svg_upload || !is_svg_mime(m))
                .collect();
            (max_bytes, mimes)
        }
        _ => (0, Vec::new()),
    };
    let mut resp = Json(ApiResponse::ok(
        "ok",
        PublicSettingsDto {
            site_name: settings.site_name,
            site_description: settings.site_description,
            allow_registration: settings.allow_registration,
            allow_url_fetch: settings.allow_url_fetch,
            allow_svg_upload: settings.allow_svg_upload,
            allow_public_gallery: settings.allow_public_gallery,
            guest_upload_enabled,
            guest_max_file_bytes,
            guest_allowed_mimes,
            openapi_enabled: settings.openapi_enabled,
            public_base_url: state.config.server.public_base_url.clone(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
    ))
    .into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-cache"),
    );
    resp
}

/// `GET /api/v1/tokens`
pub async fn list_tokens(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/tokens";

    let auth = match require_auth(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    let tokens = match state.repos.api_tokens.list_for_user(auth.user.id).await {
        Ok(list) => list.iter().map(to_api_token_dto).collect::<Vec<_>>(),
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    Json(ApiResponse::ok("ok", tokens)).into_response()
}

/// `POST /api/v1/tokens` — creates an API token, returning plaintext ONCE and storing SHA-256 hex.
pub async fn create_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<CreateApiTokenRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/tokens";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.verify_csrf_if_session(&headers) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    // Non-admins cannot mint tokens carrying Admin scope.
    if req.scopes.contains(Permission::Admin) && !auth.is_admin() {
        return AppError::from_core(
            CoreError::Forbidden("cannot grant 'admin' scope as non-admin".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    if matches!(auth.method, AuthMethod::ApiToken { .. }) {
        return AppError::from_core(
            CoreError::Forbidden("session authentication required to create API tokens".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 100 {
        return AppError::from_core(
            CoreError::InvalidRequest("token name must be 1..=100 characters".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    if req.scopes.is_empty() {
        return AppError::from_core(
            CoreError::InvalidRequest("token must have at least one scope".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let now_ms = now_utc_ms();
    let expires_at = req
        .expires_in_seconds
        .filter(|&s| s > 0)
        .map(|s| now_ms.saturating_add((s as i64).saturating_mul(1_000)));
    let raw_token = match generate_opaque_token("xlm_", 32) {
        Ok(t) => t,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let prefix = token_display_prefix(&raw_token, 10);
    let token_hash = sha256_hex(raw_token.as_bytes());

    let created = match state
        .repos
        .api_tokens
        .create(NewApiToken {
            user_id: auth.user.id,
            name,
            token_prefix: prefix,
            token_hash,
            scopes: req.scopes,
            expires_at,
            now_ms,
        })
        .await
    {
        Ok(t) => t,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    state
        .record_audit(
            Some(auth.user.id),
            "token.create",
            Some("api_token"),
            Some(&created.id.to_string()),
            Some(&client_ip),
            serde_json::json!({ "prefix": created.token_prefix }),
        )
        .await;

    let mut resp = (
        StatusCode::CREATED,
        Json(ApiResponse::ok(
            "created",
            CreatedApiTokenResponse {
                token: to_api_token_dto(&created),
                plaintext_token: raw_token,
            },
        )),
    )
        .into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    resp
}

/// `DELETE /api/v1/tokens/{id}` — revokes token and immediately evicts from `moka`.
pub async fn revoke_token(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/tokens/{id}");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::Delete, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };

    let existing = match state.repos.api_tokens.find_by_id(id).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("token not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    if !auth.is_admin() && existing.user_id != auth.user.id {
        return AppError::from_core(
            CoreError::NotFound("token not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let revoked = match state
        .repos
        .api_tokens
        .revoke(id, auth.owner_scope(), now_utc_ms())
        .await
    {
        Ok(r) => r,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if !revoked {
        return AppError::from_core(
            CoreError::NotFound("token not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    state.caches.invalidate_api_token(&existing.token_hash).await;
    state
        .record_audit(
            Some(auth.user.id),
            "token.revoke",
            Some("api_token"),
            Some(&id.to_string()),
            Some(&client_ip),
            serde_json::json!({}),
        )
        .await;

    Json(ApiResponse::ok("revoked", serde_json::json!({ "id": id }))).into_response()
}
