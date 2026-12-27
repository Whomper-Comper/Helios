//! End-to-end tests of accounts through the real router, with a stand-in for OpenFront's API.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use tower::ServiceExt;

use crate::accounts::{self, AccountService};
use crate::admin::AdminAuth;
use crate::api::ResponseCache;
use crate::ingest::OpenFrontClient;
use crate::worker_api::WorkerAuth;
use crate::{build_app_with_auth, db, openfront};

const SITE: &str = "helios.test";
/// Names and ids that must never appear once this player is anonymous.
const SECRET_ID: &str = "pubSecr3t";
const SECRET_NAME: &str = "TopSecretName";
const SECRET_CLAN: &str = "HUSH";

fn token(sub: &str, site: &str, valid_secs: i64, signature: &str) -> String {
    let part = |v: Value| URL_SAFE_NO_PAD.encode(v.to_string());
    format!(
        "{}.{}.{signature}",
        part(json!({ "alg": "EdDSA" })),
        part(json!({
            "typ": "identity", "sub": sub, "aud": site, "iss": "https://api.openfront.io",
            "exp": Utc::now().timestamp() + valid_secs
        }))
    )
}

/// Answers like OpenFront: signature `forged` is refused, `outage` is a server error.
async fn fake_openfront() -> String {
    async fn validate(headers: HeaderMap, Json(body): Json<Value>) -> axum::response::Response {
        assert_eq!(headers["user-agent"], "test-bot");
        let token = body["token"].as_str().unwrap();
        let mut parts = token.split('.').skip(1);
        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts.next().unwrap()).unwrap())
                .unwrap();
        match parts.next().unwrap() {
            "forged" => StatusCode::BAD_REQUEST.into_response(),
            "outage" => StatusCode::BAD_GATEWAY.into_response(),
            _ if body["audience"] != claims["aud"] => StatusCode::BAD_REQUEST.into_response(),
            _ => Json(json!({ "publicId": claims["sub"], "expiresAt": "x" })).into_response(),
        }
    }
    let app = Router::new().route("/public/identity_token/validate", post(validate));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    base
}

struct Site {
    app: Router,
    pool: SqlitePool,
}

impl Site {
    async fn new() -> Self {
        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let app = Self::app_on(&pool).await;
        Self { app, pool }
    }

    /// A server process on this database. A second one stands for a restart.
    async fn app_on(pool: &SqlitePool) -> Router {
        let client =
            OpenFrontClient::with_auth(fake_openfront().await, 150, None, "test-bot".to_string());
        build_app_with_auth(
            PathBuf::from("public"),
            pool.clone(),
            Arc::new(ResponseCache::new(std::time::Duration::ZERO)),
            Arc::new(AdminAuth::for_tests("admin", "pass")),
            Arc::new(WorkerAuth::for_tests(&[], 120)),
            Arc::new(AccountService::new(
                Some(SITE.to_string()),
                Some(client.unwrap()),
            )),
        )
    }

