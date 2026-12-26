//! Provenance through the router (SRC-17a, architecture §18.5–§18.8):
//! the detail view's sources and claims, a hit's source and the
//! `source`/`verified`/`network` facets, and the privacy rule of §18.7
//! on every surface: a private source's name and its claims reach the
//! signed-in admin session only, never an API key, a feed token, an
//! export or a public route.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use lodestar_api::ops::{
    BoxFuture, CrawlerRuntime, ExternalAddress, FetchStatus, NetworkCheck, OpsApi, OpsError,
    PortMapping, ReachReason, Source, SourcePatch, StatsResponse,
};
use lodestar_api::testing::router;
use lodestar_api::{ApiState, Auth};
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_search::SearchIndex;
use lodestar_store::claims::{ClaimedFile, Claims};
use lodestar_store::unverified::{Network, NewUnverified};
use lodestar_store::{NewTorrent, SavedSearchInput, SearchHits, Store, StoreConfig, flags};
use serde_json::{Value, json};
use tower::ServiceExt;

#[path = "support/remote.rs"]
mod remote;

const PASSWORD: &str = "correct horse battery";
/// Names a public caller must never see: the private source's id and
/// display name, and what it claimed.
const SECRET: [&str; 3] = ["prowlarr", "Prowlarr", "Private Tracker Title"];

static NEXT_IP: AtomicU32 = AtomicU32::new(1);

fn fresh_ip() -> SocketAddr {
    let n = NEXT_IP.fetch_add(1, Ordering::Relaxed);
    SocketAddr::from(([10, 60, (n >> 8) as u8, n as u8], 40000))
}

/// The pipeline, as far as provenance asks: its plugins' names and
/// consent classes.
#[derive(Debug)]
/// Nyaa's listed state and `purge_pending`; the others are enabled.
#[derive(Clone, Copy)]
struct FakeOps {
    nyaa: (&'static str, bool),
}

const OPS: FakeOps = FakeOps {
    nyaa: ("enabled", false),
};

fn source(id: u8, plugin: &str, name: &str, consent: &str) -> Source {
    serde_json::from_value(json!({
        "agents": { "count": 1, "enforced": false, "max": 1 },
        "consent": consent,
        "consent_required": false,
        "consent_version": "",
        "credentials": [],
        "editable": [],
        "egress": {
            "live": { "counts": { "answered": 0, "kill_switch_aborts": 0, "kill_switch_refusals": 0,
                "policy_refusals": 0, "transport_failures": 0, "trips": 0 },
                "notice": null, "reason": null, "state": "direct" },
            "setting": { "route": "direct" },
            "warnings": []
        },
        "enabled": true,
        "endpoints": [],
        "finds_private": false,
        "health": { "harvested_24h": 0, "last_error": null, "last_run": null,
            "running": true, "stored_24h": 0, "unverified": 0 },
        "id": id,
        "kinds": ["discovery"],
        "name": name,
        "needs": null,
        "networks": ["bt"],
        "not_yet_editable": [],
        "password_required": false,
        "plugin": plugin,
        "priority": "normal",
        "purge_pending": false,
        "restart_required": false,
        "risk": "low",
        "schedule": { "default": [], "enforced": false, "windows": [] },
        "state": "enabled",
        "version": "1"
    }))
    .unwrap()
}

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
                index_lag_s: None,
                paused: false,
                queue_depth: 0,
                sampling_blocked: None,
                searchable_torrents: None,
                stored_torrents: Some(0),
                updated_at: 0,
                uptime_s: 0,
            }
        })
    }

    fn sources(&self) -> BoxFuture<'_, Result<Vec<Source>, OpsError>> {
        let (state, pending) = self.nyaa;
        Box::pin(async move {
            Ok(vec![
                source(0, "dht", "Mainline DHT", "none"),
                {
                    let mut nyaa = source(1, "nyaa", "Nyaa", "external");
                    let mut v = serde_json::to_value(&nyaa).unwrap();
                    v["state"] = json!(state);
                    v["purge_pending"] = json!(pending);
                    nyaa = serde_json::from_value(v).unwrap();
                    nyaa
                },
                source(2, "prowlarr", "Prowlarr", "account"),
            ])
        })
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

