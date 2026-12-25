//! Localhost-only `.env` & Elo calculation tweaking studio (`hvn-elo --tuner`),
//! with optional password-protected Cloudflare Tunnel sharing for contributors.
//!
//! Security & isolation guarantees:
//! - Only started when `--tuner` is explicitly passed; never mounted on the public router.
//! - Hardcoded loopback bind (`127.0.0.1:<port>`, default `3030`).
//! - Local host requests (`127.0.0.1:<port>` / `localhost:<port>` without `CF-Connecting-IP`)
//!   use a per-launch random 64-hex `X-Tuner-Token` + `Sec-Fetch-Site`/`Origin` checks.
//! - Remote contributor requests via Cloudflare Tunnel (`*.trycloudflare.com` or configured
//!   `--tunnel-hostname`) require a host-defined password (SHA-256 constant-time check,
//!   per-IP + global brute-force rate limit, `HttpOnly; SameSite=Strict; Secure` session
//!   cookie, per-session CSRF token), cannot control tunnels, and can never read or modify
//!   admin passwords, server bind settings, or SSH/token secrets.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::db::{self, CachedMatch, MatchPickerItem, ReplaySimulation};
use crate::elo::EloConfig;
use crate::ingest;

const INDEX_HTML: &str = include_str!("../tools/tuner/index.html");
const TUNER_CSS: &str = include_str!("../tools/tuner/tuner.css");
const TUNER_JS: &str = include_str!("../tools/tuner/tuner.js");

const TOKEN_PLACEHOLDER: &str = "__TUNER_TOKEN__";
const ROLE_PLACEHOLDER: &str = "__TUNER_ROLE__";
const CAN_EDIT_PLACEHOLDER: &str = "__TUNER_CAN_EDIT__";

const SESSION_COOKIE_HTTP: &str = "tuner_session";
const SESSION_COOKIE_HTTPS: &str = "__Host-tuner_session";
const SESSION_TTL: Duration = Duration::from_secs(8 * 3600);
const RATE_WINDOW: Duration = Duration::from_secs(300);
const MAX_FAILS_PER_IP: usize = 5;
const MAX_FAILS_GLOBAL: usize = 20;

const LOGIN_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <meta name="color-scheme" content="dark" />
  <title>HvN Elo Tuner — Contributor Access</title>
  <link rel="stylesheet" href="/tuner.css" />
</head>
<body class="login-body">
  <main class="login-card">
    <span class="brand-tag">SHARED TUNNEL</span>
    <h1>HvN Elo Tuner</h1>
    <p class="hint">Enter the contributor password provided by the host to access this session.</p>
    <div id="login-error" class="status-banner error" role="alert" hidden></div>
    <form id="login-form" method="post" action="/tuner/api/login">
      <div class="field-row">
        <label for="tunnel-password">Contributor Password</label>
        <input id="tunnel-password" name="password" type="password" autocomplete="current-password" required autofocus />
      </div>
      <button type="submit" id="login-submit" class="btn btn-primary login-btn">Unlock Tuner</button>
    </form>
  </main>
  <script src="/tuner-login.js"></script>
</body>
</html>"#;

const LOGIN_JS: &str = r#"'use strict';
document.getElementById('login-form')?.addEventListener('submit', async (e) => {
  e.preventDefault();
  const pw = document.getElementById('tunnel-password')?.value || '';
  const errEl = document.getElementById('login-error');
  const btn = document.getElementById('login-submit');
  if (errEl) errEl.hidden = true;
  if (btn) btn.disabled = true;
  try {
    const res = await fetch('/tuner/api/login', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify({ password: pw }),
    });
    const data = await res.json().catch(() => null);
    if (!res.ok) throw new Error((data && data.error) || 'Invalid password.');
    window.location.reload();
  } catch (err) {
    if (errEl) { errEl.textContent = err.message; errEl.hidden = false; }
  } finally {
    if (btn) btn.disabled = false;
  }
});"#;

pub const KNOWN_ENV_KEYS: &[&str] = &[
    // Server & Paths
    "HOST",
    "PORT",
    "DATABASE_URL",
    "PUBLIC_DIR",
    "RUST_LOG",
    // Admin & Security
    "ADMIN_USERNAME",
    "ADMIN_PASSWORD",
    "ADMIN_PASSWORD_SHA256",
    "ADMIN_USERNAME_2",
    "ADMIN_PASSWORD_2",
    "ADMIN_PASSWORD_2_SHA256",
    "ADMIN_SESSION_TTL_SECS",
    "ADMIN_COOKIE_SECURE",
    // OpenFront Poller
    "INGEST_ENABLED",
    "OPENFRONT_API_BASE",
    "OPENFRONT_USER_AGENT",
    "INGEST_MAX_REQ_PER_10S",
    "INGEST_CONCURRENCY",
    "INGEST_LIVE_POLL_SECS",
    "INGEST_DELETED_POLL_SECS",
    // Clan Standing Rules
    "MIN_CLAN_PLAYERS",
    "CLAN_ACTIVE_DAYS",
    // Elo Formula
    "ELO_VERSION",
    "ELO_MIN_TEAM_SIZE",
    "ELO_MIN_DURATION_SECS",
    "ELO_SKIP_MODDED_RULES",
    "ELO_WEIGHT_COMBAT",
    "ELO_WEIGHT_CONQUESTS",
    "ELO_WEIGHT_TERRITORY",
    "ELO_WEIGHT_ECONOMY",
    "ELO_WEIGHT_ASSETS",
    "ELO_MAX_STAT_RATIO",
    "ELO_EARLY_DEATH_THRESHOLD_PCT",
    "ELO_EARLY_DEATH_MULTIPLIER",
    "ELO_BETRAYAL_PENALTY_PER",
    "ELO_BETRAYAL_PENALTY_CAP",
    "ELO_DUEL_EXPONENT",
    "ELO_INITIAL_RATING",
    "ELO_INITIAL_RD",
    "ELO_MIN_RATING",
    "ELO_PLACEMENT_GAMES",
    "ELO_K_PLACEMENT",
    "ELO_K_NORMAL",
    // Remote SSH Production VM (Host Only)
    "DEPLOY_HOST",
    "DEPLOY_USER",
    "DEPLOY_PORT",
    "DEPLOY_SSH_KEY_PATH",
    "DEPLOY_REMOTE_ENV",
    "DEPLOY_REMOTE_SERVICE",
    // Distributed Replay Worker Coordinator (Host Only)
    "REPLAY_WORKER_TOKEN",
    "REPLAY_WORKER_TOKEN_SHA256",
    "REPLAY_WORKER_TOKEN_2_SHA256",
    "REPLAY_GLOBAL_MAX_REQ_PER_10S",
];

const CONTRIBUTOR_ALLOWED_KEYS: &[&str] = &[
    "MIN_CLAN_PLAYERS",
    "CLAN_ACTIVE_DAYS",
    "ELO_VERSION",
    "ELO_MIN_TEAM_SIZE",
    "ELO_MIN_DURATION_SECS",
    "ELO_SKIP_MODDED_RULES",
    "ELO_WEIGHT_COMBAT",
    "ELO_WEIGHT_CONQUESTS",
    "ELO_WEIGHT_TERRITORY",
    "ELO_WEIGHT_ECONOMY",
    "ELO_WEIGHT_ASSETS",
    "ELO_MAX_STAT_RATIO",
    "ELO_EARLY_DEATH_THRESHOLD_PCT",
    "ELO_EARLY_DEATH_MULTIPLIER",
    "ELO_BETRAYAL_PENALTY_PER",
    "ELO_BETRAYAL_PENALTY_CAP",
    "ELO_DUEL_EXPONENT",
    "ELO_INITIAL_RATING",
    "ELO_INITIAL_RD",
    "ELO_MIN_RATING",
    "ELO_PLACEMENT_GAMES",
    "ELO_K_PLACEMENT",
    "ELO_K_NORMAL",
];

#[derive(Debug, Clone, Default)]
pub struct TunnelLaunchOptions {
    pub auto_start: bool,
    pub password: Option<String>,
    pub password_sha256: Option<String>,
    pub tunnel_token: Option<String>,
    pub tunnel_hostname: Option<String>,
    pub allow_contributor_edit: bool,
    pub cloudflared_bin: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallerRole {
    Host,
    Contributor,
}

#[derive(Debug, Clone)]
struct CallerContext {
    role: CallerRole,
    csrf_token: String,
    can_edit: bool,
}

struct ContributorSession {
    csrf_token: String,
    expires_at: Instant,
}

struct TunnelRuntime {
    active: bool,
    mode: &'static str, // "off" | "quick" | "named"
    public_url: Option<String>,
    allowed_hostname: Option<String>,
    password_sha256: Option<String>,
    allow_contributor_edit: bool,
    cloudflared_bin: String,
    last_error: Option<String>,
    child: Option<Child>,
    sessions: HashMap<String, ContributorSession>,
    fail_by_ip: HashMap<String, VecDeque<Instant>>,
    fail_global: VecDeque<Instant>,
}

impl TunnelRuntime {
    fn new(cloudflared_bin: String) -> Self {
        Self {
            active: false,
            mode: "off",
            public_url: None,
            allowed_hostname: None,
            password_sha256: None,
            allow_contributor_edit: false,
            cloudflared_bin,
            last_error: None,
            child: None,
            sessions: HashMap::new(),
            fail_by_ip: HashMap::new(),
            fail_global: VecDeque::new(),
        }
    }

    fn status(&self) -> TunnelStatusDto {
        let now = Instant::now();
        let active_sessions = self
            .sessions
            .values()
            .filter(|s| s.expires_at > now)
            .count();
        TunnelStatusDto {
            active: self.active,
            mode: self.mode,
            public_url: self.public_url.clone(),
            allowed_hostname: self.allowed_hostname.clone(),
            allow_contributor_edit: self.allow_contributor_edit,
            password_configured: self.password_sha256.is_some(),
            active_sessions,
            last_error: self.last_error.clone(),
            cloudflared_bin: self.cloudflared_bin.clone(),
        }
    }

