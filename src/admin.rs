//! Env-backed admin authentication, hardened CSRF/Fetch-Metadata guards,
//! rate-limited login, opaque session storage, and audit logging.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderValue, header};
use chrono::Utc;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use tokio::sync::RwLock;

pub const SESSION_COOKIE_NAME: &str = "hvn_admin_session";
pub const HOST_SESSION_COOKIE_NAME: &str = "__Host-hvn_admin_session";
pub const CSRF_HEADER_NAME: &str = "x-csrf-token";

const DEFAULT_SESSION_TTL_SECS: u64 = 86_400; // 24h
const MAX_SESSIONS: usize = 64;
const MAX_LOGIN_BUCKETS: usize = 256;
const LOGIN_WINDOW: Duration = Duration::from_secs(300); // 5 min
const MAX_FAILED_ATTEMPTS: u32 = 8;
const MAX_GLOBAL_FAILED_ATTEMPTS: u32 = 30;
const MAX_AUDIT_ROWS: i64 = 200;

#[derive(Debug, Clone)]
struct Credentials {
    username_hash: [u8; 32],
    password_hash: [u8; 32],
    username_display: String,
}

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub username: String,
    pub csrf_token: String,
    pub expires_at_iso: String,
    expires_at: Instant,
}

#[derive(Debug)]
struct AttemptBucket {
    window_start: Instant,
    failures: u32,
}

#[derive(Debug)]
pub struct AdminAuth {
    credentials: Vec<Credentials>,
    ttl: Duration,
    force_secure_cookie: bool,
    sessions: RwLock<HashMap<String, SessionInfo>>,
    login_attempts: RwLock<HashMap<String, AttemptBucket>>,
    global_attempts: RwLock<AttemptBucket>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub id: i64,
    pub actor: String,
    pub action: String,
    pub detail: String,
    pub client_hint: String,
    pub created_at: String,
}

impl AdminAuth {
    /// Load primary (`ADMIN_USERNAME` + `ADMIN_PASSWORD_SHA256`/`ADMIN_PASSWORD`) and
    /// optional secondary (`ADMIN_USERNAME_2` + `ADMIN_PASSWORD_2_SHA256`/`ADMIN_PASSWORD_2`)
    /// admin credentials from environment variables.
    /// Never logs or exposes credential values.
    pub fn from_env() -> Self {
        let mut credentials = Vec::new();
        for (user_key, sha_key, plain_key) in [
            ("ADMIN_USERNAME", "ADMIN_PASSWORD_SHA256", "ADMIN_PASSWORD"),
            (
                "ADMIN_USERNAME_2",
                "ADMIN_PASSWORD_2_SHA256",
                "ADMIN_PASSWORD_2",
            ),
        ] {
            if let Some(c) = load_credential_pair(user_key, sha_key, plain_key) {
                credentials.push(c);
            }
        }

        let ttl_secs = std::env::var("ADMIN_SESSION_TTL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_SESSION_TTL_SECS)
            .clamp(300, 604_800);

        let force_secure_cookie = std::env::var("ADMIN_COOKIE_SECURE")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);

        Self {
            credentials,
            ttl: Duration::from_secs(ttl_secs),
            force_secure_cookie,
            sessions: RwLock::new(HashMap::new()),
            login_attempts: RwLock::new(HashMap::new()),
            global_attempts: RwLock::new(AttemptBucket {
                window_start: Instant::now(),
                failures: 0,
            }),
        }
    }

    /// Build an in-memory credential store explicitly (used by unit and integration tests).
    #[doc(hidden)]
    pub fn for_tests(username: &str, password: &str) -> Self {
        Self::for_tests_multi(&[(username, password)])
    }

