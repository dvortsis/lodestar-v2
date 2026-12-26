//! One store, two readings: the Insights overview's stage strip (and the
//! KPIs and funnel beside it) against each stage page, for the same range,
//! through the router over a real store.
//!
//! X-insights-story-stages reconciled these pairs by reading the server's
//! sums (its decisions file, "Stage KPIs against the overview"); this test
//! seeds one store and checks them. The seed puts a discovery cohort across
//! the start of every range: the cohort's hour is before the range and
//! some of its fetches, stores and newly searchable torrents are inside
//! it. So the pairs on the same time base must agree, and the cohort
//! funnel must differ from the event-time pages where the decisions file
//! says it does, and agree with them once the range holds every cohort
//! and every event (`range=all`).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use lodestar_api::insights::{InsightsSource, OverviewCache};
use lodestar_api::ops::{
    BoxFuture, CrawlerRuntime, ExternalAddress, FetchStatus, NetworkCheck, OpsApi, OpsError,
    PortMapping, ReachReason, Source, SourcePatch, StatsResponse,
};
use lodestar_api::testing::router;
use lodestar_api::{AdultVisibility, ApiState, Auth};
use lodestar_store::{CohortCount, Counter, SourceId, Store, StoreConfig, WriteBatch};
use serde_json::{Value, json};
use tower::ServiceExt;

/// 2027-01-15 08:30 UTC: "now", half past hour `NOW_H`.
const NOW_H: i64 = 500_000;
const NOW: i64 = NOW_H * 3600 + 1800;
/// What the process's snapshot says is searchable now.
const SEARCHABLE_NOW: u64 = 1234;

/// Cohort stages (`insights::codes`).
const HARVESTED: u8 = 1;
const PEER_FOUND: u8 = 2;
const FETCHED: u8 = 3;
const STORED_STAGE: u8 = 4;
const SEARCHABLE_STAGE: u8 = 5;
const LOST: u8 = 6;
/// Loss reasons.
const NO_PEERS: u8 = 1;
const TIMED_OUT: u8 = 2;
/// Metrics (`insights::codes::metric`).
const STORED: u32 = 4;
const SEARCHES: u32 = 8;
const NEWLY_SEARCHABLE: u32 = 10;
const FUNNEL_EVENTS: u32 = 14;
/// `NEWLY_SEARCHABLE`'s dim (a content type: movie) and keys.
const MOVIE: u32 = 0;
const CRAWLED: i64 = 0;
const IMPORTED: i64 = 1;
/// `SEARCHES`' keys (outcome).
const WITH_RESULTS: i64 = 0;
const NO_RESULTS: i64 = 1;
const FAILED: i64 = 2;

/// The first hour of each range at `NOW` (`insights::window`): 24 hours
/// and 7 days end with the current hour; 30 days are whole UTC days, the
/// current one last.
const FROM_24H: i64 = NOW_H + 1 - 24;
const FROM_7D: i64 = NOW_H + 1 - 7 * 24;
const FROM_30D: i64 = (NOW_H / 24 + 1) * 24 - 30 * 24;

#[derive(Debug)]
struct FakeOps;

