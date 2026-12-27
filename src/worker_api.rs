//! Bearer-authenticated coordinator API (`/api/worker/*`) for distributed replay workers.
//!
//! Security model:
//! - Fail-closed: returns `503 Service Unavailable` unless `REPLAY_WORKER_TOKEN_SHA256` or
//!   `REPLAY_WORKER_TOKEN` is configured (with optional secondary `REPLAY_WORKER_TOKEN_2_*`
//!   for zero-downtime key rotation across helper servers).
//! - Constant-time SHA-256 Bearer comparison.
//! - Per-IP (5 fails / 5 min) and global (20 fails / 5 min) brute-force rate limiting (`429`).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, FromRequest, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;
use tower_http::decompression::RequestDecompressionLayer;
use tracing::{info, warn};

use crate::api::{AppState, REPLAY_STATUS_CACHE_KEY};
use crate::db::{
    self, WorkerClaimRequest, WorkerCommitStatusRequest, WorkerHeartbeatRequest,
    WorkerReleaseRequest, WorkerRequeueRequest, WorkerSubmitRequest,
};
use crate::elo_v2;
use crate::replay_facts::TELEMETRY_VERSION;

/// Limit after decompression: a large match is about 0.5 MiB of JSON facts.
const MAX_SUBMIT_BODY_BYTES: usize = 48 * 1024 * 1024;
const RATE_WINDOW: Duration = Duration::from_secs(300);
const MAX_FAILS_PER_IP: usize = 5;
const MAX_FAILS_GLOBAL: usize = 20;
const MAX_IP_BUCKETS: usize = 256;
/// With the poller's 150 this stays below OpenFront's 250 requests per 10 s.
pub const DEFAULT_GLOBAL_MAX_REQ_PER_10S: i64 = 90;

/// The most the workers may use, whatever is configured: the poller's share and a margin of 10 stay
/// free of OpenFront's 250 requests per 10 s.
fn worker_budget_limit(poller: Option<&str>) -> i64 {
    let poller = poller
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(150)
        .clamp(1, 150);
    (240 - poller).min(180)
}

#[derive(Debug)]
pub struct WorkerAuth {
    token_hashes: Vec<[u8; 32]>,
    pub global_max_req_per_10s: i64,
    /// Archive built by `worker/build-worker-bundle.mjs`, served to remote workers.
    pub bundle_path: PathBuf,
    fail_by_ip: RwLock<HashMap<String, VecDeque<Instant>>>,
    fail_global: RwLock<VecDeque<Instant>>,
}

impl WorkerAuth {
    /// Load primary (`REPLAY_WORKER_TOKEN_SHA256`/`REPLAY_WORKER_TOKEN`) and optional secondary
    /// (`REPLAY_WORKER_TOKEN_2_SHA256`/`REPLAY_WORKER_TOKEN_2`) credentials from env.
    /// Never logs token values.
    pub fn from_env() -> Self {
        let mut token_hashes = Vec::new();
        for (sha_key, plain_key) in [
            ("REPLAY_WORKER_TOKEN_SHA256", "REPLAY_WORKER_TOKEN"),
            ("REPLAY_WORKER_TOKEN_2_SHA256", "REPLAY_WORKER_TOKEN_2"),
        ] {
            if let Some(h) = load_token_hash(sha_key, plain_key) {
                token_hashes.push(h);
            }
        }
        let global_max_req_per_10s = std::env::var("REPLAY_GLOBAL_MAX_REQ_PER_10S")
            .ok()
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(DEFAULT_GLOBAL_MAX_REQ_PER_10S)
            .clamp(
                10,
                worker_budget_limit(std::env::var("INGEST_MAX_REQ_PER_10S").ok().as_deref()),
            );

        Self {
            token_hashes,
            global_max_req_per_10s,
            bundle_path: std::env::var("REPLAY_WORKER_BUNDLE_PATH")
                .unwrap_or_else(|_| "data/worker-bundle.tar.gz".to_string())
                .into(),
            fail_by_ip: RwLock::new(HashMap::new()),
            fail_global: RwLock::new(VecDeque::new()),
        }
    }

