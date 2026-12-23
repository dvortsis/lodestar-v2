//! `/logs` end to end through the router, over a fake [`LogSource`]: the
//! stream over a real socket (headers, `retry:`, cursors and resyncs,
//! backpressure, purges, caps, the session ending, shutdown), history's
//! parameters and read limit, downloads' headers, and deletion's guards.
//! The real source's semantics (the ring, masks, files) are tested in
//! `crates/lodestar/src/logging`.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use lodestar_api::auth::ProxyConfig;
use lodestar_api::logs::{
    Download, HistoryQuery, LineFilter, LogComponent, LogDataKind, LogFiles, LogFilesDeleted,
    LogFilesWhich, LogFormat, LogHistory, LogLevel, LogLine, LogPurge, LogSource, LogStreamConfig,
    LogsError, RingRead, Transport,
};
use lodestar_api::testing::router;
use lodestar_api::{ApiState, Auth};
use lodestar_log::{Component, Level};
use lodestar_store::{Store, StoreConfig};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tower::ServiceExt;

const EPOCH: &str = "0123456789abcdef";

/// A ring of numbered lines.
#[derive(Debug)]
struct Fake {
    transport: Transport,
    lines: Mutex<Vec<(u64, Level, String)>>,
    cap: usize,
    head: Mutex<u64>,
    wake: watch::Sender<u64>,
    purges: Mutex<Vec<LogPurge>>,
    history_delay: Duration,
    reads: AtomicUsize,
    /// Chunks the endless download has produced, across its readers.
    endless_chunks: Arc<AtomicUsize>,
}

impl Fake {
    fn new(config: LogStreamConfig, cap: usize) -> Arc<Fake> {
        Arc::new(Fake {
            transport: Transport::new(config),
            lines: Mutex::default(),
            cap,
            head: Mutex::new(0),
            wake: watch::channel(0).0,
            purges: Mutex::default(),
            history_delay: Duration::from_millis(400),
            reads: AtomicUsize::new(0),
            endless_chunks: Arc::default(),
        })
    }

    fn push(&self, level: Level, msg: &str) -> u64 {
        let mut head = self.head.lock().unwrap();
        *head += 1;
        let mut lines = self.lines.lock().unwrap();
        lines.push((*head, level, msg.to_string()));
        if lines.len() > self.cap {
            lines.remove(0);
        }
        self.wake.send_replace(*head);
        *head
    }

    fn purge(&self, through: u64) {
        self.purges.lock().unwrap().push(LogPurge {
            kinds: vec![LogDataKind::Name],
            through: format!("{EPOCH}-{through}"),
        });
        self.wake.send_replace(through);
    }
}

fn line(seq: u64, level: Level, msg: &str) -> LogLine {
    LogLine {
        component: LogComponent::Fetch,
        event: Some("fake.line".into()),
        fields: vec![],
        id: Some(format!("{EPOCH}-{seq}")),
        level: match level {
            Level::Error => LogLevel::Error,
            Level::Warn => LogLevel::Warn,
            Level::Info => LogLevel::Info,
            Level::Debug => LogLevel::Debug,
            Level::Trace => LogLevel::Trace,
        },
        msg: msg.to_string(),
        opt_in: None,
        repeated: None,
        target: None,
        truncated: false,
        ts: "2026-10-23T10:15:00.000Z".into(),
    }
}

