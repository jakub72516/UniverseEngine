//! HTTP API server for Universe Engine worlds.
//!
//! In-memory control plane over [`ue_runtime::WorldStore`]. World state
//! remains durably persisted by the runtime; the server is a convenience
//! front-end, not an extra source of truth.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Json};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use serde_json::{json, Value};
use ue_core::agent::AgentProgram;
use ue_core::state::EntitySpec;
use ue_runtime::commands::{
    CreateWorldRequest, SubmitCommand, SubmitRequest,
};
use ue_runtime::metrics::StoreMetrics;
use ue_runtime::WorldStore;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct ApiCounters {
    requests: AtomicU64,
    errors: AtomicU64,
    mutations: AtomicU64,
    verifications: AtomicU64,
}

impl ApiCounters {
    fn prometheus(&self) -> String {
        format!(
            "# HELP ue_api_requests_total HTTP requests served.\n\
             # TYPE ue_api_requests_total counter\n\
             ue_api_requests_total {}\n\
             # HELP ue_api_errors_total HTTP responses with a non-success status.\n\
             # TYPE ue_api_errors_total counter\n\
             ue_api_errors_total {}\n\
             # HELP ue_api_mutations_total Accepted world-mutating submissions.\n\
             # TYPE ue_api_mutations_total counter\n\
             ue_api_mutations_total {}\n\
             # HELP ue_api_verifications_total Verification requests.\n\
             # TYPE ue_api_verifications_total counter\n\
             ue_api_verifications_total {}\n",
            self.requests.load(Ordering::Relaxed),
            self.errors.load(Ordering::Relaxed),
            self.mutations.load(Ordering::Relaxed),
            self.verifications.load(Ordering::Relaxed),
        )
    }
}

#[derive(Clone)]
pub struct AppState {
    store: Arc<Mutex<WorldStore>>,
    counters: Arc<ApiCounters>,
}

type Shared = State<AppState>;

#[derive(Deserialize)]
struct CreateWorldBody {
    world_id: Option<String>,
    manifest: ue_core::manifest::WorldManifest,
    initial: ue_core::state::InitialState,
}

async fn health() -> impl IntoResponse {
    Json(json!({"status": "ok"}))
}

/// Request-scoped middleware; counts every request/response pair, including
/// errors, without touching world state.
async fn count_requests(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    state.counters.requests.fetch_add(1, Ordering::Relaxed);
    let response = next.run(request).await;
    if !response.status().is_success() {
        state.counters.errors.fetch_add(1, Ordering::Relaxed);
    }
    response
}

async fn metrics(State(state): Shared) -> Result<impl IntoResponse, StatusCode> {
    let store = state.store.lock().unwrap();
    let store_metrics = StoreMetrics::collect(&store).map_err(|e| {
        tracing::error!("metrics collection failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let body = format!(
        "{}{}",
        store_metrics.prometheus(),
        state.counters.prometheus()
    );
    Ok(([("content-type", "text/plain; version=0.0.4")], body))
}

async fn metrics_json(State(state): Shared) -> Result<impl IntoResponse, StatusCode> {
    let store = state.store.lock().unwrap();
    let store_metrics = StoreMetrics::collect(&store).map_err(|e| {
        tracing::error!("metrics collection failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(json!({
        "store": store_metrics,
        "api": {
            "requests_total": state.counters.requests.load(Ordering::Relaxed),
            "errors_total": state.counters.errors.load(Ordering::Relaxed),
            "mutations_total": state.counters.mutations.load(Ordering::Relaxed),
            "verifications_total": state.counters.verifications.load(Ordering::Relaxed),
        }
    })))
}

async fn worlds(State(state): Shared) -> impl IntoResponse {
    let store = state.store.lock().unwrap();
    Json(json!({ "worlds": store.list() }))
}

async fn create_world(State(state): Shared, Json(body): Json<CreateWorldBody>) -> Result<impl IntoResponse, StatusCode> {
    let mut store = state.store.lock().unwrap();
    let summary = store
        .create(CreateWorldRequest {
            world_id: body.world_id,
            manifest: body.manifest,
            initial: body.initial,
        })
        .map_err(|e| {
            tracing::error!("create_world failed: {e}");
            StatusCode::UNPROCESSABLE_ENTITY
        })?;
    state.counters.mutations.fetch_add(1, Ordering::Relaxed);
    Ok(Json(json!({ "world_id": summary.world_id, "branches": summary.branches.len() })))
}

async fn world(State(state): Shared, Path(id): Path<String>) -> Result<impl IntoResponse, StatusCode> {
    let store = state.store.lock().unwrap();
    let summary = store.world(&id).map_err(|_| StatusCode::NOT_FOUND)?.summary().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(summary_to_json(&summary)))
}

