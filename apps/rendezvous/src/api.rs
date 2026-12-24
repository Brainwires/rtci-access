//! HTTP API: user registration + sign-in, device registration (token issuance),
//! and the user-scoped device list.
//!
//! - User-scoped endpoints authenticate with an opaque **session** token
//!   (`Authorization: Bearer`, minted by password or passkey sign-in) or HTTP Basic
//!   (`username:password`).
//! - Device registration authenticates the owning user (session/Basic header, or
//!   in-body credentials for native CLI clients) and returns a long-lived device
//!   **bearer token** used by native clients / hosts for the signaling WebSocket.
//! - The browser viewer holds no device token: it connects with the session (see
//!   [`ws_ticket`] / [`ice_servers`]), so relay access requires a live login.

use crate::auth;
use crate::db::{AppState, now_unix};
use crate::error::{AppError, AppResult};
use crate::security::ClientIp;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sqlx::SqlitePool;

// --- request/response bodies ----------------------------------------------

/// Longest username accepted at registration (bytes). Keeps the Argon2 input and
/// the throttle map's keys bounded.
const MAX_USERNAME_LEN: usize = 64;
/// Longest password hashed (bytes); Argon2 cost does not grow with it, but there
/// is no reason to accept megabytes.
const MAX_PASSWORD_LEN: usize = 1024;

/// Hash a password under the Argon2 concurrency gate on the blocking pool — the
/// one way any handler may run Argon2 (see `authenticate_user`).
pub(crate) async fn hash_password_gated(
    gate: std::sync::Arc<tokio::sync::Semaphore>,
    password: String,
) -> anyhow::Result<String> {
    let _permit = gate
        .acquire_owned()
        .await
        .map_err(|_| anyhow::anyhow!("argon2 gate closed"))?;
    tokio::task::spawn_blocking(move || auth::hash_password(&password))
        .await
        .map_err(|e| anyhow::anyhow!("argon2 task: {e}"))?
}

#[derive(Deserialize)]
pub struct RegisterUser {
    username: String,
    password: String,
    /// Bootstrap/provisioning token. Required to create the first account (and to
    /// provision further accounts while signup is closed) when the server has
    /// `RMD_RZ_BOOTSTRAP_TOKEN` set. Ignored when no bootstrap token is configured.
    #[serde(default)]
    bootstrap: Option<String>,
}

#[derive(Deserialize)]
pub struct RegisterDevice {
    /// Legacy in-body credentials (native CLI clients). Optional: a console with a
    /// passkey/password session instead sends an `Authorization` header.
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
    device_id: String,
    name: String,
    /// Device identity public key (base64), stored for TOFU display.
    public_key: String,
    #[serde(default = "default_role")]
    role: String,
}

fn default_role() -> String {
    "both".to_string()
}

#[derive(Serialize)]
pub struct DeviceToken {
    token: String,
    device_id: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct DeviceRow {
    device_id: String,
    name: String,
    public_key: String,
    role: String,
    created_at: i64,
    last_seen: Option<i64>,
    /// Whether the record is bound to an identity key ([`record_key_bound`]): only
    /// then can a host prove it is this device. A console-registered host record
    /// from before 0.10.4 is not, and its host must run `rmdd register`.
    #[sqlx(skip)]
    key_bound: bool,
}

/// `GET /api/device`: the device record a device bearer token is bound to.
#[derive(Serialize)]
pub struct TokenDevice {
    device_id: String,
    name: String,
    role: String,
    /// See [`DeviceRow::key_bound`].
    key_bound: bool,
}

/// What a host record needs at registration, and the way to get it.
const HOST_NEEDS_KEY: &str = "a host registers with its own identity key: run `rmdd register` \
     on the host (a host record without the key can never be verified by a viewer)";

// --- handlers --------------------------------------------------------------

/// `POST /api/register` — create a new account.
///
/// The **first** account always bootstraps (an empty server is unusable
/// otherwise); once any user exists, new sign-ups require the runtime
/// `open_registration` setting to be on. The check + insert is a single atomic
/// statement so concurrent first-account requests can't both slip through the
/// bootstrap window.
pub async fn register_user(
    State(state): State<AppState>,
    Json(body): Json<RegisterUser>,
) -> AppResult<Json<serde_json::Value>> {
    if body.username.trim().is_empty()
        || body.username.len() > MAX_USERNAME_LEN
        || body.password.len() < 8
        || body.password.len() > MAX_PASSWORD_LEN
    {
        return Err(AppError::BadRequest(
            "username required (at most 64 bytes); password must be 8 to 1024 chars".into(),
        ));
    }
    let open = registration_open(&state).await?;
    // Bootstrap/provisioning gate (H4 — first-account land-grab). When a bootstrap
    // token is configured, the empty-table shortcut is disabled unless the caller
    // presents the matching token; a valid token also authorizes operator
    // provisioning while signup is closed. No token configured → legacy free
    // bootstrap of the very first account.
    let (effective_open, allow_bootstrap) = match state.config.bootstrap_token.as_deref() {
        Some(expected) => {
            let ok = body
                .bootstrap
                .as_deref()
                .map(|t| ct_eq(t.as_bytes(), expected.as_bytes()))
                .unwrap_or(false);
            (open || ok, ok)
        }
        None => (open, true),
    };
    // Short-circuit before the expensive Argon2 hash when creation can't succeed
    // (blocks register-spam from burning CPU on a closed instance).
    if !effective_open && !allow_bootstrap {
        return Err(AppError::RegistrationClosed);
    }
    // Argon2id (64 MiB, t=3) runs under the same concurrency gate and on the
    // blocking pool as the login path (M8): a burst of registrations must not
    // pin the async workers or allocate 64 MiB per request without bound.
    let hash = hash_password_gated(state.argon2_gate.clone(), body.password.clone())
        .await
        .map_err(AppError::Internal)?;
    match crate::db::create_user_if_allowed(
        &state.pool,
        &body.username,
        &hash,
        effective_open,
        allow_bootstrap,
    )
    .await
    {
        // No row inserted → users exist and signup is closed.
        Ok(0) => Err(AppError::RegistrationClosed),
        Ok(_) => Ok(Json(serde_json::json!({ "status": "created" }))),
        // UNIQUE violation → username taken.
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            Err(AppError::Conflict("username already taken".into()))
        }
        Err(e) => Err(AppError::Db(e)),
    }
}

