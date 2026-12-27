use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hvn_elo::admin::AdminAuth;
use hvn_elo::api::ResponseCache;
use hvn_elo::{
    accounts, build_app_with_admin, calibrate, db, elo, elo_v2,
    ingest::{self, IngestConfig, OpenFrontAuth, OpenFrontClient},
    tuner,
};
use tokio::sync::watch;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    // Load local .env factors before reading env vars or initializing EloConfig.
    let _ = dotenvy::dotenv();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("hvn_elo=info,tower_http=info")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let is_local_cli = args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--tuner" | "--replay" | "--requeue-outdated" | "--rederive-features" | "--calibrate"
        )
    });
    if !is_local_cli && let Err(msg) = OpenFrontAuth::from_env() {
        error!(error = %msg, "FATAL: mandatory OpenFront API authentication missing or invalid");
        std::process::exit(1);
    }

    // Load optional private v2 weights config (never committed to Git).
    // A file that was asked for or exists must load: ratings on the wrong weights are worse than a
    // server that does not start.
    let configured_path = std::env::var("HVN_WEIGHTS_PATH").ok();
    let weights_path = configured_path
        .clone()
        .unwrap_or_else(|| "config/weights.private.toml".to_string());
    let toml_override = match std::fs::read_to_string(&weights_path) {
        Ok(text) => Some(text),
        Err(e) if configured_path.is_none() && e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            eprintln!("FATAL: cannot read the weights file {weights_path}: {e}");
            std::process::exit(1);
        }
    };
    let v2_cfg = match elo_v2::init_active_config(toml_override.as_deref()) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("FATAL: the weights file {weights_path} is invalid: {e}");
            std::process::exit(1);
        }
    };

    let host = std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    let public_dir = std::env::var("PUBLIC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("public"));
    let database_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "sqlite://./data/hvn-elo.db?mode=rwc".to_string());
    let ingest_enabled = std::env::var("INGEST_ENABLED")
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
        .unwrap_or(true);

    let pool = db::init_pool(&database_url)
        .await
        .expect("failed to initialize SQLite database");

    // Initialize Elo configs once from environment/.env so all routes and workers agree.
    let elo_cfg = elo::active_config();
    info!(
        elo_version = %v2_cfg.elo_version,
        min_active_humans = v2_cfg.min_active_humans,
        min_team_size = elo_cfg.min_team_size,
        min_duration_secs = v2_cfg.min_duration_secs,
        skip_modded_rules = v2_cfg.skip_modded_rules,
        min_clan_players = v2_cfg.min_clan_players,
        weights_loaded = toml_override.is_some(),
        "loaded HvN Elo v2 configuration"
    );
    let ignored: Vec<&str> = elo_v2::IGNORED_ENV
        .into_iter()
        .filter(|k| std::env::var_os(k).is_some())
        .collect();
    if !ignored.is_empty() {
        warn!(variables = ?ignored, "these variables no longer change v2 ratings; use the weights file");
    }

    if args.iter().any(|a| a == "--tuner") {
        let mut tuner_port: u16 = 3030;
        let mut opts = tuner::TunnelLaunchOptions::default();
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--tuner-port" => {
                    if let Some(p) = args.get(i + 1).and_then(|v| v.parse::<u16>().ok())
                        && p > 0
                    {
                        tuner_port = p;
                        i += 1;
                    }
                }
                "--tunnel" => {
                    opts.auto_start = true;
                }
                "--tunnel-edit" => {
                    opts.allow_contributor_edit = true;
                }
                "--tunnel-password" => {
                    if let Some(v) = args.get(i + 1) {
                        opts.password = Some(v.clone());
                        i += 1;
                    }
                }
                "--tunnel-token" => {
                    if let Some(v) = args.get(i + 1) {
                        opts.tunnel_token = Some(v.clone());
                        i += 1;
                    }
                }
                "--tunnel-hostname" => {
                    if let Some(v) = args.get(i + 1) {
                        opts.tunnel_hostname = Some(v.clone());
                        i += 1;
                    }
                }
                "--cloudflared-bin" => {
                    if let Some(v) = args.get(i + 1) {
                        opts.cloudflared_bin = Some(v.clone());
                        i += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let env_path = PathBuf::from(".env");
        tuner::serve_tuner(pool, env_path, &database_url, tuner_port, opts)
            .await
            .expect("tuner server failed");
        return;
    }

    if args.iter().any(|a| a == "--purge-deleted") {
        let cfg = IngestConfig::from_env();
        let client = OpenFrontClient::with_auth(
            cfg.api_base.clone(),
            cfg.max_req_per_10s,
            cfg.api_key.clone(),
            cfg.user_agent.clone(),
        )
        .expect("failed to initialize OpenFront HTTP client");
        let cache = ResponseCache::default();
        let (_tx, mut rx) = watch::channel(false);
        let summary = ingest::sync_recently_deleted_players(&client, &pool, &cache, &mut rx)
            .await
            .expect("failed to sync recently deleted players");
        info!(
            requested = summary.requested,
            players_deleted = summary.players_deleted,
            matches_scrubbed = summary.matches_scrubbed,
            nations_updated = summary.nations_updated,
            "recently-deleted players purge complete"
        );
        return;
    }

    if args.iter().any(|a| a == "--requeue-outdated") {
        let requeued = db::requeue_outdated_matches(&pool)
            .await
            .expect("failed to requeue outdated matches");
        info!(
            requeued,
            "matches recorded before telemetry v3 are pending again"
        );
        return;
    }

    if args.iter().any(|a| a == "--calibrate") {
        std::process::exit(run_calibration(&pool, &args, v2_cfg).await);
    }

    if let Some(at) = args.iter().position(|a| a == "--rederive-features") {
        // Optional match ids after the flag limit it to those matches.
        let only: Vec<String> = args[at + 1..]
            .iter()
            .take_while(|a| !a.starts_with("--"))
            .cloned()
            .collect();
        let (matches, rows) = db::rederive_features(&pool, &only)
            .await
            .expect("failed to re-derive features");
        info!(
            matches,
            rows, "features re-derived from stored replay facts"
        );
        return;
    }

    if args.iter().any(|a| a == "--replay") {
        let started = std::time::Instant::now();
        info!("starting deterministic full match replay from matches.raw_json...");
        let summary = db::replay_all_matches(&pool)
            .await
            .expect("failed to replay matches");
        info!(
            total_matches = summary.total_matches,
            rated_matches = summary.rated_matches,
            unrated_matches = summary.unrated_matches,
            players = summary.players,
            nations = summary.nations,
            ai_nations = summary.ai_nations,
            elapsed_secs = format!("{:.2}", started.elapsed().as_secs_f64()),
            "replay complete"
        );
        return;
    }

    let cache = Arc::new(ResponseCache::default());

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let poller_handle = if ingest_enabled {
        let cfg = IngestConfig::from_env();
        let poller_pool = pool.clone();
        let poller_cache = cache.clone();
        Some(tokio::spawn(async move {
            hvn_elo::ingest::run_poller(poller_pool, poller_cache, cfg, shutdown_rx).await;
        }))
    } else {
        info!("OpenFront background poller disabled via INGEST_ENABLED=false");
        None
    };

    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .expect("valid HOST:PORT socket address");
    tokio::spawn(accounts::run_sweeper(pool.clone(), cache.clone()));
    let admin = Arc::new(AdminAuth::from_env());
    info!(
        admin_configured = admin.is_configured(),
        "admin panel configuration initialized"
    );
    let app = build_app_with_admin(public_dir, pool, cache, admin);

    info!("HvN Elo (Phase 2 — Live Backend & Poller) listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind TCP listener");

    let shutdown_tx_for_signal = shutdown_tx.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx_for_signal.send(true);
        })
        .await
        .expect("server error");

    let _ = shutdown_tx.send(true);
    if let Some(handle) = poller_handle {
        let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

/// `--calibrate [--generations N] [--seed N] [--out FILE]`: only reads the database, and writes the
/// weights file only when the new weights predict unseen matches better.
async fn run_calibration(
    pool: &sqlx::SqlitePool,
    args: &[String],
    current: &'static elo_v2::WeightsConfig,
) -> i32 {
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
    };
    let number = |name: &str, default: u64| {
        value(name).map_or(Ok(default), |v| {
            v.parse::<u64>()
                .map_err(|_| format!("{name} needs a number"))
        })
    };
    let (generations, seed) = match (number("--generations", 300), number("--seed", 1)) {
        (Ok(g), Ok(s)) => (g as usize, s),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let matches = db::load_calibration_matches(pool)
        .await
        .expect("failed to load matches");
    let result = tokio::task::spawn_blocking(move || {
        calibrate::calibrate(&matches, current, generations, seed, |g, loss| {
            if g % 20 == 0 {
                eprintln!("generation {g}/{generations}, training loss {loss:.5}");
            }
        })
    })
    .await
    .expect("calibration stopped unexpectedly");
    let report = match result {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Not calibrated: {e}");
            return 1;
        }
    };

    println!("Unseen matches     current      new");
    let (a, b) = (report.old_test, report.new_test);
    println!("matches         {:>10} {:>8}", a.matches, b.matches);
    println!(
        "log-loss        {:>10.5} {:>8.5}  (lower is better)",
        a.log_loss, b.log_loss
    );
    println!(
        "Brier score     {:>10.5} {:>8.5}  (lower is better)",
        a.brier, b.brier
    );
    println!(
        "right winner    {:>9.1}% {:>7.1}%",
        a.accuracy * 100.0,
        b.accuracy * 100.0
    );
    println!(
        "repeatability   {:>10.3} {:>8.3}  (higher is better)",
        a.repeatability, b.repeatability
    );
    println!(
        "confidence that the new weights predict better: {:.1}%\n",
        report.confidence * 100.0
    );
    for (name, old, new) in &report.changes {
        println!("{name:<30} {old:>9.4} -> {new:>9.4}");
    }
    let names = db::player_handles(pool, report.top.iter().map(|t| t.external_id.as_str()))
        .await
        .unwrap_or_default();
    println!("\nNew top 50 (old place and rating in brackets)");
    for t in &report.top {
        let name = names.get(&t.external_id).map_or("?", String::as_str);
        println!(
            "{:>3}. {name:<28} {:>7.1}  ({}, {:.1})",
            t.new_rank, t.new_rating, t.old_rank, t.old_rating
        );
    }
    if !report.accepted {
        println!(
            "\nThe new weights are not reliably better on unseen matches. Nothing was written."
        );
        return 3;
    }
    let Some(out) = value("--out") else {
        println!("\nThe new weights are better on unseen matches. Add --out FILE to save them.");
        return 0;
    };
    let toml = toml::to_string(&report.weights).expect("weights always serialize");
    if let Err(e) = std::fs::write(out, toml) {
        eprintln!("cannot write {out}: {e}");
        return 1;
    }
    println!("\nThe new weights are better on unseen matches. Saved to {out}.");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use hvn_elo::openfront;
    use tower::ServiceExt;

    async fn test_app() -> (axum::Router, sqlx::SqlitePool) {
        // The sample matches have no replay, so rate them from their summary.
        elo_v2::init_active_config(Some("rate_unverified = true")).unwrap();
        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let cache = Arc::new(ResponseCache::default());
        let admin = Arc::new(AdminAuth::for_tests("admin", "test-pass-123"));
        let app = build_app_with_admin(PathBuf::from("public"), pool.clone(), cache, admin);
        (app, pool)
    }

    #[tokio::test]
    async fn admin_auth_and_config_lifecycle() {
        let (app, _pool) = test_app().await;

        // Public config serves default theme.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/config")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let pub_cfg: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(pub_cfg["config"]["presetName"], "midnight-glass");

        // Unauthenticated admin config access is rejected.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/admin/config")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // Wrong password returns 401.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"username":"admin","password":"wrong-password"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // Valid login mints session cookie.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"username":"admin","password":"test-pass-123"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let set_cookie = res
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let cookie_pair = set_cookie.split(';').next().unwrap().to_string();
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        let login_body: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let csrf_token = login_body["csrfToken"].as_str().unwrap().to_string();
        assert_eq!(csrf_token.len(), 64);

        // Fetch admin config + diagnostics.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/admin/config")
                    .header("cookie", &cookie_pair)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let mut admin_cfg: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(admin_cfg["diagnostics"]["dbOk"], true);
        assert_eq!(admin_cfg["diagnostics"]["activeSessions"], 1);

        // Mutating admin call without CSRF header is blocked (403).
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/admin/config")
                    .header("content-type", "application/json")
                    .header("cookie", &cookie_pair)
                    .body(Body::from(admin_cfg["config"].to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Reject invalid hex color.
        let mut bad_cfg = admin_cfg["config"].clone();
        bad_cfg["colors"]["accentPrimary"] = serde_json::json!("red");
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/admin/config")
                    .header("content-type", "application/json")
                    .header("cookie", &cookie_pair)
                    .header("x-csrf-token", &csrf_token)
                    .body(Body::from(bad_cfg.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);

        // Save valid custom dual-mode palette + font.
        let updated = &mut admin_cfg["config"];
        updated["presetName"] = serde_json::json!("emerald-night");
        updated["colors"]["accentPrimary"] = serde_json::json!("#34d399");
        updated["darkColors"]["accentPrimary"] = serde_json::json!("#34d399");
        updated["lightColors"]["accentPrimary"] = serde_json::json!("#047857");
        updated["typography"]["fontHeading"] = serde_json::json!("Space Grotesk");
        updated["layout"]["buttonStyle"] = serde_json::json!("chamfer");
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/admin/config")
                    .header("content-type", "application/json")
                    .header("cookie", &cookie_pair)
                    .header("x-csrf-token", &csrf_token)
                    .body(Body::from(updated.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // Public config reflects saved update immediately (cache invalidated).
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/config")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let pub_after: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(pub_after["config"]["presetName"], "emerald-night");
        assert_eq!(pub_after["config"]["colors"]["accentPrimary"], "#34d399");
        assert_eq!(
            pub_after["config"]["typography"]["fontHeading"],
            "Space Grotesk"
        );
        assert_eq!(pub_after["config"]["layout"]["buttonStyle"], "chamfer");

        // Block SVG upload on asset endpoint.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/assets/header-logo")
                    .header("cookie", &cookie_pair)
                    .header("x-csrf-token", &csrf_token)
                    .body(Body::from(
                        r#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);

        // Audit log records actions.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/admin/audit")
                    .header("cookie", &cookie_pair)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let audit_json: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(!audit_json["items"].as_array().unwrap().is_empty());

        // Clear cache succeeds.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/cache/clear")
                    .header("cookie", &cookie_pair)
                    .header("x-csrf-token", &csrf_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // Reset restores defaults.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/config/reset")
                    .header("cookie", &cookie_pair)
                    .header("x-csrf-token", &csrf_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/config")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let pub_reset: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(pub_reset["config"]["presetName"], "midnight-glass");

        // Logout revokes session.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/logout")
                    .header("cookie", &cookie_pair)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/admin/config")
                    .header("cookie", &cookie_pair)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn health_endpoint_returns_phase2_ok() {
        let (app, _pool) = test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], "ok");
        assert_eq!(json["service"], "hvn-elo");
        assert_eq!(json["phase"], "2-live");
        assert_eq!(json["elo_version"], elo::active_elo_version());
        assert_eq!(json["db_ok"], true);
    }

    #[tokio::test]
    async fn api_endpoints_serve_ingested_players_nations_and_matches() {
        let (app, pool) = test_app().await;
        let sample = r#"{
            "info": {
                "gameID": "gApi1",
                "num_turns": 4200,
                "config": { "gameMap": "White Sea", "difficulty": "Hard", "maxPlayers": 12 },
                "players": [
                    { "clientID": "c1", "username": "Galway", "clanTag": "JK", "team": "Humans", "publicID": "pub1", "stats": { "attacks": ["900000","300000","0"], "conquests": ["0","2","9"], "tiles": ["85000"], "finalTiles": "80000", "peakTroops": "900000", "gold": ["400000","200000","500000","0","0","0"], "units": { "city": ["6","2","1"] } } },
                    { "clientID": "c2", "username": "Prussia", "clanTag": "MARX", "team": "Humans", "publicID": "pub2", "stats": { "attacks": ["400000","200000","0"], "conquests": ["0","1","4"], "tiles": ["40000"], "finalTiles": "25000", "peakTroops": "450000", "gold": ["200000","100000","200000","0","0","0"], "units": { "city": ["3","1","0"] }, "killedAt": "2200" } },
                    { "clientID": "c3", "username": "Iberia", "clanTag": null, "team": "Humans", "publicID": "pub3", "stats": { "attacks": ["300000","150000","0"], "conquests": ["0","1","3"], "tiles": ["30000"], "finalTiles": "18000", "peakTroops": "320000", "gold": ["150000","80000","120000","0","0","0"], "units": { "city": ["2","0","0"] } } },
                    { "clientID": "c4", "username": "Normandy", "clanTag": null, "team": "Humans", "publicID": "pub4", "stats": { "attacks": ["200000","100000","0"], "conquests": ["0","0","2"], "tiles": ["20000"], "finalTiles": "0", "peakTroops": "220000", "gold": ["100000","50000","80000","0","0","0"], "units": { "city": ["1","0","0"] }, "killedAt": "1800" } },
                    { "clientID": "c5", "username": "Venice", "clanTag": null, "team": "Humans", "publicID": "pub5", "stats": { "attacks": ["100000","50000","0"], "conquests": ["0","0","1"], "tiles": ["10000"], "finalTiles": "0", "peakTroops": "100000", "gold": ["50000","20000","30000","0","0","0"], "units": { "city": ["1","0","0"] }, "killedAt": "700" } }
                ],
                "start": 1793491270407,
                "end": 1793491695069,
                "duration": 424,
                "winner": ["team", "Humans", "c1", "c3"]
            }
        }"#;
        let parsed = openfront::parse_game_detail(sample, None).unwrap();
        db::ingest_match(&pool, &parsed).await.unwrap();

        // GET /api/players
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/players?sort=rating&dir=desc")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let players_json: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(players_json["total"], 5);
        assert_eq!(players_json["items"][0]["name"], "Galway");

        // GET /api/players/pub1
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/players/pub1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let detail_json: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(detail_json["player"]["externalId"], "pub1");
        assert_eq!(detail_json["recentMatches"].as_array().unwrap().len(), 1);
        assert_eq!(detail_json["ratingHistory"].as_array().unwrap().len(), 1);

        // GET /api/nations + /api/nations/HARD (AI Nations)
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/nations")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let nations_json: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(nations_json["total"], 1);
        assert_eq!(nations_json["items"][0]["tag"], "HARD");

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/nations/HARD")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let nation_detail: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(nation_detail["nation"]["tag"], "HARD");
        assert_eq!(nation_detail["recentMatches"].as_array().unwrap().len(), 1);

        // GET /api/clans + /api/clans/JK
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/clans")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let clans_json: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        // Both sample clans have fewer than MIN_CLAN_PLAYERS (11) active players.
        assert_eq!(clans_json["total"], 0);
        assert_eq!(clans_json["minClanPlayers"], 11);

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/clans/JK")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let clan_detail: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(clan_detail["clan"]["tag"], "JK");
        // Unranked clans still resolve on direct lookup (clickable clan tags).
        assert_eq!(clan_detail["clan"]["isRanked"], false);
        assert!(clan_detail["clan"]["rank"].is_null());
        assert_eq!(clan_detail["topRoster"].as_array().unwrap().len(), 1);

        // GET /api/matches
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/matches?limit=10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let matches_json: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(matches_json["total"], 1);
        assert_eq!(matches_json["items"][0]["externalId"], "gApi1");

        // GET /api/matches/gApi1 (scoreboard with Elo deltas)
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/matches/gApi1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let md: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(md["summary"]["rated"], true);
        assert_eq!(md["participants"].as_array().unwrap().len(), 5);
        assert!(md["participants"][0]["delta"].as_f64().is_some());

        // GET /api/insights
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/insights")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let ins: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(ins["totalMatches"], 1);

        // GET /api/compare?a=pub1&b=pub2
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/compare?a=pub1&b=pub2")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let cmp: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(cmp["shared"]["sharedMatchesCount"], 1);
    }

    #[tokio::test]
    async fn root_serves_index_html() {
        let (app, _pool) = test_app().await;
        let response = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("HvN Elo"));
        assert!(html.contains("Unofficial"));
    }

    #[tokio::test]
    async fn spa_routes_and_deep_links_fallback_with_security_headers() {
        for route in [
            "/players",
            "/players/pub1",
            "/nations",
            "/nations/HARD",
            "/clans",
            "/clans/JK",
            "/matches",
            "/matches/gApi1",
            "/replay",
            "/legal",
            "/cookies",
            "/admin",
        ] {
            let (app, _pool) = test_app().await;
            let response = app
                .oneshot(Request::builder().uri(route).body(Body::empty()).unwrap())
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::OK, "route {route} failed");
            assert_eq!(
                response
                    .headers()
                    .get("x-content-type-options")
                    .and_then(|v| v.to_str().ok()),
                Some("nosniff")
            );
            assert_eq!(
                response
                    .headers()
                    .get("referrer-policy")
                    .and_then(|v| v.to_str().ok()),
                Some("strict-origin-when-cross-origin")
            );
            assert!(
                response.headers().contains_key("content-security-policy"),
                "missing CSP header on {route}"
            );
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let html = String::from_utf8_lossy(&body);
            assert!(html.contains("HvN Elo"));
            assert!(html.contains("panel-legal"));
        }
    }
}
