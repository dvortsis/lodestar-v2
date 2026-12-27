//! `/stats`, `/crawler`, `/sources` and `/network/check` through the
//! router, over fakes of the settings registry and the running process:
//! the session guard, the same-origin check, the error envelope, and
//! each response's status and bytes against `golden/ops_<name>.txt`.
//! `LODESTAR_BLESS=1 cargo test -p lodestar-api --test ops` rewrites the
//! files; read the diff before committing it.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use lodestar_api::ops::{
    BoxFuture, ConsentClass, CrawlerRuntime, DhtStatus, ExternalAddress, FetchStatus, NetworkCheck,
    OpsApi, OpsError, PortMapping, ReachReason, RiskLevel, SamplingBlocked, Source, SourceAgents,
    SourceEgress, SourceHealth, SourceKind, SourceNeed, SourcePatch, SourcePriority,
    SourceSchedule, SourceState, StatsResponse,
};
use lodestar_api::ops::{CrawlerInterface, FoundInterface, InterfaceState};
use lodestar_api::ops::{EgressCounts, EgressLive, EgressRoute, EgressSetting, EgressState};
use lodestar_api::settings::{
    Imported, Saved, SectionValues, SettingSource, SettingValue, SettingsApi, SettingsBatch,
    SettingsError, SettingsFailure, SettingsImport, SettingsIndex, SettingsPreview,
};
use lodestar_api::testing::router;
use lodestar_api::{ApiState, Auth};
use lodestar_store::unverified::{PurgeCursor, PurgeStep};
use lodestar_store::{Store, StoreConfig};
use serde_json::{Value, json};
use tower::ServiceExt;

/// The registry's crawler section, as far as these routes read it.
#[derive(Debug)]
struct FakeSettings {
    values: Arc<Mutex<BTreeMap<String, Value>>>,
    intensity_env: Option<String>,
    /// The addresses a listener was asked for at.
    named: Arc<Mutex<Vec<String>>>,
}

impl SettingsApi for FakeSettings {
    fn index(&self) -> SettingsIndex {
        SettingsIndex {
            sections: Vec::new(),
        }
    }

    fn section(&self, section: &str) -> Option<SectionValues> {
        (section == "crawler").then(|| SectionValues {
            fields: self
                .values
                .lock()
                .unwrap()
                .iter()
                .map(|(k, v)| {
                    let env = (k == "intensity")
                        .then(|| self.intensity_env.clone())
                        .flatten();
                    let value = SettingValue {
                        read_only: env.is_some(),
                        env,
                        is_default: true,
                        restart_required: false,
                        secrets_set: Vec::new(),
                        source: SettingSource::Default,
                        value: v.clone(),
                    };
                    (k.clone(), value)
                })
                .collect(),
            restart_required: Vec::new(),
            revision: 0,
            section: "crawler".into(),
        })
    }

    fn save(&self, batch: SettingsBatch) -> Result<Saved, SettingsFailure> {
        let mut sections = Vec::new();
        for (section, patch) in batch.0 {
            if section != "crawler" {
                return Err(SettingsFailure::new(section, SettingsError::UnknownSection));
            }
            for (k, v) in patch.0 {
                if k == "intensity"
                    && let Some(var) = &self.intensity_env
                {
                    return Err(SettingsFailure::new(
                        section,
                        SettingsError::SetByEnv {
                            field: k,
                            var: var.clone(),
                        },
                    ));
                }
                self.values.lock().unwrap().insert(k, v);
            }
            sections.push(self.section("crawler").unwrap());
        }
        Ok(Saved {
            sections,
            changed: Vec::new(),
        })
    }

    fn preview(&self, _: SettingsBatch) -> Result<SettingsPreview, SettingsFailure> {
        unreachable!("these routes don't preview")
    }

    fn export(&self, _: bool) -> String {
        unreachable!("these routes don't export")
    }

    fn import(&self, _: SettingsImport, _: bool) -> Result<Imported, SettingsFailure> {
        unreachable!("these routes don't import")
    }

    fn listener_named(
        &self,
        url: &str,
    ) -> Option<lodestar_api::dto::companions_guided::CompanionListener> {
        self.named.lock().unwrap().push(url.to_owned());
        Some(listener())
    }
}

/// Who `FakeSettings` names at any address.
fn listener() -> lodestar_api::dto::companions_guided::CompanionListener {
    serde_json::from_value(
        json!({ "port": 9696, "kind": "account", "id": "1001", "name": "prowlarr" }),
    )
    .unwrap()
}

#[derive(Debug, Default)]
struct FakeOps {
    /// The settings' values, which `sync_crawler` applies.
    values: Arc<Mutex<BTreeMap<String, Value>>>,
    paused: Mutex<bool>,
    calls: Mutex<Vec<String>>,
    sources: Mutex<Vec<Source>>,
    restarted: Mutex<bool>,
    /// Purge steps the test lets run, and those that ran.
    purge_permits: Mutex<u32>,
    purge_steps: Mutex<u32>,
    purge_wake: tokio::sync::Notify,
    /// X-vpn-bind: what `crawler_interface` answers.
    interface: Mutex<Option<CrawlerInterface>>,
    /// The addresses `FakeSettings` was asked for a listener at.
    named: Arc<Mutex<Vec<String>>>,
}

fn dht_source() -> Source {
    Source {
        agents: SourceAgents {
            count: 1,
            enforced: false,
            max: 4,
        },
        config: None,
        config_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
        consent: ConsentClass::None,
        consent_required: false,
        consent_version: String::new(),
        credential_spec: Vec::new(),
        credentials: Vec::new(),
        credentials_removed: Vec::new(),
        editable: ["agents", "egress", "enabled", "priority", "schedule"]
            .map(String::from)
            .to_vec(),
        egress: SourceEgress {
            live: Some(EgressLive {
                counts: EgressCounts::default(),
                notice: None,
                reason: None,
                state: EgressState::Direct,
            }),
            setting: Some(EgressSetting {
                route: EgressRoute::Direct,
                proxy: None,
                dns: None,
            }),
            warnings: Vec::new(),
        },
        enabled: true,
        endpoints: Vec::new(),
        finds_private: false,
        health: SourceHealth {
            harvested_24h: 1200,
            last_error: None,
            last_failure: None,
            last_parse: None,
            last_poll: None,
            last_run: Some(1_700_000_000),
            last_status: None,
            pacing: Default::default(),
            running: true,
            stored_24h: 31,
            unverified: 0,
        },
        id: 0,
        kinds: vec![SourceKind::Discovery, SourceKind::PeerFinder],
        name: "Mainline DHT".into(),
        always_adult: false,
        attribution: None,
        companion_need: None,
        needs: None,
        networks: vec!["bt".into()],
        not_yet_editable: vec!["purge".into()],
        password_required: false,
        plugin: "dht".into(),
        purge_pending: false,
        priority: SourcePriority::Normal,
        restart_required: false,
        risk: RiskLevel::Low,
        schedule: SourceSchedule {
            default: Vec::new(),
            enforced: false,
            windows: Vec::new(),
        },
        state: SourceState::Enabled,
        version: "0.0.0".into(),
    }
}

