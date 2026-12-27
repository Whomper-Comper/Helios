//! Rate-limited OpenFront.io Humans vs Nations poller.
//!
//! Runs alongside the Axum web server as a background tokio task:
//! 1. Chronological backfill starting from the hard floor `2026-11-01T00:00:00Z` -> now.
//! 2. Automatic transition to a continuous live polling loop.
//! 3. Pre-filters known `external_id`s against SQLite before fetching `/public/game/{id}?turns=false`.
//! 4. Strictly honors OpenFront's rate limits via a shared 10-second sliding-window
//!    rate limiter (with API key: default 150 req / 10 s, hard ceiling 180 req / 10 s vs.
//!    250 req / 10 s limit; without API key: capped at 8 req / 10 s vs. 60 req / min limit),
//!    smooth request pacing, bounded worker concurrency, and 429/5xx backoff.
//! 5. Polls `GET /public/players/recently-deleted` on startup and every 6 hours (configurable)
//!    to comply with OpenFront's data-deletion policy.

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use sqlx::SqlitePool;
use tokio::sync::{Mutex, Semaphore, watch};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::api::ResponseCache;
use crate::db;
use crate::openfront::{self, ParsedMatch, PublicGameListItem};

/// Hard chronological floor for HvN ingestion (Nov 1, 2026 UTC).
pub const HARD_START_FLOOR: &str = "2026-11-01T00:00:00Z";
pub const DEFAULT_API_BASE: &str = "https://api.openfront.io";
pub const USER_AGENT: &str = "HvN-Elo/0.2 (unofficial community tracker; rate-limited)";

/// OpenFront.io guideline window: 250 req / 10 s with an API key, 60 req / min without.
pub const RATE_WINDOW: Duration = Duration::from_secs(10);
/// Hard safety ceiling for Rust ingestor (150 req / 10 s out of 250 req / 10 s shared budget).
pub const MAX_ALLOWED_REQ_PER_10S: u32 = 150;
/// Polite default rate when an API key is configured: 150 req / 10 s (~15 req/s).
pub const DEFAULT_MAX_REQ_PER_10S: u32 = 150;
/// Safe default & ceiling when NO API key is configured (48 req/min < 60 req/min limit).
pub const UNKEYED_MAX_REQ_PER_10S: u32 = 8;
pub const DEFAULT_CONCURRENCY: usize = 8;
pub const DEFAULT_LIVE_POLL_SECS: u64 = 60;
/// Default interval for polling `/public/players/recently-deleted` (6 hours; policy asks daily).
pub const DEFAULT_DELETED_POLL_SECS: u64 = 6 * 3600;
pub const MIN_DELETED_POLL_SECS: u64 = 300;
/// `sync_state` key storing the last deletion-sync watermark (RFC 3339).
pub const DELETED_CURSOR_KEY: &str = "deleted_players_cursor";
/// OpenFront rejects `since` values older than 7 days; leave a 1-hour safety margin.
const MAX_DELETED_SINCE_AGE_SECS: i64 = (7 * 24 - 1) * 3600;

const DEFAULT_PAGE_LIMIT: usize = 1000;
const WINDOW_HOURS: i64 = 24;
const LIVE_OVERLAP_MINUTES: i64 = 30;
const DETAIL_BATCH_SIZE: usize = 24;
const MAX_HTTP_ATTEMPTS: u32 = 5;
/// `sync_state` key holding `{game_id: failed_attempts}` for detail fetches to retry.
pub const RETRY_STATE_KEY: &str = "retry_game_ids";
/// Give up on a game after this many failed retry cycles.
const MAX_RETRY_CYCLES: u32 = 10;
/// Upper bound on remembered failures and on retries per cycle.
const MAX_RETRY_IDS: usize = 5000;
const RETRY_PER_CYCLE: usize = 200;

/// Requests per 10 s for checking identity tokens. With the poller (150) and the replay workers
/// (90) this stays below OpenFront's limit of 250.
pub const IDENTITY_MAX_REQ_PER_10S: u32 = 8;
const IDENTITY_TIMEOUT: Duration = Duration::from_secs(10);

/// Why OpenFront did not confirm an identity token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityError {
    /// Invalid, expired, or made for another site.
    Rejected,
    /// OpenFront did not answer; the token may be fine.
    Unavailable,
}

/// Mandatory OpenFront authenticated API credentials (Section 0.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFrontAuth {
    pub api_key: String,
    pub user_agent: String,
}

impl OpenFrontAuth {
    /// Validate explicit API key (`ofdata_*`) and non-empty User-Agent values.
    pub fn validate(api_key: &str, user_agent: &str) -> Result<Self, String> {
        let key = api_key.trim();
        if key.is_empty() {
            return Err("OPENFRONT_API_KEY is required and must be non-empty".to_string());
        }
        if !key.starts_with("ofdata_") || key.len() <= "ofdata_".len() {
            return Err(
                "OPENFRONT_API_KEY is malformed (must start with 'ofdata_' and contain a token)"
                    .to_string(),
            );
        }
        let ua = user_agent.trim();
        if ua.is_empty() {
            return Err(
                "OPENFRONT_USER_AGENT is required (must be your approved OpenFront bot name)"
                    .to_string(),
            );
        }
        Ok(Self {
            api_key: key.to_string(),
            user_agent: ua.to_string(),
        })
    }

    /// Read and strictly validate `OPENFRONT_API_KEY` and `OPENFRONT_USER_AGENT` from environment.
    pub fn from_env() -> Result<Self, String> {
        let key = std::env::var("OPENFRONT_API_KEY").unwrap_or_default();
        let ua = std::env::var("OPENFRONT_USER_AGENT").unwrap_or_default();
        Self::validate(&key, &ua)
    }
}

#[derive(Clone)]
pub struct IngestConfig {
    pub api_base: String,
    pub api_key: Option<String>,
    pub user_agent: String,
    pub max_req_per_10s: u32,
    pub concurrency: usize,
    pub live_poll_interval: Duration,
    pub deleted_poll_interval: Duration,
    pub start_floor: DateTime<Utc>,
}

