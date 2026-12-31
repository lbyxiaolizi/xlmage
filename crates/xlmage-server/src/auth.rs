//! Authentication resolution (`Session` + CSRF, `Bearer` / `X-API-Key`, guest fallback),
//! HMAC-SHA256 signed cookies bound to share codes, and delete-confirmation CSRF helpers.

use axum::http::{HeaderMap, HeaderValue, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use xlmage_core::security::{KeyContext, constant_time_eq, sha256_hex};
use xlmage_core::{CoreError, RoleGroup, User, now_utc_ms};
use xlmage_shared::{GUEST_GROUP_ID, Permission, PermissionSet, UserRole, UserStatus};

use crate::error::AppError;
use crate::state::{AppState, CachedApiToken, CachedSession, unwrap_arc_core_error};

pub const SESSION_COOKIE_NAME: &str = "xlmage_session";
pub const DELETE_CSRF_COOKIE_NAME: &str = "xlmage_del_csrf";
pub const CSRF_HEADER_NAME: &str = "x-csrf-token";
pub const API_KEY_HEADER_NAME: &str = "x-api-key";

/// Source credential used to authenticate a request.
#[derive(Debug, Clone)]
pub enum AuthMethod {
    Session {
        session_id: i64,
        token_hash: String,
        csrf_token: String,
    },
    ApiToken {
        token_id: i64,
        token_hash: String,
        scopes: PermissionSet,
    },
}

/// Resolved authenticated user with role group and auth source.
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub user: User,
    pub group: RoleGroup,
    pub method: AuthMethod,
}

impl AuthContext {
    pub fn is_admin(&self) -> bool {
        matches!(self.user.role, UserRole::Admin)
    }

    pub fn owner_scope(&self) -> Option<i64> {
        if self.is_admin() {
            None
        } else {
            Some(self.user.id)
        }
    }

    /// Ensures session-cookie mutations carry a valid `X-CSRF-Token` header.
    pub fn verify_csrf_if_session(&self, headers: &HeaderMap) -> Result<(), CoreError> {
        if let AuthMethod::Session { csrf_token, .. } = &self.method {
            let supplied = headers
                .get(CSRF_HEADER_NAME)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .unwrap_or("");
            if supplied.is_empty()
                || !constant_time_eq(supplied.as_bytes(), csrf_token.as_bytes())
            {
                return Err(CoreError::CsrfInvalid);
            }
        }
        Ok(())
    }

    /// Checks whether the caller holds `permission` (sessions have full user permissions;
    /// API tokens must carry the explicit scope or `Permission::Admin`).
    pub fn require_permission(&self, permission: Permission) -> Result<(), CoreError> {
        match &self.method {
            AuthMethod::Session { .. } => {
                if permission == Permission::Admin && !self.is_admin() {
                    return Err(CoreError::Forbidden("admin role required".to_string()));
                }
                Ok(())
            }
            AuthMethod::ApiToken { scopes, .. } => {
                if !scopes.allows(permission) {
                    return Err(CoreError::Forbidden(format!(
                        "API token lacks required scope '{}'",
                        permission.as_str()
                    )));
                }
                if permission == Permission::Admin && !self.is_admin() {
                    return Err(CoreError::Forbidden("admin role required".to_string()));
                }
                Ok(())
            }
        }
    }

    /// Ensures the caller is an active admin (and if authenticated by API token, carries `Admin` scope).
    pub fn require_admin(&self) -> Result<(), CoreError> {
        if !self.is_admin() {
            return Err(CoreError::Forbidden("admin role required".to_string()));
        }
        if let AuthMethod::ApiToken { scopes, .. } = &self.method
            && !scopes.contains(Permission::Admin)
        {
            return Err(CoreError::Forbidden(
                "API token lacks required scope 'admin'".to_string(),
            ));
        }
        Ok(())
    }
}

