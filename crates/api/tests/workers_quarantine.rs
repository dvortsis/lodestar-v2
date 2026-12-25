//! WK-13's `/workers` routes through the router, over a fake of the
//! binary's `WorkersApi`: quarantine, release (fresh password: 428 and
//! 401), the purge preview and the purge job (password, progress,
//! cancel, one at a time, an unknown worker leaving no job), the session
//! and same-origin guards, and that no password reaches a response or a
//! log line.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use axum::{Extension, Router};
use lodestar_api::dto::workers::{
    DhtPin, PurgeTorrents, QuarantineReason, Worker, WorkerBudget, WorkerIntensity, WorkerList,
    WorkerPatch, WorkerPurgePreview, WorkerQuarantine, WorkerRevoked, WorkerStatus,
};
use lodestar_api::ops::BoxFuture;
use lodestar_api::testing::router;
use lodestar_api::workers::{
    NewToken, PurgeBegun, PurgeFinished, PurgeStep, UnattributedStep, WorkersApi, WorkersError,
};
use lodestar_api::{ApiState, Auth};
use lodestar_log::{Mask, Record, Sink};
use lodestar_store::{Store, StoreConfig};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";
const WRONG: &str = "a wrong guess at it";
const DEADLINE: Duration = Duration::from_secs(20);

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

fn worker(id: u32) -> Worker {
    Worker {
        budget: WorkerBudget {
            cpu_permille: 1000,
            down_kbps: 0,
            ram_mb: 0,
            up_kbps: 0,
        },
        claimed: None,
        clock_offset_ms: None,
        connected_since: None,
        display_name: None,
        drained: false,
        version: None,
        vpn_down: false,
        clock_skewed: false,
        cpu_permille: None,
        dht: DhtPin::Auto,
        external_ips: Vec::new(),
        fetched: None,
        id,
        intensity: WorkerIntensity::Balanced,
        last_seen_at: None,
        leases: 2,
        name: Some("nas".into()),
        paused: false,
        pool_cap: 64,
        processed: None,
        quarantine: None,
        rss_mb: None,
        spool_bytes: None,
        status: WorkerStatus::Online,
    }
}

/// Worker 3, with 5 stored torrents (2 per step) and 3 unattributed
/// ones; every purge step waits for a permit on `gate`, and a begin on
/// `begin` while `hold_begin` is set. One torrent it stored commits after
/// the steps, for the finish to delete.
struct Fake {
    worker: Mutex<Option<Worker>>,
    left: Mutex<u64>,
    calls: Mutex<Vec<String>>,
    gate: Semaphore,
    hold_begin: std::sync::atomic::AtomicBool,
    begin: Semaphore,
}

impl Fake {
    fn new(open: bool) -> Fake {
        Fake {
            worker: Mutex::new(Some(worker(3))),
            left: Mutex::new(5),
            calls: Mutex::new(Vec::new()),
            gate: Semaphore::new(if open { Semaphore::MAX_PERMITS } else { 0 }),
            hold_begin: std::sync::atomic::AtomicBool::new(false),
            begin: Semaphore::new(0),
        }
    }

