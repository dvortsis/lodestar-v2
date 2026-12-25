//! `/workers` through the router, over a fake of the binary's
//! `WorkersApi`: every action, the session guard (no session, an API key,
//! a proxy header), id and range validation, the error envelope, and that
//! the join token appears in the create response and nowhere else: not in
//! any other route's body, not in an error, not in a log line.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, Once};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use axum::{Extension, Router};
use lodestar_api::dto::workers::{
    DhtPin, Worker, WorkerBudget, WorkerIntensity, WorkerList, WorkerPatch, WorkerRevoked,
    WorkerStatus,
};
use lodestar_api::ops::BoxFuture;
use lodestar_api::testing::router;
use lodestar_api::workers::{NewToken, WorkersApi, WorkersError};
use lodestar_api::{ApiState, Auth};
use lodestar_log::{Mask, Record, Sink};
use lodestar_store::{Store, StoreConfig};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "lsj1aaaabbbbccccddddeeeeffffgggghhhhiiiijjjjkkkkllllmmmmnnnnooooppppqqqqrrrrssssttttuuuuvvvvwwwwxxxxyyyyzzzz2222333344445555666677";
const PASSWORD: &str = "correct horse battery";

/// Every log line, every kind shown.
static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
struct Capture;
impl Sink for Capture {
    fn record(&self, r: &Record<'_>) {
        let line = format!("{} {}", r.event.id, r.text(Mask(u32::MAX), None));
        LINES.lock().unwrap_or_else(|e| e.into_inner()).push(line);
    }
}
static CAPTURE: Capture = Capture;

fn capture() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = lodestar_log::set_sink(&CAPTURE);
    });
}

/// A fleet of one worker, id 3, as the binary would answer.
#[derive(Debug, Default)]
struct Fake {
    workers: Mutex<BTreeMap<u32, Worker>>,
    calls: Mutex<Vec<String>>,
}

fn worker(id: u32) -> Worker {
    Worker {
        budget: WorkerBudget {
            cpu_permille: 1000,
            down_kbps: 0,
            ram_mb: 0,
            up_kbps: 0,
        },
        claimed: Some(10),
        clock_offset_ms: Some(-12),
        connected_since: Some(1_700_000_000),
        display_name: None,
        drained: false,
        version: None,
        vpn_down: false,
        clock_skewed: false,
        cpu_permille: Some(150),
        dht: DhtPin::Auto,
        external_ips: vec!["81.2.69.7".into()],
        fetched: Some(8),
        id,
        intensity: WorkerIntensity::Balanced,
        last_seen_at: Some(1_792_677_600),
        leases: 2,
        name: Some("nas".into()),
        paused: false,
        pool_cap: 50_000,
        processed: Some(8),
        rss_mb: Some(120),
        quarantine: None,
        spool_bytes: Some(0),
        status: WorkerStatus::Online,
    }
}

impl Fake {
    fn new() -> Fake {
        let f = Fake::default();
        f.workers.lock().unwrap().insert(3, worker(3));
        f
    }

    fn act(
        &self,
        what: &str,
        id: u32,
        f: impl FnOnce(&mut Worker),
    ) -> Result<Worker, WorkersError> {
        self.calls.lock().unwrap().push(format!("{what} {id}"));
        let mut all = self.workers.lock().unwrap();
        let w = all.get_mut(&id).ok_or(WorkersError::UnknownWorker)?;
        f(w);
        Ok(w.clone())
    }
}

