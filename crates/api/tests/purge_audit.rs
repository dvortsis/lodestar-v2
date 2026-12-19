//! M8-PURGE, part 1: the purge audit's executable half for the source
//! kinds (architecture §18.1, §18.9; owner decisions §2.16, §2.17, §2.21).
//! `docs/gates/v1/audits/purge.md` maps each row of the audit to a test
//! here or to the existing test that already proves it.
//!
//! **One store, every surface.** The fixture is one store file, written
//! by one connection that the purge job, the user-data routes and the
//! search indexer share, and read by the routes through a reader of
//! their own, as the server runs them. It holds one source of each kind
//! (the DHT, a feed, an importer, an Account source and an External
//! enrichment service), each with items only it found, an item it shares
//! with the others, its claims, its plugin state, a queued key, its
//! settings, consent record and credentials, and the user's own records
//! (an alert, a collection entry, a mark) on the items it alone found.
//!
//! **The real purge job.** `POST /sources/{id}/purge` runs through the
//! router, as the dialog starts it: the job, its password check and its
//! progress are the API's own. The running process (`OpsApi`) is a fake
//! whose purge calls are the store's own (`begin_source_purge`,
//! `purge_source`, `finish_source_purge`), on the shared connection. The
//! binary's `Ops` wiring of the same calls, and the pipeline's stop of the
//! source, are tested in `crates/lodestar/src/ops/tests.rs`
//! (`the_purge_preview_counts_what_the_purge_removes`) and
//! `crates/pipeline/tests/control.rs`
//! (`a_purge_stops_the_source_survives_a_crash_and_finishes_when_run_again`).
//!
//! **What "reachable" means.** Every item has a marker word no other item
//! has. Before a purge, each test shows the marker it checks is served (so
//! its absence after is meaningful), then that no surface serves it after:
//! session search, detail and files, an API key's search and detail,
//! Torznab, export, the saved-search feed and the alerts list. The index
//! is caught up after the purge with the same indexer, as the server's
//! indexer would; the routes are checked before it catches up as well.
//!
//! Every wait is a condition polled with a deadline (no fixed sleeps).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use lodestar_api::dto::jobs::PurgePreview;
use lodestar_api::ops::{
    BoxFuture, CrawlerRuntime, ExternalAddress, FetchStatus, NetworkCheck, OpsApi, OpsError,
    PortMapping, ReachReason, Secret, Source, SourcePatch, StatsResponse,
};
use lodestar_api::{ApiState, Auth, router};
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_search::{Indexer, SearchIndex};
use lodestar_store::claims::{Claims, Details, ExternalId};
use lodestar_store::import::{
    BatchCommitted, Completeness, Decision, ImportBatch, ImportRecord, ImportTorrent, NewImportJob,
    Phase, Privacy, Verification,
};
use lodestar_store::unverified::{Network, NewUnverified, PurgeCursor, PurgeStep};
use lodestar_store::{
    NewTorrent, QueuedKey, SavedSearchInput, SearchHits, SourceId, SourceSetting, SourceState,
    Store, StoreConfig, flags,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";
const T: i64 = 1_700_000_000;
/// The surfaces [`Fixture::surfaces`] asks about one word and one hash:
/// session search, export, alerts and collection; a key's search; the
/// detail and files to each; Torznab; the feed.
const SURFACES: usize = 11;
/// How long a purge job may take before a test fails.
const DEADLINE: Duration = Duration::from_secs(30);

/// The sources, in registration order (their ids).
const DHT: u8 = 0;
const FEED: u8 = 1;
const IMPORTER: u8 = 2;
const ACCOUNT: u8 = 3;
const EXTERNAL: u8 = 4;
const PLUGINS: [&str; 5] = ["dht", "nyaa", "magnetico", "prowlarr", "tmdb"];

/// Marker words: each names one item or record and appears nowhere else.
mod mark {
    /// Torrents, by who found them.
    pub const DHT_ONLY: &str = "Qxadht";
    pub const FEED_ONLY: &str = "Qxbfeed";
    pub const SHARED: &str = "Qxcshared";
    pub const ACCOUNT_ONLY: &str = "Qxdaccount";
    pub const IMPORT_ONLY: &str = "Qxeimport";
    /// Claims on the shared torrent, by source.
    pub const FEED_CLAIM: &str = "Qxfeedclaim";
    pub const ACCOUNT_CLAIM: &str = "Qxaccountclaim";
    pub const EXTERNAL_TITLE: &str = "Qxexternaltitle";
    /// An unverified item only the feed reported, by its claimed name.
    pub const FEED_UNVERIFIED: &str = "Qxunverified";
    /// Records the source itself owns.
    pub const STATE: &[u8] = b"Qxstatevalue";
    pub const SECRET: &[u8] = b"Qxsecretvalue";
    /// A source's consent record names it.
    pub fn consent(plugin: &str) -> String {
        format!("Qxconsentrecord{plugin}")
    }
    pub const CONFIG: &str = "{\"q\":\"Qxconfigvalue\"}";
}

static NEXT_IP: AtomicU32 = AtomicU32::new(1);

fn fresh_ip() -> SocketAddr {
    let n = NEXT_IP.fetch_add(1, Ordering::Relaxed);
    SocketAddr::from(([10, 61, (n >> 8) as u8, n as u8], 40000))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The running process, as far as these routes ask, over the shared
/// store: its sources are the store's rows, and its purge is the store's.
#[derive(Debug)]
struct StoreOps {
    store: Arc<Mutex<Store>>,
    /// What the job's steps removed, summed, to hold against the preview.
    purged: Mutex<PurgeStep>,
}

impl StoreOps {
    fn source(&self, id: u8) -> Source {
        let rows = self.store.lock().unwrap().sources().unwrap();
        let row = rows.iter().find(|r| r.id.get() == id).unwrap();
        let state = match row.state {
            SourceState::Enabled => "enabled",
            SourceState::Paused => "paused",
            SourceState::Disabled => "disabled",
            SourceState::Purged => "purged",
        };
        let (kind, consent) = match id {
            FEED => ("discovery", "external"),
            IMPORTER => ("importer", "none"),
            ACCOUNT => ("discovery", "account"),
            EXTERNAL => ("enrichment", "external"),
            _ => ("discovery", "none"),
        };
        serde_json::from_value(json!({
            "agents": { "count": 1, "enforced": false, "max": 1 },
            "consent": consent,
            "consent_required": false,
            "consent_version": "",
            "credentials": [],
            "editable": [],
            "egress": {
                "live": { "counts": { "answered": 0, "kill_switch_aborts": 0,
                    "kill_switch_refusals": 0, "policy_refusals": 0,
                    "transport_failures": 0, "trips": 0 },
                    "notice": null, "reason": null, "state": "direct" },
                "setting": { "route": "direct" },
                "warnings": []
            },
            "enabled": state == "enabled",
            "endpoints": [],
            "finds_private": id == ACCOUNT,
            "health": { "harvested_24h": 0, "last_error": null, "last_run": null,
                "running": false, "stored_24h": 0, "unverified": 0 },
            "id": id,
            "kinds": [kind],
            "name": row.plugin,
            "needs": null,
            "networks": ["bt"],
            "not_yet_editable": [],
            "password_required": false,
            "plugin": row.plugin,
            "priority": "normal",
            "purge_pending": false,
            "restart_required": false,
            "risk": "low",
            "schedule": { "default": [], "enforced": false, "windows": [] },
            "state": state,
            "version": "1"
        }))
        .unwrap()
    }

    fn id(id: u8) -> Result<SourceId, OpsError> {
        SourceId::new(id).ok_or(OpsError::UnknownSource)
    }
}

impl OpsApi for StoreOps {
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
        unreachable!("not these routes")
    }

    fn sources(&self) -> BoxFuture<'_, Result<Vec<Source>, OpsError>> {
        Box::pin(async {
            let ids: Vec<u8> = self
                .store
                .lock()
                .unwrap()
                .sources()
                .unwrap()
                .iter()
                .map(|r| r.id.get())
                .collect();
            Ok(ids.into_iter().map(|id| self.source(id)).collect())
        })
    }

    fn patch_source(
        &self,
        _: u8,
        _: SourcePatch,
        _: bool,
    ) -> BoxFuture<'_, Result<Source, OpsError>> {
        unreachable!("not these routes")
    }

    fn patch_source_credentials(
        &self,
        _: u8,
        _: Vec<(String, Option<Secret>)>,
    ) -> BoxFuture<'_, Result<Source, OpsError>> {
        unreachable!("not these routes")
    }

    fn begin_purge(
        &self,
        id: u8,
        confirmed: bool,
    ) -> BoxFuture<'_, Result<(String, u64), OpsError>> {
        Box::pin(async move {
            assert!(confirmed, "the route checked the password");
            self.store
                .lock()
                .unwrap()
                .begin_source_purge(Self::id(id)?, T + 1000)
                .map_err(|e| OpsError::Internal(e.to_string()))?;
            Ok((PLUGINS[id as usize].to_string(), 0))
        })
    }

    /// Two rows a step, so every stage of the purge takes several steps.
    fn purge_step(&self, id: u8, from: PurgeCursor) -> BoxFuture<'_, Result<PurgeStep, OpsError>> {
        Box::pin(async move {
            let step = self
                .store
                .lock()
                .unwrap()
                .purge_source(Self::id(id)?, from, 2)
                .map_err(|e| OpsError::Internal(e.to_string()))?;
            let mut sum = self.purged.lock().unwrap();
            sum.unverified_deleted += step.unverified_deleted;
            sum.unverified_kept += step.unverified_kept;
            sum.claims_deleted += step.claims_deleted;
            sum.torrents_deleted.extend(&step.torrents_deleted);
            sum.torrents_kept += step.torrents_kept;
            sum.state_deleted += step.state_deleted;
            sum.queue_deleted += step.queue_deleted;
            Ok(step)
        })
    }

    fn purge_preview(&self, id: u8) -> BoxFuture<'_, Result<PurgePreview, OpsError>> {
        Box::pin(async move {
            let p = self
                .store
                .lock()
                .unwrap()
                .purge_preview(Self::id(id)?)
                .map_err(|_| OpsError::UnknownSource)?;
            Ok(PurgePreview {
                claims_deleted: p.claims_deleted,
                kept: p.torrents_kept,
                plugin: PLUGINS[id as usize].into(),
                queue_deleted: p.queue_deleted,
                settled: false,
                source_id: id,
                state_deleted: p.state_deleted,
                torrents_deleted: p.torrents_deleted,
                unverified_deleted: p.unverified_deleted,
                unverified_kept: p.unverified_kept,
            })
        })
    }

    fn finish_purge(&self, id: u8) -> BoxFuture<'_, Result<(u64, u64), OpsError>> {
        Box::pin(async move {
            self.store
                .lock()
                .unwrap()
                .finish_source_purge(Self::id(id)?, T + 1000)
                .map_err(|e| OpsError::Internal(e.to_string()))?;
            Ok((0, 0))
        })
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
            min_window_s: 0,
            reachable: None,
            reason: ReachReason::DhtOff,
            unsolicited_queries: None,
            unsolicited_sources: None,
            window_s: 0,
            window_started_at: None,
        }
    }

    fn restart_network_check(&self) -> Result<NetworkCheck, OpsError> {
        Ok(self.network())
    }
}