fn restricted_source() -> Source {
    Source {
        consent: ConsentClass::Restricted,
        consent_required: true,
        consent_version: "t1 22:https://shadow.example".into(),
        enabled: false,
        endpoints: vec!["https://shadow.example".into()],
        finds_private: false,
        health: SourceHealth {
            harvested_24h: 0,
            last_error: None,
            last_failure: None,
            last_parse: None,
            last_poll: None,
            last_run: None,
            last_status: None,
            pacing: Default::default(),
            running: false,
            stored_24h: 0,
            unverified: 412,
        },
        id: 1,
        kinds: vec![SourceKind::Importer],
        name: "Shadow library".into(),
        always_adult: false,
        attribution: None,
        companion_need: None,
        needs: Some(SourceNeed::Consent),
        password_required: true,
        plugin: "shadow".into(),
        priority: SourcePriority::Low,
        risk: RiskLevel::High,
        state: SourceState::Disabled,
        ..dht_source()
    }
}

impl OpsApi for FakeOps {
    fn crawler_interface(&self) -> Option<CrawlerInterface> {
        self.interface.lock().unwrap().clone()
    }

    fn network_here(&self) -> (bool, Vec<FoundInterface>) {
        let found = |name: &str, address: &str, vpn| FoundInterface {
            name: name.into(),
            address: Some(address.into()),
            vpn,
        };
        (
            false,
            vec![
                found("eth0", "192.0.2.10", false),
                found("wg0", "10.8.0.2", true),
            ],
        )
    }

    fn crawler(&self) -> CrawlerRuntime {
        CrawlerRuntime {
            since: 1_700_000_000,
            dht: Some(DhtStatus {
                bootstrapped: true,
                outstanding: 12,
                routing_nodes: 640,
            }),
            fetch: FetchStatus {
                in_flight: 3,
                lookups: 7,
                queued: 90,
            },
        }
    }

    fn sync_crawler(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let values = self.values.lock().unwrap().clone();
            let paused = values["paused"] == json!(true);
            *self.paused.lock().unwrap() = paused;
            self.calls
                .lock()
                .unwrap()
                .push(format!("paused={paused} intensity={}", values["intensity"]));
        })
    }

    fn stats(&self) -> BoxFuture<'_, StatsResponse> {
        Box::pin(async move {
            StatsResponse {
                data_bytes: Some(1 << 30),
                dht_enabled: true,
                disk_free_bytes: None,
                fetched_per_hour: Some(1260.0),
                harvested_per_hour: None,
                index_lag_s: Some(0),
                paused: *self.paused.lock().unwrap(),
                queue_depth: 93,
                sampling_blocked: Some(SamplingBlocked {
                    reason: "dirty".into(),
                    remaining_s: 21_540,
                }),
                searchable_torrents: None,
                stored_torrents: Some(2_410_391),
                updated_at: 1_700_000_100,
                uptime_s: 100,
            }
        })
    }

    fn sources(&self) -> BoxFuture<'_, Result<Vec<Source>, OpsError>> {
        Box::pin(async move { Ok(self.sources.lock().unwrap().clone()) })
    }

    fn patch_source(
        &self,
        id: u8,
        patch: SourcePatch,
        confirmed: bool,
    ) -> BoxFuture<'_, Result<Source, OpsError>> {
        Box::pin(async move {
            if patch.config.is_some() {
                self.calls.lock().unwrap().push(format!("config {id}"));
            }
            let mut sources = self.sources.lock().unwrap();
            let s = sources
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or(OpsError::UnknownSource)?;
            if patch.enabled == Some(true)
                && !s.enabled
                && s.consent_required
                && (patch.consent != Some(s.consent)
                    || patch.consent_version.as_deref() != Some(s.consent_version.as_str()))
            {
                return Err(OpsError::ConsentRequired {
                    class: s.consent,
                    version: s.consent_version.clone(),
                });
            }
            if patch.enabled == Some(true) && !s.enabled && s.password_required && !confirmed {
                // Enabling Restricted or Overlay needs it every time.
                return Err(OpsError::PasswordRequired);
            }
            if let Some(on) = patch.enabled {
                s.enabled = on;
                s.state = if on {
                    SourceState::Enabled
                } else {
                    SourceState::Disabled
                };
                s.restart_required = on != s.health.running;
            }
            if patch.egress.is_some() && !confirmed {
                return Err(OpsError::PasswordRequired);
            }
            if let Some(n) = patch.agents {
                if n > s.agents.max {
                    return Err(OpsError::Invalid {
                        code: "invalid_setting",
                        field: "agents",
                        message: "The setting wasn't saved: too many agents.".into(),
                    });
                }
                s.agents.count = n;
            }
            if let Some(e) = patch.egress {
                s.egress.setting = Some(e);
            }
            if let Some(w) = patch.schedule {
                s.schedule.windows = w;
            }
            if let Some(p) = patch.priority {
                s.priority = p;
            }
            Ok(s.clone())
        })
    }

    fn patch_source_credentials(
        &self,
        id: u8,
        changes: Vec<(String, Option<lodestar_api::ops::Secret>)>,
        _: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<Source, OpsError>> {
        Box::pin(async move {
            let mut sources = self.sources.lock().unwrap();
            let s = sources
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or(OpsError::UnknownSource)?;
            for (name, value) in changes {
                s.credentials.retain(|n| *n != name);
                if value.is_some() {
                    s.credentials.push(name);
                }
            }
            s.credentials.sort();
            Ok(s.clone())
        })
    }

    fn network(&self) -> NetworkCheck {
        NetworkCheck {
            checked_at: 1_700_000_100,
            external: ExternalAddress {
                agreeing: 6,
                ip: Some("203.0.113.9".into()),
                port: Some(6881),
                voters: 7,
            },
            inbound_queries: Some(40),
            mapping: PortMapping::Unavailable,
            measured_s: 130,
            min_window_s: 120,
            reachable: Some(true),
            reason: ReachReason::UnsolicitedQueries,
            unsolicited_queries: Some(3),
            unsolicited_sources: Some(3),
            window_s: 600,
            window_started_at: Some(1_699_999_970),
        }
    }

    fn begin_purge(
        &self,
        id: u8,
        confirmed: bool,
    ) -> BoxFuture<'_, Result<(String, u64), OpsError>> {
        Box::pin(async move {
            assert!(confirmed, "the route checked the password");
            self.calls.lock().unwrap().push(format!("begin_purge {id}"));
            Ok(("dht".into(), 5))
        })
    }

    /// Three steps of one deleted torrent each, each waiting for a permit.
    fn purge_step(
        &self,
        _id: u8,
        _from: PurgeCursor,
    ) -> BoxFuture<'_, Result<PurgeStep, OpsError>> {
        Box::pin(async move {
            loop {
                let woken = self.purge_wake.notified();
                {
                    let mut p = self.purge_permits.lock().unwrap();
                    if *p > 0 {
                        *p -= 1;
                        break;
                    }
                }
                woken.await;
            }
            let mut n = self.purge_steps.lock().unwrap();
            *n += 1;
            Ok(PurgeStep {
                next: (!(*n).is_multiple_of(3)).then_some(PurgeCursor::START),
                torrents_deleted: vec![i64::from(*n)],
                torrents_kept: 2,
                ..PurgeStep::default()
            })
        })
    }

    fn finish_purge(&self, id: u8) -> BoxFuture<'_, Result<(u64, u64), OpsError>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("finish_purge {id}"));
            Ok((2, 0))
        })
    }

    fn restart_network_check(&self) -> Result<NetworkCheck, OpsError> {
        let mut r = self.restarted.lock().unwrap();
        if *r {
            return Err(OpsError::RateLimited {
                retry_after_secs: 30,
            });
        }
        *r = true;
        Ok(NetworkCheck {
            inbound_queries: Some(0),
            measured_s: 0,
            reachable: None,
            reason: ReachReason::Measuring,
            unsolicited_queries: Some(0),
            unsolicited_sources: Some(0),
            window_started_at: Some(1_700_000_100),
            ..self.network()
        })
    }
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    ops: Arc<FakeOps>,
    _dir: tempfile::TempDir,
}