impl LogSource for Fake {
    fn transport(&self) -> &Transport {
        &self.transport
    }
    fn epoch(&self) -> &str {
        EPOCH
    }
    fn bounds(&self) -> (u64, u64) {
        let head = *self.head.lock().unwrap();
        let oldest = self.lines.lock().unwrap().first().map_or(head + 1, |l| l.0);
        (head, oldest)
    }
    fn listen(&self) -> (Box<dyn Send + Sync>, watch::Receiver<u64>) {
        (Box::new(()), self.wake.subscribe())
    }
    fn after(&self, cursor: u64, filter: &LineFilter, max: usize) -> RingRead {
        let lines = self.lines.lock().unwrap();
        let head = *self.head.lock().unwrap();
        let oldest = lines.first().map_or(head + 1, |l| l.0);
        let mut out = RingRead {
            evicted: (oldest - 1).saturating_sub(cursor),
            head,
            ..RingRead::default()
        };
        for (seq, level, msg) in lines.iter().filter(|l| l.0 > cursor) {
            let ok = filter.level_ok(*level)
                && filter.component_ok(Component::Fetch)
                && filter
                    .text
                    .as_ref()
                    .is_none_or(|t| msg.to_lowercase().contains(t));
            if ok {
                out.matching += 1;
                if out.lines.len() < max {
                    out.lines.push((*seq, line(*seq, *level, msg)));
                }
            }
        }
        out
    }
    fn generation(&self) -> u64 {
        self.purges.lock().unwrap().len() as u64
    }
    fn purges_since(&self, generation: u64) -> (u64, Vec<LogPurge>) {
        let p = self.purges.lock().unwrap();
        (
            p.len() as u64,
            p.iter().skip(generation as usize).cloned().collect(),
        )
    }
    fn purges_covering(&self, seq: u64) -> Vec<LogPurge> {
        self.purges
            .lock()
            .unwrap()
            .iter()
            .filter(|p| {
                p.through
                    .rsplit('-')
                    .next()
                    .and_then(|n| n.parse::<u64>().ok())
                    .is_some_and(|n| n >= seq)
            })
            .cloned()
            .collect()
    }
    fn history(&self, _: &HistoryQuery) -> Result<LogHistory, LogsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        // Simulates a slow history read.
        std::thread::sleep(self.history_delay);
        Ok(LogHistory {
            lines: vec![],
            more: false,
            next_cursor: None,
            unreadable: 0,
        })
    }
    fn files(&self) -> LogFiles {
        LogFiles {
            files: vec![],
            folder: None,
            index_readable: true,
            reason: Some("not_opened".into()),
            state: lodestar_api::logs::LogFileState::Unavailable,
        }
    }
    fn download(
        &self,
        name: &str,
        format: LogFormat,
        redact: Option<bool>,
    ) -> Result<Download, LogsError> {
        // A download that never ends, for a client that stops reading.
        if name == "lodestar-20261023T101500.123Z.jsonl" {
            let produced = self.endless_chunks.clone();
            return Ok(Download {
                file_name: "endless.jsonl".into(),
                content_type: "application/x-ndjson",
                chunks: Box::new(std::iter::repeat_with(move || {
                    produced.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![b'x'; 64 << 10])
                })),
            });
        }
        if name != "lodestar.jsonl" {
            return Err(LogsError::NotFound);
        }
        let redact = redact.unwrap_or(true);
        Ok(Download {
            file_name: format!(
                "lodestar{}.{}",
                if redact { "-redacted" } else { "" },
                if format == LogFormat::Text {
                    "txt"
                } else {
                    "jsonl"
                }
            ),
            content_type: if format == LogFormat::Text {
                "text/plain; charset=utf-8"
            } else {
                "application/x-ndjson"
            },
            chunks: Box::new((0..3).map(|_| Ok(b"{\"a\":1}\n".to_vec()))),
        })
    }
    fn archive(&self, _: LogFormat, _: Option<bool>) -> Result<Download, LogsError> {
        Err(LogsError::Unavailable)
    }
    fn delete(&self, _: LogFilesWhich) -> Result<LogFilesDeleted, LogsError> {
        Ok(LogFilesDeleted {
            bytes: 10,
            deleted: 1,
            skipped: vec![],
        })
    }
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    _dir: tempfile::TempDir,
}

fn fixture(source: Option<Arc<Fake>>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    drop(Store::open(&db, StoreConfig::default()).unwrap());
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let mut app = Router::new().nest(
        "/api/v1",
        router(ApiState {
            auth: auth.clone(),
            index: None,
            reader: Arc::new(Mutex::new(reader)),
            filters: None,
            settings: None,
            ops: None,
            user_data: None,
            adult: Default::default(),
            insights: None,
            hot: None,
            events: None,
        }),
    );
    if let Some(s) = source {
        app = app.layer(Extension(s as Arc<dyn LogSource>));
    }
    Fixture {
        app,
        auth,
        _dir: dir,
    }
}

fn config() -> LogStreamConfig {
    LogStreamConfig {
        heartbeat: Duration::from_millis(100),
        max_streams: 3,
        ..LogStreamConfig::default()
    }
}

const PASSWORD: &str = "correct horse battery";

fn session(auth: &Auth) -> String {
    let set = match auth.setup_token() {
        Some(token) => auth.setup([127, 0, 0, 1].into(), &token, PASSWORD).unwrap(),
        None => auth.login([127, 0, 0, 1].into(), PASSWORD).unwrap(),
    };
    set.split(';').next().unwrap().to_string()
}

async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    addr
}

struct Conn {
    stream: TcpStream,
    text: String,
}