fn metainfo(name: &str) -> Vec<u8> {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let e: Vec<(Vec<u8>, OwnedValue)> = vec![
        (b"length".to_vec(), OwnedValue::Int(5 << 20)),
        (b"name".to_vec(), b(name.as_bytes())),
        (b"piece length".to_vec(), OwnedValue::Int(16_384)),
        (b"pieces".to_vec(), b(&[0; 20])),
    ];
    to_vec(&OwnedValue::Dict(e.into_iter().collect()))
}

/// A torrent `source` found, named `<marker>.Item`: its id and hash.
fn put(store: &mut Store, marker: &str, source: SourceId, extra_flags: i64) -> (i64, String) {
    let raw = metainfo(&format!("{marker}.Item"));
    let info = Info::parse(&raw).unwrap();
    let id = store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: T,
            metadata_at: T,
            extra_flags,
            source,
        }])
        .unwrap()[0]
        .id();
    (id, hex(&info.primary_hash().0))
}

/// A torrent an import job brought in (IMP-1: no info dict, an
/// unverified import record), under `source`: its id and hash.
fn import(store: &mut Store, marker: &str, source: SourceId) -> (i64, String) {
    let raw = metainfo(&format!("{marker}.Item"));
    let info = Info::parse(&raw).unwrap();
    let mut torrent = store.preparer().prepare(&info, None).unwrap();
    torrent.info_size = 0;
    let job = store
        .create_import_job(&NewImportJob {
            adapter: "magnetico",
            adapter_ver: 1,
            dataset: b"dataset",
            schema_sig: b"sig",
            options: b"{}",
            credential: None,
            at: T,
        })
        .unwrap();
    let job = store
        .set_import_phase(job.id, job.revision, Phase::Ready, T)
        .unwrap();
    let job = store
        .set_import_phase(job.id, job.revision, Phase::Reading, T + 10)
        .unwrap();
    let records = [ImportRecord::Torrent(ImportTorrent {
        torrent: &torrent,
        completeness: Completeness::ReportedComplete,
        verification: Verification::Unverified,
        privacy: Privacy::Unknown,
        repair: 0,
        source_at: Some(T - 100),
        files_dropped: 0,
        decision: Decision {
            hits: &[],
            marks: 0,
            matched: None,
        },
    })];
    let r = store
        .commit_import_batch(&ImportBatch {
            job: job.id,
            seq: 1,
            position: b"pos",
            source,
            source_bytes: 1,
            at: T + 20,
            class_gen: None,
            lists_epoch: None,
            records: &records,
        })
        .unwrap();
    assert!(matches!(r, BatchCommitted::Committed { .. }), "{r:?}");
    let id = store.find(&info.primary_hash()).unwrap().unwrap();
    (id, hex(&info.primary_hash().0))
}