impl OpsApi for FakeOps {
    fn crawler(&self) -> CrawlerRuntime {
        CrawlerRuntime {
            since: 0,
            dht: None,
            fetch: FetchStatus {
                in_flight: 0,
                lookups: 0,
                queued: 0,
            },
        }
    }
    fn sync_crawler(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn stats(&self) -> BoxFuture<'_, StatsResponse> {
        Box::pin(async {
            StatsResponse {
                data_bytes: None,
                dht_enabled: true,
                disk_free_bytes: None,
                fetched_per_hour: None,
                harvested_per_hour: None,
                index_lag_s: Some(0),
                paused: false,
                queue_depth: 0,
                sampling_blocked: None,
                searchable_torrents: Some(SEARCHABLE_NOW),
                stored_torrents: Some(0),
                updated_at: NOW,
                uptime_s: 0,
            }
        })
    }
    fn sources(&self) -> BoxFuture<'_, Result<Vec<Source>, OpsError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn patch_source(
        &self,
        _: u8,
        _: SourcePatch,
        _: bool,
    ) -> BoxFuture<'_, Result<Source, OpsError>> {
        Box::pin(async { Err(OpsError::UnknownSource) })
    }
    fn patch_source_credentials(
        &self,
        _: u8,
        _: Vec<(String, Option<lodestar_api::ops::Secret>)>,
        _: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<Source, OpsError>> {
        Box::pin(async { Err(OpsError::UnknownSource) })
    }
    fn network(&self) -> NetworkCheck {
        NetworkCheck {
            checked_at: 0,
            external: ExternalAddress {
                agreeing: 0,
                ip: None,
                port: None,
                voters: 0,
            },
            inbound_queries: None,
            mapping: PortMapping::Unavailable,
            measured_s: 0,
            min_window_s: 120,
            reachable: None,
            reason: ReachReason::DhtOff,
            unsolicited_queries: None,
            unsolicited_sources: None,
            window_s: 600,
            window_started_at: None,
        }
    }
    fn restart_network_check(&self) -> Result<NetworkCheck, OpsError> {
        Err(OpsError::Internal("not here".into()))
    }
}

#[derive(Debug, Default)]
struct FakeSource {
    recorded: AtomicI64,
    cache: OverviewCache,
}

impl InsightsSource for FakeSource {
    fn last_flush(&self) -> Option<i64> {
        Some(NOW - 3)
    }
    fn started_at(&self) -> i64 {
        NOW - 86_400
    }
    fn last_recorded(&self) -> i64 {
        self.recorded.load(Ordering::Relaxed)
    }
    fn imported(&self) -> Option<u64> {
        Some(0)
    }
    fn cache(&self) -> &OverviewCache {
        &self.cache
    }
    fn now(&self) -> i64 {
        NOW
    }
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    source: Arc<FakeSource>,
    db: PathBuf,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    drop(Store::open(&db, StoreConfig::default()).unwrap());
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let source = Arc::new(FakeSource::default());
    let state = ApiState {
        auth: auth.clone(),
        index: None,
        reader: Arc::new(Mutex::new(reader)),
        filters: None,
        settings: None,
        ops: Some(Arc::new(FakeOps) as Arc<dyn OpsApi>),
        adult: AdultVisibility::follow(|| false),
        insights: Some(source.clone() as Arc<dyn InsightsSource>),
        user_data: None,
        hot: None,
        events: None,
    };
    let app = Router::new().nest("/api/v1", router(state));
    Fixture {
        app,
        auth,
        source,
        db,
        _dir: dir,
    }
}

impl Fixture {
    fn write(&self, cohorts: &[CohortCount], counters: &[Counter]) {
        Store::open(&self.db, StoreConfig::default())
            .unwrap()
            .write(&WriteBatch {
                cohorts,
                counters,
                ..WriteBatch::default()
            })
            .unwrap();
        self.source.recorded.fetch_add(1, Ordering::Relaxed);
    }

    async fn send(&self, mut req: Request<Body>) -> axum::response::Response {
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
        self.app.clone().oneshot(req).await.unwrap()
    }

    async fn session(&self) -> String {
        let token = self.auth.setup_token().unwrap();
        let req = Request::post("/api/v1/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "token": token, "password": "correct horse battery",
                        "notice_version": lodestar_api::legal::NOTICE_VERSION })
                .to_string(),
            ))
            .unwrap();
        let resp = self.send(req).await;
        let cookie = resp.headers()[header::SET_COOKIE].to_str().unwrap();
        cookie.split(';').next().unwrap().to_string()
    }

    async fn get(&self, cookie: &str, uri: &str) -> Value {
        let req = Request::get(format!("/api/v1{uri}"))
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap();
        let resp = self.send(req).await;
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), 16 << 20)
            .await
            .unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert_eq!(status, 200, "{uri}: {body}");
        serde_json::from_str(&body).unwrap()
    }
}

fn cohort(hour: i64, stage: u8, reason: u8, count: i64) -> CohortCount {
    CohortCount {
        cohort: hour,
        source: SourceId::new(0).unwrap(),
        stage,
        reason,
        count,
    }
}