#[derive(Deserialize)]
pub struct LoginBody {
    username: String,
    password: String,
}

/// `POST /api/login` — password sign-in for the web console. Verifies the password
/// (with the same per-username lockout/backoff as every other password check) and
/// mints an opaque **session token** the console then presents as
/// `Authorization: Bearer`, mirroring passkey login (`/api/webauthn/login/finish`).
///
/// This makes the console hold a session token *regardless* of sign-in method, so
/// the browser never keeps the raw password around and the connection path has a
/// uniform bearer to authenticate with — one that proves a live login and can be
/// revoked on sign-out, unlike a durable device token.
pub async fn login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Json(body): Json<LoginBody>,
) -> AppResult<Json<serde_json::Value>> {
    let user_id = authenticate_user(&state, &body.username, &body.password, &ip).await?;
    let session = mint_user_session(&state.pool, user_id).await?;
    Ok(Json(
        serde_json::json!({ "session": session, "username": body.username }),
    ))
}

/// Current runtime value of the open-registration flag: the DB `settings` row,
/// falling back to the env-seeded config default if the row is somehow absent.
async fn registration_open(state: &AppState) -> AppResult<bool> {
    match crate::db::get_setting(&state.pool, crate::db::SETTING_OPEN_REGISTRATION).await? {
        Some(v) => Ok(crate::db::parse_bool(&v)),
        None => Ok(state.config.allow_open_registration),
    }
}

#[derive(Deserialize)]
pub struct SetRegistration {
    enabled: bool,
}

/// `GET /api/registration` — public: is new-account signup currently open?
pub async fn get_registration(State(state): State<AppState>) -> AppResult<Json<serde_json::Value>> {
    Ok(Json(
        serde_json::json!({ "open": registration_open(&state).await? }),
    ))
}

/// `POST /api/admin/registration` — flip signup open/closed. Admin bearer token.
pub async fn set_registration(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SetRegistration>,
) -> AppResult<Json<serde_json::Value>> {
    require_admin(&state, &headers)?;
    crate::db::set_setting(
        &state.pool,
        crate::db::SETTING_OPEN_REGISTRATION,
        crate::db::bool_str(body.enabled),
    )
    .await?;
    tracing::info!(
        open = body.enabled,
        "open_registration changed via admin API"
    );
    Ok(Json(serde_json::json!({ "open": body.enabled })))
}