fn named(name: &str) -> Claims {
    Claims {
        name: Some(name.into()),
        ..Claims::default()
    }
}

/// An identification answer (ENR-10/11): the claim shape that changes a
/// torrent's record and index entry.
fn identified(title: &str) -> Claims {
    Claims {
        ids: vec![ExternalId {
            scheme: "tmdb".into(),
            value: "424242".into(),
        }],
        details: Some(Box::new(Details {
            canonical_title: Some(title.into()),
            match_confidence: Some(95),
            ..Details::default()
        })),
        ..Claims::default()
    }
}

/// Ids and hashes of the fixture's torrents.
#[derive(Debug, Clone)]
struct Item {
    id: i64,
    hash: String,
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    ops: Arc<StoreOps>,
    store: Arc<Mutex<Store>>,
    indexer: Mutex<Indexer>,
    saved_search: i64,
    collection: i64,
    dht_only: Item,
    feed_only: Item,
    shared: Item,
    account_only: Item,
    import_only: Item,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let mut s = Store::open(&db, StoreConfig::default()).unwrap();
    let ids: Vec<SourceId> = PLUGINS
        .iter()
        .map(|p| s.register_source(p, "1", T).unwrap())
        .collect();
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(id.get(), i as u8, "registration order is the id");
    }
    let src = |i: u8| ids[i as usize];

    let (id, hash) = put(&mut s, mark::DHT_ONLY, src(DHT), 0);
    let dht_only = Item { id, hash };
    let (id, hash) = put(&mut s, mark::FEED_ONLY, src(FEED), 0);
    let feed_only = Item { id, hash };
    // Found by the DHT first, then by the feed and the Account source.
    let (id, hash) = put(&mut s, mark::SHARED, src(DHT), 0);
    let shared = Item { id, hash };
    assert_eq!(put(&mut s, mark::SHARED, src(FEED), 0).0, shared.id);
    assert_eq!(put(&mut s, mark::SHARED, src(ACCOUNT), 0).0, shared.id);
    let (id, hash) = put(
        &mut s,
        mark::ACCOUNT_ONLY,
        src(ACCOUNT),
        flags::PRIVATE_SOURCE,
    );
    let account_only = Item { id, hash };
    let (id, hash) = import(&mut s, mark::IMPORT_ONLY, src(IMPORTER));
    let import_only = Item { id, hash };

    // Each source's claims on the shared torrent: the feed's plain name,
    // the Account source's private one, the External service's answer.
    s.put_claims(shared.id, src(FEED), &named(mark::FEED_CLAIM), false)
        .unwrap();
    s.put_claims(shared.id, src(ACCOUNT), &named(mark::ACCOUNT_CLAIM), true)
        .unwrap();
    s.put_claims(
        shared.id,
        src(EXTERNAL),
        &identified(mark::EXTERNAL_TITLE),
        false,
    )
    .unwrap();
    // A key only the feed reported, known from its claims alone.
    let key = [0x5a; 20];
    s.put_unverified(&[NewUnverified {
        network: Network::Bt,
        key: &key,
        source: src(FEED),
        private_source: false,
        claims: Some(&named(&format!("{} Item", mark::FEED_UNVERIFIED))),
        at: T,
    }])
    .unwrap();

    // What each source keeps for itself: plugin state, a queued key, a
    // setting, a consent record and (the Account source) a credential.
    for i in [DHT, FEED, IMPORTER, ACCOUNT, EXTERNAL] {
        s.set_plugin_state(src(i), "cursor", Some(mark::STATE))
            .unwrap();
        s.set_source_settings(src(i), &[(SourceSetting::Config, Some(mark::CONFIG))])
            .unwrap();
        s.enable_source(src(i), Some(&mark::consent(PLUGINS[i as usize])))
            .unwrap();
    }
    s.update_source_secrets(src(ACCOUNT), &[("api_key", mark::SECRET)], &[], None)
        .unwrap();
    let queued: Vec<QueuedKey> = [FEED, ACCOUNT]
        .iter()
        .enumerate()
        .map(|(n, &i)| QueuedKey {
            info_hash: lodestar_metainfo::InfoHash([0x60 + n as u8; 20]),
            source: src(i),
            cohort: 0,
            strategy: 0,
            priority: 0,
            attempts: 0,
            private_source: i == ACCOUNT,
            held: None,
        })
        .collect();
    s.save_fetch_queue(&queued).unwrap();

    // The user's own records on what each source alone found.
    let saved_search = s
        .create_saved_search(
            &SavedSearchInput {
                name: "everything",
                query: "",
                ast: "{}",
                sort: None,
                alert: true,
                rss: true,
                channels: 0,
                paused: false,
            },
            0,
            0,
        )
        .unwrap();
    let all = [
        dht_only.id,
        feed_only.id,
        shared.id,
        account_only.id,
        import_only.id,
    ];
    s.record_percolation(
        *all.iter().max().unwrap(),
        &[SearchHits {
            saved_search_id: saved_search,
            torrent_ids: &all,
        }],
        T + 30,
    )
    .unwrap();
    let collection = s.create_collection("kept", None, T).unwrap();
    s.add_to_collection(collection, &all, T).unwrap();
    for &id in &all {
        s.set_user_item(
            id,
            &lodestar_store::UserItemUpdate {
                favourite: Some(true),
                hidden: None,
                labels: None,
                note: None,
            },
            T,
        )
        .unwrap();
    }
    // What the purge checks are gone is there to begin with.
    for (i, plugin) in PLUGINS.iter().enumerate() {
        let id = src(i as u8);
        assert!(s.plugin_state(id, "cursor").unwrap().is_some(), "{plugin}");
        assert!(s.source_consent(plugin).unwrap().is_some(), "{plugin}");
        assert!(
            s.source_setting(plugin, SourceSetting::Config)
                .unwrap()
                .is_some(),
            "{plugin}"
        );
    }
    for &id in &all {
        let n: i64 = s
            .connection()
            .query_row(
                "SELECT (SELECT count(*) FROM alerts WHERE torrent_id = ?1)
                     + (SELECT count(*) FROM collection_items WHERE torrent_id = ?1)
                     + (SELECT count(*) FROM user_items WHERE torrent_id = ?1)",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 3, "an alert, a collection entry and a mark on {id}");
    }

    let index = SearchIndex::in_memory().unwrap();
    let mut indexer = index.writer(15 << 20).unwrap();
    while indexer.catch_up(&mut s, 100).unwrap() > 0 {}
    indexer.commit().unwrap();

    let store = Arc::new(Mutex::new(s));
    let ops = Arc::new(StoreOps {
        store: store.clone(),
        purged: Mutex::default(),
    });
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let app = Router::new().nest(
        "/api/v1",
        router(ApiState {
            auth: auth.clone(),
            index: Some(index.into()),
            reader: Arc::new(Mutex::new(
                Store::open_reader(&db, StoreConfig::default()).unwrap(),
            )),
            filters: None,
            hot: None,
            events: None,
            settings: None,
            ops: Some(ops.clone() as Arc<dyn OpsApi>),
            user_data: Some(store.clone()),
            adult: Default::default(),
            insights: None,
        }),
    );
    Fixture {
        app,
        auth,
        ops,
        store,
        indexer: Mutex::new(indexer),
        saved_search,
        collection,
        dht_only,
        feed_only,
        shared,
        account_only,
        import_only,
        _dir: dir,
    }
}