    /// Build an in-memory multi-admin credential store (used by unit and integration tests).
    #[doc(hidden)]
    pub fn for_tests_multi(pairs: &[(&str, &str)]) -> Self {
        let credentials = pairs
            .iter()
            .map(|(u, p)| Credentials {
                username_hash: sha256_bytes(u.as_bytes()),
                password_hash: sha256_bytes(p.as_bytes()),
                username_display: (*u).to_string(),
            })
            .collect();
        Self {
            credentials,
            ttl: Duration::from_secs(3600),
            force_secure_cookie: false,
            sessions: RwLock::new(HashMap::new()),
            login_attempts: RwLock::new(HashMap::new()),
            global_attempts: RwLock::new(AttemptBucket {
                window_start: Instant::now(),
                failures: 0,
            }),
        }
    }

    #[cfg(test)]
    pub fn unconfigured() -> Self {
        Self {
            credentials: Vec::new(),
            ttl: Duration::from_secs(3600),
            force_secure_cookie: false,
            sessions: RwLock::new(HashMap::new()),
            login_attempts: RwLock::new(HashMap::new()),
            global_attempts: RwLock::new(AttemptBucket {
                window_start: Instant::now(),
                failures: 0,
            }),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.credentials.is_empty()
    }

    /// Check both per-IP and global brute-force circuit breakers.
    pub async fn check_rate_limit(&self, client_key: &str) -> Result<(), u64> {
        let now = Instant::now();
        {
            let mut global = self.global_attempts.write().await;
            let elapsed = now.saturating_duration_since(global.window_start);
            if elapsed < LOGIN_WINDOW && global.failures >= MAX_GLOBAL_FAILED_ATTEMPTS {
                return Err(LOGIN_WINDOW.saturating_sub(elapsed).as_secs().max(1));
            }
            if elapsed >= LOGIN_WINDOW {
                global.window_start = now;
                global.failures = 0;
            }
        }

        let mut guard = self.login_attempts.write().await;
        if let Some(bucket) = guard.get(client_key) {
            let elapsed = now.saturating_duration_since(bucket.window_start);
            if elapsed < LOGIN_WINDOW && bucket.failures >= MAX_FAILED_ATTEMPTS {
                return Err(LOGIN_WINDOW.saturating_sub(elapsed).as_secs().max(1));
            }
            if elapsed >= LOGIN_WINDOW {
                guard.remove(client_key);
            }
        }
        Ok(())
    }

    pub async fn record_failed_login(&self, client_key: &str) {
        let now = Instant::now();
        {
            let mut global = self.global_attempts.write().await;
            if now.saturating_duration_since(global.window_start) >= LOGIN_WINDOW {
                global.window_start = now;
                global.failures = 1;
            } else {
                global.failures = global.failures.saturating_add(1);
            }
        }

        let mut guard = self.login_attempts.write().await;
        if guard.len() >= MAX_LOGIN_BUCKETS && !guard.contains_key(client_key) {
            guard.retain(|_, b| now.saturating_duration_since(b.window_start) < LOGIN_WINDOW);
            if guard.len() >= MAX_LOGIN_BUCKETS
                && let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, b)| b.window_start)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        let entry = guard
            .entry(client_key.to_string())
            .or_insert(AttemptBucket {
                window_start: now,
                failures: 0,
            });
        if now.saturating_duration_since(entry.window_start) >= LOGIN_WINDOW {
            entry.window_start = now;
            entry.failures = 1;
        } else {
            entry.failures = entry.failures.saturating_add(1);
        }
    }

    pub async fn clear_failed_logins(&self, client_key: &str) {
        self.login_attempts.write().await.remove(client_key);
    }

    /// Constant-time credential verification across all configured admin accounts.
    pub fn verify_credentials(&self, username: &str, password: &str) -> Option<String> {
        if self.credentials.is_empty() {
            return None;
        }
        let user_digest = sha256_bytes(username.trim().as_bytes());
        let pass_digest = sha256_bytes(password.as_bytes());
        let mut matched: Option<String> = None;
        for creds in &self.credentials {
            let user_ok = ct_eq_32(&user_digest, &creds.username_hash);
            let pass_ok = ct_eq_32(&pass_digest, &creds.password_hash);
            if user_ok & pass_ok {
                matched = Some(creds.username_display.clone());
            }
        }
        matched
    }