fn counter(hour: i64, metric: u32, dim: u32, key: i64, value: i64) -> Counter {
    Counter {
        hour,
        metric,
        dim,
        key,
        value,
    }
}

/// One discovery cohort and what happened to it by event time. Every
/// fetch, store and newly searchable torrent the cohort counts is also
/// counted once by event time, at the cohort's hour or `late` hours later,
/// so over a range holding both the two time bases sum the same.
struct Story {
    hour: i64,
    late: i64,
    harvested: i64,
    peer_found: i64,
    lost: [(u8, i64); 1],
    /// (at the cohort's hour, `late` hours later).
    fetched: (i64, i64),
    stored: (i64, i64),
    searchable: (i64, i64),
}

impl Story {
    fn cohorts(&self) -> Vec<CohortCount> {
        let h = self.hour;
        let mut out = vec![
            cohort(h, HARVESTED, 0, self.harvested),
            cohort(h, PEER_FOUND, 0, self.peer_found),
            cohort(h, FETCHED, 0, self.fetched.0 + self.fetched.1),
            cohort(h, STORED_STAGE, 0, self.stored.0 + self.stored.1),
            cohort(
                h,
                SEARCHABLE_STAGE,
                0,
                self.searchable.0 + self.searchable.1,
            ),
        ];
        out.extend(self.lost.iter().map(|&(r, n)| cohort(h, LOST, r, n)));
        out
    }

    fn counters(&self) -> Vec<Counter> {
        let mut out = Vec::new();
        for (at, (fetched, stored, newly)) in [
            (
                self.hour,
                (self.fetched.0, self.stored.0, self.searchable.0),
            ),
            (
                self.hour + self.late,
                (self.fetched.1, self.stored.1, self.searchable.1),
            ),
        ] {
            out.extend([
                counter(at, FUNNEL_EVENTS, u32::from(FETCHED), 0, fetched),
                counter(at, STORED, 0, 0, stored),
                counter(at, NEWLY_SEARCHABLE, MOVIE, CRAWLED, newly),
            ]);
        }
        for &(r, n) in &self.lost {
            out.push(counter(
                self.hour,
                FUNNEL_EVENTS,
                u32::from(LOST),
                i64::from(r),
                n,
            ));
        }
        out.retain(|c| c.value != 0);
        out
    }
}

/// Five cohorts: one straddling the start of each range (24 h, 7 d,
/// 30 d), one inside 24 h and one in the current hour, both still in
/// progress.
fn stories() -> [Story; 5] {
    [
        // Before 24 h, inside 7 d; some of it reached the last 24 hours.
        Story {
            hour: FROM_24H - 7,
            late: 10,
            harvested: 10,
            peer_found: 8,
            lost: [(NO_PEERS, 5)],
            fetched: (4, 2),
            stored: (3, 2),
            searchable: (3, 2),
        },
        // Inside 24 h, 3 still in progress.
        Story {
            hour: NOW_H - 5,
            late: 1,
            harvested: 7,
            peer_found: 6,
            lost: [(TIMED_OUT, 1)],
            fetched: (1, 3),
            stored: (0, 3),
            searchable: (0, 2),
        },
        // The current hour, the last bucket of every range.
        Story {
            hour: NOW_H,
            late: 0,
            harvested: 2,
            peer_found: 2,
            lost: [(TIMED_OUT, 1)],
            fetched: (1, 0),
            stored: (0, 0),
            searchable: (0, 0),
        },
        // Before 7 d, inside 30 d.
        Story {
            hour: FROM_7D - 10,
            late: 20,
            harvested: 5,
            peer_found: 4,
            lost: [(NO_PEERS, 3)],
            fetched: (2, 1),
            stored: (1, 1),
            searchable: (1, 1),
        },
        // Before 30 d.
        Story {
            hour: FROM_30D - 5,
            late: 8,
            harvested: 6,
            peer_found: 5,
            lost: [(NO_PEERS, 2)],
            fetched: (3, 1),
            stored: (2, 2),
            searchable: (2, 2),
        },
    ]
}