struct Reply {
    status: StatusCode,
    text: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|e| panic!("{e}: {}", self.text))
    }
}

/// The surfaces' credentials: the admin session, an API key with every
/// scope and a feed token.
struct Callers {
    cookie: String,
    key: String,
    token: String,
}

impl Fixture {
    async fn send(&self, mut req: Request<Body>) -> Reply {
        req.extensions_mut().insert(ConnectInfo(fresh_ip()));
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
            .await
            .unwrap();
        Reply {
            status,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn get(&self, uri: &str, headers: &[(header::HeaderName, &str)]) -> Reply {
        let mut b = Request::builder().method(Method::GET).uri(uri);
        for (k, v) in headers {
            b = b.header(k, *v);
        }
        self.send(b.body(Body::empty()).unwrap()).await
    }

    async fn post(&self, uri: &str, cookie: &str, body: Value) -> Reply {
        self.send(
            Request::post(uri)
                .header(header::COOKIE, cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    async fn callers(&self) -> Callers {
        let token = self.auth.setup_token().unwrap();
        let mut req = Request::post("/api/v1/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "token": token, "password": PASSWORD,
                    "notice_version": lodestar_api::legal::NOTICE_VERSION })
                .to_string(),
            ))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(fresh_ip()));
        let resp = self.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let cookie = resp.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let mut secrets = Vec::new();
        for (kind, scopes) in [
            ("api_key", json!(["search", "torznab", "feeds"])),
            ("feed_token", json!([])),
        ] {
            let r = self
                .post(
                    "/api/v1/keys",
                    &cookie,
                    json!({ "name": kind, "kind": kind, "scopes": scopes, "password": PASSWORD }),
                )
                .await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
            secrets.push(r.json()["secret"].as_str().unwrap().to_string());
        }
        let token = secrets.pop().unwrap();
        let key = secrets.pop().unwrap();
        Callers { cookie, key, token }
    }

    /// Every surface's answer about `word` and the torrents `hashes`:
    /// `(surface, status, body)`.
    async fn surfaces(&self, c: &Callers, word: &str, hashes: &[&str]) -> Vec<(String, Reply)> {
        let session = [(header::COOKIE, c.cookie.as_str())];
        let key = [(header::HeaderName::from_static("x-api-key"), c.key.as_str())];
        let mut out = Vec::new();
        let mut uris: Vec<(String, bool)> = vec![
            (format!("/api/v1/search?q={word}"), true),
            (format!("/api/v1/export?format=json&q={word}"), true),
            (
                format!("/api/v1/saved-searches/{}/alerts", self.saved_search),
                true,
            ),
            (format!("/api/v1/collections/{}", self.collection), true),
            (format!("/api/v1/search?q={word}"), false),
        ];
        for h in hashes {
            for tail in ["", "/files"] {
                uris.push((format!("/api/v1/torrents/{h}{tail}"), true));
                uris.push((format!("/api/v1/torrents/{h}{tail}"), false));
            }
        }
        for (uri, as_session) in uris {
            let headers: &[_] = if as_session { &session } else { &key };
            let who = if as_session { "session" } else { "key" };
            out.push((format!("{who} {uri}"), self.get(&uri, headers).await));
        }
        for uri in [
            format!("/api/v1/torznab/api?t=search&q={word}&apikey={}", c.key),
            format!("/api/v1/feeds/{}?token={}", self.saved_search, c.token),
        ] {
            let label = uri.split('?').next().unwrap().to_string();
            out.push((label, self.get(&uri, &[]).await));
        }
        out
    }

    /// Runs `POST /sources/{id}/purge` to its end and returns the job,
    /// after checking it removed what its preview said it would.
    async fn purge(&self, c: &Callers, id: u8) -> Value {
        let session = [(header::COOKIE, c.cookie.as_str())];
        let preview = self
            .get(&format!("/api/v1/sources/{id}/purge/preview"), &session)
            .await;
        assert_eq!(preview.status, StatusCode::OK, "{}", preview.text);
        let preview: PurgePreview = serde_json::from_str(&preview.text).unwrap();
        *self.ops.purged.lock().unwrap() = PurgeStep::default();
        let started = self
            .post(
                &format!("/api/v1/sources/{id}/purge"),
                &c.cookie,
                json!({ "password": PASSWORD }),
            )
            .await;
        assert_eq!(started.status, StatusCode::ACCEPTED, "{}", started.text);
        let job = started.json()["id"].as_u64().unwrap();
        let deadline = Instant::now() + DEADLINE;
        let job = loop {
            let j = self
                .get(&format!("/api/v1/jobs/{job}"), &session)
                .await
                .json();
            if j["state"] != "running" {
                break j;
            }
            assert!(Instant::now() < deadline, "the purge didn't end: {j}");
            // Polled until the job leaves `running`, within the deadline.
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(job["state"], "done", "{job}");
        assert_eq!(job["purge"]["stage"], "purged", "{job}");
        // The job removed exactly what the preview counted.
        let sum = self.ops.purged.lock().unwrap().clone();
        assert_eq!(sum.torrents_deleted.len() as u64, preview.torrents_deleted);
        assert_eq!(sum.torrents_kept as u64, preview.kept);
        assert_eq!(sum.unverified_deleted as u64, preview.unverified_deleted);
        assert_eq!(sum.unverified_kept as u64, preview.unverified_kept);
        assert_eq!(sum.claims_deleted as u64, preview.claims_deleted);
        assert_eq!(sum.state_deleted as u64, preview.state_deleted);
        assert_eq!(sum.queue_deleted as u64, preview.queue_deleted);
        assert_eq!(job["purge"]["torrents_deleted"], preview.torrents_deleted);
        assert_eq!(job["purge"]["kept"], preview.kept);
        // And nothing of the kind is left for a second purge.
        let after: PurgePreview = serde_json::from_str(
            &self
                .get(&format!("/api/v1/sources/{id}/purge/preview"), &session)
                .await
                .text,
        )
        .unwrap();
        assert_eq!(
            (
                after.torrents_deleted,
                after.unverified_deleted,
                after.claims_deleted,
                after.state_deleted,
                after.queue_deleted
            ),
            (0, 0, 0, 0, 0),
            "{after:?}"
        );
        job
    }

    /// The indexer passes the purge's changes, as the server's does.
    fn catch_up(&self) {
        let mut store = self.store.lock().unwrap();
        let mut w = self.indexer.lock().unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
    }

    fn count(&self, sql: &str, id: i64) -> i64 {
        self.store
            .lock()
            .unwrap()
            .connection()
            .query_row(sql, [id], |r| r.get(0))
            .unwrap()
    }

    fn source_state(&self, id: u8) -> SourceState {
        self.store
            .lock()
            .unwrap()
            .sources()
            .unwrap()
            .into_iter()
            .find(|r| r.id.get() == id)
            .unwrap()
            .state
    }

    /// The torrent's sources as the store holds them.
    fn sources_of(&self, id: i64) -> i64 {
        self.count("SELECT sources FROM torrents WHERE id = ?1", id)
    }
}

/// What a surface serves: its whole answer, except the part of a search
/// answer that echoes the query back (`canonical`, `recovery`'s
/// clauses), which names the word asked for.
fn served_text(r: &Reply) -> String {
    match serde_json::from_str::<Value>(&r.text) {
        Ok(Value::Object(mut o)) if o.contains_key("canonical") => {
            o.remove("canonical");
            o.remove("recovery");
            Value::Object(o).to_string()
        }
        _ => r.text.clone(),
    }
}

/// Where `needle` shows on any surface: the surfaces' labels.
fn served(answers: &[(String, Reply)], needle: &str) -> Vec<String> {
    answers
        .iter()
        .filter(|(_, r)| served_text(r).contains(needle))
        .map(|(s, r)| format!("{s} ({})", r.status))
        .collect()
}

/// After a purge, the deleted torrents' detail and files answer 404 to
/// the session and to a key, every other surface answers 200 (so an
/// error never counts as absence), and no surface serves `needles`.
fn assert_gone(answers: &[(String, Reply)], needles: &[&str], hashes: &[&str]) {
    for n in needles {
        assert_eq!(
            served(answers, n),
            Vec::<String>::new(),
            "{n} served after the purge"
        );
    }
    for (surface, r) in answers {
        let want = if hashes.iter().any(|h| surface.contains(h)) {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::OK
        };
        assert_eq!(r.status, want, "{surface}: {}", r.text);
    }
}

/// The source's own records are gone: plugin state, queued keys,
/// settings, consent record and credentials; and it reads as purged.
fn assert_records_gone(f: &Fixture, id: u8) {
    let plugin = PLUGINS[id as usize];
    let store = f.store.lock().unwrap();
    let id = SourceId::new(id).unwrap();
    assert_eq!(store.plugin_state(id, "cursor").unwrap(), None, "{plugin}");
    assert_eq!(store.source_consent(plugin).unwrap(), None, "{plugin}");
    assert_eq!(
        store.source_secret_names(plugin).unwrap(),
        Vec::<String>::new(),
        "{plugin}"
    );
    assert_eq!(
        store.source_setting(plugin, SourceSetting::Config).unwrap(),
        None,
        "{plugin}"
    );
    let conn = store.connection();
    let left = |sql: &str| -> i64 { conn.query_row(sql, [id.get()], |r| r.get(0)).unwrap() };
    assert_eq!(
        left("SELECT count(*) FROM fetch_queue WHERE source = ?1"),
        0,
        "{plugin}"
    );
    assert_eq!(
        left("SELECT count(*) FROM torrent_claims WHERE source_id = ?1"),
        0,
        "{plugin}"
    );
    assert_eq!(
        left("SELECT count(*) FROM source_state WHERE source_id = ?1"),
        0,
        "{plugin}"
    );
    assert_eq!(
        left("SELECT count(*) FROM unverified_items WHERE source_id = ?1"),
        0,
        "{plugin}"
    );
    // No setting of the plugin's is left at all: none of its own keys.
    let keys: Vec<String> = conn
        .prepare("SELECT key FROM settings WHERE key LIKE '%' || ?1 || '%'")
        .unwrap()
        .query_map([plugin], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(keys, [format!("sources.purged.{plugin}")], "{plugin}");
    let settings: Vec<Vec<u8>> = conn
        .prepare("SELECT CAST(value AS BLOB) FROM settings")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let consent = mark::consent(plugin);
    for v in &settings {
        let secret: &[u8] = if plugin == "prowlarr" {
            mark::SECRET
        } else {
            b""
        };
        for m in [secret, consent.as_bytes()]
            .iter()
            .filter(|m| !m.is_empty())
        {
            assert!(
                !v.windows(m.len()).any(|w| w == *m),
                "{plugin}: a setting holds a purged record"
            );
        }
    }
}

/// The user's records on a deleted torrent go with it.
fn assert_user_records_gone(f: &Fixture, id: i64) {
    for table in ["alerts", "collection_items", "user_items", "torrent_claims"] {
        assert_eq!(
            f.count(
                &format!("SELECT count(*) FROM {table} WHERE torrent_id = ?1"),
                id
            ),
            0,
            "{table}"
        );
    }
}

#[tokio::test]
async fn a_feed_source_purge_leaves_nothing_of_its_own_on_any_surface() {
    let f = fixture();
    let c = f.callers().await;
    let hashes = [f.feed_only.hash.as_str()];
    // Before: each marker is served somewhere, so its absence is a result.
    let before = f.surfaces(&c, mark::FEED_ONLY, &hashes).await;
    assert_eq!(
        served(&before, mark::FEED_ONLY).len(),
        SURFACES,
        "{before_seen:?}",
        before_seen = served(&before, mark::FEED_ONLY)
    );
    let detail = f.surfaces(&c, mark::FEED_CLAIM, &[&f.shared.hash]).await;
    assert!(!served(&detail, mark::FEED_CLAIM).is_empty());
    // The unverified tier isn't served by any route on main; it's checked in
    // the store.
    let unverified = |f: &Fixture| -> i64 {
        f.store
            .lock()
            .unwrap()
            .connection()
            .query_row(
                "SELECT count(*) FROM unverified_items WHERE key = ?1",
                [&[0x5a_u8; 20][..]],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(unverified(&f), 1);
    // No route serves an unverified item: `verified:no` finds nothing,
    // for the session or a key.
    for headers in [
        [(header::COOKIE, c.cookie.as_str())],
        [(header::HeaderName::from_static("x-api-key"), c.key.as_str())],
    ] {
        let r = f.get("/api/v1/search?q=verified:no", &headers).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["hits"], json!([]), "{}", r.text);
    }

    let job = f.purge(&c, FEED).await;
    assert_eq!(job["purge"]["torrents_deleted"], 1, "{job}");
    assert_eq!(job["purge"]["kept"], 1, "{job}");
    assert_eq!(job["purge"]["unverified_deleted"], 1, "{job}");
    assert_eq!(unverified(&f), 0, "the item only it reported is gone");
    assert_eq!(f.source_state(FEED), SourceState::Purged);
    assert_records_gone(&f, FEED);
    assert_user_records_gone(&f, f.feed_only.id);
    // The shared torrent stays (§18.1).
    let bit = 1 << FEED;
    assert_eq!(f.sources_of(f.shared.id) & bit, 0);
    assert_ne!(f.sources_of(f.shared.id), 0);

    // Checked before the index has passed the purge, and after.
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let mut answers = f.surfaces(&c, mark::FEED_ONLY, &hashes).await;
        answers.extend(f.surfaces(&c, mark::FEED_CLAIM, &[&f.shared.hash]).await);
        assert_gone(&answers, &[mark::FEED_ONLY, mark::FEED_CLAIM], &hashes);
    }
    // The others' data is untouched.
    let kept = f.surfaces(&c, mark::SHARED, &[&f.shared.hash]).await;
    assert_eq!(
        served(&kept, mark::SHARED).len(),
        SURFACES,
        "{:?}",
        served(&kept, mark::SHARED)
    );
    assert!(!served(&kept, mark::ACCOUNT_CLAIM).is_empty());
    for other in [IMPORTER, ACCOUNT, EXTERNAL] {
        let store = f.store.lock().unwrap();
        let id = SourceId::new(other).unwrap();
        assert_eq!(
            store.plugin_state(id, "cursor").unwrap().as_deref(),
            Some(mark::STATE)
        );
    }
}

#[tokio::test]
async fn an_account_source_purge_drops_its_credentials_and_private_finds() {
    let f = fixture();
    let c = f.callers().await;
    let hashes = [f.account_only.hash.as_str()];
    // Before: the private find and claim are the session's alone (§18.7).
    let before = f.surfaces(&c, mark::ACCOUNT_ONLY, &hashes).await;
    let seen = served(&before, mark::ACCOUNT_ONLY);
    // Search, alerts, collection, detail and files: never a key's.
    assert_eq!(seen.len(), 5, "{seen:?}");
    assert!(seen.iter().all(|s| s.starts_with("session")), "{seen:?}");
    let claim = f.surfaces(&c, mark::ACCOUNT_CLAIM, &[&f.shared.hash]).await;
    let seen = served(&claim, mark::ACCOUNT_CLAIM);
    assert!(
        !seen.is_empty() && seen.iter().all(|s| s.starts_with("session")),
        "{seen:?}"
    );
    assert_eq!(
        f.store
            .lock()
            .unwrap()
            .source_secret("prowlarr", "api_key")
            .unwrap()
            .as_deref(),
        Some(mark::SECRET)
    );

    let job = f.purge(&c, ACCOUNT).await;
    assert_eq!(job["purge"]["torrents_deleted"], 1, "{job}");
    assert_eq!(job["purge"]["kept"], 1, "{job}");
    assert_records_gone(&f, ACCOUNT);
    assert_eq!(
        f.store
            .lock()
            .unwrap()
            .source_secret("prowlarr", "api_key")
            .unwrap(),
        None
    );
    assert_user_records_gone(&f, f.account_only.id);
    assert_eq!(f.sources_of(f.shared.id) & (1 << ACCOUNT), 0);
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let mut answers = f.surfaces(&c, mark::ACCOUNT_ONLY, &hashes).await;
        answers.extend(f.surfaces(&c, mark::ACCOUNT_CLAIM, &[&f.shared.hash]).await);
        assert_gone(
            &answers,
            &[mark::ACCOUNT_ONLY, mark::ACCOUNT_CLAIM],
            &hashes,
        );
    }
}

#[tokio::test]
async fn an_importer_source_purge_removes_what_only_it_imported() {
    let f = fixture();
    let c = f.callers().await;
    let hashes = [f.import_only.hash.as_str()];
    // An import is served to a key and to Torznab, not only the session.
    let before = f.surfaces(&c, mark::IMPORT_ONLY, &hashes).await;
    let seen = served(&before, mark::IMPORT_ONLY);
    assert_eq!(seen.len(), SURFACES, "{seen:?}");

    let job = f.purge(&c, IMPORTER).await;
    assert_eq!(job["purge"]["torrents_deleted"], 1, "{job}");
    assert_records_gone(&f, IMPORTER);
    assert_user_records_gone(&f, f.import_only.id);
    assert_eq!(
        f.count(
            "SELECT count(*) FROM torrents WHERE id = ?1",
            f.import_only.id
        ),
        0
    );
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let answers = f.surfaces(&c, mark::IMPORT_ONLY, &hashes).await;
        assert_gone(&answers, &[mark::IMPORT_ONLY], &hashes);
    }
}

#[tokio::test]
async fn an_external_service_purge_takes_its_answer_and_marks_the_record() {
    let f = fixture();
    let c = f.callers().await;
    // The record the enrichment backfill derived from the answer.
    f.store
        .lock()
        .unwrap()
        .connection()
        .execute(
            "INSERT INTO torrent_parsed (torrent_id, parser_ver, data) VALUES (?1, 7, x'00')",
            [f.shared.id],
        )
        .unwrap();
    let before = f
        .surfaces(&c, mark::EXTERNAL_TITLE, &[&f.shared.hash])
        .await;
    let detail = format!("session /api/v1/torrents/{} (200 OK)", f.shared.hash);
    assert!(
        served(&before, mark::EXTERNAL_TITLE).contains(&detail),
        "{:?}",
        served(&before, mark::EXTERNAL_TITLE)
    );
    let logged = |f: &Fixture| {
        f.count(
            "SELECT count(*) FROM reindex_log WHERE torrent_id = ?1",
            f.shared.id,
        )
    };
    let log_before = logged(&f);

    let job = f.purge(&c, EXTERNAL).await;
    // It found nothing, so it deletes and keeps no torrent.
    assert_eq!(job["purge"]["torrents_deleted"], 0, "{job}");
    assert_eq!(job["purge"]["kept"], 0, "{job}");
    assert_records_gone(&f, EXTERNAL);
    // The torrent it answered for is derived and indexed again.
    assert_eq!(
        f.count(
            "SELECT parser_ver FROM torrent_parsed WHERE torrent_id = ?1",
            f.shared.id
        ),
        0
    );
    assert!(
        logged(&f) > log_before,
        "the purge logs the torrent for the index"
    );
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let after = f
            .surfaces(&c, mark::EXTERNAL_TITLE, &[&f.shared.hash])
            .await;
        assert_gone(&after, &[mark::EXTERNAL_TITLE], &[]);
    }
    // The torrent itself and the other sources' claims stay.
    let kept = f.surfaces(&c, mark::SHARED, &[&f.shared.hash]).await;
    assert!(served(&kept, mark::FEED_CLAIM).contains(&detail));
    assert!(served(&kept, mark::ACCOUNT_CLAIM).contains(&detail));
}

