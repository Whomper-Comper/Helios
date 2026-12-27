//! Player accounts: sign-in with an OpenFront identity token, sessions, anonymous mode, stars,
//! follows, goals, achievements and notifications.
//!
//! An account belongs to an OpenFront public id. Helios stores no password and no email address.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderValue, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection, SqlitePool};
use tokio::sync::Mutex;

use crate::admin::{self, ct_eq_32, extract_cookie, is_https_request, sha256_bytes, sha256_hex};
use crate::api::ResponseCache;
use crate::db;
use crate::ingest::{IDENTITY_MAX_REQ_PER_10S, IngestConfig, OpenFrontClient};
use crate::openfront::{self, ParsedMatch};

const SESSION_COOKIE: &str = "hvn_session";
const HOST_SESSION_COOKIE: &str = "__Host-hvn_session";
const SESSION_DAYS: i64 = 90;
const MAX_SESSIONS_PER_ACCOUNT: i64 = 20;
const MAX_TOKEN_BYTES: usize = 2048;
pub const MAX_STARS: i64 = 500;
pub const MAX_FOLLOWS: i64 = 100;
pub const MAX_PINS: usize = 3;
pub const MAX_BADGES: usize = 3;
pub const MAX_LINKS: usize = 3;
pub const MAX_BIO_CHARS: usize = 160;
pub const CREATOR_PUBLIC_ID: &str = "Gz7YEgtJ";
/// Prefix of the public address of a hidden player. OpenFront ids never contain `-`.
const ALIAS_PREFIX: &str = "hidden-";
const RESERVED_SLUGS: &[&str] = &[
    "admin",
    "api",
    "me",
    "players",
    "player",
    "clans",
    "clan",
    "nations",
    "nation",
    "matches",
    "match",
    "replay",
    "legal",
    "cookies",
    "assets",
    "health",
    "config",
    "insights",
    "compare",
    "worker",
    "u",
    "helios",
    "openfront",
    "system",
    "official",
    "moderator",
    "mod",
    "creator",
    "anonymous",
    "hidden",
    "null",
    "undefined",
];
pub const ACCENTS: [&str; 7] = ["default", "mint", "blue", "purple", "gold", "red", "green"];
pub const NOTIFICATION_KINDS: [&str; 5] = ["match", "peak", "goal", "achievement", "passed"];
/// A new visit starts after this pause, so reloading the page keeps "since your last visit".
const VISIT_PAUSE_MINUTES: i64 = 30;
const NOTIFICATION_DAYS: i64 = 30;
/// Matches older than this never cause a notification, for example after a long recount.
const NEWS_DAYS: i64 = 7;
/// Ratings move a lot in the first games, so a "new peak" only counts afterwards.
const PEAK_MIN_GAMES: i64 = 15;

/// Current time in the format of `matches.ended_at`, so both compare as text.
pub fn now_iso() -> String {
    iso(Utc::now())
}

fn iso(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

// ---------------------------------------------------------------------------
// Service: settings, OpenFront client, limits
// ---------------------------------------------------------------------------

/// Counts events per key in a fixed window. Memory is bounded.
#[derive(Debug)]
pub struct KeyedLimiter {
    window: Duration,
    max: u32,
    hits: Mutex<HashMap<String, (Instant, u32)>>,
}

impl KeyedLimiter {
    const MAX_KEYS: usize = 4096;

    pub fn new(window: Duration, max: u32) -> Self {
        Self {
            window,
            max,
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Count one event. `Err` holds the seconds to wait.
    pub async fn hit(&self, key: &str) -> Result<(), u64> {
        let now = Instant::now();
        let mut hits = self.hits.lock().await;
        if hits.len() >= Self::MAX_KEYS && !hits.contains_key(key) {
            hits.retain(|_, (start, _)| now.duration_since(*start) < self.window);
            if hits.len() >= Self::MAX_KEYS {
                hits.clear();
            }
        }
        let entry = hits.entry(key.to_string()).or_insert((now, 0));
        let elapsed = now.duration_since(entry.0);
        if elapsed >= self.window {
            *entry = (now, 0);
        } else if entry.1 >= self.max {
            return Err((self.window - elapsed).as_secs().max(1));
        }
        entry.1 += 1;
        Ok(())
    }
}

pub struct AccountService {
    /// The site name OpenFront puts in the token (`aud`). `None` turns accounts off.
    audience: Option<String>,
    client: Option<OpenFrontClient>,
    pub sign_ins: KeyedLimiter,
    pub changes: KeyedLimiter,
}

impl AccountService {
    pub fn new(audience: Option<String>, client: Option<OpenFrontClient>) -> Self {
        Self {
            audience: audience
                .map(|a| a.trim().to_ascii_lowercase())
                .filter(|a| !a.is_empty()),
            client,
            sign_ins: KeyedLimiter::new(Duration::from_secs(600), 12),
            changes: KeyedLimiter::new(Duration::from_secs(60), 90),
        }
    }

    pub fn disabled() -> Self {
        Self::new(None, None)
    }

    pub fn from_env() -> Self {
        let Ok(audience) = std::env::var("OPENFRONT_IDENTITY_AUDIENCE") else {
            return Self::disabled();
        };
        let cfg = IngestConfig::from_env();
        let client = OpenFrontClient::with_auth(
            cfg.api_base,
            IDENTITY_MAX_REQ_PER_10S,
            cfg.api_key,
            cfg.user_agent,
        );
        match client {
            Ok(c) => Self::new(Some(audience), Some(c)),
            Err(error) => {
                tracing::error!(%error, "accounts are off: cannot create the OpenFront client");
                Self::disabled()
            }
        }
    }

    /// Site name of the tokens, if accounts are on.
    pub fn audience(&self) -> Option<&str> {
        self.client.as_ref().and(self.audience.as_deref())
    }

    pub fn client(&self) -> Option<&OpenFrontClient> {
        self.client.as_ref()
    }

    /// Where to sign in instead, when this request came in through a mirror domain.
    pub fn sign_in_elsewhere(&self, headers: &HeaderMap) -> Option<String> {
        let audience = self.audience()?;
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let name = if host.starts_with('[') {
            host.split(']').next().unwrap_or("").to_string() + "]"
        } else {
            host.split(':').next().unwrap_or("").to_string()
        };
        let here = name == audience
            || name.is_empty()
            || name == "]"
            || matches!(name.as_str(), "localhost" | "127.0.0.1" | "[::1]");
        (!here).then(|| format!("https://{audience}/me"))
    }
}

// ---------------------------------------------------------------------------
// Identity token
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenProblem {
    NotAToken,
    OtherSite,
    Expired,
}

impl TokenProblem {
    pub fn message(self) -> &'static str {
        match self {
            Self::NotAToken => "That is not an OpenFront link token. Copy the whole token.",
            Self::OtherSite => {
                "This token was made for a different site. Pick this site in OpenFront and generate a new one."
            }
            Self::Expired => {
                "This token has expired. Tokens work for 10 minutes; generate a new one."
            }
        }
    }
}

/// Cheap local check, so text that cannot be valid never costs a request to OpenFront.
/// It proves nothing: only OpenFront's answer does. Returns when the token expires.
pub fn precheck_token(
    token: &str,
    audience: &str,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, TokenProblem> {
    #[derive(Deserialize)]
    struct Claims {
        #[serde(default)]
        typ: String,
        #[serde(default)]
        aud: Value,
        exp: i64,
    }
    let bad = TokenProblem::NotAToken;
    if token.len() > MAX_TOKEN_BYTES || token.split('.').count() != 3 {
        return Err(bad);
    }
    let payload = token.split('.').nth(1).unwrap_or("");
    let bytes = URL_SAFE_NO_PAD.decode(payload).map_err(|_| bad)?;
    let claims: Claims = serde_json::from_slice(&bytes).map_err(|_| bad)?;
    if claims.typ != "identity" {
        return Err(bad);
    }
    let is_ours = |v: &Value| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(audience));
    if !(is_ours(&claims.aud)
        || claims
            .aud
            .as_array()
            .is_some_and(|list| list.iter().any(is_ours)))
    {
        return Err(TokenProblem::OtherSite);
    }
    let exp = DateTime::from_timestamp(claims.exp, 0).ok_or(bad)?;
    if exp <= now {
        return Err(TokenProblem::Expired);
    }
    // Never remember a used token for longer than a day, whatever it claims.
    Ok(exp.min(now + chrono::Duration::days(1)))
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

/// A signed-in request.
#[derive(Debug, Clone)]
pub struct Session {
    pub account_id: i64,
    pub public_id: String,
    pub token_hash: String,
    pub csrf_token: String,
}

fn random_hex() -> Result<String, sqlx::Error> {
    let mut raw = [0u8; 32];
    getrandom::getrandom(&mut raw)
        .map_err(|_| sqlx::Error::Protocol("no randomness available".into()))?;
    Ok(hex::encode(raw))
}

/// The CSRF token follows from the session token, which scripts cannot read.
fn csrf_for(token: &str) -> String {
    sha256_hex(format!("hvn-csrf:{token}").as_bytes())
}

pub fn verify_csrf(headers: &HeaderMap, session: &Session) -> bool {
    headers
        .get(admin::CSRF_HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|given| {
            ct_eq_32(
                &sha256_bytes(given.trim().as_bytes()),
                &sha256_bytes(session.csrf_token.as_bytes()),
            )
        })
}

/// Coarse name such as "Firefox on Windows", so a player recognises their devices.
pub fn device_label(headers: &HeaderMap) -> String {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let pick = |names: &[(&str, &'static str)]| {
        names
            .iter()
            .find(|(needle, _)| ua.contains(needle))
            .map(|(_, name)| *name)
    };
    let browser = pick(&[
        ("Firefox", "Firefox"),
        ("FxiOS", "Firefox"),
        ("Edg", "Edge"),
        ("OPR", "Opera"),
        ("Chrome", "Chrome"),
        ("CriOS", "Chrome"),
        ("Safari", "Safari"),
    ]);
    let system = pick(&[
        ("Android", "Android"),
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Windows", "Windows"),
        ("Mac OS", "Mac"),
        ("Linux", "Linux"),
    ]);
    match (browser, system) {
        (Some(b), Some(s)) => format!("{b} on {s}"),
        (Some(b), None) => b.to_string(),
        _ => "Unknown device".to_string(),
    }
}

fn cookie(name: &str, value: &str, max_age: i64, secure: bool) -> Option<HeaderValue> {
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    ))
    .ok()
}

pub fn session_cookie(token: &str, headers: &HeaderMap) -> Option<HeaderValue> {
    let secure = is_https_request(headers);
    let name = if secure {
        HOST_SESSION_COOKIE
    } else {
        SESSION_COOKIE
    };
    cookie(name, token, SESSION_DAYS * 86_400, secure)
}

pub fn cleared_cookies(headers: &HeaderMap) -> Vec<HeaderValue> {
    let mut out: Vec<_> = cookie(SESSION_COOKIE, "", 0, false).into_iter().collect();
    if is_https_request(headers) {
        out.extend(cookie(HOST_SESSION_COOKIE, "", 0, true));
    }
    out
}

/// What went wrong while finishing a sign-in.
#[derive(Debug)]
pub enum SignInError {
    AlreadyUsed,
    Database(sqlx::Error),
}

impl From<sqlx::Error> for SignInError {
    fn from(e: sqlx::Error) -> Self {
        Self::Database(e)
    }
}

/// Create the account if it is new and start a session. Returns the session token and whether
/// the account is new. Each identity token works once.
pub async fn sign_in(
    pool: &SqlitePool,
    public_id: &str,
    identity_token: &str,
    token_expires: DateTime<Utc>,
    device: &str,
) -> Result<(String, bool), SignInError> {
    let token = random_hex()?;
    let now = Utc::now();
    let mut tx = db::begin_write(pool).await?;
    sqlx::query("DELETE FROM used_identity_tokens WHERE expires_at <= ?1")
        .bind(iso(now))
        .execute(&mut *tx)
        .await?;
    // A token made before the OpenFront account was deleted must not bring the account back.
    let deleted: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM used_identity_tokens WHERE token_hash = ?1)",
    )
    .bind(deletion_mark(public_id))
    .fetch_one(&mut *tx)
    .await?;
    let fresh = sqlx::query(
        "INSERT OR IGNORE INTO used_identity_tokens (token_hash, expires_at) VALUES (?1, ?2)",
    )
    .bind(sha256_hex(identity_token.as_bytes()))
    .bind(iso(token_expires))
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if deleted || !fresh {
        return Err(SignInError::AlreadyUsed);
    }
    let is_new = sqlx::query(
        "INSERT INTO accounts (public_id, created_at, peak_rating)
         VALUES (?1, ?2, (SELECT MAX(h.rating) FROM rating_history h
                          JOIN players p ON p.id = h.player_id WHERE p.external_id = ?1))
         ON CONFLICT (public_id) DO NOTHING",
    )
    .bind(public_id)
    .bind(iso(now))
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    let account_id: i64 = sqlx::query_scalar("SELECT id FROM accounts WHERE public_id = ?1")
        .bind(public_id)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO account_sessions
            (token_hash, account_id, device, created_at, last_seen_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
    )
    .bind(sha256_hex(token.as_bytes()))
    .bind(account_id)
    .bind(device)
    .bind(iso(now))
    .bind(iso(now + chrono::Duration::days(SESSION_DAYS)))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM account_sessions WHERE account_id = ?1 AND token_hash NOT IN (
            SELECT token_hash FROM account_sessions WHERE account_id = ?1
            ORDER BY created_at DESC, token_hash LIMIT ?2)",
    )
    .bind(account_id)
    .bind(MAX_SESSIONS_PER_ACCOUNT)
    .execute(&mut *tx)
    .await?;
    if is_new {
        // Past achievements count, but they are no news.
        grant_achievements(&mut tx, account_id, public_id, false).await?;
    }
    tx.commit().await?;
    Ok((token, is_new))
}

