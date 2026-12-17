pub mod api;
pub mod db;
pub mod elo;
pub mod ingest;
pub mod openfront;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use sqlx::SqlitePool;
use tower_http::services::{ServeDir, ServeFile};

use crate::api::{AppState, ResponseCache};

pub fn build_app(public_dir: PathBuf, pool: SqlitePool, cache: Arc<ResponseCache>) -> Router {
    let index_file = public_dir.join("index.html");
    let static_service = ServeDir::new(public_dir).fallback(ServeFile::new(index_file));
    let state = AppState::new(pool, cache);

    api::router(state).fallback_service(static_service)
}