/// Extracts an API token string from `Authorization: Bearer <token>` or `X-API-Key: <token>`.
pub fn extract_api_token_header(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        let trimmed = auth.trim();
        if let Some((scheme, value)) = trimmed.split_once(' ')
            && scheme.eq_ignore_ascii_case("bearer")
        {
            let token = value.trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }
    headers
        .get(API_KEY_HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Extracts a named cookie value from the HTTP `Cookie` header.
pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for raw in headers.get_all(header::COOKIE).iter() {
        let Ok(cookie_str) = raw.to_str() else {
            continue;
        };
        for pair in cookie_str.split(';') {
            let Some((k, v)) = pair.trim().split_once('=') else {
                continue;
            };
            if k.trim() == name {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

/// Resolves authentication if credentials are present; returns `Ok(None)` when anonymous.
///
/// If credentials ARE presented (Bearer / X-API-Key / Session Cookie) and are invalid, expired,
/// revoked, or belong to a disabled user, returns `Err(CoreError::Unauthorized(_))`.
pub async fn resolve_optional_auth(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<AuthContext>, CoreError> {
    if let Some(raw_token) = extract_api_token_header(headers) {
        let auth = authenticate_api_token(state, &raw_token).await?;
        return Ok(Some(auth));
    }
    if let Some(raw_session) = extract_cookie(headers, SESSION_COOKIE_NAME)
        && !raw_session.is_empty()
    {
        let auth = authenticate_session(state, &raw_session).await?;
        return Ok(Some(auth));
    }
    Ok(None)
}

/// Requires a valid authenticated user (Session or API Token).
pub async fn require_auth(
    state: &AppState,
    headers: &HeaderMap,
    instance: &str,
    trace_id: &str,
) -> Result<AuthContext, AppError> {
    match resolve_optional_auth(state, headers).await {
        Ok(Some(auth)) => Ok(auth),
        Ok(None) => Err(AppError::from_core(
            CoreError::Unauthorized("authentication required".to_string()),
            instance,
            trace_id,
        )),
        Err(err) => Err(AppError::from_core(err, instance, trace_id)),
    }
}

/// Requires an authenticated user AND validates CSRF token on session-cookie state mutations.
pub async fn require_auth_mut(
    state: &AppState,
    headers: &HeaderMap,
    permission: Permission,
    instance: &str,
    trace_id: &str,
) -> Result<AuthContext, AppError> {
    let auth = require_auth(state, headers, instance, trace_id).await?;
    auth.verify_csrf_if_session(headers)
        .map_err(|e| AppError::from_core(e, instance, trace_id))?;
    auth.require_permission(permission)
        .map_err(|e| AppError::from_core(e, instance, trace_id))?;
    Ok(auth)
}

/// Requires an authenticated admin AND validates CSRF token on session-cookie state mutations.
pub async fn require_admin_mut(
    state: &AppState,
    headers: &HeaderMap,
    instance: &str,
    trace_id: &str,
) -> Result<AuthContext, AppError> {
    let auth = require_auth(state, headers, instance, trace_id).await?;
    auth.verify_csrf_if_session(headers)
        .map_err(|e| AppError::from_core(e, instance, trace_id))?;
    auth.require_admin()
        .map_err(|e| AppError::from_core(e, instance, trace_id))?;
    Ok(auth)
}

/// Requires an authenticated admin for read-only endpoints.
pub async fn require_admin_read(
    state: &AppState,
    headers: &HeaderMap,
    instance: &str,
    trace_id: &str,
) -> Result<AuthContext, AppError> {
    let auth = require_auth(state, headers, instance, trace_id).await?;
    auth.require_admin()
        .map_err(|e| AppError::from_core(e, instance, trace_id))?;
    Ok(auth)
}

async fn authenticate_session(state: &AppState, raw_session: &str) -> Result<AuthContext, CoreError> {
    let token_hash = sha256_hex(raw_session.as_bytes());
    let now_ms = now_utc_ms();

    if let Some(cached) = state.caches.sessions.get(&token_hash).await {
        let current_epoch = state.caches.current_user_epoch(cached.user.id);
        if cached.user_epoch == current_epoch
            && cached.session.expires_at > now_ms
            && cached.user.status == UserStatus::Active
            && constant_time_eq(cached.session.token_hash.as_bytes(), token_hash.as_bytes())
        {
            return Ok(AuthContext {
                user: cached.user,
                group: cached.group,
                method: AuthMethod::Session {
                    session_id: cached.session.id,
                    token_hash,
                    csrf_token: cached.session.csrf_token,
                },
            });
        }
        state.caches.invalidate_session(&token_hash).await;
    }

    let cached = state
        .caches
        .sessions
        .try_get_with(token_hash.clone(), async {
            let Some(session) = state.repos.sessions.find_by_token_hash(&token_hash).await? else {
                return Err(CoreError::Unauthorized("invalid session".to_string()));
            };
            if session.expires_at <= now_ms {
                let _ = state.repos.sessions.delete_by_id(session.id).await;
                return Err(CoreError::Unauthorized("session expired".to_string()));
            }
            let Some(user) = state.repos.users.find_by_id(session.user_id).await? else {
                return Err(CoreError::Unauthorized("invalid session user".to_string()));
            };
            if user.status != UserStatus::Active {
                let _ = state.repos.sessions.delete_all_for_user(user.id).await;
                return Err(CoreError::Unauthorized("account is disabled".to_string()));
            }
            let group = state
                .role_group(user.group_id)
                .await?
                .ok_or_else(|| CoreError::Unauthorized("user role group missing".to_string()))?;

            let epoch = state.caches.current_user_epoch(user.id);
            Ok::<_, CoreError>(CachedSession {
                session,
                user,
                group,
                user_epoch: epoch,
            })
        })
        .await
        .map_err(unwrap_arc_core_error)?;

    Ok(AuthContext {
        user: cached.user,
        group: cached.group,
        method: AuthMethod::Session {
            session_id: cached.session.id,
            token_hash,
            csrf_token: cached.session.csrf_token,
        },
    })
}

async fn maybe_touch_api_token(state: &AppState, token_id: i64, now_ms: i64) {
    if state
        .caches
        .token_touch_debounce
        .get(&token_id)
        .await
        .is_some()
    {
        return;
    }
    state.caches.token_touch_debounce.insert(token_id, ()).await;
    let repo = state.repos.api_tokens.clone();
    tokio::spawn(async move {
        let _ = repo.touch_last_used(token_id, now_ms).await;
    });
}

async fn authenticate_api_token(state: &AppState, raw_token: &str) -> Result<AuthContext, CoreError> {
    let token_hash = sha256_hex(raw_token.as_bytes());
    let now_ms = now_utc_ms();

    if let Some(cached) = state.caches.api_tokens.get(&token_hash).await {
        let current_epoch = state.caches.current_user_epoch(cached.user.id);
        let not_expired = cached.token.expires_at.is_none_or(|exp| exp > now_ms);
        if cached.user_epoch == current_epoch
            && cached.token.revoked_at.is_none()
            && not_expired
            && cached.user.status == UserStatus::Active
            && constant_time_eq(cached.token.token_hash.as_bytes(), token_hash.as_bytes())
        {
            maybe_touch_api_token(state, cached.token.id, now_ms).await;
            return Ok(AuthContext {
                user: cached.user,
                group: cached.group,
                method: AuthMethod::ApiToken {
                    token_id: cached.token.id,
                    token_hash,
                    scopes: cached.token.scopes,
                },
            });
        }
        state.caches.invalidate_api_token(&token_hash).await;
    }

    let cached = state
        .caches
        .api_tokens
        .try_get_with(token_hash.clone(), async {
            let Some(token) = state.repos.api_tokens.find_by_token_hash(&token_hash).await? else {
                return Err(CoreError::Unauthorized("invalid API token".to_string()));
            };
            if token.revoked_at.is_some() || token.expires_at.is_some_and(|exp| exp <= now_ms) {
                return Err(CoreError::Unauthorized("API token revoked or expired".to_string()));
            }
            let Some(user) = state.repos.users.find_by_id(token.user_id).await? else {
                return Err(CoreError::Unauthorized("API token owner not found".to_string()));
            };
            if user.status != UserStatus::Active {
                return Err(CoreError::Unauthorized("account is disabled".to_string()));
            }
            let group = state
                .role_group(user.group_id)
                .await?
                .ok_or_else(|| CoreError::Unauthorized("user role group missing".to_string()))?;

            let epoch = state.caches.current_user_epoch(user.id);
            Ok::<_, CoreError>(CachedApiToken {
                token,
                user,
                group,
                user_epoch: epoch,
            })
        })
        .await
        .map_err(unwrap_arc_core_error)?;

    maybe_touch_api_token(state, cached.token.id, now_ms).await;

    Ok(AuthContext {
        user: cached.user,
        group: cached.group,
        method: AuthMethod::ApiToken {
            token_id: cached.token.id,
            token_hash,
            scopes: cached.token.scopes,
        },
    })
}

/// Loads the reserved guest role group (`id = 0`).
pub async fn load_guest_group(state: &AppState) -> Result<RoleGroup, CoreError> {
    if let Some(group) = state.role_group(GUEST_GROUP_ID).await? {
        return Ok(group);
    }
    state
        .repos
        .role_groups
        .find_guest()
        .await?
        .ok_or_else(|| CoreError::Internal("guest role group id=0 missing".to_string()))
}

/// Builds an `HttpOnly; SameSite=Lax` cookie header honoring `config.security.secure_cookies`.
pub fn build_session_cookie(raw_token: &str, max_age_secs: i64, secure: bool) -> Result<HeaderValue, CoreError> {
    let mut cookie = format!(
        "{SESSION_COOKIE_NAME}={raw_token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        max_age_secs.max(0)
    );
    if secure {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie)
        .map_err(|_| CoreError::Internal("invalid session cookie header".to_string()))
}

/// Builds a clearing cookie for logout.
pub fn build_clear_session_cookie(secure: bool) -> HeaderValue {
    let mut cookie = format!("{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0");
    if secure {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie)
        .unwrap_or_else(|_| HeaderValue::from_static("xlmage_session=; Path=/; Max-Age=0"))
}

// ---------------------------------------------------------------------------
// RFC 2104 HMAC-SHA256 helpers (zero extra crates; uses workspace sha2)
// ---------------------------------------------------------------------------

pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        k_block[..32].copy_from_slice(digest.as_slice());
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(out.as_slice());
    arr
}

/// Cookie name scoped uniquely to a share `code`.
pub fn share_cookie_name(code: &str) -> String {
    format!("xlmage_share_{code}")
}

/// Signs a password-unlocked share cookie payload bound explicitly to `code` and `expires_at`.
pub fn sign_share_cookie_value(
    state: &AppState,
    code: &str,
    expires_at_ms: i64,
) -> Result<String, CoreError> {
    let subkey = state.secret_box.derive_subkey(KeyContext::ShareCookie)?;
    let msg = format!("share-v1:{code}:{expires_at_ms}");
    let mac = hmac_sha256(&*subkey, msg.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac);
    Ok(format!("{expires_at_ms}.{sig}"))
}

/// Verifies that the share cookie present on `headers` is validly signed for `code` and unexpired.
pub fn verify_share_cookie(
    state: &AppState,
    headers: &HeaderMap,
    code: &str,
    now_ms: i64,
) -> bool {
    let cookie_name = share_cookie_name(code);
    let Some(val) = extract_cookie(headers, &cookie_name) else {
        return false;
    };
    let Some((exp_str, sig_b64)) = val.split_once('.') else {
        return false;
    };
    let Ok(expires_at_ms) = exp_str.parse::<i64>() else {
        return false;
    };
    if expires_at_ms <= now_ms {
        return false;
    }
    let Ok(subkey) = state.secret_box.derive_subkey(KeyContext::ShareCookie) else {
        return false;
    };
    let msg = format!("share-v1:{code}:{expires_at_ms}");
    let expected_mac = hmac_sha256(&*subkey, msg.as_bytes());
    let expected_sig = URL_SAFE_NO_PAD.encode(expected_mac);
    constant_time_eq(sig_b64.as_bytes(), expected_sig.as_bytes())
}

/// Builds the `Set-Cookie` header for a verified share unlock cookie.
pub fn build_share_cookie_header(
    code: &str,
    value: &str,
    max_age_secs: i64,
    secure: bool,
) -> Result<HeaderValue, CoreError> {
    let name = share_cookie_name(code);
    let mut cookie = format!(
        "{name}={value}; Path=/s/{code}; HttpOnly; SameSite=Lax; Max-Age={}",
        max_age_secs.max(0)
    );
    if secure {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie)
        .map_err(|_| CoreError::Internal("invalid share cookie header".to_string()))
}

/// Computes a stateless CSRF token bound to a specific `delete_token_hash` for ShareX GET confirmation.
pub fn compute_delete_confirm_csrf(
    state: &AppState,
    delete_token_hash: &str,
    nonce: &str,
) -> Result<String, CoreError> {
    let subkey = state.secret_box.derive_subkey(KeyContext::MediaHmac)?;
    let msg = format!("delete-confirm-v1:{delete_token_hash}:{nonce}");
    let mac = hmac_sha256(&*subkey, msg.as_bytes());
    Ok(format!("{nonce}.{}", URL_SAFE_NO_PAD.encode(mac)))
}

/// Verifies the double-submitted delete confirmation CSRF token (cookie + form field + HMAC).
pub fn verify_delete_confirm_csrf(
    state: &AppState,
    headers: &HeaderMap,
    delete_token_hash: &str,
    form_csrf: &str,
) -> bool {
    let Some(cookie_csrf) = extract_cookie(headers, DELETE_CSRF_COOKIE_NAME) else {
        return false;
    };
    if !constant_time_eq(cookie_csrf.as_bytes(), form_csrf.trim().as_bytes()) {
        return false;
    }
    let Some((nonce, _sig)) = form_csrf.trim().split_once('.') else {
        return false;
    };
    if nonce.is_empty() {
        return false;
    }
    let Ok(expected) = compute_delete_confirm_csrf(state, delete_token_hash, nonce) else {
        return false;
    };
    constant_time_eq(form_csrf.trim().as_bytes(), expected.as_bytes())
}

/// Builds the short-lived `HttpOnly; SameSite=Lax` cookie storing the delete confirmation CSRF token.
pub fn build_delete_csrf_cookie(value: &str, secure: bool) -> Result<HeaderValue, CoreError> {
    let mut cookie = format!(
        "{DELETE_CSRF_COOKIE_NAME}={value}; Path=/api/v1/images/by-token; HttpOnly; SameSite=Lax; Max-Age=600"
    );
    if secure {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie)
        .map_err(|_| CoreError::Internal("invalid delete csrf cookie header".to_string()))
}