pub async fn session_from_headers(
    pool: &SqlitePool,
    headers: &HeaderMap,
) -> Result<Option<Session>, sqlx::Error> {
    let Some(token) = extract_cookie(headers, HOST_SESSION_COOKIE)
        .or_else(|| extract_cookie(headers, SESSION_COOKIE))
        .filter(|t| t.len() == 64)
    else {
        return Ok(None);
    };
    let token_hash = sha256_hex(token.as_bytes());
    let now = Utc::now();
    let row: Option<(i64, String, String)> = sqlx::query_as(
        "SELECT a.id, a.public_id, s.last_seen_at FROM account_sessions s
         JOIN accounts a ON a.id = s.account_id
         WHERE s.token_hash = ?1 AND s.expires_at > ?2",
    )
    .bind(&token_hash)
    .bind(iso(now))
    .fetch_optional(pool)
    .await?;
    let Some((account_id, public_id, last_seen)) = row else {
        return Ok(None);
    };
    if last_seen < iso(now - chrono::Duration::hours(1)) {
        sqlx::query("UPDATE account_sessions SET last_seen_at = ?1 WHERE token_hash = ?2")
            .bind(iso(now))
            .bind(&token_hash)
            .execute(pool)
            .await?;
    }
    Ok(Some(Session {
        account_id,
        public_id,
        csrf_token: csrf_for(token),
        token_hash,
    }))
}