fn fixture_with(ops: bool, intensity_env: Option<&str>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    drop(Store::open(&db, StoreConfig::default()).unwrap());
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let fake = Arc::new(FakeOps::default());
    *fake.sources.lock().unwrap() = vec![dht_source(), restricted_source()];
    *fake.values.lock().unwrap() = [
        ("intensity".to_string(), json!("balanced")),
        ("paused".to_string(), json!(false)),
    ]
    .into();
    let settings = FakeSettings {
        values: fake.values.clone(),
        intensity_env: intensity_env.map(String::from),
        named: fake.named.clone(),
    };
    let app = Router::new().nest(
        "/api/v1",
        router(ApiState {
            auth: auth.clone(),
            index: None,
            reader: Arc::new(Mutex::new(reader)),
            filters: None,
            settings: Some(Arc::new(settings)),
            ops: ops.then(|| fake.clone() as Arc<dyn OpsApi>),
            user_data: None,
            adult: Default::default(),
            insights: None,
            hot: None,
            events: None,
        }),
    );
    Fixture {
        app,
        auth,
        ops: fake,
        _dir: dir,
    }
}

fn fixture() -> Fixture {
    fixture_with(true, None)
}

async fn send(f: &Fixture, mut req: Request<Body>) -> (u16, String) {
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 9, 0, 1], 1))));
    let resp = f.app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

/// Sends `req` and checks the status and body against
/// `golden/ops_{name}.txt`.
async fn golden(f: &Fixture, name: &str, req: Request<Body>) -> Value {
    let (status, body) = send(f, req).await;
    let got = format!("{status}\n{body}\n");
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("ops_{name}.txt"));
    if std::env::var_os("LODESTAR_BLESS").is_some() {
        std::fs::write(&path, &got).unwrap();
    } else {
        let want = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{}: {e} (bless with LODESTAR_BLESS=1)", path.display()));
        assert_eq!(
            got,
            want.replace("\r\n", "\n"),
            "{name}: the response bytes changed"
        );
    }
    serde_json::from_str(&body).unwrap_or(Value::Null)
}

/// A session on an instance whose first crawl was started.
async fn session(f: &Fixture) -> String {
    let cookie = new_instance(f).await;
    assert!(f.auth.answer_first_crawl(false, true).unwrap());
    cookie
}

/// A session right after `POST /setup`: the crawl's question is open.
async fn new_instance(f: &Fixture) -> String {
    let token = f.auth.setup_token().unwrap();
    let mut req = Request::post("/api/v1/setup")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "token": token, "password": "correct horse battery", "notice_version": lodestar_api::legal::NOTICE_VERSION }).to_string(),
        ))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 9, 0, 2], 1))));
    let resp = f.app.clone().oneshot(req).await.unwrap();
    let cookie = resp.headers()[header::SET_COOKIE].to_str().unwrap();
    cookie.split(';').next().unwrap().to_string()
}