    fn stop_sync(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
        self.active = false;
        self.mode = "off";
        self.public_url = None;
        self.allowed_hostname = None;
        self.password_sha256 = None;
        self.allow_contributor_edit = false;
        self.sessions.clear();
    }
}

struct CachedSimState {
    matches: Vec<CachedMatch>,
    baseline_cfg: EloConfig,
    baseline_sim: ReplaySimulation,
    env_raw: String,
    env_map: HashMap<String, String>,
}

#[derive(Clone)]
pub struct TunerState {
    pool: SqlitePool,
    env_path: PathBuf,
    db_path: Option<PathBuf>,
    port: u16,
    token: String,
    inner: Arc<RwLock<CachedSimState>>,
    tunnel: Arc<RwLock<TunnelRuntime>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SecretStatus {
    admin_password_set: bool,
    admin_password_mode: &'static str, // "sha256" | "plaintext" | "unset"
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TunnelStatusDto {
    active: bool,
    mode: &'static str,
    public_url: Option<String>,
    allowed_hostname: Option<String>,
    allow_contributor_edit: bool,
    password_configured: bool,
    active_sessions: usize,
    last_error: Option<String>,
    cloudflared_bin: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StateResponse {
    role: &'static str,
    can_edit: bool,
    env_path: String,
    env_exists: bool,
    db_path: String,
    db_exists: bool,
    total_matches: usize,
    total_players: usize,
    ranked_clans: usize,
    values: BTreeMap<String, String>,
    defaults: BTreeMap<String, String>,
    secret_status: SecretStatus,
    baseline_elo: EloConfig,
    default_elo: EloConfig,
    matches: Vec<MatchPickerItem>,
    tunnel: Option<TunnelStatusDto>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvUpdatePayload {
    values: HashMap<String, String>,
    #[serde(default)]
    new_admin_password: Option<String>,
    #[serde(default)]
    new_admin_password_sha256: Option<String>,
    #[serde(default)]
    clear_admin_password: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HashPasswordPayload {
    password: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginPayload {
    password: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartTunnelPayload {
    password: String,
    #[serde(default)]
    allow_contributor_edit: bool,
    #[serde(default)]
    tunnel_token: Option<String>,
    #[serde(default)]
    tunnel_hostname: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SimulateReplayPayload {
    elo: EloConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SimulateMatchPayload {
    match_id: String,
    elo: EloConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyReplayPayload {
    confirm: bool,
    elo: EloConfig,
    #[serde(default)]
    env_values: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
struct MatchSearchQuery {
    q: Option<String>,
}

fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG unavailable");
    hex::encode(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn is_secret_key(key: &str) -> bool {
    let u = key.to_ascii_uppercase();
    u.contains("PASSWORD")
        || u.contains("SECRET")
        || u.contains("TOKEN")
        || u.contains("PRIVATE_KEY")
        || u.contains("SSH_KEY")
        || u.ends_with("_KEY")
}

fn extract_sqlite_file_path(database_url: &str) -> Option<PathBuf> {
    if database_url.contains(":memory:") {
        return None;
    }
    let stripped = database_url
        .strip_prefix("sqlite://")
        .or_else(|| database_url.strip_prefix("sqlite:"))?;
    let path_part = stripped.split('?').next()?.trim();
    if path_part.is_empty() {
        None
    } else {
        Some(PathBuf::from(path_part))
    }
}

fn default_env_map() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("HOST".to_string(), "0.0.0.0".to_string());
    map.insert("PORT".to_string(), "3000".to_string());
    map.insert(
        "DATABASE_URL".to_string(),
        "sqlite://./data/hvn-elo.db?mode=rwc".to_string(),
    );
    map.insert("PUBLIC_DIR".to_string(), "public".to_string());
    map.insert(
        "RUST_LOG".to_string(),
        "hvn_elo=info,tower_http=info".to_string(),
    );
    map.insert("ADMIN_USERNAME".to_string(), "admin".to_string());
    map.insert("ADMIN_SESSION_TTL_SECS".to_string(), "86400".to_string());
    map.insert("ADMIN_COOKIE_SECURE".to_string(), "".to_string());
    map.insert("INGEST_ENABLED".to_string(), "false".to_string());
    map.insert(
        "OPENFRONT_API_BASE".to_string(),
        ingest::DEFAULT_API_BASE.to_string(),
    );
    map.insert(
        "OPENFRONT_USER_AGENT".to_string(),
        ingest::USER_AGENT.to_string(),
    );
    map.insert(
        "INGEST_MAX_REQ_PER_10S".to_string(),
        ingest::DEFAULT_MAX_REQ_PER_10S.to_string(),
    );
    map.insert(
        "INGEST_CONCURRENCY".to_string(),
        ingest::DEFAULT_CONCURRENCY.to_string(),
    );
    map.insert(
        "INGEST_LIVE_POLL_SECS".to_string(),
        ingest::DEFAULT_LIVE_POLL_SECS.to_string(),
    );
    map.insert(
        "INGEST_DELETED_POLL_SECS".to_string(),
        ingest::DEFAULT_DELETED_POLL_SECS.to_string(),
    );
    for (k, v) in EloConfig::default().to_env_pairs() {
        map.insert(k.to_string(), v);
    }
    map
}

/// Parse a `.env` file into key/value pairs (skipping comments and blank lines).
pub fn parse_env_text(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let mut val = v.trim().to_string();
        if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            val = val[1..val.len() - 1].to_string();
        }
        map.insert(key.to_string(), val);
    }
    map
}

fn format_env_value(val: &str) -> String {
    let clean = val.replace(['\r', '\n'], "");
    if clean.contains(' ') || clean.contains('#') || clean.contains('"') {
        format!("\"{}\"", clean.replace('"', "\\\""))
    } else {
        clean
    }
}

/// Merge updated key/value entries into existing `.env` text while preserving comments,
/// blank lines, and unknown custom variables.
pub fn merge_env_text(
    existing: &str,
    updates: &BTreeMap<String, String>,
    remove_keys: &[&str],
) -> String {
    let mut remaining = updates.clone();
    let mut out_lines: Vec<String> = Vec::new();

    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            out_lines.push(line.to_string());
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        if let Some((raw_k, _)) = body.split_once('=') {
            let key = raw_k.trim();
            if remove_keys.contains(&key) {
                continue;
            }
            if let Some(new_val) = remaining.remove(key) {
                out_lines.push(format!("{key}={}", format_env_value(&new_val)));
                continue;
            }
        }
        out_lines.push(line.to_string());
    }

    if !remaining.is_empty() {
        if !out_lines.is_empty() && !out_lines.last().is_some_and(|l| l.trim().is_empty()) {
            out_lines.push(String::new());
        }
        let mut emitted_header = false;
        for (k, v) in remaining {
            if remove_keys.contains(&k.as_str()) {
                continue;
            }
            if !emitted_header {
                out_lines.push("# Updated by hvn-elo --tuner".to_string());
                emitted_header = true;
            }
            out_lines.push(format!("{k}={}", format_env_value(&v)));
        }
    }

    let mut out = out_lines.join("\n");
    out.push('\n');
    out
}

fn secret_status(env_map: &HashMap<String, String>) -> SecretStatus {
    let sha = env_map
        .get("ADMIN_PASSWORD_SHA256")
        .map(|s| s.trim())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    if sha.is_some() {
        return SecretStatus {
            admin_password_set: true,
            admin_password_mode: "sha256",
        };
    }
    let plain = env_map
        .get("ADMIN_PASSWORD")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    if plain.is_some() {
        return SecretStatus {
            admin_password_set: true,
            admin_password_mode: "plaintext",
        };
    }
    SecretStatus {
        admin_password_set: false,
        admin_password_mode: "unset",
    }
}

fn sanitize_env_key_value_updates(
    payload: &EnvUpdatePayload,
    current_map: &HashMap<String, String>,
    role: CallerRole,
) -> Result<(BTreeMap<String, String>, Vec<&'static str>), String> {
    let defaults = default_env_map();
    let mut updates = BTreeMap::new();
    let mut remove_keys: Vec<&'static str> = Vec::new();

    for (k, raw_v) in &payload.values {
        if !KNOWN_ENV_KEYS.contains(&k.as_str()) {
            return Err(format!("Unknown configuration key '{k}'."));
        }
        if matches!(k.as_str(), "ADMIN_PASSWORD" | "ADMIN_PASSWORD_SHA256") {
            continue;
        }
        if role == CallerRole::Contributor && !CONTRIBUTOR_ALLOWED_KEYS.contains(&k.as_str()) {
            continue;
        }
        let v = raw_v.trim().replace(['\r', '\n'], "");
        if k == "PORT" && !v.is_empty() {
            let p: u16 = v
                .parse()
                .map_err(|_| "PORT must be an integer between 1 and 65535.".to_string())?;
            if p == 0 {
                return Err("PORT must be between 1 and 65535.".to_string());
            }
        }
        if k == "INGEST_MAX_REQ_PER_10S" && !v.is_empty() {
            let r: u32 = v
                .parse()
                .map_err(|_| "INGEST_MAX_REQ_PER_10S must be an integer.".to_string())?;
            if !(1..=ingest::MAX_ALLOWED_REQ_PER_10S).contains(&r) {
                return Err(format!(
                    "INGEST_MAX_REQ_PER_10S must be between 1 and {} (OpenFront.io guideline ceiling).",
                    ingest::MAX_ALLOWED_REQ_PER_10S
                ));
            }
        }
        if k == "INGEST_CONCURRENCY" && !v.is_empty() {
            let c: usize = v
                .parse()
                .map_err(|_| "INGEST_CONCURRENCY must be an integer.".to_string())?;
            if !(1..=16).contains(&c) {
                return Err("INGEST_CONCURRENCY must be between 1 and 16.".to_string());
            }
        }
        if k == "INGEST_LIVE_POLL_SECS" && !v.is_empty() {
            let s: u64 = v
                .parse()
                .map_err(|_| "INGEST_LIVE_POLL_SECS must be an integer.".to_string())?;
            if s < 15 {
                return Err("INGEST_LIVE_POLL_SECS must be at least 15 seconds.".to_string());
            }
        }
        if k == "INGEST_DELETED_POLL_SECS" && !v.is_empty() {
            let s: u64 = v
                .parse()
                .map_err(|_| "INGEST_DELETED_POLL_SECS must be an integer.".to_string())?;
            if s < ingest::MIN_DELETED_POLL_SECS {
                return Err(format!(
                    "INGEST_DELETED_POLL_SECS must be at least {} seconds.",
                    ingest::MIN_DELETED_POLL_SECS
                ));
            }
        }
        if k == "ADMIN_SESSION_TTL_SECS" && !v.is_empty() {
            let ttl: u64 = v
                .parse()
                .map_err(|_| "ADMIN_SESSION_TTL_SECS must be an integer.".to_string())?;
            if !(300..=604_800).contains(&ttl) {
                return Err(
                    "ADMIN_SESSION_TTL_SECS must be between 300 (5m) and 604800 (7d).".to_string(),
                );
            }
        }
        if k == "ADMIN_COOKIE_SECURE" && v.is_empty() {
            remove_keys.push("ADMIN_COOKIE_SECURE");
            continue;
        }
        if k == "OPENFRONT_API_BASE"
            && !v.is_empty()
            && !v.starts_with("https://")
            && !v.starts_with("http://")
        {
            return Err("OPENFRONT_API_BASE must start with http:// or https://.".to_string());
        }
        if v.is_empty() && defaults.get(k).is_some_and(|d| d.is_empty()) {
            continue;
        }
        updates.insert(k.clone(), v);
    }

    let mut merged = current_map.clone();
    for (k, v) in &updates {
        merged.insert(k.clone(), v.clone());
    }
    EloConfig::from_map(&merged).validate()?;

    if role == CallerRole::Host {
        if payload.clear_admin_password {
            remove_keys.push("ADMIN_PASSWORD");
            remove_keys.push("ADMIN_PASSWORD_SHA256");
        } else if let Some(hash) = payload
            .new_admin_password_sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("ADMIN_PASSWORD_SHA256 must be a 64-character hex string.".to_string());
            }
            updates.insert(
                "ADMIN_PASSWORD_SHA256".to_string(),
                hash.to_ascii_lowercase(),
            );
            remove_keys.push("ADMIN_PASSWORD");
        } else if let Some(plain) = payload
            .new_admin_password
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            if plain.len() < 8 {
                return Err("New admin password must be at least 8 characters.".to_string());
            }
            updates.insert("ADMIN_PASSWORD".to_string(), plain.to_string());
            remove_keys.push("ADMIN_PASSWORD_SHA256");
        }
    }

    Ok((updates, remove_keys))
}

fn build_diff_preview(old_text: &str, new_text: &str) -> String {
    let old_map = parse_env_text(old_text);
    let new_map = parse_env_text(new_text);
    let mut all_keys: Vec<String> = old_map
        .keys()
        .chain(new_map.keys())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    all_keys.sort();

    let mask = |k: &str, v: &str| {
        if is_secret_key(k) {
            "<redacted>".to_string()
        } else {
            v.to_string()
        }
    };

    let mut lines = Vec::new();
    for k in all_keys {
        match (old_map.get(&k), new_map.get(&k)) {
            (Some(a), Some(b)) if a != b => {
                lines.push(format!("- {k}={}", mask(&k, a)));
                lines.push(format!("+ {k}={}", mask(&k, b)));
            }
            (None, Some(b)) => lines.push(format!("+ {k}={}", mask(&k, b))),
            (Some(a), None) => lines.push(format!("- {k}={}", mask(&k, a))),
            _ => {}
        }
    }
    if lines.is_empty() {
        "No changes compared to current .env.".to_string()
    } else {
        lines.join("\n")
    }
}

fn build_vm_snippet(values: &BTreeMap<String, String>, new_hash: Option<&str>) -> String {
    let mut lines = vec![
        "# Paste changed lines into /opt/hvn-elo/.env on the Oracle VM".to_string(),
        "# (Never overwrite DATABASE_URL or existing secrets unless intended)".to_string(),
    ];
    let skip_keys = ["HOST", "PORT", "DATABASE_URL", "PUBLIC_DIR"];
    for (k, v) in values {
        if skip_keys.contains(&k.as_str()) || is_secret_key(k) || v.is_empty() {
            continue;
        }
        lines.push(format!("{k}={}", format_env_value(v)));
    }
    if let Some(h) = new_hash {
        lines.push(format!("ADMIN_PASSWORD_SHA256={h}"));
    }
    lines.join("\n")
}

fn write_env_atomically(path: &Path, content: &str) -> Result<Option<PathBuf>, String> {
    let mut backup_path = None;
    if path.exists() {
        let bak = path.with_file_name(format!(
            "{}.bak",
            path.file_name().and_then(|n| n.to_str()).unwrap_or(".env")
        ));
        std::fs::copy(path, &bak).map_err(|e| format!("Failed to back up .env: {e}"))?;
        backup_path = Some(bak);
    }
    let tmp = path.with_file_name(format!(
        "{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or(".env"),
        std::process::id()
    ));
    std::fs::write(&tmp, content).map_err(|e| format!("Failed to write temp .env: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Failed to replace .env atomically: {e}")
    })?;
    Ok(backup_path)
}

fn error_json(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": msg.into() }))).into_response()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_https_request(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
        || headers.contains_key("cf-connecting-ip")
}

fn extract_session_cookie(headers: &HeaderMap) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else { continue };
        for part in raw.split(';') {
            let Some((k, v)) = part.trim().split_once('=') else {
                continue;
            };
            if k == SESSION_COOKIE_HTTPS || k == SESSION_COOKIE_HTTP {
                let tok = v.trim();
                if !tok.is_empty() {
                    return Some(tok.to_string());
                }
            }
        }
    }
    None
}

fn normalize_hostname(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    let no_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(&trimmed);
    no_scheme
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_string()
}

fn extract_trycloudflare_url(line: &str) -> Option<(String, String)> {
    let start = line.find("https://")?;
    let rest = &line[start..];
    let url: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '|' && *c != '"' && *c != '\'')
        .collect();
    let host = normalize_hostname(&url);
    if host.ends_with(".trycloudflare.com") && host.len() > ".trycloudflare.com".len() {
        Some((format!("https://{host}"), host))
    } else {
        None
    }
}

async fn classify_and_verify(
    state: &TunerState,
    headers: &HeaderMap,
    require_token: bool,
) -> Result<CallerContext, Response> {
    let host_raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let has_cf = headers.contains_key("cf-connecting-ip");

    let is_local_host = !has_cf
        && (host_raw == format!("127.0.0.1:{}", state.port)
            || host_raw == format!("localhost:{}", state.port));

    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && !matches!(sfs.trim(), "same-origin" | "none")
    {
        return Err(error_json(
            StatusCode::FORBIDDEN,
            "Cross-site request blocked.",
        ));
    }

    if is_local_host {
        if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
            let o = origin.trim().to_ascii_lowercase();
            let allowed = o == format!("http://127.0.0.1:{}", state.port)
                || o == format!("http://localhost:{}", state.port);
            if !allowed {
                return Err(error_json(
                    StatusCode::FORBIDDEN,
                    "Cross-origin request blocked.",
                ));
            }
        }
        if require_token {
            let tok = headers
                .get("x-tuner-token")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !constant_time_eq(tok.as_bytes(), state.token.as_bytes()) {
                return Err(error_json(
                    StatusCode::FORBIDDEN,
                    "Missing or invalid X-Tuner-Token header.",
                ));
            }
        }
        return Ok(CallerContext {
            role: CallerRole::Host,
            csrf_token: state.token.clone(),
            can_edit: true,
        });
    }

