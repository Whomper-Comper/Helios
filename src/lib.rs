pub mod account_api;
#[cfg(test)]
mod account_tests;
pub mod accounts;
pub mod admin;
pub mod api;
pub mod assets;
pub mod calibrate;
pub mod config;
pub mod db;
pub mod elo;
pub mod elo_v2;
pub mod ingest;
pub mod openfront;
pub mod replay_facts;
pub mod tuner;
pub mod worker_api;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::http::HeaderValue;
use axum::http::header;
use sqlx::SqlitePool;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::accounts::AccountService;
use crate::admin::AdminAuth;
use crate::api::{AppState, ResponseCache};
use crate::worker_api::WorkerAuth;

const CONTENT_SECURITY_POLICY: &str = concat!(
    "default-src 'self'; ",
    "script-src 'self'; ",
    "style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; ",
    "font-src 'self' https://fonts.gstatic.com data:; ",
    "img-src 'self' data: blob:; ",
    "connect-src 'self'; ",
    "object-src 'none'; ",
    "frame-ancestors 'none'; ",
    "base-uri 'self'; ",
    "form-action 'self'"
);

pub fn build_app(public_dir: PathBuf, pool: SqlitePool, cache: Arc<ResponseCache>) -> Router {
    let admin = Arc::new(AdminAuth::from_env());
    build_app_with_admin(public_dir, pool, cache, admin)
}

pub fn build_app_with_admin(
    public_dir: PathBuf,
    pool: SqlitePool,
    cache: Arc<ResponseCache>,
    admin: Arc<AdminAuth>,
) -> Router {
    let worker_auth = Arc::new(WorkerAuth::from_env());
    let accounts = Arc::new(AccountService::from_env());
    build_app_with_auth(public_dir, pool, cache, admin, worker_auth, accounts)
}

pub fn build_app_with_auth(
    public_dir: PathBuf,
    pool: SqlitePool,
    cache: Arc<ResponseCache>,
    admin: Arc<AdminAuth>,
    worker_auth: Arc<WorkerAuth>,
    accounts: Arc<AccountService>,
) -> Router {
    let index_file = public_dir.join("index.html");
    let static_service = ServeDir::new(public_dir).fallback(ServeFile::new(index_file));
    let state = AppState::new(pool, cache, admin, worker_auth, accounts);

    api::router(state)
        .fallback_service(static_service)
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::REFERRER_POLICY,
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CONTENT_SECURITY_POLICY),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::HeaderName::from_static("cross-origin-opener-policy"),
            HeaderValue::from_static("same-origin-allow-popups"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::HeaderName::from_static("cross-origin-resource-policy"),
            HeaderValue::from_static("same-origin"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static("camera=(), geolocation=(), microphone=(), payment=()"),
        ))
}