    /// Mint a new CSPRNG session token + per-session CSRF token, storing only the
    /// session token's SHA-256 digest server-side.
    pub async fn create_session(&self, username: String) -> Result<(String, SessionInfo), String> {
        let mut raw_session = [0u8; 32];
        let mut raw_csrf = [0u8; 32];
        getrandom::getrandom(&mut raw_session)
            .map_err(|_| "failed to generate session token".to_string())?;
        getrandom::getrandom(&mut raw_csrf)
            .map_err(|_| "failed to generate csrf token".to_string())?;
        let token = hex::encode(raw_session);
        let csrf_token = hex::encode(raw_csrf);
        let token_hash = sha256_hex(token.as_bytes());
        let now_instant = Instant::now();
        let expires_at_iso = (Utc::now() + chrono::Duration::seconds(self.ttl.as_secs() as i64))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

        let info = SessionInfo {
            username,
            csrf_token,
            expires_at_iso,
            expires_at: now_instant + self.ttl,
        };

        let mut guard = self.sessions.write().await;
        guard.retain(|_, s| s.expires_at > now_instant);
        if guard.len() >= MAX_SESSIONS
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, s)| s.expires_at)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest_key);
        }
        guard.insert(token_hash, info.clone());
        Ok((token, info))
    }

    /// Validate session token from request headers (`__Host-` cookie checked first).
    pub async fn get_session_from_headers(&self, headers: &HeaderMap) -> Option<SessionInfo> {
        let token = extract_session_token(headers)?;
        if token.len() < 32 {
            return None;
        }
        let token_hash = sha256_hex(token.as_bytes());
        let now = Instant::now();
        let guard = self.sessions.read().await;
        let info = guard.get(&token_hash)?;
        if info.expires_at > now {
            Some(info.clone())
        } else {
            None
        }
    }

    /// Number of currently unexpired sessions.
    pub async fn active_session_count(&self) -> usize {
        let now = Instant::now();
        let guard = self.sessions.read().await;
        guard.values().filter(|s| s.expires_at > now).count()
    }

    /// Revoke the session referenced by the request cookie.
    pub async fn revoke_from_headers(&self, headers: &HeaderMap) {
        if let Some(token) = extract_session_token(headers) {
            let token_hash = sha256_hex(token.as_bytes());
            self.sessions.write().await.remove(&token_hash);
        }
    }

    /// Revoke all sessions except the caller's active session. Returns number revoked.
    pub async fn revoke_other_sessions(&self, headers: &HeaderMap) -> usize {
        let keep_hash = extract_session_token(headers).map(|t| sha256_hex(t.as_bytes()));
        let now = Instant::now();
        let mut guard = self.sessions.write().await;
        let before = guard.len();
        guard.retain(|k, s| {
            s.expires_at > now && keep_hash.as_deref().is_some_and(|keep| keep == k.as_str())
        });
        before.saturating_sub(guard.len())
    }

    /// Constant-time verification of the per-session CSRF token header.
    pub fn verify_csrf(&self, headers: &HeaderMap, session: &SessionInfo) -> bool {
        let Some(provided) = headers
            .get(CSRF_HEADER_NAME)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
        else {
            return false;
        };
        if provided.len() != 64 || session.csrf_token.len() != 64 {
            return false;
        }
        ct_eq_32(
            &sha256_bytes(provided.as_bytes()),
            &sha256_bytes(session.csrf_token.as_bytes()),
        )
    }

    pub fn build_session_cookie(&self, token: &str, headers: &HeaderMap) -> Option<HeaderValue> {
        let secure = self.force_secure_cookie || is_https_request(headers);
        let value = if secure {
            format!(
                "{HOST_SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}; Secure",
                self.ttl.as_secs()
            )
        } else {
            format!(
                "{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
                self.ttl.as_secs()
            )
        };
        HeaderValue::from_str(&value).ok()
    }

    pub fn clear_session_cookies(&self, headers: &HeaderMap) -> Vec<HeaderValue> {
        let mut out = Vec::new();
        let secure = self.force_secure_cookie || is_https_request(headers);
        let plain = format!("{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0");
        if let Ok(v) = HeaderValue::from_str(&plain) {
            out.push(v);
        }
        if secure {
            let host = format!(
                "{HOST_SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0; Secure"
            );
            if let Ok(v) = HeaderValue::from_str(&host) {
                out.push(v);
            }
        }
        out
    }
}