    fn call(&self, c: String) {
        self.calls.lock().unwrap().push(c);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn known(&self, id: u32) -> Result<Worker, WorkersError> {
        self.worker
            .lock()
            .unwrap()
            .clone()
            .filter(|w| w.id == id)
            .ok_or(WorkersError::UnknownWorker)
    }
}

impl WorkersApi for Fake {
    fn list(&self) -> BoxFuture<'_, Result<WorkerList, WorkersError>> {
        Box::pin(async move {
            Ok(WorkerList::new(
                true,
                None,
                self.worker.lock().unwrap().iter().cloned().collect(),
            ))
        })
    }
    fn create_token(&self, _: String) -> BoxFuture<'_, Result<NewToken, WorkersError>> {
        Box::pin(async { Err(WorkersError::Off) })
    }
    fn drain(&self, id: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async move { self.known(id) })
    }
    fn resume(&self, id: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async move {
            let w = self.known(id)?;
            if w.quarantine.is_some() {
                return Err(WorkersError::Quarantined);
            }
            Ok(w)
        })
    }
    fn pause(&self, id: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async move { self.known(id) })
    }
    fn revoke(&self, _: u32) -> BoxFuture<'_, Result<WorkerRevoked, WorkersError>> {
        Box::pin(async { Err(WorkersError::Off) })
    }
    fn update(&self, id: u32, _: WorkerPatch) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async move { self.known(id) })
    }

    fn quarantine(&self, id: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async move {
            self.call(format!("quarantine {id}"));
            self.known(id)?;
            let mut w = self.worker.lock().unwrap();
            let w = w.as_mut().unwrap();
            w.quarantine = Some(WorkerQuarantine {
                since: Some(1_792_677_600),
                reason: QuarantineReason::Admin,
            });
            w.status = WorkerStatus::Quarantined;
            w.leases = 0;
            Ok(w.clone())
        })
    }

    fn release(&self, id: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async move {
            self.call(format!("release {id}"));
            self.known(id)?;
            let mut w = self.worker.lock().unwrap();
            let w = w.as_mut().unwrap();
            w.quarantine = None;
            w.status = WorkerStatus::Online;
            Ok(w.clone())
        })
    }

    fn purge_preview(
        &self,
        id: u32,
        unattributed: bool,
    ) -> BoxFuture<'_, Result<WorkerPurgePreview, WorkersError>> {
        Box::pin(async move {
            self.call(format!("preview {id} {unattributed}"));
            let w = self.known(id)?;
            Ok(WorkerPurgePreview::new(
                id,
                w.name,
                true,
                PurgeTorrents {
                    torrents: *self.left.lock().unwrap(),
                    with_claims: 1,
                },
                1,
                unattributed.then_some(PurgeTorrents {
                    torrents: 3,
                    with_claims: 0,
                }),
            ))
        })
    }

    fn begin_purge(&self, id: u32) -> BoxFuture<'_, Result<PurgeBegun, WorkersError>> {
        Box::pin(async move {
            self.call(format!("begin {id}"));
            if self.hold_begin.load(std::sync::atomic::Ordering::SeqCst) {
                self.begin.acquire().await.unwrap().forget();
            }
            let w = self.known(id)?;
            Ok(PurgeBegun {
                name: w.name,
                torrents: *self.left.lock().unwrap(),
            })
        })
    }

    fn purge_step(&self, id: u32) -> BoxFuture<'_, Result<PurgeStep, WorkersError>> {
        Box::pin(async move {
            self.gate.acquire().await.unwrap().forget();
            self.call(format!("step {id}"));
            let mut left = self.left.lock().unwrap();
            let deleted = (*left).min(2);
            *left -= deleted;
            Ok(PurgeStep {
                deleted,
                done: *left == 0,
            })
        })
    }

    fn purge_unattributed_step(
        &self,
        after: i64,
    ) -> BoxFuture<'_, Result<UnattributedStep, WorkersError>> {
        Box::pin(async move {
            self.call(format!("unattributed {after}"));
            Ok(match after {
                0 => UnattributedStep {
                    deleted: 2,
                    next: Some(10),
                },
                _ => UnattributedStep {
                    deleted: 1,
                    next: None,
                },
            })
        })
    }

    fn finish_purge(
        &self,
        id: u32,
        deleted: u64,
    ) -> BoxFuture<'_, Result<PurgeFinished, WorkersError>> {
        Box::pin(async move {
            self.call(format!("finish {id} {deleted}"));
            Ok(PurgeFinished {
                torrents: 1,
                insights_rows: 4,
            })
        })
    }
}

/// A binary that answers WK-14's methods only: WK-13's are off.
struct Bare;

impl WorkersApi for Bare {
    fn list(&self) -> BoxFuture<'_, Result<WorkerList, WorkersError>> {
        Box::pin(async { Err(WorkersError::Off) })
    }
    fn create_token(&self, _: String) -> BoxFuture<'_, Result<NewToken, WorkersError>> {
        Box::pin(async { Err(WorkersError::Off) })
    }
    fn drain(&self, _: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async { Err(WorkersError::Off) })
    }
    fn resume(&self, _: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async { Err(WorkersError::Off) })
    }
    fn pause(&self, _: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async { Err(WorkersError::Off) })
    }
    fn revoke(&self, _: u32) -> BoxFuture<'_, Result<WorkerRevoked, WorkersError>> {
        Box::pin(async { Err(WorkersError::Off) })
    }
    fn update(&self, _: u32, _: WorkerPatch) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(async { Err(WorkersError::Off) })
    }
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    _dir: tempfile::TempDir,
}

fn fixture(api: Arc<dyn WorkersApi>) -> Fixture {
    capture();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let state = ApiState {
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
    };
    // As `lodestar serve` layers it.
    let app = Router::new()
        .nest("/api/v1", router(state))
        .layer(Extension(api));
    Fixture {
        app,
        auth,
        _dir: dir,
    }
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
}