    // Remote Cloudflare Tunnel contributor path.
    let host_no_port = normalize_hostname(&host_raw);
    let tunnel = state.tunnel.read().await;
    let host_allowed = tunnel.active
        && tunnel
            .allowed_hostname
            .as_deref()
            .is_some_and(|h| h == host_no_port);
    if !host_allowed {
        return Err(error_json(
            StatusCode::FORBIDDEN,
            "Forbidden Host header (tunnel inactive or unrecognized host).",
        ));
    }

    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let o_host = normalize_hostname(origin);
        if o_host != host_no_port {
            return Err(error_json(
                StatusCode::FORBIDDEN,
                "Cross-origin request blocked.",
            ));
        }
    }

    let Some(raw_cookie) = extract_session_cookie(headers) else {
        return Err(error_json(
            StatusCode::UNAUTHORIZED,
            "Contributor login required.",
        ));
    };
    let hash = sha256_hex(raw_cookie.as_bytes());
    let now = Instant::now();
    let Some(sess) = tunnel.sessions.get(&hash).filter(|s| s.expires_at > now) else {
        return Err(error_json(
            StatusCode::UNAUTHORIZED,
            "Contributor session expired or invalid.",
        ));
    };

    if require_token {
        let tok = headers
            .get("x-tuner-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !constant_time_eq(tok.as_bytes(), sess.csrf_token.as_bytes()) {
            return Err(error_json(
                StatusCode::FORBIDDEN,
                "Missing or invalid X-Tuner-Token header.",
            ));
        }
    }

    Ok(CallerContext {
        role: CallerRole::Contributor,
        csrf_token: sess.csrf_token.clone(),
        can_edit: tunnel.allow_contributor_edit,
    })
}

fn with_security_headers(mut res: Response, content_type: &'static str) -> Response {
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; object-src 'none'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    res
}

fn build_picker_items(matches: &[CachedMatch], q: Option<&str>) -> Vec<MatchPickerItem> {
    let needle = q.map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
    matches
        .iter()
        .rev()
        .filter(|m| {
            if needle.is_empty() {
                return true;
            }
            m.external_id.to_ascii_lowercase().contains(&needle)
                || m.parsed.map.to_ascii_lowercase().contains(&needle)
                || m.parsed.difficulty.to_ascii_lowercase().contains(&needle)
        })
        .take(80)
        .map(|m| MatchPickerItem {
            external_id: m.external_id.clone(),
            map: m.parsed.map.clone(),
            difficulty: m.parsed.difficulty.clone(),
            duration_secs: m.parsed.duration_secs,
            num_players: m.parsed.num_players,
            humans_won: m.parsed.humans_won,
            ended_at: m.ended_at.clone(),
        })
        .collect()
}

fn masked_env_values(
    env_map: &HashMap<String, String>,
    role: CallerRole,
) -> BTreeMap<String, String> {
    let defaults = default_env_map();
    let mut out = BTreeMap::new();
    for (k, def) in defaults {
        if is_secret_key(&k) {
            continue;
        }
        if role == CallerRole::Contributor && !CONTRIBUTOR_ALLOWED_KEYS.contains(&k.as_str()) {
            continue;
        }
        let val = env_map.get(&k).cloned().unwrap_or(def);
        out.insert(k, val);
    }
    out
}