/// Extract a trusted client IP identifier for login throttling.
/// Prefers `x-real-ip` (overwritten by Nginx from `$remote_addr`, which in turn
/// uses `CF-Connecting-IP` only for verified Cloudflare CIDRs).
pub fn client_key(headers: &HeaderMap) -> String {
    for name in ["x-real-ip", "x-forwarded-for"] {
        if let Some(raw) = headers.get(name).and_then(|v| v.to_str().ok())
            && let Some(first) = raw.split(',').next().map(str::trim)
            && !first.is_empty()
        {
            return first.chars().take(64).collect();
        }
    }
    "local".to_string()
}

/// Coarse non-PII client hint persisted in `admin_audit_log`.
pub fn audit_client_hint(headers: &HeaderMap) -> String {
    let raw = client_key(headers);
    if raw == "local" {
        return raw;
    }
    if let Some((a, b)) = raw.rsplit_once('.') {
        if a.contains('.') {
            return format!("{a}.x");
        }
        return format!("{a}.{b}");
    }
    if raw.contains(':') {
        let parts: Vec<&str> = raw.split(':').take(3).collect();
        return format!("{}:*", parts.join(":"));
    }
    raw
}

/// Defense-in-depth CSRF / Fetch-Metadata / Origin check for mutating admin requests.
pub fn check_mutating_origin(headers: &HeaderMap) -> bool {
    // Reject explicitly cross-site browser requests via Fetch Metadata first.
    if let Some(site) = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        && !matches!(site.as_str(), "same-origin" | "none")
    {
        return false;
    }

    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.split(',')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|s| !s.is_empty());

    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let origin_host = extract_url_host(origin);
        return match host {
            Some(ref h) => !origin_host.is_empty() && origin_host == *h,
            None => false,
        };
    }

    if let Some(referer) = headers.get(header::REFERER).and_then(|v| v.to_str().ok()) {
        let ref_host = extract_url_host(referer);
        return match host {
            Some(ref h) => !ref_host.is_empty() && ref_host == *h,
            None => false,
        };
    }

    // Non-browser / direct CLI / test requests omitting Origin, Referer, and Sec-Fetch-Site.
    true
}

/// Backwards-compatible alias kept for callers/tests.
pub fn check_same_origin(headers: &HeaderMap) -> bool {
    check_mutating_origin(headers)
}

/// Persist an admin audit log row and cap the table to `MAX_AUDIT_ROWS`.
pub async fn record_audit(
    pool: &SqlitePool,
    actor: &str,
    action: &str,
    detail: &str,
    client_hint: &str,
) {
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let safe_actor: String = actor.chars().take(48).collect();
    let safe_action: String = action.chars().take(48).collect();
    let safe_detail: String = detail.chars().take(240).collect();
    let safe_hint: String = client_hint.chars().take(48).collect();

    if let Err(err) = sqlx::query(
        "INSERT INTO admin_audit_log (actor, action, detail, client_hint, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(safe_actor)
    .bind(safe_action)
    .bind(safe_detail)
    .bind(safe_hint)
    .bind(now)
    .execute(pool)
    .await
    {
        tracing::warn!(error = %err, "failed to record admin audit log entry");
        return;
    }

    let _ = sqlx::query(
        "DELETE FROM admin_audit_log
         WHERE id NOT IN (
             SELECT id FROM admin_audit_log ORDER BY id DESC LIMIT ?1
         )",
    )
    .bind(MAX_AUDIT_ROWS)
    .execute(pool)
    .await;
}

/// Fetch the most recent audit log entries.
pub async fn list_audit_log(pool: &SqlitePool, limit: i64) -> Result<Vec<AuditEntry>, sqlx::Error> {
    let capped = limit.clamp(1, MAX_AUDIT_ROWS);
    let rows = sqlx::query(
        "SELECT id, actor, action, detail, client_hint, created_at
         FROM admin_audit_log
         ORDER BY id DESC
         LIMIT ?1",
    )
    .bind(capped)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| AuditEntry {
            id: r.get("id"),
            actor: r.get("actor"),
            action: r.get("action"),
            detail: r.get("detail"),
            client_hint: r.get("client_hint"),
            created_at: r.get("created_at"),
        })
        .collect())
}