/// Sign out this device, or every device.
pub async fn sign_out(
    pool: &SqlitePool,
    session: &Session,
    everywhere: bool,
) -> Result<(), sqlx::Error> {
    if everywhere {
        sqlx::query("DELETE FROM account_sessions WHERE account_id = ?1")
            .bind(session.account_id)
            .execute(pool)
            .await?;
    } else {
        sqlx::query("DELETE FROM account_sessions WHERE token_hash = ?1")
            .bind(&session.token_hash)
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// Sign out one other device by the short id shown in the device list.
pub async fn sign_out_device(
    pool: &SqlitePool,
    session: &Session,
    device_id: &str,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "DELETE FROM account_sessions WHERE account_id = ?1 AND substr(token_hash, 1, 16) = ?2",
    )
    .bind(session.account_id)
    .bind(device_id)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

async fn devices(pool: &SqlitePool, session: &Session) -> Result<Vec<Value>, sqlx::Error> {
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT token_hash, device, created_at, last_seen_at FROM account_sessions
         WHERE account_id = ?1 AND expires_at > ?2 ORDER BY last_seen_at DESC",
    )
    .bind(session.account_id)
    .bind(now_iso())
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(hash, device, created, seen)| {
            json!({
                "id": &hash[..16], "device": device, "createdAt": created,
                "lastSeenAt": seen, "current": hash == session.token_hash
            })
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Anonymous mode
// ---------------------------------------------------------------------------

/// The numeric row id would identify a hidden player, so it is not published.
pub fn public_row_id(external_id: &str, id: i64) -> i64 {
    if external_id.starts_with(ALIAS_PREFIX) {
        0
    } else {
        id
    }
}

fn random_text(len: usize) -> Result<String, sqlx::Error> {
    const ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
    let mut raw = vec![0u8; len];
    getrandom::getrandom(&mut raw)
        .map_err(|_| sqlx::Error::Protocol("no randomness available".into()))?;
    Ok(raw
        .iter()
        .map(|b| ALPHABET[usize::from(b % 32)] as char)
        .collect())
}

/// Find a player the public may see: by alias, public id, custom slug or row number. Hidden
/// players are found by their alias only.
pub async fn resolve_public_player(
    pool: &SqlitePool,
    id: &str,
) -> Result<Option<i64>, sqlx::Error> {
    let id = id.strip_prefix('@').unwrap_or(id);
    if id.starts_with(ALIAS_PREFIX) {
        return sqlx::query_scalar(
            "SELECT p.id FROM player_privacy h JOIN players p ON p.external_id = h.public_id
             WHERE h.alias_id = ?1 AND h.anonymous = 1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await;
    }
    sqlx::query_scalar(
        "SELECT p.id FROM players p
         LEFT JOIN accounts a ON a.public_id = p.external_id
         WHERE (p.external_id = ?1 OR a.slug = LOWER(?1) OR (?2 IS NOT NULL AND p.id = ?2))
           AND NOT EXISTS (SELECT 1 FROM player_privacy h
                           WHERE h.public_id = p.external_id AND h.anonymous = 1)
         ORDER BY (p.external_id = ?1) DESC, (a.slug = LOWER(?1)) DESC LIMIT 1",
    )
    .bind(id)
    .bind(id.parse::<i64>().ok())
    .fetch_optional(pool)
    .await
}

/// `public id -> (alias address, alias name)` of every hidden player.
pub async fn hidden_players(
    pool: &SqlitePool,
) -> Result<HashMap<String, (String, String)>, sqlx::Error> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT public_id, alias_id, alias_name FROM player_privacy WHERE anonymous = 1",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(p, a, n)| (p, (a, n))).collect())
}

/// Hide or show a player's name. Names in lists change at once; `apply_label_changes` updates
/// the stored match labels afterwards. Hiding again gives a new alias.
pub async fn set_anonymous(
    pool: &SqlitePool,
    public_id: &str,
    hide: bool,
) -> Result<(), sqlx::Error> {
    if !hide {
        sqlx::query(
            "UPDATE player_privacy SET anonymous = 0, labels_done = 0
             WHERE public_id = ?1 AND anonymous = 1",
        )
        .bind(public_id)
        .execute(pool)
        .await?;
        return Ok(());
    }
    let alias_id = format!("{ALIAS_PREFIX}{}", random_text(12)?.to_ascii_lowercase());
    let alias_name = format!("Anonymous {}", random_text(4)?);
    sqlx::query(
        "INSERT INTO player_privacy (public_id, alias_id, alias_name, created_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (public_id) DO UPDATE SET
            alias_id = excluded.alias_id, alias_name = excluded.alias_name,
            anonymous = 1, labels_done = 0, created_at = excluded.created_at
         WHERE player_privacy.anonymous = 0",
    )
    .bind(public_id)
    .bind(alias_id)
    .bind(alias_name)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(())
}

/// Keep the public label of one match free of hidden names. Call it in the transaction that
/// stores the match.
pub async fn refresh_match_label(
    conn: &mut SqliteConnection,
    parsed: &ParsedMatch,
) -> Result<(), sqlx::Error> {
    // Labels name only the first participant.
    let alias: Option<String> = match parsed.participants.first() {
        Some(top) => {
            sqlx::query_scalar(
                "SELECT alias_name FROM player_privacy WHERE public_id = ?1 AND anonymous = 1",
            )
            .bind(&top.external_id)
            .fetch_optional(&mut *conn)
            .await?
        }
        None => None,
    };
    let Some(alias) = alias else {
        sqlx::query("DELETE FROM match_label_overrides WHERE game_id = ?1")
            .bind(&parsed.external_id)
            .execute(&mut *conn)
            .await?;
        return Ok(());
    };
    let mut participants = parsed.participants.clone();
    participants[0].handle = alias;
    participants[0].clan_tag = None;
    let (winner, runner_up) =
        openfront::match_labels(&participants, parsed.humans_won, &parsed.difficulty);
    sqlx::query(
        "INSERT INTO match_label_overrides (game_id, winner_label, runner_up_label)
         VALUES (?1, ?2, ?3)
         ON CONFLICT (game_id) DO UPDATE SET
            winner_label = excluded.winner_label, runner_up_label = excluded.runner_up_label",
    )
    .bind(&parsed.external_id)
    .bind(winner)
    .bind(runner_up)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Update the match labels of players who changed anonymous mode. Safe to repeat: unfinished
/// work is picked up again after a restart. Returns whether anything changed.
pub async fn apply_label_changes(pool: &SqlitePool) -> Result<bool, sqlx::Error> {
    let waiting: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT public_id, alias_id, anonymous FROM player_privacy WHERE labels_done = 0",
    )
    .fetch_all(pool)
    .await?;
    for (public_id, alias_id, anonymous) in &waiting {
        let ids =
            db::matches_naming_players(pool, std::slice::from_ref(public_id), 0, i64::MAX).await?;
        for chunk in ids.chunks(25) {
            let mut qb = QueryBuilder::<Sqlite>::new("SELECT raw_json FROM matches WHERE id IN (");
            let mut sep = qb.separated(", ");
            for id in chunk {
                sep.push_bind(*id);
            }
            sep.push_unseparated(")");
            let raws: Vec<String> = qb.build_query_scalar().fetch_all(pool).await?;
            let parsed: Vec<ParsedMatch> = tokio::task::spawn_blocking(move || {
                raws.iter()
                    .filter_map(|raw| openfront::parse_game_detail(raw, None).ok())
                    .collect()
            })
            .await
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
            // Short transactions, so matches keep being stored meanwhile.
            let mut tx = db::begin_write(pool).await?;
            for m in &parsed {
                refresh_match_label(&mut tx, m).await?;
            }
            tx.commit().await?;
        }
        // Does nothing if the player switched again in the meantime.
        sqlx::query(
            "UPDATE player_privacy SET labels_done = 1
             WHERE public_id = ?1 AND alias_id = ?2 AND anonymous = ?3",
        )
        .bind(public_id)
        .bind(alias_id)
        .bind(anonymous)
        .execute(pool)
        .await?;
    }
    sqlx::query("DELETE FROM player_privacy WHERE anonymous = 0 AND labels_done = 1")
        .execute(pool)
        .await?;
    Ok(!waiting.is_empty())
}

// ---------------------------------------------------------------------------
// Deletion
// ---------------------------------------------------------------------------

fn deletion_mark(public_id: &str) -> String {
    sha256_hex(format!("deleted:{public_id}").as_bytes())
}

/// Remove every trace of players who deleted their OpenFront account.
pub async fn purge_players(
    conn: &mut SqliteConnection,
    public_ids: &[String],
) -> Result<u64, sqlx::Error> {
    let mut accounts = 0;
    let until = iso(Utc::now() + chrono::Duration::minutes(15));
    for id in public_ids {
        let alias: Option<String> =
            sqlx::query_scalar("SELECT alias_id FROM player_privacy WHERE public_id = ?1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?;
        for star in [Some(id.clone()), alias].into_iter().flatten() {
            sqlx::query("DELETE FROM account_stars WHERE target = ?1")
                .bind(format!("p:{star}"))
                .execute(&mut *conn)
                .await?;
        }
        for table in [
            "account_follows",
            "account_notifications",
            "player_privacy",
            "accounts",
        ] {
            let done = sqlx::query(&format!("DELETE FROM {table} WHERE public_id = ?1"))
                .bind(id)
                .execute(&mut *conn)
                .await?;
            if table == "accounts" && done.rows_affected() > 0 {
                accounts += done.rows_affected();
                // Blocks identity tokens made just before the deletion (they last 10 minutes).
                sqlx::query(
                    "INSERT OR REPLACE INTO used_identity_tokens (token_hash, expires_at)
                     VALUES (?1, ?2)",
                )
                .bind(deletion_mark(id))
                .bind(&until)
                .execute(&mut *conn)
                .await?;
            }
        }
    }
    Ok(accounts)
}

/// Delete a Helios account. The public rating stays, as for any player without an account.
pub async fn delete_account(
    pool: &SqlitePool,
    session: &Session,
    keep_hidden: bool,
) -> Result<(), sqlx::Error> {
    if !keep_hidden {
        set_anonymous(pool, &session.public_id, false).await?;
    }
    sqlx::query("DELETE FROM accounts WHERE id = ?1")
        .bind(session.account_id)
        .execute(pool)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Settings, profile, stars
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// `"dark"`, `"light"` or nothing (the site's default).
    pub theme: Option<String>,
    pub background: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SettingsUpdate {
    pub share_badge: Option<bool>,
    pub share_profile: Option<bool>,
    pub share_achievements: Option<bool>,
    pub share_follows: Option<bool>,
    pub muted: Option<Vec<String>>,
    pub prefs: Option<Prefs>,
}

pub async fn update_settings(
    pool: &SqlitePool,
    account_id: i64,
    s: SettingsUpdate,
) -> Result<(), sqlx::Error> {
    let muted = s.muted.map(|list| {
        let known: Vec<&str> = NOTIFICATION_KINDS
            .into_iter()
            .filter(|k| list.iter().any(|m| m == k))
            .collect();
        json!(known).to_string()
    });
    let prefs = s.prefs.map(|mut p| {
        p.theme = p.theme.filter(|t| t == "dark" || t == "light");
        json!(p).to_string()
    });
    sqlx::query(
        "UPDATE accounts SET
            share_badge = COALESCE(?2, share_badge),
            share_profile = COALESCE(?3, share_profile),
            share_achievements = COALESCE(?4, share_achievements),
            share_follows = COALESCE(?5, share_follows),
            muted = COALESCE(?6, muted),
            prefs = COALESCE(?7, prefs)
         WHERE id = ?1",
    )
    .bind(account_id)
    .bind(s.share_badge)
    .bind(s.share_profile)
    .bind(s.share_achievements)
    .bind(s.share_follows)
    .bind(muted)
    .bind(prefs)
    .execute(pool)
    .await?;
    Ok(())
}

/// Plain single-line text. Refuses links, because a bio is public.
pub fn clean_bio(raw: &str) -> Result<String, &'static str> {
    let visible: String = raw
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| {
            !c.is_control()
                && !matches!(*c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{ad}')
        })
        .collect();
    let bio = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    if bio.chars().count() > MAX_BIO_CHARS {
        return Err("The bio can have up to 160 characters.");
    }
    let is_link = |word: &str| {
        let w = word.to_ascii_lowercase();
        w.contains("://")
            || w.starts_with("www.")
            || w.split('/').next().is_some_and(|host| {
                let host = host.trim_matches(|c: char| !c.is_alphanumeric());
                host.rsplit_once('.').is_some_and(|(name, end)| {
                    name.chars().last().is_some_and(char::is_alphanumeric)
                        && end.len() >= 2
                        && end.chars().all(|c| c.is_ascii_alphabetic())
                })
            })
    };
    if bio.split(' ').any(is_link) {
        return Err("Links are not allowed in the bio.");
    }
    Ok(bio)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LinkInput {
    pub site: String,
    pub handle: String,
}

/// Normalize and validate a custom Helios profile slug (`/u/<slug>`).
pub fn clean_slug(raw: Option<&str>) -> Result<Option<String>, &'static str> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let s = raw.trim();
    let s = s
        .get(..3)
        .filter(|p| p.eq_ignore_ascii_case("/u/"))
        .map(|_| &s[3..])
        .or_else(|| s.strip_prefix('@'))
        .unwrap_or(s)
        .trim()
        .to_ascii_lowercase();
    if s.is_empty() {
        return Ok(None);
    }
    let len = s.chars().count();
    if !(3..=24).contains(&len) {
        return Err("Helios profile links must be 3 to 24 characters.");
    }
    let bytes = s.as_bytes();
    let valid_chars = bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_');
    let starts_ok = bytes.first().is_some_and(u8::is_ascii_lowercase);
    let ends_ok = bytes
        .last()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if !valid_chars || !starts_ok || !ends_ok || s.contains("--") || s.contains("__") {
        return Err(
            "Helios profile links must start with a letter, end with a letter or number, and use only letters, numbers, - or _ without -- or __.",
        );
    }
    if s.starts_with(ALIAS_PREFIX) || RESERVED_SLUGS.contains(&s.as_str()) {
        return Err("That Helios profile link is reserved.");
    }
    Ok(Some(s))
}

fn clean_link_entry(site: &str, raw_handle: &str) -> Result<(&'static str, String), &'static str> {
    let site = site.trim().to_ascii_lowercase();
    let h = raw_handle.trim();
    match site.as_str() {
        "youtube" => {
            let h = h.strip_prefix('@').unwrap_or(h);
            let ok = (3..=30).contains(&h.len())
                && !h.contains("..")
                && h.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
            if !ok {
                return Err("Invalid YouTube handle.");
            }
            Ok(("youtube", h.to_string()))
        }
        "twitch" => {
            let ok = (4..=25).contains(&h.len())
                && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !ok {
                return Err("Invalid Twitch handle.");
            }
            Ok(("twitch", h.to_string()))
        }
        "github" => {
            let bytes = h.as_bytes();
            let ok = (1..=39).contains(&h.len())
                && !h.contains("--")
                && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
                && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'-');
            if !ok {
                return Err("Invalid GitHub handle.");
            }
            Ok(("github", h.to_string()))
        }
        "x" => {
            let h = h.strip_prefix('@').unwrap_or(h);
            let ok = (1..=15).contains(&h.len())
                && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !ok {
                return Err("Invalid X handle.");
            }
            Ok(("x", h.to_string()))
        }
        "discord" => {
            if h.contains("://") {
                return Err("Enter only the Discord invite code (not a full URL).");
            }
            let h = h
                .get(..11)
                .filter(|p| p.eq_ignore_ascii_case("discord.gg/"))
                .map(|_| &h[11..])
                .unwrap_or(h);
            let ok = (2..=32).contains(&h.len())
                && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
            if !ok {
                return Err("Invalid Discord invite code.");
            }
            Ok(("discord", h.to_string()))
        }
        _ => Err("Unsupported profile link site."),
    }
}

fn clean_links(items: Vec<LinkInput>) -> Result<Vec<LinkInput>, &'static str> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        if item.handle.trim().is_empty() {
            continue;
        }
        let (site, handle) = clean_link_entry(&item.site, &item.handle)?;
        if !seen.insert(site) {
            return Err("You can only add one link per site.");
        }
        if out.len() >= MAX_LINKS {
            return Err("You can add up to 3 profile links.");
        }
        out.push(LinkInput {
            site: site.to_string(),
            handle,
        });
    }
    Ok(out)
}

/// Build safe, allowlisted external profile link objects server-side from stored site/handle pairs.
pub fn expand_links(raw: &str) -> Vec<Value> {
    let items: Vec<LinkInput> = serde_json::from_str(raw).unwrap_or_default();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        let Ok((site, handle)) = clean_link_entry(&item.site, &item.handle) else {
            continue;
        };
        if !seen.insert(site) || out.len() >= MAX_LINKS {
            continue;
        }
        let (label, display, url) = match site {
            "youtube" => (
                "YouTube",
                format!("@{handle}"),
                format!("https://www.youtube.com/@{handle}"),
            ),
            "twitch" => (
                "Twitch",
                handle.clone(),
                format!("https://www.twitch.tv/{handle}"),
            ),
            "github" => (
                "GitHub",
                handle.clone(),
                format!("https://github.com/{handle}"),
            ),
            "x" => ("X", format!("@{handle}"), format!("https://x.com/{handle}")),
            "discord" => (
                "Discord",
                format!("discord.gg/{handle}"),
                format!("https://discord.gg/{handle}"),
            ),
            _ => continue,
        };
        out.push(json!({
            "site": site,
            "label": label,
            "handle": handle,
            "display": display,
            "url": url
        }));
    }
    out
}