    #[doc(hidden)]
    pub fn for_tests(tokens: &[&str], global_max_req_per_10s: i64) -> Self {
        let token_hashes = tokens
            .iter()
            .filter(|t| !t.trim().is_empty())
            .map(|t| sha256_bytes(t.trim().as_bytes()))
            .collect();
        Self {
            token_hashes,
            global_max_req_per_10s: global_max_req_per_10s.clamp(10, 180),
            bundle_path: std::env::temp_dir()
                .join(format!("hvn-elo-test-bundle-{}.tar.gz", std::process::id())),
            fail_by_ip: RwLock::new(HashMap::new()),
            fail_global: RwLock::new(VecDeque::new()),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.token_hashes.is_empty()
    }

    async fn is_rate_limited(&self, client_key: &str) -> bool {
        let now = Instant::now();
        {
            let mut g = self.fail_global.write().await;
            prune_window(&mut g, now);
            if g.len() >= MAX_FAILS_GLOBAL {
                return true;
            }
        }
        let mut by_ip = self.fail_by_ip.write().await;
        if let Some(q) = by_ip.get_mut(client_key) {
            prune_window(q, now);
            if q.len() >= MAX_FAILS_PER_IP {
                return true;
            }
        }
        false
    }

    async fn record_failure(&self, client_key: &str) {
        let now = Instant::now();
        {
            let mut g = self.fail_global.write().await;
            prune_window(&mut g, now);
            g.push_back(now);
        }
        let mut by_ip = self.fail_by_ip.write().await;
        if by_ip.len() >= MAX_IP_BUCKETS && !by_ip.contains_key(client_key) {
            by_ip.retain(|_, q| {
                prune_window(q, now);
                !q.is_empty()
            });
            if by_ip.len() >= MAX_IP_BUCKETS {
                by_ip.clear();
            }
        }
        let q = by_ip.entry(client_key.to_string()).or_default();
        prune_window(q, now);
        q.push_back(now);
    }

    fn verify_token(&self, candidate: &str) -> bool {
        if candidate.is_empty() || self.token_hashes.is_empty() {
            return false;
        }
        let hash = sha256_bytes(candidate.as_bytes());
        let mut matched = 0u8;
        for expected in &self.token_hashes {
            matched |= constant_time_eq(&hash, expected);
        }
        matched == 1
    }
}

fn load_token_hash(sha_key: &str, plain_key: &str) -> Option<[u8; 32]> {
    if let Ok(hex_str) = std::env::var(sha_key) {
        let trimmed = hex_str.trim();
        if !trimmed.is_empty() {
            if let Ok(bytes) = hex::decode(trimmed)
                && bytes.len() == 32
            {
                let mut arr = [0u8; 32];
                arr.copy_from_slice(&bytes);
                return Some(arr);
            } else {
                warn!(key = sha_key, "ignoring malformed 64-hex worker token hash");
            }
        }
    }
    if let Ok(plain) = std::env::var(plain_key) {
        let trimmed = plain.trim();
        if !trimmed.is_empty() {
            return Some(sha256_bytes(trimmed.as_bytes()));
        }
    }
    None
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> u8 {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    u8::from(diff == 0)
}

fn prune_window(q: &mut VecDeque<Instant>, now: Instant) {
    while let Some(&front) = q.front() {
        if now.duration_since(front) >= RATE_WINDOW {
            q.pop_front();
        } else {
            break;
        }
    }
}

fn client_key_from_headers(headers: &HeaderMap) -> String {
    for name in ["cf-connecting-ip", "x-real-ip", "x-forwarded-for"] {
        if let Some(val) = headers.get(name).and_then(|v| v.to_str().ok()) {
            let first = val.split(',').next().unwrap_or("").trim();
            if !first.is_empty() {
                return first.chars().take(64).collect();
            }
        }
    }
    "local".to_string()
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let rest = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))?;
    let tok = rest.trim();
    if tok.is_empty() { None } else { Some(tok) }
}

