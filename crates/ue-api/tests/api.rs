use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tempfile::tempdir;
use tower::ServiceExt;
use ue_api::{router, AppState};
use ue_core::scenarios::demo_world;
use ue_runtime::{RuntimeOptions, WorldStore};

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn text_body(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn post_json(uri: &str, body: &Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn api_create_submit_verify_and_metrics() {
    let dir = tempdir().unwrap();
    let store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    let app = router(AppState::new(store));

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json_body(response).await["status"], "ok");

    let (manifest, initial) = demo_world("apiw", 5, 10);
    let create = json!({
        "world_id": "apiw",
        "manifest": manifest,
        "initial": initial,
    });
    let response = app
        .clone()
        .oneshot(post_json("/api/worlds/create", &create))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json_body(response).await["world_id"], "apiw");

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/worlds")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let worlds = json_body(response).await;
    assert_eq!(worlds["worlds"], json!(["apiw"]));

    let submit = json!({
        "request_id": "api-step-1",
        "author": "test",
        "command": { "type": "step", "steps": 2 }
    });
    let response = app
        .clone()
        .oneshot(post_json("/api/worlds/apiw/submit", &submit))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let outcome = json_body(response).await;
    assert_eq!(outcome["seq"], 1);
    assert_eq!(outcome["step_index"], 2);
    assert_eq!(outcome["duplicate"], false);

    // Duplicate request ids are idempotent at the API boundary too.
    let response = app
        .clone()
        .oneshot(post_json("/api/worlds/apiw/submit", &submit))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json_body(response).await["duplicate"], true);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/worlds/apiw/verify")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let report = json_body(response).await;
    assert_eq!(report["steps_executed"], 2);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let metrics = json_body(response).await;
    assert_eq!(metrics["store"]["world_count"], 1);
    assert_eq!(metrics["store"]["worlds"][0]["branches"][0]["step_index"], 2);
    assert!(metrics["api"]["requests_total"].as_u64().unwrap() >= 6);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let text = text_body(response).await;
    assert!(text.contains("ue_worlds 1"));
    assert!(text.contains("ue_branch_step_index{world=\"apiw\",branch=\"main\"} 2"));
    assert!(text.contains("ue_api_requests_total"));

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/worlds/missing")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}