async fn submit(
    State(state): Shared,
    Path(id): Path<String>,
    Json(request): Json<SubmitRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    let mut store = state.store.lock().unwrap();
    let outcome = store
        .world_mut(&id)
        .and_then(|w| w.submit("main", request))
        .map_err(|e| {
            tracing::error!("submit failed: {e}");
            StatusCode::UNPROCESSABLE_ENTITY
        })?;
    state.counters.mutations.fetch_add(1, Ordering::Relaxed);
    Ok(Json(serde_json::to_value(&outcome).unwrap()))
}

async fn submit_branch(
    State(state): Shared,
    Path((id, branch)): Path<(String, String)>,
    Json(request): Json<SubmitRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    let mut store = state.store.lock().unwrap();
    let outcome = store
        .world_mut(&id)
        .and_then(|w| w.submit(&branch, request))
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    state.counters.mutations.fetch_add(1, Ordering::Relaxed);
    Ok(Json(serde_json::to_value(&outcome).unwrap()))
}

async fn spawn(
    State(state): Shared,
    Path(id): Path<String>,
    Json(body): Json<SpawnBody>,
) -> Result<impl IntoResponse, StatusCode> {
    let mut store = state.store.lock().unwrap();
    let outcome = store
        .world_mut(&id)
        .and_then(|w| {
            w.submit(
                "main",
                SubmitRequest {
                    request_id: body.request_id,
                    author: "api".to_string(),
                    timestamp_ms: None,
                    command: SubmitCommand::Spawn {
                        entities: body.entities,
                    },
                },
            )
        })
        .map_err(|e| {
            tracing::error!("spawn failed: {e}");
            StatusCode::UNPROCESSABLE_ENTITY
        })?;
    state.counters.mutations.fetch_add(1, Ordering::Relaxed);
    Ok(Json(serde_json::to_value(&outcome).unwrap()))
}

async fn register_agent(
    State(state): Shared,
    Path(id): Path<String>,
    Json(body): Json<RegisterAgentBody>,
) -> Result<impl IntoResponse, StatusCode> {
    let mut store = state.store.lock().unwrap();
    let outcome = store
        .world_mut(&id)
        .and_then(|w| w.submit("main", RegisterAgentBody::to_request(body, None)))
        .map_err(|e| {
            tracing::error!("register_agent failed: {e}");
            StatusCode::UNPROCESSABLE_ENTITY
        })?;
    state.counters.mutations.fetch_add(1, Ordering::Relaxed);
    Ok(Json(serde_json::to_value(&outcome).unwrap()))
}

#[derive(Deserialize)]
struct RegisterAgentBody {
    agent_id: String,
    entity_id: u64,
    program: AgentProgram,
    #[serde(default)]
    request_id: Option<String>,
}

impl RegisterAgentBody {
    fn to_request(self, request_id: Option<String>) -> SubmitRequest {
        SubmitRequest {
            request_id: request_id.or(self.request_id),
            author: "api".to_string(),
            timestamp_ms: None,
            command: SubmitCommand::RegisterAgent {
                agent_id: self.agent_id,
                entity_id: self.entity_id,
                program: self.program,
            },
        }
    }
}

