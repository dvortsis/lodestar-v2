//! The HTTP surface: the API, the status page (`/status`) and its JSON,
//! Prometheus metrics, a health check, and the embedded UI for every other
//! path (see `web.rs`).

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use lodestar_api::{ApiState, require_session};
use lodestar_dht::node::StatsSnapshot;
use lodestar_pipeline::Monitor;
use lodestar_search::{IndexStats, SearchHandle};
use lodestar_sources::Stage;
use lodestar_store::Store;
use serde_json::{Value, json};

use crate::metrics::{self, FAILURE_KINDS, LOSSES};

const STATUS_PAGE: &str = include_str!("status.html");

#[derive(Clone)]
pub struct AppState {
    pub monitor: Monitor,
    pub dht: Option<Arc<Mutex<Option<StatsSnapshot>>>>,
    /// Fetch outcomes per transport (TCP, uTP).
    pub fetch: Arc<lodestar_peer_wire::FetchStats>,
    /// A read-only store connection for the funnel and recent torrents.
    pub reader: Arc<Mutex<Store>>,
    pub search: Option<SearchState>,
    /// The storage sampler's last values (R-gauges).
    pub storage: Option<Arc<crate::storage::Gauges>>,
    /// The filter engine, for its unreadable stored rows.
    pub filter: Option<Arc<lodestar_filter::Handle>>,
    /// The torrent-cache plugin's counters (SRC-13b).
    pub torrent_cache: Option<Arc<lodestar_sources_plugins::torrent_cache::Stats>>,
    /// The crawler's pause and why (LEGAL-2's setup hold).
    pub crawl: Option<lodestar_pipeline::Control>,
    /// The cluster port (WK-1), for its `lodestar_cluster_*` series.
    pub cluster: Option<crate::cluster::ClusterHandle>,
    /// The `.torrent` upload route's way into the pipeline (UP-0), on the
    /// `/api/v1` nest only.
    pub uploads: Option<lodestar_api::upload::Uploader>,
    /// The crawler switches' effective values, resolved at start
    /// (X-dht-switch-identity), for `lodestar_dht_switch`.
    pub switches: Option<crate::config::Switches>,
}

#[derive(Clone)]
pub struct SearchState {
    /// The index serving now, and any rebuild's progress
    /// (`SearchHandle::progress`), shown on the status surface.
    pub index: SearchHandle,
    pub stats: Arc<IndexStats>,
}

impl AppState {
    fn dht(&self) -> Option<StatsSnapshot> {
        self.dht
            .as_ref()
            .and_then(|d| *d.lock().expect("dht stats lock"))
    }
}

/// The pages and health/metrics endpoints are open (the pages ask for a
/// login themselves; metrics carry no torrent names). Status and the API
/// need a session. The UI is the fallback, so it never shadows a route.
pub fn router(state: AppState, api: ApiState) -> Router {
    let status_route = Router::new()
        .route("/api/status", get(status))
        .route_layer(axum::middleware::from_fn_with_state(
            api.clone(),
            require_session,
        ))
        // Like every `/api/v1` answer, the refusal included.
        .layer(axum::middleware::map_response(lodestar_api::not_stored))
        .with_state(state.clone());
    let api = match state.uploads.clone() {
        Some(u) => lodestar_api::router(api).layer(axum::Extension(u)),
        None => lodestar_api::router(api),
    };
    Router::new()
        .route("/status", get(page))
        .route("/metrics", get(prometheus))
        .route("/healthz", get(healthz))
        .with_state(state)
        .merge(status_route)
        .nest("/api/v1", api)
        .fallback(crate::web::serve)
}

/// Answers only requests that name a host `allowed` allows
/// ([`lodestar_api::extract::host_gate`]), on every path: the API, the
/// status page, metrics, the health check and the UI. Applied last, so it
/// runs first.
pub fn answer_hosts(app: Router, allowed: Arc<lodestar_api::extract::AllowedHosts>) -> Router {
    app.layer(axum::middleware::from_fn_with_state(
        allowed,
        lodestar_api::extract::host_gate,
    ))
}

/// The status page keeps its own policy: it is one file with its script
/// and styles inline, and renders peer-supplied names as text only.
pub const STATUS_CSP: &str = "default-src 'self'; style-src 'unsafe-inline'; \
    script-src 'unsafe-inline'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; \
    form-action 'self'";