async fn is_allowed_public_asset_host(state: &TunerState, headers: &HeaderMap) -> bool {
    let host_raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let has_cf = headers.contains_key("cf-connecting-ip");
    if !has_cf
        && (host_raw == format!("127.0.0.1:{}", state.port)
            || host_raw == format!("localhost:{}", state.port))
    {
        return true;
    }
    let host_no_port = normalize_hostname(&host_raw);
    let tunnel = state.tunnel.read().await;
    tunnel.active
        && tunnel
            .allowed_hostname
            .as_deref()
            .is_some_and(|h| h == host_no_port)
}

async fn tuner_index(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    match classify_and_verify(&state, &headers, false).await {
        Ok(caller) => {
            let role_str = match caller.role {
                CallerRole::Host => "host",
                CallerRole::Contributor => "contributor",
            };
            let html = INDEX_HTML
                .replace(TOKEN_PLACEHOLDER, &caller.csrf_token)
                .replace(ROLE_PLACEHOLDER, role_str)
                .replace(
                    CAN_EDIT_PLACEHOLDER,
                    if caller.can_edit { "true" } else { "false" },
                );
            with_security_headers(Html(html).into_response(), "text/html; charset=utf-8")
        }
        Err(resp) if resp.status() == StatusCode::UNAUTHORIZED => {
            with_security_headers(Html(LOGIN_HTML).into_response(), "text/html; charset=utf-8")
        }
        Err(resp) => resp,
    }
}

async fn tuner_css(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    if !is_allowed_public_asset_host(&state, &headers).await {
        return error_json(StatusCode::FORBIDDEN, "Forbidden Host header.");
    }
    with_security_headers(TUNER_CSS.into_response(), "text/css; charset=utf-8")
}

async fn tuner_js(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    if let Err(resp) = classify_and_verify(&state, &headers, false).await {
        return resp;
    }
    with_security_headers(
        TUNER_JS.into_response(),
        "application/javascript; charset=utf-8",
    )
}

async fn tuner_login_js(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    if !is_allowed_public_asset_host(&state, &headers).await {
        return error_json(StatusCode::FORBIDDEN, "Forbidden Host header.");
    }
    with_security_headers(
        LOGIN_JS.into_response(),
        "application/javascript; charset=utf-8",
    )
}

async fn api_login(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<LoginPayload>,
) -> Response {
    if !is_allowed_public_asset_host(&state, &headers).await {
        return error_json(StatusCode::FORBIDDEN, "Forbidden Host header.");
    }
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && !matches!(sfs.trim(), "same-origin" | "none")
    {
        return error_json(StatusCode::FORBIDDEN, "Cross-site login blocked.");
    }

    let ip_key = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "tunnel".to_string());

    let mut tunnel = state.tunnel.write().await;
    if !tunnel.active || tunnel.password_sha256.is_none() {
        return error_json(StatusCode::FORBIDDEN, "Shared tunnel is not active.");
    }

    let now = Instant::now();
    let cutoff = now.checked_sub(RATE_WINDOW).unwrap_or(now);
    tunnel.fail_global.retain(|t| *t > cutoff);
    if tunnel.fail_global.len() >= MAX_FAILS_GLOBAL {
        return error_json(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed login attempts. Try again in a few minutes.",
        );
    }
    let ip_fails = tunnel.fail_by_ip.entry(ip_key.clone()).or_default();
    ip_fails.retain(|t| *t > cutoff);
    if ip_fails.len() >= MAX_FAILS_PER_IP {
        return error_json(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed attempts from this IP. Wait 5 minutes.",
        );
    }

    let expected = tunnel.password_sha256.clone().unwrap_or_default();
    let provided_hash = sha256_hex(payload.password.as_bytes());
    if !constant_time_eq(provided_hash.as_bytes(), expected.as_bytes()) {
        tunnel.fail_global.push_back(now);
        tunnel.fail_by_ip.entry(ip_key).or_default().push_back(now);
        return error_json(StatusCode::UNAUTHORIZED, "Invalid contributor password.");
    }

    // Mint contributor session cookie + per-session CSRF token.
    let raw_session = generate_token();
    let csrf_token = generate_token();
    let session_hash = sha256_hex(raw_session.as_bytes());
    tunnel.sessions.retain(|_, s| s.expires_at > now);
    tunnel.sessions.insert(
        session_hash,
        ContributorSession {
            csrf_token,
            expires_at: now + SESSION_TTL,
        },
    );

    let https = is_https_request(&headers);
    let cookie = if https {
        format!(
            "{SESSION_COOKIE_HTTPS}={raw_session}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age={}",
            SESSION_TTL.as_secs()
        )
    } else {
        format!(
            "{SESSION_COOKIE_HTTP}={raw_session}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
            SESSION_TTL.as_secs()
        )
    };
    let mut res = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        res.headers_mut().insert(header::SET_COOKIE, hv);
    }
    res
}

async fn api_logout(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    if let Err(resp) = classify_and_verify(&state, &headers, true).await {
        return resp;
    }
    if let Some(raw_cookie) = extract_session_cookie(&headers) {
        let hash = sha256_hex(raw_cookie.as_bytes());
        state.tunnel.write().await.sessions.remove(&hash);
    }
    let https = is_https_request(&headers);
    let cookie = if https {
        format!("{SESSION_COOKIE_HTTPS}=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0")
    } else {
        format!("{SESSION_COOKIE_HTTP}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")
    };
    let mut res = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        res.headers_mut().insert(header::SET_COOKIE, hv);
    }
    res
}

async fn api_state(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Query(q): Query<MatchSearchQuery>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let inner = state.inner.read().await;
    let tunnel_dto = if caller.role == CallerRole::Host {
        Some(state.tunnel.read().await.status())
    } else {
        None
    };
    let resp = StateResponse {
        role: match caller.role {
            CallerRole::Host => "host",
            CallerRole::Contributor => "contributor",
        },
        can_edit: caller.can_edit,
        env_path: if caller.role == CallerRole::Host {
            state.env_path.display().to_string()
        } else {
            ".env (host)".to_string()
        },
        env_exists: state.env_path.exists(),
        db_path: if caller.role == CallerRole::Host {
            state
                .db_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| ":memory:".to_string())
        } else {
            "host SQLite".to_string()
        },
        db_exists: state.db_path.as_ref().is_some_and(|p| p.exists()),
        total_matches: inner.matches.len(),
        total_players: inner.baseline_sim.total_players,
        ranked_clans: inner.baseline_sim.ranked_clans_count,
        values: masked_env_values(&inner.env_map, caller.role),
        defaults: default_env_map(),
        secret_status: if caller.role == CallerRole::Host {
            secret_status(&inner.env_map)
        } else {
            SecretStatus {
                admin_password_set: false,
                admin_password_mode: "restricted",
            }
        },
        baseline_elo: inner.baseline_cfg.clone(),
        default_elo: EloConfig::default(),
        matches: build_picker_items(&inner.matches, q.q.as_deref()),
        tunnel: tunnel_dto,
    };
    Json(resp).into_response()
}

async fn api_tunnel_status(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Only the local host can manage Cloudflare Tunnels.",
        );
    }
    let status = state.tunnel.read().await.status();
    Json(status).into_response()
}

async fn start_cloudflared_tunnel(
    state: &TunerState,
    password_sha256: String,
    allow_contributor_edit: bool,
    tunnel_token: Option<String>,
    tunnel_hostname: Option<String>,
) -> Result<TunnelStatusDto, String> {
    let bin = {
        let mut t = state.tunnel.write().await;
        t.stop_sync();
        t.last_error = None;
        t.cloudflared_bin.clone()
    };

    let token_clean = tunnel_token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let host_clean = tunnel_hostname
        .map(|s| normalize_hostname(&s))
        .filter(|s| !s.is_empty());

    let (mode, mut cmd) = if let Some(ref tok) = token_clean {
        if host_clean.is_none() {
            return Err(
                "Named Cloudflare Tunnel requires a Tunnel Hostname (e.g. tuner.yourdomain.com)."
                    .to_string(),
            );
        }
        let mut c = Command::new(&bin);
        c.args(["tunnel", "--no-autoupdate", "run", "--token", tok]);
        ("named", c)
    } else {
        let mut c = Command::new(&bin);
        c.args([
            "tunnel",
            "--no-autoupdate",
            "--url",
            &format!("http://127.0.0.1:{}", state.port),
        ]);
        ("quick", c)
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!(
                "`{bin}` was not found on PATH. Install Cloudflare Tunnel CLI via `winget install Cloudflare.cloudflared` (or pass `--cloudflared-bin <path>`)."
            )
        } else {
            format!("Failed to launch `{bin}`: {e}")
        }
    })?;

    let stderr = child.stderr.take();
    let initial_url = host_clean.as_ref().map(|h| format!("https://{h}"));

    {
        let mut t = state.tunnel.write().await;
        t.active = true;
        t.mode = mode;
        t.password_sha256 = Some(password_sha256);
        t.allow_contributor_edit = allow_contributor_edit;
        t.allowed_hostname = host_clean.clone();
        t.public_url = initial_url;
        t.child = Some(child);
    }

    if let Some(err_pipe) = stderr {
        let tunnel_arc = Arc::clone(&state.tunnel);
        tokio::spawn(async move {
            let mut reader = BufReader::new(err_pipe).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if let Some((url, host)) = extract_trycloudflare_url(&line) {
                    let mut t = tunnel_arc.write().await;
                    if t.active && t.mode == "quick" {
                        info!(url = %url, "Cloudflare Quick Tunnel ready — share this URL with your contributor password");
                        t.public_url = Some(url);
                        t.allowed_hostname = Some(host);
                    }
                } else if line.to_ascii_lowercase().contains("failed")
                    || line.to_ascii_lowercase().contains("error")
                {
                    let mut t = tunnel_arc.write().await;
                    if t.public_url.is_none() {
                        t.last_error = Some(line.chars().take(240).collect());
                    }
                }
            }
            let mut t = tunnel_arc.write().await;
            if t.active {
                warn!("cloudflared process exited; closing tunnel access");
                t.active = false;
                t.mode = "off";
                t.child = None;
                t.sessions.clear();
            }
        });
    }

    // For Quick Tunnels, wait briefly (up to 6s) for cloudflared to emit the trycloudflare URL.
    if mode == "quick" {
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let t = state.tunnel.read().await;
            if t.public_url.is_some() || !t.active {
                break;
            }
        }
    }

    Ok(state.tunnel.read().await.status())
}