/// Searches by event time; one failed (it still counts as a search).
fn searches() -> Vec<Counter> {
    vec![
        counter(NOW_H - 3, SEARCHES, 0, WITH_RESULTS, 5),
        counter(NOW_H - 3, SEARCHES, 0, NO_RESULTS, 1),
        counter(FROM_24H - 7, SEARCHES, 0, WITH_RESULTS, 3),
        counter(FROM_7D + 10, SEARCHES, 0, FAILED, 1),
        counter(FROM_30D + 3, SEARCHES, 0, WITH_RESULTS, 2),
    ]
}

/// An imported torrent made searchable inside 24 h: crawled-only counts
/// leave it out on both sides.
fn imports() -> Vec<Counter> {
    vec![counter(NOW_H - 4, NEWLY_SEARCHABLE, MOVIE, IMPORTED, 1)]
}

/// The independent count: what the seed holds in `[from_h, to_h)`.
struct Expected {
    /// By discovery cohort.
    harvested: u64,
    cohort_fetched: u64,
    cohort_stored: u64,
    cohort_searchable: u64,
    /// By event time.
    fetched: u64,
    stored: u64,
    new_searchable: u64,
    searches: u64,
}

fn expected(range: &Value) -> Expected {
    let from_h = range["from"].as_i64().unwrap() / 3600;
    let to_h = range["to"].as_i64().unwrap() / 3600;
    let inside = |h: i64| (from_h..to_h).contains(&h);
    let cohorts: Vec<CohortCount> = stories().iter().flat_map(Story::cohorts).collect();
    let mut counters: Vec<Counter> = stories().iter().flat_map(Story::counters).collect();
    counters.extend(searches());
    counters.extend(imports());
    let by_cohort = |stage: u8| -> u64 {
        cohorts
            .iter()
            .filter(|c| c.stage == stage && inside(c.cohort))
            .map(|c| c.count as u64)
            .sum()
    };
    let by_event = |keep: &dyn Fn(&Counter) -> bool| -> u64 {
        counters
            .iter()
            .filter(|c| inside(c.hour) && keep(c))
            .map(|c| c.value as u64)
            .sum()
    };
    Expected {
        harvested: by_cohort(HARVESTED),
        cohort_fetched: by_cohort(FETCHED),
        cohort_stored: by_cohort(STORED_STAGE),
        cohort_searchable: by_cohort(SEARCHABLE_STAGE),
        fetched: by_event(&|c| c.metric == FUNNEL_EVENTS && c.dim == u32::from(FETCHED)),
        stored: by_event(&|c| c.metric == STORED),
        new_searchable: by_event(&|c| c.metric == NEWLY_SEARCHABLE && c.key == CRAWLED),
        searches: by_event(&|c| c.metric == SEARCHES),
    }
}

/// Each range's window and previous window, in hours, as `insights::window`
/// normalizes them at `NOW`, worked out apart from the server: `all` starts
/// on the UTC day of the oldest cohort and has no previous period.
fn windows(range: &str) -> ((i64, i64), Option<(i64, i64)>) {
    let today_end = (NOW_H / 24 + 1) * 24;
    let span = |from: i64, to: i64| ((from, to), Some((2 * from - to, from)));
    match range {
        "24h" => span(FROM_24H, NOW_H + 1),
        "7d" => span(FROM_7D, NOW_H + 1),
        "30d" => span(FROM_30D, today_end),
        "all" => (((FROM_30D - 5).div_euclid(24) * 24, today_end), None),
        _ => unreachable!("{range}"),
    }
}

fn hours(range: &Value) -> Option<(i64, i64)> {
    Some((range["from"].as_i64()? / 3600, range["to"].as_i64()? / 3600))
}

/// The seed's cohorts in `range`, by the range's bucket: (bucket start in
/// unix seconds, [harvested, fetched, stored, searchable]).
fn funnel_by_bucket(range: &Value) -> Vec<(i64, [i64; 4])> {
    let (from_h, to_h) = hours(range).unwrap();
    let grain = if range["bucket"] == "day" { 24 } else { 1 };
    let mut out: std::collections::BTreeMap<i64, [i64; 4]> = Default::default();
    for c in stories().iter().flat_map(Story::cohorts) {
        if !(from_h..to_h).contains(&c.cohort) {
            continue;
        }
        let slot = match c.stage {
            HARVESTED => 0,
            FETCHED => 1,
            STORED_STAGE => 2,
            SEARCHABLE_STAGE => 3,
            _ => continue,
        };
        out.entry(c.cohort.div_euclid(grain) * grain * 3600)
            .or_default()[slot] += c.count;
    }
    out.into_iter().collect()
}

