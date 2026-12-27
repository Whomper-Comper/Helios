//! REST API endpoints with short-TTL in-memory caching, hardened admin auth/CSRF,
//! secure image asset serving, and match/insight/compare telemetry.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::sync::RwLock;

use crate::account_api;
use crate::accounts::{self, AccountService};
use crate::admin::{self, AdminAuth};
use crate::assets::{self, AssetSlot};
use crate::config::{self, SiteConfig};
use crate::db::{self, MatchesFilter, PlayersFilter};
use crate::elo;
use crate::elo_v2;
use crate::worker_api::{self, WorkerAuth};

const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(10);
const INSIGHTS_CACHE_TTL: Duration = Duration::from_secs(30);

/// Short-TTL in-memory cache keeping the ARM64 VM snappy under traffic spikes.
/// Hard cap on cached responses; search queries create one entry each.
const MAX_CACHE_ENTRIES: usize = 512;

#[derive(Debug)]
pub struct ResponseCache {
    ttl: Duration,
    entries: RwLock<HashMap<String, (Instant, serde_json::Value)>>,
}

impl ResponseCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: RwLock::new(HashMap::new()),
        }
    }

    pub async fn get(&self, key: &str) -> Option<serde_json::Value> {
        self.get_with_ttl(key, self.ttl).await
    }

    pub async fn get_with_ttl(&self, key: &str, ttl: Duration) -> Option<serde_json::Value> {
        let guard = self.entries.read().await;
        let (inserted_at, val) = guard.get(key)?;
        if inserted_at.elapsed() < ttl {
            Some(val.clone())
        } else {
            None
        }
    }

    pub async fn insert(&self, key: String, val: serde_json::Value) {
        let mut guard = self.entries.write().await;
        if guard.len() >= MAX_CACHE_ENTRIES && !guard.contains_key(&key) {
            let ttl = self.ttl;
            guard.retain(|_, (ts, _)| ts.elapsed() < ttl);
            if guard.len() >= MAX_CACHE_ENTRIES {
                let mut by_age: Vec<(Instant, String)> =
                    guard.iter().map(|(k, (ts, _))| (*ts, k.clone())).collect();
                by_age.sort_by_key(|(ts, _)| *ts);
                let excess = guard.len() + 1 - MAX_CACHE_ENTRIES / 2;
                for (_, k) in by_age.into_iter().take(excess) {
                    guard.remove(&k);
                }
            }
        }
        guard.insert(key, (Instant::now(), val));
    }

    pub async fn invalidate_all(&self) {
        self.entries.write().await.clear();
    }

    pub async fn invalidate_key(&self, key: &str) {
        self.entries.write().await.remove(key);
    }

    pub async fn len(&self) -> usize {
        self.entries.read().await.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.entries.read().await.is_empty()
    }
}

impl Default for ResponseCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_TTL)
    }
}

#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub cache: Arc<ResponseCache>,
    pub admin: Arc<AdminAuth>,
    pub worker_auth: Arc<WorkerAuth>,
    pub accounts: Arc<AccountService>,
}

impl AppState {
    pub fn new(
        pool: SqlitePool,
        cache: Arc<ResponseCache>,
        admin: Arc<AdminAuth>,
        worker_auth: Arc<WorkerAuth>,
        accounts: Arc<AccountService>,
    ) -> Self {
        Self {
            pool,
            cache,
            admin,
            worker_auth,
            accounts,
        }
    }
}