/// Workers that record older telemetry would only add wrong stats, so they get no work.
fn reject_outdated(telemetry_version: i64) -> Option<Response> {
    (telemetry_version < TELEMETRY_VERSION).then(|| {
        err_response(
            StatusCode::UPGRADE_REQUIRED,
            "This worker records outdated telemetry. Update your worker and start it again.",
        )
    })
}

fn err_response(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

async fn authorize_worker(auth: &Arc<WorkerAuth>, headers: &HeaderMap) -> Result<(), Response> {
    if !auth.is_configured() {
        return Err(err_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Replay worker coordinator is disabled (REPLAY_WORKER_TOKEN_SHA256 not configured).",
        ));
    }
    let client_key = client_key_from_headers(headers);
    if auth.is_rate_limited(&client_key).await {
        return Err(err_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many invalid worker auth attempts; try again later.",
        ));
    }
    let Some(token) = extract_bearer(headers) else {
        auth.record_failure(&client_key).await;
        return Err(err_response(
            StatusCode::UNAUTHORIZED,
            "Missing Authorization: Bearer token.",
        ));
    };
    if !auth.verify_token(token) {
        auth.record_failure(&client_key).await;
        return Err(err_response(
            StatusCode::UNAUTHORIZED,
            "Invalid worker Bearer token.",
        ));
    }
    Ok(())
}

pub fn router() -> Router<AppState> {
    let submit_route = Router::new()
        .route("/api/worker/submit", post(worker_submit))
        .route("/api/worker/bundle", get(worker_bundle))
        .layer(DefaultBodyLimit::max(MAX_SUBMIT_BODY_BYTES))
        .layer(RequestDecompressionLayer::new());

    Router::new()
        .route("/api/worker/claim", post(worker_claim))
        .route("/api/worker/heartbeat", post(worker_heartbeat))
        .route("/api/worker/release", post(worker_release))
        .route("/api/worker/commit-status", post(worker_commit_status))
        .route("/api/worker/requeue", post(worker_requeue))
        .merge(submit_route)
}

async fn worker_claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<WorkerClaimRequest>,
) -> Response {
    if let Err(res) = authorize_worker(&state.worker_auth, &headers).await {
        return res;
    }
    if req.worker_id.trim().is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "workerId is required.");
    }
    if let Some(res) = reject_outdated(req.telemetry_version) {
        return res;
    }
    match db::claim_replay_batch(&state.pool, &req, state.worker_auth.global_max_req_per_10s).await
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            warn!(error = %err, "worker_claim failed");
            err_response(StatusCode::INTERNAL_SERVER_ERROR, "Failed to claim batch.")
        }
    }
}

async fn worker_heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<WorkerHeartbeatRequest>,
) -> Response {
    if let Err(res) = authorize_worker(&state.worker_auth, &headers).await {
        return res;
    }
    if req.worker_id.trim().is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "workerId is required.");
    }
    match db::heartbeat_replay_worker(&state.pool, &req, state.worker_auth.global_max_req_per_10s)
        .await
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            warn!(error = %err, "worker_heartbeat failed");
            err_response(StatusCode::INTERNAL_SERVER_ERROR, "Heartbeat failed.")
        }
    }
}

async fn worker_submit(State(state): State<AppState>, request: Request) -> Response {
    // Check the token before reading (and decompressing) the body.
    if let Err(res) = authorize_worker(&state.worker_auth, request.headers()).await {
        return res;
    }
    let Json(req) = match Json::<WorkerSubmitRequest>::from_request(request, &state).await {
        Ok(body) => body,
        Err(rejection) => return err_response(rejection.status(), &rejection.body_text()),
    };
    if req.worker_id.trim().is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "workerId is required.");
    }
    if let Some(res) = reject_outdated(req.telemetry_version) {
        return res;
    }
    if req.results.len() > 250 {
        return err_response(
            StatusCode::BAD_REQUEST,
            "Batch too large (max 250 matches per submit).",
        );
    }
    match db::submit_replay_results(&state.pool, req).await {
        Ok(resp) => {
            // The results are stored: trouble with the ratings must not make the worker resend them.
            match db::rate_verified_matches(&state.pool, elo_v2::active_config()).await {
                Ok(0) => state.cache.invalidate_key(REPLAY_STATUS_CACHE_KEY).await,
                Ok(rated) => {
                    info!(rated, "rated newly verified matches");
                    state.cache.invalidate_all().await;
                }
                Err(err) => {
                    warn!(error = %err, "rating verified matches failed");
                    state.cache.invalidate_key(REPLAY_STATUS_CACHE_KEY).await;
                }
            }
            (StatusCode::OK, Json(resp)).into_response()
        }
        Err(err) => {
            warn!(error = %err, "worker_submit failed");
            err_response(StatusCode::INTERNAL_SERVER_ERROR, "Submit failed.")
        }
    }
}