async fn api_tunnel_start(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<StartTunnelPayload>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Only the local host can start a Cloudflare Tunnel.",
        );
    }
    if payload.password.len() < 8 {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Contributor tunnel password must be at least 8 characters.",
        );
    }
    let pw_hash = sha256_hex(payload.password.as_bytes());
    match start_cloudflared_tunnel(
        &state,
        pw_hash,
        payload.allow_contributor_edit,
        payload.tunnel_token,
        payload.tunnel_hostname,
    )
    .await
    {
        Ok(status) => Json(status).into_response(),
        Err(msg) => error_json(StatusCode::BAD_REQUEST, msg),
    }
}

async fn api_tunnel_stop(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Only the local host can stop the Cloudflare Tunnel.",
        );
    }
    let mut t = state.tunnel.write().await;
    t.stop_sync();
    t.last_error = None;
    Json(t.status()).into_response()
}

async fn api_tunnel_revoke(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Only the local host can revoke contributor sessions.",
        );
    }
    let mut t = state.tunnel.write().await;
    let count = t.sessions.len();
    t.sessions.clear();
    Json(serde_json::json!({ "ok": true, "revoked": count, "tunnel": t.status() })).into_response()
}

async fn api_hash_password(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<HashPasswordPayload>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Only the local host can generate admin password hashes.",
        );
    }
    if payload.password.len() < 8 {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Password must be at least 8 characters.",
        );
    }
    let sha256 = sha256_hex(payload.password.as_bytes());
    Json(serde_json::json!({ "sha256": sha256 })).into_response()
}

async fn api_env_preview(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<EnvUpdatePayload>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let inner = state.inner.read().await;
    let (updates, remove_keys) =
        match sanitize_env_key_value_updates(&payload, &inner.env_map, caller.role) {
            Ok(ok) => ok,
            Err(msg) => return error_json(StatusCode::BAD_REQUEST, msg),
        };
    let merged_text = merge_env_text(&inner.env_raw, &updates, &remove_keys);
    let diff = build_diff_preview(&inner.env_raw, &merged_text);
    let new_hash = if caller.role == CallerRole::Host {
        updates.get("ADMIN_PASSWORD_SHA256").map(String::as_str)
    } else {
        None
    };
    let vm_snippet = build_vm_snippet(&updates, new_hash);
    Json(serde_json::json!({
        "diff": diff,
        "vmSnippet": vm_snippet,
    }))
    .into_response()
}

async fn api_env_save(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<EnvUpdatePayload>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if !caller.can_edit {
        return error_json(
            StatusCode::FORBIDDEN,
            "This shared session is read-only (host disabled .env saving for contributors).",
        );
    }
    let mut inner = state.inner.write().await;
    let (updates, remove_keys) =
        match sanitize_env_key_value_updates(&payload, &inner.env_map, caller.role) {
            Ok(ok) => ok,
            Err(msg) => return error_json(StatusCode::BAD_REQUEST, msg),
        };
    let merged_text = merge_env_text(&inner.env_raw, &updates, &remove_keys);
    let diff = build_diff_preview(&inner.env_raw, &merged_text);
    let backup = match write_env_atomically(&state.env_path, &merged_text) {
        Ok(b) => b,
        Err(msg) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, msg),
    };

    let new_map = parse_env_text(&merged_text);
    let new_elo = EloConfig::from_map(&new_map);
    if new_elo != inner.baseline_cfg {
        inner.baseline_sim = db::simulate_replay_in_memory(&inner.matches, &new_elo);
        inner.baseline_cfg = new_elo.clone();
    }
    inner.env_raw = merged_text;
    inner.env_map = new_map;

    Json(serde_json::json!({
        "ok": true,
        "backupPath": if caller.role == CallerRole::Host { backup.map(|p| p.display().to_string()) } else { None },
        "diff": diff,
        "secretStatus": if caller.role == CallerRole::Host { secret_status(&inner.env_map) } else { SecretStatus { admin_password_set: false, admin_password_mode: "restricted" } },
        "values": masked_env_values(&inner.env_map, caller.role),
        "baselineElo": inner.baseline_cfg,
    }))
    .into_response()
}

async fn api_simulate_replay(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<SimulateReplayPayload>,
) -> Response {
    if let Err(resp) = classify_and_verify(&state, &headers, true).await {
        return resp;
    }
    if let Err(msg) = payload.elo.validate() {
        return error_json(StatusCode::BAD_REQUEST, msg);
    }
    let started = Instant::now();
    let inner = state.inner.read().await;
    let candidate = db::simulate_replay_in_memory(&inner.matches, &payload.elo);
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let diff = db::diff_simulations(&inner.baseline_sim, &candidate, 50, 25, elapsed_ms);
    Json(diff).into_response()
}

async fn api_simulate_match(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<SimulateMatchPayload>,
) -> Response {
    if let Err(resp) = classify_and_verify(&state, &headers, true).await {
        return resp;
    }
    if let Err(msg) = payload.elo.validate() {
        return error_json(StatusCode::BAD_REQUEST, msg);
    }
    let inner = state.inner.read().await;
    let Some(cmp) = db::simulate_single_match(
        &inner.matches,
        payload.match_id.trim(),
        &inner.baseline_cfg,
        &payload.elo,
    ) else {
        return error_json(StatusCode::NOT_FOUND, "Match not found in local database.");
    };
    Json(cmp).into_response()
}