async fn run_agent(
    State(state): Shared,
    Path(id): Path<String>,
    Json(body): Json<RunAgentBody>,
) -> Result<impl IntoResponse, StatusCode> {
    let mut store = state.store.lock().unwrap();
    let outcome = store
        .world_mut(&id)
        .and_then(|w| {
            w.submit(
                "main",
                SubmitRequest {
                    request_id: body.request_id,
                    author: "api".to_string(),
                    timestamp_ms: None,
                    command: SubmitCommand::RunAgent { agent_id: body.agent_id },
                },
            )
        })
        .map_err(|e| {
            tracing::error!("run_agent failed: {e}");
            StatusCode::UNPROCESSABLE_ENTITY
        })?;
    state.counters.mutations.fetch_add(1, Ordering::Relaxed);
    Ok(Json(serde_json::to_value(&outcome).unwrap()))
}

#[derive(Deserialize)]
struct RunAgentBody {
    agent_id: String,
    #[serde(default)]
    request_id: Option<String>,
}

async fn verify(State(state): Shared, Path(id): Path<String>) -> Result<impl IntoResponse, StatusCode> {
    let store = state.store.lock().unwrap();
    let report = store
        .world(&id)
        .and_then(|w| w.verify("main", None))
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    state.counters.verifications.fetch_add(1, Ordering::Relaxed);
    Ok(Json(serde_json::to_value(&report).unwrap()))
}

#[derive(Deserialize)]
struct SpawnBody {
    entities: Vec<EntitySpec>,
    #[serde(default)]
    request_id: Option<String>,
}

async fn state_view(
    State(state): Shared,
    Path(id): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<impl IntoResponse, StatusCode> {
    let store = state.store.lock().unwrap();
    let world = store.world(&id).map_err(|_| StatusCode::NOT_FOUND)?;
    let view = world
        .view(
            "main",
            ue_runtime::EntityQuery {
                min: [
                    world.manifest.ruleset.bounds_min[0],
                    world.manifest.ruleset.bounds_min[1],
                    world.manifest.ruleset.bounds_min[2],
                ],
                max: [
                    world.manifest.ruleset.bounds_max[0],
                    world.manifest.ruleset.bounds_max[1],
                    world.manifest.ruleset.bounds_max[2],
                ],
                limit: params
                    .get("limit")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1000),
                include_ghosts: false,
            },
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(serde_json::to_value(&view).unwrap()))
}

fn summary_to_json(summary: &ue_runtime::WorldSummary) -> Value {
    serde_json::to_value(summary).unwrap()
}

const INDEX_HTML: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Universe Engine</title></head>
<body><h1>Universe Engine API</h1><ul>
<li><a href="/health">/health</a></li><li><a href="/api/worlds">/api/worlds</a></li>
<li><a href="/api/metrics">/api/metrics</a></li><li><a href="/metrics">/metrics (Prometheus)</a></li></ul>
<pre id="worlds"></pre><script>
fetch('/api/worlds').then(r=>r.json()).then(j=>{document.getElementById('worlds').textContent=JSON.stringify(j,null,2)});
</script></body></html>"#;

async fn dashboard(State(_): Shared) -> impl IntoResponse {
    Html(INDEX_HTML)
}

impl AppState {
    pub fn new(store: WorldStore) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            counters: Arc::new(ApiCounters::default()),
        }
    }
}

/// Build the complete API router. Exposed for integration tests and embedding.
pub fn router(state: AppState) -> Router {
    Router::<AppState>::new()
        .route("/", get(dashboard))
        .route("/health", get(health))
        .route("/metrics", get(metrics))
        .route("/api/metrics", get(metrics_json))
        .route("/api/worlds", get(worlds))
        .route("/api/worlds/create", post(create_world))
        .route("/api/worlds/{id}", get(world))
        .route("/api/worlds/{id}/state", get(state_view))
        .route("/api/worlds/{id}/spawn", post(spawn))
        .route("/api/worlds/{id}/submit", post(submit))
        .route("/api/worlds/{id}/submit/{branch}", post(submit_branch))
        .route("/api/worlds/{id}/register-agent", post(register_agent))
        .route("/api/worlds/{id}/run-agent", post(run_agent))
        .route("/api/worlds/{id}/verify", post(verify))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            count_requests,
        ))
        .with_state(state)
}