impl fmt::Debug for IngestConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IngestConfig")
            .field("api_base", &self.api_base)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("user_agent", &self.user_agent)
            .field("max_req_per_10s", &self.max_req_per_10s)
            .field("concurrency", &self.concurrency)
            .field("live_poll_interval", &self.live_poll_interval)
            .field("deleted_poll_interval", &self.deleted_poll_interval)
            .field("start_floor", &self.start_floor)
            .finish()
    }
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            api_base: DEFAULT_API_BASE.to_string(),
            api_key: None,
            user_agent: USER_AGENT.to_string(),
            max_req_per_10s: UNKEYED_MAX_REQ_PER_10S,
            concurrency: DEFAULT_CONCURRENCY,
            live_poll_interval: Duration::from_secs(DEFAULT_LIVE_POLL_SECS),
            deleted_poll_interval: Duration::from_secs(DEFAULT_DELETED_POLL_SECS),
            start_floor: hard_start_floor(),
        }
    }
}

/// Entry returned by `GET /public/players/recently-deleted`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecentlyDeletedPlayer {
    pub public_id: String,
    pub deleted_at: String,
}

impl IngestConfig {
    pub fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let api_base = lookup("OPENFRONT_API_BASE")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_API_BASE.to_string())
            .trim_end_matches('/')
            .to_string();

        let api_key = lookup("OPENFRONT_API_KEY")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let user_agent = lookup("OPENFRONT_USER_AGENT")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| USER_AGENT.to_string());

        let (default_rate, max_rate) = if api_key.is_some() {
            (DEFAULT_MAX_REQ_PER_10S, MAX_ALLOWED_REQ_PER_10S)
        } else {
            (UNKEYED_MAX_REQ_PER_10S, UNKEYED_MAX_REQ_PER_10S)
        };

        let max_req_per_10s = lookup("INGEST_MAX_REQ_PER_10S")
            .and_then(|v| v.trim().parse::<u32>().ok())
            .or_else(|| {
                lookup("INGEST_MAX_RPS")
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .map(|rps| rps.saturating_mul(10))
            })
            .unwrap_or(default_rate)
            .clamp(1, max_rate);

        let concurrency = lookup("INGEST_CONCURRENCY")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_CONCURRENCY)
            .clamp(1, 16);

        let live_poll_secs = lookup("INGEST_LIVE_POLL_SECS")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_LIVE_POLL_SECS)
            .max(15);

        let deleted_poll_secs = lookup("INGEST_DELETED_POLL_SECS")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_DELETED_POLL_SECS)
            .max(MIN_DELETED_POLL_SECS);

        Self {
            api_base,
            api_key,
            user_agent,
            max_req_per_10s,
            concurrency,
            live_poll_interval: Duration::from_secs(live_poll_secs),
            deleted_poll_interval: Duration::from_secs(deleted_poll_secs),
            start_floor: hard_start_floor(),
        }
    }
}

pub fn hard_start_floor() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(HARD_START_FLOOR)
        .expect("valid HARD_START_FLOOR constant")
        .with_timezone(&Utc)
}

/// Shared 10-second sliding-window + smooth-spacing rate limiter with global 429 cooldown.
#[derive(Debug)]
pub struct RateLimiter {
    max_requests: usize,
    window: Duration,
    min_spacing: Duration,
    state: Mutex<RateLimiterState>,
}

#[derive(Debug)]
struct RateLimiterState {
    timestamps: VecDeque<Instant>,
    last_grant: Option<Instant>,
    cooldown_until: Option<Instant>,
}

impl RateLimiter {
    pub fn new(max_req_per_10s: u32) -> Self {
        let clamped = max_req_per_10s.clamp(1, MAX_ALLOWED_REQ_PER_10S);
        Self::with_window(clamped, RATE_WINDOW)
    }

    pub fn with_window(max_requests: u32, window: Duration) -> Self {
        let clamped = max_requests.clamp(1, MAX_ALLOWED_REQ_PER_10S);
        let window_ms = window.as_millis() as u64;
        let spacing_ms = (window_ms / u64::from(clamped)).max(1);
        Self {
            max_requests: clamped as usize,
            window,
            min_spacing: Duration::from_millis(spacing_ms),
            state: Mutex::new(RateLimiterState {
                timestamps: VecDeque::with_capacity(clamped as usize + 2),
                last_grant: None,
                cooldown_until: None,
            }),
        }
    }

    /// Push back all workers when OpenFront responds with HTTP 429.
    pub async fn trigger_cooldown(&self, duration: Duration) {
        let mut st = self.state.lock().await;
        let until = Instant::now() + duration;
        st.cooldown_until = Some(match st.cooldown_until {
            Some(existing) if existing > until => existing,
            _ => until,
        });
    }