#[tokio::test]
async fn a_dht_purge_keeps_what_other_sources_found() {
    let f = fixture();
    let c = f.callers().await;
    let hashes = [f.dht_only.hash.as_str()];
    let before = f.surfaces(&c, mark::DHT_ONLY, &hashes).await;
    assert_eq!(served(&before, mark::DHT_ONLY).len(), SURFACES);

    let job = f.purge(&c, DHT).await;
    assert_eq!(job["purge"]["torrents_deleted"], 1, "{job}");
    assert_eq!(job["purge"]["kept"], 1, "{job}");
    assert_eq!(f.source_state(DHT), SourceState::Purged);
    assert_user_records_gone(&f, f.dht_only.id);
    assert_eq!(f.sources_of(f.shared.id) & 1, 0);
    assert_records_gone(&f, DHT);
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let answers = f.surfaces(&c, mark::DHT_ONLY, &hashes).await;
        assert_gone(&answers, &[mark::DHT_ONLY], &hashes);
    }
    // Every other source's finds stay served, on every surface that
    // takes no hash.
    for m in [mark::FEED_ONLY, mark::SHARED, mark::IMPORT_ONLY] {
        let a = f.surfaces(&c, m, &[]).await;
        assert_eq!(
            served(&a, m).len(),
            SURFACES - 4,
            "{m}: {:?}",
            served(&a, m)
        );
    }
}