#[derive(Debug, Deserialize)]
pub struct ProfileUpdate {
    pub bio: String,
    pub accent: String,
    #[serde(default)]
    pub pins: Vec<String>,
    #[serde(default)]
    pub badges: Vec<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub links: Vec<LinkInput>,
}

/// Save the public profile. The outer error is the database, the inner one is for the player.
pub async fn update_profile(
    pool: &SqlitePool,
    session: &Session,
    update: ProfileUpdate,
) -> Result<Result<(), &'static str>, sqlx::Error> {
    let bio = match clean_bio(&update.bio) {
        Ok(b) => b,
        Err(e) => return Ok(Err(e)),
    };
    if !ACCENTS.contains(&update.accent.as_str()) {
        return Ok(Err("Unknown accent colour."));
    }
    let slug = match clean_slug(update.slug.as_deref()) {
        Ok(s) => s,
        Err(e) => return Ok(Err(e)),
    };
    let links = match clean_links(update.links) {
        Ok(l) => l,
        Err(e) => return Ok(Err(e)),
    };
    let mut pins: Vec<String> = Vec::new();
    for pin in update.pins {
        if !pins.contains(&pin) {
            pins.push(pin);
        }
    }
    if pins.len() > MAX_PINS {
        return Ok(Err("You can pin up to 3 matches."));
    }
    let mut badges: Vec<String> = Vec::new();
    for badge in update.badges {
        if !badges.contains(&badge) {
            badges.push(badge);
        }
    }
    if badges.len() > MAX_BADGES {
        return Ok(Err("You can feature up to 3 badges."));
    }

    let mut tx = db::begin_write(pool).await?;
    if let Some(s) = &slug {
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM accounts WHERE slug = ?1 AND id <> ?2)",
        )
        .bind(s)
        .bind(session.account_id)
        .fetch_one(&mut *tx)
        .await?;
        if taken {
            return Ok(Err("That Helios profile link is already taken."));
        }
        let reserved_id: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM players WHERE LOWER(external_id) = ?1 AND external_id <> ?2)",
        )
        .bind(s)
        .bind(&session.public_id)
        .fetch_one(&mut *tx)
        .await?;
        if reserved_id {
            return Ok(Err("That Helios profile link is reserved."));
        }
    }
    for pin in &pins {
        let played: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM matches m
                JOIN match_participants mp ON mp.match_id = m.id
                JOIN players p ON p.id = mp.player_id
                WHERE m.external_id = ?1 AND p.external_id = ?2)",
        )
        .bind(pin)
        .bind(&session.public_id)
        .fetch_one(&mut *tx)
        .await?;
        if !played {
            return Ok(Err("You can only pin rated matches you played."));
        }
    }
    for badge in &badges {
        let earned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM account_achievements
                WHERE account_id = ?1 AND key = ?2)",
        )
        .bind(session.account_id)
        .bind(badge)
        .fetch_one(&mut *tx)
        .await?;
        if !earned {
            return Ok(Err("You can only feature badges you have earned."));
        }
    }
    let links_json = json!(links).to_string();
    let now = now_iso();
    let saved = sqlx::query(
        "UPDATE accounts SET
            bio_updated_at = CASE WHEN bio = ?2 THEN bio_updated_at ELSE ?8 END,
            links_updated_at = CASE WHEN links = ?6 AND slug IS ?7 THEN links_updated_at ELSE ?8 END,
            bio = ?2, accent = ?3, pins = ?4, badges = ?5, links = ?6, slug = ?7
         WHERE id = ?1 AND profile_locked = 0",
    )
    .bind(session.account_id)
    .bind(bio)
    .bind(update.accent)
    .bind(json!(pins).to_string())
    .bind(json!(badges).to_string())
    .bind(links_json)
    .bind(slug)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    if saved.rows_affected() == 0 {
        return Ok(Err("An admin has locked this profile."));
    }
    tx.commit().await?;
    Ok(Ok(()))
}

fn is_star(target: &str) -> bool {
    target
        .strip_prefix("p:")
        .or_else(|| target.strip_prefix("n:"))
        .is_some_and(|id| {
            (1..=64).contains(&id.len()) && !id.chars().any(|c| c.is_control() || c == ',')
        })
}