fn metainfo(name: &str, files: &[(&str, i64)]) -> Vec<u8> {
    let d = |e: Vec<(&str, OwnedValue)>| {
        OwnedValue::Dict(
            e.into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
        )
    };
    let list = files
        .iter()
        .map(|(p, len)| {
            d(vec![
                ("length", OwnedValue::Int(*len)),
                (
                    "path",
                    OwnedValue::List(vec![OwnedValue::Bytes(p.as_bytes().to_vec())]),
                ),
            ])
        })
        .collect();
    to_vec(&d(vec![
        ("files", OwnedValue::List(list)),
        ("name", OwnedValue::Bytes(name.as_bytes().to_vec())),
        ("piece length", OwnedValue::Int(1 << 16)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]))
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    /// The public torrent (DHT, Nyaa's claims, and Prowlarr's private
    /// claims), then the private-source one (Prowlarr only).
    hashes: [String; 2],
    saved_search: i64,
    /// [`fixture_with`]'s imported torrent's hash.
    imported: Option<String>,
    /// [`fixture_with`]'s remote worker's torrent's hash.
    remote: Option<String>,
    _dir: tempfile::TempDir,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn fixture() -> Fixture {
    fixture_with(false, false)
}

/// The fixture, plus (with `import`) a torrent from a Magnetico import
/// job: no info dict and an unverified import record (IMP-1, IMP-2),
/// and (with `remote`) one a remote worker brought in (WK-9): an info
/// dict, but `REMOTE_UNVERIFIED`, since the coordinator never hashed it.
fn fixture_with(import: bool, remote: bool) -> Fixture {
    fixture_on(import, remote, OPS)
}

/// [`fixture_with`] over `ops`.
fn fixture_on(import: bool, remote: bool, ops: FakeOps) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let dht = store.register_source("dht", "1", 1_700_000_000).unwrap();
    let nyaa = store.register_source("nyaa", "1", 1_700_000_000).unwrap();
    let prowlarr = store
        .register_source("prowlarr", "1", 1_700_000_000)
        .unwrap();
    // A source the store remembers but no plugin of this build lists
    // (removed since): never public.
    store.register_source("gone", "1", 1_700_000_000).unwrap();
    let raws = [
        metainfo(
            "Public.Show.S01.1080p",
            &[("e01.mkv", 1 << 30), ("e02.mkv", 1 << 30)],
        ),
        metainfo("Members.Only.2024.2160p", &[("film.mkv", 4 << 30)]),
    ];
    let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
    for (i, (info, raw)) in infos.iter().zip(&raws).enumerate() {
        let (source, extra_flags) = if i == 0 {
            (dht, 0)
        } else {
            (prowlarr, flags::PRIVATE_SOURCE)
        };
        store
            .insert(&[NewTorrent {
                info,
                raw_info: Some(raw),
                discovered_at: 1_700_000_000 + i as i64,
                metadata_at: 1_700_000_001 + i as i64,
                extra_flags,
                source,
            }])
            .unwrap();
    }
    let public_key = infos[0].primary_hash().0;
    let feed_claims = Claims {
        name: Some("Public Show S01".into()),
        files: vec![ClaimedFile {
            path: "e01.mkv".into(),
            size: None,
        }],
        ..Claims::default()
    };
    let private_claims = Claims {
        name: Some("Private Tracker Title".into()),
        ..Claims::default()
    };
    for (source, claims, private_source) in [
        (nyaa, &feed_claims, false),
        (prowlarr, &private_claims, true),
    ] {
        store
            .put_unverified(&[NewUnverified {
                network: Network::Bt,
                key: &public_key,
                source,
                private_source,
                claims: Some(claims),
                at: 1_700_000_100,
            }])
            .unwrap();
    }
    let ids: Vec<i64> = infos
        .iter()
        .map(|i| store.find(&i.primary_hash()).unwrap().unwrap())
        .collect();
    let saved_search = store
        .create_saved_search(
            &SavedSearchInput {
                name: "everything",
                query: "",
                ast: "{}",
                sort: None,
                alert: false,
                rss: true,
                channels: 0,
                paused: false,
            },
            0,
            0,
        )
        .unwrap();
    store
        .record_percolation(
            ids[1],
            &[SearchHits {
                saved_search_id: saved_search,
                torrent_ids: &ids,
            }],
            1_700_000_200,
        )
        .unwrap();
    let imported = import.then(|| import_magnetico(&mut store, "Imported.Library.Item"));
    let remote = remote.then(|| {
        let raw = metainfo("Remote.Worker.Find", &[("find.mkv", 1 << 20)]);
        let info = Info::parse(&raw).unwrap();
        let worker = store.register_source("dht", "1", 1_700_000_000).unwrap();
        let id = store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1_700_000_300,
                metadata_at: 1_700_000_301,
                extra_flags: 0,
                source: worker,
            }])
            .unwrap()[0]
            .id();
        // Only a worker's record writes the bit (WK-12's rail): set it as
        // one would leave it.
        remote::mark_remote_unverified(&store, id);
        hex(&info.primary_hash().0)
    });
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 10).unwrap();
    w.commit().unwrap();
    // Nyaa listed as purged: purged here too, after the index wrote what
    // it found, and the index caught up again.
    if ops.nyaa.0 == "purged" {
        store
            .set_source_state(nyaa, lodestar_store::SourceState::Disabled)
            .unwrap();
        store.begin_source_purge(nyaa, 1_700_000_500).unwrap();
        let mut at = Some(lodestar_store::unverified::PurgeCursor::START);
        while let Some(c) = at {
            at = store.purge_source(nyaa, c, 2).unwrap().next;
        }
        store.finish_source_purge(nyaa, 1_700_000_600).unwrap();
        w.catch_up(&mut store, 10).unwrap();
        w.commit().unwrap();
    }
    // Nyaa listed with its purge pending: begun in the store too.
    if ops.nyaa.1 {
        store
            .set_source_state(nyaa, lodestar_store::SourceState::Disabled)
            .unwrap();
        store.begin_source_purge(nyaa, 1_700_000_500).unwrap();
    }
    drop(store);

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
            ops: Some(Arc::new(ops)),
            user_data: Some(Arc::new(Mutex::new(
                Store::open(&db, StoreConfig::default()).unwrap(),
            ))),
            adult: Default::default(),
            insights: None,
        }),
    );
    Fixture {
        app,
        auth,
        hashes: [
            hex(&infos[0].primary_hash().0),
            hex(&infos[1].primary_hash().0),
        ],
        saved_search,
        imported,
        remote,
        _dir: dir,
    }
}