/// A purged source stays purged: what it sends late isn't written.
#[tokio::test]
async fn a_purged_source_writes_nothing_more() {
    let f = fixture();
    let c = f.callers().await;
    f.purge(&c, FEED).await;
    let mut store = f.store.lock().unwrap();
    let feed = SourceId::new(FEED).unwrap();
    // Its late finds are refused or dropped.
    let late = [0x7b; 20];
    let _ = store.put_unverified(&[NewUnverified {
        network: Network::Bt,
        key: &late,
        source: feed,
        private_source: false,
        claims: Some(&named("Qxlatefind Item")),
        at: T + 2000,
    }]);
    let _ = store.put_claims(f.shared.id, feed, &named("Qxlateclaim"), false);
    let _ = store.set_plugin_state(feed, "cursor", Some(b"late"));
    store
        .save_fetch_queue(&[QueuedKey {
            info_hash: lodestar_metainfo::InfoHash(late),
            source: feed,
            cohort: 0,
            strategy: 0,
            priority: 0,
            attempts: 0,
            private_source: false,
            held: None,
        }])
        .unwrap();
    let conn = store.connection();
    for sql in [
        "SELECT count(*) FROM unverified_items WHERE source_id = ?1",
        "SELECT count(*) FROM torrent_claims WHERE source_id = ?1",
        "SELECT count(*) FROM source_state WHERE source_id = ?1",
        "SELECT count(*) FROM fetch_queue WHERE source = ?1",
    ] {
        let n: i64 = conn.query_row(sql, [FEED], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "{sql}");
    }
}