/// `POST /api/devices` — register/refresh a device and issue a bearer token.
pub async fn register_device(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<RegisterDevice>,
) -> AppResult<Json<DeviceToken>> {
    // Auth: an `Authorization` header (a passkey/password console session or Basic)
    // takes precedence; otherwise fall back to in-body username+password (the
    // native CLI clients).
    let user_id = if headers.get(axum::http::header::AUTHORIZATION).is_some() {
        authed_user(&state, &headers, &ip).await?
    } else {
        match (body.username.as_deref(), body.password.as_deref()) {
            (Some(u), Some(p)) => authenticate_user(&state, u, p, &ip).await?,
            _ => return Err(AppError::Unauthorized),
        }
    };

    // A device that presents an identity key must register under that key's
    // fingerprint (L3): otherwise anyone could squat another user's `device_id`
    // (shown in UIs) and lock that device out ("already registered to another
    // account"). The console's placeholder `public_key: "browser"` (no key) is
    // exempt — it is not a key — as is any other non-key string.
    if !device_id_is_for_key(&body.device_id, &body.public_key) {
        return Err(AppError::BadRequest(
            "device_id must be the fingerprint of public_key".into(),
        ));
    }

    let presents_key = is_identity_key(&body.public_key);

    // Find or create the device, enforcing single ownership.
    let existing: Option<(i64, i64, String)> =
        sqlx::query_as("SELECT id, user_id, public_key FROM devices WHERE device_id = ?")
            .bind(&body.device_id)
            .fetch_optional(&state.pool)
            .await?;
    let device_pk = match existing {
        Some((_, owner, _)) if owner != user_id => {
            return Err(AppError::Conflict(
                "device already registered to another account".into(),
            ));
        }
        Some((id, _, stored_key)) => {
            // A console re-issuing a token sends a placeholder key: keep the
            // record's bound identity key rather than overwrite it (which would
            // unbind a verified host). A host record that has no key bound cannot
            // be fixed from here: only the host holds its key.
            let stored_bound = record_key_bound(&body.device_id, &stored_key);
            if role_is_host(&body.role) && !presents_key && !stored_bound {
                return Err(AppError::BadRequest(HOST_NEEDS_KEY.into()));
            }
            let public_key = if presents_key || !stored_bound {
                &body.public_key
            } else {
                &stored_key
            };
            sqlx::query("UPDATE devices SET name = ?, public_key = ?, role = ? WHERE id = ?")
                .bind(&body.name)
                .bind(public_key)
                .bind(&body.role)
                .bind(id)
                .execute(&state.pool)
                .await?;
            id
        }
        None => {
            // A new host record must carry the host's identity key (whose
            // fingerprint is its `device_id`, checked above): a viewer refuses any
            // host that cannot prove the device id it dialed, so a host record with
            // a made-up id and no key (the console's pre-0.10.4 "Register a host")
            // can never be connected to.
            if role_is_host(&body.role) && !presents_key {
                return Err(AppError::BadRequest(HOST_NEEDS_KEY.into()));
            }
            let res = sqlx::query(
                "INSERT INTO devices (user_id, device_id, name, public_key, role, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(user_id)
            .bind(&body.device_id)
            .bind(&body.name)
            .bind(&body.public_key)
            .bind(&body.role)
            .bind(now_unix())
            .execute(&state.pool)
            .await?;
            res.last_insert_rowid()
        }
    };

    // Rotate on re-registration: invalidate the device's prior tokens so they
    // can't accumulate or linger after a leak (M2). Then issue a fresh token.
    let token = issue_device_token(&state, device_pk).await?;

    Ok(Json(DeviceToken {
        token,
        device_id: body.device_id,
    }))
}

/// Whether `device_id` is the fingerprint of `public_key` when the latter is an
/// actual 32-byte hex key; a non-key string (the console's `"browser"`) passes.
fn device_id_is_for_key(device_id: &str, public_key: &str) -> bool {
    match hex::decode(public_key) {
        Ok(pk) if pk.len() == 32 => device_id_from_public_key(&pk) == device_id,
        _ => true,
    }
}

/// Whether `public_key` is an identity key (32 bytes, hex) rather than a
/// placeholder such as the console's `"browser"`.
fn is_identity_key(public_key: &str) -> bool {
    matches!(hex::decode(public_key), Ok(pk) if pk.len() == 32)
}

/// Whether a device record is bound to an identity key: its `public_key` is a
/// 32-byte hex key whose fingerprint is the record's `device_id`. A host proves
/// to a viewer the `device_id` of its key (`rmd_protocol::proof::judge_host_ack`),
/// so only a bound host record can ever be connected to.
pub(crate) fn record_key_bound(device_id: &str, public_key: &str) -> bool {
    match hex::decode(public_key) {
        Ok(pk) if pk.len() == 32 => device_id_from_public_key(&pk) == device_id,
        _ => false,
    }
}

/// Whether a record with `role` is connectable to, i.e. serves as a host.
fn role_is_host(role: &str) -> bool {
    matches!(role, "host" | "both")
}

/// Issue a fresh bearer token for `device_pk`: invalidate the device's prior
/// tokens, then store the SHA-256 hash of a new random token with an optional
/// expiry from config, and return the token (the only time it exists in clear).
async fn issue_device_token(state: &AppState, device_pk: i64) -> AppResult<String> {
    sqlx::query("DELETE FROM device_tokens WHERE device_pk = ?")
        .bind(device_pk)
        .execute(&state.pool)
        .await?;
    let token = auth::generate_token();
    let expires_at = state
        .config
        .token_ttl_secs
        .map(|ttl| now_unix() + ttl as i64);
    sqlx::query(
        "INSERT INTO device_tokens (device_pk, token_hash, created_at, expires_at) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(device_pk)
    .bind(auth::hash_token(&token))
    .bind(now_unix())
    .bind(expires_at)
    .execute(&state.pool)
    .await?;
    Ok(token)
}

/// Body of `POST /api/token/refresh`: a device proves possession of its identity
/// private key (no account password) to re-mint an expired/rotated bearer token.
#[derive(Deserialize)]
pub struct RefreshToken {
    /// Device id (public-key fingerprint prefix, hex) — must equal the SHA-256
    /// fingerprint of `public_key`.
    device_id: String,
    /// The device identity public key, hex-encoded (32 raw ed25519 bytes).
    public_key: String,
    /// Unix seconds when the request was signed (replay window is small).
    timestamp: i64,
    /// ed25519 signature (hex, 64 bytes) over the refresh proof message.
    signature: String,
}

/// Domain-separation tag for the token-refresh proof. Must match the client
/// (`rmd_session::identity::TOKEN_REFRESH_TAG`).
const TOKEN_REFRESH_TAG: &[u8] = b"rmd-token-refresh-v1";
/// How far the signed timestamp may be from the server clock (each way).
const TOKEN_REFRESH_SKEW_SECS: i64 = 120;

/// `POST /api/token/refresh` — re-mint a device's bearer token, authenticated by
/// a signature from the device's identity key (not the account password), so a
/// long-running host can recover on its own when its token expires or is rotated.
///
/// Verifies: the `public_key` hashes to the claimed `device_id`; that device is
/// registered; the signed `timestamp` is fresh; and the signature is valid over
/// `TOKEN_REFRESH_TAG ‖ public_key ‖ timestamp` under that key. Since `device_id`
/// is a collision-resistant hash of the key, only the holder of the matching
/// private key can produce a passing request for a registered device.
pub async fn refresh_token(
    State(state): State<AppState>,
    Json(body): Json<RefreshToken>,
) -> AppResult<Json<DeviceToken>> {
    // Decode the presented public key (32 raw bytes).
    let pub_bytes: [u8; 32] = hex::decode(&body.public_key)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or(AppError::Unauthorized)?;

    // The device_id MUST be the fingerprint of this key, binding the two so an
    // attacker can't refresh some other device's token with their own key.
    if device_id_from_public_key(&pub_bytes) != body.device_id {
        return Err(AppError::Unauthorized);
    }

    // Reject stale/future timestamps (replay window). Over TLS this bounds replay
    // to a couple of minutes; a replay only re-mints the legit device's own token.
    let now = now_unix();
    if (now - body.timestamp).abs() > TOKEN_REFRESH_SKEW_SECS {
        return Err(AppError::Unauthorized);
    }

    // Verify the signature over TAG ‖ public_key ‖ timestamp.
    let sig_bytes: [u8; 64] = hex::decode(&body.signature)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or(AppError::Unauthorized)?;
    if !refresh_signature_valid(&pub_bytes, body.timestamp, &sig_bytes) {
        return Err(AppError::Unauthorized);
    }

    // The device must be registered; look up its row to issue against.
    let device_pk: Option<i64> = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?")
        .bind(&body.device_id)
        .fetch_optional(&state.pool)
        .await?;
    let device_pk = device_pk.ok_or(AppError::Unauthorized)?;

    let token = issue_device_token(&state, device_pk).await?;
    tracing::info!(device_id = %body.device_id, "device re-minted its bearer token (key-authenticated refresh)");
    Ok(Json(DeviceToken {
        token,
        device_id: body.device_id,
    }))
}

/// Derive the stable device id (SHA-256 fingerprint prefix, 32 hex chars) from
/// raw public-key bytes. Mirrors `rmd_session::identity::device_id_from_public_key`.
fn device_id_from_public_key(public_key: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(public_key);
    hex::encode(h.finalize())[..32].to_string()
}

/// Verify an ed25519 signature over the token-refresh proof message
/// `TOKEN_REFRESH_TAG ‖ public_key ‖ timestamp_be` under `pub_bytes`. This byte
/// layout MUST match the client's `rmd_session::identity::token_refresh_message`.
fn refresh_signature_valid(pub_bytes: &[u8; 32], timestamp: i64, sig_bytes: &[u8; 64]) -> bool {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let Ok(vk) = VerifyingKey::from_bytes(pub_bytes) else {
        return false;
    };
    let sig = Signature::from_bytes(sig_bytes);
    let mut msg = Vec::with_capacity(TOKEN_REFRESH_TAG.len() + 32 + 8);
    msg.extend_from_slice(TOKEN_REFRESH_TAG);
    msg.extend_from_slice(pub_bytes);
    msg.extend_from_slice(&timestamp.to_be_bytes());
    vk.verify(&msg, &sig).is_ok()
}

#[cfg(test)]
mod token_refresh_tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    // Build the client's proof message + signature, then check the server accepts
    // it and rejects tampering. Guards the client/server message-format contract.
    #[test]
    fn refresh_signature_roundtrip() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pub_bytes = sk.verifying_key().to_bytes();
        let ts = 1_700_000_000i64;

        let mut msg = Vec::new();
        msg.extend_from_slice(TOKEN_REFRESH_TAG);
        msg.extend_from_slice(&pub_bytes);
        msg.extend_from_slice(&ts.to_be_bytes());
        let sig = sk.sign(&msg).to_bytes();

        assert!(refresh_signature_valid(&pub_bytes, ts, &sig));
        // Wrong timestamp / tampered signature must fail.
        assert!(!refresh_signature_valid(&pub_bytes, ts + 1, &sig));
        let mut bad = sig;
        bad[0] ^= 0x01;
        assert!(!refresh_signature_valid(&pub_bytes, ts, &bad));
        // device_id binding: the id derived from the key is stable/collision-bound.
        assert_eq!(device_id_from_public_key(&pub_bytes).len(), 32);
    }
}