/// Commits one torrent named `name` through an IMP-1 Magnetico job, as
/// the adapter would: no info dict, an unverified record. Its hash.
fn import_magnetico(store: &mut Store, name: &str) -> String {
    use lodestar_store::import::{
        BatchCommitted, Completeness, Decision, ImportBatch, ImportRecord, ImportTorrent,
        NewImportJob, Phase, Privacy, Verification,
    };
    const T: i64 = 1_700_000_000;
    let raw = metainfo(name, &[("item.mkv", 1 << 20)]);
    let info = Info::parse(&raw).unwrap();
    let mut torrent = store.preparer().prepare(&info, None).unwrap();
    torrent.info_size = 0;
    let src = store.register_source("magnetico", "1", T).unwrap();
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
            core_beneath: false,
        },
    })];
    let r = store
        .commit_import_batch(&ImportBatch {
            job: job.id,
            seq: 1,
            position: b"pos",
            source: src,
            source_bytes: 1,
            at: T + 20,
            class_gen: None,
            lists_epoch: None,
            records: &records,
        })
        .unwrap();
    assert!(matches!(r, BatchCommitted::Committed { .. }), "{r:?}");
    hex(&info.primary_hash().0)
}

struct Reply {
    status: StatusCode,
    text: String,
    cookie: Option<String>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|e| panic!("{e}: {}", self.text))
    }
}

async fn send(f: &Fixture, mut req: Request<Body>) -> Reply {
    req.extensions_mut().insert(ConnectInfo(fresh_ip()));
    let resp = f.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string());
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
        .await
        .unwrap();
    Reply {
        status,
        text: String::from_utf8_lossy(&bytes).into_owned(),
        cookie,
    }
}

fn req(
    method: Method,
    uri: &str,
    headers: &[(header::HeaderName, &str)],
    body: Option<Value>,
) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        b = b.header(k, *v);
    }
    match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