async fn page() -> Response {
    (
        [
            (header::CONTENT_SECURITY_POLICY, STATUS_CSP),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CACHE_CONTROL, "no-cache"),
            (
                header::HeaderName::from_static("permissions-policy"),
                crate::web::PERMISSIONS,
            ),
        ],
        Html(STATUS_PAGE),
    )
        .into_response()
}

async fn prometheus(State(s): State<AppState>) -> Response {
    let mut body = metrics::render(&s.monitor, s.dht().as_ref(), &s.fetch);
    if let Some(search) = &s.search {
        let index = search.index.index();
        metrics::render_search(
            &mut body,
            index.num_docs(),
            &search.stats,
            index.mmap_cache_entries(),
            index.segment_counts(),
        );
        metrics::render_caches(
            &mut body,
            &search.index.index().cache_usage(),
            &search.index.cache().stats(),
        );
    }
    if let Some(storage) = &s.storage {
        metrics::render_storage(&mut body, storage);
    }
    if let Some(health) = s.monitor.health() {
        let stored = s
            .monitor
            .writer_stats()
            .swarm_updates
            .load(Ordering::Relaxed);
        metrics::render_scrape(&mut body, health, stored);
    }
    if let Some(hot) = s.monitor.hot() {
        metrics::render_hot(&mut body, hot);
    }
    if let Some(filter) = &s.filter {
        metrics::render_filter(&mut body, &filter.current().unreadable);
    }
    if let Some(switches) = &s.switches {
        metrics::render_switches(&mut body, switches);
    }
    if let Some(cluster) = &s.cluster {
        cluster.render(&mut body);
    }
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body).into_response()
}

/// The reason `/healthz` gives while the store's writes keep failing
/// (`docs/decisions/2026-11-30-X-healthz-store-writes.md`). The update
/// probation passes a `/healthz` whose only reason is this one
/// ([`crate::healthcheck_for_update`]): a full disk isn't a bad update.
pub(crate) const STORE_WRITES_FAILING: &str = "store_writes_failing";

/// `/healthz`'s separator between reasons.
pub(crate) const REASONS: &str = "; ";

/// Healthy while the crawler runs, unless it's turned off, and the store
/// takes writes. What any other source meets isn't Lodestar's own health
/// ([`lodestar_pipeline::SourceStatus::is_down`]). Every stage a torrent
/// goes through has to run too
/// ([`lodestar_pipeline::Monitor::stopped_stages`]). Otherwise 503, with
/// one line naming every reason: `stopped: <crawler and stages>`, then
/// [`STORE_WRITES_FAILING`], joined by [`REASONS`].
async fn healthz(State(s): State<AppState>) -> Response {
    let down: Vec<&str> = s
        .monitor
        .sources()
        .iter()
        .filter(|src| src.is_down())
        .map(|src| src.plugin)
        .chain(s.monitor.stopped_stages())
        .collect();
    let failing = s
        .monitor
        .writer_stats()
        .write_failures
        .failing_since(unix_now())
        .is_some();
    match unhealthy(&down, failing) {
        None => (StatusCode::OK, "ok\n").into_response(),
        Some(why) => (StatusCode::SERVICE_UNAVAILABLE, format!("{why}\n")).into_response(),
    }
}

/// `/healthz`'s 503 line, or `None` when healthy.
fn unhealthy(down: &[&str], store_writes_failing: bool) -> Option<String> {
    let mut reasons = Vec::new();
    if !down.is_empty() {
        reasons.push(format!("stopped: {}", down.join(", ")));
    }
    if store_writes_failing {
        reasons.push(STORE_WRITES_FAILING.to_owned());
    }
    (!reasons.is_empty()).then(|| reasons.join(REASONS))
}