async fn api_replay_apply(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<ApplyReplayPayload>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if !caller.can_edit {
        return error_json(
            StatusCode::FORBIDDEN,
            "This shared session is read-only (host disabled DB replay for contributors).",
        );
    }
    if !payload.confirm {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Confirmation flag `confirm: true` is required to replay the local database.",
        );
    }
    if let Err(msg) = payload.elo.validate() {
        return error_json(StatusCode::BAD_REQUEST, msg);
    }

    let mut inner = state.inner.write().await;

    let db_backup = if let Some(ref db_path) = state.db_path
        && db_path.exists()
    {
        let stamp = Utc::now().format("%Y%m%d-%H%M%S");
        let name = db_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("hvn-elo.db");
        let bak = db_path.with_file_name(format!("{name}.pre-replay-{stamp}.bak"));
        if let Err(e) = std::fs::copy(db_path, &bak) {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to back up local SQLite database: {e}"),
            );
        }
        Some(bak.display().to_string())
    } else {
        None
    };

    let mut env_vals = payload.env_values.unwrap_or_default();
    for (k, v) in payload.elo.to_env_pairs() {
        env_vals.insert(k.to_string(), v);
    }
    let env_payload = EnvUpdatePayload {
        values: env_vals,
        new_admin_password: None,
        new_admin_password_sha256: None,
        clear_admin_password: false,
    };
    let (updates, remove_keys) =
        match sanitize_env_key_value_updates(&env_payload, &inner.env_map, caller.role) {
            Ok(ok) => ok,
            Err(msg) => return error_json(StatusCode::BAD_REQUEST, msg),
        };
    let merged_text = merge_env_text(&inner.env_raw, &updates, &remove_keys);
    let env_backup = match write_env_atomically(&state.env_path, &merged_text) {
        Ok(b) => b.map(|p| p.display().to_string()),
        Err(msg) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, msg),
    };

    let started = Instant::now();
    let summary = match db::replay_all_matches_with_config(&state.pool, &payload.elo).await {
        Ok(s) => s,
        Err(e) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Replay failed: {e}"),
            );
        }
    };
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    inner.env_raw = merged_text;
    inner.env_map = parse_env_text(&inner.env_raw);
    inner.baseline_cfg = payload.elo.clone();
    inner.baseline_sim = db::simulate_replay_in_memory(&inner.matches, &inner.baseline_cfg);

    Json(serde_json::json!({
        "ok": true,
        "dbBackup": if caller.role == CallerRole::Host { db_backup } else { None },
        "envBackup": if caller.role == CallerRole::Host { env_backup } else { None },
        "elapsedMs": (elapsed_ms * 100.0).round() / 100.0,
        "summary": {
            "totalMatches": summary.total_matches,
            "ratedMatches": summary.rated_matches,
            "unratedMatches": summary.unrated_matches,
            "players": summary.players,
            "nations": summary.nations,
        },
        "baselineElo": inner.baseline_cfg,
        "values": masked_env_values(&inner.env_map, caller.role),
    }))
    .into_response()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteSshConfig {
    host: String,
    user: String,
    port: u16,
    key_path: String,
    remote_env: String,
    service: String,
    #[serde(default)]
    inline_key_set: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteEnvPushPayload {
    confirm: bool,
    values: HashMap<String, String>,
    #[serde(default)]
    new_admin_password_sha256: Option<String>,
    #[serde(default)]
    restart_service: bool,
    #[serde(default)]
    ssh: Option<RemoteSshConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteActionPayload {
    action: String, // "backup" | "restart" | "replay" | "logs"
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    ssh: Option<RemoteSshConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteSshOverride {
    #[serde(default)]
    ssh: Option<RemoteSshConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemotePullPayload {
    #[serde(default)]
    ssh: Option<RemoteSshConfig>,
    #[serde(default)]
    local_values: Option<HashMap<String, String>>,
}

fn read_remote_ssh_config(env_map: &HashMap<String, String>) -> RemoteSshConfig {
    let pick = |keys: &[&str], def: &str| {
        for k in keys {
            if let Some(v) = env_map.get(*k).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                return v.to_string();
            }
        }
        def.to_string()
    };
    let port = pick(&["DEPLOY_PORT", "SSH_PORT"], "22")
        .parse::<u16>()
        .ok()
        .filter(|&p| p > 0)
        .unwrap_or(22);
    let inline_key_set = env_map
        .get("DEPLOY_SSH_KEY")
        .is_some_and(|v| !v.trim().is_empty());
    RemoteSshConfig {
        host: pick(&["DEPLOY_HOST", "SSH_HOST"], "144.22.139.141"),
        user: pick(&["DEPLOY_USER", "SSH_USER"], "opc"),
        port,
        key_path: pick(&["DEPLOY_SSH_KEY_PATH", "SSH_KEY_PATH", "SSH_KEY"], ""),
        remote_env: pick(&["DEPLOY_REMOTE_ENV"], "/opt/hvn-elo/.env"),
        service: pick(&["DEPLOY_REMOTE_SERVICE"], "hvn-elo.service"),
        inline_key_set,
    }
}

fn validate_remote_ssh_config(cfg: &RemoteSshConfig) -> Result<(), String> {
    let h = cfg.host.trim();
    if h.is_empty()
        || h.starts_with('-')
        || !h
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
    {
        return Err("Invalid SSH host (letters, digits, '.', '-', ':' only).".to_string());
    }
    let u = cfg.user.trim();
    if u.is_empty()
        || u.starts_with('-')
        || !u
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("Invalid SSH username.".to_string());
    }
    if cfg.port == 0 {
        return Err("SSH port must be between 1 and 65535.".to_string());
    }
    let env_p = cfg.remote_env.trim();
    if !env_p.starts_with('/')
        || env_p.contains("..")
        || !env_p
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
    {
        return Err(
            "Remote .env path must be a clean absolute Linux path (e.g. /opt/hvn-elo/.env)."
                .to_string(),
        );
    }
    let svc = cfg.service.trim();
    if svc.is_empty()
        || svc.starts_with('-')
        || !svc
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'))
    {
        return Err("Invalid systemd service name.".to_string());
    }
    Ok(())
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME"))
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

async fn run_ssh_script(
    cfg: &RemoteSshConfig,
    inline_key: Option<&str>,
    script: &str,
    timeout_secs: u64,
) -> Result<(i32, String, String), String> {
    validate_remote_ssh_config(cfg)?;

    let mut temp_key_path: Option<PathBuf> = None;
    let key_arg: Option<PathBuf> = if !cfg.key_path.trim().is_empty() {
        let p = expand_tilde_path(&cfg.key_path);
        if !p.exists() {
            return Err(format!("SSH key file not found at '{}'.", p.display()));
        }
        Some(p)
    } else if let Some(raw_key) = inline_key.map(str::trim).filter(|s| !s.is_empty()) {
        // Support literal \n sequences if stored on one line in .env.
        let normalized = raw_key.replace("\\n", "\n");
        let tmp = std::env::temp_dir().join(format!(
            "hvn-tuner-ssh-{}-{}.key",
            std::process::id(),
            &generate_token()[..12]
        ));
        let content = if normalized.ends_with('\n') {
            normalized
        } else {
            format!("{normalized}\n")
        };
        std::fs::write(&tmp, content)
            .map_err(|e| format!("Failed to stage temporary SSH key: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        temp_key_path = Some(tmp.clone());
        Some(tmp)
    } else {
        None
    };

    let mut cmd = Command::new("ssh");
    if let Some(ref kp) = key_arg {
        cmd.arg("-i").arg(kp);
    }
    cmd.args([
        "-p",
        &cfg.port.to_string(),
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-o",
        "ConnectTimeout=15",
        "-o",
        "ConnectionAttempts=1",
        "-o",
        "ServerAliveInterval=20",
        "-o",
        "ServerAliveCountMax=12",
        "-T",
        &format!("{}@{}", cfg.user.trim(), cfg.host.trim()),
        "bash -s",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            if let Some(p) = temp_key_path {
                let _ = std::fs::remove_file(p);
            }
            return Err(format!("Failed to launch OpenSSH (`ssh`): {e}"));
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(script.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let waited =
        tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait_with_output()).await;

    if let Some(p) = temp_key_path {
        let _ = std::fs::remove_file(p);
    }

    let output = match waited {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return Err(format!("SSH execution error: {e}")),
        Err(_) => return Err(format!("SSH command timed out after {timeout_secs}s.")),
    };

    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    Ok((code, stdout, stderr))
}

fn redact_log_output(raw: &str) -> String {
    raw.lines()
        .map(|line| {
            if let Some((left, _)) = line.split_once('=')
                && is_secret_key(left.trim())
            {
                return format!("{}=<redacted>", left.trim());
            }
            line.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn api_remote_config(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Production SSH controls are strictly restricted to the local host.",
        );
    }
    let inner = state.inner.read().await;
    let cfg = read_remote_ssh_config(&inner.env_map);
    Json(cfg).into_response()
}

async fn api_remote_config_save(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(cfg): Json<RemoteSshConfig>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Production SSH controls are strictly restricted to the local host.",
        );
    }
    if let Err(msg) = validate_remote_ssh_config(&cfg) {
        return error_json(StatusCode::BAD_REQUEST, msg);
    }
    let mut inner = state.inner.write().await;
    let mut updates = BTreeMap::new();
    updates.insert("DEPLOY_HOST".to_string(), cfg.host.trim().to_string());
    updates.insert("DEPLOY_USER".to_string(), cfg.user.trim().to_string());
    updates.insert("DEPLOY_PORT".to_string(), cfg.port.to_string());
    updates.insert(
        "DEPLOY_REMOTE_ENV".to_string(),
        cfg.remote_env.trim().to_string(),
    );
    updates.insert(
        "DEPLOY_REMOTE_SERVICE".to_string(),
        cfg.service.trim().to_string(),
    );
    let mut remove_keys: Vec<&str> = Vec::new();
    if cfg.key_path.trim().is_empty() {
        remove_keys.push("DEPLOY_SSH_KEY_PATH");
    } else {
        updates.insert(
            "DEPLOY_SSH_KEY_PATH".to_string(),
            cfg.key_path.trim().to_string(),
        );
    }
    let merged = merge_env_text(&inner.env_raw, &updates, &remove_keys);
    let backup = match write_env_atomically(&state.env_path, &merged) {
        Ok(b) => b,
        Err(msg) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, msg),
    };
    inner.env_raw = merged;
    inner.env_map = parse_env_text(&inner.env_raw);
    Json(serde_json::json!({
        "ok": true,
        "backupPath": backup.map(|p| p.display().to_string()),
        "ssh": read_remote_ssh_config(&inner.env_map),
    }))
    .into_response()
}

async fn resolve_ssh_and_inline_key(
    state: &TunerState,
    override_cfg: Option<RemoteSshConfig>,
) -> (RemoteSshConfig, Option<String>) {
    let inner = state.inner.read().await;
    let cfg = override_cfg.unwrap_or_else(|| read_remote_ssh_config(&inner.env_map));
    let inline_key = inner.env_map.get("DEPLOY_SSH_KEY").cloned();
    (cfg, inline_key)
}

async fn api_remote_test(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<RemoteSshOverride>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Production SSH controls are strictly restricted to the local host.",
        );
    }
    let (cfg, inline_key) = resolve_ssh_and_inline_key(&state, payload.ssh).await;
    let script = format!(
        "set -euo pipefail\n\
         echo \"USER=$(whoami)\"\n\
         echo \"HOST=$(hostname)\"\n\
         echo \"ARCH=$(uname -m)\"\n\
         echo \"SERVICE=$(systemctl is-active '{}' 2>/dev/null || echo unknown)\"\n\
         echo \"ENV_EXISTS=$(sudo test -f '{}' && echo yes || echo no)\"\n\
         echo \"DISK=$(df -h / | awk 'NR==2{{print $3 \" / \" $2 \" (\" $5 \")\"}}')\"\n\
         echo \"HEALTH=$(curl -fsS --max-time 5 http://127.0.0.1:8080/api/health 2>/dev/null || curl -fsS --max-time 5 http://127.0.0.1/api/health 2>/dev/null || echo unreachable)\"\n",
        cfg.service.trim(),
        cfg.remote_env.trim()
    );
    let started = Instant::now();
    match run_ssh_script(&cfg, inline_key.as_deref(), &script, 25).await {
        Ok((0, stdout, _)) => {
            let mut info = BTreeMap::new();
            for line in stdout.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    info.insert(k.to_string(), v.to_string());
                }
            }
            Json(serde_json::json!({
                "ok": true,
                "elapsedMs": (started.elapsed().as_secs_f64() * 1000.0).round(),
                "info": info,
            }))
            .into_response()
        }
        Ok((code, stdout, stderr)) => error_json(
            StatusCode::BAD_GATEWAY,
            format!(
                "SSH exited with code {code}: {}",
                redact_log_output(if stderr.trim().is_empty() {
                    stdout.trim()
                } else {
                    stderr.trim()
                })
            ),
        ),
        Err(msg) => error_json(StatusCode::BAD_GATEWAY, msg),
    }
}

async fn api_remote_env_pull(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<RemotePullPayload>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Production SSH controls are strictly restricted to the local host.",
        );
    }
    let (cfg, inline_key) = resolve_ssh_and_inline_key(&state, payload.ssh).await;
    let script = format!(
        "set -euo pipefail\n\
         if sudo test -f '{0}'; then sudo cat '{0}'; fi\n",
        cfg.remote_env.trim()
    );
    match run_ssh_script(&cfg, inline_key.as_deref(), &script, 25).await {
        Ok((0, remote_raw, _)) => {
            let remote_map = parse_env_text(&remote_raw);
            let mut safe_values = BTreeMap::new();
            for (k, v) in &remote_map {
                if !is_secret_key(k) {
                    safe_values.insert(k.clone(), v.clone());
                }
            }
            let diff_vs_local = if let Some(local_vals) = payload.local_values {
                let mut local_updates = BTreeMap::new();
                for (k, v) in local_vals {
                    if !matches!(k.as_str(), "HOST" | "PORT" | "DATABASE_URL" | "PUBLIC_DIR")
                        && !is_secret_key(&k)
                        && !v.trim().is_empty()
                    {
                        local_updates.insert(k, v);
                    }
                }
                let merged_preview = merge_env_text(&remote_raw, &local_updates, &[]);
                build_diff_preview(&remote_raw, &merged_preview)
            } else {
                String::new()
            };
            Json(serde_json::json!({
                "ok": true,
                "remoteEnv": cfg.remote_env,
                "values": safe_values,
                "secretStatus": secret_status(&remote_map),
                "remoteElo": EloConfig::from_map(&remote_map),
                "diffVsLocal": diff_vs_local,
            }))
            .into_response()
        }
        Ok((code, _, stderr)) => error_json(
            StatusCode::BAD_GATEWAY,
            format!(
                "SSH pull failed (exit {code}): {}",
                redact_log_output(stderr.trim())
            ),
        ),
        Err(msg) => error_json(StatusCode::BAD_GATEWAY, msg),
    }
}