/// `GET /api/devices` — list the authenticated user's devices (Basic auth).
pub async fn list_devices(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> AppResult<Json<Vec<DeviceRow>>> {
    let user_id = authed_user(&state, &headers, &ip).await?;
    let rows = sqlx::query_as::<_, DeviceRow>(
        "SELECT device_id, name, public_key, role, created_at, last_seen \
         FROM devices WHERE user_id = ? ORDER BY created_at",
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await?;
    let rows = rows
        .into_iter()
        .map(|mut r| {
            r.key_bound = record_key_bound(&r.device_id, &r.public_key);
            r
        })
        .collect();
    Ok(Json(rows))
}

/// `GET /api/device` — the device record that the presented device bearer token
/// (`Authorization: Bearer`, header only) is bound to. A host compares the
/// `device_id` with its identity's: a token minted for another record (the
/// console's pre-0.10.4 "Register a host" made one with a random id and no key)
/// signs the host in under an id it cannot prove, and every viewer refuses it.
/// Only device tokens resolve here (not console sessions or plugin credentials).
pub async fn token_device(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<TokenDevice>> {
    let token = bearer_token(&headers).ok_or(AppError::Unauthorized)?;
    let (_, device_id) = resolve_device_token(&state.pool, &token)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let (name, public_key, role): (String, String, String) =
        sqlx::query_as("SELECT name, public_key, role FROM devices WHERE device_id = ?")
            .bind(&device_id)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::Unauthorized)?;
    let key_bound = record_key_bound(&device_id, &public_key);
    Ok(Json(TokenDevice {
        device_id,
        name,
        role,
        key_bound,
    }))
}

/// `DELETE /api/devices/:device_id` — remove a device (Basic auth).
pub async fn delete_device(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let user_id = authed_user(&state, &headers, &ip).await?;
    let res = sqlx::query("DELETE FROM devices WHERE user_id = ? AND device_id = ?")
        .bind(user_id)
        .bind(&device_id)
        .execute(&state.pool)
        .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(Json(serde_json::json!({ "status": "deleted" })))
}

#[derive(Deserialize)]
pub struct RenameDevice {
    name: String,
}

/// `PATCH /api/devices/:device_id` — rename a device (Basic auth). Only the
/// display name changes; the token, key, and role are untouched.
pub async fn rename_device(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(device_id): Path<String>,
    Json(body): Json<RenameDevice>,
) -> AppResult<Json<serde_json::Value>> {
    let user_id = authed_user(&state, &headers, &ip).await?;
    let name = body.name.trim();
    if name.is_empty() {
        return Err(AppError::BadRequest("name required".into()));
    }
    let res = sqlx::query("UPDATE devices SET name = ? WHERE user_id = ? AND device_id = ?")
        .bind(name)
        .bind(user_id)
        .bind(&device_id)
        .execute(&state.pool)
        .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(Json(serde_json::json!({ "status": "renamed" })))
}

// --- ICE / TURN ------------------------------------------------------------

#[derive(Deserialize)]
pub struct TokenQuery {
    /// Deprecated fallback: prefer `Authorization: Bearer <token>` (keeps tokens
    /// out of URLs/logs — H3). Still accepted for existing clients.
    #[serde(default)]
    token: Option<String>,
}

#[derive(Deserialize)]
pub struct IceQuery {
    /// Deprecated fallback: prefer `Authorization: Bearer <token>` (keeps tokens
    /// out of URLs/logs — H3). Still accepted for existing clients.
    #[serde(default)]
    token: Option<String>,
    /// Optional preferred TURN region hint (e.g. `us-east`, `eu-central`).
    #[serde(default)]
    region: Option<String>,
}

/// Extract a bearer token from `Authorization: Bearer <token>`.
fn bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The device token for a request: `Authorization: Bearer` (preferred) or the
/// deprecated `?token=` query fallback.
fn request_token(headers: &HeaderMap, q: &TokenQuery) -> Option<String> {
    bearer_token(headers).or_else(|| q.token.clone())
}

/// If the request carries a valid console **session** as `Authorization: Bearer`,
/// the owning `user_id`. This is the first-party (web-viewer) credential: proof of
/// a live login, *not* a durable device token. A device token or member JWT never
/// matches a `user_sessions` row, so this returns `Ok(None)` for them and the
/// caller falls through to the device-token / JWT resolver. Sessions are only ever
/// read from the header — never a URL query — so they can't leak into access logs.
async fn session_user(state: &AppState, headers: &HeaderMap) -> AppResult<Option<i64>> {
    match bearer_token(headers) {
        Some(bearer) => user_id_for_session(&state.pool, &bearer).await,
        None => Ok(None),
    }
}

/// HMAC-SHA1 coturn credential for `username` (the `--use-auth-secret` scheme).
fn mint_turn_credential(secret: &str, username: &str) -> String {
    // HMAC accepts a key of any length, so this never fails.
    let mut mac =
        Hmac::<Sha1>::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(username.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

/// The current ephemeral TURN credential for `user_id`, minting a fresh one only
/// when the cached credential is missing or near expiry. The username is
/// **user-bound** (`<expiry>:<user_id>`, M1) and reuse caps credential churn (M3).
fn turn_creds_for(
    state: &AppState,
    user_id: i64,
    turn: &crate::config::TurnConfig,
) -> (String, String) {
    let now = now_unix();
    {
        let cache = state.ice_cache.lock().unwrap();
        if let Some((u, c, exp)) = cache.get(&user_id)
            && *exp > now + 60
        {
            return (u.clone(), c.clone());
        }
    }
    let expiry = now + turn.ttl_secs as i64;
    let username = format!("{expiry}:{user_id}");
    let credential = mint_turn_credential(&turn.secret, &username);
    let mut cache = state.ice_cache.lock().unwrap();
    cache.retain(|_, (_, _, e)| *e > now);
    cache.insert(user_id, (username.clone(), credential.clone(), expiry));
    (username, credential)
}

/// `GET /api/ice` — the ICE servers a peer should use for this session.
///
/// Auth: `Authorization: Bearer <device-token>` (preferred) or `?token=`
/// (deprecated). When TURN is configured, returns a `stun:` entry plus a `turn:`
/// entry with **ephemeral** coturn `--use-auth-secret` credentials: `username` is
/// `<expiry-unix>:<user_id>` and `credential` is `base64(HMAC-SHA1(secret, username))`,
/// valid for `ttl_secs`. Otherwise falls back to a public STUN so peers can at
/// least gather server-reflexive candidates. Requires a valid device token, so
/// only registered devices can obtain relay credentials.
pub async fn ice_servers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<IceQuery>,
) -> AppResult<Json<serde_json::Value>> {
    // First-party web viewer authenticates with a live console **session**
    // (`Authorization: Bearer`), proving an active login rather than presenting a
    // durable device token. Otherwise resolve the presented credential via the
    // pluggable resolver: the default accepts device tokens only (resolving the
    // owning user + stamping `last_seen`); a paid build also accepts tenant member
    // JWTs, which resolve to the platform account's admin user_id (so relay rolls up
    // per-account). Only a session or a resolvable credential reaches the relay gate.
    let user_id = if let Some(uid) = session_user(&state, &headers).await? {
        uid
    } else {
        let token = bearer_token(&headers)
            .or_else(|| q.token.clone())
            .ok_or(AppError::Unauthorized)?;
        match state.credential_resolver.resolve(&state.pool, &token).await {
            Some(cred) => cred.user_id,
            None => return Err(AppError::Unauthorized),
        }
    };

    // Ask the relay-entitlement policy whether this user may use TURN. The
    // open-source default (`AllowAll`) always allows; a paid build gates on an
    // active subscription + fair-use. A denial is *not* an error — we still hand
    // back STUN so the session can go peer-to-peer — but we annotate the reason
    // so the console can prompt the user to subscribe.
    let decision = state.entitlement.allow_relay(user_id).await;

    let preferred_region = q
        .region
        .as_deref()
        .or_else(|| headers.get("x-turn-region").and_then(|v| v.to_str().ok()))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut servers: Vec<serde_json::Value> = Vec::new();
    let mut relay_denied: Option<&'static str> = None;
    match &state.config.turn {
        Some(turn) => {
            let creds = if decision.allowed() {
                Some(turn_creds_for(&state, user_id, turn))
            } else {
                relay_denied = decision.reason();
                None
            };
            let creds_ref = creds.as_ref().map(|(u, c)| (u.as_str(), c.as_str()));

            // When a multi-node TurnPool is attached and has healthy nodes,
            // emit STUN/TURN/TURNS entries from the selected node(s).
            if let Some(pool) = &state.turn_pool {
                servers = pool.ice_servers_for(preferred_region, creds_ref);
            }

            // Seamless fallback to the single-TURN config when no pool is
            // configured, the pool is empty, or all nodes are evicted/unhealthy.
            if servers.is_empty() {
                let (host, port) = (&turn.host, turn.port);
                // The coturn STUN endpoint is always safe to hand out (no bandwidth
                // cost); only the relaying `turn:` creds are gated.
                servers.push(serde_json::json!({ "urls": [format!("stun:{host}:{port}")] }));
                if let Some((username, credential)) = creds_ref {
                    servers.push(serde_json::json!({
                        "urls": [
                            format!("turn:{host}:{port}?transport=udp"),
                            format!("turn:{host}:{port}?transport=tcp"),
                        ],
                        "username": username,
                        "credential": credential,
                    }));
                }
            }
        }
        None => {
            servers.push(serde_json::json!({ "urls": ["stun:stun.l.google.com:19302"] }));
        }
    }

    let mut resp = serde_json::json!({ "ice_servers": servers });
    // 402-style hint (kept in the 200 body so STUN-only clients still work):
    // present only when TURN is configured but withheld for this user.
    if let Some(reason) = relay_denied {
        resp["relay"] = serde_json::json!({ "allowed": false, "reason": reason });
    }
    Ok(Json(resp))
}

#[derive(Serialize)]
pub struct WsTicketResp {
    ticket: String,
}

/// `GET /api/ws-ticket` — exchange a device bearer token (`Authorization: Bearer`,
/// or the deprecated `?token=`) for a short-lived, single-use ticket. The client
/// then opens `GET /ws?ticket=<ticket>` so the long-lived token never appears in a
/// URL / proxy log (H3).
pub async fn ws_ticket(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> AppResult<Json<WsTicketResp>> {
    // First-party web viewer: the credential is a live console **session** (proof
    // the user is logged in *right now*), not a durable device token. Mint a fresh,
    // per-connection viewer signaling id so the browser never holds a long-lived
    // relay credential — a stolen or stale `/app/?host=…` URL can't reconnect
    // without an active login. The `v:` prefix can't collide with a colon-free hex
    // `device_id` or a `t:` tenant member id.
    if let Some(user_id) = session_user(&state, &headers).await? {
        let signaling_id = format!("v:{user_id}:{}", &auth::generate_token()[..16]);
        let cred = crate::resolver::ResolvedCredential {
            user_id,
            signaling_id,
        };
        let ticket = state.ws_tickets.issue(&cred);
        return Ok(Json(WsTicketResp { ticket }));
    }
    // Otherwise resolve a bearer credential via the pluggable resolver: a device
    // token (native clients / hosts) or a tenant member JWT (paid build). The
    // deprecated `?token=` query fallback stays for those non-browser callers.
    let token = request_token(&headers, &q).ok_or(AppError::Unauthorized)?;
    let cred = state
        .credential_resolver
        .resolve(&state.pool, &token)
        .await
        .ok_or(AppError::Unauthorized)?;
    let ticket = state.ws_tickets.issue(&cred);
    Ok(Json(WsTicketResp { ticket }))
}

// --- auth helpers ----------------------------------------------------------

/// Resolve `(username, password)` → user id, verifying the Argon2 hash, with a
/// lockout/backoff on repeated failures keyed per (username, client IP) plus a
/// slower global per-username tier (see [`crate::throttle`]).
async fn authenticate_user(
    state: &AppState,
    username: &str,
    password: &str,
    ip: &str,
) -> AppResult<i64> {
    if let Err(retry) = state.throttle.check(username, ip) {
        return Err(AppError::TooManyRequests(retry));
    }
    let row: Option<(i64, String)> =
        sqlx::query_as("SELECT id, password_hash FROM users WHERE username = ?")
            .bind(username)
            .fetch_optional(&state.pool)
            .await?;
    // Always run exactly one Argon2 verify, even when the username doesn't exist:
    // verify against a fixed dummy hash in that case so an unknown user costs the
    // same work as a known user with a wrong password. Otherwise the early-out
    // leaks username existence via timing (account enumeration). A non-existent
    // user is still rejected regardless of the verify result (`id` is `None`).
    let (id, hash) = match row {
        Some((id, hash)) => (Some(id), hash),
        None => (None, auth::dummy_phc().to_string()),
    };
    // Argon2 is CPU + memory heavy (64 MiB / 3 passes). Cap concurrency with a
    // semaphore and run it on the blocking pool so a flood of auth'd requests
    // can't OOM the box or stall the async runtime (H5).
    let _permit = state
        .argon2_gate
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| AppError::Unauthorized)?;
    let pw = password.to_string();
    let ok = tokio::task::spawn_blocking(move || auth::verify_password(&pw, &hash))
        .await
        .unwrap_or(false);
    drop(_permit);
    match id {
        Some(id) if ok => {
            state.throttle.record_success(username, ip);
            Ok(id)
        }
        _ => {
            state.throttle.record_failure(username, ip);
            Err(AppError::Unauthorized)
        }
    }
}

/// Require a valid admin bearer token (`RMD_RZ_ADMIN_TOKEN`). When no admin token
/// is configured on the server, the admin API is disabled entirely (Unauthorized).
fn require_admin(state: &AppState, headers: &HeaderMap) -> AppResult<()> {
    let expected = state
        .config
        .admin_token
        .as_deref()
        .ok_or(AppError::Unauthorized)?;
    let presented = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    if ct_eq(presented.as_bytes(), expected.as_bytes()) {
        Ok(())
    } else {
        Err(AppError::Unauthorized)
    }
}

/// Constant-time byte comparison (length may leak; token length is not secret).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Parse an HTTP Basic `Authorization` header into `(username, password)`.
fn basic_auth(headers: &HeaderMap) -> AppResult<(String, String)> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .ok_or(AppError::Unauthorized)?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|_| AppError::Unauthorized)?;
    let text = String::from_utf8(decoded).map_err(|_| AppError::Unauthorized)?;
    let (user, pass) = text.split_once(':').ok_or(AppError::Unauthorized)?;
    Ok((user.to_string(), pass.to_string()))
}

// --- console session tokens ------------------------------------------------
// A user can sign in to the web console with a passkey, which has no password to
// re-send on each request. Passkey login mints an opaque session token (stored
// hash-only) that the console then presents as `Authorization: Bearer`.

/// How long a console session token stays valid.
const SESSION_TTL_SECS: i64 = 30 * 24 * 3600;

/// Mint a console session token for `user_id` (stored hash-only). Returns the
/// plaintext, shown once to the client. Used by passkey login.
pub async fn mint_user_session(pool: &SqlitePool, user_id: i64) -> AppResult<String> {
    let token = auth::generate_token();
    let now = now_unix();
    sqlx::query(
        "INSERT INTO user_sessions (user_id, token_hash, created_at, expires_at) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(user_id)
    .bind(auth::hash_token(&token))
    .bind(now)
    .bind(now + SESSION_TTL_SECS)
    .execute(pool)
    .await?;
    Ok(token)
}

/// Resolve a console session token → `user_id`, if valid and unexpired. Public so
/// a plugin can authenticate its own user-scoped routes off the same session the
/// console holds (rather than a durable device token).
pub async fn user_id_for_session(pool: &SqlitePool, token: &str) -> AppResult<Option<i64>> {
    let row: Option<(i64,)> =
        sqlx::query_as("SELECT user_id FROM user_sessions WHERE token_hash = ? AND expires_at > ?")
            .bind(auth::hash_token(token))
            .bind(now_unix())
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(u,)| u))
}

