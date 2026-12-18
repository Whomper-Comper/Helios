//! Read-only REST API endpoints with short-TTL in-memory response caching.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::sync::RwLock;

use crate::db::{self, PlayersFilter};
use crate::elo;

const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(10);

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
        let guard = self.entries.read().await;
        let (inserted_at, val) = guard.get(key)?;
        if inserted_at.elapsed() < self.ttl {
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
                // Still full of fresh entries (e.g. many distinct search
                // queries): drop the oldest ones so memory stays bounded.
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
}

impl AppState {
    pub fn new(pool: SqlitePool, cache: Arc<ResponseCache>) -> Self {
        Self { pool, cache }
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/players", get(players_list))
        .route("/api/players/{id}", get(player_detail))
        .route("/api/nations", get(nations_list))
        .route("/api/nations/{id}", get(nation_detail))
        .route("/api/clans", get(clans_list))
        .route("/api/clans/{id}", get(clan_detail))
        .route("/api/ai-maps", get(ai_maps_list))
        .route("/api/ai-maps/{id}", get(ai_map_detail))
        .route("/api/matches", get(matches_list))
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
    tracked_matches: i64,
}

async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    let stats = db::health_stats(&state.pool).await;
    Json(HealthResponse {
        status: if stats.db_ok { "ok" } else { "degraded" },
        service: "hvn-elo",
        phase: "2-live",
        elo_version: elo::active_elo_version(),
        db_ok: stats.db_ok,
        ingest_mode: stats.ingest_mode,
        last_sync_at: stats.last_sync_at,
        backfill_cursor: stats.backfill_cursor,
        tracked_players: stats.tracked_players,
        tracked_nations: stats.tracked_nations,
        tracked_matches: stats.tracked_matches,
    })
}

#[derive(Debug, Deserialize)]
struct PlayersQuery {
    region: Option<String>,
    q: Option<String>,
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
        "players:{}:{}:{}:{}:{}:{}",
        q.region.as_deref().unwrap_or(""),
        q.q.as_deref().unwrap_or(""),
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
    let val = serde_json::to_value(detail)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

#[derive(Debug, Deserialize)]
struct NationsQuery {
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
        "nations:{}:{}:{}:{}",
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
        "clans:{}:{}:{}:{}:{}",
        search.as_deref().unwrap_or("").to_ascii_lowercase(),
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

#[derive(Debug, Deserialize)]
struct MatchesQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn matches_list(
    State(state): State<AppState>,
    Query(q): Query<MatchesQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    let cache_key = format!("matches:{limit}:{offset}");

    if let Some(hit) = state.cache.get(&cache_key).await {
        return Ok(Json(hit));
    }

    let page = db::list_matches(&state.pool, limit, offset).await?;
    let val = serde_json::to_value(page)?;
    state.cache.insert(cache_key, val.clone()).await;
    Ok(Json(val))
}

#[derive(Debug)]
enum ApiError {
    NotFound(String),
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
        let (status, msg) = match self {
            Self::NotFound(m) => (StatusCode::NOT_FOUND, m),
            Self::Internal(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
        };
        (status, Json(serde_json::json!({ "error": msg }))).into_response()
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