    async fn send(&self, method: &str, uri: &str, body: Value, who: Option<&Player>) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, SITE)
            .header("content-type", "application/json");
        if let Some(p) = who {
            req = req
                .header(header::COOKIE, format!("hvn_session={}", p.cookie))
                .header("x-csrf-token", &p.csrf);
        }
        Self::reply(&self.app, req.body(Body::from(body.to_string())).unwrap()).await
    }

    async fn reply(app: &Router, req: Request<Body>) -> Reply {
        let res = app.clone().oneshot(req).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Reply {
            status,
            headers,
            json: serde_json::from_str(&text).unwrap_or(Value::Null),
            text,
        }
    }

    async fn get(&self, uri: &str, who: Option<&Player>) -> Reply {
        self.send("GET", uri, json!({}), who).await
    }

    async fn try_token(&self, token: &str) -> Reply {
        self.send("POST", "/api/me/sign-in", json!({ "token": token }), None)
            .await
    }

    async fn sign_in(&self, public_id: &str) -> Player {
        let token = token(public_id, SITE, 600, &format!("ok{}", rand_text()));
        let res = self.try_token(&token).await;
        assert_eq!(res.status, StatusCode::OK, "{}", res.text);
        let cookie = res.headers["set-cookie"].to_str().unwrap();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        let cookie = cookie.split(['=', ';']).nth(1).unwrap().to_string();
        let mut p = Player {
            cookie,
            csrf: String::new(),
        };
        p.csrf = self.get("/api/me", Some(&p)).await.json["csrfToken"]
            .as_str()
            .unwrap()
            .to_string();
        p
    }

    async fn account(&self, who: &Player) -> Value {
        self.get("/api/me", Some(who)).await.json["account"].clone()
    }

    async fn play(&self, id: &str, minutes_ago: i64, humans_won: bool, players: &[(&str, &str)]) {
        self.play_lasting(id, minutes_ago, humans_won, players, 400)
            .await;
    }

    async fn play_lasting(
        &self,
        id: &str,
        minutes_ago: i64,
        humans_won: bool,
        players: &[(&str, &str)],
        secs: i64,
    ) {
        let start = Utc::now().timestamp_millis() - minutes_ago * 60_000 - secs * 1000;
        let list: Vec<Value> = players
            .iter()
            .enumerate()
            .map(|(i, (public_id, name))| {
                let clan = if *public_id == SECRET_ID {
                    SECRET_CLAN
                } else {
                    "OPEN"
                };
                json!({
                    "clientID": format!("c{i}"), "username": name, "clanTag": clan,
                    "team": "Humans", "publicID": public_id,
                    "stats": {
                        "attacks": ["600000", "100000", "0"], "conquests": ["0", "2", "3"],
                        "tiles": ["50000"], "finalTiles": (90_000 - i * 20_000).to_string(),
                        "gold": ["250000", "50000", "120000", "0", "0", "0"]
                    }
                })
            })
            .collect();
        let raw = json!({ "info": {
            "gameID": id, "num_turns": secs * 10,
            "config": { "gameMap": "World", "difficulty": "Impossible", "maxPlayers": 10 },
            "players": list, "start": start, "end": start + secs * 1000, "duration": secs,
            "winner": ["team", if humans_won { "Humans" } else { "Nations" }]
        }});
        let parsed = openfront::parse_game_detail(&raw.to_string(), None).unwrap();
        assert!(db::ingest_match(&self.pool, &parsed).await.unwrap());
    }

    /// Two rated matches and an unrated one, all led by the secret player.
    async fn with_matches() -> Self {
        let site = Self::new().await;
        let lobby = [
            (SECRET_ID, SECRET_NAME),
            ("pubB", "Bravo"),
            ("pubC", "Charlie"),
        ];
        site.play("gWon", 300, true, &lobby).await;
        site.play("gLost", 200, false, &lobby).await;
        site.play_lasting("gShort", 100, true, &lobby, 30).await;
        let rated: i64 =
            sqlx::query_scalar("SELECT COUNT(DISTINCT match_id) FROM match_participants")
                .fetch_one(&site.pool)
                .await
                .unwrap();
        assert_eq!(rated, 2);
        sqlx::query(
            "INSERT INTO role_ladders (role, player_id, rating, theta, games_played, avg_role_score, updated_at)
             SELECT 'slayer', id, 1200, 0, 5, 1, updated_at FROM players",
        )
        .execute(&site.pool)
        .await
        .unwrap();
        site
    }

    /// Every public answer that could name a player.
    async fn everything_public(&self) -> Vec<(String, Reply)> {
        let mut out = Vec::new();
        for uri in [
            "/api/players",
            "/api/players?sort=name",
            "/api/players/pubB",
            &format!("/api/players?q={SECRET_NAME}"),
            &format!("/api/players?q={SECRET_ID}"),
            &format!("/api/players?ids={SECRET_ID}"),
            &format!("/api/players/{SECRET_ID}"),
            "/api/players/1",
            "/api/leaderboard/slayer",
            &format!("/api/leaderboard/slayer?q={SECRET_NAME}"),
            "/api/insights",
            &format!("/api/compare?a={SECRET_ID}&b=pubB"),
            "/api/compare?a=1&b=pubB",
            "/api/clans",
            &format!("/api/clans/{SECRET_CLAN}"),
            "/api/nations",
            "/api/ai-maps",
            "/api/ai-maps/World::Impossible",
            "/api/matches",
            &format!("/api/matches?q={SECRET_NAME}"),
            "/api/matches/gWon",
            "/api/matches/gLost",
            "/api/matches/gShort",
            "/api/replay/status",
            "/api/health",
            "/api/config",
        ] {
            out.push((uri.to_string(), self.get(uri, None).await));
        }
        out
    }

    async fn assert_hidden(&self, when: &str) {
        for (uri, reply) in self.everything_public().await {
            // An error may repeat what the visitor typed.
            if reply.status == StatusCode::NOT_FOUND {
                continue;
            }
            assert!(reply.status.is_success(), "{uri}: {}", reply.text);
            for secret in [SECRET_NAME, SECRET_ID] {
                assert!(
                    !reply.text.contains(secret),
                    "{when}: {uri} shows {secret}: {}",
                    reply.text
                );
            }
        }
        for uri in [
            format!("/api/players/{SECRET_ID}"),
            "/api/players/1".to_string(),
            format!("/api/compare?a={SECRET_ID}&b=pubB"),
        ] {
            let status = self.get(&uri, None).await.status;
            assert_eq!(status, StatusCode::NOT_FOUND, "{when}: {uri}");
        }
        for q in [SECRET_NAME, SECRET_ID] {
            for list in ["players", "matches", "leaderboard/slayer"] {
                if (list, q) == ("matches", SECRET_ID) {
                    continue;
                }
                let found = self.get(&format!("/api/{list}?q={q}"), None).await;
                assert_eq!(found.json["total"], 0, "{when}: search {list} for {q}");
            }
        }
        for game in ["gWon", "gLost", "gShort"] {
            let board = self.get(&format!("/api/matches/{game}"), None).await;
            let row = board.json["participants"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["externalId"].as_str().unwrap().starts_with("hidden-"))
                .unwrap_or_else(|| panic!("{when}: {game} lost the hidden player"));
            assert_eq!(row["clanTag"], Value::Null);
        }
    }

    async fn hide(&self, who: &Player, anonymous: bool) {
        let res = self
            .send(
                "PUT",
                "/api/me/anonymous",
                json!({ "anonymous": anonymous }),
                Some(who),
            )
            .await;
        assert_eq!(res.status, StatusCode::OK, "{}", res.text);
        while self.account(who).await["applying"] == true {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}

struct Player {
    cookie: String,
    csrf: String,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    json: Value,
    text: String,
}

fn rand_text() -> String {
    let mut raw = [0u8; 8];
    getrandom::getrandom(&mut raw).unwrap();
    hex::encode(raw)
}

#[tokio::test]
async fn sign_in_accepts_only_fresh_tokens_for_this_site() {
    let site = Site::new().await;
    let good = token("pubA", SITE, 600, "ok");
    assert_eq!(site.try_token(&good).await.status, StatusCode::OK);
    for (bad, status, hint) in [
        (good.clone(), 400, "already used"),
        (token("pubA", SITE, -5, "ok"), 400, "expired"),
        (
            token("pubA", "ofstats.io", 600, "ok"),
            400,
            "different site",
        ),
        (token("pubA", SITE, 600, "forged"), 400, "did not accept"),
        (token("pubA", SITE, 601, "outage"), 503, "right now"),
        (token("bad id!", SITE, 600, "ok"), 400, "did not accept"),
        ("ofdata_key".to_string(), 400, "not an OpenFront link token"),
        ("a.b.c".to_string(), 400, "not an OpenFront link token"),
    ] {
        let res = site.try_token(&bad).await;
        assert_eq!(res.status.as_u16(), status, "{}", res.text);
        assert!(
            res.json["error"].as_str().unwrap().contains(hint),
            "{}",
            res.text
        );
    }
    // An outage does not use the token up, and the limit stops endless guessing.
    let mut last = StatusCode::OK;
    for _ in 0..10 {
        last = site.try_token("a.b.c").await.status;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    let accounts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
        .fetch_one(&site.pool)
        .await
        .unwrap();
    assert_eq!(accounts, 1);
}

#[tokio::test]
async fn accounts_stay_off_without_a_site_name() {
    let site = Site::with_matches().await;
    site.sign_in("pubB").await;
    let shown = site.get("/api/players/pubB", None).await.json["account"].clone();
    assert_eq!(shown["verified"], true);
    let app = build_app_with_auth(
        PathBuf::from("public"),
        site.pool.clone(),
        Arc::new(ResponseCache::default()),
        Arc::new(AdminAuth::for_tests("admin", "pass")),
        Arc::new(WorkerAuth::for_tests(&[], 120)),
        Arc::new(AccountService::disabled()),
    );
    let off = Site {
        app,
        pool: site.pool,
    };
    assert_eq!(
        off.get("/api/me", None).await.json,
        json!({ "enabled": false })
    );
    let shown = off.get("/api/players/pubB", None).await.json["account"].clone();
    assert_eq!(shown, Value::Null);
    let res = off.try_token(&token("pubA", SITE, 600, "ok")).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sessions_need_csrf_survive_restarts_and_can_be_revoked() {
    let site = Site::new().await;
    let phone = site.sign_in("pubA").await;
    let laptop = site.sign_in("pubA").await;

    let request = |uri: &str, extra: &[(&str, &str)]| {
        let mut req = Request::builder()
            .method("PUT")
            .uri(uri)
            .header("content-type", "application/json")
            .header(header::COOKIE, format!("hvn_session={}", phone.cookie));
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        req.body(Body::from(r#"{"anonymous":true}"#)).unwrap()
    };
    let uri = "/api/me/anonymous";
    for bad in [
        request(uri, &[("host", SITE)]),
        request(uri, &[("host", SITE), ("x-csrf-token", &laptop.csrf)]),
        request(
            uri,
            &[
                ("host", SITE),
                ("x-csrf-token", &phone.csrf),
                ("sec-fetch-site", "cross-site"),
            ],
        ),
        request(
            uri,
            &[
                ("host", SITE),
                ("x-csrf-token", &phone.csrf),
                ("origin", "https://evil.example"),
            ],
        ),
    ] {
        assert_eq!(
            Site::reply(&site.app, bad).await.status,
            StatusCode::FORBIDDEN
        );
    }

    // Another process on the same database, as after a deploy.
    let restarted = Site {
        app: Site::app_on(&site.pool).await,
        pool: site.pool.clone(),
    };
    assert_eq!(restarted.account(&phone).await["publicId"], "pubA");

    let devices = site.get("/api/me/dashboard", Some(&phone)).await.json["devices"].clone();
    let other = devices
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["current"] == false)
        .unwrap();
    let uri = format!("/api/me/devices/{}", other["id"].as_str().unwrap());
    assert_eq!(
        site.send("DELETE", &uri, json!({}), Some(&phone))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(site.account(&laptop).await, Value::Null);

    let tablet = site.sign_in("pubA").await;
    let all = json!({ "everywhere": true });
    assert_eq!(
        site.send("POST", "/api/me/sign-out", all, Some(&phone))
            .await
            .status,
        StatusCode::OK
    );
    for who in [&phone, &tablet] {
        assert_eq!(site.account(who).await, Value::Null);
        assert_eq!(
            site.get("/api/me/dashboard", Some(who)).await.status,
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn a_mirror_domain_points_to_the_real_site() {
    let site = Site::new().await;
    let on = |host: &'static str, method: &'static str, uri: &'static str| {
        let body = json!({ "token": token("pubA", SITE, 600, "ok") }).to_string();
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, host)
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap()
    };
    let mirror = Site::reply(&site.app, on("mirror.test", "GET", "/api/me")).await;
    assert_eq!(mirror.json["signInUrl"], "https://helios.test/me");
    let refused = Site::reply(&site.app, on("mirror.test", "POST", "/api/me/sign-in")).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    let local = Site::reply(&site.app, on("localhost:3000", "GET", "/api/me")).await;
    assert_eq!(local.json["signInUrl"], Value::Null);
}

#[tokio::test]
async fn an_anonymous_player_is_named_nowhere() {
    let site = Site::with_matches().await;
    let seen = |all: &[(String, Reply)]| {
        all.iter()
            .filter(|(_, r)| r.text.contains(SECRET_NAME))
            .count()
    };
    let before = site.everything_public().await;
    assert!(
        seen(&before) >= 12,
        "the check must see the name while it is public"
    );
    let ratings = all_ratings(&site.pool).await;

    let me = site.sign_in(SECRET_ID).await;
    let bio = json!({ "bio": "hello", "accent": "mint", "pins": ["gWon"] });
    assert_eq!(
        site.send("PUT", "/api/me/profile", bio, Some(&me))
            .await
            .status,
        StatusCode::OK
    );
    // A follower must not learn the alias either.
    let fan = site.sign_in("pubB").await;
    let uri = format!("/api/me/follows/{SECRET_ID}");
    assert_eq!(
        site.send("PUT", &uri, json!({}), Some(&fan)).await.status,
        StatusCode::OK
    );

    site.hide(&me, true).await;
    site.assert_hidden("after hiding").await;
    let alias = site.account(&me).await["aliasId"]
        .as_str()
        .unwrap()
        .to_string();
    let profile = site.get(&format!("/api/players/{alias}"), None).await;
    assert_eq!(profile.json["player"]["id"], 0);
    assert_eq!(profile.json["player"]["nation"], "Independent");
    assert_eq!(profile.json["account"], Value::Null);
    let seen_by_fan = site.get("/api/me/dashboard", Some(&fan)).await.json;
    assert_eq!(
        (&seen_by_fan["follows"], &seen_by_fan["feed"]),
        (&json!([]), &json!([]))
    );
    let by_alias = format!("/api/me/follows/{alias}");
    assert_eq!(
        site.send("PUT", &by_alias, json!({}), Some(&fan))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    // The owner still sees the real name.
    let own = site.get("/api/me/dashboard", Some(&me)).await.json;
    assert_eq!(own["detail"]["player"]["name"], SECRET_NAME);

    // New matches, a full recount and another player's deletion must not bring the name back.
    let lobby = [(SECRET_ID, SECRET_NAME), ("pubD", "Delta")];
    site.play("gNew", 5, true, &lobby).await;
    site.assert_hidden("after a new match").await;
    db::replay_all_matches(&site.pool).await.unwrap();
    site.assert_hidden("after a recount").await;
    db::purge_deleted_players(&site.pool, &["pubC".to_string()])
        .await
        .unwrap();
    site.assert_hidden("after a purge").await;

    // Showing the name again restores everything and gives up the alias.
    site.hide(&me, false).await;
    assert_eq!(
        site.get(&format!("/api/players/{alias}"), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let shown = site.get("/api/matches", None).await;
    assert!(shown.text.contains(SECRET_NAME) && !shown.text.contains("Anonymous"));
    site.hide(&me, true).await;
    assert_ne!(site.account(&me).await["aliasId"], alias.as_str());

    // Hiding changed no rating: the same matches give the same numbers.
    let plain = Site::with_matches().await;
    assert_eq!(all_ratings(&plain.pool).await, ratings);
}

async fn all_ratings(pool: &SqlitePool) -> Vec<(String, f64, i64)> {
    sqlx::query_as("SELECT external_id, rating, games_played FROM players ORDER BY external_id")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Every table and column that contains the text.
async fn mentions(pool: &SqlitePool, text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for db_name in ["main", "facts"] {
        let tables: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT name FROM {db_name}.sqlite_master WHERE type = 'table'"
        ))
        .fetch_all(pool)
        .await
        .unwrap();
        for table in tables {
            let columns = sqlx::query(&format!("PRAGMA {db_name}.table_info('{table}')"))
                .fetch_all(pool)
                .await
                .unwrap();
            for c in columns {
                let col: String = c.get("name");
                let hit: bool = sqlx::query_scalar(&format!(
                    "SELECT EXISTS (SELECT 1 FROM {db_name}.\"{table}\" WHERE INSTR(CAST(\"{col}\" AS TEXT), ?1) > 0)"
                ))
                .bind(text)
                .fetch_one(pool)
                .await
                .unwrap();
                if hit {
                    found.push(format!("{table}.{col}"));
                }
            }
        }
    }
    found
}

#[tokio::test]
async fn deletion_on_openfront_removes_every_trace() {
    let site = Site::with_matches().await;
    let me = site.sign_in(SECRET_ID).await;
    let fan = site.sign_in("pubB").await;
    let uri = format!("/api/me/follows/{SECRET_ID}");
    site.send("PUT", &uri, json!({}), Some(&fan)).await;
    let star = json!({ "add": [format!("p:{SECRET_ID}"), "p:pubC", "n:OPEN"] });
    site.send("POST", "/api/me/stars", star, Some(&fan)).await;
    sqlx::query(
        "INSERT INTO account_notifications (account_id, kind, dedupe, public_id, created_at)
         SELECT id, 'passed', ?1 || ':today', ?1, created_at FROM accounts WHERE public_id = 'pubB'",
    )
    .bind(SECRET_ID)
    .execute(&site.pool)
    .await
    .unwrap();
    site.hide(&me, true).await;
    let alias = site.account(&me).await["aliasId"]
        .as_str()
        .unwrap()
        .to_string();
    site.send(
        "POST",
        "/api/me/stars",
        json!({ "add": [format!("p:{alias}")] }),
        Some(&fan),
    )
    .await;
    assert!(mentions(&site.pool, SECRET_ID).await.len() >= 6);

    let gone = db::purge_deleted_players(&site.pool, &[SECRET_ID.to_string()])
        .await
        .unwrap();
    assert_eq!((gone.accounts_deleted, gone.players_deleted), (1, 1));
    for trace in [SECRET_ID, SECRET_NAME, &alias, "Anonymous "] {
        assert_eq!(
            mentions(&site.pool, trace).await,
            Vec::<String>::new(),
            "{trace}"
        );
    }
    assert_eq!(site.account(&me).await, Value::Null);
    let mut stars = site.account(&fan).await["stars"]
        .as_array()
        .unwrap()
        .clone();
    stars.sort_by_key(|s| s.to_string());
    assert_eq!(stars, ["n:OPEN", "p:pubC"]);
    // A token made just before the deletion no longer opens an account.
    let late = site.try_token(&token(SECRET_ID, SITE, 590, "late")).await;
    assert_eq!(late.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn deleting_the_helios_account_can_keep_the_name_hidden() {
    let site = Site::with_matches().await;
    let me = site.sign_in(SECRET_ID).await;
    site.hide(&me, true).await;
    let res = site
        .send(
            "DELETE",
            "/api/me",
            json!({ "keepHidden": true }),
            Some(&me),
        )
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(site.account(&me).await, Value::Null);
    site.assert_hidden("after deleting the account").await;

    let me = site.sign_in(SECRET_ID).await;
    assert_eq!(site.account(&me).await["anonymous"], true);
    site.send(
        "DELETE",
        "/api/me",
        json!({ "keepHidden": false }),
        Some(&me),
    )
    .await;
    accounts::apply_label_changes(&site.pool).await.unwrap();
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM accounts) + (SELECT COUNT(*) FROM account_sessions)
              + (SELECT COUNT(*) FROM player_privacy) + (SELECT COUNT(*) FROM match_label_overrides)
              + (SELECT COUNT(*) FROM account_achievements)",
    )
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert_eq!(left, 0);
    let profile = site.get(&format!("/api/players/{SECRET_ID}"), None).await;
    assert_eq!(
        profile.json["player"]["name"], SECRET_NAME,
        "the rating stays public"
    );
}

#[tokio::test]
async fn new_results_reach_the_inbox_once() {
    let site = Site::with_matches().await;
    let me = site.sign_in("pubB").await;
    let kinds = |items: &Value| {
        let mut k: Vec<String> = items["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["kind"].as_str().unwrap().to_string())
            .collect();
        k.sort();
        k
    };
    accounts::sweep(&site.pool).await.unwrap();
    let inbox = site.get("/api/me/notifications", Some(&me)).await.json;
    assert_eq!(
        kinds(&inbox),
        Vec::<String>::new(),
        "old matches are no news"
    );

    let rating = site.get("/api/players/pubB", None).await.json["player"]["rating"]
        .as_f64()
        .unwrap();
    let goal = |t: f64| json!({ "target": t });
    assert_eq!(
        site.send("PUT", "/api/me/goal", goal(rating - 1.0), Some(&me))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        site.send("PUT", "/api/me/goal", goal(rating + 1.0), Some(&me))
            .await
            .status,
        StatusCode::OK
    );
    // pubC is behind now and gets ahead below.
    sqlx::query("UPDATE players SET rating = rating - 200 WHERE external_id = 'pubC'")
        .execute(&site.pool)
        .await
        .unwrap();
    assert_eq!(
        site.send("PUT", "/api/me/follows/pubC", json!({}), Some(&me))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        site.send("PUT", "/api/me/follows/pubB", json!({}), Some(&me))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    // Counts as played after the account was made.
    site.play("gLater", -10, true, &[("pubB", "Bravo"), ("pubD", "Delta")])
        .await;
    sqlx::query("UPDATE players SET rating = 1300 WHERE external_id = 'pubC'")
        .execute(&site.pool)
        .await
        .unwrap();
    for _ in 0..2 {
        accounts::sweep(&site.pool).await.unwrap();
    }
    let inbox = site.get("/api/me/notifications", Some(&me)).await.json;
    assert_eq!(kinds(&inbox), ["goal", "match", "passed"]);
    assert_eq!(site.account(&me).await["unread"], 3);
    let feed = site.get("/api/me/dashboard", Some(&me)).await.json;
    assert_eq!(feed["feed"].as_array().unwrap().len(), 2);
    assert!(feed["goal"]["reachedAt"].is_string());
    let earned = |key: &str| {
        let list = feed["achievements"].as_array().unwrap();
        list.iter().find(|a| a["key"] == key).unwrap()["earnedAt"].is_string()
    };
    assert!(earned("impossible-win") && earned("role-100") && !earned("matches-10"));

    // Hiding pubC removes that entry; muting and reading work.
    accounts::set_anonymous(&site.pool, "pubC", true)
        .await
        .unwrap();
    site.send(
        "PUT",
        "/api/me/settings",
        json!({ "muted": ["goal", "nonsense"] }),
        Some(&me),
    )
    .await;
    let inbox = site.get("/api/me/notifications", Some(&me)).await.json;
    assert_eq!(kinds(&inbox), ["match"]);
    site.send("POST", "/api/me/notifications/read", json!({}), Some(&me))
        .await;
    assert_eq!(site.account(&me).await["unread"], 0);
}

#[tokio::test]
async fn a_profile_shows_only_what_its_owner_shares() {
    let site = Site::with_matches().await;
    let me = site.sign_in("pubB").await;
    let save = |bio: &str, accent: &str, pins: &[&str]| json!({ "bio": bio, "accent": accent, "pins": pins });
    for bad in [
        save("see evil.com now", "mint", &[]),
        save("https://x", "mint", &[]),
        save(&"x".repeat(161), "mint", &[]),
        save("hi", "url(evil)", &[]),
        save("hi", "mint", &["gShort"]),
        save("hi", "mint", &["a", "b", "c", "d"]),
    ] {
        assert_eq!(
            site.send("PUT", "/api/me/profile", bad, Some(&me))
                .await
                .status,
            StatusCode::BAD_REQUEST
        );
    }
    let good = save(
        "Rail  player,\n v2.0 \u{202e}since e.g. 2024.",
        "mint",
        &["gWon", "gWon"],
    );
    assert_eq!(
        site.send("PUT", "/api/me/profile", good, Some(&me))
            .await
            .status,
        StatusCode::OK
    );

    let shown = site.get("/api/players/pubB", None).await.json["account"].clone();
    assert_eq!(shown["bio"], "Rail player, v2.0 since e.g. 2024.");
    assert_eq!(shown["pins"].as_array().unwrap().len(), 1);
    assert_eq!(shown["verified"], true);
    assert_eq!(
        shown.get("follows"),
        None,
        "the follow list is private by default"
    );

    let private = json!({ "shareBadge": false, "shareProfile": false, "shareAchievements": false });
    site.send("PUT", "/api/me/settings", private, Some(&me))
        .await;
    let shown = site.get("/api/players/pubB", None).await.json["account"].clone();
    assert_eq!(shown, Value::Null, "nothing shows that an account exists");

    // Admin tools need an admin, not a player.
    assert_eq!(
        site.get("/api/admin/accounts", Some(&me)).await.status,
        StatusCode::UNAUTHORIZED
    );
    accounts::admin_set_locked(&site.pool, 1, true)
        .await
        .unwrap();
    accounts::admin_clear_bio(&site.pool, 1).await.unwrap();
    let locked = site
        .send(
            "PUT",
            "/api/me/profile",
            save("again", "mint", &[]),
            Some(&me),
        )
        .await;
    assert_eq!(locked.status, StatusCode::BAD_REQUEST);
    assert_eq!(site.account(&me).await["bio"], "");
}

#[tokio::test]
async fn stars_merge_and_visits_are_compared() {
    let site = Site::with_matches().await;
    let me = site.sign_in("pubB").await;
    let change = json!({ "add": ["p:pubC", "n:OPEN", "pubC", "p:a,b"], "remove": ["n:NONE"] });
    site.send("POST", "/api/me/stars", change, Some(&me)).await;
    site.send(
        "POST",
        "/api/me/stars",
        json!({ "remove": ["n:OPEN"] }),
        Some(&me),
    )
    .await;
    assert_eq!(site.account(&me).await["stars"], json!(["p:pubC"]));

    let first = site.get("/api/me/dashboard", Some(&me)).await.json;
    assert_eq!(first["sinceLastVisit"], Value::Null);
    sqlx::query("UPDATE accounts SET latest_at = '2026-01-01T00:00:00.000Z', latest_rating = latest_rating - 12.5")
        .execute(&site.pool).await.unwrap();
    for _ in 0..2 {
        let again = site.get("/api/me/dashboard", Some(&me)).await.json;
        assert!((again["sinceLastVisit"]["change"].as_f64().unwrap() - 12.5).abs() < 1e-6);
    }
}