async fn status(State(s): State<AppState>) -> Response {
    let reader = s.reader.clone();
    let now = unix_now();
    let hour = now.div_euclid(3600);
    // SQLite reads block; keep them off the async workers.
    let from_db = tokio::task::spawn_blocking(move || {
        let store = reader.lock().expect("reader lock");
        let cohorts = store.cohorts(hour - 23, hour + 1)?;
        let latest = store.latest(10)?;
        Ok::<_, lodestar_store::Error>((cohorts, latest))
    })
    .await;
    let (funnel, latest) = match from_db {
        Ok(Ok((cohorts, latest))) => {
            let stage = |st: Stage| -> i64 {
                cohorts
                    .iter()
                    .filter(|c| c.stage == st as u8)
                    .map(|c| c.count)
                    .sum()
            };
            let mut lost = serde_json::Map::new();
            for (loss, label) in LOSSES {
                let n: i64 = cohorts
                    .iter()
                    .filter(|c| c.stage == Stage::Lost as u8 && c.reason == loss as u8)
                    .map(|c| c.count)
                    .sum();
                lost.insert(label.into(), n.into());
            }
            let funnel = json!({
                "harvested": stage(Stage::Harvested),
                "peer_found": stage(Stage::PeerFound),
                "fetched": stage(Stage::Fetched),
                "stored": stage(Stage::Stored),
                "lost": lost,
            });
            let latest: Vec<Value> = latest
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "size": t.size,
                        "files": t.file_count,
                        "discovered_at": t.discovered_at,
                    })
                })
                .collect();
            (funnel, Value::from(latest))
        }
        _ => (Value::Null, Value::Null),
    };

    let m = &s.monitor;
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    let p = m.pool_stats();
    let mut failures = serde_json::Map::new();
    for (kind, label) in FAILURE_KINDS {
        failures.insert(label.into(), p.failure_count(kind).into());
    }
    let mut lost = serde_json::Map::new();
    for (loss, label) in LOSSES {
        lost.insert(label.into(), p.lost_count(loss).into());
    }
    let i = m.intake_stats();
    let w = m.writer_stats();
    let dht = s.dht().map(|d| {
        json!({
            "routing_nodes": d.routing_nodes,
            "outstanding": d.outstanding,
            "reply_ratio": d.reply_ratio(),
            "queries_out": d.queries_out,
            "responses_in": d.responses_in,
            "harvested": {
                "sample": d.harvested_sample,
                "get_peers": d.harvested_get_peers,
                "announce": d.harvested_announce,
            },
        })
    });
    let body = json!({
        // The short one, as before: programs read this; About has the whole one.
        "version": env!("CARGO_PKG_VERSION"),
        "now": now,
        "started_at": m.started_at(),
        "torrents": m.torrents(),
        // Why it's paused: "setup" while it waits for setup (LEGAL-2),
        // "vpn_down" while the crawl's interface is down (X-vpn-bind),
        // "user" for the crawler setting, null while it runs.
        "crawler": s.crawl.as_ref().map(|c| {
            let st = c.status();
            let vpn_down = st.vpn.is_some_and(|v| v.down.is_some());
            json!({
                "paused": st.paused,
                "reason": pause_reason(st.paused, st.waiting_for_setup, vpn_down),
            })
        }),
        "sources": m.sources().iter().map(|src| json!({
            "id": src.id.get(),
            "plugin": src.plugin,
            "name": src.name,
            "running": src.running,
            "enabled": src.enabled,
            "dropped": src.dropped,
        })).collect::<Vec<_>>(),
        "intake": {
            "received": get(&i.received),
            "known": get(&i.known),
            "new": get(&i.to_pool),
            "dropped": get(&i.dropped),
        },
        "fetch": {
            "pending": get(&p.pending),
            "active": get(&p.active),
            "lookups": get(&p.lookups),
            "fetched": get(&p.fetched),
            "failures": failures,
            "lost": lost,
        },
        "writer": {
            "stored": get(&w.stored),
            "rediscovered": get(&w.rediscovered),
            "blocked": get(&w.blocked),
            "invalid": get(&w.invalid),
            "errors": get(&w.errors),
            "last_commit": get(&w.last_commit),
        },
        "dht": dht,
        "torrent_cache": s.torrent_cache.as_ref().map(|c| {
            crate::torrent_cache::stats_json(c, &w.torrent_cache)
        }),
        "search": s.search.as_ref().map(|x| json!({
            "docs": x.index.index().num_docs(),
            "watermark": x.stats.watermark.load(Ordering::Relaxed),
            "last_commit": x.stats.last_commit.load(Ordering::Relaxed),
            "errors": x.stats.errors.load(Ordering::Relaxed),
            "rebuild": x.index.progress().map(|p| rebuild(&p)),
        })),
        "funnel_24h": funnel,
        "latest": latest,
        "swarm": s.monitor.health().map(|h| {
            let st = h.stats();
            let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
            json!({
                "rounds": get(&st.rounds),
                "alive": get(&st.alive),
                "dead": get(&st.dead),
                "unreached": get(&st.unreached),
                "suspect": get(&st.suspect),
                "dht_requested": get(&st.dht_requested),
                "dht_estimates": get(&st.dht_estimates),
                "hints_dropped": get(&st.hints_dropped),
                "private_skipped": get(&st.private_skipped),
                "trackers": h.trackers().iter().map(|t| {
                    let mut v = json!({
                        "url": t.url,
                        "health": metrics::health_name(t.health),
                        "failures": t.failures,
                        "last_ok_at": t.last_ok_at,
                    });
                    for (code, label) in metrics::SCRAPE_OUTCOMES.iter().enumerate() {
                        v[*label] = json!(t.rounds[code]);
                    }
                    v
                }).collect::<Vec<_>>(),
            })
        }),
    });
    axum::Json(body).into_response()
}