fn extract_url_host(url: &str) -> String {
    url.trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn extract_session_token(headers: &HeaderMap) -> Option<&str> {
    extract_cookie(headers, HOST_SESSION_COOKIE_NAME)
        .or_else(|| extract_cookie(headers, SESSION_COOKIE_NAME))
}

pub(crate) fn is_https_request(headers: &HeaderMap) -> bool {
    if let Some(proto) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        && proto.split(',').next().map(str::trim) == Some("https")
    {
        return true;
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
        && origin.starts_with("https://")
    {
        return true;
    }
    false
}

pub(crate) fn extract_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in cookie_header.split(';') {
        let trimmed = part.trim();
        if let Some(rest) = trimmed.strip_prefix(name)
            && let Some(val) = rest.strip_prefix('=')
        {
            return Some(val.trim());
        }
    }
    None
}

fn load_credential_pair(user_key: &str, sha_key: &str, plain_key: &str) -> Option<Credentials> {
    let username = std::env::var(user_key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())?;
    let password_hash = std::env::var(sha_key)
        .ok()
        .and_then(|v| parse_hex_32(v.trim()))
        .or_else(|| {
            std::env::var(plain_key)
                .ok()
                .filter(|v| !v.is_empty())
                .map(|v| sha256_bytes(v.as_bytes()))
        })?;
    Some(Credentials {
        username_hash: sha256_bytes(username.as_bytes()),
        password_hash,
        username_display: username,
    })
}

pub(crate) fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().into()
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex::encode(sha256_bytes(data))
}

fn parse_hex_32(input: &str) -> Option<[u8; 32]> {
    let decoded = hex::decode(input).ok()?;
    decoded.try_into().ok()
}