pub fn router(state: AppState) -> Router {
    let asset_upload_route = Router::new()
        .route(
            "/api/admin/assets/{slot}",
            post(admin_upload_asset).delete(admin_delete_asset),
        )
        .layer(DefaultBodyLimit::max(assets::MAX_UPLOAD_BYTES));

    Router::new()
        .route("/api/health", get(health))
        .route("/api/config", get(public_config))
        .route("/api/insights", get(community_insights))
        .route("/api/compare", get(compare_players))
        .route("/api/assets/{slot}", get(serve_asset))
        .route("/api/players", get(players_list))
        .route("/api/players/{id}", get(player_detail))
        .route("/api/leaderboard/{role}", get(role_leaderboard))
        .route("/api/nations", get(nations_list))
        .route("/api/nations/{id}", get(nation_detail))
        .route("/api/clans", get(clans_list))
        .route("/api/clans/{id}", get(clan_detail))
        .route("/api/ai-maps", get(ai_maps_list))
        .route("/api/ai-maps/{id}", get(ai_map_detail))
        .route("/api/matches", get(matches_list))
        .route("/api/matches/{id}", get(match_detail))
        .route("/api/replay/status", get(replay_status))
        .route("/api/admin/session", get(admin_session))
        .route("/api/admin/login", post(admin_login))
        .route("/api/admin/logout", post(admin_logout))
        .route(
            "/api/admin/config",
            get(admin_get_config).put(admin_put_config),
        )
        .route("/api/admin/config/reset", post(admin_reset_config))
        .route("/api/admin/cache/clear", post(admin_clear_cache))
        .route(
            "/api/admin/sessions/revoke-all",
            post(admin_revoke_other_sessions),
        )
        .route("/api/admin/audit", get(admin_audit_list))
        .merge(asset_upload_route)
        .merge(worker_api::router())
        .merge(account_api::router())
        .with_state(state)
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    service: &'static str,
    phase: &'static str,
    elo_version: &'static str,
    db_ok: bool,
    ingest_mode: String,
    last_sync_at: Option<String>,
    backfill_cursor: Option<String>,
    tracked_players: i64,
    tracked_nations: i64,
    tracked_ai_nations: i64,
    tracked_matches: i64,
    min_clan_players: i64,
    telemetry_coverage_pct: f64,
    desync_rate_pct: f64,
    engine_commits: Vec<db::EngineCommitStatus>,
    lobby_difficulty_daily: Vec<db::DailyLobbyOffsetRow>,
}

async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    let stats = db::health_stats(&state.pool).await;
    Json(HealthResponse {
        status: if stats.db_ok { "ok" } else { "degraded" },
        service: "hvn-elo",
        phase: "2-live",
        elo_version: elo_v2::active_elo_version(),
        db_ok: stats.db_ok,
        ingest_mode: stats.ingest_mode,
        last_sync_at: stats.last_sync_at,
        backfill_cursor: stats.backfill_cursor,
        tracked_players: stats.tracked_players,
        tracked_nations: stats.tracked_nations,
        tracked_ai_nations: stats.tracked_ai_nations,
        tracked_matches: stats.tracked_matches,
        min_clan_players: elo_v2::active_config().min_clan_players,
        telemetry_coverage_pct: stats.telemetry_coverage_pct,
        desync_rate_pct: stats.desync_rate_pct,
        engine_commits: stats.engine_commits,
        lobby_difficulty_daily: stats.lobby_difficulty_daily,
    })
}