/// The worker archive for remote machines: worker code and prebuilt engines, no secrets.
async fn worker_bundle(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(res) = authorize_worker(&state.worker_auth, &headers).await {
        return res;
    }
    let path = state.worker_auth.bundle_path.clone();
    let read = tokio::task::spawn_blocking(move || {
        std::fs::read(path).map(|bytes| (hex::encode(sha256_bytes(&bytes)), bytes))
    })
    .await;
    let (sha, bytes) = match read {
        Ok(Ok(found)) => found,
        _ => return err_response(StatusCode::NOT_FOUND, "The worker bundle is not built yet."),
    };
    let known = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_matches('"') == sha);
    let meta = [
        (header::ETAG, format!("\"{sha}\"")),
        (header::CACHE_CONTROL, "private, no-store".to_string()),
        (header::CONTENT_TYPE, "application/gzip".to_string()),
    ];
    if known {
        return (StatusCode::NOT_MODIFIED, meta).into_response();
    }
    (meta, [("x-bundle-sha256", sha)], bytes).into_response()
}

async fn worker_release(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<WorkerReleaseRequest>,
) -> Response {
    if let Err(res) = authorize_worker(&state.worker_auth, &headers).await {
        return res;
    }
    if req.worker_id.trim().is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "workerId is required.");
    }
    match db::release_replay_leases(&state.pool, &req).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            warn!(error = %err, "worker_release failed");
            err_response(StatusCode::INTERNAL_SERVER_ERROR, "Release failed.")
        }
    }
}

async fn worker_commit_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<WorkerCommitStatusRequest>,
) -> Response {
    if let Err(res) = authorize_worker(&state.worker_auth, &headers).await {
        return res;
    }
    if req.git_commit.trim().is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "gitCommit is required.");
    }
    match db::report_engine_commit_status(&state.pool, &req).await {
        Ok(()) => {
            state.cache.invalidate_key(REPLAY_STATUS_CACHE_KEY).await;
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Err(err) => {
            warn!(error = %err, "worker_commit_status failed");
            err_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Commit status update failed.",
            )
        }
    }
}