/// Add and remove stars. Sending changes instead of the whole list keeps two devices in step.
pub async fn change_stars(
    pool: &SqlitePool,
    account_id: i64,
    add: &[String],
    remove: &[String],
) -> Result<(), sqlx::Error> {
    let mut tx = db::begin_write(pool).await?;
    for target in remove.iter().take(MAX_STARS as usize) {
        sqlx::query("DELETE FROM account_stars WHERE account_id = ?1 AND target = ?2")
            .bind(account_id)
            .bind(target)
            .execute(&mut *tx)
            .await?;
    }
    for target in add.iter().filter(|t| is_star(t)).take(MAX_STARS as usize) {
        sqlx::query(
            "INSERT OR IGNORE INTO account_stars (account_id, target)
             SELECT ?1, ?2 WHERE (SELECT COUNT(*) FROM account_stars WHERE account_id = ?1) < ?3",
        )
        .bind(account_id)
        .bind(target)
        .bind(MAX_STARS)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

// ---------------------------------------------------------------------------
// Goal and follows
// ---------------------------------------------------------------------------

async fn current_rating(pool: &SqlitePool, public_id: &str) -> Result<Option<f64>, sqlx::Error> {
    sqlx::query_scalar("SELECT rating FROM players WHERE external_id = ?1")
        .bind(public_id)
        .fetch_optional(pool)
        .await
}

pub async fn set_goal(
    pool: &SqlitePool,
    session: &Session,
    target: f64,
) -> Result<Result<(), &'static str>, sqlx::Error> {
    let Some(rating) = current_rating(pool, &session.public_id).await? else {
        return Ok(Err("Play a rated match first, then set a goal."));
    };
    let target = target.round();
    if !target.is_finite() || target > 5000.0 || target <= rating {
        return Ok(Err("The goal must be above your current rating."));
    }
    sqlx::query(
        "INSERT INTO account_goals (account_id, target, start_rating, created_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (account_id) DO UPDATE SET target = excluded.target,
            start_rating = excluded.start_rating, created_at = excluded.created_at,
            reached_at = NULL",
    )
    .bind(session.account_id)
    .bind(target)
    .bind(rating)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(Ok(()))
}

pub async fn clear_goal(pool: &SqlitePool, account_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM account_goals WHERE account_id = ?1")
        .bind(account_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn follow(
    pool: &SqlitePool,
    session: &Session,
    id: &str,
) -> Result<Result<(), &'static str>, sqlx::Error> {
    if id.strip_prefix('@').unwrap_or(id).starts_with(ALIAS_PREFIX) {
        return Ok(Err("Anonymous players cannot be followed."));
    }
    let Some(row_id) = resolve_public_player(pool, id).await? else {
        return Ok(Err("Player not found."));
    };
    let (public_id, rating): (String, f64) =
        sqlx::query_as("SELECT external_id, rating FROM players WHERE id = ?1")
            .bind(row_id)
            .fetch_one(pool)
            .await?;
    if public_id == session.public_id {
        return Ok(Err("You cannot follow yourself."));
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM account_follows WHERE account_id = ?1")
            .bind(session.account_id)
            .fetch_one(pool)
            .await?;
    if count >= MAX_FOLLOWS {
        return Ok(Err("You can follow up to 100 players."));
    }
    let mine = current_rating(pool, &session.public_id).await?;
    sqlx::query(
        "INSERT OR IGNORE INTO account_follows (account_id, public_id, was_ahead, created_at)
         VALUES (?1, ?2, ?3, ?4)",
    )
    .bind(session.account_id)
    .bind(public_id)
    .bind(mine.is_some_and(|m| m > rating))
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(Ok(()))
}

pub async fn unfollow(
    pool: &SqlitePool,
    account_id: i64,
    public_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM account_follows WHERE account_id = ?1 AND public_id = ?2")
        .bind(account_id)
        .bind(public_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Followed players who are visible right now, best first.
async fn visible_follows(pool: &SqlitePool, account_id: i64) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT p.external_id, p.handle, p.clan_tag, p.rating, p.last_delta
         FROM account_follows f JOIN players p ON p.external_id = f.public_id
         WHERE f.account_id = ?1
           AND NOT EXISTS (SELECT 1 FROM player_privacy h
                           WHERE h.public_id = f.public_id AND h.anonymous = 1)
         ORDER BY p.rating DESC",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            json!({
                "externalId": r.get::<String, _>("external_id"),
                "name": r.get::<String, _>("handle"),
                "clanTag": r.get::<Option<String>, _>("clan_tag"),
                "rating": r.get::<f64, _>("rating"),
                "delta": r.get::<f64, _>("last_delta")
            })
        })
        .collect())
}

async fn feed(pool: &SqlitePool, account_id: i64) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT p.external_id, p.handle, m.external_id AS game_id, m.map, m.difficulty, mp.won,
                mp.delta, m.ended_at
         FROM account_follows f
         JOIN players p ON p.external_id = f.public_id
         JOIN match_participants mp ON mp.player_id = p.id
         JOIN matches m ON m.id = mp.match_id
         WHERE f.account_id = ?1
           AND NOT EXISTS (SELECT 1 FROM player_privacy h
                           WHERE h.public_id = f.public_id AND h.anonymous = 1)
         ORDER BY m.ended_at DESC, p.external_id LIMIT 20",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            json!({
                "externalId": r.get::<String, _>("external_id"),
                "name": r.get::<String, _>("handle"),
                "gameId": r.get::<String, _>("game_id"),
                "map": r.get::<String, _>("map"),
                "difficulty": r.get::<String, _>("difficulty"),
                "won": r.get::<bool, _>("won"),
                "delta": r.get::<f64, _>("delta"),
                "endedAt": r.get::<String, _>("ended_at")
            })
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Achievements
// ---------------------------------------------------------------------------

struct Achievement {
    key: &'static str,
    title: &'static str,
    detail: &'static str,
    icon: &'static str,
    rarity: &'static str,
    goal: f64,
    value: fn(&PlayerFeats) -> f64,
}

#[derive(Debug, Default)]
struct PlayerFeats {
    games: i64,
    wins: i64,
    best_streak: i64,
    peak: f64,
    hardest_wins: i64,
    distinct_maps_won: i64,
    nations_conquered: f64,
    naval_score: i64,
    troops_donated: i64,
    ally_gold: i64,
    sams_teammate: i64,
    clean_wins: i64,
    /// Best place on any role ladder.
    role_rank: Option<i64>,
}