/// One range's overview and its five stage pages, with Compare on.
struct Readings {
    overview: Value,
    discover: Value,
    fetch: Value,
    understand: Value,
    index: Value,
    serve: Value,
}

async fn read(f: &Fixture, cookie: &str, range: &str) -> Readings {
    let page = |p: &'static str| {
        let uri = format!("/insights/{p}?range={range}&compare=1");
        async move { f.get(cookie, &uri).await }
    };
    Readings {
        overview: page("overview").await,
        discover: page("discover").await,
        fetch: page("fetch").await,
        understand: page("understand").await,
        index: page("index").await,
        serve: page("serve").await,
    }
}

/// The pairs `docs/metrics.md` says count the same thing, on the same time
/// base, for one period: the overview's `strip`/`kpi` against each page's
/// `kpi`. `what` names the range and period in failures.
fn same_time_base(
    what: &str,
    strip: &Value,
    kpi: &Value,
    r: [&Value; 5],
    e: &Expected,
) -> Result<(), String> {
    let [discover, fetch, understand, index, serve] = r;
    let pairs: [(&str, &Value, &Value, Value); 6] = [
        // Discover: first harvests by discovery cohort on both sides (the
        // page's Harvested tile says "By first harvest", the strip's label).
        (
            "strip discover / discover harvested",
            &strip["discover"],
            &discover["harvested"],
            json!(e.harvested),
        ),
        // Fetch: fetched by event time on both sides.
        (
            "strip fetch / fetch fetched",
            &strip["fetch"],
            &fetch["fetched"],
            json!(e.fetched),
        ),
        // Understand: the stored metric summed over the range.
        (
            "strip understand / understand stored",
            &strip["understand"],
            &understand["stored"],
            json!(e.stored),
        ),
        // Newly searchable, crawled only, by event time: the overview's KPI,
        // Index's and Understand's.
        (
            "kpi new_searchable / index new_searchable",
            &kpi["new_searchable"],
            &index["new_searchable"],
            json!(e.new_searchable),
        ),
        (
            "kpi new_searchable / understand newly_searchable",
            &kpi["new_searchable"],
            &understand["newly_searchable"],
            json!(e.new_searchable),
        ),
        // Serve: searches answered, failed ones included, by event time.
        // The decisions file has this pair "not comparable yet" because
        // the strip was null until the search counters were read; it reads
        // them now (`stages.serve` is `serve`'s `searches`), so it's checked.
        (
            "strip serve / serve searches",
            &strip["serve"],
            &serve["searches"],
            json!(e.searches),
        ),
    ];
    for (name, overview, page, want) in pairs {
        if overview != page || *page != want {
            return Err(format!(
                "{what}: {name}: overview {overview}, page {page}, seed {want}"
            ));
        }
    }
    Ok(())
}