impl Conn {
    async fn open(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> Conn {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let mut req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        Conn {
            stream,
            text: String::new(),
        }
    }

    async fn until(&mut self, needle: &str, limit: Duration) {
        let start = Instant::now();
        let mut buf = [0u8; 8192];
        while !self.text.contains(needle) {
            let left = limit.saturating_sub(start.elapsed());
            let n = tokio::time::timeout(left, self.stream.read(&mut buf))
                .await
                .unwrap_or_else(|_| panic!("no {needle:?} within {limit:?}; got {:?}", self.text))
                .unwrap();
            assert!(n > 0, "closed before {needle:?}; got {:?}", self.text);
            self.text.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    }

    /// Reads until the server ends the stream.
    async fn until_closed(&mut self, limit: Duration) {
        let mut buf = [0u8; 8192];
        let deadline = Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let n = tokio::time::timeout(left, self.stream.read(&mut buf))
                .await
                .expect("the stream didn't end")
                .unwrap_or(0);
            if n == 0 {
                return;
            }
            self.text.push_str(&String::from_utf8_lossy(&buf[..n]));
            if self.text.ends_with("0\r\n\r\n") {
                return;
            }
        }
    }

    /// Reads whatever comes within `d`.
    async fn drain(&mut self, d: Duration) {
        let mut buf = [0u8; 65536];
        let deadline = Instant::now() + d;
        while let Ok(Ok(n)) = tokio::time::timeout(
            deadline.saturating_duration_since(Instant::now()),
            self.stream.read(&mut buf),
        )
        .await
        {
            if n == 0 {
                return;
            }
            self.text.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    }

    fn ids(&self) -> Vec<String> {
        self.text
            .lines()
            .filter_map(|l| l.strip_prefix("id: "))
            .map(str::to_string)
            .collect()
    }

    fn data(&self, event: &str) -> Vec<Value> {
        let mut out = Vec::new();
        let mut lines = self.text.lines();
        while let Some(l) = lines.next() {
            if l == format!("event: {event}") {
                let d = lines.next().unwrap().strip_prefix("data: ").unwrap();
                out.push(serde_json::from_str(d).unwrap());
            }
        }
        out
    }
}

async fn call(app: &Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
        .await
        .unwrap();
    (status, headers, bytes.to_vec())
}

fn get(uri: &str, cookie: &str) -> Request<Body> {
    Request::get(uri)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

fn code(body: &[u8]) -> (String, String) {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    (
        v["error"]["code"].as_str().unwrap_or("").to_string(),
        v["error"]["field"].as_str().unwrap_or("").to_string(),
    )
}

const SOON: Duration = Duration::from_secs(15);

#[tokio::test]
async fn without_a_source_only_the_catalogue_answers() {
    let f = fixture(None);
    let c = session(&f.auth);
    for uri in [
        "/api/v1/logs",
        "/api/v1/logs/stream",
        "/api/v1/logs/files",
        "/api/v1/logs/files/lodestar.jsonl",
        "/api/v1/logs/archive.zip",
    ] {
        let (status, _, body) = call(&f.app, get(uri, &c)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert_eq!(code(&body).0, "logs_unavailable");
    }
    let del = Request::delete("/api/v1/logs/files")
        .header(header::COOKIE, &c)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"which":"all"}"#))
        .unwrap();
    assert_eq!(call(&f.app, del).await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        call(&f.app, get("/api/v1/logs/catalog", &c)).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn the_stream_resumes_filters_and_purges() {
    let fake = Fake::new(config(), 1000);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    for i in 0..5 {
        fake.push(Level::Info, &format!("old {i}"));
    }
    let mut s = Conn::open(
        addr,
        "/api/v1/logs/stream?level=warn&text=WANTED",
        &[("cookie", &c)],
    )
    .await;
    s.until("retry: 5000", SOON).await;
    assert!(
        s.text.contains("content-type: text/event-stream"),
        "{}",
        s.text
    );
    assert!(s.text.contains("cache-control: no-store"));
    assert!(s.text.contains("x-accel-buffering: no"));
    fake.push(Level::Info, "wanted but info");
    fake.push(Level::Warn, "not this one");
    let seq = fake.push(Level::Warn, "the WANTED line");
    s.until("the WANTED line", SOON).await;
    assert_eq!(
        s.ids(),
        [format!("{EPOCH}-{seq}")],
        "nothing before the head, nothing filtered"
    );
    assert!(!s.text.contains("old 0") && !s.text.contains("not this one"));
    fake.purge(seq);
    s.until("event: purge", SOON).await;
    let p = &s.data("purge")[0];
    assert_eq!(p["kinds"], serde_json::json!(["name"]));
    assert_eq!(p["through"], format!("{EPOCH}-{seq}"));
    s.until(": keep-alive", SOON).await;
    drop(s);

    // Resume: `Last-Event-ID` wins over `after`, with no gap.
    let a = fake.push(Level::Error, "a");
    let b = fake.push(Level::Error, "b");
    let last = format!("{EPOCH}-{seq}");
    let mut s = Conn::open(
        addr,
        &format!("/api/v1/logs/stream?after={EPOCH}-{b}"),
        &[("cookie", &c), ("last-event-id", &last)],
    )
    .await;
    s.until("\"msg\":\"b\"", SOON).await;
    assert_eq!(s.ids(), [format!("{EPOCH}-{a}"), format!("{EPOCH}-{b}")]);
    drop(s);
    let mut s = Conn::open(
        addr,
        &format!("/api/v1/logs/stream?after={EPOCH}-{a}"),
        &[("cookie", &c)],
    )
    .await;
    s.until("\"msg\":\"b\"", SOON).await;
    assert_eq!(s.ids(), [format!("{EPOCH}-{b}")]);
    drop(s);
    // Restarted, expired (none: nothing evicted yet, so use the future),
    // malformed: each a resync, then live.
    for (cursor, reason) in [
        ("ffffffffffffffff-3".to_string(), "restarted"),
        (format!("{EPOCH}-999999"), "malformed"),
        ("junk".to_string(), "malformed"),
    ] {
        let mut s = Conn::open(
            addr,
            "/api/v1/logs/stream",
            &[("cookie", &c), ("last-event-id", &cursor)],
        )
        .await;
        s.until("event: resync", SOON).await;
        assert_eq!(s.data("resync")[0]["reason"], reason, "{cursor}");
        let n = fake.push(Level::Error, "live");
        s.until(&format!("id: {EPOCH}-{n}"), SOON).await;
    }
}

#[tokio::test]
async fn an_expired_cursor_and_a_lagging_client_resync() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    for i in 0..400 {
        fake.push(Level::Info, &format!("line {i}"));
    }
    let mut s = Conn::open(
        addr,
        &format!("/api/v1/logs/stream?after={EPOCH}-5"),
        &[("cookie", &c)],
    )
    .await;
    s.until("event: resync", SOON).await;
    assert_eq!(s.data("resync")[0]["reason"], "expired");
    drop(s);
    // More than 256 matching waiting at once: one `lagged`, then live.
    let fake = Fake::new(config(), 5000);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    for i in 0..400 {
        fake.push(Level::Info, &format!("line {i}"));
    }
    let mut s = Conn::open(
        addr,
        &format!("/api/v1/logs/stream?after={EPOCH}-100"),
        &[("cookie", &c)],
    )
    .await;
    s.until("event: resync", SOON).await;
    let r = &s.data("resync")[0];
    assert_eq!(r["reason"], "lagged");
    assert_eq!(r["skipped"], 300);
    assert_eq!(r["evicted"], 0);
    let n = fake.push(Level::Info, "after");
    s.until(&format!("id: {EPOCH}-{n}"), SOON).await;
    assert_eq!(s.ids().len(), 1, "it carried on from the newest");
}

#[tokio::test]
async fn a_client_that_never_reads_slows_nothing_and_gets_one_resync() {
    let fake = Fake::new(config(), 5000);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    let mut s = Conn::open(addr, "/api/v1/logs/stream", &[("cookie", &c)]).await;
    s.until("retry: 5000", SOON).await;
    let pad = "x".repeat(400);
    let start = Instant::now();
    for i in 0..40_000 {
        fake.push(Level::Info, &format!("{i} {pad}"));
    }
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "the writer never waits"
    );
    // Read until the stream has accounted for (nearly) every line, as
    // delivered or reported lost, instead of assuming a fixed window is enough.
    let account = |s: &Conn| {
        let lost: u64 = s
            .data("resync")
            .iter()
            .map(|r| r["skipped"].as_u64().unwrap() + r["evicted"].as_u64().unwrap())
            .sum();
        (s.ids().len() as u64, lost)
    };
    let deadline = Instant::now() + SOON;
    loop {
        s.drain(Duration::from_millis(300)).await;
        let (got, lost) = account(&s);
        if got + lost >= 39_000 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "after {SOON:?} saw {got} delivered + {lost} lost"
        );
    }
    let resyncs = s.data("resync");
    assert!(!resyncs.is_empty(), "it fell behind");
    assert!(resyncs.iter().all(|r| r["reason"] == "lagged"));
    let (got, lost) = account(&s);
    assert!(got < 40_000, "{got}");
    assert!(got + lost >= 39_000, "{got} + {lost}");
}

#[tokio::test]
async fn the_caps_are_per_session_and_in_all() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    let mut held = Vec::new();
    for _ in 0..2 {
        let mut s = Conn::open(addr, "/api/v1/logs/stream", &[("cookie", &c)]).await;
        s.until("retry:", SOON).await;
        held.push(s);
    }
    let (status, headers, body) = call(&f.app, get("/api/v1/logs/stream", &c)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(headers[header::RETRY_AFTER], "5");
    assert_eq!(code(&body).0, "too_many_streams");
    // Another session gets the third and last slot.
    let other = {
        let set = f.auth.login([127, 0, 0, 1].into(), PASSWORD).unwrap();
        set.split(';').next().unwrap().to_string()
    };
    let mut s = Conn::open(addr, "/api/v1/logs/stream", &[("cookie", &other)]).await;
    s.until("retry:", SOON).await;
    held.push(s);
    let another = {
        let set = f.auth.login([127, 0, 0, 1].into(), PASSWORD).unwrap();
        set.split(';').next().unwrap().to_string()
    };
    assert_eq!(
        call(&f.app, get("/api/v1/logs/stream", &another)).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(fake.transport().streams(), 3);
    drop(held);
    let start = Instant::now();
    while fake.transport().streams() > 0 {
        assert!(start.elapsed() < SOON, "slots are released");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// X-stream-client-key: the log stream's cap counts by the API's one
/// client key, as `/events` does: a trusted proxy's user is one client
/// from every address it forwards, and another user is another client.
#[tokio::test]
async fn a_proxy_user_on_two_devices_shares_the_cap() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let _ = session(&f.auth);
    f.auth
        .set_proxy(ProxyConfig {
            enabled: true,
            trusted: vec!["127.0.0.1".into()],
            ..ProxyConfig::default()
        })
        .unwrap();
    let addr = serve(f.app.clone()).await;
    let mut held = Vec::new();
    for from in ["198.51.100.1", "198.51.100.2"] {
        let mut s = Conn::open(
            addr,
            "/api/v1/logs/stream",
            &[("remote-user", "admin"), ("x-forwarded-for", from)],
        )
        .await;
        s.until("retry:", SOON).await;
        held.push(s);
    }
    // The same user's third device is past the cap, though the server
    // has room. (Over a socket: the proxy is trusted by its address.)
    let mut third = Conn::open(
        addr,
        "/api/v1/logs/stream",
        &[
            ("remote-user", "admin"),
            ("x-forwarded-for", "198.51.100.3"),
        ],
    )
    .await;
    third.until("too_many_streams", SOON).await;
    assert!(third.text.starts_with("HTTP/1.1 429 "), "{}", third.text);
    assert!(
        third
            .text
            .to_ascii_lowercase()
            .contains("retry-after: 5\r\n"),
        "{}",
        third.text
    );
    assert_eq!(fake.transport().streams(), 2);
    // Another user, from one of the first's addresses, has a cap of
    // their own.
    let mut s = Conn::open(
        addr,
        "/api/v1/logs/stream",
        &[("remote-user", "ops"), ("x-forwarded-for", "198.51.100.1")],
    )
    .await;
    s.until("retry:", SOON).await;
    held.push(s);
    assert_eq!(fake.transport().streams(), 3);
    drop(held);
    let start = Instant::now();
    while fake.transport().streams() > 0 {
        assert!(start.elapsed() < SOON, "slots are released");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// X-stream-client-key: without a session or a proxy user the log
/// stream answers as every other session route does, and holds no slot.
#[tokio::test]
async fn without_an_identity_the_stream_is_refused_as_every_route_is() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let _ = session(&f.auth);
    for cookie in ["", "lodestar=made-up"] {
        let (stream, _, body) = call(&f.app, get("/api/v1/logs/stream", cookie)).await;
        let (history, _, other) = call(&f.app, get("/api/v1/logs", cookie)).await;
        assert_eq!(stream, StatusCode::UNAUTHORIZED, "{cookie:?}");
        assert_eq!((stream, &body), (history, &other), "{cookie:?}");
        assert_eq!(code(&body).0, "login_required");
    }
    assert_eq!(fake.transport().streams(), 0);
}

#[tokio::test]
async fn a_stream_ends_with_its_session_and_on_close() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    let mut s = Conn::open(addr, "/api/v1/logs/stream", &[("cookie", &c)]).await;
    s.until(": keep-alive", SOON).await;
    f.auth
        .change_password([127, 0, 0, 1].into(), PASSWORD, "another long password")
        .unwrap();
    s.until_closed(SOON).await;

    // A trusted-proxy session stays up: the header, from the same peer.
    let set = f
        .auth
        .login([127, 0, 0, 1].into(), "another long password")
        .unwrap();
    let c2 = set.split(';').next().unwrap().to_string();
    f.auth
        .set_proxy(ProxyConfig {
            enabled: true,
            trusted: vec!["127.0.0.1".into()],
            ..ProxyConfig::default()
        })
        .unwrap();
    let mut p = Conn::open(addr, "/api/v1/logs/stream", &[("remote-user", "admin")]).await;
    p.until("retry:", SOON).await;
    // Keep-alives are timer-driven: read until three have arrived.
    let deadline = Instant::now() + SOON;
    while p.text.matches(": keep-alive").count() < 3 {
        assert!(
            Instant::now() < deadline,
            "after {SOON:?} saw {} keep-alives: {}",
            p.text.matches(": keep-alive").count(),
            p.text
        );
        p.drain(Duration::from_millis(100)).await;
    }
    let n = fake.push(Level::Info, "still here");
    p.until(&format!("id: {EPOCH}-{n}"), SOON).await;
    assert!(p.text.matches(": keep-alive").count() >= 3, "{}", p.text);

    // Shutdown: every stream ends, new ones are refused.
    let mut s = Conn::open(addr, "/api/v1/logs/stream", &[("cookie", &c2)]).await;
    s.until("retry:", SOON).await;
    fake.close();
    s.until_closed(SOON).await;
    p.until_closed(SOON).await;
    assert_eq!(
        call(&f.app, get("/api/v1/logs/stream", &c2)).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

/// X-api-repeated-params: each logs route that reads its query names a
/// repeated parameter as every route does, on GET and on HEAD (the same
/// status and length); once is read as before, and an unknown repeated one
/// is ignored.
#[tokio::test]
async fn every_logs_route_names_a_repeated_parameter() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let head = |uri: &str| {
        Request::head(uri)
            .header(header::COOKIE, &c)
            .body(Body::empty())
            .unwrap()
    };
    for path in [
        "/api/v1/logs",
        "/api/v1/logs/stream",
        "/api/v1/logs/files/lodestar.log",
        "/api/v1/logs/archive.zip",
    ] {
        let twice = format!("{path}?level=warn&level=warn");
        let (status, headers, body) = call(&f.app, get(&twice, &c)).await;
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{twice}: {body}");
        assert_eq!(
            body["error"]["code"], "repeated_parameter",
            "{twice}: {body}"
        );
        assert_eq!(body["error"]["field"], "level", "{twice}: {body}");
        assert_eq!(
            body["error"]["message"],
            "level was sent more than once: send it once."
        );
        assert!(headers.get(header::CONTENT_LENGTH).is_some(), "{twice}");
        let (h, h_headers, _) = call(&f.app, head(&twice)).await;
        assert_eq!(h, StatusCode::BAD_REQUEST, "HEAD {twice}");
        assert_eq!(
            h_headers.get(header::CONTENT_LENGTH),
            headers.get(header::CONTENT_LENGTH),
            "HEAD {twice}"
        );
        // Once, or beside an unknown repeated one, it's read as before. Only
        // the status is read: `/logs/stream` answers with an open stream.
        for q in ["level=warn", "level=warn&zz=1&zz=2"] {
            let uri = format!("{path}?{q}");
            let status = f.app.clone().oneshot(get(&uri, &c)).await.unwrap().status();
            assert_ne!(status, StatusCode::BAD_REQUEST, "{uri}");
        }
    }
}

#[tokio::test]
async fn parameters_are_checked_once_each() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let long = "x".repeat(201);
    let cursor = "A".repeat(513);
    for (q, want, field) in [
        ("level=loud", "bad_parameter", "level"),
        ("level=warn&level=info", "repeated_parameter", "level"),
        ("components=dht,nope", "unknown_component", "components"),
        (&*format!("text={long}"), "bad_parameter", "text"),
        ("limit=0", "bad_parameter", "limit"),
        ("limit=1001", "bad_parameter", "limit"),
        ("since=yesterday", "bad_parameter", "since"),
        ("until=2026-10-23T10:15:00", "bad_parameter", "until"),
        (&*format!("cursor={cursor}"), "bad_cursor", "cursor"),
    ] {
        let (status, _, body) = call(&f.app, get(&format!("/api/v1/logs?{q}"), &c)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{q}");
        assert_eq!(code(&body), (want.to_string(), field.to_string()), "{q}");
    }
    let (status, _, body) = call(&f.app, get("/api/v1/logs/stream?components=nope", &c)).await;
    assert_eq!(
        (status, code(&body).0),
        (StatusCode::BAD_REQUEST, "unknown_component".into())
    );
    assert_eq!(fake.reads.load(Ordering::SeqCst), 0, "nothing read");
    let (status, headers, _) = call(
        &f.app,
        get("/api/v1/logs?limit=1000&since=2026-10-23T10:15:00Z", &c),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn at_most_two_file_reads_at_once() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let reqs = (0..3).map(|_| {
        let app = f.app.clone();
        let req = get("/api/v1/logs", &c);
        async move { call(&app, req).await }
    });
    let results = futures_join(reqs.collect()).await;
    let busy: Vec<_> = results
        .iter()
        .filter(|(s, _, _)| *s == StatusCode::TOO_MANY_REQUESTS)
        .collect();
    assert_eq!(
        busy.len(),
        1,
        "{:?}",
        results.iter().map(|r| r.0).collect::<Vec<_>>()
    );
    assert_eq!(busy[0].1[header::RETRY_AFTER], "2");
    assert_eq!(code(&busy[0].2).0, "logs_busy");
}

#[tokio::test]
async fn a_download_holds_a_read_and_close_ends_it_unread() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    const ENDLESS: &str = "/api/v1/logs/files/lodestar-20261023T101500.123Z.jsonl";
    // Two downloads whose clients never read take both reads.
    let mut a = Conn::open(addr, ENDLESS, &[("cookie", &c)]).await;
    let mut b = Conn::open(addr, ENDLESS, &[("cookie", &c)]).await;
    a.until("200 OK", SOON).await;
    b.until("200 OK", SOON).await;
    let (status, h, body) = call(&f.app, get("/api/v1/logs", &c)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(h[header::RETRY_AFTER], "2");
    assert_eq!(code(&body).0, "logs_busy");
    let (status, ..) = call(&f.app, get("/api/v1/logs/files/lodestar.jsonl", &c)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "a download too");
    // Their producers are stuck on full buffers; closing ends both and
    // lets their reads go, with neither client reading.
    // Wait until the producers have stalled: the chunk count has not moved
    // across two reads 100 ms apart. (The reads are held from the start.)
    let start = Instant::now();
    let mut last = usize::MAX;
    loop {
        let now = fake.endless_chunks.load(Ordering::SeqCst);
        if now > 0 && now == last {
            break;
        }
        assert!(
            start.elapsed() < SOON,
            "the downloads never stalled; {now} chunks, {} reads held",
            fake.transport().reads_held()
        );
        last = now;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(fake.transport().reads_held(), 2);
    fake.transport().close();
    let start = Instant::now();
    while fake.transport().reads_held() > 0 {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "close() let a stalled download's read go"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    a.until_closed(SOON).await;
    b.until_closed(SOON).await;
}

async fn futures_join<F: std::future::Future + Send + 'static>(fs: Vec<F>) -> Vec<F::Output>
where
    F::Output: Send + 'static,
{
    let handles: Vec<_> = fs.into_iter().map(tokio::spawn).collect();
    let mut out = Vec::new();
    for h in handles {
        out.push(h.await.unwrap());
    }
    out
}

#[tokio::test]
async fn a_steady_flow_of_lines_never_puts_off_the_session_check() {
    let fake = Fake::new(config(), 5000);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    let mut s = Conn::open(addr, "/api/v1/logs/stream", &[("cookie", &c)]).await;
    s.until("retry:", SOON).await;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pusher = {
        let (fake, stop) = (fake.clone(), stop.clone());
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                fake.push(Level::Info, "busy");
                // Paces the writer so the stream sees a steady flow.
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
    };
    s.until("busy", SOON).await;
    // "Sign out other sessions" rotates the key: this one's cookie dies.
    f.auth.rotate_sessions().unwrap();
    s.until_closed(SOON).await;
    stop.store(true, Ordering::Relaxed);
    pusher.await.unwrap();
}

#[tokio::test]
async fn a_last_event_id_that_isnt_text_is_malformed_and_wins() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    let a = fake.push(Level::Info, "a");
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut req = format!(
        "GET /api/v1/logs/stream?after={EPOCH}-{a} HTTP/1.1\r\nHost: {addr}\r\ncookie: {c}\r\nlast-event-id: "
    )
    .into_bytes();
    req.extend_from_slice(b"\xff\xfe\r\n\r\n");
    stream.write_all(&req).await.unwrap();
    let mut s = Conn {
        stream,
        text: String::new(),
    };
    s.until("event: resync", SOON).await;
    assert_eq!(s.data("resync")[0]["reason"], "malformed");
}

#[tokio::test]
async fn a_client_that_stopped_reading_doesnt_pin_its_slot() {
    let fake = Fake::new(config(), 5000);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    let mut s = Conn::open(addr, "/api/v1/logs/stream", &[("cookie", &c)]).await;
    s.until("retry:", SOON).await;
    // Lines keep coming, enough to fill the queue and the socket's
    // buffers; the client never reads.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pusher = {
        let (fake, stop) = (fake.clone(), stop.clone());
        tokio::spawn(async move {
            let pad = "x".repeat(4000);
            let mut i = 0u64;
            while !stop.load(Ordering::Relaxed) {
                for _ in 0..50 {
                    fake.push(Level::Info, &format!("{i} {pad}"));
                    i += 1;
                }
                // Paces the writer in bursts of 50 lines.
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
    };
    let start = Instant::now();
    while fake.transport().streams() > 0 {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "a stalled stream let its slot go within a few heartbeats"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop.store(true, Ordering::Relaxed);
    pusher.await.unwrap();
    drop(s);
}

#[tokio::test]
async fn a_resumed_stream_gets_the_purges_it_missed() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake.clone()));
    let c = session(&f.auth);
    let addr = serve(f.app.clone()).await;
    let a = fake.push(Level::Info, "a");
    let b = fake.push(Level::Info, "b");
    // A purge while it was away, reaching lines it already had.
    fake.purge(b);
    let mut s = Conn::open(
        addr,
        "/api/v1/logs/stream",
        &[("cookie", &c), ("last-event-id", &format!("{EPOCH}-{a}"))],
    )
    .await;
    s.until("\"msg\":\"b\"", SOON).await;
    let purge_at = s.text.find("event: purge").expect("the missed purge");
    assert!(
        purge_at < s.text.find("\"msg\":\"b\"").unwrap(),
        "before any line"
    );
    drop(s);
    // From the newest: nothing to replay.
    let mut s = Conn::open(
        addr,
        &format!("/api/v1/logs/stream?after={EPOCH}-{b}"),
        &[("cookie", &c)],
    )
    .await;
    s.until("retry:", SOON).await;
    // `through` is b, which it has: the purge reaches it, so it comes.
    s.until("event: purge", SOON).await;
}

#[tokio::test]
async fn downloads_carry_their_headers_and_never_echo_a_name() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake));
    let c = session(&f.auth);
    let (status, h, body) = call(
        &f.app,
        get("/api/v1/logs/files/lodestar.jsonl?format=text", &c),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h[header::CONTENT_TYPE], "text/plain; charset=utf-8");
    assert_eq!(
        h[header::CONTENT_DISPOSITION],
        "attachment; filename=\"lodestar-redacted.txt\""
    );
    assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
    assert_eq!(body, b"{\"a\":1}\n".repeat(3));
    let (_, h, _) = call(
        &f.app,
        get("/api/v1/logs/files/lodestar.jsonl?redact=false", &c),
    )
    .await;
    assert_eq!(h[header::CONTENT_TYPE], "application/x-ndjson");
    assert_eq!(
        h[header::CONTENT_DISPOSITION],
        "attachment; filename=\"lodestar.jsonl\""
    );
    for name in [
        "..%2f..%2fetc%2fpasswd",
        "%00",
        "evil%22name",
        "x%E2%80%AEy",
    ] {
        let (status, _, body) = call(&f.app, get(&format!("/api/v1/logs/files/{name}"), &c)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{name}");
        assert_eq!(code(&body), ("log_file_not_found".into(), "name".into()));
        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains("passwd") && !text.contains("evil"), "{text}");
    }
    let (status, _, body) = call(
        &f.app,
        get("/api/v1/logs/files/lodestar.jsonl?format=zip", &c),
    )
    .await;
    assert_eq!(
        (status, code(&body).1),
        (StatusCode::BAD_REQUEST, "format".into())
    );
}

#[tokio::test]
async fn deleting_needs_a_same_origin_json_request() {
    let fake = Fake::new(config(), 100);
    let f = fixture(Some(fake));
    let c = session(&f.auth);
    let del = |origin: Option<&str>, ct: &str, body: &str| {
        let mut b = Request::delete("/api/v1/logs/files")
            .header(header::COOKIE, &c)
            .header(header::HOST, "lodestar.local")
            .header(header::CONTENT_TYPE, ct);
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(body.to_string())).unwrap()
    };
    let (status, _, body) = call(
        &f.app,
        del(
            Some("https://evil.example"),
            "application/json",
            r#"{"which":"all"}"#,
        ),
    )
    .await;
    assert_eq!(
        (status, code(&body).0),
        (StatusCode::FORBIDDEN, "cross_origin".into())
    );
    let (status, ..) = call(&f.app, del(None, "text/plain", r#"{"which":"all"}"#)).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let (status, ..) = call(&f.app, del(None, "application/json", r#"{"which":"some"}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _, body) = call(
        &f.app,
        del(
            Some("http://lodestar.local"),
            "application/json",
            r#"{"which":"details"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"bytes": 10, "deleted": 1, "skipped": []})
    );
    // No session: 401, whatever the body.
    let anon = Request::delete("/api/v1/logs/files")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"which":"all"}"#))
        .unwrap();
    assert_eq!(call(&f.app, anon).await.0, StatusCode::UNAUTHORIZED);
}