/// A rebuild's progress for the status JSON; null when none runs.
fn rebuild(p: &lodestar_search::RebuildProgress) -> Value {
    use lodestar_search::RebuildPhase;
    json!({
        "phase": match p.phase {
            RebuildPhase::Building => "building",
            RebuildPhase::Finishing => "finishing",
            RebuildPhase::Swapping => "swapping",
            RebuildPhase::Failed => "failed",
        },
        "done": p.done,
        "total": p.total,
        "replayed": p.replayed,
        "errors": p.errors,
        "started_at": p.started_at,
        "unavailable": p.unavailable,
        "error": p.error,
    })
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Why the crawler is paused, for the status page: `setup` while it
/// waits for setup (LEGAL-2), `vpn_down` while the crawl's interface is
/// down (X-vpn-bind), `user` for the crawler setting; null while it runs.
fn pause_reason(paused: bool, waiting_for_setup: bool, vpn_down: bool) -> Option<&'static str> {
    match (paused, waiting_for_setup, vpn_down) {
        (false, _, _) => None,
        (true, true, _) => Some("setup"),
        (true, false, true) => Some("vpn_down"),
        (true, false, false) => Some("user"),
    }
}

#[cfg(test)]
mod tests {
    use super::{STATUS_PAGE, pause_reason, rebuild, unhealthy};

    #[test]
    fn healthz_names_every_reason_on_one_line() {
        assert_eq!(unhealthy(&[], false), None);
        assert_eq!(unhealthy(&["dht"], false).as_deref(), Some("stopped: dht"));
        assert_eq!(
            unhealthy(&["dht", "writer"], false).as_deref(),
            Some("stopped: dht, writer")
        );
        assert_eq!(
            unhealthy(&[], true).as_deref(),
            Some("store_writes_failing")
        );
        assert_eq!(
            unhealthy(&["dht"], true).as_deref(),
            Some("stopped: dht; store_writes_failing")
        );
    }

    #[test]
    fn the_status_page_says_why_the_crawler_is_paused() {
        assert_eq!(pause_reason(false, true, true), None, "running");
        assert_eq!(pause_reason(true, true, true), Some("setup"));
        assert_eq!(pause_reason(true, false, true), Some("vpn_down"));
        assert_eq!(pause_reason(true, false, false), Some("user"));
    }
    use lodestar_search::{IndexVersion, RebuildPhase, RebuildProgress};
    use serde_json::json;

    #[test]
    fn rebuild_progress_reaches_the_status_json() {
        let p = RebuildProgress {
            phase: RebuildPhase::Failed,
            done: 10,
            total: 40,
            replayed: 2,
            errors: 1,
            started_at: 99,
            from: IndexVersion::CURRENT,
            to: IndexVersion::CURRENT,
            unavailable: vec!["seeders".into()],
            error: Some("disk full".into()),
        };
        assert_eq!(
            rebuild(&p),
            json!({
                "phase": "failed", "done": 10, "total": 40, "replayed": 2, "errors": 1,
                "started_at": 99, "unavailable": ["seeders"], "error": "disk full",
            })
        );
    }

