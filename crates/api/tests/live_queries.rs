//! `POST /api/v1/search/live` through the router: registering a live
//! query runs one search, so it shares the search slots and budget
//! (SEARCH-05), and a full table refuses before any search runs.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use lodestar_api::events::{EventHub, EventSources, EventsConfig};
use lodestar_api::search_live::LiveConfig;
use lodestar_api::testing::router;
use lodestar_api::{ApiState, Auth, SearchGate};
use lodestar_search::SearchIndex;
use lodestar_store::{Store, StoreConfig};
use serde_json::Value;
use tower::ServiceExt;

struct Fixture {
    app: Router,
    hub: Arc<EventHub>,
    cookie: String,
    _dir: tempfile::TempDir,
}

fn fixture(total: usize) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    drop(Store::open(&db, StoreConfig::default()).unwrap());
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let token = auth.setup_token().unwrap();
    let set = auth
        .setup([127, 0, 0, 1].into(), &token, "correct horse battery")
        .unwrap();
    let cookie = set.split(';').next().unwrap().to_string();
    let hub = EventHub::start(
        EventsConfig {
            live: LiveConfig {
                total,
                ..LiveConfig::default()
            },
            ..EventsConfig::default()
        },
        EventSources::default(),
    );
    let app = Router::new()
        .nest(
            "/api/v1",
            router(ApiState {
                auth,
                index: Some(SearchIndex::in_memory().unwrap().into()),
                reader: Arc::new(Mutex::new(reader)),
                filters: None,
                settings: None,
                ops: None,
                user_data: None,
                hot: None,
                events: None,
                adult: Default::default(),
                insights: None,
            }),
        )
        .layer(Extension(hub.clone()));
    Fixture {
        app,
        hub,
        cookie,
        _dir: dir,
    }
}

fn register(cookie: &str) -> Request<Body> {
    Request::post("/api/v1/search/live")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, cookie)
        .body(Body::from(r#"{"q":"movie"}"#))
        .unwrap()
}

async fn call(app: &Router, req: Request<Body>) -> (StatusCode, Option<String>, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let retry = resp
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        retry,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// With every search slot taken, a registration waits the gate's wait,
/// then is `503 search_busy` with `Retry-After` and registers nothing; a
/// freed slot serves it and comes back.
#[tokio::test]
async fn a_live_registration_waits_for_a_search_slot() {
    let f = fixture(256);
    let gate = SearchGate::new(Duration::from_secs(10), Duration::from_millis(50), 1);
    let held = gate.hold().await;
    let app = f.app.clone().layer(Extension(gate.clone()));
    let (status, retry, body) = call(&app, register(&f.cookie)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "search_busy");
    assert_eq!(retry.as_deref(), Some("2"));
    assert_eq!(f.hub.live().len(), 0, "nothing registered");
    drop(held);
    let (status, _, body) = call(&app, register(&f.cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(f.hub.live().len(), 1);
    assert_eq!(gate.free(), 1);
    f.hub.close();
}

/// A registration's search keeps the search's budget: one spent before
/// it starts is `503 search_timeout` and registers nothing.
#[tokio::test]
async fn a_live_registration_keeps_the_search_budget() {
    let f = fixture(256);
    let app = f.app.clone().layer(Extension(SearchGate::new(
        Duration::ZERO,
        Duration::from_secs(10),
        8,
    )));
    let (status, retry, body) = call(&app, register(&f.cookie)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "search_timeout");
    assert_eq!(retry, None);
    assert_eq!(f.hub.live().len(), 0, "nothing registered");
    f.hub.close();
}

/// With the table full (another session's registration fills it), a
/// registration is `429 too_many_live_queries` at once: it never asks
/// for a search slot, so a gate with none free doesn't delay it.
#[tokio::test]
async fn a_full_live_table_refuses_before_searching() {
    let f = fixture(1);
    let other = lodestar_search::Node::All;
    f.hub
        .live()
        .register(u64::MAX, &other, false, 0, 0)
        .unwrap();
    // No slot free, and a wait far past the test's: any search would
    // be turned away as busy, not refused as full.
    let gate = SearchGate::new(Duration::from_secs(10), Duration::from_secs(30), 1);
    let _held = gate.hold().await;
    let app = f.app.clone().layer(Extension(gate.clone()));
    let (status, retry, body) =
        tokio::time::timeout(Duration::from_secs(10), call(&app, register(&f.cookie)))
            .await
            .expect("refused without waiting for a slot");
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["code"], "too_many_live_queries");
    assert_eq!(retry.as_deref(), Some("60"));
    assert_eq!(f.hub.live().len(), 1);
    f.hub.close();
}
