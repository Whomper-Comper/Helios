//! `/api/me/*`: sign-in, dashboard, settings, privacy, follows and notifications of the signed-in
//! player, and the admin's account tools. Nothing here is cached.

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::accounts::{self, ProfileUpdate, Session, SettingsUpdate, SignInError};
use crate::admin;
use crate::api::{ApiError, AppState, no_store_json, require_admin, require_admin_mutating};
use crate::ingest::IdentityError;

const MAX_BODY_BYTES: usize = 64 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/me", get(me).delete(delete_me))
        .route("/api/me/sign-in", post(sign_in))
        .route("/api/me/sign-out", post(sign_out))
        .route("/api/me/devices/{id}", delete(sign_out_device))
        .route("/api/me/dashboard", get(dashboard))
        .route("/api/me/settings", put(settings))
        .route("/api/me/anonymous", put(anonymous))
        .route("/api/me/profile", put(profile))
        .route("/api/me/stars", post(stars))
        .route("/api/me/goal", put(set_goal).delete(clear_goal))
        .route("/api/me/follows/{id}", put(follow).delete(unfollow))
        .route("/api/me/notifications", get(notifications))
        .route("/api/me/notifications/read", post(notifications_read))
        .route("/api/admin/accounts", get(admin_accounts))
        .route("/api/admin/accounts/{id}/clear-bio", post(admin_clear_bio))
        .route(
            "/api/admin/accounts/{id}/clear-links",
            post(admin_clear_links),
        )
        .route("/api/admin/accounts/{id}/lock", put(admin_lock))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

fn ok(body: Value) -> Response {
    no_store_json(StatusCode::OK, body)
}

fn done() -> Response {
    ok(json!({ "ok": true }))
}

/// The inner error of an account action is a sentence for the player.
fn checked(result: Result<(), &'static str>) -> Result<Response, ApiError> {
    result
        .map(|()| done())
        .map_err(|m| ApiError::BadRequest(m.to_string()))
}

fn require_enabled(state: &AppState) -> Result<&str, ApiError> {
    state
        .accounts
        .audience()
        .ok_or_else(|| ApiError::NotFound("accounts are not available".to_string()))
}

async fn require_session(state: &AppState, headers: &HeaderMap) -> Result<Session, ApiError> {
    require_enabled(state)?;
    accounts::session_from_headers(&state.pool, headers)
        .await?
        .ok_or_else(|| ApiError::Unauthorized("Sign in first.".to_string()))
}

/// For every request that changes something.
async fn require_change(state: &AppState, headers: &HeaderMap) -> Result<Session, ApiError> {
    if !admin::check_mutating_origin(headers) {
        return Err(ApiError::Forbidden(
            "cross-origin request blocked".to_string(),
        ));
    }
    let session = require_session(state, headers).await?;
    if !accounts::verify_csrf(headers, &session) {
        return Err(ApiError::Forbidden(
            "missing or invalid CSRF token".to_string(),
        ));
    }
    state
        .accounts
        .changes
        .hit(&session.account_id.to_string())
        .await
        .map_err(ApiError::TooManyRequests)?;
    Ok(session)
}

async fn me(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let Some(audience) = state.accounts.audience() else {
        return Ok(ok(json!({ "enabled": false })));
    };
    let mut body = json!({
        "enabled": true,
        "site": audience,
        "signInUrl": state.accounts.sign_in_elsewhere(&headers),
        "account": null
    });
    if let Some(session) = accounts::session_from_headers(&state.pool, &headers).await? {
        body["account"] = accounts::overview(&state.pool, &session).await?;
        body["csrfToken"] = json!(session.csrf_token);
    }
    Ok(ok(body))
}

#[derive(Deserialize)]
struct SignIn {
    token: String,
}

async fn sign_in(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SignIn>,
) -> Result<Response, ApiError> {
    if !admin::check_mutating_origin(&headers) {
        return Err(ApiError::Forbidden(
            "cross-origin request blocked".to_string(),
        ));
    }
    let audience = require_enabled(&state)?;
    if let Some(url) = state.accounts.sign_in_elsewhere(&headers) {
        return Err(ApiError::Forbidden(format!("Sign in at {url}")));
    }
    state
        .accounts
        .sign_ins
        .hit(&admin::client_key(&headers))
        .await
        .map_err(ApiError::TooManyRequests)?;

    let token = body.token.trim();
    let expires = accounts::precheck_token(token, audience, Utc::now())
        .map_err(|p| ApiError::BadRequest(p.message().to_string()))?;
    let client = state
        .accounts
        .client()
        .ok_or_else(|| ApiError::NotFound("accounts are not available".to_string()))?;
    let public_id = client
        .validate_identity_token(token, audience)
        .await
        .map_err(|e| match e {
            IdentityError::Rejected => ApiError::BadRequest(
                "OpenFront did not accept this token. Generate a new one and try again."
                    .to_string(),
            ),
            IdentityError::Unavailable => ApiError::ServiceUnavailable(
                "OpenFront cannot check tokens right now. Try again in a minute.".to_string(),
            ),
        })?;
    let device = accounts::device_label(&headers);
    let (session_token, is_new) =
        accounts::sign_in(&state.pool, &public_id, token, expires, &device)
            .await
            .map_err(|e| match e {
                SignInError::AlreadyUsed => ApiError::BadRequest(
                    "This token was already used. Generate a new one.".to_string(),
                ),
                SignInError::Database(e) => e.into(),
            })?;
    if is_new {
        state.cache.invalidate_all().await;
    }
    let mut res = ok(json!({ "ok": true, "isNew": is_new }));
    if let Some(cookie) = accounts::session_cookie(&session_token, &headers) {
        res.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(res)
}

fn signed_out(headers: &HeaderMap) -> Response {
    let mut res = done();
    for cookie in accounts::cleared_cookies(headers) {
        res.headers_mut().append(header::SET_COOKIE, cookie);
    }
    res
}

#[derive(Deserialize)]
struct SignOut {
    #[serde(default)]
    everywhere: bool,
}

async fn sign_out(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SignOut>,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    accounts::sign_out(&state.pool, &session, body.everywhere).await?;
    Ok(signed_out(&headers))
}

async fn sign_out_device(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    if accounts::sign_out_device(&state.pool, &session, &id).await? {
        Ok(done())
    } else {
        Err(ApiError::NotFound("device not found".to_string()))
    }
}

async fn dashboard(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_session(&state, &headers).await?;
    Ok(ok(accounts::dashboard(&state.pool, &session).await?))
}

async fn settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SettingsUpdate>,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    accounts::update_settings(&state.pool, session.account_id, body).await?;
    state.cache.invalidate_all().await;
    Ok(done())
}