fn req(method: &str, uri: &str, cookie: Option<&str>, body: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if body.is_some() {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    b.body(Body::from(body.unwrap_or("").to_string())).unwrap()
}

/// Every route this module serves, with a body for the writes.
const ROUTES: [(&str, &str, Option<&str>); 13] = [
    ("GET", "/api/v1/stats", None),
    ("GET", "/api/v1/crawler", None),
    ("PATCH", "/api/v1/crawler", Some(r#"{"intensity":"low"}"#)),
    ("GET", "/api/v1/crawler/start", None),
    ("POST", "/api/v1/crawler/start", Some(r#"{"vpn":false}"#)),
    ("POST", "/api/v1/crawler/pause", Some("{}")),
    ("POST", "/api/v1/crawler/resume", Some("{}")),
    ("GET", "/api/v1/sources", None),
    ("GET", "/api/v1/sources/0", None),
    ("PATCH", "/api/v1/sources/0", Some(r#"{"priority":"high"}"#)),
    ("POST", "/api/v1/sources/0/listener", Some("{}")),
    ("GET", "/api/v1/network/check", None),
    ("POST", "/api/v1/network/check", Some("{}")),
];

#[tokio::test]
async fn every_route_needs_a_session() {
    let f = fixture();
    for (method, uri, body) in ROUTES {
        let (status, text) = send(&f, req(method, uri, None, body)).await;
        assert_eq!(status, 401, "{method} {uri}: {text}");
        assert!(text.contains("login_required"), "{method} {uri}: {text}");
    }
    assert!(f.ops.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn writes_are_same_origin_json() {
    let f = fixture();
    let cookie = session(&f).await;
    for (method, uri, body) in ROUTES.iter().filter(|r| r.2.is_some()) {
        let mut cross = req(method, uri, Some(&cookie), *body);
        cross
            .headers_mut()
            .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        let (status, text) = send(&f, cross).await;
        assert_eq!(status, 403, "{method} {uri}: {text}");
        assert!(text.contains("cross_origin"));
        // A form post (no JSON content type) is refused too.
        let form = Request::builder()
            .method(*method)
            .uri(*uri)
            .header(header::COOKIE, &cookie)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("a=1"))
            .unwrap();
        assert_eq!(send(&f, form).await.0, 415, "{method} {uri}");
    }
    assert!(
        f.ops.calls.lock().unwrap().is_empty(),
        "nothing was applied"
    );
    assert!(!*f.ops.paused.lock().unwrap());
}

/// The question before the first crawl: open after setup whatever else is
/// asked of the crawler, answered by one call, once.
#[tokio::test]
async fn the_first_crawl_waits_for_its_answer() {
    let f = fixture();
    let cookie = new_instance(&f).await;
    let c = Some(cookie.as_str());
    let open = golden(
        &f,
        "crawl_start",
        req("GET", "/api/v1/crawler/start", c, None),
    )
    .await;
    assert_eq!(open["waiting"], json!(true));
    // A likely VPN first.
    assert_eq!(open["interfaces"][0]["name"], json!("wg0"));
    let state = |v: &str| serde_json::from_str::<Value>(v).unwrap()["state"].clone();
    let (_, crawler) = send(&f, req("GET", "/api/v1/crawler", c, None)).await;
    assert_eq!(state(&crawler), json!("waiting"));
    // Resume isn't an answer.
    let (status, resumed) = send(&f, req("POST", "/api/v1/crawler/resume", c, Some("{}"))).await;
    assert_eq!((status, state(&resumed)), (200, json!("waiting")));
    // Nor is a call that isn't understood.
    for body in [
        "{}",
        r#"{"vpn":"no"}"#,
        r#"{"vpn":false,"interface":"wg0"}"#,
        r#"{"vpn":false,"later":true}"#,
    ] {
        let (status, text) = send(&f, req("POST", "/api/v1/crawler/start", c, Some(body))).await;
        assert!((400..500).contains(&status), "{body}: {status} {text}");
        assert!(f.auth.crawl_question_open(), "{body}");
    }
    assert!(!*f.auth.watch_may_crawl().borrow());

    let start = |body| req("POST", "/api/v1/crawler/start", c, Some(body));
    let answered = golden(&f, "crawl_started", start(r#"{"vpn":false}"#)).await;
    assert_eq!(answered["waiting"], json!(false));
    assert_eq!(answered["restart_required"], json!(false));
    assert!(*f.auth.watch_may_crawl().borrow());
    let (_, crawler) = send(&f, req("GET", "/api/v1/crawler", c, None)).await;
    assert_eq!(state(&crawler), json!("running"));
    // A script may always send it: asked no more, it changes nothing.
    for body in [r#"{"vpn":false}"#, r#"{"vpn":true}"#] {
        assert_eq!(send(&f, start(body)).await.0, 200, "{body}");
    }
    // But never a success for an interface the crawl isn't limited to.
    let (status, text) = send(&f, start(r#"{"vpn":true,"interface":"wg0"}"#)).await;
    assert_eq!(status, 409, "{text}");
    assert!(text.contains("already_answered"), "{text}");
    assert!(!f.ops.values.lock().unwrap().contains_key("interface"));
}

/// A client that goes away while its answer is written changes nothing for
/// the next one: an answer with an interface is never a success while the
/// crawl runs without it.
#[tokio::test]
async fn an_answer_whose_client_left_still_ends_before_the_next() {
    // How far the first one gets before it's dropped, from not at all to done.
    for round in 0..150 {
        let f = fixture();
        let cookie = new_instance(&f).await;
        let start = |body: &str| {
            let mut r = req("POST", "/api/v1/crawler/start", Some(&cookie), Some(body));
            r.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([10, 9, 0, 1], 1))));
            r
        };
        let left = tokio::spawn(f.app.clone().oneshot(start(r#"{"vpn":false}"#)));
        for _ in 0..round {
            tokio::task::yield_now().await;
        }
        left.abort();
        let _ = left.await;
        let (status, text) = send(&f, start(r#"{"vpn":true,"interface":"wg0"}"#)).await;
        let crawls = *f.auth.watch_may_crawl().borrow();
        assert!(
            (status == 200 && !crawls) || (status == 409 && crawls),
            "round {round}: {status}, crawls: {crawls}, {text}"
        );
        // Refused, it saved nothing: it waited for the first to end.
        let saved = f.ops.values.lock().unwrap().contains_key("interface");
        assert_eq!(saved, status == 200, "round {round}: {status}");
    }
}

/// A chosen interface is saved before the answer, and the crawl waits for
/// the start that applies it. So does one saved in Settings before.
#[tokio::test]
async fn a_chosen_interface_holds_the_crawl_until_a_restart() {
    for in_settings in [false, true] {
        let f = fixture();
        let cookie = new_instance(&f).await;
        let c = Some(cookie.as_str());
        let body = if in_settings {
            let mut values = f.ops.values.lock().unwrap();
            values.insert("interface".into(), json!("wg0"));
            r#"{"vpn":false}"#
        } else {
            r#"{"vpn":true,"interface":"wg0"}"#
        };
        let (status, text) = send(&f, req("POST", "/api/v1/crawler/start", c, Some(body))).await;
        assert_eq!(status, 200, "{text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["waiting"], json!(false), "{text}");
        assert_eq!(v["restart_required"], json!(true), "{text}");
        assert_eq!(f.ops.values.lock().unwrap()["interface"], json!("wg0"));
        assert!(!*f.auth.watch_may_crawl().borrow(), "held in this process");
        let (_, text) = send(&f, req("GET", "/api/v1/crawler", c, None)).await;
        assert!(text.contains(r#""state":"waiting""#), "{text}");
        assert!(text.contains(r#""waiting":"restart""#), "{text}");
        // The same choice again is fine; another isn't, and releases nothing.
        for (body, wanted) in [
            (r#"{"vpn":true,"interface":"wg0"}"#, 200),
            (r#"{"vpn":true,"interface":"wg1"}"#, 409),
            (r#"{"vpn":false}"#, 200),
        ] {
            let again = req("POST", "/api/v1/crawler/start", c, Some(body));
            assert_eq!(send(&f, again).await.0, wanted, "{body}");
        }
        assert!(!*f.auth.watch_may_crawl().borrow(), "still held");
    }
    // The interface this process already crawls through needs no restart.
    let f = fixture();
    let cookie = new_instance(&f).await;
    *f.ops.interface.lock().unwrap() = Some(CrawlerInterface {
        interface: "wg0".into(),
        state: InterfaceState::Up,
        reason: None,
    });
    let body = r#"{"vpn":true,"interface":"wg0"}"#;
    let r = req("POST", "/api/v1/crawler/start", Some(&cookie), Some(body));
    let (_, text) = send(&f, r).await;
    assert!(text.contains(r#""restart_required":false"#), "{text}");
    assert!(*f.auth.watch_may_crawl().borrow());
}

#[tokio::test]
async fn crawler_controls() {
    let f = fixture();
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    let running = golden(&f, "crawler", req("GET", "/api/v1/crawler", c, None)).await;
    assert_eq!(running["state"], json!("running"));
    let paused = golden(
        &f,
        "crawler_pause",
        req("POST", "/api/v1/crawler/pause", c, Some("{}")),
    )
    .await;
    assert_eq!(
        (paused["paused"].clone(), paused["state"].clone()),
        (json!(true), json!("paused"))
    );
    // Again: the same answer.
    let again = golden(
        &f,
        "crawler_pause",
        req("POST", "/api/v1/crawler/pause", c, Some("{}")),
    )
    .await;
    assert_eq!(again, paused);
    let stats = golden(&f, "stats", req("GET", "/api/v1/stats", c, None)).await;
    assert_eq!(stats["paused"], json!(true));
    golden(
        &f,
        "crawler_resume",
        req("POST", "/api/v1/crawler/resume", c, Some("{}")),
    )
    .await;
    let low = golden(
        &f,
        "crawler_intensity",
        req(
            "PATCH",
            "/api/v1/crawler",
            c,
            Some(r#"{"intensity":"low"}"#),
        ),
    )
    .await;
    assert_eq!(low["intensity"], json!("low"));
    golden(
        &f,
        "crawler_bad_intensity",
        req(
            "PATCH",
            "/api/v1/crawler",
            c,
            Some(r#"{"intensity":"turbo"}"#),
        ),
    )
    .await;
    golden(
        &f,
        "crawler_unknown_field",
        req("PATCH", "/api/v1/crawler", c, Some(r#"{"paused":true}"#)),
    )
    .await;
    assert_eq!(
        *f.ops.calls.lock().unwrap(),
        [
            r#"paused=true intensity="balanced""#,
            r#"paused=true intensity="balanced""#,
            r#"paused=false intensity="balanced""#,
            r#"paused=false intensity="low""#,
        ]
    );
}

/// X-vpn-bind: with the crawl's interface down, `GET /crawler` says
/// `vpn_down` (whatever the pause setting says) and why, as stable codes.
#[tokio::test]
async fn the_crawler_reports_its_interface() {
    let f = fixture();
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    *f.ops.interface.lock().unwrap() = Some(CrawlerInterface {
        interface: "wg0".into(),
        state: InterfaceState::Down,
        reason: Some("missing".into()),
    });
    let down = golden(
        &f,
        "crawler_vpn_down",
        req("GET", "/api/v1/crawler", c, None),
    )
    .await;
    assert_eq!(down["state"], json!("vpn_down"));
    assert_eq!(
        down["interface"],
        json!({ "interface": "wg0", "reason": "missing", "state": "down" })
    );
    *f.ops.interface.lock().unwrap() = Some(CrawlerInterface {
        interface: "wg0".into(),
        state: InterfaceState::Up,
        reason: None,
    });
    let (_, body) = send(&f, req("GET", "/api/v1/crawler", c, None)).await;
    let up: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(up["state"], json!("running"));
    assert_eq!(up["interface"]["state"], json!("up"));
    assert_eq!(up["interface"]["reason"], Value::Null);
}

#[tokio::test]
async fn an_intensity_the_environment_sets_is_refused() {
    let f = fixture_with(true, Some("LODESTAR_INTENSITY"));
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    let status = golden(&f, "crawler_env", req("GET", "/api/v1/crawler", c, None)).await;
    assert_eq!(status["intensity_env"], json!("LODESTAR_INTENSITY"));
    let e = golden(
        &f,
        "crawler_intensity_env",
        req(
            "PATCH",
            "/api/v1/crawler",
            c,
            Some(r#"{"intensity":"low"}"#),
        ),
    )
    .await;
    assert_eq!(e["error"]["code"], json!("set_by_environment"));
    assert!(f.ops.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sources() {
    let f = fixture();
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    let list = golden(&f, "sources", req("GET", "/api/v1/sources", c, None)).await;
    assert_eq!(list["sources"].as_array().unwrap().len(), 2);
    golden(
        &f,
        "source_priority",
        req(
            "PATCH",
            "/api/v1/sources/0",
            c,
            Some(r#"{"priority":"high"}"#),
        ),
    )
    .await;
    let e = golden(
        &f,
        "source_consent_required",
        req("PATCH", "/api/v1/sources/1", c, Some(r#"{"enabled":true}"#)),
    )
    .await;
    assert_eq!(e["error"]["code"], json!("consent_required"));
    // The right class at an old version asks again.
    let e = golden(
        &f,
        "source_consent_stale",
        req(
            "PATCH",
            "/api/v1/sources/1",
            c,
            Some(
                r#"{"enabled":true,"consent":"restricted","consent_version":"0-00000000000000ff"}"#,
            ),
        ),
    )
    .await;
    assert_eq!(e["error"]["code"], json!("consent_required"));
    // Accepting Restricted consent needs the password, and a wrong one is
    // refused before the source is asked.
    let e = golden(
        &f,
        "source_consent_password_required",
        req(
            "PATCH",
            "/api/v1/sources/1",
            c,
            Some(
                r#"{"enabled":true,"consent":"restricted","consent_version":"t1 22:https://shadow.example"}"#,
            ),
        ),
    )
    .await;
    assert_eq!(e["error"]["code"], json!("confirm_required"));
    let e = send(
        &f,
        req(
            "PATCH",
            "/api/v1/sources/1",
            c,
            Some(r#"{"enabled":true,"consent":"restricted","consent_version":"t1 22:https://shadow.example","password":"wrong"}"#),
        ),
    )
    .await;
    assert_ne!(e.0, 200, "{e:?}");
    golden(
        &f,
        "source_consent_given",
        req(
            "PATCH",
            "/api/v1/sources/1",
            c,
            Some(r#"{"enabled":true,"consent":"restricted","consent_version":"t1 22:https://shadow.example","password":"correct horse battery"}"#),
        ),
    )
    .await;
    // Credentials go in and only their names come back.
    let saved = golden(
        &f,
        "source_credentials",
        req(
            "PATCH",
            "/api/v1/sources/1/credentials",
            c,
            Some(
                r#"{"credentials":{"api_key":"hunter2-value","old":null},"password":"correct horse battery"}"#,
            ),
        ),
    )
    .await;
    assert_eq!(saved["credentials"], json!(["api_key"]));
    assert!(!saved.to_string().contains("hunter2"));
    let e = golden(
        &f,
        "source_credentials_malformed",
        req(
            "PATCH",
            "/api/v1/sources/1/credentials",
            c,
            Some(r#"{"credentials":{"api_key":12345}}"#),
        ),
    )
    .await;
    assert!(!e.to_string().contains("12345"));
    golden(
        &f,
        "source_not_editable",
        req("PATCH", "/api/v1/sources/0", c, Some(r#"{"purge":true}"#)),
    )
    .await;
    golden(
        &f,
        "source_unknown",
        req(
            "PATCH",
            "/api/v1/sources/9",
            c,
            Some(r#"{"enabled":false}"#),
        ),
    )
    .await;
    golden(
        &f,
        "source_bad_id",
        req(
            "PATCH",
            "/api/v1/sources/x",
            c,
            Some(r#"{"enabled":false}"#),
        ),
    )
    .await;
    golden(
        &f,
        "source_unknown_field",
        req("PATCH", "/api/v1/sources/0", c, Some(r#"{"weight":7}"#)),
    )
    .await;
}

/// One request that stores one credential and removes another: it asks
/// for the password, a wrong one changes nothing, and the right one
/// stores and removes together.
#[tokio::test]
async fn a_mixed_credential_save() {
    let f = fixture();
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    let pw = "correct horse battery";
    let path = "/api/v1/sources/1/credentials";
    let store = format!(r#"{{"credentials":{{"api_key":"v"}},"password":"{pw}"}}"#);
    let (status, body) = send(&f, req("PATCH", path, c, Some(&store))).await;
    assert_eq!(status, 200, "{body}");
    let mixed = r#""credentials":{"other":"v","api_key":null}"#;
    for (password, want) in [("", 428), (r#","password":"wrong""#, 401)] {
        let (status, body) = send(
            &f,
            req("PATCH", path, c, Some(&format!("{{{mixed}{password}}}"))),
        )
        .await;
        assert_eq!(status, want, "{body}");
        assert_eq!(
            f.ops.sources.lock().unwrap()[1].credentials,
            ["api_key"],
            "a refused mixed save changed something"
        );
    }
    let (status, body) = send(
        &f,
        req(
            "PATCH",
            path,
            c,
            Some(&format!(r#"{{{mixed},"password":"{pw}"}}"#)),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let s: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(s["credentials"], json!(["other"]));
    assert_eq!(f.ops.sources.lock().unwrap()[1].credentials, ["other"]);
}

/// `"enabled": true` on `PATCH /sources/{id}/credentials` stores and
/// turns the source on under one password check. Each such request takes
/// one try from the password's rate limit (a burst of 5): after one
/// wrong try, the four tries left all go through, which two checks per
/// request couldn't. Without the password, or with a wrong one, nothing
/// is stored or turned on. A refusal to turn on after the store says
/// the values stayed stored.
#[tokio::test]
async fn store_and_enable_take_one_check() {
    let f = fixture();
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    {
        let mut sources = f.ops.sources.lock().unwrap();
        let s = &mut sources[1];
        s.consent = ConsentClass::Account;
        s.consent_required = false;
        s.password_required = true;
        s.enabled = false;
        s.state = SourceState::Disabled;
    }
    let pw = "correct horse battery";
    let path = "/api/v1/sources/1/credentials";
    let parse = |body: &str| serde_json::from_str::<Value>(body).unwrap();
    let untouched = |f: &Fixture, what: &str| {
        let s = &f.ops.sources.lock().unwrap()[1];
        assert!(
            s.credentials.is_empty() && !s.enabled,
            "{what}: written without the password"
        );
    };
    let store = r#""credentials":{"api_key":"v"},"enabled":true,"endpoints":[]"#;
    let (status, body) = send(&f, req("PATCH", path, c, Some(&format!("{{{store}}}")))).await;
    assert_eq!(status, 428, "{body}");
    assert_eq!(parse(&body)["error"]["reason"], Value::Null);
    untouched(&f, "no password");
    let (status, body) = send(
        &f,
        req(
            "PATCH",
            path,
            c,
            Some(&format!(r#"{{{store},"password":"wrong"}}"#)),
        ),
    )
    .await;
    assert_eq!(status, 401, "{body}");
    assert_eq!(parse(&body)["error"]["reason"], Value::Null);
    untouched(&f, "a wrong password");
    // Turning on alone asks for it too.
    let (status, body) = send(
        &f,
        req(
            "PATCH",
            path,
            c,
            Some(r#"{"credentials":{},"enabled":true}"#),
        ),
    )
    .await;
    assert_eq!(status, 428, "{body}");
    untouched(&f, "an enable alone");

    // Four tries left: each store-and-enable spends one.
    for round in 0..4 {
        let (status, body) = send(
            &f,
            req(
                "PATCH",
                path,
                c,
                Some(&format!(r#"{{{store},"password":"{pw}"}}"#)),
            ),
        )
        .await;
        assert_eq!(status, 200, "round {round}: {body}");
        let s = parse(&body);
        assert_eq!(
            (s["enabled"].clone(), s["credentials"].clone()),
            (json!(true), json!(["api_key"])),
            "round {round}"
        );
        // Off again needs no password.
        let (status, body) = send(
            &f,
            req(
                "PATCH",
                "/api/v1/sources/1",
                c,
                Some(r#"{"enabled":false}"#),
            ),
        )
        .await;
        assert_eq!(status, 200, "{body}");
    }
}

/// A refusal to turn the source on that comes after the store carries
/// `"reason": "credentials_saved"`, and the values stay stored.
#[tokio::test]
async fn a_refused_enable_after_the_store_says_so() {
    let f = fixture();
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    {
        let mut sources = f.ops.sources.lock().unwrap();
        let s = &mut sources[1];
        s.consent = ConsentClass::Account;
        s.consent_required = true;
        s.enabled = false;
    }
    let (status, body) = send(
        &f,
        req(
            "PATCH",
            "/api/v1/sources/1/credentials",
            c,
            Some(
                r#"{"credentials":{"api_key":"v"},"enabled":true,"endpoints":[],"password":"correct horse battery"}"#,
            ),
        ),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    let e: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (e["error"]["code"].clone(), e["error"]["reason"].clone()),
        (json!("consent_required"), json!("credentials_saved"))
    );
    {
        let s = &f.ops.sources.lock().unwrap()[1];
        assert_eq!(
            (s.credentials.as_slice(), s.enabled),
            (&["api_key".to_string()][..], false)
        );
    }
    // Nothing stored (an enable alone, or a removal): no such reason.
    for body in [
        r#"{"credentials":{},"enabled":true,"endpoints":[],"password":"correct horse battery"}"#,
        r#"{"credentials":{"api_key":null},"enabled":true,"endpoints":[],"password":"correct horse battery"}"#,
    ] {
        let (status, resp) = send(
            &f,
            req("PATCH", "/api/v1/sources/1/credentials", c, Some(body)),
        )
        .await;
        assert_eq!(status, 409, "{resp}");
        let e: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(
            (e["error"]["code"].clone(), e["error"]["reason"].clone()),
            (json!("consent_required"), Value::Null),
            "{body}"
        );
    }
}

/// An `account` source's settings, and storing any source's credential,
/// are confirmed with the admin password: missing is `428`, wrong is
/// `401`, right goes through. Other classes' settings, and removing a
/// credential, need none.
#[tokio::test]
async fn source_patch_confirmations() {
    let f = fixture();
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    f.ops.sources.lock().unwrap()[1].consent = ConsentClass::Account;
    let pw = "correct horse battery";
    let code = |body: &str| -> Value {
        serde_json::from_str::<Value>(body).unwrap()["error"]["code"].clone()
    };

    // An `account` source's settings.
    let config = r#""config":{"url":"https://indexer.example"}"#;
    let (status, body) = send(
        &f,
        req(
            "PATCH",
            "/api/v1/sources/1",
            c,
            Some(&format!("{{{config}}}")),
        ),
    )
    .await;
    assert_eq!(status, 428, "{body}");
    assert_eq!(code(&body), json!("confirm_required"));
    assert!(
        !f.ops.calls.lock().unwrap().iter().any(|c| c == "config 1"),
        "the patch reached the source without the password"
    );
    let (status, body) = send(
        &f,
        req(
            "PATCH",
            "/api/v1/sources/1",
            c,
            Some(&format!(r#"{{{config},"password":"{pw}"}}"#)),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(f.ops.calls.lock().unwrap().iter().any(|c| c == "config 1"));
    // Another class's settings need none.
    let (status, body) = send(
        &f,
        req(
            "PATCH",
            "/api/v1/sources/0",
            c,
            Some(&format!("{{{config}}}")),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    // Storing a credential, on any source.
    for id in [0, 1] {
        let path = format!("/api/v1/sources/{id}/credentials");
        let store = r#""credentials":{"egress.socks5.password":"v"}"#;
        let (status, body) = send(&f, req("PATCH", &path, c, Some(&format!("{{{store}}}")))).await;
        assert_eq!(status, 428, "{body}");
        assert_eq!(code(&body), json!("confirm_required"));
        if id == 1 {
            // One wrong try: the password's attempts are rate-limited.
            let (status, body) = send(
                &f,
                req(
                    "PATCH",
                    &path,
                    c,
                    Some(&format!(r#"{{{store},"password":"wrong"}}"#)),
                ),
            )
            .await;
            assert_eq!(status, 401, "{body}");
        }
        assert!(
            !f.ops.sources.lock().unwrap()[id]
                .credentials
                .iter()
                .any(|n| n == "egress.socks5.password"),
            "stored without the password"
        );
        let (status, body) = send(
            &f,
            req(
                "PATCH",
                &path,
                c,
                Some(&format!(r#"{{{store},"password":"{pw}"}}"#)),
            ),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        // Removing needs none.
        let (status, body) = send(
            &f,
            req(
                "PATCH",
                &path,
                c,
                Some(r#"{"credentials":{"egress.socks5.password":null}}"#),
            ),
        )
        .await;
        assert_eq!(status, 200, "{body}");
    }
    // A password sent with a removal is checked all the same: refused
    // (wrong, or past the rate limit), and nothing is removed.
    let path = "/api/v1/sources/1/credentials";
    let store = format!(r#"{{"credentials":{{"api_key":"v"}},"password":"{pw}"}}"#);
    let (status, body) = send(&f, req("PATCH", path, c, Some(&store))).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = send(
        &f,
        req(
            "PATCH",
            path,
            c,
            Some(r#"{"credentials":{"api_key":null},"password":"wrong"}"#),
        ),
    )
    .await;
    assert!(status == 401 || status == 429, "{status} {body}");
    assert!(
        f.ops.sources.lock().unwrap()[1]
            .credentials
            .iter()
            .any(|n| n == "api_key"),
        "removed with a refused password"
    );
    // A change that stores and removes asks for it too, and stores nothing
    // without it.
    let before = f.ops.sources.lock().unwrap()[1].credentials.clone();
    let (status, body) = send(
        &f,
        req(
            "PATCH",
            "/api/v1/sources/1/credentials",
            c,
            Some(r#"{"credentials":{"other":"v","api_key":null}}"#),
        ),
    )
    .await;
    assert_eq!(status, 428, "{body}");
    assert_eq!(code(&body), json!("confirm_required"));
    assert_eq!(f.ops.sources.lock().unwrap()[1].credentials, before);
    // A password that isn't a string is refused as a malformed body.
    let (status, body) = send(
        &f,
        req(
            "PATCH",
            "/api/v1/sources/0/credentials",
            c,
            Some(r#"{"credentials":{"egress.socks5.password":null},"password":1}"#),
        ),
    )
    .await;
    assert_eq!(status, 400, "{body}");
}

#[tokio::test]
async fn source_settings() {
    let f = fixture();
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    let one = golden(&f, "source_get", req("GET", "/api/v1/sources/0", c, None)).await;
    assert_eq!(one["schedule"]["enforced"], json!(false));
    assert_eq!(one["agents"]["enforced"], json!(false));
    let (status, _) = send(&f, req("GET", "/api/v1/sources/9", c, None)).await;
    assert_eq!(status, 404);
    // Schedule and agents need no password; windows come back canonical.
    let saved = send(
        &f,
        req(
            "PATCH",
            "/api/v1/sources/0",
            c,
            Some(r#"{"schedule":[" 01:00-07:00 ","23:30-00:15"],"agents":3}"#),
        ),
    )
    .await;
    assert_eq!(saved.0, 200, "{saved:?}");
    let saved: Value = serde_json::from_str(&saved.1).unwrap();
    assert_eq!(
        saved["schedule"]["windows"],
        json!(["01:00-07:00", "23:30-00:15"])
    );
    assert_eq!(saved["agents"]["count"], json!(3));
    golden(
        &f,
        "source_schedule_invalid",
        req(
            "PATCH",
            "/api/v1/sources/0",
            c,
            Some(r#"{"schedule":["1am-7am"]}"#),
        ),
    )
    .await;
    golden(
        &f,
        "source_agents_zero",
        req("PATCH", "/api/v1/sources/0", c, Some(r#"{"agents":0}"#)),
    )
    .await;
    // The interface and bind-address routes aren't offered (their DNS
    // would leave outside them), password or not.
    for route in ["interface", "bind_address"] {
        let body =
            format!(r#"{{"egress":{{"route":"{route}"}},"password":"correct horse battery"}}"#);
        let e = golden(
            &f,
            &format!("source_egress_{route}"),
            req("PATCH", "/api/v1/sources/0", c, Some(&body)),
        )
        .await;
        assert_eq!(e["error"]["code"], json!("route_unavailable"));
    }
    // An egress change needs the password, and a wrong one is refused
    // before the source is asked.
    let socks = r#""egress":{"route":"socks5","proxy":"10.8.0.1:1080"}"#;
    let e = golden(
        &f,
        "source_egress_password_required",
        req(
            "PATCH",
            "/api/v1/sources/0",
            c,
            Some(&format!("{{{socks}}}")),
        ),
    )
    .await;
    assert_eq!(e["error"]["code"], json!("confirm_required"));
    let (status, _) = send(
        &f,
        req(
            "PATCH",
            "/api/v1/sources/0",
            c,
            Some(&format!(r#"{{{socks},"password":"wrong"}}"#)),
        ),
    )
    .await;
    assert_ne!(status, 200);
    assert_eq!(
        f.ops.sources.lock().unwrap()[0]
            .egress
            .setting
            .as_ref()
            .map(|s| s.route),
        Some(EgressRoute::Direct)
    );
    for unusable in ["0.0.0.0:1080", "[ff02::1]:1080"] {
        let body = format!(
            r#"{{"egress":{{"route":"socks5","proxy":"{unusable}"}},"password":"correct horse battery"}}"#
        );
        let (status, e) = send(&f, req("PATCH", "/api/v1/sources/0", c, Some(&body))).await;
        assert_eq!(status, 400, "{unusable}: {e}");
        assert!(e.contains("invalid_egress"), "{e}");
    }
    golden(
        &f,
        "source_egress_proxy_invalid",
        req(
            "PATCH",
            "/api/v1/sources/0",
            c,
            Some(r#"{"egress":{"route":"socks5","proxy":"user:pass@10.8.0.1:1080"},"password":"correct horse battery"}"#),
        ),
    )
    .await;
    let saved = golden(
        &f,
        "source_egress_socks5",
        req(
            "PATCH",
            "/api/v1/sources/0",
            c,
            Some(&format!(
                r#"{{{socks},"password":"correct horse battery"}}"#
            )),
        ),
    )
    .await;
    assert_eq!(saved["egress"]["setting"]["route"], json!("socks5"));
    assert!(!saved.to_string().contains("correct horse"));
}

#[tokio::test]
async fn network_check() {
    let f = fixture();
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    golden(&f, "network", req("GET", "/api/v1/network/check", c, None)).await;
    let restarted = golden(
        &f,
        "network_restart",
        req("POST", "/api/v1/network/check", c, Some("{}")),
    )
    .await;
    assert_eq!(restarted["reachable"], Value::Null);
    let e = golden(
        &f,
        "network_rate_limited",
        req("POST", "/api/v1/network/check", c, Some("{}")),
    )
    .await;
    assert_eq!(e["error"]["code"], json!("rate_limited"));
}

#[tokio::test]
async fn without_a_running_crawler_the_routes_say_so() {
    let f = fixture_with(false, None);
    let cookie = session(&f).await;
    for (method, uri, body) in ROUTES {
        let (status, text) = send(&f, req(method, uri, Some(&cookie), body)).await;
        assert_eq!(status, 503, "{method} {uri}: {text}");
        assert!(text.contains("ops_unavailable"), "{text}");
    }
}

impl FakeOps {
    fn permit(&self, n: u32) {
        *self.purge_permits.lock().unwrap() += n;
        self.purge_wake.notify_waiters();
    }
}

/// Polls `GET /jobs/{id}` until `done` holds, for at most 10 s.
async fn job_until(f: &Fixture, cookie: &str, id: u64, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (_, body) = send(
            f,
            req("GET", &format!("/api/v1/jobs/{id}"), Some(cookie), None),
        )
        .await;
        let job: Value = serde_json::from_str(&body).unwrap();
        if done(&job) {
            return job;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the job didn't get there: {job}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// A purge runs as a job behind the password, reports only what it
/// committed when it's cancelled, and finishes when it's run again
/// (SRC-14b).
#[tokio::test]
async fn purging_a_source_is_a_job() {
    let f = fixture();
    let cookie = session(&f).await;
    let purge = |id: u8, body: &str| {
        req(
            "POST",
            &format!("/api/v1/sources/{id}/purge"),
            Some(&cookie),
            Some(body),
        )
    };
    // The password, every time; and a source that exists.
    let (status, body) = send(&f, purge(0, "{}")).await;
    assert_eq!(status, 428, "{body}");
    let (status, _) = send(&f, purge(0, r#"{"password":"wrong"}"#)).await;
    assert_eq!(status, 401);
    let ok = r#"{"password":"correct horse battery"}"#;
    let (status, _) = send(&f, purge(9, ok)).await;
    assert_eq!(status, 404);

    let (status, body) = send(&f, purge(0, ok)).await;
    assert_eq!(status, 202, "{body}");
    let job: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(job["kind"], json!("purge"));
    assert_eq!(job["purge"]["source_id"], json!(0));
    let id = job["id"].as_u64().unwrap();
    // One at a time per source.
    let (status, body) = send(&f, purge(0, ok)).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("purge_running"));

    // One step commits, then it's cancelled. A step already waiting
    // still commits; nothing after the cancel starts. The job reports
    // exactly the steps that committed.
    f.ops.permit(1);
    job_until(&f, &cookie, id, |j| {
        j["purge"]["torrents_deleted"] == json!(1)
    })
    .await;
    let (status, _) = send(
        &f,
        req(
            "POST",
            &format!("/api/v1/jobs/{id}/cancel"),
            Some(&cookie),
            Some("{}"),
        ),
    )
    .await;
    assert_eq!(status, 200);
    f.ops.permit(1);
    let job = job_until(&f, &cookie, id, |j| j["state"] == json!("cancelled")).await;
    let ran = u64::from(*f.ops.purge_steps.lock().unwrap());
    assert!((1..=2).contains(&ran), "{ran}");
    assert_eq!(
        job["purge"]["torrents_deleted"],
        json!(ran),
        "the committed steps"
    );
    assert_eq!(job["purge"]["kept"], json!(2 * ran));
    assert_eq!(job["purge"]["keys_dropped"], json!(5));
    assert_eq!(job["purge"]["stage"], json!("removing"));
    assert!(
        !f.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with("finish_purge"))
    );

    // Run again: it starts over and finishes.
    let (status, body) = send(&f, purge(0, ok)).await;
    assert_eq!(status, 202, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_u64()
        .unwrap();
    f.ops.permit(10);
    let job = job_until(&f, &cookie, id, |j| j["state"] == json!("done")).await;
    assert_eq!(job["purge"]["stage"], json!("purged"));
    assert_eq!(job["purge"]["snapshots_scrubbed"], json!(2));
    let calls = f.ops.calls.lock().unwrap().clone();
    assert_eq!(calls.iter().filter(|c| *c == "begin_purge 0").count(), 2);
    assert!(calls.contains(&"finish_purge 0".to_string()));
}

/// `POST /sources/{id}/listener` names who listens at the source's saved
/// address, only while its last check was refused there.
#[tokio::test]
async fn a_refused_source_names_its_listener_and_no_other_does() {
    let f = fixture();
    let cookie = session(&f).await;
    let c = Some(cookie.as_str());
    let path = "/api/v1/sources/2/listener";
    let refused = || {
        let mut s = dht_source();
        s.id = 2;
        s.endpoints = vec!["http://127.0.0.1:9696".into()];
        s.health.last_failure = Some("listener_untrusted".into());
        s
    };
    let set = |s: Source| *f.ops.sources.lock().unwrap() = vec![s];
    set(refused());
    // An address in the body is no part of it.
    let body = r#"{"url":"http://127.0.0.1:1/"}"#;
    let (status, got) = send(&f, req("POST", path, c, Some(body))).await;
    assert_eq!(status, 200, "{got}");
    let got: Value = serde_json::from_str(&got).unwrap();
    assert_eq!(got, json!({ "listener": listener() }));
    let asked = || f.ops.named.lock().unwrap().clone();
    assert_eq!(asked(), ["http://127.0.0.1:9696"]);
    // Not refused, refused another way, stopped, its saved address not yet
    // in use, or more than one address: nothing is named, or looked at.
    let with = |change: &dyn Fn(&mut Source)| {
        let mut s = refused();
        change(&mut s);
        s
    };
    for s in [
        with(&|s| s.health.last_failure = None),
        with(&|s| s.health.last_failure = Some("transport".into())),
        with(&|s| s.health.last_failure = Some("listener_unverified".into())),
        with(&|s| s.health.running = false),
        with(&|s| s.restart_required = true),
        with(&|s| s.endpoints.push("http://127.0.0.1:9117".into())),
        with(&|s| s.endpoints.clear()),
    ] {
        set(s);
        let (status, got) = send(&f, req("POST", path, c, Some("{}"))).await;
        assert_eq!((status, got.as_str()), (200, "{}"));
    }
    assert_eq!(asked().len(), 1);
    // No such source, not JSON, and from another site.
    set(refused());
    let other = "/api/v1/sources/9/listener";
    let (status, _) = send(&f, req("POST", other, c, Some("{}"))).await;
    assert_eq!(status, 404);
    let (status, _) = send(&f, req("POST", path, c, None)).await;
    assert_eq!(status, 415);
    let mut cross = req("POST", path, c, Some("{}"));
    cross
        .headers_mut()
        .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
    let (status, _) = send(&f, cross).await;
    assert_eq!(status, 403);
    assert_eq!(asked().len(), 1);
}