/// Delete a console session token (sign-out).
pub async fn revoke_user_session(pool: &SqlitePool, token: &str) -> AppResult<()> {
    sqlx::query("DELETE FROM user_sessions WHERE token_hash = ?")
        .bind(auth::hash_token(token))
        .execute(pool)
        .await?;
    Ok(())
}

/// Authenticate a user-scoped request from its `Authorization` header: a
/// `Bearer <session>` token (from passkey login) or HTTP Basic
/// (`username:password`). This is the single entry point for the device-management
/// endpoints, so they work with either sign-in method.
/// `ip` is the trust-resolved client IP ([`ClientIp`]) for the login throttle.
pub(crate) async fn authed_user(state: &AppState, headers: &HeaderMap, ip: &str) -> AppResult<i64> {
    if let Some(tok) = bearer_token(headers) {
        return user_id_for_session(&state.pool, &tok)
            .await?
            .ok_or(AppError::Unauthorized);
    }
    let (username, password) = basic_auth(headers)?;
    authenticate_user(state, &username, &password, ip).await
}

/// Refresh a device's `last_seen` (a heartbeat while it's connected to `/ws`), so
/// the console/viewer "online" indicator stays accurate for a long-lived host.
pub async fn touch_last_seen(pool: &SqlitePool, device_id: &str) {
    let _ = sqlx::query("UPDATE devices SET last_seen = ? WHERE device_id = ?")
        .bind(now_unix())
        .bind(device_id)
        .execute(pool)
        .await;
}