/// Old match labels take seconds to update, so that part continues in the background. The
/// sweeper finishes it if the server restarts first.
fn apply_labels_in_background(state: &AppState) {
    let (pool, cache) = (state.pool.clone(), state.cache.clone());
    tokio::spawn(async move {
        if let Err(error) = accounts::apply_label_changes(&pool).await {
            tracing::warn!(%error, "could not update match labels yet");
        }
        cache.invalidate_all().await;
    });
}

#[derive(Deserialize)]
struct Anonymous {
    anonymous: bool,
}

async fn anonymous(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Anonymous>,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    accounts::set_anonymous(&state.pool, &session.public_id, body.anonymous).await?;
    state.cache.invalidate_all().await;
    apply_labels_in_background(&state);
    Ok(done())
}

async fn profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ProfileUpdate>,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    let saved = accounts::update_profile(&state.pool, &session, body).await?;
    state.cache.invalidate_all().await;
    checked(saved)
}

#[derive(Deserialize)]
struct Stars {
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
}

async fn stars(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Stars>,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    accounts::change_stars(&state.pool, session.account_id, &body.add, &body.remove).await?;
    Ok(done())
}

#[derive(Deserialize)]
struct Goal {
    target: f64,
}

async fn set_goal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Goal>,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    checked(accounts::set_goal(&state.pool, &session, body.target).await?)
}

async fn clear_goal(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    accounts::clear_goal(&state.pool, session.account_id).await?;
    Ok(done())
}

async fn follow(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    checked(accounts::follow(&state.pool, &session, &id).await?)
}

async fn unfollow(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    accounts::unfollow(&state.pool, session.account_id, &id).await?;
    Ok(done())
}

async fn notifications(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_session(&state, &headers).await?;
    let items = accounts::notifications(&state.pool, session.account_id).await?;
    Ok(ok(json!({ "items": items })))
}

async fn notifications_read(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    accounts::mark_notifications_read(&state.pool, session.account_id).await?;
    Ok(done())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteMe {
    #[serde(default)]
    keep_hidden: bool,
}

async fn delete_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<DeleteMe>,
) -> Result<Response, ApiError> {
    let session = require_change(&state, &headers).await?;
    accounts::delete_account(&state.pool, &session, body.keep_hidden).await?;
    state.cache.invalidate_all().await;
    apply_labels_in_background(&state);
    Ok(signed_out(&headers))
}

async fn admin_accounts(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_admin(&state, &headers).await?;
    let mut body = accounts::admin_list(&state.pool).await?;
    body["enabled"] = json!(state.accounts.audience().is_some());
    Ok(ok(body))
}

/// Audit entries name the account number only: the log outlives deleted players.
async fn admin_action(
    state: &AppState,
    headers: &HeaderMap,
    actor: &str,
    action: &str,
    account_id: i64,
    found: bool,
) -> Result<Response, ApiError> {
    if !found {
        return Err(ApiError::NotFound("account not found".to_string()));
    }
    state.cache.invalidate_all().await;
    admin::record_audit(
        &state.pool,
        actor,
        action,
        &format!("account #{account_id}"),
        &admin::audit_client_hint(headers),
    )
    .await;
    Ok(done())
}

async fn admin_clear_bio(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let admin = require_admin_mutating(&state, &headers).await?;
    let found = accounts::admin_clear_bio(&state.pool, id).await?;
    admin_action(&state, &headers, &admin.username, "bio_cleared", id, found).await
}

async fn admin_clear_links(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let admin = require_admin_mutating(&state, &headers).await?;
    let found = accounts::admin_clear_links(&state.pool, id).await?;
    admin_action(
        &state,
        &headers,
        &admin.username,
        "links_cleared",
        id,
        found,
    )
    .await
}

#[derive(Deserialize)]
struct Lock {
    locked: bool,
}

async fn admin_lock(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Json(body): Json<Lock>,
) -> Result<Response, ApiError> {
    let admin = require_admin_mutating(&state, &headers).await?;
    let found = accounts::admin_set_locked(&state.pool, id, body.locked).await?;
    let action = if body.locked {
        "profile_locked"
    } else {
        "profile_unlocked"
    };
    admin_action(&state, &headers, &admin.username, action, id, found).await
}