impl WorkersApi for Fake {
    fn list(&self) -> BoxFuture<'_, Result<WorkerList, WorkersError>> {
        Box::pin(async move {
            Ok(WorkerList::new(
                true,
                None,
                self.workers.lock().unwrap().values().cloned().collect(),
            ))
        })
    }

    fn create_token(&self, name: String) -> BoxFuture<'_, Result<NewToken, WorkersError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("token {name}"));
            if name == "taken" {
                return Err(WorkersError::NameInUse);
            }
            Ok(NewToken {
                token: TOKEN.into(),
                name,
                expires_at: 1_792_678_500,
                port: 8091,
            })
        })
    }

    fn drain(&self, id: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async move { self.act("drain", id, |w| w.status = WorkerStatus::Draining) })
    }

    fn resume(&self, id: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async move { self.act("resume", id, |w| w.status = WorkerStatus::Online) })
    }

    fn pause(&self, id: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async move { self.act("pause", id, |w| w.status = WorkerStatus::Paused) })
    }

    fn revoke(&self, id: u32) -> BoxFuture<'_, Result<WorkerRevoked, WorkersError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("revoke {id}"));
            let w = self
                .workers
                .lock()
                .unwrap()
                .remove(&id)
                .ok_or(WorkersError::UnknownWorker)?;
            Ok(WorkerRevoked {
                certificates: 1,
                gone_within_secs: 5,
                id,
                leases_returned: w.leases,
                name: w.name,
            })
        })
    }

    fn update(&self, id: u32, patch: WorkerPatch) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async move {
            self.act("update", id, |w| {
                if let Some(cap) = patch.pool_cap {
                    w.pool_cap = cap;
                }
                if let Some(p) = patch.dht {
                    w.dht = p;
                }
                if let Some(name) = patch.display_name {
                    w.display_name = name;
                }
            })
        })
    }
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    fake: Option<Arc<Fake>>,
    _dir: tempfile::TempDir,
}

fn fixture_with(fake: bool) -> Fixture {
    capture();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let api = router(ApiState {
        auth: auth.clone(),
        index: None,
        reader: Arc::new(Mutex::new(reader)),
        filters: None,
        settings: None,
        ops: None,
        user_data: Some(Arc::new(Mutex::new(store))),
        insights: None,
        adult: Default::default(),
        hot: None,
        events: None,
    });
    let fake = fake.then(|| Arc::new(Fake::new()));
    // As `lodestar serve` layers it.
    let mut app = Router::new().nest("/api/v1", api);
    if let Some(f) = &fake {
        app = app.layer(Extension(f.clone() as Arc<dyn WorkersApi>));
    }
    Fixture {
        app,
        auth,
        fake,
        _dir: dir,
    }
}

fn fixture() -> Fixture {
    fixture_with(true)
}

fn req(method: &str, uri: &str, cookie: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "nas.local:8190")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    let body = body.map_or(Body::empty(), |v| Body::from(v.to_string()));
    let mut req = b.body(body).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 9, 0, 1], 1))));
    req
}

struct Reply {
    status: u16,
    text: String,
    body: Value,
    cache: Option<String>,
}

async fn send(f: &Fixture, req: Request<Body>) -> Reply {
    let resp = f.app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let cache = resp
        .headers()
        .get(header::CACHE_CONTROL)
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    Reply {
        status,
        body: serde_json::from_str(&text).unwrap_or(Value::Null),
        text,
        cache,
    }
}

fn session(f: &Fixture) -> String {
    let token = f.auth.setup_token().unwrap();
    let set = f
        .auth
        .setup([127, 0, 0, 1].into(), &token, PASSWORD)
        .unwrap();
    set.split(';').next().unwrap().to_string()
}

/// Every route but the create, with a body where it takes one.
fn others() -> Vec<(&'static str, &'static str, Option<Value>)> {
    vec![
        ("GET", "/api/v1/workers", None),
        ("POST", "/api/v1/workers/3/drain", None),
        ("POST", "/api/v1/workers/3/pause", None),
        ("POST", "/api/v1/workers/3/resume", None),
        (
            "PATCH",
            "/api/v1/workers/3",
            Some(json!({ "pool_cap": 10 })),
        ),
        ("POST", "/api/v1/workers/3/revoke", None),
    ]
}