/// Constant-time 32-byte equality check (no early return).
pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_matching_credentials_and_rejects_mismatch() {
        let auth = AdminAuth::for_tests("admin", "super-secret-pass");
        assert_eq!(
            auth.verify_credentials("admin", "super-secret-pass"),
            Some("admin".to_string())
        );
        assert!(auth.verify_credentials("admin", "wrong").is_none());
        assert!(
            auth.verify_credentials("other", "super-secret-pass")
                .is_none()
        );

        let multi =
            AdminAuth::for_tests_multi(&[("admin", "primary-pass"), ("gemini", "secondary-pass")]);
        assert!(multi.is_configured());
        assert_eq!(
            multi.verify_credentials("admin", "primary-pass"),
            Some("admin".to_string())
        );
        assert_eq!(
            multi.verify_credentials("gemini", "secondary-pass"),
            Some("gemini".to_string())
        );
        // Cross-account password reuse must fail.
        assert!(multi.verify_credentials("gemini", "primary-pass").is_none());
        assert!(
            multi
                .verify_credentials("admin", "secondary-pass")
                .is_none()
        );
    }

    #[test]
    fn client_key_prefers_x_real_ip_over_spoofed_cf_header() {
        let mut headers = HeaderMap::new();
        headers.insert("cf-connecting-ip", HeaderValue::from_static("1.2.3.4"));
        headers.insert("x-real-ip", HeaderValue::from_static("9.8.7.6"));
        assert_eq!(client_key(&headers), "9.8.7.6");
    }

    #[tokio::test]
    async fn session_lifecycle_csrf_revoke_and_rate_limit() {
        let auth = AdminAuth::for_tests("admin", "secret");
        let (token1, info1) = auth.create_session("admin".to_string()).await.unwrap();
        let (token2, _info2) = auth.create_session("admin".to_string()).await.unwrap();
        assert_eq!(info1.username, "admin");
        assert_eq!(auth.active_session_count().await, 2);

        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{SESSION_COOKIE_NAME}={token1}")).unwrap(),
        );
        let loaded = auth.get_session_from_headers(&headers).await.unwrap();
        assert!(!auth.verify_csrf(&headers, &loaded));

        let mut bad_csrf = headers.clone();
        bad_csrf.insert(
            CSRF_HEADER_NAME,
            HeaderValue::from_str(&"0".repeat(64)).unwrap(),
        );
        assert!(!auth.verify_csrf(&bad_csrf, &loaded));

        let mut ok_csrf = headers.clone();
        ok_csrf.insert(
            CSRF_HEADER_NAME,
            HeaderValue::from_str(&loaded.csrf_token).unwrap(),
        );
        assert!(auth.verify_csrf(&ok_csrf, &loaded));

        // Revoke others keeps token1 and drops token2.
        let revoked = auth.revoke_other_sessions(&headers).await;
        assert_eq!(revoked, 1);
        assert!(auth.get_session_from_headers(&headers).await.is_some());
        let mut h2 = HeaderMap::new();
        h2.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{SESSION_COOKIE_NAME}={token2}")).unwrap(),
        );
        assert!(auth.get_session_from_headers(&h2).await.is_none());

        auth.revoke_from_headers(&headers).await;
        assert!(auth.get_session_from_headers(&headers).await.is_none());

        for _ in 0..MAX_FAILED_ATTEMPTS {
            auth.record_failed_login("127.0.0.1").await;
        }
        assert!(auth.check_rate_limit("127.0.0.1").await.is_err());
        auth.clear_failed_logins("127.0.0.1").await;
        assert!(auth.check_rate_limit("127.0.0.1").await.is_ok());

        // Global circuit breaker triggers across distinct IPs.
        for i in 0..MAX_GLOBAL_FAILED_ATTEMPTS {
            auth.record_failed_login(&format!("10.0.0.{i}")).await;
        }
        assert!(auth.check_rate_limit("10.1.2.3").await.is_err());
    }

    #[test]
    fn https_cookie_uses_host_prefix_and_samesite_strict() {
        let auth = AdminAuth::for_tests("admin", "secret");
        let mut https = HeaderMap::new();
        https.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        let cookie = auth
            .build_session_cookie("abcdef0123456789abcdef0123456789", &https)
            .unwrap();
        let s = cookie.to_str().unwrap();
        assert!(s.starts_with("__Host-hvn_admin_session="));
        assert!(s.contains("HttpOnly"));
        assert!(s.contains("SameSite=Strict"));
        assert!(s.contains("Secure"));
        assert!(s.contains("Path=/"));
    }

    #[test]
    fn mutating_origin_and_fetch_metadata_checks() {
        let mut ok_headers = HeaderMap::new();
        ok_headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:3000"));
        ok_headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:3000"),
        );
        ok_headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(check_mutating_origin(&ok_headers));

        let mut bad_origin = HeaderMap::new();
        bad_origin.insert(header::HOST, HeaderValue::from_static("127.0.0.1:3000"));
        bad_origin.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert!(!check_mutating_origin(&bad_origin));

        let mut cross_site = HeaderMap::new();
        cross_site.insert(header::HOST, HeaderValue::from_static("127.0.0.1:3000"));
        cross_site.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!check_mutating_origin(&cross_site));
    }
}
