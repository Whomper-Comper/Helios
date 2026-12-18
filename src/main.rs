use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hvn_elo::api::ResponseCache;
use hvn_elo::elo;
use hvn_elo::ingest::{self, IngestConfig};
use hvn_elo::{build_app, db};
use tokio::sync::watch;
use tracing::info;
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

    // Initialize EloConfig once from environment/.env so all routes and workers agree.
    let elo_cfg = elo::active_config();
    info!(
        elo_version = %elo_cfg.elo_version,
        min_team_size = elo_cfg.min_team_size,
        min_duration_secs = elo_cfg.min_duration_secs,
        skip_modded_rules = elo_cfg.skip_modded_rules,
        "loaded HvN Elo configuration"
    );

    if std::env::args().any(|a| a == "--replay") {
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
            ingest::run_poller(poller_pool, poller_cache, cfg, shutdown_rx).await;
        }))
    } else {
        info!("OpenFront background poller disabled via INGEST_ENABLED=false");
        None
    };

    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .expect("valid HOST:PORT socket address");
    let app = build_app(public_dir, pool, cache);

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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use hvn_elo::openfront;
    use tower::ServiceExt;

    async fn test_app() -> (axum::Router, sqlx::SqlitePool) {
        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let cache = Arc::new(ResponseCache::default());
        let app = build_app(PathBuf::from("public"), pool.clone(), cache);
        (app, pool)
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
            "/legal",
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