const ACHIEVEMENTS: [Achievement; 25] = [
    Achievement {
        key: "matches-10",
        title: "Enlisted",
        detail: "Play 10 rated matches",
        icon: "military_tech",
        rarity: "common",
        goal: 10.0,
        value: |f| f.games as f64,
    },
    Achievement {
        key: "matches-50",
        title: "Veteran",
        detail: "Play 50 rated matches",
        icon: "military_tech",
        rarity: "rare",
        goal: 50.0,
        value: |f| f.games as f64,
    },
    Achievement {
        key: "matches-250",
        title: "Old Guard",
        detail: "Play 250 rated matches",
        icon: "military_tech",
        rarity: "epic",
        goal: 250.0,
        value: |f| f.games as f64,
    },
    Achievement {
        key: "streak-5",
        title: "On a Roll",
        detail: "Win 5 rated matches in a row",
        icon: "local_fire_department",
        rarity: "common",
        goal: 5.0,
        value: |f| f.best_streak as f64,
    },
    Achievement {
        key: "streak-10",
        title: "Unstoppable",
        detail: "Win 10 rated matches in a row",
        icon: "local_fire_department",
        rarity: "rare",
        goal: 10.0,
        value: |f| f.best_streak as f64,
    },
    Achievement {
        key: "tier-a",
        title: "A Tier",
        detail: "Reach a rating of 1150",
        icon: "trending_up",
        rarity: "common",
        goal: 1150.0,
        value: |f| f.peak,
    },
    Achievement {
        key: "tier-s",
        title: "S Tier",
        detail: "Reach a rating of 1400",
        icon: "trending_up",
        rarity: "rare",
        goal: 1400.0,
        value: |f| f.peak,
    },
    Achievement {
        key: "impossible-win",
        title: "Did the Impossible",
        detail: "Win a rated match on Impossible",
        icon: "bolt",
        rarity: "mythic",
        goal: 1.0,
        value: |f| f.hardest_wins as f64,
    },
    Achievement {
        key: "role-100",
        title: "Specialist",
        detail: "Enter the top 100 of a role",
        icon: "workspace_premium",
        rarity: "rare",
        goal: 1.0,
        value: |f| f64::from(u8::from(f.role_rank.is_some_and(|r| r <= 100))),
    },
    Achievement {
        key: "matches-1000",
        title: "Centurion of Helios",
        detail: "Play 1,000 rated matches",
        icon: "workspace_premium",
        rarity: "mythic",
        goal: 1000.0,
        value: |f| f.games as f64,
    },
    Achievement {
        key: "wins-100",
        title: "Hundred Victories",
        detail: "Win 100 rated matches",
        icon: "emoji_events",
        rarity: "epic",
        goal: 100.0,
        value: |f| f.wins as f64,
    },
    Achievement {
        key: "rating-1800",
        title: "Grandmaster",
        detail: "Reach a rating of 1800",
        icon: "auto_awesome",
        rarity: "epic",
        goal: 1800.0,
        value: |f| f.peak,
    },
    Achievement {
        key: "rating-2200",
        title: "Titan",
        detail: "Reach a rating of 2200",
        icon: "diamond",
        rarity: "legendary",
        goal: 2200.0,
        value: |f| f.peak,
    },
    Achievement {
        key: "rating-2600",
        title: "Apex",
        detail: "Reach a rating of 2600",
        icon: "stars",
        rarity: "mythic",
        goal: 2600.0,
        value: |f| f.peak,
    },
    Achievement {
        key: "maps-10",
        title: "Cartographer",
        detail: "Win rated matches on 10 different maps",
        icon: "map",
        rarity: "common",
        goal: 10.0,
        value: |f| f.distinct_maps_won as f64,
    },
    Achievement {
        key: "maps-30",
        title: "Globetrotter",
        detail: "Win rated matches on 30 different maps",
        icon: "public",
        rarity: "rare",
        goal: 30.0,
        value: |f| f.distinct_maps_won as f64,
    },
    Achievement {
        key: "maps-60",
        title: "World Conqueror",
        detail: "Win rated matches on 60 different maps",
        icon: "travel_explore",
        rarity: "legendary",
        goal: 60.0,
        value: |f| f.distinct_maps_won as f64,
    },
    Achievement {
        key: "nations-25",
        title: "Nation Breaker",
        detail: "Conquer 25 nations across verified rated matches",
        icon: "swords",
        rarity: "rare",
        goal: 25.0,
        value: |f| f.nations_conquered,
    },
    Achievement {
        key: "nations-150",
        title: "Empire Ender",
        detail: "Conquer 150 nations across verified rated matches",
        icon: "swords",
        rarity: "legendary",
        goal: 150.0,
        value: |f| f.nations_conquered,
    },
    Achievement {
        key: "naval-100",
        title: "Sea Lord",
        detail: "Reach 100 naval denial and warship score across verified rated matches",
        icon: "directions_boat",
        rarity: "epic",
        goal: 100.0,
        value: |f| f.naval_score as f64,
    },
    Achievement {
        key: "troops-donated-5m",
        title: "Supply Line",
        detail: "Send 5,000,000 quality troops to teammates",
        icon: "volunteer_activism",
        rarity: "rare",
        goal: 5_000_000.0,
        value: |f| f.troops_donated as f64,
    },
    Achievement {
        key: "ally-gold-5m",
        title: "Rail Baron",
        detail: "Generate 5,000,000 allied rail and trade gold",
        icon: "train",
        rarity: "epic",
        goal: 5_000_000.0,
        value: |f| f.ally_gold as f64,
    },
    Achievement {
        key: "sams-25",
        title: "Iron Dome",
        detail: "Intercept 25 nation bombs aimed at teammates",
        icon: "shield",
        rarity: "epic",
        goal: 25.0,
        value: |f| f.sams_teammate as f64,
    },
    Achievement {
        key: "clean-wins-25",
        title: "Sworn Ally",
        detail: "Win 25 verified rated matches with zero broken alliances",
        icon: "handshake",
        rarity: "rare",
        goal: 25.0,
        value: |f| f.clean_wins as f64,
    },
    Achievement {
        key: "role-10",
        title: "Vanguard",
        detail: "Enter the top 10 of a role ladder",
        icon: "military_tech",
        rarity: "legendary",
        goal: 1.0,
        value: |f| f64::from(u8::from(f.role_rank.is_some_and(|r| r <= 10))),
    },
];

async fn player_feats(
    conn: &mut SqliteConnection,
    public_id: &str,
) -> Result<PlayerFeats, sqlx::Error> {
    let player: Option<(i64, i64)> =
        sqlx::query_as("SELECT id, games_played FROM players WHERE external_id = ?1")
            .bind(public_id)
            .fetch_optional(&mut *conn)
            .await?;
    let Some((id, games)) = player else {
        return Ok(PlayerFeats::default());
    };
    let results: Vec<(bool, String, String)> = sqlx::query_as(
        "SELECT mp.won, m.difficulty, m.map FROM match_participants mp
         JOIN matches m ON m.id = mp.match_id
         WHERE mp.player_id = ?1 ORDER BY m.started_at, m.external_id",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    let (mut wins, mut streak, mut best_streak, mut hardest_wins) = (0, 0, 0, 0);
    let mut maps_won = HashSet::new();
    for (won, difficulty, map) in results {
        if won {
            wins += 1;
            streak += 1;
            let trimmed = map.trim();
            if !trimmed.is_empty() {
                maps_won.insert(trimmed.to_ascii_lowercase());
            }
            if difficulty.eq_ignore_ascii_case("Impossible") {
                hardest_wins += 1;
            }
        } else {
            streak = 0;
        }
        best_streak = best_streak.max(streak);
    }
    let peak: Option<f64> =
        sqlx::query_scalar("SELECT MAX(rating) FROM rating_history WHERE player_id = ?1")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
    let role_rank: Option<i64> = sqlx::query_scalar(
        "SELECT MIN(1 + (SELECT COUNT(*) FROM role_ladders o
                         WHERE o.role = r.role AND o.rating > r.rating))
         FROM role_ladders r WHERE r.player_id = ?1",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    let (nations_milli, naval_score, troops_donated, ally_gold, sams_teammate, clean_wins): (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = sqlx::query_as(
        "SELECT
            COALESCE(SUM(MAX(pf.nation_kills_milli, 0) + MAX(pf.nation_spawnkills_milli, 0)), 0),
            COALESCE(SUM(MAX(pf.naval_denial, 0) + MAX(pf.warship_effectiveness, 0)), 0),
            COALESCE(SUM(MAX(pf.troops_sent_qual, 0)), 0),
            COALESCE(SUM(MAX(pf.allied_rail_gold, 0) + MAX(pf.allied_trade_gold, 0)), 0),
            COALESCE(SUM(MAX(pf.sams_teammate, 0)), 0),
            COALESCE(SUM(CASE WHEN mp.won = 1 AND pf.betrayals = 0 THEN 1 ELSE 0 END), 0)
         FROM player_features pf
         JOIN matches m ON m.external_id = pf.game_id
         JOIN match_participants mp ON mp.match_id = m.id AND mp.player_id = ?1
         WHERE (pf.public_id = ?2 OR (pf.public_id IS NULL AND pf.player_id = ?1))
           AND pf.telemetry_ver >= 3
           AND m.telemetry_status = 'verified'
           AND pf.is_afk = 0",
    )
    .bind(id)
    .bind(public_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(PlayerFeats {
        games,
        wins,
        best_streak,
        peak: peak.unwrap_or(0.0),
        hardest_wins,
        distinct_maps_won: maps_won.len() as i64,
        nations_conquered: nations_milli as f64 / 1000.0,
        naval_score,
        troops_donated,
        ally_gold,
        sams_teammate,
        clean_wins,
        role_rank,
    })
}

/// Store newly earned achievements. They stay, even if a recount changes the numbers.
async fn grant_achievements(
    conn: &mut SqliteConnection,
    account_id: i64,
    public_id: &str,
    notify: bool,
) -> Result<(), sqlx::Error> {
    let feats = player_feats(&mut *conn, public_id).await?;
    let now = now_iso();
    for a in ACHIEVEMENTS.iter().filter(|a| (a.value)(&feats) >= a.goal) {
        let new = sqlx::query(
            "INSERT OR IGNORE INTO account_achievements (account_id, key, earned_at)
             VALUES (?1, ?2, ?3)",
        )
        .bind(account_id)
        .bind(a.key)
        .bind(&now)
        .execute(&mut *conn)
        .await?
        .rows_affected()
            == 1;
        if new && notify {
            add_notification(
                &mut *conn,
                account_id,
                "achievement",
                a.key,
                None,
                Some(a.key),
            )
            .await?;
        }
    }
    Ok(())
}