/// Resolve a device bearer token → `(user_id, device_id)` if the token is valid
/// and unexpired, stamping the device's `last_seen`. This is the single source of
/// truth for device-token auth: [`user_id_for_token`], [`device_id_for_token`],
/// and the default [`crate::resolver::DeviceTokenResolver`] are thin views over it.
pub async fn resolve_device_token(
    pool: &SqlitePool,
    token: &str,
) -> AppResult<Option<(i64, String)>> {
    let token_hash = auth::hash_token(token);
    let now = now_unix();
    let row: Option<(i64, String, i64)> = sqlx::query_as(
        "SELECT d.user_id, d.device_id, d.id \
         FROM device_tokens t JOIN devices d ON d.id = t.device_pk \
         WHERE t.token_hash = ? AND (t.expires_at IS NULL OR t.expires_at > ?)",
    )
    .bind(&token_hash)
    .bind(now)
    .fetch_optional(pool)
    .await?;
    if let Some((user_id, device_id, device_pk)) = row {
        sqlx::query("UPDATE devices SET last_seen = ? WHERE id = ?")
            .bind(now)
            .bind(device_pk)
            .execute(pool)
            .await
            .ok();
        Ok(Some((user_id, device_id)))
    } else {
        Ok(None)
    }
}

/// Resolve a device bearer token → the owning account's `user_id`, if valid and
/// unexpired (also stamps `last_seen`). Thin wrapper over [`resolve_device_token`];
/// kept as-is for the ICE endpoint and for plugin callers (e.g. billing routes).
pub async fn user_id_for_token(pool: &SqlitePool, token: &str) -> AppResult<Option<i64>> {
    Ok(resolve_device_token(pool, token)
        .await?
        .map(|(user_id, _)| user_id))
}