async fn signed_in(f: &Fixture) -> String {
    let token = f.auth.setup_token().unwrap();
    let r = send(
        f,
        req(
            Method::POST,
            "/api/v1/setup",
            &[],
            Some(json!({ "token": token, "password": PASSWORD, "notice_version": lodestar_api::legal::NOTICE_VERSION })),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.cookie.unwrap()
}

/// A new key or feed token with every scope it can have.
async fn make_key(f: &Fixture, cookie: &str, kind: &str) -> String {
    let scopes = if kind == "api_key" {
        json!(["search", "torznab", "feeds"])
    } else {
        json!([])
    };
    let r = send(
        f,
        req(
            Method::POST,
            "/api/v1/keys",
            &[(header::COOKIE, cookie)],
            Some(json!({ "name": "integration", "kind": kind, "scopes": scopes, "password": PASSWORD })),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    r.json()["secret"].as_str().unwrap().to_string()
}

async fn get_as(f: &Fixture, uri: &str, cookie: &str) -> Value {
    let r = send(f, req(Method::GET, uri, &[(header::COOKIE, cookie)], None)).await;
    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text);
    r.json()
}

#[tokio::test]
async fn the_admin_sees_every_source_and_claim() {
    let f = fixture();
    let c = signed_in(&f).await;
    let d = get_as(&f, &format!("/api/v1/torrents/{}", f.hashes[0]), &c).await;
    let p = &d["provenance"];
    assert_eq!(p["verified"], true);
    assert_eq!(p["network"], "bt");
    assert_eq!(p["withheld"], false);
    let sources = p["sources"].as_array().unwrap();
    let names: Vec<&str> = sources
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Mainline DHT", "Nyaa", "Prowlarr"]);
    assert_eq!(sources[0]["first"], true);
    assert_eq!(sources[0]["first_seen_at"], 1_700_000_000);
    assert_eq!(sources[0]["claim"], Value::Null);
    let private: Vec<bool> = sources
        .iter()
        .map(|s| s["private"].as_bool().unwrap())
        .collect();
    assert_eq!(private, [false, false, true]);
    // Nyaa claimed one file of two and another name; no file list.
    assert_eq!(
        sources[1]["claim"],
        json!({
            "file_count": { "claimed": 1, "verified": 2 },
            "matches": false,
            "name": { "claimed": "Public Show S01", "verified": "Public.Show.S01.1080p" },
            "size": null
        })
    );
    assert_eq!(
        sources[2]["claim"]["name"]["claimed"],
        "Private Tracker Title"
    );

    // The private-source torrent: everything, flagged.
    let d = get_as(&f, &format!("/api/v1/torrents/{}", f.hashes[1]), &c).await;
    let sources = d["provenance"]["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0]["plugin"], "prowlarr");
    assert_eq!(sources[0]["private"], true);

    // Hits carry `verified` and the first source.
    let s = get_as(&f, "/api/v1/search?sort=%2Bdiscovered", &c).await;
    let hits = s["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    for h in hits {
        assert_eq!(h["verified"], true);
    }
    assert_eq!(
        hits[0]["source"],
        json!({ "name": "Mainline DHT", "plugin": "dht" })
    );
    assert_eq!(
        hits[1]["source"],
        json!({ "name": "Prowlarr", "plugin": "prowlarr" })
    );

    // The facets: every source by name, both items verified on `bt`.
    let fs = get_as(&f, "/api/v1/facets", &c).await;
    let count = |facet: &str, v: &str| {
        fs["facets"][facet]["values"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["value"] == v)
            .map_or(0, |x| x["count"].as_u64().unwrap())
    };
    assert_eq!(count("source", "dht"), 1);
    assert_eq!(count("source", "nyaa"), 1);
    assert_eq!(count("source", "prowlarr"), 2);
    assert_eq!(count("verified", "yes"), 2);
    assert_eq!(count("verified", "no"), 0);
    assert_eq!(count("network", "bt"), 2);
    assert_eq!(fs["source_names"]["prowlarr"], "Prowlarr");
    // The search hides unverified items by default: the facet's own
    // selection.
    let yes = fs["facets"]["verified"]["values"][0].clone();
    assert_eq!(yes["value"], "yes");
    assert_eq!(yes["selected"], true);
}

/// A key with the search scope reads search, facets and detail
/// (APISEC-01) as a public caller (§18.7): never a private source's name
/// or claim, and a private-source torrent is no torrent at all. A feed
/// token is a token on feed routes only, so it's no session here.
#[tokio::test]
async fn keys_and_tokens_never_reach_private_provenance() {
    let f = fixture();
    let c = signed_in(&f).await;
    let key = make_key(&f, &c, "api_key").await;
    let token = make_key(&f, &c, "feed_token").await;
    let bearer = format!("Bearer {key}");
    let private = format!("/api/v1/torrents/{}", f.hashes[1]);
    for uri in [
        "/api/v1/search".to_string(),
        "/api/v1/facets".to_string(),
        format!("/api/v1/torrents/{}", f.hashes[0]),
        private.clone(),
    ] {
        let sep = if uri.contains('?') { '&' } else { '?' };
        for r in [
            send(
                &f,
                req(
                    Method::GET,
                    &uri,
                    &[(header::AUTHORIZATION, bearer.as_str())],
                    None,
                ),
            )
            .await,
            send(
                &f,
                req(Method::GET, &format!("{uri}{sep}apikey={key}"), &[], None),
            )
            .await,
        ] {
            let want = if uri == private {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            };
            assert_eq!(r.status, want, "{uri}: {}", r.text);
            for s in SECRET {
                assert!(!r.text.contains(s), "{uri}: {s} in {}", r.text);
            }
        }
        let r = send(
            &f,
            req(Method::GET, &format!("{uri}{sep}token={token}"), &[], None),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{uri}: {}", r.text);
        for s in SECRET.iter().chain(&["nyaa", "provenance"]) {
            assert!(!r.text.contains(s), "{uri}: {s} in {}", r.text);
        }
    }
}

/// `source:` from a key names public sources only (APISEC-01): the index
/// holds every finder's id, so a private one would list what it found
/// and show it's configured. A private id, an unknown one and one no
/// source ever had get one identical refusal; a public source works, and
/// the session asks for any.
#[tokio::test]
async fn a_key_searches_public_sources_only() {
    let f = fixture();
    let c = signed_in(&f).await;
    let key = make_key(&f, &c, "api_key").await;
    let as_key = |uri: String| {
        req(
            Method::GET,
            &uri,
            &[(header::HeaderName::from_static("x-api-key"), key.as_str())],
            None,
        )
    };
    for route in ["search", "facets"] {
        let mut refusals = Vec::new();
        for q in [
            "source:prowlarr",
            "source:ghostsource",
            "source:gone",
            "source:dht+OR+source:prowlarr",
            "public+-source:prowlarr",
            "source:never-registered",
        ] {
            let r = send(&f, as_key(format!("/api/v1/{route}?q={q}"))).await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{route} {q}: {}", r.text);
            assert_eq!(r.json()["error"]["code"], "key_source", "{route} {q}");
            for s in SECRET {
                assert!(!r.text.contains(s), "{route} {q}: {s} in {}", r.text);
            }
            refusals.push(r.text);
        }
        assert!(refusals.windows(2).all(|w| w[0] == w[1]), "{refusals:#?}");
        for q in ["source:dht", "source:nyaa", "source:DHT"] {
            let r = send(&f, as_key(format!("/api/v1/{route}?q={q}"))).await;
            assert_eq!(r.status, StatusCode::OK, "{route} {q}: {}", r.text);
        }
        let r = send(
            &f,
            req(
                Method::GET,
                &format!("/api/v1/{route}?q=source:prowlarr"),
                &[(header::COOKIE, c.as_str())],
                None,
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{route}: {}", r.text);
    }
}

/// A source that's purged, or being purged, is no source a key names:
/// `source:` gets the refusal any non-public source gets, and its facet
/// lists it nowhere. Once purged, nothing in the index is under it.
#[tokio::test]
async fn a_purged_source_is_no_key_scope() {
    for (state, pending) in [("purged", false), ("disabled", true)] {
        let f = fixture_on(
            false,
            false,
            FakeOps {
                nyaa: (state, pending),
            },
        );
        let c = signed_in(&f).await;
        let key = make_key(&f, &c, "api_key").await;
        let as_key = |uri: String| {
            req(
                Method::GET,
                &uri,
                &[(header::HeaderName::from_static("x-api-key"), key.as_str())],
                None,
            )
        };
        let refusal = send(&f, as_key("/api/v1/search?q=source:prowlarr".into())).await;
        for route in ["search", "facets"] {
            let r = send(&f, as_key(format!("/api/v1/{route}?q=source:nyaa"))).await;
            assert_eq!(
                r.status,
                StatusCode::BAD_REQUEST,
                "{state} {route}: {}",
                r.text
            );
            if route == "search" {
                assert_eq!(r.text, refusal.text, "{state}");
            }
            let r = send(&f, as_key(format!("/api/v1/{route}?q=source:dht"))).await;
            assert_eq!(r.status, StatusCode::OK, "{state} {route}: {}", r.text);
        }
        let r = send(&f, as_key("/api/v1/facets".into())).await;
        let values = r.json()["facets"]["source"]["values"].clone();
        assert!(
            values
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["value"] != "nyaa"),
            "{state}: {values}"
        );
        if state == "purged" {
            let s = get_as(&f, "/api/v1/search?q=source:nyaa", &c).await;
            assert_eq!(s["total"], 0, "{s}");
            let s = get_as(&f, "/api/v1/search?q=source:dht", &c).await;
            assert_eq!(s["total"], 1, "{s}");
        }
    }
}

/// A purge begun while the app runs takes the source out of a key's
/// scope from the next request, whatever the pipeline listed before.
#[tokio::test]
async fn a_source_being_purged_is_no_key_scope() {
    let f = fixture();
    let c = signed_in(&f).await;
    let key = make_key(&f, &c, "api_key").await;
    let as_key = |uri: &str| {
        req(
            Method::GET,
            uri,
            &[(header::HeaderName::from_static("x-api-key"), key.as_str())],
            None,
        )
    };
    let r = send(&f, as_key("/api/v1/search?q=source:nyaa")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    {
        let mut store = Store::open(f._dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let nyaa = store
            .sources()
            .unwrap()
            .into_iter()
            .find(|s| s.plugin == "nyaa")
            .unwrap()
            .id;
        store
            .set_source_state(nyaa, lodestar_store::SourceState::Disabled)
            .unwrap();
        store.begin_source_purge(nyaa, 1_700_000_500).unwrap();
    }
    let refused = |r: &Reply| {
        r.status == StatusCode::BAD_REQUEST && r.json()["error"]["code"] == "key_source"
    };
    for route in ["search", "facets"] {
        let r = send(&f, as_key(&format!("/api/v1/{route}?q=source:nyaa"))).await;
        assert!(refused(&r), "{route}: {}", r.text);
    }
    // Purged, by the store alone: the listing says enabled.
    {
        let mut store = Store::open(f._dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let nyaa = store
            .sources()
            .unwrap()
            .into_iter()
            .find(|s| s.plugin == "nyaa")
            .unwrap()
            .id;
        store.finish_source_purge(nyaa, 1_700_000_600).unwrap();
        assert_eq!(
            store
                .sources()
                .unwrap()
                .into_iter()
                .find(|s| s.id == nyaa)
                .unwrap()
                .state,
            lodestar_store::SourceState::Purged
        );
    }
    let r = send(&f, as_key("/api/v1/search?q=source:nyaa")).await;
    assert!(refused(&r), "{}", r.text);
}

/// An import (never hashed here, `verified:imported`) is in a key's view,
/// as Torznab serves one: its detail and files open, and the key's search
/// finds it, as the session's does. A remote worker's unhashed find
/// isn't: the same 404 as a hash nobody has, and nothing counted.
#[tokio::test]
async fn a_key_sees_an_import() {
    let f = fixture_with(true, true);
    let c = signed_in(&f).await;
    let key = make_key(&f, &c, "api_key").await;
    let imported = f.imported.clone().unwrap();
    let remote = f.remote.clone().unwrap();
    let as_key = |uri: &str| {
        req(
            Method::GET,
            uri,
            &[(header::HeaderName::from_static("x-api-key"), key.as_str())],
            None,
        )
    };
    let unknown = "cd".repeat(20);
    for tail in ["", "/files"] {
        let r = send(&f, as_key(&format!("/api/v1/torrents/{imported}{tail}"))).await;
        assert_eq!(r.status, StatusCode::OK, "{tail}: {}", r.text);
        let r = send(&f, as_key(&format!("/api/v1/torrents/{remote}{tail}"))).await;
        let none = send(&f, as_key(&format!("/api/v1/torrents/{unknown}{tail}"))).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{tail}: {}", r.text);
        assert_eq!(r.text, none.text, "{tail}");
    }
    let r = send(&f, as_key("/api/v1/search?q=Imported.Library.Item")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["total"], 1, "{}", r.text);
    assert_eq!(r.json()["hits"][0]["imported"], true, "{}", r.text);
    let r = send(&f, as_key("/api/v1/search?q=Remote.Worker.Find")).await;
    assert_eq!(r.json()["total"], 0, "{}", r.text);
    let s = get_as(&f, "/api/v1/search?q=Imported.Library.Item", &c).await;
    assert_eq!(s["total"], 1, "{s}");
}

/// A key's source facet counts only public sources; a session counts
/// every source.
#[tokio::test]
async fn a_keys_source_facet_counts_public_sources() {
    let f = fixture_with(true, true);
    let c = signed_in(&f).await;
    let key = make_key(&f, &c, "api_key").await;
    let facet = |v: &Value| v["facets"]["source"].clone();
    for q in ["", "?q=public", "?limit.source=1"] {
        let uri = format!("/api/v1/facets{q}");
        let r = send(
            &f,
            req(
                Method::GET,
                &uri,
                &[(header::HeaderName::from_static("x-api-key"), key.as_str())],
                None,
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{q}: {}", r.text);
        let got = facet(&r.json());
        let listed: Vec<&str> = got["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["value"].as_str().unwrap())
            .collect();
        assert!(
            listed.iter().all(|v| ["dht", "nyaa"].contains(v)),
            "{q}: {got}"
        );
        let public_count = ["dht", "nyaa"]
            .iter()
            .filter(|p| {
                got["values"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["value"] == **p && v["count"].as_u64() > Some(0))
            })
            .count() as u64;
        let other = got["other"].as_u64().unwrap();
        assert!(
            got["distinct"].as_u64().unwrap() <= public_count + u64::from(other > 0),
            "{q}: {got}"
        );
        for s in SECRET {
            assert!(!r.text.contains(s), "{q}: {s} in {}", r.text);
        }
        let session = facet(&get_as(&f, &uri, &c).await);
        assert!(
            session["distinct"].as_u64() > got["distinct"].as_u64(),
            "{q}: the session counts more sources: {session} {got}"
        );
    }
}

/// A key's negated public source stays in its view: it counts only what
/// the key's own search shows, and a negated id that isn't public gets
/// the same refusal as a positive one.
#[tokio::test]
async fn a_keys_negated_source_stays_in_its_view() {
    let f = fixture_with(true, true);
    let c = signed_in(&f).await;
    let key = make_key(&f, &c, "api_key").await;
    let as_key = |uri: String| {
        req(
            Method::GET,
            &uri,
            &[(header::HeaderName::from_static("x-api-key"), key.as_str())],
            None,
        )
    };
    let total = |v: &Value| v["total"].as_u64().unwrap();
    let all = send(&f, as_key("/api/v1/search".into())).await.json();
    for p in ["dht", "nyaa"] {
        let with = send(&f, as_key(format!("/api/v1/search?q=source:{p}")))
            .await
            .json();
        let without = send(&f, as_key(format!("/api/v1/search?q=-source:{p}")))
            .await
            .json();
        assert_eq!(total(&with) + total(&without), total(&all), "{p}");
        assert_eq!(
            without["hits"].as_array().unwrap().len() as u64,
            total(&without),
            "{p}: {without}"
        );
        for s in ["Members.Only", "Remote.Worker"] {
            assert!(!without.to_string().contains(s), "{p}: {without}");
        }
        let session = get_as(&f, &format!("/api/v1/search?q=-source:{p}"), &c).await;
        assert!(total(&session) > total(&without), "{p}: {session}");
    }
    let refusal = send(&f, as_key("/api/v1/search?q=source:prowlarr".into())).await;
    for q in [
        "-source:prowlarr",
        "-source:never-registered",
        "public+-source:gone",
    ] {
        let r = send(&f, as_key(format!("/api/v1/search?q={q}"))).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{q}: {}", r.text);
        assert_eq!(r.text, refusal.text, "{q}");
    }
}

#[tokio::test]
async fn a_feed_never_names_a_source() {
    let f = fixture();
    let c = signed_in(&f).await;
    let token = make_key(&f, &c, "feed_token").await;
    let r = send(
        &f,
        req(
            Method::GET,
            &format!("/api/v1/feeds/{}?token={token}", f.saved_search),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    // The public torrent is there; the private-source one isn't (§18.7).
    assert!(r.text.contains("Public.Show.S01.1080p"), "{}", r.text);
    assert!(!r.text.contains("Members.Only"), "{}", r.text);
    for s in SECRET.iter().chain(&["nyaa", "Nyaa", "Mainline DHT"]) {
        assert!(!r.text.contains(s), "{s} in {}", r.text);
    }
}

#[tokio::test]
async fn an_export_carries_no_provenance() {
    let f = fixture();
    let c = signed_in(&f).await;
    let r = send(
        &f,
        req(
            Method::GET,
            "/api/v1/export?format=json",
            &[(header::COOKIE, c.as_str())],
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    // One row: the private-source torrent is never exported (§18.7).
    let rows: Vec<Value> = r
        .text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v.get("trailer").is_none())
        .collect();
    assert_eq!(rows.len(), 1, "{}", r.text);
    for key in ["source", "verified", "provenance"] {
        assert!(rows[0].get(key).is_none(), "{key} in {}", r.text);
    }
    for s in SECRET.iter().chain(&["nyaa", "Mainline DHT"]) {
        assert!(!r.text.contains(s), "{s} in {}", r.text);
    }
    // And it's not a field one can ask for.
    let r = send(
        &f,
        req(
            Method::GET,
            "/api/v1/export?format=json&fields=name,source",
            &[(header::COOKIE, c.as_str())],
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
}

/// X-import-verified-no: an import from another indexer's database is
/// shown by default, but neither a search hit nor the detail says it's
/// verified; a crawled torrent still is.
#[tokio::test]
async fn an_import_is_shown_but_never_called_verified() {
    let f = fixture_with(true, false);
    let c = signed_in(&f).await;
    let imported = f.imported.clone().unwrap();
    let s = get_as(&f, "/api/v1/search?sort=%2Bdiscovered", &c).await;
    let hits = s["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 3, "shown by default: {hits:?}");
    let hit = |hash: &str| {
        hits.iter()
            .find(|h| h["hash"] == hash)
            .unwrap_or_else(|| panic!("{hash} in {hits:?}"))
            .clone()
    };
    let i = hit(&imported);
    assert_eq!(
        (&i["verified"], &i["imported"]),
        (&json!(false), &json!(true))
    );
    let v = hit(&f.hashes[0]);
    assert_eq!(v["verified"], true);
    assert!(v.get("imported").is_none(), "{v}");
    // `verified:yes` leaves it out; `verified:imported` finds it alone.
    let yes = get_as(&f, "/api/v1/search?q=verified%3Ayes", &c).await;
    assert_eq!(yes["hits"].as_array().unwrap().len(), 2);
    let only = get_as(&f, "/api/v1/search?q=verified%3Aimported", &c).await;
    let only = only["hits"].as_array().unwrap();
    assert_eq!(only.len(), 1);
    assert_eq!(only[0]["hash"], imported.as_str());

    let d = get_as(&f, &format!("/api/v1/torrents/{imported}"), &c).await;
    assert_eq!(
        (&d["provenance"]["verified"], &d["provenance"]["imported"]),
        (&json!(false), &json!(true))
    );
    let d = get_as(&f, &format!("/api/v1/torrents/{}", f.hashes[0]), &c).await;
    assert_eq!(d["provenance"]["verified"], true);
    assert!(d["provenance"].get("imported").is_none());
}

/// X-remote-verified: a remote worker's find (`REMOTE_UNVERIFIED`, WK-9)
/// has an info dict, but the coordinator never hashed it to its key, so
/// until WK-13 re-verifies it the hit and the detail say what its index
/// value says: `imported`, never verified.
#[tokio::test]
async fn a_remote_workers_find_is_shown_but_never_called_verified() {
    let f = fixture_with(false, true);
    let c = signed_in(&f).await;
    let remote = f.remote.clone().unwrap();
    let s = get_as(&f, "/api/v1/search?sort=%2Bdiscovered", &c).await;
    let hits = s["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 3, "shown by default: {hits:?}");
    let r = hits
        .iter()
        .find(|h| h["hash"] == remote.as_str())
        .unwrap_or_else(|| panic!("{remote} in {hits:?}"));
    assert_eq!(
        (&r["verified"], &r["imported"]),
        (&json!(false), &json!(true))
    );
    // Its index value agrees: `verified:imported` finds it alone, and
    // `verified:yes` leaves it out.
    let only = get_as(&f, "/api/v1/search?q=verified%3Aimported", &c).await;
    let only = only["hits"].as_array().unwrap();
    assert_eq!(only.len(), 1, "{only:?}");
    assert_eq!(only[0]["hash"], remote.as_str());
    assert_eq!(only[0]["imported"], true);
    let yes = get_as(&f, "/api/v1/search?q=verified%3Ayes", &c).await;
    let yes = yes["hits"].as_array().unwrap();
    assert_eq!(yes.len(), 2, "{yes:?}");
    assert!(yes.iter().all(|h| h["verified"] == true), "{yes:?}");

    let d = get_as(&f, &format!("/api/v1/torrents/{remote}"), &c).await;
    assert_eq!(
        (&d["provenance"]["verified"], &d["provenance"]["imported"]),
        (&json!(false), &json!(true))
    );
}