async fn worker_requeue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<WorkerRequeueRequest>,
) -> Response {
    if let Err(res) = authorize_worker(&state.worker_auth, &headers).await {
        return res;
    }
    match db::requeue_replay_matches(&state.pool, &req).await {
        Ok(resp) => {
            state.cache.invalidate_key(REPLAY_STATUS_CACHE_KEY).await;
            (StatusCode::OK, Json(resp)).into_response()
        }
        Err(err) => {
            warn!(error = %err, "worker_requeue failed");
            err_response(StatusCode::INTERNAL_SERVER_ERROR, "Requeue failed.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use crate::accounts::AccountService;
    use crate::admin::AdminAuth;
    use crate::api::ResponseCache;
    use crate::build_app_with_auth;

    #[test]
    fn workers_and_poller_together_stay_below_the_openfront_limit() {
        for poller in [None, Some("150"), Some("40"), Some("9999"), Some("x")] {
            let used = poller.and_then(|p| p.parse().ok()).unwrap_or(150).min(150);
            assert!(worker_budget_limit(poller) + used < 250, "{poller:?}");
            assert!(worker_budget_limit(poller) >= DEFAULT_GLOBAL_MAX_REQ_PER_10S);
        }
    }

    #[tokio::test]
    async fn worker_api_enforces_fail_closed_auth_rotation_and_rate_limit() {
        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let cache = Arc::new(ResponseCache::default());
        let admin = Arc::new(AdminAuth::for_tests("admin", "pass"));

        // 1. Fail-closed (503) when unconfigured
        let unconf = Arc::new(WorkerAuth::for_tests(&[], 120));
        let app_off = build_app_with_auth(
            PathBuf::from("public"),
            pool.clone(),
            cache.clone(),
            admin.clone(),
            unconf,
            Arc::new(AccountService::disabled()),
        );
        let res = app_off
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/worker/claim")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"workerId":"w1"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);

        // 2. Primary + secondary rotation tokens work; brute-force locks out on 6th fail
        let auth = Arc::new(WorkerAuth::for_tests(
            &["primary-secret", "secondary-secret"],
            120,
        ));
        let app = build_app_with_auth(
            PathBuf::from("public"),
            pool,
            cache,
            admin,
            auth,
            Arc::new(AccountService::disabled()),
        );

        for _ in 0..5 {
            let res = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/worker/claim")
                        .header("content-type", "application/json")
                        .header("authorization", "Bearer wrong-token")
                        .header("x-real-ip", "198.51.100.7")
                        .body(Body::from(r#"{"workerId":"w1"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        }
        let locked = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/worker/claim")
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer primary-secret")
                    .header("x-real-ip", "198.51.100.7")
                    .body(Body::from(r#"{"workerId":"w1"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);

        // A worker from before telemetry v3 gets no work and cannot submit.
        for (uri, body) in [
            ("/api/worker/claim", r#"{"workerId":"old"}"#),
            ("/api/worker/submit", r#"{"workerId":"old","results":[]}"#),
        ] {
            let res = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header("content-type", "application/json")
                        .header("authorization", "Bearer primary-secret")
                        .header("x-real-ip", "198.51.100.9")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::UPGRADE_REQUIRED);
        }

        // The bundle needs a token, reports its hash and is not sent twice.
        let get_bundle = |token: &'static str, etag: String| {
            let app = app.clone();
            async move {
                app.oneshot(
                    Request::builder()
                        .uri("/api/worker/bundle")
                        .header("authorization", format!("Bearer {token}"))
                        .header("if-none-match", etag)
                        .header("x-real-ip", "198.51.100.10")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
            }
        };
        let bundle_path = WorkerAuth::for_tests(&[], 60).bundle_path;
        let res = get_bundle("primary-secret", String::new()).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        std::fs::write(&bundle_path, b"archive").unwrap();
        let res = get_bundle("wrong", String::new()).await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        let res = get_bundle("primary-secret", String::new()).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()["x-bundle-sha256"].to_str().unwrap(),
            hex::encode(sha256_bytes(b"archive"))
        );
        let etag = res.headers()["etag"].to_str().unwrap().to_string();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"archive");
        let res = get_bundle("primary-secret", etag).await;
        assert_eq!(res.status(), StatusCode::NOT_MODIFIED);
        std::fs::remove_file(&bundle_path).unwrap();

        // Submissions may be gzip-compressed.
        let zipped = crate::replay_facts::pack(
            &json!({ "workerId": "w3", "telemetryVersion": 3, "results": [] }),
        )
        .unwrap();
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/worker/submit")
                    .header("content-type", "application/json")
                    .header("content-encoding", "gzip")
                    .header("authorization", "Bearer primary-secret")
                    .header("x-real-ip", "198.51.100.9")
                    .body(Body::from(zipped))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // Different IP with secondary rotation token succeeds
        let ok_res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/worker/claim")
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer secondary-secret")
                    .header("x-real-ip", "198.51.100.8")
                    .body(Body::from(
                        r#"{"workerId":"w2","telemetryVersion":3,"label":"helper-1","concurrency":4}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_res.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&ok_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(body["pendingTotal"], 0);
        assert_eq!(body["matches"].as_array().unwrap().len(), 0);
    }
}