/// Resolve a device bearer token → its `device_id`, if valid and unexpired (also
/// stamps `last_seen`). Thin wrapper over [`resolve_device_token`]; kept for the
/// signaling WebSocket auth.
pub async fn device_id_for_token(pool: &SqlitePool, token: &str) -> AppResult<Option<String>> {
    Ok(resolve_device_token(pool, token)
        .await?
        .map(|(_, device_id)| device_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::db::{AppState, connect_and_migrate};

    async fn pool_with_user(db_name: &str) -> (SqlitePool, i64) {
        let url = format!("sqlite:file:{db_name}?mode=memory&cache=shared");
        let pool = connect_and_migrate(&url).await.unwrap();
        // Bootstrap a single account directly (first-user path).
        crate::db::create_user_if_allowed(&pool, "alice", "hash", false, true)
            .await
            .unwrap();
        let (uid,): (i64,) = sqlx::query_as("SELECT id FROM users WHERE username = ?")
            .bind("alice")
            .fetch_one(&pool)
            .await
            .unwrap();
        (pool, uid)
    }

    fn test_config() -> Config {
        Config {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_url: "sqlite::memory:".to_string(),
            allow_open_registration: false,
            admin_token: None,
            bootstrap_token: None,
            trusted_proxy_header: None,
            token_ttl_secs: None,
            turn: None,
        }
    }

    /// `authenticate_user` accepts the right password, rejects a wrong one, and
    /// rejects an unknown username. The unknown-username path must run the dummy
    /// Argon2 verify (timing equalizer) rather than short-circuiting — this test
    /// exercises that branch and asserts it still fails closed.
    #[tokio::test]
    async fn authenticate_user_verifies_and_unknown_user_is_rejected() {
        let (pool, uid) = pool_with_user("authn_timing").await;
        // Replace alice's placeholder hash with a real Argon2 hash of a known pw.
        let real = auth::hash_password("correct horse").unwrap();
        sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
            .bind(&real)
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        let state = AppState::new(pool, test_config(), rmd_entitlement::allow_all());

        // Correct password → the user id.
        assert_eq!(
            authenticate_user(&state, "alice", "correct horse", "127.0.0.1")
                .await
                .unwrap(),
            uid
        );
        // Wrong password → Unauthorized.
        assert!(matches!(
            authenticate_user(&state, "alice", "wrong", "127.0.0.1").await,
            Err(AppError::Unauthorized)
        ));
        // Unknown username → Unauthorized (runs the dummy-verify equalizer path).
        assert!(matches!(
            authenticate_user(&state, "ghost", "whatever", "127.0.0.1").await,
            Err(AppError::Unauthorized)
        ));
    }

    /// The security-critical property behind session-first-with-device-fallback
    /// resolution (`ws_ticket` / `ice_servers`): a console **session** and a device
    /// **token** live in separate tables, so a given bearer resolves on exactly one
    /// path. A session is never mistaken for a device token (and vice versa), and an
    /// expired session is rejected — so a stale credential can't reach the relay.
    #[tokio::test]
    async fn session_and_device_token_paths_are_isolated() {
        let (pool, uid) = pool_with_user("sess_iso").await;

        // A live session resolves to its owner.
        let session = mint_user_session(&pool, uid).await.unwrap();
        assert_eq!(
            user_id_for_session(&pool, &session).await.unwrap(),
            Some(uid)
        );

        // A device token for the same user, inserted directly.
        let device_token = auth::generate_token();
        sqlx::query(
            "INSERT INTO devices (user_id, device_id, name, public_key, role, created_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind("dev1")
        .bind("d")
        .bind("pk")
        .bind("viewer")
        .bind(now_unix())
        .execute(&pool)
        .await
        .unwrap();
        let (device_pk,): (i64,) = sqlx::query_as("SELECT id FROM devices WHERE device_id = ?")
            .bind("dev1")
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO device_tokens (device_pk, token_hash, created_at, expires_at) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(device_pk)
        .bind(auth::hash_token(&device_token))
        .bind(now_unix())
        .bind(Option::<i64>::None)
        .execute(&pool)
        .await
        .unwrap();

        // Cross-isolation: neither credential resolves on the other's path.
        assert_eq!(
            user_id_for_session(&pool, &device_token).await.unwrap(),
            None
        );
        assert!(
            resolve_device_token(&pool, &session)
                .await
                .unwrap()
                .is_none()
        );

        // Each still resolves correctly on its own path.
        assert_eq!(
            resolve_device_token(&pool, &device_token).await.unwrap(),
            Some((uid, "dev1".to_string()))
        );

        // An expired session is rejected (a stale bearer can't mint a ticket).
        let expired = auth::generate_token();
        sqlx::query(
            "INSERT INTO user_sessions (user_id, token_hash, created_at, expires_at) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(auth::hash_token(&expired))
        .bind(now_unix() - 100)
        .bind(now_unix() - 10)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(user_id_for_session(&pool, &expired).await.unwrap(), None);

        // Garbage resolves to neither.
        assert_eq!(user_id_for_session(&pool, "deadbeef").await.unwrap(), None);
        assert!(
            resolve_device_token(&pool, "deadbeef")
                .await
                .unwrap()
                .is_none()
        );
    }

    /// M8: the registration hash runs under the Argon2 gate. With the gate's only
    /// permit held, the hash does not start; once released, it completes.
    #[tokio::test]
    async fn register_hash_waits_for_the_argon2_gate() {
        use std::sync::Arc;
        use std::time::Duration;
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        let held = gate.clone().acquire_owned().await.unwrap();
        let task = tokio::spawn(super::hash_password_gated(gate.clone(), "pw".repeat(8)));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!task.is_finished(), "the hash must wait for the gate");
        drop(held);
        let hash = tokio::time::timeout(Duration::from_secs(30), task)
            .await
            .expect("completes once the permit is free")
            .unwrap()
            .unwrap();
        assert!(hash.starts_with("$argon2id$"));
    }

    /// A console-registered host record from before 0.10.4 (random id, no key):
    /// `GET /api/device` reports it unbound; it cannot be re-issued a token or
    /// created again from the console; a viewer record still can be; a bound
    /// host record keeps its key when the console re-issues its token; and the
    /// device list marks which records are bound.
    #[tokio::test]
    async fn host_records_must_be_key_bound() {
        let (pool, uid) = pool_with_user("host_key_bound").await;
        let real = auth::hash_password("correct horse").unwrap();
        sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
            .bind(&real)
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        let state = AppState::new(pool.clone(), test_config(), rmd_entitlement::allow_all());

        // The legacy record and its token, as the old console created them.
        let legacy_id = "dd073fd900d14c6f8a3b2e1d0c9b8a71";
        sqlx::query(
            "INSERT INTO devices (user_id, device_id, name, public_key, role, created_at) \
             VALUES (?, ?, 'Office Mac', 'browser', 'host', ?)",
        )
        .bind(uid)
        .bind(legacy_id)
        .bind(now_unix())
        .execute(&pool)
        .await
        .unwrap();
        let (legacy_pk,): (i64,) = sqlx::query_as("SELECT id FROM devices WHERE device_id = ?")
            .bind(legacy_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let legacy_token = issue_device_token(&state, legacy_pk).await.unwrap();

        let bearer = |t: &str| {
            let mut h = HeaderMap::new();
            h.insert(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {t}").parse().unwrap(),
            );
            h
        };
        let Json(dev) = token_device(State(state.clone()), bearer(&legacy_token))
            .await
            .unwrap();
        assert_eq!(dev.device_id, legacy_id);
        assert_eq!(dev.name, "Office Mac");
        assert!(!dev.key_bound, "a random id with no key is not bound");
        // A console session or garbage is not a device token.
        let session = mint_user_session(&pool, uid).await.unwrap();
        assert!(matches!(
            token_device(State(state.clone()), bearer(&session)).await,
            Err(AppError::Unauthorized)
        ));
        assert!(matches!(
            token_device(State(state.clone()), HeaderMap::new()).await,
            Err(AppError::Unauthorized)
        ));

        let register = |device_id: &str, public_key: &str, role: &str| {
            register_device(
                State(state.clone()),
                ClientIp("127.0.0.1".into()),
                HeaderMap::new(),
                Json(RegisterDevice {
                    username: Some("alice".into()),
                    password: Some("correct horse".into()),
                    device_id: device_id.into(),
                    name: "n".into(),
                    public_key: public_key.into(),
                    role: role.into(),
                }),
            )
        };
        // The console can neither re-issue the legacy host's token nor create
        // another keyless host (role `host` or `both`).
        for role in ["host", "both"] {
            assert!(matches!(
                register(legacy_id, "browser", role).await,
                Err(AppError::BadRequest(m)) if m.contains("rmdd register")
            ));
            assert!(matches!(
                register("0123456789abcdef0123456789abcdef", "browser", role).await,
                Err(AppError::BadRequest(m)) if m.contains("rmdd register")
            ));
        }
        // A keyless viewer record is still allowed.
        let _ = register("fedcba9876543210fedcba9876543210", "browser", "viewer")
            .await
            .unwrap();

        // The host registers itself with its key: bound.
        let pk = [5u8; 32];
        let pk_hex = hex::encode(pk);
        let host_id = device_id_from_public_key(&pk);
        let Json(t) = register(&host_id, &pk_hex, "host").await.unwrap();
        let Json(dev) = token_device(State(state.clone()), bearer(&t.token))
            .await
            .unwrap();
        assert_eq!(dev.device_id, host_id);
        assert!(dev.key_bound);
        // The console re-issues its token with a placeholder: the key stays bound.
        let _ = register(&host_id, "browser", "host").await.unwrap();
        let (stored,): (String,) =
            sqlx::query_as("SELECT public_key FROM devices WHERE device_id = ?")
                .bind(&host_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored, pk_hex);

        // The list marks bound records.
        let mut h = HeaderMap::new();
        h.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {session}").parse().unwrap(),
        );
        let Json(rows) = list_devices(State(state.clone()), ClientIp("127.0.0.1".into()), h)
            .await
            .unwrap();
        let bound = |id: &str| rows.iter().find(|r| r.device_id == id).unwrap().key_bound;
        assert!(!bound(legacy_id));
        assert!(bound(&host_id));
        assert!(!bound("fedcba9876543210fedcba9876543210"));
    }

    /// L3: a registration that presents a real key must use that key's
    /// fingerprint as `device_id`; a placeholder (the browser console) is exempt.
    #[test]
    fn device_registration_binds_device_id_to_the_key() {
        let pk = [9u8; 32];
        let hex_pk = hex::encode(pk);
        let id = super::device_id_from_public_key(&pk);
        assert!(super::device_id_is_for_key(&id, &hex_pk));
        assert!(!super::device_id_is_for_key(
            "ab".repeat(16).as_str(),
            &hex_pk
        ));
        assert!(
            !super::device_id_is_for_key(&id.to_uppercase(), &hex_pk) || id == id.to_uppercase()
        );
        assert!(super::device_id_is_for_key("anything", "browser"));
        assert!(super::device_id_is_for_key("anything", ""));
    }
}