/// Every pair for one range: the current period, the previous one, and
/// the snapshot and funnel the overview shares with the pages.
fn reconcile(range: &str, r: &Readings) -> Result<(), String> {
    let o = &r.overview;
    // Each page's KPIs, for the current period or the previous one.
    let kpis = |previous: bool| -> [&Value; 5] {
        [&r.discover, &r.fetch, &r.understand, &r.index, &r.serve].map(|v| {
            if previous {
                &v["previous"]["kpi"]
            } else {
                &v["kpi"]
            }
        })
    };
    // The overview's range and previous range are the ones each range
    // names (so a normalization bug the pages share is caught too), and
    // Compare gives a previous period on every range but `all`.
    let (want, want_previous) = windows(range);
    let got = (hours(&o["range"]), hours(&o["previous"]["range"]));
    if got != (Some(want), want_previous) {
        return Err(format!(
            "{range}: overview range {got:?}, expected {:?}",
            (Some(want), want_previous)
        ));
    }
    // Every page reads the overview's range, normalized the same way.
    for (name, page) in [
        ("discover", &r.discover),
        ("fetch", &r.fetch),
        ("understand", &r.understand),
        ("index", &r.index),
        ("serve", &r.serve),
    ] {
        // A page has a previous period exactly when the overview has one.
        if o["previous"].is_null() != page["previous"].is_null() {
            return Err(format!(
                "{range}: {name}'s previous period isn't the overview's"
            ));
        }
        for at in ["range", "previous"] {
            let (want, got) = match at {
                "range" => (&o["range"], &page["range"]),
                _ => (&o["previous"]["range"], &page["previous"]["range"]),
            };
            if want != got {
                return Err(format!(
                    "{range}: {name}'s {at} range {got}, overview's {want}"
                ));
            }
        }
    }
    let now = expected(&o["range"]);
    same_time_base(range, &o["stages"], &o["kpi"], kpis(false), &now)?;
    if !o["previous"].is_null() {
        let then = expected(&o["previous"]["range"]);
        same_time_base(
            &format!("{range} previous"),
            &o["previous"]["stages"],
            &o["previous"]["kpi"],
            kpis(true),
            &then,
        )?;
    }
    // Index: one snapshot, searchable now, on the strip, the KPI and the
    // page.
    let searchable = json!(SEARCHABLE_NOW);
    for (name, v) in [
        ("strip index", &o["stages"]["index"]),
        ("kpi searchable", &o["kpi"]["searchable"]),
        ("index searchable", &r.index["kpi"]["searchable"]),
    ] {
        if *v != searchable {
            return Err(format!("{range}: {name} {v}, the snapshot {searchable}"));
        }
    }
    // The cohort funnel: Fetch's page reads it as the overview does, so
    // both are the same, cohort by cohort.
    for key in ["funnel", "funnel_total"] {
        if o[key] != r.fetch[key] {
            return Err(format!("{range}: Fetch's {key} isn't the overview's"));
        }
    }
    let funnel = &o["funnel_total"]["stages"];
    for (name, got, want) in [
        ("harvested", &funnel["harvested"], now.harvested),
        ("fetched", &funnel["fetched"], now.cohort_fetched),
        ("stored", &funnel["stored"], now.cohort_stored),
        ("searchable", &funnel["searchable"], now.cohort_searchable),
    ] {
        if *got != json!(want) {
            return Err(format!("{range}: funnel {name} {got}, seed {want}"));
        }
    }
    // And cohort by cohort, at the range's bucket.
    let listed: Vec<(i64, [i64; 4])> = o["funnel"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            let n = |k: &str| f["stages"][k].as_i64().unwrap();
            (
                f["cohort"].as_i64().unwrap(),
                [n("harvested"), n("fetched"), n("stored"), n("searchable")],
            )
        })
        .collect();
    let seeded = funnel_by_bucket(&o["range"]);
    if listed != seeded {
        return Err(format!("{range}: funnel {listed:?}, seed {seeded:?}"));
    }
    Ok(())
}