async fn send(f: &Fixture, req: Request<Body>) -> Reply {
    let resp = f.app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    Reply {
        status,
        body: serde_json::from_str(&text).unwrap_or(Value::Null),
        text,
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

/// Polls job `id` until `done` holds of it, for at most [`DEADLINE`].
async fn job_until(f: &Fixture, cookie: &str, id: u64, done: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let r = send(
            f,
            req("GET", &format!("/api/v1/jobs/{id}"), Some(cookie), None),
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.text);
        if done(&r.body) {
            return r.body;
        }
        assert!(start.elapsed() < DEADLINE, "job {id} is still {}", r.text);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn routes() -> Vec<(&'static str, &'static str, Option<Value>)> {
    vec![
        ("POST", "/api/v1/workers/3/quarantine", None),
        (
            "POST",
            "/api/v1/workers/3/release",
            Some(json!({ "password": PASSWORD })),
        ),
        (
            "POST",
            "/api/v1/workers/3/purge",
            Some(json!({ "password": PASSWORD })),
        ),
        ("GET", "/api/v1/workers/3/purge/preview", None),
    ]
}

#[tokio::test]
async fn every_route_needs_the_admins_session_and_writes_need_the_same_origin() {
    let fake = Arc::new(Fake::new(true));
    let f = fixture(fake.clone());
    let cookie = session(&f);
    for (method, path, body) in routes() {
        let r = send(&f, req(method, path, None, body.clone())).await;
        assert_eq!(r.status, 401, "{method} {path}: {}", r.text);
        let mut q = req(method, path, None, body.clone());
        q.headers_mut()
            .insert("remote-user", "admin".parse().unwrap());
        assert_eq!(send(&f, q).await.status, 401, "{method} {path} via a proxy");
        if method == "GET" {
            continue;
        }
        let mut q = req(method, path, Some(&cookie), body.clone());
        q.headers_mut()
            .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        let r = send(&f, q).await;
        assert_eq!(r.status, 403, "{method} {path}: {}", r.text);
        let mut q = req(method, path, Some(&cookie), body.clone());
        q.headers_mut()
            .insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
        let r = send(&f, q).await;
        assert_eq!(r.status, 415, "{method} {path}: {}", r.text);
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    // The built-in worker isn't a worker here.
    for (method, path, body) in routes() {
        let path = path.replace("/3/", "/0/");
        let r = send(&f, req(method, &path, Some(&cookie), body)).await;
        assert_eq!(r.status, 404, "{method} {path}: {}", r.text);
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[tokio::test]
async fn quarantine_then_release_with_a_fresh_password() {
    let fake = Arc::new(Fake::new(true));
    let f = fixture(fake.clone());
    let cookie = session(&f);
    let r = send(
        &f,
        req("POST", "/api/v1/workers/3/quarantine", Some(&cookie), None),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(r.body["status"], "quarantined");
    assert_eq!(
        r.body["quarantine"],
        json!({ "since": 1_792_677_600, "reason": "admin" })
    );
    // A quarantined worker can't be resumed.
    let r = send(
        &f,
        req("POST", "/api/v1/workers/3/resume", Some(&cookie), None),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "worker_quarantined");
    // Release: no password, an empty one, a wrong one, then the right one.
    let release = |body: Value| {
        req(
            "POST",
            "/api/v1/workers/3/release",
            Some(&cookie),
            Some(body),
        )
    };
    for body in [json!({}), json!({ "password": "" })] {
        let r = send(&f, release(body)).await;
        assert_eq!(r.status, 428, "{}", r.text);
        assert_eq!(r.body["error"]["code"], "confirm_required");
    }
    let r = send(&f, release(json!({ "password": WRONG }))).await;
    assert_eq!(r.status, 401, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "bad_password");
    // Unknown fields are refused, so a misspelt password can't pass.
    let r = send(&f, release(json!({ "pasword": PASSWORD }))).await;
    assert_eq!(r.status, 422, "{}", r.text);
    assert_eq!(fake.calls(), vec!["quarantine 3"]);
    let r = send(&f, release(json!({ "password": PASSWORD }))).await;
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(r.body["status"], "online");
    assert_eq!(r.body["quarantine"], Value::Null);
    assert_eq!(fake.calls(), vec!["quarantine 3", "release 3"]);
    // An unknown worker.
    let r = send(
        &f,
        req("POST", "/api/v1/workers/9/quarantine", Some(&cookie), None),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.text);
}

#[tokio::test]
async fn the_preview_changes_nothing_and_counts_unattributed_rows_only_when_asked() {
    let fake = Arc::new(Fake::new(true));
    let f = fixture(fake.clone());
    let cookie = session(&f);
    let r = send(
        &f,
        req(
            "GET",
            "/api/v1/workers/3/purge/preview",
            Some(&cookie),
            None,
        ),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(
        r.body,
        json!({
            "id": 3, "name": "nas", "revokes": true,
            "stored": { "torrents": 5, "with_claims": 1 },
            "upgraded": 1, "unattributed": null,
            "total": 5, "total_with_unattributed": null
        })
    );
    let r = send(
        &f,
        req(
            "GET",
            "/api/v1/workers/3/purge/preview?unattributed=true",
            Some(&cookie),
            None,
        ),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(
        r.body["unattributed"],
        json!({ "torrents": 3, "with_claims": 0 })
    );
    // The totals are the server's: the dialog shows one, never a sum of its own.
    assert_eq!(r.body["total"], 5);
    assert_eq!(r.body["total_with_unattributed"], 8);
    for (query, code) in [
        ("unattributed=maybe", "bad_parameter"),
        ("unattributed=true&unattributed=false", "repeated_parameter"),
    ] {
        let path = format!("/api/v1/workers/3/purge/preview?{query}");
        let r = send(&f, req("GET", &path, Some(&cookie), None)).await;
        assert_eq!(r.status, 400, "{query}: {}", r.text);
        assert_eq!(r.body["error"]["code"], code, "{query}");
    }
    assert_eq!(fake.calls(), vec!["preview 3 false", "preview 3 true"]);
}

#[tokio::test]
async fn a_purge_takes_the_password_then_runs_as_a_job() {
    let fake = Arc::new(Fake::new(true));
    let f = fixture(fake.clone());
    let cookie = session(&f);
    let purge = |body: Value| req("POST", "/api/v1/workers/3/purge", Some(&cookie), Some(body));
    let r = send(&f, purge(json!({}))).await;
    assert_eq!(r.status, 428, "{}", r.text);
    let r = send(&f, purge(json!({ "password": WRONG }))).await;
    assert_eq!(r.status, 401, "{}", r.text);
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    let r = send(&f, req("GET", "/api/v1/jobs", Some(&cookie), None)).await;
    assert_eq!(r.body["jobs"], json!([]), "no job for a refused purge");

    let r = send(
        &f,
        purge(json!({ "password": PASSWORD, "unattributed": true })),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.text);
    assert_eq!(r.body["kind"], "worker_purge");
    assert_eq!(r.body["worker_purge"]["worker"], 3);
    assert_eq!(r.body["worker_purge"]["name"], "nas");
    let id = r.body["id"].as_u64().unwrap();
    let done = job_until(&f, &cookie, id, |j| j["state"] != "running").await;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(
        done["worker_purge"],
        json!({
            "insights_rows_deleted": 4, "name": "nas", "stage": "purged",
            "torrents_deleted": 6, "unattributed_deleted": 3,
            "torrents_deleted_total": 9, "worker": 3
        })
    );
    assert_eq!(done["done"], 9, "the finish's late torrent counted too");
    assert_eq!(
        fake.calls(),
        vec![
            "begin 3",
            "step 3",
            "step 3",
            "step 3",
            "unattributed 0",
            "unattributed 10",
            "finish 3 8"
        ]
    );
}

#[tokio::test]
async fn a_purge_can_be_cancelled_between_steps_and_runs_one_at_a_time() {
    let fake = Arc::new(Fake::new(false));
    let f = fixture(fake.clone());
    let cookie = session(&f);
    let body = json!({ "password": PASSWORD });
    let r = send(
        &f,
        req(
            "POST",
            "/api/v1/workers/3/purge",
            Some(&cookie),
            Some(body.clone()),
        ),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.text);
    let id = r.body["id"].as_u64().unwrap();
    // A second purge while it runs.
    let r = send(
        &f,
        req(
            "POST",
            "/api/v1/workers/3/purge",
            Some(&cookie),
            Some(body.clone()),
        ),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "purge_running");
    // One step, then cancel while the next waits.
    fake.gate.add_permits(1);
    job_until(&f, &cookie, id, |j| {
        j["worker_purge"]["torrents_deleted"] == 2
    })
    .await;
    let r = send(
        &f,
        req(
            "POST",
            &format!("/api/v1/jobs/{id}/cancel"),
            Some(&cookie),
            None,
        ),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text);
    fake.gate.add_permits(1);
    let j = job_until(&f, &cookie, id, |j| j["finished_at"] != Value::Null).await;
    assert_eq!(j["state"], "cancelled", "{j}");
    let calls = fake.calls();
    assert!(
        !calls.iter().any(|c| c.starts_with("finish")),
        "a cancelled purge doesn't finish: {calls:?}"
    );
    // Purging again finishes it.
    fake.gate.add_permits(Semaphore::MAX_PERMITS - 2);
    let r = send(
        &f,
        req("POST", "/api/v1/workers/3/purge", Some(&cookie), Some(body)),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.text);
    let id = r.body["id"].as_u64().unwrap();
    let j = job_until(&f, &cookie, id, |j| j["finished_at"] != Value::Null).await;
    assert_eq!(j["state"], "done", "{j}");
    assert_eq!(j["worker_purge"]["unattributed_deleted"], 0, "not asked");
    assert_eq!(
        j["worker_purge"]["torrents_deleted_total"], j["worker_purge"]["torrents_deleted"],
        "without unattributed the total is the worker's own"
    );
}

#[tokio::test]
async fn a_purge_that_cannot_begin_leaves_no_job() {
    let fake = Arc::new(Fake::new(true));
    let f = fixture(fake.clone());
    let cookie = session(&f);
    let r = send(
        &f,
        req(
            "POST",
            "/api/v1/workers/9/purge",
            Some(&cookie),
            Some(json!({ "password": PASSWORD })),
        ),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "unknown_worker");
    let r = send(&f, req("GET", "/api/v1/jobs", Some(&cookie), None)).await;
    assert_eq!(r.body["jobs"], json!([]), "{}", r.text);
    assert_eq!(fake.calls(), vec!["begin 9"]);
}

/// A request dropped while its purge begins (the client went away)
/// leaves no job behind to block the next purge.
#[tokio::test]
async fn a_purge_request_dropped_while_it_begins_leaves_no_job() {
    let fake = Arc::new(Fake::new(true));
    fake.hold_begin
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let f = fixture(fake.clone());
    let cookie = session(&f);
    let body = json!({ "password": PASSWORD });
    let app = f.app.clone();
    let request = req(
        "POST",
        "/api/v1/workers/3/purge",
        Some(&cookie),
        Some(body.clone()),
    );
    let pending = tokio::spawn(async move { app.oneshot(request).await });
    let start = Instant::now();
    while !fake.calls().contains(&"begin 3".to_string()) {
        assert!(start.elapsed() < DEADLINE, "the purge never began");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let r = send(&f, req("GET", "/api/v1/jobs", Some(&cookie), None)).await;
    assert_eq!(r.body["jobs"].as_array().unwrap().len(), 1, "{}", r.text);
    pending.abort();
    let _ = pending.await;
    let r = send(&f, req("GET", "/api/v1/jobs", Some(&cookie), None)).await;
    assert_eq!(r.body["jobs"], json!([]), "{}", r.text);
    // The next purge starts.
    fake.hold_begin
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let r = send(
        &f,
        req("POST", "/api/v1/workers/3/purge", Some(&cookie), Some(body)),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.text);
}

#[tokio::test]
async fn a_binary_without_them_answers_workers_off() {
    let f = fixture(Arc::new(Bare));
    let cookie = session(&f);
    for (method, path, body) in routes() {
        let r = send(&f, req(method, path, Some(&cookie), body)).await;
        assert_eq!(r.status, 409, "{method} {path}: {}", r.text);
        assert_eq!(r.body["error"]["code"], "workers_off");
    }
    let r = send(&f, req("GET", "/api/v1/jobs", Some(&cookie), None)).await;
    assert_eq!(r.body["jobs"], json!([]), "{}", r.text);
}

#[tokio::test]
async fn no_password_reaches_a_response_or_the_log() {
    let fake = Arc::new(Fake::new(true));
    let f = fixture(fake.clone());
    let cookie = session(&f);
    let mut texts = Vec::new();
    for body in [
        json!({ "password": PASSWORD }),
        json!({ "password": WRONG }),
    ] {
        for path in ["/api/v1/workers/3/release", "/api/v1/workers/3/purge"] {
            texts.push(
                send(&f, req("POST", path, Some(&cookie), Some(body.clone())))
                    .await
                    .text,
            );
        }
    }
    let r = send(&f, req("GET", "/api/v1/jobs", Some(&cookie), None)).await;
    texts.push(r.text);
    for t in &texts {
        assert!(!t.contains(PASSWORD) && !t.contains(WRONG), "{t}");
    }
    let lines = LINES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(!lines.is_empty(), "requests are logged");
    for l in &lines {
        assert!(!l.contains(PASSWORD) && !l.contains(WRONG), "{l}");
    }
}