#[tokio::test]
async fn every_route_refuses_callers_who_arent_the_admin() {
    let f = fixture();
    let cookie = session(&f);
    // A real API key, every scope: still not the admin.
    let key = send(
        &f,
        req(
            "POST",
            "/api/v1/keys",
            Some(&cookie),
            Some(json!({ "name": "arr", "kind": "api_key", "scopes": ["search", "torznab", "feeds"], "password": PASSWORD })),
        ),
    )
    .await;
    assert_eq!(key.status, 201, "{}", key.text);
    let secret = key.body["secret"].as_str().unwrap().to_string();
    let mut all = others();
    all.push((
        "POST",
        "/api/v1/workers/tokens",
        Some(json!({ "name": "w1", "password": PASSWORD })),
    ));
    for (method, path, body) in all {
        let r = send(&f, req(method, path, None, body.clone())).await;
        assert_eq!(r.status, 401, "{method} {path}: {}", r.text);
        for (name, value) in [
            ("x-api-key", secret.as_str()),
            ("authorization", &format!("Bearer {secret}")),
            ("remote-user", "admin"),
        ] {
            let mut q = req(method, path, None, body.clone());
            q.headers_mut().insert(name, value.parse().unwrap());
            let r = send(&f, q).await;
            assert_eq!(r.status, 401, "{method} {path} with {name}: {}", r.text);
        }
    }
    assert!(f.fake.as_ref().unwrap().calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_token_is_shown_once_with_its_commands() {
    let f = fixture();
    let cookie = session(&f);
    let r = send(
        &f,
        req(
            "POST",
            "/api/v1/workers/tokens",
            Some(&cookie),
            Some(json!({ "name": "w1", "password": PASSWORD })),
        ),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.text);
    assert_eq!(r.cache.as_deref(), Some("no-store"));
    assert_eq!(r.body["token"], TOKEN);
    assert_eq!(r.body["name"], "w1");
    assert_eq!(r.body["address"], "https://nas.local:8091");
    assert_eq!(r.body["expires_at"], 1_792_678_500);
    let c = &r.body["commands"];
    let read = c["cli_read"].as_str().unwrap();
    assert!(read.contains("read -rs") && !read.contains(TOKEN), "{read}");
    assert!(
        read.starts_with("( ") && read.ends_with(" )"),
        "a subshell: {read}"
    );
    assert!(read.contains("--join 'https://nas.local:8091' "), "{read}");
    assert_eq!(
        c["cli"],
        format!(
            "printf '%s\\n' '{TOKEN}' | lodestar worker --join 'https://nas.local:8091' --token-file -"
        )
    );
    let run = c["docker_run"].as_str().unwrap();
    assert!(
        run.contains(&format!("-e LODESTAR_TOKEN='{TOKEN}'")),
        "{run}"
    );
    assert!(
        run.contains("-e LODESTAR_JOIN='https://nas.local:8091'"),
        "{run}"
    );
    assert!(
        c["compose"]
            .as_str()
            .unwrap()
            .contains("LODESTAR_JOIN: \"https://nas.local:8091\"")
    );
    for k in ["unraid", "windows"] {
        assert!(c[k].as_str().unwrap().contains("https://nas.local:8091"));
    }

    // Every other route, and every refusal, is free of it.
    for (method, path, body) in others() {
        let r = send(&f, req(method, path, Some(&cookie), body)).await;
        assert!(r.status < 500, "{method} {path}: {}", r.text);
        assert!(
            !r.text.contains(TOKEN) && !r.text.contains("lsj1"),
            "{method} {path}: {}",
            r.text
        );
    }
    for body in [
        json!({ "name": "taken", "password": PASSWORD }),
        json!({ "name": "Bad Name", "password": PASSWORD }),
        json!({ "nope": 1 }),
    ] {
        let r = send(
            &f,
            req("POST", "/api/v1/workers/tokens", Some(&cookie), Some(body)),
        )
        .await;
        assert!(r.status >= 400, "{}", r.text);
        assert!(!r.text.contains("lsj1"), "{}", r.text);
    }
    let log = LINES.lock().unwrap().join("\n");
    assert!(
        !log.contains(TOKEN) && !log.contains(&TOKEN[4..60]),
        "{log}"
    );
}

#[tokio::test]
async fn token_refusals() {
    let f = fixture();
    let cookie = session(&f);
    let post = |body: Value| req("POST", "/api/v1/workers/tokens", Some(&cookie), Some(body));
    let r = send(&f, post(json!({ "name": "taken", "password": PASSWORD }))).await;
    assert_eq!(
        (r.status, r.body["error"]["code"].as_str()),
        (409, Some("name_in_use"))
    );
    for bad in ["", "-a", "a-", "UPPER", "a b", &"x".repeat(64)] {
        let r = send(&f, post(json!({ "name": bad, "password": PASSWORD }))).await;
        assert_eq!(r.status, 400, "{bad:?}: {}", r.text);
        assert_eq!(r.body["error"]["code"], "bad_name");
        assert_eq!(r.body["error"]["field"], "name");
    }
    // Not JSON, or cross-site: refused before anything happens.
    let mut q = post(json!({ "name": "w2", "password": PASSWORD }));
    q.headers_mut().remove(header::CONTENT_TYPE);
    assert_eq!(send(&f, q).await.status, 415);
    let mut q = post(json!({ "name": "w2", "password": PASSWORD }));
    q.headers_mut()
        .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
    assert_eq!(send(&f, q).await.status, 403);
    // No workers API in this process: workers are off.
    let off = fixture_with(false);
    let cookie = session(&off);
    let r = send(
        &off,
        req(
            "POST",
            "/api/v1/workers/tokens",
            Some(&cookie),
            Some(json!({ "name": "w1", "password": PASSWORD })),
        ),
    )
    .await;
    assert_eq!(
        (r.status, r.body["error"]["code"].as_str()),
        (409, Some("workers_off"))
    );
}

#[tokio::test]
async fn each_action_reaches_the_binary() {
    let f = fixture();
    let cookie = session(&f);
    let post = |path: &str| req("POST", path, Some(&cookie), None);
    let list = send(&f, req("GET", "/api/v1/workers", Some(&cookie), None)).await;
    assert_eq!(list.status, 200);
    assert_eq!(list.body["allowed"], true);
    assert_eq!(list.body["workers"][0]["id"], 3);
    assert_eq!(
        list.body["workers"][0]["external_ips"],
        json!(["81.2.69.7"])
    );
    for (path, status) in [
        ("/api/v1/workers/3/drain", "draining"),
        ("/api/v1/workers/3/pause", "paused"),
        ("/api/v1/workers/3/resume", "online"),
    ] {
        let r = send(&f, post(path)).await;
        assert_eq!(
            (r.status, r.body["status"].as_str()),
            (200, Some(status)),
            "{path}"
        );
    }
    let r = send(
        &f,
        req(
            "PATCH",
            "/api/v1/workers/3",
            Some(&cookie),
            Some(json!({ "pool_cap": 1234, "dht": "off" })),
        ),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(
        (r.body["pool_cap"].as_u64(), r.body["dht"].as_str()),
        (Some(1234), Some("off"))
    );
    let r = send(&f, post("/api/v1/workers/3/revoke")).await;
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(
        r.body,
        json!({ "certificates": 1, "gone_within_secs": 5, "id": 3, "leases_returned": 2, "name": "nas" })
    );
    assert_eq!(
        *f.fake.as_ref().unwrap().calls.lock().unwrap(),
        ["drain 3", "pause 3", "resume 3", "update 3", "revoke 3"]
    );
}

/// X-vpn-worker-status: a worker that says its VPN is down is listed
/// with `vpn_down`, and every other one with it false.
#[tokio::test]
async fn the_list_says_which_workers_have_their_vpn_down() {
    let f = fixture();
    let cookie = session(&f);
    let get = || req("GET", "/api/v1/workers", Some(&cookie), None);
    let list = send(&f, get()).await;
    assert_eq!(list.body["workers"][0]["vpn_down"], json!(false));
    f.fake.as_ref().unwrap().workers.lock().unwrap().insert(
        4,
        Worker {
            vpn_down: true,
            ..worker(4)
        },
    );
    let list = send(&f, get()).await;
    assert_eq!(list.status, 200, "{}", list.text);
    let down: Vec<_> = list.body["workers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| (w["id"].clone(), w["vpn_down"].clone()))
        .collect();
    assert_eq!(down, [(json!(3), json!(false)), (json!(4), json!(true))]);
}

#[tokio::test]
async fn ids_are_checked_and_unknown_ones_are_404() {
    let f = fixture();
    let cookie = session(&f);
    for path in [
        "/api/v1/workers/9/drain",
        "/api/v1/workers/0/pause",
        "/api/v1/workers/9/revoke",
    ] {
        let r = send(&f, req("POST", path, Some(&cookie), None)).await;
        assert_eq!(
            (r.status, r.body["error"]["code"].as_str()),
            (404, Some("unknown_worker")),
            "{path}"
        );
    }
    for path in [
        "/api/v1/workers/abc/drain",
        "/api/v1/workers/-1/pause",
        "/api/v1/workers/99999999999/resume",
    ] {
        let r = send(&f, req("POST", path, Some(&cookie), None)).await;
        assert_eq!(r.status, 400, "{path}: {}", r.text);
    }
    // Worker 0 is the coordinator itself: never reached.
    let r = send(
        &f,
        req("PATCH", "/api/v1/workers/0", Some(&cookie), Some(json!({}))),
    )
    .await;
    assert_eq!(r.status, 404);
    assert!(
        f.fake
            .as_ref()
            .unwrap()
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|c| !c.ends_with(" 0"))
    );
    // Without a workers API (a single machine): an empty list, nothing to act on.
    let off = fixture_with(false);
    let cookie = session(&off);
    let r = send(&off, req("GET", "/api/v1/workers", Some(&cookie), None)).await;
    assert_eq!(
        (r.status, r.body.clone()),
        (
            200,
            json!({ "allowed": false, "start_failure": null, "offline": 0, "skewed": 0, "workers": [] })
        )
    );
    let r = send(
        &off,
        req("POST", "/api/v1/workers/3/drain", Some(&cookie), None),
    )
    .await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn patch_ranges_are_enforced() {
    let f = fixture();
    let cookie = session(&f);
    let budget = |cpu: u32, ram: u64| json!({ "budget": { "cpu_permille": cpu, "ram_mb": ram } });
    let with = |key: &str, v: Value| {
        let mut b = budget(1, 0);
        b["budget"][key] = v;
        b
    };
    for (body, field) in [
        (budget(0, 0), "budget.cpu_permille"),
        (budget(1001, 0), "budget.cpu_permille"),
        (budget(1, 1_048_577), "budget.ram_mb"),
        (with("up_kbps", json!(1000)), "budget.up_kbps"),
        (with("down_kbps", json!(0)), "budget.down_kbps"),
        (json!({ "pool_cap": 0 }), "pool_cap"),
        (json!({ "pool_cap": 1_000_001 }), "pool_cap"),
    ] {
        let r = send(
            &f,
            req(
                "PATCH",
                "/api/v1/workers/3",
                Some(&cookie),
                Some(body.clone()),
            ),
        )
        .await;
        assert_eq!(r.status, 422, "{body}: {}", r.text);
        assert_eq!(r.body["error"]["code"], "invalid_value");
        assert_eq!(r.body["error"]["field"], field);
    }
    for body in [
        json!({ "intensity": "turbo" }),
        json!({ "dht": "on" }),
        json!({ "pool_cap": -1 }),
        json!({ "budget": { "cpu_permille": 70000, "ram_mb": 0 } }),
        json!({ "token": "x" }),
    ] {
        let r = send(
            &f,
            req(
                "PATCH",
                "/api/v1/workers/3",
                Some(&cookie),
                Some(body.clone()),
            ),
        )
        .await;
        assert_eq!(r.status, 422, "{body}: {}", r.text);
        assert_eq!(r.body["error"]["code"], "bad_body");
    }
    assert!(
        f.fake.as_ref().unwrap().calls.lock().unwrap().is_empty(),
        "nothing reached it"
    );
    // Left out or null is as good as not there.
    let mut ok = budget(1000, 1_048_576);
    ok["budget"]["up_kbps"] = Value::Null;
    let r = send(
        &f,
        req("PATCH", "/api/v1/workers/3", Some(&cookie), Some(ok)),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text);
}

/// A display name reaches the binary trimmed; `""` and `null` remove it;
/// one too long, on two lines, or with a control or invisible character is
/// refused before it gets there. The joined name and id can't be patched.
#[tokio::test]
async fn display_names_are_trimmed_checked_and_cleared() {
    let f = fixture();
    let cookie = session(&f);
    let patch = |body: Value| req("PATCH", "/api/v1/workers/3", Some(&cookie), Some(body));
    let longest = "é".repeat(64);
    for (body, shown) in [
        (
            json!({ "display_name": "  Garage NAS \u{00a0}" }),
            json!("Garage NAS"),
        ),
        (json!({ "display_name": longest }), json!(longest)),
        (json!({}), json!(longest)),
        (json!({ "display_name": "  " }), Value::Null),
        (json!({ "display_name": "Attic" }), json!("Attic")),
        (json!({ "display_name": null }), Value::Null),
    ] {
        let r = send(&f, patch(body.clone())).await;
        assert_eq!(r.status, 200, "{body}: {}", r.text);
        assert_eq!(r.body["display_name"], shown, "{body}");
        assert_eq!(r.body["name"], "nas", "{body}");
    }
    let calls = f.fake.as_ref().unwrap().calls.lock().unwrap().len();
    for bad in [
        "é".repeat(65),
        "two\nlines".into(),
        "tab\there".into(),
        "line\u{2028}separator".into(),
        "\u{202e}reversed".into(),
        "zero\u{200b}width".into(),
        "tag\u{e0041}".into(),
        "nul\u{0}".into(),
    ] {
        let r = send(&f, patch(json!({ "display_name": bad }))).await;
        assert_eq!(r.status, 422, "{bad:?}: {}", r.text);
        assert_eq!(r.body["error"]["code"], "invalid_value");
        assert_eq!(r.body["error"]["field"], "display_name");
    }
    for body in [
        json!({ "name": "other" }),
        json!({ "id": 5 }),
        json!({ "version": "9.9.9" }),
        json!({ "display_name": 7 }),
    ] {
        let r = send(&f, patch(body.clone())).await;
        assert_eq!(r.status, 422, "{body}: {}", r.text);
        assert_eq!(r.body["error"]["code"], "bad_body");
    }
    assert_eq!(
        f.fake.as_ref().unwrap().calls.lock().unwrap().len(),
        calls,
        "no refused patch reached it"
    );
}

#[tokio::test]
async fn a_token_needs_the_password_now() {
    let f = fixture();
    let cookie = session(&f);
    let post = |body: Value| req("POST", "/api/v1/workers/tokens", Some(&cookie), Some(body));
    for (body, status, code) in [
        (json!({ "name": "w1" }), 428, "confirm_required"),
        (
            json!({ "name": "w1", "password": "" }),
            428,
            "confirm_required",
        ),
        (
            json!({ "name": "w1", "password": "wrong horse" }),
            401,
            "bad_password",
        ),
    ] {
        let r = send(&f, post(body.clone())).await;
        assert_eq!(
            (r.status, r.body["error"]["code"].as_str()),
            (status, Some(code)),
            "{body}"
        );
        assert!(!r.text.contains("lsj1"), "{}", r.text);
    }
    // Nothing was created.
    assert!(f.fake.as_ref().unwrap().calls.lock().unwrap().is_empty());
    let log = LINES.lock().unwrap().join("\n");
    assert!(!log.contains(TOKEN), "{log}");
    let r = send(&f, post(json!({ "name": "w1", "password": PASSWORD }))).await;
    assert_eq!(r.status, 201, "{}", r.text);
}

#[tokio::test]
async fn every_write_refuses_another_origin_and_non_json() {
    let f = fixture();
    let cookie = session(&f);
    let mut writes: Vec<_> = others()
        .into_iter()
        .filter(|(m, _, _)| *m != "GET")
        .collect();
    writes.push((
        "POST",
        "/api/v1/workers/tokens",
        Some(json!({ "name": "w1", "password": PASSWORD })),
    ));
    for (method, path, body) in writes {
        let mut q = req(method, path, Some(&cookie), body.clone());
        q.headers_mut()
            .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        let r = send(&f, q).await;
        assert_eq!(
            (r.status, r.body["error"]["code"].as_str()),
            (403, Some("cross_origin")),
            "{method} {path}"
        );
        let mut q = req(method, path, Some(&cookie), body);
        q.headers_mut().remove(header::CONTENT_TYPE);
        assert_eq!(send(&f, q).await.status, 415, "{method} {path}");
    }
    assert!(
        f.fake.as_ref().unwrap().calls.lock().unwrap().is_empty(),
        "nothing reached it"
    );
}

#[test]
fn debug_never_shows_the_token_or_password() {
    use lodestar_api::dto::workers::{CreateWorkerToken, JoinCommands, WorkerTokenCreated};
    let commands = JoinCommands {
        cli: TOKEN.into(),
        cli_read: "read".into(),
        compose: TOKEN.into(),
        docker_run: TOKEN.into(),
        unraid: "u".into(),
        windows: "w".into(),
    };
    let created = WorkerTokenCreated {
        address: "https://nas:8091".into(),
        commands: commands.clone(),
        expires_at: 1,
        name: "w1".into(),
        token: TOKEN.into(),
    };
    let req = CreateWorkerToken {
        name: "w1".into(),
        password: Some(PASSWORD.into()),
    };
    for text in [
        format!("{created:?}"),
        format!("{commands:?}"),
        format!("{req:?}"),
    ] {
        assert!(!text.contains("lsj1") && !text.contains(PASSWORD), "{text}");
    }
}

/// X-cluster-start-retry: the start failure's labels are the log line's,
/// and `start_failure` is always in the list, null when nothing fails.
#[test]
fn start_failure_labels_match_the_log_and_are_null_when_fine() {
    use lodestar_api::dto::workers::{
        ClusterStartFailure, ClusterStartKind as K, ClusterStartStep as S,
    };
    let steps = [S::Bind, S::Store, S::Secrets, S::Pki, S::Pauses, S::Server];
    for s in steps {
        assert_eq!(
            serde_json::to_value(s).unwrap(),
            serde_json::json!(s.as_str())
        );
    }
    let kinds = [
        K::AddrInUse,
        K::AddrNotAvailable,
        K::PermissionDenied,
        K::Io,
        K::Store,
        K::Secrets,
        K::Tls,
        K::Corrupt,
        K::Random,
        K::Pki,
        K::TaskFailed,
    ];
    for k in kinds {
        assert_eq!(
            serde_json::to_value(k).unwrap(),
            serde_json::json!(k.as_str())
        );
    }
    let fine = WorkerList::new(true, None, vec![]);
    assert_eq!(
        serde_json::to_value(&fine).unwrap(),
        serde_json::json!({
            "allowed": true, "start_failure": null, "offline": 0, "skewed": 0, "workers": []
        })
    );
    let failing = WorkerList::new(
        true,
        Some(ClusterStartFailure {
            step: S::Bind,
            kind: K::AddrInUse,
            next_retry_at: 1_700_000_000,
        }),
        vec![],
    );
    assert_eq!(
        serde_json::to_value(&failing).unwrap()["start_failure"],
        serde_json::json!({"step": "bind", "kind": "addr_in_use", "next_retry_at": 1_700_000_000})
    );
}

/// The list counts offline workers and connected ones whose clock is off
/// itself, so no screen adds them up (`docs/metrics.md`). An offline
/// worker's last clock reading doesn't count as skewed.
#[test]
fn the_list_counts_offline_and_skewed_workers() {
    let with = |id, status, clock_skewed| Worker {
        status,
        clock_skewed,
        ..worker(id)
    };
    let list = WorkerList::new(
        true,
        None,
        vec![
            with(1, WorkerStatus::Online, false),
            with(2, WorkerStatus::Online, true),
            with(3, WorkerStatus::Paused, true),
            with(4, WorkerStatus::Offline, false),
            with(5, WorkerStatus::Offline, true),
            with(6, WorkerStatus::Quarantined, false),
            // Told to stop: no problem to count.
            Worker {
                drained: true,
                ..with(7, WorkerStatus::Offline, false)
            },
        ],
    );
    assert_eq!((list.offline, list.skewed), (2, 2));
    let json = serde_json::to_value(&list).unwrap();
    assert_eq!((&json["offline"], &json["skewed"]), (&json!(2), &json!(2)));
}