async fn api_remote_env_push(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<RemoteEnvPushPayload>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Production SSH controls are strictly restricted to the local host.",
        );
    }
    if !payload.confirm {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Confirmation flag `confirm: true` is required to write remote /opt/hvn-elo/.env.",
        );
    }
    let (cfg, inline_key) = resolve_ssh_and_inline_key(&state, payload.ssh).await;

    // 1. Read existing remote .env so we preserve remote DATABASE_URL, secrets, and comments.
    let read_script = format!(
        "set -euo pipefail\nif sudo test -f '{0}'; then sudo cat '{0}'; fi\n",
        cfg.remote_env.trim()
    );
    let remote_raw = match run_ssh_script(&cfg, inline_key.as_deref(), &read_script, 25).await {
        Ok((0, stdout, _)) => stdout,
        Ok((code, _, stderr)) => {
            return error_json(
                StatusCode::BAD_GATEWAY,
                format!(
                    "Failed to read remote .env (exit {code}): {}",
                    redact_log_output(stderr.trim())
                ),
            );
        }
        Err(msg) => return error_json(StatusCode::BAD_GATEWAY, msg),
    };
    let remote_map = parse_env_text(&remote_raw);

    // Filter out local-only path/bind keys so we never clobber production VM paths.
    let mut filtered_values = HashMap::new();
    for (k, v) in payload.values {
        if matches!(
            k.as_str(),
            "HOST"
                | "PORT"
                | "DATABASE_URL"
                | "PUBLIC_DIR"
                | "DEPLOY_HOST"
                | "DEPLOY_USER"
                | "DEPLOY_PORT"
                | "DEPLOY_SSH_KEY_PATH"
                | "DEPLOY_REMOTE_ENV"
                | "DEPLOY_REMOTE_SERVICE"
        ) {
            continue;
        }
        filtered_values.insert(k, v);
    }

    let env_payload = EnvUpdatePayload {
        values: filtered_values,
        new_admin_password: None,
        new_admin_password_sha256: payload.new_admin_password_sha256,
        clear_admin_password: false,
    };
    let (updates, remove_keys) =
        match sanitize_env_key_value_updates(&env_payload, &remote_map, CallerRole::Host) {
            Ok(ok) => ok,
            Err(msg) => return error_json(StatusCode::BAD_REQUEST, msg),
        };
    let merged = merge_env_text(&remote_raw, &updates, &remove_keys);
    let diff = build_diff_preview(&remote_raw, &merged);

    // 2. Atomically back up and write remote .env via heredoc with unique sentinel.
    let sentinel = format!("HVN_ENV_EOF_{}", &generate_token()[..16]);
    let restart_block = if payload.restart_service {
        format!(
            "sudo systemctl restart '{0}'\nsleep 2\necho \"SERVICE=$(systemctl is-active '{0}' || echo failed)\"\n",
            cfg.service.trim()
        )
    } else {
        "echo \"SERVICE=not-restarted\"\n".to_string()
    };
    let write_script = format!(
        "set -euo pipefail\n\
         ENV_FILE='{env}'\n\
         STAMP=$(date -u +%Y%m%d-%H%M%S)\n\
         if sudo test -f \"$ENV_FILE\"; then\n\
           sudo cp -a \"$ENV_FILE\" \"${{ENV_FILE}}.bak.${{STAMP}}\"\n\
           echo \"BACKUP=${{ENV_FILE}}.bak.${{STAMP}}\"\n\
         fi\n\
         TMP_FILE=$(mktemp)\n\
         cat <<'{sentinel}' > \"$TMP_FILE\"\n\
{merged}{sentinel}\n\
         sudo install -m 0640 -o hvn-elo -g hvn-elo \"$TMP_FILE\" \"$ENV_FILE\" 2>/dev/null || sudo install -m 0640 \"$TMP_FILE\" \"$ENV_FILE\"\n\
         rm -f \"$TMP_FILE\"\n\
         {restart_block}",
        env = cfg.remote_env.trim(),
        sentinel = sentinel,
        merged = merged,
        restart_block = restart_block
    );

    match run_ssh_script(&cfg, inline_key.as_deref(), &write_script, 45).await {
        Ok((0, stdout, _)) => Json(serde_json::json!({
            "ok": true,
            "diff": diff,
            "output": redact_log_output(stdout.trim()),
        }))
        .into_response(),
        Ok((code, stdout, stderr)) => error_json(
            StatusCode::BAD_GATEWAY,
            format!(
                "Remote .env push failed (exit {code}): {}",
                redact_log_output(if stderr.trim().is_empty() {
                    stdout.trim()
                } else {
                    stderr.trim()
                })
            ),
        ),
        Err(msg) => error_json(StatusCode::BAD_GATEWAY, msg),
    }
}

async fn api_remote_action(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<RemoteActionPayload>,
) -> Response {
    let caller = match classify_and_verify(&state, &headers, true).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if caller.role != CallerRole::Host {
        return error_json(
            StatusCode::FORBIDDEN,
            "Production SSH controls are strictly restricted to the local host.",
        );
    }
    let action = payload.action.trim().to_ascii_lowercase();
    if matches!(action.as_str(), "restart" | "replay") && !payload.confirm {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Confirmation flag `confirm: true` is required for restart/replay.",
        );
    }
    let (cfg, inline_key) = resolve_ssh_and_inline_key(&state, payload.ssh).await;
    let svc = cfg.service.trim();
    let (script, timeout_secs) = match action.as_str() {
        "backup" => (
            "set -euo pipefail\nsudo /opt/hvn-elo/bin/hvn-elo-backup.sh\nls -lh /var/backups/hvn-elo/ | tail -n 5\n".to_string(),
            60,
        ),
        "restart" => (
            format!("set -euo pipefail\nsudo systemctl restart '{svc}'\nsleep 2\nsystemctl is-active '{svc}'\ncurl -fsS --max-time 5 http://127.0.0.1:8080/api/health 2>/dev/null || true\n"),
            45,
        ),
        "replay" => (
            format!(
                "set -euo pipefail\n\
                 echo '==> 1/4 Running online SQLite backup...'\n\
                 sudo /opt/hvn-elo/bin/hvn-elo-backup.sh\n\
                 echo '==> 2/4 Stopping {svc}...'\n\
                 sudo systemctl stop '{svc}'\n\
                 echo '==> 3/4 Running deterministic --replay...'\n\
                 sudo -u hvn-elo bash -c 'cd /opt/hvn-elo && export DATABASE_URL=\"sqlite:///var/lib/hvn-elo/hvn-elo.db?mode=rwc\" && set -a && [ -f \"{env}\" ] && . \"{env}\" && set +a && /opt/hvn-elo/bin/hvn-elo --replay' || {{ sudo systemctl start '{svc}'; exit 1; }}\n\
                 echo '==> 4/4 Starting {svc}...'\n\
                 sudo systemctl start '{svc}'\n\
                 sleep 2\n\
                 systemctl is-active '{svc}'\n",
                svc = svc,
                env = cfg.remote_env.trim()
            ),
            300,
        ),
        "logs" => (
            format!("set -euo pipefail\nsudo journalctl -u '{svc}' -n 60 --no-pager\n"),
            20,
        ),
        _ => {
            return error_json(
                StatusCode::BAD_REQUEST,
                "Invalid action. Use 'backup', 'restart', 'replay', or 'logs'.",
            );
        }
    };

    let started = Instant::now();
    match run_ssh_script(&cfg, inline_key.as_deref(), &script, timeout_secs).await {
        Ok((0, stdout, stderr)) => {
            let combined = if stderr.trim().is_empty() {
                stdout
            } else {
                format!("{stdout}\n{stderr}")
            };
            Json(serde_json::json!({
                "ok": true,
                "action": action,
                "elapsedMs": (started.elapsed().as_secs_f64() * 1000.0).round(),
                "output": redact_log_output(combined.trim()),
            }))
            .into_response()
        }
        Ok((code, stdout, stderr)) => error_json(
            StatusCode::BAD_GATEWAY,
            format!(
                "Remote action '{action}' failed (exit {code}): {}",
                redact_log_output(if stderr.trim().is_empty() {
                    stdout.trim()
                } else {
                    stderr.trim()
                })
            ),
        ),
        Err(msg) => error_json(StatusCode::BAD_GATEWAY, msg),
    }
}

pub async fn build_tuner_router(
    pool: SqlitePool,
    env_path: PathBuf,
    database_url: &str,
    port: u16,
    cloudflared_bin: String,
) -> Result<(Router, String, TunerState), sqlx::Error> {
    let env_raw = std::fs::read_to_string(&env_path).unwrap_or_default();
    let env_map = parse_env_text(&env_raw);
    let baseline_cfg = EloConfig::from_map(&env_map);
    let matches = db::load_chronological_matches(&pool).await?;
    let baseline_sim = db::simulate_replay_in_memory(&matches, &baseline_cfg);
    let token = generate_token();

    let state = TunerState {
        pool,
        env_path,
        db_path: extract_sqlite_file_path(database_url),
        port,
        token: token.clone(),
        inner: Arc::new(RwLock::new(CachedSimState {
            matches,
            baseline_cfg,
            baseline_sim,
            env_raw,
            env_map,
        })),
        tunnel: Arc::new(RwLock::new(TunnelRuntime::new(cloudflared_bin))),
    };

    let router = Router::new()
        .route("/", get(tuner_index))
        .route("/tuner.css", get(tuner_css))
        .route("/tuner.js", get(tuner_js))
        .route("/tuner-login.js", get(tuner_login_js))
        .route("/tuner/api/login", post(api_login))
        .route("/tuner/api/logout", post(api_logout))
        .route("/tuner/api/state", get(api_state))
        .route("/tuner/api/tunnel/status", get(api_tunnel_status))
        .route("/tuner/api/tunnel/start", post(api_tunnel_start))
        .route("/tuner/api/tunnel/stop", post(api_tunnel_stop))
        .route("/tuner/api/tunnel/revoke", post(api_tunnel_revoke))
        .route("/tuner/api/hash-password", post(api_hash_password))
        .route("/tuner/api/env/preview", post(api_env_preview))
        .route("/tuner/api/env/save", post(api_env_save))
        .route("/tuner/api/simulate/replay", post(api_simulate_replay))
        .route("/tuner/api/simulate/match", post(api_simulate_match))
        .route("/tuner/api/replay/apply", post(api_replay_apply))
        .route("/tuner/api/remote/config", get(api_remote_config))
        .route(
            "/tuner/api/remote/config/save",
            post(api_remote_config_save),
        )
        .route("/tuner/api/remote/test", post(api_remote_test))
        .route("/tuner/api/remote/env/pull", post(api_remote_env_pull))
        .route("/tuner/api/remote/env/push", post(api_remote_env_push))
        .route("/tuner/api/remote/action", post(api_remote_action))
        .with_state(state.clone());

    Ok((router, token, state))
}