    /// Setup happens in the web UI, which shows the Legal Notice first;
    /// this page links there and treats the notice gate's 409 as a reason
    /// to re-check, never as an unreachable server.
    #[test]
    fn the_status_page_leaves_setup_and_the_notice_to_the_web_ui() {
        assert!(!STATUS_PAGE.contains("/api/v1/setup"));
        assert!(STATUS_PAGE.contains(r#"href="/setup""#));
        assert!(STATUS_PAGE.contains("a.notice_required"));
        assert_eq!(STATUS_PAGE.matches("r.status === 409").count(), 2);
    }

    /// The reply ratio is null until a DHT query resolves: the page shows
    /// "—" then, not the "0%" that `null * 100` would give.
    #[test]
    fn the_status_page_shows_an_unknown_reply_ratio_as_a_dash() {
        assert!(STATUS_PAGE.contains(
            r#"s.dht && s.dht.reply_ratio != null ? (s.dht.reply_ratio * 100).toFixed(0) + "%" : "—""#
        ));
    }

    /// The page keeps its session's value and sends it with every request:
    /// each `fetch` is in one of the two helpers that do.
    #[test]
    fn the_status_page_sends_its_own_value() {
        assert_eq!(STATUS_PAGE.matches("fetch(").count(), 2);
        assert_eq!(
            STATUS_PAGE.matches("\"X-Lodestar-Page\": kept()").count(),
            2
        );
        assert!(STATUS_PAGE.contains("keep(r.data.page_value)"));
    }

    /// The page reads errors through the API's envelope
    /// (`{ "error": { "message", "start", "end" } }`), not as a string.
    #[test]
    fn the_status_page_reads_the_error_envelope() {
        for read in [
            "r.data.error?.message",
            "err.message",
            "err.start",
            "err.end",
        ] {
            assert!(STATUS_PAGE.contains(read), "status.html should read {read}");
        }
        for stale in ["r.data.error ||", "data.error +", "data.start", "data.end"] {
            assert!(
                !STATUS_PAGE.contains(stale),
                "status.html still reads {stale}"
            );
        }
    }
}

#[cfg(test)]
mod not_stored_tests {
    use std::net::SocketAddr;

    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::Request;
    use lodestar_api::Auth;
    use lodestar_metainfo::InfoHash;
    use lodestar_peer_wire::{FailureKind, FetchStats, Fetched};
    use lodestar_pipeline::{Pipeline, PipelineConfig};
    use lodestar_sources::{BoxFuture, Fetcher};
    use lodestar_store::StoreConfig;
    use tower::ServiceExt;

    use super::*;

    struct NoFetch;

    impl Fetcher for NoFetch {
        fn fetch(
            &self,
            _peer: SocketAddr,
            _key: InfoHash,
        ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
            Box::pin(async { Err(FailureKind::Unreachable) })
        }
    }

    fn request(method: &str, uri: &str, cookie: Option<&str>, body: Body) -> Request<Body> {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        let mut req = b.body(body).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
        req
    }

    /// The full router over a fresh store, its auth, its pipeline (stop
    /// it when done) and the folder they live in.
    async fn app() -> (tempfile::TempDir, Router, Arc<Auth>, Pipeline) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        let pipeline =
            Pipeline::start_with(PipelineConfig::default(), store, vec![], Arc::new(NoFetch))
                .await
                .unwrap();
        let reader = || {
            Arc::new(Mutex::new(
                Store::open_reader(&db, StoreConfig::default()).unwrap(),
            ))
        };
        let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
        let app = router(
            AppState {
                monitor: pipeline.monitor(),
                dht: None,
                fetch: Arc::new(FetchStats::default()),
                reader: reader(),
                search: None,
                storage: None,
                filter: None,
                torrent_cache: None,
                crawl: None,
                cluster: None,
                uploads: None,
                switches: None,
            },
            ApiState {
                auth: auth.clone(),
                index: None,
                reader: reader(),
                filters: None,
                settings: None,
                ops: None,
                user_data: None,
                adult: Default::default(),
                insights: None,
                hot: None,
                events: None,
            },
        );
        let app = lodestar_api::testing::send_page_value(app, auth.clone());
        (dir, app, auth, pipeline)
    }

    /// `/api/status` is kept by no browser or cache, signed in or out.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_status_answer_is_not_stored() {
        let (_dir, app, auth, pipeline) = app().await;
        let cache = |cookie: Option<String>| {
            let app = app.clone();
            async move {
                let resp = app
                    .oneshot(request(
                        "GET",
                        "/api/status",
                        cookie.as_deref(),
                        Body::empty(),
                    ))
                    .await
                    .unwrap();
                let cache = resp
                    .headers()
                    .get(header::CACHE_CONTROL)
                    .map(|v| v.to_str().unwrap().to_string());
                (resp.status(), cache)
            }
        };
        let none = Some("no-store".to_string());
        assert_eq!(cache(None).await, (StatusCode::UNAUTHORIZED, none.clone()));
        let setup = json!({
            "token": auth.setup_token().unwrap(),
            "password": "correct horse battery",
            "notice_version": lodestar_api::legal::NOTICE_VERSION,
        });
        let resp = app
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/setup",
                None,
                Body::from(setup.to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let cookie = resp.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        assert_eq!(cache(Some(cookie)).await, (StatusCode::OK, none));
        drop(app);
        pipeline.stop().await.unwrap();
    }

    /// Every path answers only requests that name a host this server
    /// answers to; the rest get 421, as JSON under `/api/` and as text
    /// elsewhere.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn requests_must_name_an_allowed_host() {
        let (_dir, app, _auth, pipeline) = app().await;
        let allowed = lodestar_api::extract::AllowedHosts::new(&["lodestar.example.com"]).unwrap();
        let app = answer_hosts(app, Arc::new(allowed));
        let send = |method: &str, path: &str, host: Option<&str>| {
            let mut req = request(method, path, None, Body::from("{}"));
            if let Some(h) = host {
                req.headers_mut().insert(header::HOST, h.parse().unwrap());
                req.headers_mut()
                    .insert(header::ORIGIN, format!("http://{h}").parse().unwrap());
            }
            app.clone().oneshot(req)
        };
        let paths = [
            ("GET", "/api/v1/auth"),
            ("POST", "/api/v1/login"),
            ("GET", "/api/v1/openapi.json"),
            ("GET", "/api/status"),
            ("GET", "/metrics"),
            ("GET", "/healthz"),
            ("GET", "/status"),
            ("GET", "/"),
            ("GET", "/search"),
        ];
        for host in [
            "elsewhere.example:8090",
            "elsewhere.example",
            "tower.example.com",
        ] {
            for (method, path) in paths {
                let resp = send(method, path, Some(host)).await.unwrap();
                assert_eq!(
                    resp.status(),
                    StatusCode::MISDIRECTED_REQUEST,
                    "{host} {path}"
                );
                let kind = resp.headers()[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .to_owned();
                let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
                    .await
                    .unwrap();
                let body = String::from_utf8(body.to_vec()).unwrap();
                assert!(body.contains("http.allowed_hosts"), "{body}");
                assert!(body.contains("LODESTAR_HTTP_ALLOWED_HOSTS"), "{body}");
                assert!(body.contains("IP"), "{body}");
                if path.starts_with("/api/") {
                    assert!(kind.starts_with("application/json"), "{path}: {kind}");
                    let v: Value = serde_json::from_str(&body).unwrap();
                    assert_eq!(v["error"]["code"], "host_not_allowed", "{body}");
                } else {
                    assert!(kind.starts_with("text/plain"), "{path}: {kind}");
                }
            }
        }
        for host in [
            Some("192.168.1.20:8090"),
            Some("[::1]:8090"),
            Some("localhost:8090"),
            Some("tower:8090"),
            Some("tower.local"),
            Some("LODESTAR.example.com"),
            None,
        ] {
            for (method, path) in paths {
                let resp = send(method, path, host).await.unwrap();
                assert_ne!(
                    resp.status(),
                    StatusCode::MISDIRECTED_REQUEST,
                    "{host:?} {path}"
                );
            }
            let health = send("GET", "/healthz", host).await.unwrap();
            assert_eq!(health.status(), StatusCode::OK, "{host:?}");
        }
        drop(app);
        pipeline.stop().await.unwrap();
    }
}