    /// Wait until a request slot is available under both the rolling 10s window
    /// and smooth minimum spacing, respecting shutdown signals.
    pub async fn acquire(&self, shutdown: &mut watch::Receiver<bool>) -> bool {
        loop {
            if *shutdown.borrow() {
                return false;
            }

            let wait_for = {
                let mut st = self.state.lock().await;
                let now = Instant::now();

                if let Some(until) = st.cooldown_until {
                    if until > now {
                        Some(until - now)
                    } else {
                        st.cooldown_until = None;
                        None
                    }
                } else {
                    None
                }
                .or_else(|| {
                    while let Some(&front) = st.timestamps.front() {
                        if now.duration_since(front) >= self.window {
                            st.timestamps.pop_front();
                        } else {
                            break;
                        }
                    }

                    if st.timestamps.len() >= self.max_requests {
                        let oldest = *st.timestamps.front().unwrap();
                        let release_at = oldest + self.window;
                        return Some(release_at.saturating_duration_since(now));
                    }

                    if let Some(last) = st.last_grant {
                        let next_ok = last + self.min_spacing;
                        if next_ok > now {
                            return Some(next_ok - now);
                        }
                    }

                    st.timestamps.push_back(now);
                    st.last_grant = Some(now);
                    None
                })
            };

            match wait_for {
                None => return true,
                Some(dur) => {
                    tokio::select! {
                        _ = tokio::time::sleep(dur) => {}
                        _ = shutdown.changed() => {
                            if *shutdown.borrow() {
                                return false;
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct OpenFrontClient {
    http: Client,
    api_base: String,
    limiter: Arc<RateLimiter>,
    has_api_key: bool,
}

impl OpenFrontClient {
    pub fn new(api_base: String, max_req_per_10s: u32) -> Result<Self, reqwest::Error> {
        Self::with_auth(api_base, max_req_per_10s, None, USER_AGENT.to_string())
    }

    pub fn with_auth(
        api_base: String,
        max_req_per_10s: u32,
        api_key: Option<String>,
        user_agent: String,
    ) -> Result<Self, reqwest::Error> {
        let mut default_headers = HeaderMap::new();
        let cleaned_key = api_key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty());
        let has_api_key = cleaned_key.is_some();
        if let Some(key) = cleaned_key {
            let mut hv = HeaderValue::from_str(&format!("Bearer {key}"))
                .expect("OPENFRONT_API_KEY contains invalid HTTP header characters");
            hv.set_sensitive(true);
            default_headers.insert(header::AUTHORIZATION, hv);
        }

        let ua = if user_agent.trim().is_empty() {
            USER_AGENT.to_string()
        } else {
            user_agent.trim().to_string()
        };

        let http = Client::builder()
            .user_agent(ua)
            .default_headers(default_headers)
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            http,
            api_base,
            limiter: Arc::new(RateLimiter::new(max_req_per_10s)),
            has_api_key,
        })
    }

    async fn get_text_with_retry(
        &self,
        url: &str,
        query: &[(&str, String)],
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<Option<String>, String> {
        let mut attempt = 0u32;
        loop {
            if !self.limiter.acquire(shutdown).await {
                return Err("shutdown requested".to_string());
            }
            attempt += 1;

            let resp = self.http.get(url).query(query).send().await;
            match resp {
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        return r
                            .text()
                            .await
                            .map(Some)
                            .map_err(|e| format!("failed to read body from {url}: {e}"));
                    }
                    if status == StatusCode::NOT_FOUND {
                        debug!(%url, "OpenFront returned 404; skipping");
                        return Ok(None);
                    }
                    if status == StatusCode::UNAUTHORIZED {
                        warn!(%url, has_api_key = self.has_api_key, "OpenFront returned 401; check OPENFRONT_API_KEY (keys expire after 90 days)");
                        return Err(format!("HTTP {status} for {url}"));
                    }
                    if status == StatusCode::FORBIDDEN {
                        warn!(%url, has_api_key = self.has_api_key, "OpenFront returned 403; verify OPENFRONT_USER_AGENT matches your registered bot name");
                        return Err(format!("HTTP {status} for {url}"));
                    }
                    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                        let retry_after = r
                            .headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|v| v.to_str().ok())
                            .and_then(|s| s.parse::<u64>().ok())
                            .map(Duration::from_secs);
                        let backoff = retry_after.unwrap_or_else(|| compute_backoff(attempt));
                        if status == StatusCode::TOO_MANY_REQUESTS {
                            self.limiter.trigger_cooldown(backoff).await;
                        }
                        warn!(%url, %status, attempt, backoff_ms = backoff.as_millis(), "retrying OpenFront request");
                        if attempt >= MAX_HTTP_ATTEMPTS {
                            return Err(format!(
                                "HTTP {status} after {attempt} attempts for {url}"
                            ));
                        }
                        if !sleep_or_shutdown(backoff, shutdown).await {
                            return Err("shutdown requested".to_string());
                        }
                        continue;
                    }
                    let body = r.text().await.unwrap_or_default();
                    return Err(format!("HTTP {status} for {url}: {body}"));
                }
                Err(e) => {
                    let backoff = compute_backoff(attempt);
                    warn!(%url, attempt, error = %e, backoff_ms = backoff.as_millis(), "network error talking to OpenFront");
                    if attempt >= MAX_HTTP_ATTEMPTS {
                        return Err(format!(
                            "network error after {attempt} attempts for {url}: {e}"
                        ));
                    }
                    if !sleep_or_shutdown(backoff, shutdown).await {
                        return Err("shutdown requested".to_string());
                    }
                }
            }
        }
    }

    /// Ask OpenFront which player an identity token belongs to
    /// (`POST /public/identity_token/validate`). One attempt: the player is waiting.
    pub async fn validate_identity_token(
        &self,
        token: &str,
        audience: &str,
    ) -> Result<String, IdentityError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Validated {
            public_id: String,
        }

        let (_keep, mut never) = watch::channel(false);
        let slot = tokio::time::timeout(IDENTITY_TIMEOUT, self.limiter.acquire(&mut never)).await;
        if !matches!(slot, Ok(true)) {
            return Err(IdentityError::Unavailable);
        }
        let url = format!("{}/public/identity_token/validate", self.api_base);
        let sent = self
            .http
            .post(&url)
            .timeout(IDENTITY_TIMEOUT)
            .json(&serde_json::json!({ "token": token, "audience": audience }))
            .send()
            .await;
        let resp = match sent {
            Ok(r) => r,
            Err(e) => {
                warn!(error = %e, "could not reach OpenFront to check an identity token");
                return Err(IdentityError::Unavailable);
            }
        };
        let status = resp.status();
        if status == StatusCode::BAD_REQUEST {
            return Err(IdentityError::Rejected);
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            self.limiter.trigger_cooldown(RATE_WINDOW).await;
        }
        if !status.is_success() {
            warn!(%status, "OpenFront could not check an identity token");
            return Err(IdentityError::Unavailable);
        }
        let public_id = resp
            .json::<Validated>()
            .await
            .map(|v| v.public_id.trim().to_string())
            .map_err(|_| IdentityError::Unavailable)?;
        let usable = (1..=64).contains(&public_id.len())
            && public_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            && !public_id.eq_ignore_ascii_case("REDACTED");
        usable.then_some(public_id).ok_or(IdentityError::Rejected)
    }

    /// Paginate `GET /public/games?type=Public&playerTeams=Humans+Vs+Nations&limit=1000`
    /// using `after=${start},${game}` cursor pagination over `[window_start, window_end]`.
    pub async fn fetch_games_window(
        &self,
        window_start: DateTime<Utc>,
        window_end: DateTime<Utc>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<Vec<PublicGameListItem>, String> {
        self.fetch_games_window_with_limit(window_start, window_end, DEFAULT_PAGE_LIMIT, shutdown)
            .await
    }

    async fn fetch_games_window_with_limit(
        &self,
        window_start: DateTime<Utc>,
        window_end: DateTime<Utc>,
        page_limit: usize,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<Vec<PublicGameListItem>, String> {
        let url = format!("{}/public/games", self.api_base);
        let start_str = window_start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_str = window_end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

        let mut all_items: Vec<PublicGameListItem> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut after_cursor: Option<String> = None;

        loop {
            if *shutdown.borrow() {
                break;
            }
            let mut query = vec![
                ("type", "Public".to_string()),
                ("playerTeams", "Humans Vs Nations".to_string()),
                ("limit", page_limit.to_string()),
                ("start", start_str.clone()),
                ("end", end_str.clone()),
            ];
            if let Some(ref after) = after_cursor {
                query.push(("after", after.clone()));
            }

            let Some(body) = self.get_text_with_retry(&url, &query, shutdown).await? else {
                break;
            };
            let page: Vec<PublicGameListItem> = serde_json::from_str(&body)
                .map_err(|e| format!("failed to parse /public/games JSON: {e}"))?;

            let page_len = page.len();
            if page_len == 0 {
                break;
            }

            let next_after = page
                .last()
                .map(|last| format!("{},{}", last.start, last.game));

            for item in page {
                if seen.insert(item.game.clone()) {
                    all_items.push(item);
                }
            }

            if page_len < page_limit {
                break;
            }
            if next_after == after_cursor {
                warn!("OpenFront pagination cursor did not advance; stopping window");
                break;
            }
            after_cursor = next_after;
        }

        all_items.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.game.cmp(&b.game)));
        Ok(all_items)
    }

    /// Fetch raw `/public/game/{id}?turns=false` JSON string.
    pub async fn fetch_game_detail(
        &self,
        game_id: &str,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<Option<String>, String> {
        let url = format!("{}/public/game/{game_id}", self.api_base);
        let query = [("turns", "false".to_string())];
        self.get_text_with_retry(&url, &query, shutdown).await
    }

    /// Fetch players deleted within the last 7 days via
    /// `GET /public/players/recently-deleted[?since=...]`.
    pub async fn fetch_recently_deleted_players(
        &self,
        since: Option<DateTime<Utc>>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<Vec<RecentlyDeletedPlayer>, String> {
        let url = format!("{}/public/players/recently-deleted", self.api_base);
        let min_allowed = Utc::now() - ChronoDuration::seconds(MAX_DELETED_SINCE_AGE_SECS);
        let usable_since = since.filter(|dt| *dt >= min_allowed);

        let body_opt = if let Some(dt) = usable_since {
            let since_str = dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let query = [("since", since_str)];
            match self.get_text_with_retry(&url, &query, shutdown).await {
                Ok(b) => b,
                Err(e) if e.starts_with("HTTP 400") => {
                    warn!(
                        "recently-deleted rejected `since` parameter (400); retrying full 7-day window"
                    );
                    self.get_text_with_retry(&url, &[], shutdown).await?
                }
                Err(e) => return Err(e),
            }
        } else {
            self.get_text_with_retry(&url, &[], shutdown).await?
        };

        let Some(body) = body_opt else {
            return Ok(Vec::new());
        };
        serde_json::from_str(&body)
            .map_err(|e| format!("failed to parse /public/players/recently-deleted JSON: {e}"))
    }
}

/// Wait this long before trying a failed deletion sync again.
const DELETED_RETRY: Duration = Duration::from_secs(600);

/// Sync OpenFront's recently-deleted player feed and purge matching records from SQLite
/// (including scrubbing `matches.raw_json` so `--replay` can never resurrect deleted players).
pub async fn sync_recently_deleted_players(
    client: &OpenFrontClient,
    pool: &SqlitePool,
    cache: &ResponseCache,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<db::PurgeSummary, String> {
    let since = db::get_sync_state(pool, DELETED_CURSOR_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|raw| DateTime::parse_from_rfc3339(&raw).ok())
        .map(|dt| dt.with_timezone(&Utc));

    let deleted = client
        .fetch_recently_deleted_players(since, shutdown)
        .await?;

    let mut max_deleted_at: Option<DateTime<Utc>> = None;
    let mut ids: Vec<String> = Vec::with_capacity(deleted.len());
    for entry in deleted {
        if let Ok(dt) = DateTime::parse_from_rfc3339(&entry.deleted_at) {
            let utc = dt.with_timezone(&Utc);
            max_deleted_at = Some(match max_deleted_at {
                Some(prev) if prev > utc => prev,
                _ => utc,
            });
        }
        ids.push(entry.public_id);
    }

    let summary = db::purge_deleted_players(pool, &ids)
        .await
        .map_err(|e| format!("failed to purge deleted players from SQLite: {e}"))?;

    if summary.players_deleted > 0 || summary.matches_scrubbed > 0 || summary.accounts_deleted > 0 {
        cache.invalidate_all().await;
    }

    // Use newest returned deletedAt when present, otherwise now minus 1m buffer for clock skew.
    let next_cursor = max_deleted_at
        .unwrap_or_else(|| Utc::now() - ChronoDuration::minutes(1))
        .min(Utc::now());
    let cursor_iso = next_cursor.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let _ = db::set_sync_state(pool, DELETED_CURSOR_KEY, &cursor_iso).await;

    info!(
        requested = summary.requested,
        players_deleted = summary.players_deleted,
        matches_scrubbed = summary.matches_scrubbed,
        nations_updated = summary.nations_updated,
        accounts_deleted = summary.accounts_deleted,
        cursor = %cursor_iso,
        "completed recently-deleted players sync"
    );

    Ok(summary)
}

fn compute_backoff(attempt: u32) -> Duration {
    let exp_ms = 1000_u64.saturating_mul(1_u64 << attempt.min(5));
    let jitter_ms = u64::from(Utc::now().timestamp_subsec_millis() % 400);
    Duration::from_millis((exp_ms + jitter_ms).min(30_000))
}

async fn sleep_or_shutdown(dur: Duration, shutdown: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(dur) => true,
        _ = shutdown.changed() => !*shutdown.borrow(),
    }
}

/// Process a single chronological time slice: list -> SQLite pre-filter -> rate-limited detail fetch -> ingest.
pub async fn process_window(
    client: &OpenFrontClient,
    pool: &SqlitePool,
    cache: &ResponseCache,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    concurrency: usize,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(usize, usize), String> {
    let listed = client
        .fetch_games_window(window_start, window_end, shutdown)
        .await?;
    if listed.is_empty() {
        return Ok((0, 0));
    }

    // Pre-filter against SQLite BEFORE calling /public/game/{id}?turns=false.
    let all_ids: Vec<String> = listed.iter().map(|g| g.game.clone()).collect();
    let known = db::known_external_ids(pool, &all_ids)
        .await
        .map_err(|e| format!("failed to pre-filter external_ids: {e}"))?;

    let missing: Vec<PublicGameListItem> = listed
        .into_iter()
        .filter(|g| !known.contains(&g.game))
        .collect();

    let listed_count = all_ids.len();
    if missing.is_empty() {
        debug!(
            listed_count,
            "all matches in window already present in SQLite"
        );
        return Ok((listed_count, 0));
    }

    let mut ingested_count = 0usize;
    let mut failed_ids: Vec<String> = Vec::new();
    let sem = Arc::new(Semaphore::new(concurrency));

    for chunk in missing.chunks(DETAIL_BATCH_SIZE) {
        if *shutdown.borrow() {
            break;
        }

        let mut join_set = JoinSet::new();
        for item in chunk.iter().cloned() {
            let permit = sem
                .clone()
                .acquire_owned()
                .await
                .map_err(|e| format!("semaphore closed: {e}"))?;
            let cli = client.clone();
            let mut rx = shutdown.clone();
            join_set.spawn(async move {
                let _permit = permit;
                let res = cli.fetch_game_detail(&item.game, &mut rx).await;
                (item, res)
            });
        }

        let mut parsed_batch: Vec<ParsedMatch> = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok((item, Ok(Some(raw_json)))) => {
                    match openfront::parse_game_detail(&raw_json, Some(&item)) {
                        Ok(parsed) => parsed_batch.push(parsed),
                        Err(e) => {
                            warn!(game = %item.game, error = %e, "failed to parse OpenFront game detail")
                        }
                    }
                }
                Ok((item, Ok(None))) => {
                    debug!(game = %item.game, "game detail not found (404)");
                }
                Ok((item, Err(e))) => {
                    warn!(game = %item.game, error = %e, "failed to fetch game detail; queued for retry");
                    failed_ids.push(item.game.clone());
                }
                Err(e) => {
                    warn!(error = %e, "detail worker task panicked/cancelled");
                }
            }
        }

        // Strict chronological ingestion so Elo is applied in match order.
        parsed_batch.sort_by(|a, b| {
            a.started_at
                .cmp(&b.started_at)
                .then_with(|| a.external_id.cmp(&b.external_id))
        });

        let mut chunk_ingested = 0usize;
        for parsed in parsed_batch {
            match db::ingest_match(pool, &parsed).await {
                Ok(true) => {
                    ingested_count += 1;
                    chunk_ingested += 1;
                }
                Ok(false) => {}
                Err(e) => {
                    warn!(game = %parsed.external_id, error = %e, "failed to persist match; queued for retry");
                    failed_ids.push(parsed.external_id.clone());
                }
            }
        }

        if chunk_ingested > 0 {
            cache.invalidate_all().await;
            let sync_iso = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let _ = db::set_sync_state(pool, "last_sync_at", &sync_iso).await;
        }
    }

    if !failed_ids.is_empty() && !*shutdown.borrow() {
        queue_retry_ids(pool, &failed_ids).await;
    }

    Ok((listed_count, ingested_count))
}

async fn load_retry_ids(pool: &SqlitePool) -> std::collections::BTreeMap<String, u32> {
    db::get_sync_state(pool, RETRY_STATE_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

async fn save_retry_ids(pool: &SqlitePool, ids: &std::collections::BTreeMap<String, u32>) {
    let raw = serde_json::to_string(ids).unwrap_or_else(|_| "{}".to_string());
    if let Err(e) = db::set_sync_state(pool, RETRY_STATE_KEY, &raw).await {
        warn!(error = %e, "failed to persist retry queue");
    }
}

/// Remember games whose detail fetch/persist failed so a later cycle retries them
/// instead of losing them when the cursor moves past their window.
pub async fn queue_retry_ids(pool: &SqlitePool, ids: &[String]) {
    let mut queue = load_retry_ids(pool).await;
    for id in ids {
        if queue.len() >= MAX_RETRY_IDS && !queue.contains_key(id) {
            warn!(game = %id, "retry queue full; dropping failed game");
            continue;
        }
        queue.entry(id.clone()).or_insert(0);
    }
    save_retry_ids(pool, &queue).await;
}

/// Retry previously failed detail fetches (up to `RETRY_PER_CYCLE` per call).
/// Successful or 404 games leave the queue; others stay until `MAX_RETRY_CYCLES`.
/// Returns how many games were ingested.
pub async fn retry_failed_games(
    client: &OpenFrontClient,
    pool: &SqlitePool,
    cache: &ResponseCache,
    shutdown: &mut watch::Receiver<bool>,
) -> usize {
    let mut queue = load_retry_ids(pool).await;
    if queue.is_empty() {
        return 0;
    }

    let ids: Vec<String> = queue.keys().take(RETRY_PER_CYCLE).cloned().collect();
    let known = db::known_external_ids(pool, &ids).await.unwrap_or_default();

    let mut parsed_batch: Vec<ParsedMatch> = Vec::new();
    for id in ids {
        if *shutdown.borrow() {
            break;
        }
        if known.contains(&id) {
            queue.remove(&id);
            continue;
        }
        match client.fetch_game_detail(&id, shutdown).await {
            Ok(Some(raw)) => {
                queue.remove(&id);
                match openfront::parse_game_detail(&raw, None) {
                    Ok(parsed) => parsed_batch.push(parsed),
                    Err(e) => {
                        warn!(game = %id, error = %e, "retried game failed to parse; dropping")
                    }
                }
            }
            Ok(None) => {
                queue.remove(&id);
            }
            Err(e) => {
                let attempts = queue.entry(id.clone()).or_insert(0);
                *attempts += 1;
                if *attempts >= MAX_RETRY_CYCLES {
                    warn!(game = %id, error = %e, "giving up on game after repeated failures");
                    queue.remove(&id);
                }
            }
        }
    }

    parsed_batch.sort_by(|a, b| {
        a.started_at
            .cmp(&b.started_at)
            .then_with(|| a.external_id.cmp(&b.external_id))
    });
    let mut ingested = 0usize;
    for parsed in parsed_batch {
        match db::ingest_match(pool, &parsed).await {
            Ok(true) => ingested += 1,
            Ok(false) => {}
            Err(e) => {
                warn!(game = %parsed.external_id, error = %e, "failed to persist retried match");
                queue.entry(parsed.external_id.clone()).or_insert(0);
            }
        }
    }

    save_retry_ids(pool, &queue).await;
    if ingested > 0 {
        cache.invalidate_all().await;
        info!(
            ingested,
            remaining = queue.len(),
            "ingested previously failed matches"
        );
    }
    ingested
}

/// Main supervised background poller loop (backfill from `2026-11-01T00:00:00Z` -> live polling).
pub async fn run_poller(
    pool: SqlitePool,
    cache: Arc<ResponseCache>,
    cfg: IngestConfig,
    mut shutdown: watch::Receiver<bool>,
) {
    let client = match OpenFrontClient::with_auth(
        cfg.api_base.clone(),
        cfg.max_req_per_10s,
        cfg.api_key.clone(),
        cfg.user_agent.clone(),
    ) {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, "failed to initialize OpenFront HTTP client; poller exiting");
            return;
        }
    };

    info!(
        api_base = %cfg.api_base,
        has_api_key = cfg.api_key.is_some(),
        user_agent = %cfg.user_agent,
        max_req_per_10s = cfg.max_req_per_10s,
        concurrency = cfg.concurrency,
        start_floor = %cfg.start_floor.to_rfc3339(),
        live_poll_secs = cfg.live_poll_interval.as_secs(),
        deleted_poll_secs = cfg.deleted_poll_interval.as_secs(),
        "starting OpenFront HvN background poller"
    );

    if cfg.api_key.is_none() {
        warn!(
            max_req_per_10s = cfg.max_req_per_10s,
            "OPENFRONT_API_KEY is not set; running in unkeyed rate-limit mode (<60 req/min)"
        );
    }

    // Run an initial deletion-policy sync at startup before entering backfill/live polling.
    let mut next_deleted_sync = Instant::now() + cfg.deleted_poll_interval;
    if !*shutdown.borrow()
        && let Err(e) = sync_recently_deleted_players(&client, &pool, &cache, &mut shutdown).await
        && !*shutdown.borrow()
    {
        warn!(error = %e, "initial recently-deleted players sync failed; will retry");
        next_deleted_sync = Instant::now() + DELETED_RETRY.min(cfg.deleted_poll_interval);
    }

    let mut cursor = load_cursor(&pool, "backfill_cursor", cfg.start_floor).await;
    // Only report "backfill" when there is real catch-up work (avoids live -> backfill
    // flicker on every restart).
    if cursor < Utc::now() - ChronoDuration::minutes(2) {
        let _ = db::set_sync_state(&pool, "ingest_mode", "backfill").await;
    }

    // Phase A: Chronological backfill from cursor (>= 2026-11-01T00:00:00Z) -> now.
    loop {
        if *shutdown.borrow() {
            info!("poller received shutdown during backfill");
            return;
        }

        let now = Utc::now();
        if cursor >= now - ChronoDuration::minutes(2) {
            break;
        }

        let window_end = (cursor + ChronoDuration::hours(WINDOW_HOURS)).min(now);
        match process_window(
            &client,
            &pool,
            &cache,
            cursor,
            window_end,
            cfg.concurrency,
            &mut shutdown,
        )
        .await
        {
            Ok((listed, ingested)) => {
                let cursor_iso = window_end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                let sync_iso = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                let _ = db::set_sync_state(&pool, "backfill_cursor", &cursor_iso).await;
                let _ = db::set_sync_state(&pool, "last_sync_at", &sync_iso).await;
                info!(
                    window_start = %cursor.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    window_end = %cursor_iso,
                    listed,
                    ingested,
                    "completed backfill window"
                );
                cursor = window_end;
            }
            Err(e) => {
                if *shutdown.borrow() {
                    return;
                }
                warn!(error = %e, "backfill window error; pausing before retry");
                if !sleep_or_shutdown(Duration::from_secs(10), &mut shutdown).await {
                    return;
                }
            }
        }
    }

    // Phase B: Continuous live update loop.
    let _ = db::set_sync_state(&pool, "ingest_mode", "live").await;
    info!("backfill caught up; switching to continuous live polling");

    let mut live_cursor = load_cursor(&pool, "live_cursor", cursor)
        .await
        .max(cfg.start_floor);

    loop {
        if *shutdown.borrow() {
            info!("poller received shutdown in live mode");
            return;
        }

        if Instant::now() >= next_deleted_sync {
            next_deleted_sync = Instant::now() + cfg.deleted_poll_interval;
            if let Err(e) =
                sync_recently_deleted_players(&client, &pool, &cache, &mut shutdown).await
                && !*shutdown.borrow()
            {
                warn!(error = %e, "scheduled recently-deleted players sync failed; will retry");
                next_deleted_sync = Instant::now() + DELETED_RETRY.min(cfg.deleted_poll_interval);
            }
        }

        retry_failed_games(&client, &pool, &cache, &mut shutdown).await;

        let now = Utc::now();
        let mut slice_start =
            (live_cursor - ChronoDuration::minutes(LIVE_OVERLAP_MINUTES)).max(cfg.start_floor);

        let mut all_ok = true;
        while slice_start < now {
            if *shutdown.borrow() {
                return;
            }
            let slice_end = (slice_start + ChronoDuration::hours(WINDOW_HOURS)).min(now);
            match process_window(
                &client,
                &pool,
                &cache,
                slice_start,
                slice_end,
                cfg.concurrency,
                &mut shutdown,
            )
            .await
            {
                Ok((listed, ingested)) => {
                    if ingested > 0 {
                        info!(listed, ingested, "ingested new live HvN matches");
                    } else {
                        debug!(listed, "live poll window up to date");
                    }
                    slice_start = slice_end;
                }
                Err(e) => {
                    all_ok = false;
                    if !*shutdown.borrow() {
                        warn!(error = %e, "live poll window failed; will retry on next cycle");
                    }
                    break;
                }
            }
        }

        if all_ok {
            live_cursor = now;
            let now_iso = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let _ = db::set_sync_state(&pool, "live_cursor", &now_iso).await;
            let _ = db::set_sync_state(&pool, "backfill_cursor", &now_iso).await;
            let _ = db::set_sync_state(&pool, "last_sync_at", &now_iso).await;
        }

        if !sleep_or_shutdown(cfg.live_poll_interval, &mut shutdown).await {
            info!("poller exiting cleanly");
            return;
        }
    }
}

async fn load_cursor(pool: &SqlitePool, key: &str, floor: DateTime<Utc>) -> DateTime<Utc> {
    db::get_sync_state(pool, key)
        .await
        .ok()
        .flatten()
        .and_then(|raw| DateTime::parse_from_rfc3339(&raw).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .map(|dt| dt.max(floor))
        .unwrap_or(floor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_start_floor_is_nov_1_2026_utc() {
        let dt = hard_start_floor();
        assert_eq!(
            dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "2026-11-01T00:00:00Z"
        );
    }

    #[test]
    fn openfront_auth_validation_rejects_missing_or_malformed_credentials() {
        assert!(OpenFrontAuth::validate("", "MyBot/1.0").is_err());
        assert!(OpenFrontAuth::validate("bad_prefix_123", "MyBot/1.0").is_err());
        assert!(OpenFrontAuth::validate("ofdata_", "MyBot/1.0").is_err());
        assert!(OpenFrontAuth::validate("ofdata_valid123", "").is_err());
        let ok = OpenFrontAuth::validate("ofdata_valid123", "HvN-Elo-Bot/2.0").unwrap();
        assert_eq!(ok.api_key, "ofdata_valid123");
        assert_eq!(ok.user_agent, "HvN-Elo-Bot/2.0");
    }

    #[tokio::test]
    async fn rate_limiter_enforces_200_per_10s_guideline_ceiling_and_window() {
        let clamped = RateLimiter::new(500);
        assert_eq!(clamped.max_requests, MAX_ALLOWED_REQ_PER_10S as usize);
        assert_eq!(clamped.window, Duration::from_secs(10));
        assert!(clamped.max_requests < 200);

        // Verify sliding-window enforcement + smooth pacing with a short test window.
        let limiter = RateLimiter::with_window(3, Duration::from_millis(180));
        let (_tx, mut rx) = watch::channel(false);
        let start = Instant::now();
        for _ in 0..4 {
            assert!(limiter.acquire(&mut rx).await);
        }
        // 4th request must wait until the first request falls out of the 180ms window.
        assert!(start.elapsed() >= Duration::from_millis(160));
    }

    #[tokio::test]
    async fn poller_pre_filters_known_ids_and_paginates_mock_server() {
        use axum::extract::{Path, Query};
        use axum::routing::get;
        use axum::{Json, Router};
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let detail_calls = Arc::new(AtomicUsize::new(0));
        let detail_calls_clone = detail_calls.clone();

        let mock = Router::new()
            .route(
                "/public/games",
                get(|Query(params): Query<HashMap<String, String>>| async move {
                    assert_eq!(params.get("type").map(String::as_str), Some("Public"));
                    assert_eq!(
                        params.get("playerTeams").map(String::as_str),
                        Some("Humans Vs Nations")
                    );
                    Json(serde_json::json!([
                        {
                            "id": "101",
                            "game": "gKnown1",
                            "start": "2026-11-01T00:05:00.000Z",
                            "end": "2026-11-01T00:12:00.000Z",
                            "difficulty": "Hard",
                            "numPlayers": 2,
                            "maxPlayers": 2
                        },
                        {
                            "id": "102",
                            "game": "gNew2",
                            "start": "2026-11-01T00:15:00.000Z",
                            "end": "2026-11-01T00:22:00.000Z",
                            "difficulty": "Hard",
                            "numPlayers": 2,
                            "maxPlayers": 2
                        }
                    ]))
                }),
            )
            .route(
                "/public/game/{id}",
                get(
                    move |Path(id): Path<String>, Query(params): Query<HashMap<String, String>>| {
                        let counter = detail_calls_clone.clone();
                        async move {
                            assert_eq!(params.get("turns").map(String::as_str), Some("false"));
                            counter.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "info": {
                                    "gameID": id,
                                    "config": {
                                        "gameMap": "White Sea",
                                        "difficulty": "Hard",
                                        "maxPlayers": 2
                                    },
                                    "players": [
                                        {
                                            "clientID": "c1",
                                            "username": "Galway",
                                            "clanTag": "JK",
                                            "publicID": "pub1",
                                            "stats": { "finalTiles": "42000" }
                                        }
                                    ],
                                    "start": 1793492100000_i64,
                                    "end": 1793492520000_i64,
                                    "duration": 420,
                                    "winner": ["team", "Humans", "c1"]
                                }
                            }))
                        }
                    },
                ),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock).await;
        });

        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let seeded_raw = r#"{
            "info": {
                "gameID": "gKnown1",
                "config": { "gameMap": "Europe", "difficulty": "Hard", "maxPlayers": 2 },
                "players": [{ "clientID": "c1", "username": "Galway", "clanTag": "JK", "publicID": "pub1" }],
                "start": 1793491500000,
                "end": 1793491920000,
                "duration": 420,
                "winner": ["team", "Humans", "c1"]
            }
        }"#;
        let seeded = openfront::parse_game_detail(seeded_raw, None).unwrap();
        assert!(db::ingest_match(&pool, &seeded).await.unwrap());

        let client =
            OpenFrontClient::new(format!("http://{addr}"), DEFAULT_MAX_REQ_PER_10S).unwrap();
        let cache = ResponseCache::default();
        let (_tx, mut rx) = watch::channel(false);

        let start = hard_start_floor();
        let end = start + ChronoDuration::hours(1);
        let (listed, ingested) = process_window(&client, &pool, &cache, start, end, 2, &mut rx)
            .await
            .unwrap();

        assert_eq!(listed, 2);
        assert_eq!(ingested, 1);
        assert_eq!(
            detail_calls.load(Ordering::SeqCst),
            1,
            "known external_id gKnown1 must be pre-filtered before hitting /public/game/{{id}}"
        );

        server_handle.abort();
    }

    #[tokio::test]
    async fn fetch_games_window_paginates_with_after_start_comma_game_cursor() {
        use axum::extract::Query;
        use axum::routing::get;
        use axum::{Json, Router};
        use std::collections::HashMap;

        let mock = Router::new().route(
            "/public/games",
            get(|Query(params): Query<HashMap<String, String>>| async move {
                match params.get("after").map(String::as_str) {
                    None => Json(serde_json::json!([
                        { "game": "gA", "start": "2026-11-01T00:01:00.000Z" },
                        { "game": "gB", "start": "2026-11-01T00:02:00.000Z" }
                    ])),
                    Some("2026-11-01T00:02:00.000Z,gB") => Json(serde_json::json!([
                        { "game": "gC", "start": "2026-11-01T00:03:00.000Z" }
                    ])),
                    other => panic!("unexpected after cursor: {other:?}"),
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock).await;
        });

        let client =
            OpenFrontClient::new(format!("http://{addr}"), DEFAULT_MAX_REQ_PER_10S).unwrap();
        let (_tx, mut rx) = watch::channel(false);
        let start = hard_start_floor();
        let end = start + ChronoDuration::hours(1);
        let items = client
            .fetch_games_window_with_limit(start, end, 2, &mut rx)
            .await
            .unwrap();

        let ids: Vec<&str> = items.iter().map(|i| i.game.as_str()).collect();
        assert_eq!(ids, vec!["gA", "gB", "gC"]);

        handle.abort();
    }

    #[tokio::test]
    async fn retry_queue_ingests_recovered_games_and_drops_missing_ones() {
        use axum::extract::Path;
        use axum::http::StatusCode as AxumStatus;
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::{Json, Router};

        let mock = Router::new().route(
            "/public/game/{id}",
            get(|Path(id): Path<String>| async move {
                if id == "gGone" {
                    return AxumStatus::NOT_FOUND.into_response();
                }
                Json(serde_json::json!({
                    "info": {
                        "gameID": id,
                        "config": { "gameMap": "World", "difficulty": "Hard", "maxPlayers": 2 },
                        "players": [{ "clientID": "c1", "username": "Galway", "publicID": "pub1" }],
                        "start": 1793492100000_i64,
                        "end": 1793492520000_i64,
                        "duration": 420,
                        "winner": ["team", "Nations"]
                    }
                }))
                .into_response()
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock).await;
        });

        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let client =
            OpenFrontClient::new(format!("http://{addr}"), DEFAULT_MAX_REQ_PER_10S).unwrap();
        let cache = ResponseCache::default();
        let (_tx, mut rx) = watch::channel(false);

        queue_retry_ids(&pool, &["gBack".to_string(), "gGone".to_string()]).await;
        assert_eq!(load_retry_ids(&pool).await.len(), 2);

        let ingested = retry_failed_games(&client, &pool, &cache, &mut rx).await;
        assert_eq!(ingested, 1);
        assert!(load_retry_ids(&pool).await.is_empty());
        let known = db::known_external_ids(&pool, &["gBack".into()])
            .await
            .unwrap();
        assert!(known.contains("gBack"));

        server_handle.abort();
    }

    #[test]
    fn ingest_config_enforces_unkeyed_vs_keyed_limits_and_redacts_debug() {
        let unkeyed = IngestConfig::from_lookup(|k| match k {
            "INGEST_MAX_REQ_PER_10S" => Some("150".to_string()),
            _ => None,
        });
        assert!(unkeyed.api_key.is_none());
        assert_eq!(unkeyed.max_req_per_10s, UNKEYED_MAX_REQ_PER_10S);
        assert_eq!(unkeyed.user_agent, USER_AGENT);

        let secret = "ofdata_super_secret_test_value";
        let keyed = IngestConfig::from_lookup(|k| match k {
            "OPENFRONT_API_KEY" => Some(secret.to_string()),
            "OPENFRONT_USER_AGENT" => Some("helios2".to_string()),
            "INGEST_MAX_REQ_PER_10S" => Some("500".to_string()),
            _ => None,
        });
        assert_eq!(keyed.api_key.as_deref(), Some(secret));
        assert_eq!(keyed.user_agent, "helios2");
        assert_eq!(keyed.max_req_per_10s, MAX_ALLOWED_REQ_PER_10S);
        let debug_str = format!("{keyed:?}");
        assert!(!debug_str.contains(secret));
        assert!(debug_str.contains("<redacted>"));
    }

    #[tokio::test]
    async fn client_sends_bearer_auth_and_bot_user_agent_and_syncs_deleted_players() {
        use axum::extract::Query;
        use axum::http::{HeaderMap, StatusCode as AxumStatus};
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::{Json, Router};
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_clone = attempts.clone();

        let mock = Router::new().route(
            "/public/players/recently-deleted",
            get(
                move |headers: HeaderMap, Query(params): Query<HashMap<String, String>>| {
                    let c = attempts_clone.clone();
                    async move {
                        assert_eq!(
                            headers.get("authorization").and_then(|v| v.to_str().ok()),
                            Some("Bearer ofdata_mock_key")
                        );
                        assert_eq!(
                            headers.get("user-agent").and_then(|v| v.to_str().ok()),
                            Some("helios2")
                        );
                        let n = c.fetch_add(1, Ordering::SeqCst);
                        if n == 0 && params.contains_key("since") {
                            // Simulate API rejecting a stale `since` cursor.
                            return AxumStatus::BAD_REQUEST.into_response();
                        }
                        Json(serde_json::json!([
                            { "publicId": "del1", "deletedAt": "2026-12-20T12:00:00.000Z" }
                        ]))
                        .into_response()
                    }
                },
            ),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock).await;
        });

        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let raw = r#"{
            "info": {
                "gameID": "gDelTest",
                "config": { "gameMap": "World", "difficulty": "Hard", "maxPlayers": 2 },
                "players": [{ "clientID": "c1", "username": "GonePlayer", "publicID": "del1" }],
                "start": 1793492100000,
                "end": 1793492520000,
                "duration": 420,
                "winner": ["team", "Humans", "c1"]
            }
        }"#;
        let parsed = openfront::parse_game_detail(raw, None).unwrap();
        db::ingest_match(&pool, &parsed).await.unwrap();

        // Seed a recent cursor that triggers the simulated HTTP 400 retry without `since`.
        let recent_iso = (Utc::now() - ChronoDuration::hours(2))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        db::set_sync_state(&pool, DELETED_CURSOR_KEY, &recent_iso)
            .await
            .unwrap();

        let client = OpenFrontClient::with_auth(
            format!("http://{addr}"),
            DEFAULT_MAX_REQ_PER_10S,
            Some("ofdata_mock_key".to_string()),
            "helios2".to_string(),
        )
        .unwrap();
        let cache = ResponseCache::default();
        let (_tx, mut rx) = watch::channel(false);

        let summary = sync_recently_deleted_players(&client, &pool, &cache, &mut rx)
            .await
            .unwrap();
        assert_eq!(summary.requested, 1);
        assert_eq!(summary.matches_scrubbed, 1);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        let stored_cursor = db::get_sync_state(&pool, DELETED_CURSOR_KEY)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored_cursor, "2026-12-20T12:00:00Z");

        server_handle.abort();
    }
}