/// Start the localhost-only tuner server (`127.0.0.1:<port>`), optionally paired with a
/// password-protected Cloudflare Tunnel (`cloudflared`) for remote contributors.
pub async fn serve_tuner(
    pool: SqlitePool,
    env_path: PathBuf,
    database_url: &str,
    port: u16,
    opts: TunnelLaunchOptions,
) -> Result<(), String> {
    let bin = opts
        .cloudflared_bin
        .clone()
        .or_else(|| std::env::var("CLOUDFLARED_BIN").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "cloudflared".to_string());

    let (app, _token, state) = build_tuner_router(pool, env_path.clone(), database_url, port, bin)
        .await
        .map_err(|e| format!("Failed to initialize tuner state: {e}"))?;

    let addr: SocketAddr = format!("127.0.0.1:{port}")
        .parse()
        .map_err(|e| format!("Invalid tuner port: {e}"))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("Failed to bind tuner on http://{addr}: {e}"))?;

    if opts.auto_start {
        let pw_hash = if let Some(h) = opts
            .password_sha256
            .or_else(|| std::env::var("TUNER_SHARE_PASSWORD_SHA256").ok())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            h
        } else if let Some(pw) = opts
            .password
            .or_else(|| std::env::var("TUNER_SHARE_PASSWORD").ok())
            .filter(|s| s.len() >= 8)
        {
            sha256_hex(pw.as_bytes())
        } else {
            return Err(
                "Refusing to start Cloudflare Tunnel without a contributor password (min 8 chars). Pass `--tunnel-password <pass>` or set `TUNER_SHARE_PASSWORD` / `TUNER_SHARE_PASSWORD_SHA256`."
                    .to_string(),
            );
        };
        let token = opts
            .tunnel_token
            .or_else(|| std::env::var("CLOUDFLARED_TUNNEL_TOKEN").ok());
        let hostname = opts
            .tunnel_hostname
            .or_else(|| std::env::var("TUNER_TUNNEL_HOSTNAME").ok());
        let status = start_cloudflared_tunnel(
            &state,
            pw_hash,
            opts.allow_contributor_edit,
            token,
            hostname,
        )
        .await?;
        info!(
            mode = status.mode,
            public_url = ?status.public_url,
            contributor_edit = status.allow_contributor_edit,
            "Cloudflare Tunnel started for contributor access"
        );
    }

    info!(
        env_path = %env_path.display(),
        "HvN Elo Local Tuner ready at http://{addr} (localhost only; press Ctrl+C to exit)"
    );
    let tunnel_shutdown = Arc::clone(&state.tunnel);
    let res = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            tunnel_shutdown.write().await.stop_sync();
        })
        .await
        .map_err(|e| format!("Tuner server error: {e}"));
    state.tunnel.write().await.stop_sync();
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[test]
    fn env_merge_preserves_comments_unknown_keys_and_masks_secrets() {
        let initial = "# Top comment\nCUSTOM_FLAG=keep-me\nADMIN_PASSWORD=super-secret\nDEPLOY_SSH_KEY=ssh-priv\nOPENFRONT_API_KEY=ofdata_secret_val\nELO_K_NORMAL=20\n";
        let mut updates = BTreeMap::new();
        updates.insert("ELO_K_NORMAL".to_string(), "28".to_string());
        updates.insert("MIN_CLAN_PLAYERS".to_string(), "9".to_string());
        let merged = merge_env_text(initial, &updates, &[]);
        assert!(merged.contains("# Top comment"));
        assert!(merged.contains("CUSTOM_FLAG=keep-me"));
        assert!(merged.contains("ADMIN_PASSWORD=super-secret"));
        assert!(merged.contains("DEPLOY_SSH_KEY=ssh-priv"));
        assert!(merged.contains("OPENFRONT_API_KEY=ofdata_secret_val"));
        assert!(merged.contains("ELO_K_NORMAL=28"));
        assert!(merged.contains("MIN_CLAN_PLAYERS=9"));

        let diff = build_diff_preview(initial, &merged);
        assert!(diff.contains("- ELO_K_NORMAL=20"));
        assert!(diff.contains("+ ELO_K_NORMAL=28"));
        assert!(!diff.contains("super-secret"));
        assert!(!diff.contains("ssh-priv"));
        assert!(!diff.contains("ofdata_secret_val"));
        assert!(is_secret_key("OPENFRONT_API_KEY"));
        assert!(is_secret_key("REPLAY_WORKER_TOKEN"));
        assert!(is_secret_key("REPLAY_WORKER_TOKEN_SHA256"));
        assert!(!CONTRIBUTOR_ALLOWED_KEYS.contains(&"OPENFRONT_API_KEY"));
        assert!(!CONTRIBUTOR_ALLOWED_KEYS.contains(&"OPENFRONT_USER_AGENT"));
        for host_only in [
            "DEPLOY_HOST",
            "DEPLOY_USER",
            "DEPLOY_PORT",
            "DEPLOY_SSH_KEY_PATH",
            "DEPLOY_REMOTE_ENV",
            "DEPLOY_REMOTE_SERVICE",
            "REPLAY_WORKER_TOKEN",
            "REPLAY_WORKER_TOKEN_SHA256",
            "REPLAY_WORKER_TOKEN_2_SHA256",
            "REPLAY_GLOBAL_MAX_REQ_PER_10S",
        ] {
            assert!(
                !CONTRIBUTOR_ALLOWED_KEYS.contains(&host_only),
                "host-only key {host_only} must never be exposed to contributors"
            );
        }
        assert!(
            !redact_log_output("OPENFRONT_API_KEY=ofdata_secret_val").contains("ofdata_secret_val")
        );
    }

    #[test]
    fn extracts_trycloudflare_url_from_cloudflared_log_line() {
        let line = "2026-12-20T00:00:00Z INF |  https://gentle-river-42.trycloudflare.com   |";
        let (url, host) = extract_trycloudflare_url(line).unwrap();
        assert_eq!(url, "https://gentle-river-42.trycloudflare.com");
        assert_eq!(host, "gentle-river-42.trycloudflare.com");
        assert!(extract_trycloudflare_url("https://example.com").is_none());
    }

    #[tokio::test]
    async fn tuner_guards_host_token_and_contributor_tunnel_auth() {
        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let tmp_dir = std::env::temp_dir().join(format!("hvn-tuner-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let env_path = tmp_dir.join(".env");
        std::fs::write(
            &env_path,
            "ADMIN_USERNAME=admin\nADMIN_PASSWORD=my-secret-pass\n",
        )
        .unwrap();

        let (app, token, state) = build_tuner_router(
            pool,
            env_path.clone(),
            "sqlite::memory:",
            3030,
            "cloudflared".to_string(),
        )
        .await
        .unwrap();

        // Wrong Host blocked (DNS rebinding guard).
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header("host", "evil.example:3030")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Missing token blocked on API route.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/tuner/api/state")
                    .header("host", "127.0.0.1:3030")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Valid host state request masks secret password.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/tuner/api/state")
                    .header("host", "127.0.0.1:3030")
                    .header("x-tuner-token", &token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("my-secret-pass"));
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["role"], "host");
        assert_eq!(json["secretStatus"]["adminPasswordMode"], "plaintext");

        // Simulate active Cloudflare Tunnel for contributor access (read-only mode).
        {
            let mut t = state.tunnel.write().await;
            t.active = true;
            t.mode = "quick";
            t.allowed_hostname = Some("share-test.trycloudflare.com".to_string());
            t.public_url = Some("https://share-test.trycloudflare.com".to_string());
            t.password_sha256 = Some(sha256_hex(b"contrib-pass-99"));
            t.allow_contributor_edit = false;
        }

        // Unauthenticated contributor visiting GET / receives the login gate (no token leaked).
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header("host", "share-test.trycloudflare.com")
                    .header("cf-connecting-ip", "203.0.113.10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let gate_html =
            String::from_utf8_lossy(&res.into_body().collect().await.unwrap().to_bytes())
                .to_string();
        assert!(gate_html.contains("Unlock Tuner"));
        assert!(!gate_html.contains(&token));

        // Wrong contributor password rejected with 401.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/tuner/api/login")
                    .header("host", "share-test.trycloudflare.com")
                    .header("cf-connecting-ip", "203.0.113.10")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"password":"wrong-password"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // Correct contributor password mints __Host- Secure HttpOnly cookie.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/tuner/api/login")
                    .header("host", "share-test.trycloudflare.com")
                    .header("cf-connecting-ip", "203.0.113.10")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"password":"contrib-pass-99"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let set_cookie = res
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(set_cookie.starts_with("__Host-tuner_session="));
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("Secure"));
        let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

        // Authenticated contributor loads index and receives per-session CSRF token (not host token).
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header("host", "share-test.trycloudflare.com")
                    .header("cf-connecting-ip", "203.0.113.10")
                    .header("cookie", &cookie_pair)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = String::from_utf8_lossy(&res.into_body().collect().await.unwrap().to_bytes())
            .to_string();
        let marker = r#"name="tuner-token" content=""#;
        let idx = body.find(marker).unwrap() + marker.len();
        let contrib_csrf = body[idx..idx + 64].to_string();
        assert_ne!(contrib_csrf, token);

        // Contributor cannot save .env in read-only mode (403) and cannot stop tunnel (403).
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/tuner/api/env/save")
                    .header("host", "share-test.trycloudflare.com")
                    .header("cf-connecting-ip", "203.0.113.10")
                    .header("cookie", &cookie_pair)
                    .header("x-tuner-token", &contrib_csrf)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"values":{"ELO_K_NORMAL":"25"}}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/tuner/api/tunnel/stop")
                    .header("host", "share-test.trycloudflare.com")
                    .header("cf-connecting-ip", "203.0.113.10")
                    .header("cookie", &cookie_pair)
                    .header("x-tuner-token", &contrib_csrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Contributor is strictly blocked from all remote SSH endpoints (403).
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/tuner/api/remote/config")
                    .header("host", "share-test.trycloudflare.com")
                    .header("cf-connecting-ip", "203.0.113.10")
                    .header("cookie", &cookie_pair)
                    .header("x-tuner-token", &contrib_csrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // SSH config validation rejects shell injection and leading dash options.
        let bad_ssh = RemoteSshConfig {
            host: "-oProxyCommand=evil".to_string(),
            user: "opc".to_string(),
            port: 22,
            key_path: String::new(),
            remote_env: "/opt/hvn-elo/.env".to_string(),
            service: "hvn-elo.service".to_string(),
            inline_key_set: false,
        };
        assert!(validate_remote_ssh_config(&bad_ssh).is_err());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