async fn achievements(pool: &SqlitePool, session: &Session) -> Result<Vec<Value>, sqlx::Error> {
    let earned: HashMap<String, String> =
        sqlx::query_as("SELECT key, earned_at FROM account_achievements WHERE account_id = ?1")
            .bind(session.account_id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    let feats = player_feats(&mut *pool.acquire().await?, &session.public_id).await?;
    Ok(ACHIEVEMENTS
        .iter()
        .map(|a| {
            json!({
                "key": a.key, "title": a.title, "detail": a.detail, "icon": a.icon,
                "rarity": a.rarity,
                "goal": a.goal, "value": (a.value)(&feats).min(a.goal),
                "earnedAt": earned.get(a.key)
            })
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

async fn add_notification(
    conn: &mut SqliteConnection,
    account_id: i64,
    kind: &str,
    dedupe: &str,
    public_id: Option<&str>,
    detail: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT OR IGNORE INTO account_notifications
            (account_id, kind, dedupe, public_id, detail, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )
    .bind(account_id)
    .bind(kind)
    .bind(dedupe)
    .bind(public_id)
    .bind(detail)
    .bind(now_iso())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Compare accounts with the latest results and write notifications. Unique keys make it safe to
/// run twice, for example while two versions of the server overlap during a deploy.
pub async fn sweep(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let now = Utc::now();
    let news_from = iso(now - chrono::Duration::days(NEWS_DAYS));
    let today = now.format("%Y-%m-%d").to_string();
    let mut tx = db::begin_write(pool).await?;

    let changed: Vec<i64> = sqlx::query_scalar(
        "INSERT OR IGNORE INTO account_notifications (account_id, kind, dedupe, game_id, created_at)
         SELECT a.id, 'match', m.external_id, m.external_id, ?1
         FROM accounts a
         JOIN players p ON p.external_id = a.public_id
         JOIN match_participants mp ON mp.player_id = p.id
         JOIN matches m ON m.id = mp.match_id
         WHERE m.ended_at >= a.created_at AND m.ended_at >= ?2
         ORDER BY m.ended_at
         RETURNING account_id",
    )
    .bind(iso(now))
    .bind(&news_from)
    .fetch_all(&mut *tx)
    .await?;
    let mut changed: Vec<i64> = changed;
    changed.sort_unstable();
    changed.dedup();

    for account_id in changed {
        let row = sqlx::query(
            "SELECT a.public_id, a.peak_rating, p.rating, p.games_played,
                    g.target AS goal, g.reached_at
             FROM accounts a JOIN players p ON p.external_id = a.public_id
             LEFT JOIN account_goals g ON g.account_id = a.id
             WHERE a.id = ?1",
        )
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
        let public_id: String = row.get("public_id");
        let rating: f64 = row.get("rating");
        let shown = format!("{rating:.1}");
        if row
            .get::<Option<f64>, _>("peak_rating")
            .is_none_or(|peak| rating > peak + 0.05)
        {
            sqlx::query("UPDATE accounts SET peak_rating = ?2 WHERE id = ?1")
                .bind(account_id)
                .bind(rating)
                .execute(&mut *tx)
                .await?;
            if row.get::<i64, _>("games_played") >= PEAK_MIN_GAMES {
                add_notification(&mut tx, account_id, "peak", &today, None, Some(&shown)).await?;
            }
        }
        let goal: Option<f64> = row.get("goal");
        if row.get::<Option<String>, _>("reached_at").is_none() && goal.is_some_and(|g| rating >= g)
        {
            sqlx::query("UPDATE account_goals SET reached_at = ?2 WHERE account_id = ?1")
                .bind(account_id)
                .bind(iso(now))
                .execute(&mut *tx)
                .await?;
            let target = format!("{:.0}", goal.unwrap_or_default());
            let key = format!("{target}:{today}");
            add_notification(&mut tx, account_id, "goal", &key, None, Some(&target)).await?;
        }
        grant_achievements(&mut tx, account_id, &public_id, true).await?;
    }

    let pairs: Vec<(i64, String, bool, bool, bool)> = sqlx::query_as(
        "SELECT f.account_id, f.public_id, f.was_ahead, me.rating > them.rating,
                EXISTS (SELECT 1 FROM player_privacy h
                        WHERE h.public_id = f.public_id AND h.anonymous = 1)
         FROM account_follows f
         JOIN accounts a ON a.id = f.account_id
         JOIN players me ON me.external_id = a.public_id
         JOIN players them ON them.external_id = f.public_id
         WHERE f.was_ahead <> (me.rating > them.rating)",
    )
    .fetch_all(&mut *tx)
    .await?;
    for (account_id, public_id, was_ahead, is_ahead, hidden) in pairs {
        sqlx::query(
            "UPDATE account_follows SET was_ahead = ?3 WHERE account_id = ?1 AND public_id = ?2",
        )
        .bind(account_id)
        .bind(&public_id)
        .bind(is_ahead)
        .execute(&mut *tx)
        .await?;
        if was_ahead && !hidden {
            let key = format!("{public_id}:{today}");
            add_notification(&mut tx, account_id, "passed", &key, Some(&public_id), None).await?;
        }
    }

    sqlx::query("DELETE FROM account_notifications WHERE created_at < ?1")
        .bind(iso(now - chrono::Duration::days(NOTIFICATION_DAYS)))
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM account_sessions WHERE expires_at <= ?1")
        .bind(iso(now))
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM used_identity_tokens WHERE expires_at <= ?1")
        .bind(iso(now))
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Run `sweep` every minute and finish label changes a restart interrupted.
pub async fn run_sweeper(pool: SqlitePool, cache: std::sync::Arc<ResponseCache>) {
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match apply_label_changes(&pool).await {
            Ok(true) => cache.invalidate_all().await,
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, "could not update match labels yet"),
        }
        if let Err(error) = sweep(&pool).await {
            tracing::warn!(%error, "account sweep failed; will retry");
        }
    }
}

/// Unmuted notifications, newest first. Entries about hidden players are left out.
pub async fn notifications(pool: &SqlitePool, account_id: i64) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT n.id, n.kind, n.game_id, n.detail, n.created_at, n.read_at,
                about.external_id AS about_id, about.handle AS about_name,
                m.map, m.difficulty, mp.won, mp.delta
         FROM account_notifications n
         JOIN accounts a ON a.id = n.account_id
         LEFT JOIN players about ON about.external_id = n.public_id
         LEFT JOIN players me ON me.external_id = a.public_id
         LEFT JOIN matches m ON m.external_id = n.game_id
         LEFT JOIN match_participants mp ON mp.match_id = m.id AND mp.player_id = me.id
         WHERE n.account_id = ?1
           AND n.kind NOT IN (SELECT value FROM json_each(a.muted))
           AND (n.public_id IS NULL OR (about.id IS NOT NULL AND NOT EXISTS (
                SELECT 1 FROM player_privacy h
                WHERE h.public_id = n.public_id AND h.anonymous = 1)))
         ORDER BY n.created_at DESC, n.id DESC LIMIT 50",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let kind: String = r.get("kind");
            let detail: Option<String> = r.get("detail");
            let title = (kind == "achievement")
                .then(|| {
                    ACHIEVEMENTS
                        .iter()
                        .find(|a| Some(a.key) == detail.as_deref())
                        .map(|a| a.title)
                })
                .flatten();
            json!({
                "id": r.get::<i64, _>("id"),
                "kind": kind,
                "gameId": r.get::<Option<String>, _>("game_id"),
                "map": r.get::<Option<String>, _>("map"),
                "difficulty": r.get::<Option<String>, _>("difficulty"),
                "won": r.get::<Option<bool>, _>("won"),
                "delta": r.get::<Option<f64>, _>("delta"),
                "playerId": r.get::<Option<String>, _>("about_id"),
                "playerName": r.get::<Option<String>, _>("about_name"),
                "detail": title.map(str::to_string).or(detail),
                "createdAt": r.get::<String, _>("created_at"),
                "read": r.get::<Option<String>, _>("read_at").is_some()
            })
        })
        .collect())
}

pub async fn mark_notifications_read(
    pool: &SqlitePool,
    account_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE account_notifications SET read_at = ?2 WHERE account_id = ?1 AND read_at IS NULL",
    )
    .bind(account_id)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// What the player and the public see
// ---------------------------------------------------------------------------

fn json_list(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_default()
}

/// Everything the page needs to know about the signed-in player.
pub async fn overview(pool: &SqlitePool, session: &Session) -> Result<Value, sqlx::Error> {
    let a = sqlx::query(
        "SELECT a.*, p.handle, h.alias_id, h.alias_name, h.anonymous, h.labels_done
         FROM accounts a
         LEFT JOIN players p ON p.external_id = a.public_id
         LEFT JOIN player_privacy h ON h.public_id = a.public_id
         WHERE a.id = ?1",
    )
    .bind(session.account_id)
    .fetch_one(pool)
    .await?;
    let stars: Vec<String> =
        sqlx::query_scalar("SELECT target FROM account_stars WHERE account_id = ?1")
            .bind(session.account_id)
            .fetch_all(pool)
            .await?;
    let follows: Vec<String> =
        sqlx::query_scalar("SELECT public_id FROM account_follows WHERE account_id = ?1")
            .bind(session.account_id)
            .fetch_all(pool)
            .await?;
    let unread = notifications(pool, session.account_id)
        .await?
        .iter()
        .filter(|n| n["read"] == false)
        .count();
    let anonymous = a.get::<Option<bool>, _>("anonymous").unwrap_or(false);
    let alias = |col: &str| a.get::<Option<String>, _>(col).filter(|_| anonymous);
    let alias_id = alias("alias_id");
    let slug = a.get::<Option<String>, _>("slug");
    let profile_path = if anonymous {
        format!(
            "/players/{}",
            alias_id.as_deref().unwrap_or(&session.public_id)
        )
    } else if let Some(s) = &slug {
        format!("/u/{s}")
    } else {
        format!("/players/{}", session.public_id)
    };
    Ok(json!({
        "publicId": session.public_id,
        "creator": session.public_id == CREATOR_PUBLIC_ID,
        "name": a.get::<Option<String>, _>("handle"),
        "createdAt": a.get::<String, _>("created_at"),
        "anonymous": anonymous,
        "aliasId": alias_id,
        "aliasName": alias("alias_name"),
        // Old match labels are still being updated.
        "applying": a.get::<Option<bool>, _>("labels_done") == Some(false),
        "bio": a.get::<String, _>("bio"),
        "accent": a.get::<String, _>("accent"),
        "pins": json_list(&a.get::<String, _>("pins")),
        "badges": json_list(&a.get::<String, _>("badges")),
        "slug": slug,
        "profilePath": profile_path,
        "links": expand_links(&a.get::<String, _>("links")),
        "profileLocked": a.get::<bool, _>("profile_locked"),
        "shareBadge": a.get::<bool, _>("share_badge"),
        "shareProfile": a.get::<bool, _>("share_profile"),
        "shareAchievements": a.get::<bool, _>("share_achievements"),
        "shareFollows": a.get::<bool, _>("share_follows"),
        "muted": json_list(&a.get::<String, _>("muted")),
        "prefs": serde_json::from_str::<Value>(&a.get::<String, _>("prefs")).unwrap_or(json!({})),
        "stars": stars,
        "follows": follows,
        "unread": unread
    }))
}

/// Data of the `/me` page. Opening it counts as a visit.
pub async fn dashboard(pool: &SqlitePool, session: &Session) -> Result<Value, sqlx::Error> {
    let row_id: Option<i64> = sqlx::query_scalar("SELECT id FROM players WHERE external_id = ?1")
        .bind(&session.public_id)
        .fetch_optional(pool)
        .await?;
    let detail = match row_id {
        Some(id) => db::own_player_detail(pool, id).await?,
        None => None,
    };
    let rating = detail.as_ref().map(|d| d.player.rating);
    let now = Utc::now();
    // `latest_*` is the running visit, `visit_*` the one before it.
    sqlx::query(
        "UPDATE accounts SET
            visit_at = CASE WHEN latest_at < ?2 THEN latest_at ELSE visit_at END,
            visit_rating = CASE WHEN latest_at < ?2 THEN latest_rating ELSE visit_rating END,
            latest_at = ?3, latest_rating = ?4
         WHERE id = ?1",
    )
    .bind(session.account_id)
    .bind(iso(now - chrono::Duration::minutes(VISIT_PAUSE_MINUTES)))
    .bind(iso(now))
    .bind(rating)
    .execute(pool)
    .await?;
    let (visit_at, visit_rating): (Option<String>, Option<f64>) =
        sqlx::query_as("SELECT visit_at, visit_rating FROM accounts WHERE id = ?1")
            .bind(session.account_id)
            .fetch_one(pool)
            .await?;
    let goal: Option<(f64, f64, Option<String>)> = sqlx::query_as(
        "SELECT target, start_rating, reached_at FROM account_goals WHERE account_id = ?1",
    )
    .bind(session.account_id)
    .fetch_optional(pool)
    .await?;
    Ok(json!({
        "detail": detail,
        "sinceLastVisit": visit_rating.zip(rating).map(|(then, now)| json!({
            "at": visit_at, "change": now - then
        })),
        "goal": goal.map(|(target, start, reached)| json!({
            "target": target, "start": start, "reachedAt": reached
        })),
        "achievements": achievements(pool, session).await?,
        "follows": visible_follows(pool, session.account_id).await?,
        "feed": feed(pool, session.account_id).await?,
        "devices": devices(pool, session).await?
    }))
}

/// The part of an account its owner shares. `None` without an account and for hidden players.
pub async fn public_profile(
    pool: &SqlitePool,
    external_id: &str,
) -> Result<Option<Value>, sqlx::Error> {
    if external_id.starts_with(ALIAS_PREFIX) {
        return Ok(None);
    }
    let Some(a) = sqlx::query("SELECT * FROM accounts WHERE public_id = ?1")
        .bind(external_id)
        .fetch_optional(pool)
        .await?
    else {
        return Ok(None);
    };
    let account_id: i64 = a.get("id");
    let share_badge = a.get::<bool, _>("share_badge");
    let mut out = json!({
        "verified": share_badge,
        "creator": external_id == CREATOR_PUBLIC_ID && share_badge
    });
    if a.get::<bool, _>("share_profile") {
        out["bio"] = json!(a.get::<String, _>("bio"));
        out["accent"] = json!(a.get::<String, _>("accent"));
        if let Some(s) = a.get::<Option<String>, _>("slug").filter(|s| !s.is_empty()) {
            out["slug"] = json!(s);
            out["profilePath"] = json!(format!("/u/{s}"));
        }
        out["links"] = json!(expand_links(&a.get::<String, _>("links")));
        let mut pins = Vec::new();
        for game_id in json_list(&a.get::<String, _>("pins")) {
            let row = sqlx::query(
                "SELECT m.map, m.difficulty, mp.won, mp.delta, m.ended_at FROM matches m
                 JOIN match_participants mp ON mp.match_id = m.id
                 JOIN players p ON p.id = mp.player_id
                 WHERE m.external_id = ?1 AND p.external_id = ?2",
            )
            .bind(&game_id)
            .bind(external_id)
            .fetch_optional(pool)
            .await?;
            pins.extend(row.map(|r| {
                json!({
                    "gameId": game_id,
                    "map": r.get::<String, _>("map"),
                    "difficulty": r.get::<String, _>("difficulty"),
                    "won": r.get::<bool, _>("won"),
                    "delta": r.get::<f64, _>("delta"),
                    "endedAt": r.get::<String, _>("ended_at")
                })
            }));
        }
        out["pins"] = json!(pins);
    }
    if a.get::<bool, _>("share_achievements") {
        let earned: Vec<String> =
            sqlx::query_scalar("SELECT key FROM account_achievements WHERE account_id = ?1")
                .bind(account_id)
                .fetch_all(pool)
                .await?;
        let to_obj = |x: &Achievement| {
            json!({
                "key": x.key,
                "title": x.title,
                "detail": x.detail,
                "icon": x.icon,
                "rarity": x.rarity
            })
        };
        out["achievements"] = ACHIEVEMENTS
            .iter()
            .filter(|x| earned.iter().any(|k| k == x.key))
            .map(to_obj)
            .collect();
        out["badges"] = json_list(&a.get::<String, _>("badges"))
            .into_iter()
            .filter(|k| earned.iter().any(|e| e == k))
            .filter_map(|k| ACHIEVEMENTS.iter().find(|x| x.key == k))
            .map(to_obj)
            .collect();
    }
    if a.get::<bool, _>("share_follows") {
        out["follows"] = visible_follows(pool, account_id)
            .await?
            .into_iter()
            .map(|f| json!({ "externalId": f["externalId"], "name": f["name"] }))
            .collect();
    }
    // Without a badge and content, do not reveal that the player has an account.
    let empty = |key: &str| match &out[key] {
        Value::String(text) => text.is_empty() || (key == "accent" && text == "default"),
        Value::Array(list) => list.is_empty(),
        _ => true,
    };
    let shares_nothing = out["verified"] == false
        && out["creator"] != true
        && [
            "bio",
            "accent",
            "pins",
            "slug",
            "links",
            "badges",
            "achievements",
            "follows",
        ]
        .into_iter()
        .all(empty);
    Ok((!shares_nothing).then_some(out))
}

// ---------------------------------------------------------------------------
// Admin
// ---------------------------------------------------------------------------

/// Accounts for the admin page, newest bios or links first. The public id and custom slug of a
/// hidden player are left out; actions use the account's own id.
pub async fn admin_list(pool: &SqlitePool) -> Result<Value, sqlx::Error> {
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
        .fetch_one(pool)
        .await?;
    let rows = sqlx::query(
        "SELECT a.id, a.public_id, p.external_id, p.handle, p.is_anonymous, a.bio,
                a.bio_updated_at, a.slug, a.links, a.links_updated_at, a.profile_locked,
                a.created_at
         FROM accounts a
         LEFT JOIN players raw ON raw.external_id = a.public_id
         LEFT JOIN public_players p ON p.id = raw.id
         ORDER BY (a.bio_updated_at IS NULL AND a.links_updated_at IS NULL),
                  MAX(COALESCE(a.bio_updated_at, ''), COALESCE(a.links_updated_at, '')) DESC,
                  a.id DESC
         LIMIT 100",
    )
    .fetch_all(pool)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let hidden = r.get::<Option<bool>, _>("is_anonymous").unwrap_or(false);
            let slug = r.get::<Option<String>, _>("slug");
            json!({
                "id": r.get::<i64, _>("id"),
                "publicId": (!hidden).then(|| r.get::<String, _>("public_id")),
                "name": r.get::<Option<String>, _>("handle"),
                "bio": r.get::<String, _>("bio"),
                "bioUpdatedAt": r.get::<Option<String>, _>("bio_updated_at"),
                "slug": (!hidden).then_some(slug.as_ref()).flatten(),
                "hasSlug": slug.is_some(),
                "links": expand_links(&r.get::<String, _>("links")),
                "linksUpdatedAt": r.get::<Option<String>, _>("links_updated_at"),
                "locked": r.get::<bool, _>("profile_locked"),
                "createdAt": r.get::<String, _>("created_at")
            })
        })
        .collect();
    Ok(json!({ "total": total, "items": items }))
}

pub async fn admin_clear_bio(pool: &SqlitePool, account_id: i64) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("UPDATE accounts SET bio = '', bio_updated_at = ?2 WHERE id = ?1")
        .bind(account_id)
        .bind(now_iso())
        .execute(pool)
        .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn admin_clear_links(pool: &SqlitePool, account_id: i64) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE accounts SET links = '[]', slug = NULL, links_updated_at = ?2 WHERE id = ?1",
    )
    .bind(account_id)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn admin_set_locked(
    pool: &SqlitePool,
    account_id: i64,
    locked: bool,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("UPDATE accounts SET profile_locked = ?2 WHERE id = ?1")
        .bind(account_id)
        .bind(locked)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() > 0)
}