async fn role_leaderboard(
    State(state): State<AppState>,
    Path(role): Path<String>,
    Query(q): Query<PlayersQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let normalized = role.trim().to_ascii_lowercase();
    if normalized == "overall" {
        return players_list(State(state), Query(q)).await;
    }
    if !matches!(normalized.as_str(), "slayer" | "feeder" | "rail-eco") {
        return Err(ApiError::NotFound(format!(
            "unknown leaderboard role '{role}' (expected overall, slayer, feeder, or rail-eco)"
        )));
    }

    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let offset = q.offset.unwrap_or(0).max(0);
    let cache_key = format!(
        "leaderboard:{}:{}:{}:{}",
        normalized,
        q.q.as_deref().unwrap_or(""),
        limit,
        offset
    );

    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let page =
        db::list_role_leaderboard(&state.pool, &normalized, q.q.as_deref(), limit, offset).await?;
    let val = serde_json::to_value(page)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

fn parse_ids_param(raw: Option<&str>) -> Option<Vec<String>> {
    let val = raw?;
    let list: Vec<String> = val
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(50)
        .map(str::to_owned)
        .collect();
    Some(list)
}

#[derive(Debug, Deserialize)]
struct PlayersQuery {
    region: Option<String>,
    q: Option<String>,
    ids: Option<String>,
    sort: Option<String>,
    dir: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn players_list(
    State(state): State<AppState>,
    Query(q): Query<PlayersQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let offset = q.offset.unwrap_or(0).max(0);
    let cache_key = format!(
        "players:{}:{}:{}:{}:{}:{}:{}",
        q.region.as_deref().unwrap_or(""),
        q.q.as_deref().unwrap_or(""),
        q.ids.as_deref().unwrap_or(""),
        q.sort.as_deref().unwrap_or(""),
        q.dir.as_deref().unwrap_or(""),
        limit,
        offset
    );

    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let filter = PlayersFilter {
        region: q.region,
        q: q.q,
        ids: parse_ids_param(q.ids.as_deref()),
        sort: q.sort,
        dir: q.dir,
        limit,
        offset,
    };
    let page = db::list_players(&state.pool, &filter).await?;
    let val = serde_json::to_value(page)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

async fn player_detail(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cache_key = format!("player:{id}");
    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let detail = db::get_player_detail(&state.pool, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("player '{id}' not found")))?;
    // With accounts off, players cannot change what they share, so nothing is shown.
    let account = match state.accounts.audience() {
        Some(_) => accounts::public_profile(&state.pool, &detail.player.external_id).await?,
        None => None,
    };
    let mut val = serde_json::to_value(detail)?;
    if let Some(account) = account {
        val["account"] = account;
    }
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

#[derive(Debug, Deserialize)]
struct NationsQuery {
    q: Option<String>,
    sort: Option<String>,
    dir: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn nations_list(
    State(state): State<AppState>,
    Query(q): Query<NationsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let offset = q.offset.unwrap_or(0).max(0);
    let cache_key = format!(
        "nations:{}:{}:{}:{}:{}",
        q.q.as_deref().unwrap_or(""),
        q.sort.as_deref().unwrap_or(""),
        q.dir.as_deref().unwrap_or(""),
        limit,
        offset
    );

    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let page = db::list_ai_nations(
        &state.pool,
        q.q.as_deref(),
        q.sort.as_deref(),
        q.dir.as_deref(),
        limit,
        offset,
    )
    .await?;
    let val = serde_json::to_value(page)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

async fn nation_detail(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cache_key = format!("nation:{id}");
    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let detail = db::get_ai_nation_detail(&state.pool, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("nation '{id}' not found")))?;
    let val = serde_json::to_value(detail)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

#[derive(Debug, Deserialize)]
struct ClansQuery {
    q: Option<String>,
    ids: Option<String>,
    sort: Option<String>,
    dir: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn clans_list(
    State(state): State<AppState>,
    Query(q): Query<ClansQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let offset = q.offset.unwrap_or(0).max(0);
    let search =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    let cache_key = format!(
        "clans:{}:{}:{}:{}:{}:{}",
        search.as_deref().unwrap_or("").to_ascii_lowercase(),
        q.ids.as_deref().unwrap_or("").to_ascii_lowercase(),
        q.sort.as_deref().unwrap_or(""),
        q.dir.as_deref().unwrap_or(""),
        limit,
        offset
    );
    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let filter = db::ClansFilter {
        q: search,
        ids: parse_ids_param(q.ids.as_deref()),
        sort: q.sort,
        dir: q.dir,
        limit,
        offset,
    };
    let page = db::list_clans(&state.pool, &filter).await?;
    let val = serde_json::to_value(page)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

async fn clan_detail(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cache_key = format!("clan:{id}");
    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let detail = db::get_clan_detail(&state.pool, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("clan '{id}' not found")))?;
    let val = serde_json::to_value(detail)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

async fn ai_maps_list(
    State(state): State<AppState>,
    Query(q): Query<ClansQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let offset = q.offset.unwrap_or(0).max(0);
    let search =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    let cache_key = format!(
        "ai-maps:{}:{}:{}:{}:{}",
        search.as_deref().unwrap_or("").to_ascii_lowercase(),
        q.sort.as_deref().unwrap_or(""),
        q.dir.as_deref().unwrap_or(""),
        limit,
        offset
    );
    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let filter = db::AiMapsFilter {
        q: search,
        sort: q.sort,
        dir: q.dir,
        limit,
        offset,
    };
    let page = db::list_ai_maps(&state.pool, &filter).await?;
    let val = serde_json::to_value(page)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

async fn ai_map_detail(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cache_key = format!("ai-map:{}", id.to_ascii_lowercase());
    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let detail = db::get_ai_map_detail(&state.pool, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("AI map group '{id}' not found")))?;
    let val = serde_json::to_value(detail)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

pub const REPLAY_STATUS_CACHE_KEY: &str = "replay_status_v1";

async fn replay_status(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let cache_key = REPLAY_STATUS_CACHE_KEY;
    if let Some(hit) = state
        .cache
        .get_with_ttl(cache_key, Duration::from_secs(5))
        .await
    {
        return Ok(Json(hit));
    }
    let data = db::get_replay_engine_status(&state.pool).await?;
    let val = serde_json::to_value(data)?;
    state.cache.insert(cache_key.to_string(), val.clone()).await;
    Ok(Json(val))
}

async fn community_insights(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cache_key = "insights_v1";
    if let Some(hit) = state
        .cache
        .get_with_ttl(cache_key, INSIGHTS_CACHE_TTL)
        .await
    {
        return Ok(Json(hit));
    }
    let data = db::get_insights(&state.pool).await?;
    let val = serde_json::to_value(data)?;
    state.cache.insert(cache_key.to_string(), val.clone()).await;
    Ok(Json(val))
}

#[derive(Debug, Deserialize)]
struct CompareQuery {
    a: String,
    b: String,
}

async fn compare_players(
    State(state): State<AppState>,
    Query(q): Query<CompareQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let a = q.a.trim();
    let b = q.b.trim();
    if a.is_empty() || b.is_empty() {
        return Err(ApiError::BadRequest(
            "Both query parameters 'a' and 'b' are required.".to_string(),
        ));
    }
    let cache_key = format!("compare:{a}:{b}");
    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }
    let data = db::compare_players(&state.pool, a, b)
        .await?
        .ok_or_else(|| ApiError::NotFound("One or both players could not be found.".to_string()))?;
    let val = serde_json::to_value(data)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

async fn serve_asset(
    State(state): State<AppState>,
    Path(slot_raw): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let slot = AssetSlot::parse(&slot_raw)
        .ok_or_else(|| ApiError::NotFound(format!("unknown asset slot '{slot_raw}'")))?;
    let stored = assets::get_asset(&state.pool, slot)
        .await?
        .ok_or_else(|| ApiError::NotFound("asset not uploaded".to_string()))?;

    let etag_val = format!("\"{}\"", stored.sha256);
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == etag_val)
    {
        let mut res = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(hv) = HeaderValue::from_str(&etag_val) {
            res.headers_mut().insert(header::ETAG, hv);
        }
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=300"),
        );
        return Ok(res);
    }

    let mut res = (StatusCode::OK, stored.data).into_response();
    let h = res.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(&stored.content_type) {
        h.insert(header::CONTENT_TYPE, ct);
    }
    if let Ok(etag) = HeaderValue::from_str(&etag_val) {
        h.insert(header::ETAG, etag);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    h.insert(
        header::HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    if let Ok(lm) = HeaderValue::from_str(&stored.updated_at) {
        h.insert(header::HeaderName::from_static("x-asset-updated-at"), lm);
    }
    Ok(res)
}

#[derive(Debug, Deserialize)]
struct MatchesQuery {
    q: Option<String>,
    difficulty: Option<String>,
    winner: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn public_config(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let cache_key = "site_config_v1";
    if let Some(hit) = state.cache.get(cache_key).await {
        return Ok(Json(hit));
    }
    let resp = config::load_site_config(&state.pool).await?;
    let val = serde_json::to_value(resp)?;
    state.cache.insert(cache_key.to_string(), val.clone()).await;
    Ok(Json(val))
}

pub(crate) fn no_store_json(status: StatusCode, body: serde_json::Value) -> Response {
    let mut res = (status, Json(body)).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn admin_session(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let configured = state.admin.is_configured();
    let session = state.admin.get_session_from_headers(&headers).await;
    let body = match session {
        Some(info) => serde_json::json!({
            "configured": configured,
            "authenticated": true,
            "username": info.username,
            "csrfToken": info.csrf_token,
            "expiresAt": info.expires_at_iso
        }),
        None => serde_json::json!({
            "configured": configured,
            "authenticated": false,
            "username": null,
            "csrfToken": null,
            "expiresAt": null
        }),
    };
    no_store_json(StatusCode::OK, body)
}

#[derive(Debug, Deserialize)]
struct AdminLoginRequest {
    username: String,
    password: String,
}

async fn admin_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<AdminLoginRequest>,
) -> Result<Response, ApiError> {
    if !admin::check_mutating_origin(&headers) {
        return Err(ApiError::Forbidden(
            "cross-origin request blocked".to_string(),
        ));
    }
    if !state.admin.is_configured() {
        return Err(ApiError::ServiceUnavailable(
            "Admin credentials are not configured. Set ADMIN_USERNAME and ADMIN_PASSWORD in .env and restart the server.".to_string(),
        ));
    }

    let ip_key = admin::client_key(&headers);
    let hint = admin::audit_client_hint(&headers);
    if let Err(retry_after) = state.admin.check_rate_limit(&ip_key).await {
        return Err(ApiError::TooManyRequests(retry_after));
    }

    let Some(username) = state
        .admin
        .verify_credentials(&payload.username, &payload.password)
    else {
        state.admin.record_failed_login(&ip_key).await;
        tracing::warn!(client = %hint, "failed admin login attempt");
        admin::record_audit(
            &state.pool,
            "anonymous",
            "login_failed",
            "Invalid credentials",
            &hint,
        )
        .await;
        // Constant-floor delay to blunt rapid online password guessing.
        tokio::time::sleep(Duration::from_millis(300)).await;
        return Err(ApiError::Unauthorized(
            "Invalid username or password.".to_string(),
        ));
    };

    state.admin.clear_failed_logins(&ip_key).await;
    let (token, info) = state
        .admin
        .create_session(username)
        .await
        .map_err(ApiError::Internal)?;

    admin::record_audit(
        &state.pool,
        &info.username,
        "login_success",
        "Admin session created",
        &hint,
    )
    .await;

    let mut res = no_store_json(
        StatusCode::OK,
        serde_json::json!({
            "authenticated": true,
            "username": info.username,
            "csrfToken": info.csrf_token,
            "expiresAt": info.expires_at_iso
        }),
    );
    if let Some(cookie) = state.admin.build_session_cookie(&token, &headers) {
        res.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(res)
}

async fn admin_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !admin::check_mutating_origin(&headers) {
        return Err(ApiError::Forbidden(
            "cross-origin request blocked".to_string(),
        ));
    }
    let actor = state
        .admin
        .get_session_from_headers(&headers)
        .await
        .map(|s| s.username)
        .unwrap_or_else(|| "unknown".to_string());
    state.admin.revoke_from_headers(&headers).await;
    let hint = admin::audit_client_hint(&headers);
    admin::record_audit(&state.pool, &actor, "logout", "Signed out", &hint).await;

    let mut res = no_store_json(
        StatusCode::OK,
        serde_json::json!({ "authenticated": false }),
    );
    for cookie in state.admin.clear_session_cookies(&headers) {
        res.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(res)
}

pub(crate) async fn require_admin(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<admin::SessionInfo, ApiError> {
    state
        .admin
        .get_session_from_headers(headers)
        .await
        .ok_or_else(|| ApiError::Unauthorized("Admin sign-in required.".to_string()))
}

pub(crate) async fn require_admin_mutating(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<admin::SessionInfo, ApiError> {
    // Reject cross-site browser requests before authentication lookup.
    if !admin::check_mutating_origin(headers) {
        return Err(ApiError::Forbidden(
            "cross-origin request blocked".to_string(),
        ));
    }
    let session = require_admin(state, headers).await?;
    if !state.admin.verify_csrf(headers, &session) {
        return Err(ApiError::Forbidden(
            "missing or invalid CSRF token".to_string(),
        ));
    }
    Ok(session)
}

async fn admin_get_config(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_admin(&state, &headers).await?;
    let active = config::load_site_config(&state.pool).await?;
    let health = db::health_stats(&state.pool).await;
    let elo_cfg = elo::active_config();
    let cache_entries = state.cache.len().await;
    let active_sessions = state.admin.active_session_count().await;
    let recent_audit = admin::list_audit_log(&state.pool, 30)
        .await
        .unwrap_or_default();
    let retry_queue_size = db::get_sync_state(&state.pool, "retry_game_ids")
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .map(|v| v.len())
        .unwrap_or(0);

    let body = serde_json::json!({
        "config": active.config,
        "defaultConfig": SiteConfig::default(),
        "updatedAt": active.updated_at,
        "assets": active.assets,
        "fonts": config::ALLOWED_HEADING_BODY_FONTS,
        "monoFonts": config::ALLOWED_MONO_FONTS,
        "buttonShapes": config::ALLOWED_BUTTON_SHAPES,
        "buttonVariants": config::ALLOWED_BUTTON_VARIANTS,
        "session": {
            "username": session.username,
            "csrfToken": session.csrf_token,
            "expiresAt": session.expires_at_iso
        },
        "recentAudit": recent_audit,
        "diagnostics": {
            "dbOk": health.db_ok,
            "ingestMode": health.ingest_mode,
            "lastSyncAt": health.last_sync_at,
            "backfillCursor": health.backfill_cursor,
            "trackedPlayers": health.tracked_players,
            "trackedNations": health.tracked_nations,
            "trackedMatches": health.tracked_matches,
            "cacheEntries": cache_entries,
            "activeSessions": active_sessions,
            "retryQueueSize": retry_queue_size,
            "eloVersion": elo_cfg.elo_version,
            "minTeamSize": elo_cfg.min_team_size,
            "minDurationSecs": elo_cfg.min_duration_secs,
            "skipModdedRules": elo_cfg.skip_modded_rules,
            "minClanPlayers": elo_cfg.min_clan_players,
            "clanActiveDays": elo_cfg.clan_active_days,
            "kPlacement": elo_cfg.k_placement,
            "kNormal": elo_cfg.k_normal,
            "placementGames": elo_cfg.placement_games,
            "weights": {
                "combat": elo_cfg.weight_combat,
                "conquests": elo_cfg.weight_conquests,
                "territory": elo_cfg.weight_territory,
                "economy": elo_cfg.weight_economy,
                "assets": elo_cfg.weight_assets
            }
        }
    });
    Ok(no_store_json(StatusCode::OK, body))
}

async fn admin_put_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut cfg): Json<SiteConfig>,
) -> Result<Response, ApiError> {
    let session = require_admin_mutating(&state, &headers).await?;
    cfg.validate_and_normalize().map_err(ApiError::BadRequest)?;
    let saved = config::save_site_config(&state.pool, &cfg).await?;
    state.cache.invalidate_all().await;
    let hint = admin::audit_client_hint(&headers);
    admin::record_audit(
        &state.pool,
        &session.username,
        "config_saved",
        &format!(
            "preset={}, btn={}/{}, glow={}",
            cfg.preset_name, cfg.layout.button_style, cfg.layout.button_variant, cfg.glow.enabled
        ),
        &hint,
    )
    .await;
    Ok(no_store_json(StatusCode::OK, serde_json::to_value(saved)?))
}

async fn admin_reset_config(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_admin_mutating(&state, &headers).await?;
    let reset = config::reset_site_config(&state.pool).await?;
    state.cache.invalidate_all().await;
    let hint = admin::audit_client_hint(&headers);
    admin::record_audit(
        &state.pool,
        &session.username,
        "config_reset",
        "Restored default theme",
        &hint,
    )
    .await;
    Ok(no_store_json(StatusCode::OK, serde_json::to_value(reset)?))
}

async fn admin_clear_cache(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_admin_mutating(&state, &headers).await?;
    let cleared = state.cache.len().await;
    state.cache.invalidate_all().await;
    let hint = admin::audit_client_hint(&headers);
    admin::record_audit(
        &state.pool,
        &session.username,
        "cache_cleared",
        &format!("Cleared {cleared} entries"),
        &hint,
    )
    .await;
    Ok(no_store_json(
        StatusCode::OK,
        serde_json::json!({ "clearedEntries": cleared }),
    ))
}

async fn admin_upload_asset(
    State(state): State<AppState>,
    Path(slot_raw): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let session = require_admin_mutating(&state, &headers).await?;
    let slot = AssetSlot::parse(&slot_raw).ok_or_else(|| {
        ApiError::BadRequest(
            "Invalid asset slot. Use 'header-logo', 'hero-emblem', or 'favicon'.".to_string(),
        )
    })?;

    let sanitized = assets::validate_and_reencode(slot, &body).map_err(ApiError::BadRequest)?;
    let meta = assets::upsert_asset(&state.pool, &sanitized).await?;
    state.cache.invalidate_all().await;

    let hint = admin::audit_client_hint(&headers);
    admin::record_audit(
        &state.pool,
        &session.username,
        "asset_uploaded",
        &format!(
            "slot={}, {}x{}, {} bytes",
            slot.as_str(),
            meta.width,
            meta.height,
            meta.byte_size
        ),
        &hint,
    )
    .await;

    let all_assets = assets::list_asset_metadata(&state.pool).await?;
    Ok(no_store_json(
        StatusCode::OK,
        serde_json::json!({ "asset": meta, "assets": all_assets }),
    ))
}

async fn admin_delete_asset(
    State(state): State<AppState>,
    Path(slot_raw): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_admin_mutating(&state, &headers).await?;
    let slot = AssetSlot::parse(&slot_raw).ok_or_else(|| {
        ApiError::BadRequest(
            "Invalid asset slot. Use 'header-logo', 'hero-emblem', or 'favicon'.".to_string(),
        )
    })?;
    let deleted = assets::delete_asset(&state.pool, slot).await?;
    state.cache.invalidate_all().await;

    let hint = admin::audit_client_hint(&headers);
    admin::record_audit(
        &state.pool,
        &session.username,
        "asset_deleted",
        &format!("slot={}, deleted={deleted}", slot.as_str()),
        &hint,
    )
    .await;

    let all_assets = assets::list_asset_metadata(&state.pool).await?;
    Ok(no_store_json(
        StatusCode::OK,
        serde_json::json!({ "deleted": deleted, "assets": all_assets }),
    ))
}

async fn admin_revoke_other_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_admin_mutating(&state, &headers).await?;
    let revoked = state.admin.revoke_other_sessions(&headers).await;
    let remaining = state.admin.active_session_count().await;
    let hint = admin::audit_client_hint(&headers);
    admin::record_audit(
        &state.pool,
        &session.username,
        "sessions_revoked",
        &format!("Revoked {revoked} other session(s)"),
        &hint,
    )
    .await;
    Ok(no_store_json(
        StatusCode::OK,
        serde_json::json!({ "revoked": revoked, "activeSessions": remaining }),
    ))
}

async fn admin_audit_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let _session = require_admin(&state, &headers).await?;
    let entries = admin::list_audit_log(&state.pool, 50).await?;
    Ok(no_store_json(
        StatusCode::OK,
        serde_json::json!({ "items": entries }),
    ))
}

async fn matches_list(
    State(state): State<AppState>,
    Query(q): Query<MatchesQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    let cache_key = format!(
        "matches:{}:{}:{}:{}:{}",
        q.q.as_deref().unwrap_or("").to_ascii_lowercase(),
        q.difficulty.as_deref().unwrap_or("").to_ascii_lowercase(),
        q.winner.as_deref().unwrap_or("").to_ascii_lowercase(),
        limit,
        offset
    );

    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let filter = MatchesFilter {
        q: q.q,
        difficulty: q.difficulty,
        winner: q.winner,
        limit,
        offset,
    };
    let page = db::list_matches_filtered(&state.pool, &filter).await?;
    let val = serde_json::to_value(page)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

async fn match_detail(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cache_key = format!("match:{id}");
    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let detail = db::get_match_detail(&state.pool, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("match '{id}' not found")))?;
    let val = serde_json::to_value(detail)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

#[derive(Debug)]
pub(crate) enum ApiError {
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    TooManyRequests(u64),
    ServiceUnavailable(String),
    Internal(String),
}

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        tracing::error!(error = %err, "database error in API handler");
        Self::Internal("database query failed".to_string())
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(err: serde_json::Error) -> Self {
        tracing::error!(error = %err, "serialization error in API handler");
        Self::Internal("response serialization failed".to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::TooManyRequests(retry_after) => {
                let mut res = no_store_json(
                    StatusCode::TOO_MANY_REQUESTS,
                    serde_json::json!({
                        "error": format!("Too many attempts. Try again in {retry_after}s.")
                    }),
                );
                if let Ok(val) = HeaderValue::from_str(&retry_after.to_string()) {
                    res.headers_mut().insert(header::RETRY_AFTER, val);
                }
                res
            }
            Self::BadRequest(m) => {
                no_store_json(StatusCode::BAD_REQUEST, serde_json::json!({ "error": m }))
            }
            Self::Unauthorized(m) => {
                no_store_json(StatusCode::UNAUTHORIZED, serde_json::json!({ "error": m }))
            }
            Self::Forbidden(m) => {
                no_store_json(StatusCode::FORBIDDEN, serde_json::json!({ "error": m }))
            }
            Self::ServiceUnavailable(m) => no_store_json(
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({ "error": m }),
            ),
            Self::NotFound(m) => (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": m })),
            )
                .into_response(),
            Self::Internal(m) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": m })),
            )
                .into_response(),
        }
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[tokio::test]
    async fn cache_stays_bounded_with_many_fresh_entries() {
        let cache = ResponseCache::new(Duration::from_secs(3600));
        for i in 0..(MAX_CACHE_ENTRIES * 3) {
            cache.insert(format!("k{i}"), serde_json::json!(i)).await;
        }
        let len = cache.entries.read().await.len();
        assert!(len <= MAX_CACHE_ENTRIES, "cache grew to {len}");
        let last = format!("k{}", MAX_CACHE_ENTRIES * 3 - 1);
        assert!(cache.get(&last).await.is_some());
    }
}
