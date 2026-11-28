//! HTTP API server entry point.
//!
//! All routing/handler logic lives in the `ue-api` library so it can be
//! embedded and integration-tested. This binary only opens the durable store
//! and serves the router.

use std::path::PathBuf;

use ue_api::{router, AppState};
use ue_runtime::{WorldStore, DEFAULT_DATA_DIR};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();
    let root = std::env::var("UE_API_DATA").unwrap_or_else(|_| DEFAULT_DATA_DIR.to_string());
    let data = PathBuf::from(&root);
    let store = WorldStore::open(&data, Default::default())
        .unwrap_or_else(|e| panic!("open data dir {root}: {e}"));
    let state = AppState::new(store);
    let app = router(state);
    let bind = std::env::var("UE_API_BIND").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .unwrap_or_else(|e| panic!("bind {bind}: {e}"));
    tracing::info!("listening on http://{bind}");
    axum::serve(listener, app).await.unwrap();
}