/// The strip and every stage page agree on each pair counted on the same
/// time base, for the current period and the previous one (Compare; `all`
/// has none), at hourly (24 h, 7 d) and daily (30 d, all) buckets. The
/// funnel differs from the event-time pages as the decisions file says,
/// and only by time base: it agrees with them once the range holds every
/// cohort and event.
#[tokio::test]
async fn the_strip_and_the_stage_pages_agree() {
    let f = fixture();
    let cohorts: Vec<CohortCount> = stories().iter().flat_map(Story::cohorts).collect();
    let mut counters: Vec<Counter> = stories().iter().flat_map(Story::counters).collect();
    counters.extend(searches());
    counters.extend(imports());
    f.write(&cohorts, &counters);
    let cookie = f.session().await;

    for range in ["24h", "7d", "30d", "all"] {
        let r = read(&f, &cookie, range).await;
        reconcile(range, &r).unwrap();
        let o = &r.overview;
        let e = expected(&o["range"]);
        let funnel = &o["funnel_total"]["stages"];
        // Funnel stage counts against the stage pages: "differ by time
        // base: the funnel counts a discovery cohort, the stage pages count
        // events in the range. They are not expected to match." Each range
        // starts after a cohort some of whose fetches, stores and newly
        // searchable torrents fall inside it, so they differ here, except
        // over everything, where both bases hold the same counts.
        let differ = range != "all";
        for (name, cohort_count, event_count) in [
            (
                "fetched / fetch",
                &funnel["fetched"],
                &r.fetch["kpi"]["fetched"],
            ),
            (
                "stored / understand",
                &funnel["stored"],
                &r.understand["kpi"]["stored"],
            ),
            (
                "searchable / index new_searchable",
                &funnel["searchable"],
                &r.index["kpi"]["new_searchable"],
            ),
        ] {
            assert_eq!(
                cohort_count != event_count,
                differ,
                "{range}: funnel {name}: cohort {cohort_count}, event time {event_count}"
            );
        }
        // Discover's harvested is the one stage count on the cohort basis
        // on both sides: it equals the funnel's harvested.
        assert_eq!(
            r.discover["kpi"]["harvested"], funnel["harvested"],
            "{range}"
        );
        assert_eq!(
            e.harvested,
            funnel["harvested"].as_u64().unwrap(),
            "{range}"
        );
    }

    // The last 24 hours, by hand, so the seed's own sums are checked too:
    // two cohorts inside (9 harvested, 5 fetched, 3 stored, 2
    // searchable); by event time, the earlier cohort's late 2 fetches, 2
    // stores and 2 newly searchable on top of these two's 5, 3 and 2; 6
    // searches.
    let r = read(&f, &cookie, "24h").await;
    let o = &r.overview;
    assert_eq!(o["stages"]["discover"], 9);
    assert_eq!(r.discover["kpi"]["harvested"], 9);
    assert_eq!(o["funnel_total"]["stages"]["fetched"], 5);
    assert_eq!(o["funnel_total"]["stages"]["stored"], 3);
    assert_eq!(o["funnel_total"]["stages"]["searchable"], 2);
    assert_eq!(o["stages"]["fetch"], 7);
    assert_eq!(r.fetch["kpi"]["fetched"], 7);
    assert_eq!(o["stages"]["understand"], 5);
    assert_eq!(r.understand["kpi"]["stored"], 5);
    assert_eq!(o["kpi"]["new_searchable"], 4);
    assert_eq!(r.index["kpi"]["new_searchable"], 4);
    assert_eq!(o["kpi"]["new_searchable_imported"], 1);
    assert_eq!(r.index["kpi"]["new_searchable_imported"], 1);
    assert_eq!(o["stages"]["serve"], 6);
    assert_eq!(r.serve["kpi"]["searches"], 6);
    // The previous 24 hours hold the earlier cohort and 3 searches.
    assert_eq!(o["previous"]["stages"]["discover"], 10);
    assert_eq!(r.discover["previous"]["kpi"]["harvested"], 10);
    assert_eq!(o["previous"]["stages"]["fetch"], 4);
    assert_eq!(o["previous"]["stages"]["serve"], 3);
}

/// The check itself: a page that disagrees with the strip fails, and the
/// failure names the pair.
#[test]
fn the_check_names_a_mismatch() {
    let range = json!({ "from": FROM_24H * 3600, "to": (NOW_H + 1) * 3600 });
    let e = expected(&range);
    let strip = json!({ "discover": e.harvested, "fetch": e.fetched,
                        "understand": e.stored, "serve": e.searches });
    let kpi = json!({ "new_searchable": e.new_searchable });
    let discover = json!({ "harvested": e.harvested });
    let fetch = json!({ "fetched": e.fetched });
    let understand = json!({ "stored": e.stored, "newly_searchable": e.new_searchable });
    let index = json!({ "new_searchable": e.new_searchable });
    let serve = json!({ "searches": e.searches });
    let pages = [&discover, &fetch, &understand, &index, &serve];
    same_time_base("24h", &strip, &kpi, pages, &e).unwrap();
    let off = json!({ "fetched": e.fetched + 2 });
    let err = same_time_base(
        "24h",
        &strip,
        &kpi,
        [&discover, &off, &understand, &index, &serve],
        &e,
    )
    .unwrap_err();
    assert!(err.contains("strip fetch / fetch fetched"), "{err}");
}
