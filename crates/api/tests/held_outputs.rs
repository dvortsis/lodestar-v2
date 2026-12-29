//! A held torrent in these outputs (G-v07's outputs gate,
//! `docs/decisions/2026-12-29-X-v07-gates.md`; `held_search.rs` covers
//! search, its counts and its facets): the export formats, the Torznab
//! feeds, an alert's list, badge, RSS feed, event and notification,
//! Discover, a collection's page and the torrent's own page. It's in none
//! of them as soon as the hold's write returns, a release alone brings
//! nothing back, and once it's released and seen again it's an ordinary
//! torrent in all of them. Other versions, sending to a download client
//! and saved items aren't tested here.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use lodestar_api::events::{EventHub, EventSources, EventsConfig};
use lodestar_api::export::ExportAdult;
use lodestar_api::filters::FiltersApi;
use lodestar_api::keys::{self, scope};
use lodestar_api::testing::router;
use lodestar_api::torznab::TorznabAdult;
use lodestar_api::{AdultVisibility, ApiState, Auth, alerts};
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_classify::Correction;
use lodestar_filter::lists::SharedIps;
use lodestar_filter::{Action, Core, CsList, Engine, Handle, HeldSet, Lists, Sealer, Switches};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_search::SearchIndex;
use lodestar_store::{
    Filtered, Held, KeyKind, NewApiKey, NewTorrent, SavedSearchInput, SearchHits, SourceId, Store,
    StoreConfig, WriteBatch,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";
const HELD: &str = "Harbour.Walk.2008.1080p.mkv";
const KEPT: &str = "Harbour.Tales.2010.720p.mkv";
/// Stored last by the pipeline, to show it's done with what came before.
const MARKER: &str = "Marker.Reel.2011.720p.mkv";

fn info_dict(name: &str) -> OwnedValue {
    let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(1 << 20)),
            (b"name".to_vec(), b(name)),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .collect(),
    )
}

/// The torrent as a file, for the pipeline.
fn file(name: &str) -> Vec<u8> {
    to_vec(&OwnedValue::Dict(
        [(b"info".to_vec(), info_dict(name))].into_iter().collect(),
    ))
}

fn hash_of(name: &str) -> InfoHash {
    Info::parse(&to_vec(&info_dict(name)))
        .unwrap()
        .primary_hash()
}

fn hex(h: &[u8]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    store: Arc<Mutex<Store>>,
    writer: lodestar_search::Indexer,
    filters: Arc<FiltersApi>,
    hub: Arc<EventHub>,
    search: i64,
    collection: i64,
    dir: tempfile::TempDir,
}

/// Two stored torrents, both indexed, both matches of one alert (with
/// RSS) and both in one collection. Everything adult is off.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let open = || Store::open(&db, StoreConfig::default()).unwrap();
    let mut store = open();
    let raws = [HELD, KEPT].map(|n| to_vec(&info_dict(n)));
    let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(&raws)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_100,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    let ids: Vec<i64> = store
        .insert(&batch)
        .unwrap()
        .into_iter()
        .map(|i| i.id())
        .collect();
    for &id in &ids {
        let row = store.torrent(id).unwrap().unwrap();
        let tree = store.files(id).unwrap().unwrap();
        let files = lodestar_classify::file_infos(
            &tree.files,
            tree.encoding,
            lodestar_store::hold_sig::layout(row.piece_len, row.flags),
        );
        let (e, _) =
            lodestar_filter::reclassify::enrich_corrected(&row.name, &files, Correction::default());
        store.set_enrichments(&[(id, e)]).unwrap();
    }
    let ast = serde_json::to_string(&lodestar_search::parse("harbour").unwrap()).unwrap();
    let search = store
        .create_saved_search(
            &SavedSearchInput {
                name: "walks",
                query: "harbour",
                ast: &ast,
                sort: None,
                alert: true,
                rss: true,
                channels: 0,
                paused: false,
            },
            0,
            1_700_000_000,
        )
        .unwrap();
    let hits = [SearchHits {
        saved_search_id: search,
        torrent_ids: &ids,
    }];
    store
        .record_percolation(ids[1], &hits, 1_700_000_500)
        .unwrap();
    let collection = store.create_collection("Picks", None, 1).unwrap();
    store.add_to_collection(collection, &ids, 1).unwrap();

    let index = SearchIndex::in_memory().unwrap();
    let mut writer = index.writer(15 << 20).unwrap();
    writer.catch_up(&mut store, 100).unwrap();
    writer.commit().unwrap();

    let off = || AdultVisibility::follow(|| false);
    let hub = EventHub::start(
        EventsConfig::default(),
        EventSources {
            adult: off(),
            ..EventSources::default()
        },
    );
    let filters = Arc::new(FiltersApi {
        store: Arc::new(Mutex::new(open())),
        engine: Arc::new(Handle::new(Engine::new(Core::new(
            Lists::shipped().unwrap(),
            CsList::default(),
            Switches::default(),
        )))),
        held: Arc::new(HeldSet::default()),
        sealer: Some(Arc::new(Sealer::new(&[7; 32]))),
        ips: Arc::new(SharedIps::default()),
        index: Some(index.clone().into()),
        reenrich: Arc::new(AtomicBool::new(false)),
        jobs: Default::default(),
        quarantine_secs: 30 * 86_400,
        shutdown: Default::default(),
        adult_sources: 0,
    });
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let app = Router::new()
        .nest(
            "/api/v1",
            router(ApiState {
                auth: auth.clone(),
                index: Some(index.into()),
                reader: Arc::new(Mutex::new(
                    Store::open_reader(&db, StoreConfig::default()).unwrap(),
                )),
                filters: Some(filters.clone()),
                settings: None,
                adult: off(),
                ops: None,
                insights: None,
                user_data: Some(Arc::new(Mutex::new(open()))),
                hot: None,
                events: None,
            }),
        )
        .layer(Extension(TorznabAdult(off())))
        .layer(Extension(ExportAdult(off())))
        .layer(Extension(hub.clone()));
    Fixture {
        app,
        auth,
        store: Arc::new(Mutex::new(store)),
        writer,
        filters,
        hub,
        search,
        collection,
        dir,
    }
}

/// Each request from a client address of its own, so none is rate-limited.
async fn call(app: &Router, mut req: Request<Body>) -> (StatusCode, Option<String>, String) {
    static NEXT: AtomicU16 = AtomicU16::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed).to_be_bytes();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 0, n[0], n[1]], 1))));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string());
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
        .await
        .unwrap();
    (status, cookie, String::from_utf8(bytes.to_vec()).unwrap())
}

fn get(uri: &str, cookie: &str) -> Request<Body> {
    Request::get(uri)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

fn post(uri: &str, cookie: Option<&str>, body: &Value) -> Request<Body> {
    let mut b = Request::post(uri).header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

async fn session(f: &Fixture) -> String {
    let token = f.auth.setup_token().unwrap();
    let body = json!({ "token": token, "password": PASSWORD, "notice_version": lodestar_api::legal::NOTICE_VERSION });
    let (status, cookie, _) = call(&f.app, post("/api/v1/setup", None, &body)).await;
    assert_eq!(status, StatusCode::OK);
    cookie.unwrap()
}

fn torznab_key(f: &Fixture) -> String {
    let m = keys::mint(KeyKind::ApiKey).unwrap();
    f.store
        .lock()
        .unwrap()
        .create_api_key(
            &NewApiKey {
                kind: KeyKind::ApiKey,
                name: "arr",
                prefix: &m.prefix,
                hash: m.hash,
                scopes: scope::TORZNAB,
                saved_search_id: None,
                expires_at: None,
            },
            0,
        )
        .unwrap();
    m.secret.expose().to_string()
}

/// The tested outputs that list torrents, each with what it's called here.
async fn outputs(f: &Fixture, cookie: &str, key: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let hashes = [HELD, KEPT].map(|n| hex(&hash_of(n).0));
    for format in ["csv", "json", "magnets", "bitmagnet"] {
        // The hash column where a format has columns.
        let fields = matches!(format, "csv" | "json");
        let query = if fields { "&fields=hash,name" } else { "" };
        for from in ["", "&q=harbour", &format!("&collection={}", f.collection)] {
            let uri = format!("/api/v1/export?format={format}{query}{from}");
            let (status, _, body) = call(&f.app, get(&uri, cookie)).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            out.push((uri, body));
        }
        let mut body = json!({ "hashes": hashes, "format": format });
        if fields {
            body["fields"] = json!("hash,name");
        }
        let (status, _, text) = call(&f.app, post("/api/v1/export", Some(cookie), &body)).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        out.push((format!("export of hashes as {format}"), text));
    }
    let search = f.search;
    for uri in [
        // The feed an app polls, with no words, and a search.
        format!("/api/v1/torznab/api?t=search&apikey={key}"),
        format!("/api/v1/torznab/api?t=search&q=harbour&apikey={key}"),
        format!("/api/v1/feeds/{search}"),
        format!("/api/v1/saved-searches/{search}/alerts"),
        "/api/v1/discover".to_owned(),
        collection_page(f),
    ] {
        let (status, _, body) = call(&f.app, get(&uri, cookie)).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        out.push((uri, body));
    }
    // What a notification's senders (ntfy, Discord, email, webhooks) get.
    let store = f.store.lock().unwrap();
    let through =
        store
            .connection()
            .query_row("SELECT coalesce(max(id), 0) + 5 FROM torrents", [], |r| {
                r.get::<_, i64>(0)
            });
    let ids: Vec<i64> = (1..=through.unwrap()).collect();
    let items = alerts::notification_items(&store, &ids, false).unwrap();
    out.push(("notification".to_owned(), format!("{items:?}")));
    out
}

fn collection_page(f: &Fixture) -> String {
    format!("/api/v1/collections/{}", f.collection)
}

/// Whether an output names `name`'s torrent, by name or by hash.
fn names(body: &str, name: &str) -> bool {
    body.contains(name) || body.to_lowercase().contains(&hex(&hash_of(name).0))
}

/// Which outputs name the held torrent; each names the other one, so
/// leaving this one out means something.
async fn naming_it(f: &Fixture, cookie: &str, key: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (what, body) in outputs(f, cookie, key).await {
        assert!(names(&body, KEPT), "{what} lost the other torrent: {body}");
        if names(&body, HELD) {
            found.push(what);
        }
    }
    found
}

async fn unread(f: &Fixture, cookie: &str) -> u64 {
    let (status, _, body) = call(&f.app, get("/api/v1/alerts/unread", cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_str::<Value>(&body).unwrap()["unread"]
        .as_u64()
        .unwrap()
}

/// The torrent's own page and its files.
async fn page(f: &Fixture, cookie: &str) -> [StatusCode; 2] {
    let uri = format!("/api/v1/torrents/{}", hex(&hash_of(HELD).0));
    let detail = call(&f.app, get(&uri, cookie)).await.0;
    let files = call(&f.app, get(&format!("{uri}/files"), cookie)).await.0;
    [detail, files]
}

fn index(f: &mut Fixture) {
    f.writer
        .catch_up(&mut f.store.lock().unwrap(), 100)
        .unwrap();
    f.writer.commit().unwrap();
}

/// Polls for 10 s (standards §2).
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn a_held_torrent_leaves_these_outputs(kind: Held) {
    let mut f = fixture();
    let cookie = session(&f).await;
    let key = torznab_key(&f);
    let hash = hash_of(HELD);

    // While it's stored, each of them names it.
    let all: Vec<String> = outputs(&f, &cookie, &key)
        .await
        .into_iter()
        .map(|(what, _)| what)
        .collect();
    assert_eq!(naming_it(&f, &cookie, &key).await, all);
    assert_eq!(unread(&f, &cookie).await, 2);
    assert_eq!(page(&f, &cookie).await, [StatusCode::OK; 2]);

    // The hold's write returns, and none does: before the index commits...
    let quarantined = kind == Held::Quarantine;
    let sealed = f.filters.sealer.as_ref().unwrap().seal(HELD).unwrap();
    let action = if quarantined {
        Action::Quarantine
    } else {
        Action::Drop
    };
    f.store
        .lock()
        .unwrap()
        .write(&WriteBatch {
            filtered: &[Filtered {
                hashes: &[hash.0],
                rule: "U-1",
                action: action.code(),
                held: Some(kind),
                sealed: quarantined.then_some(&sealed[..]),
                evidence: &[],
                at: 1,
                expires_at: i64::MAX,
                adult_hold: false,
            }],
            ..Default::default()
        })
        .unwrap();
    f.filters.held.insert(hash.0);
    assert!(naming_it(&f, &cookie, &key).await.is_empty());
    assert_eq!(unread(&f, &cookie).await, 1);
    assert_eq!(page(&f, &cookie).await, [StatusCode::NOT_FOUND; 2]);
    // ...and after.
    index(&mut f);
    assert!(naming_it(&f, &cookie, &key).await.is_empty());

    // Seen again while it's held, the pipeline doesn't store it. The
    // marker, sent after it, shows the pipeline is done with it.
    let pipeline = Pipeline::start(
        PipelineConfig {
            flush_every: Duration::from_millis(100),
            batch_wait: Duration::from_millis(20),
            filter: f.filters.engine.clone(),
            held: f.filters.held.clone(),
            sealer: f.filters.sealer.clone(),
            ..PipelineConfig::default()
        },
        Store::open(f.dir.path().join("t.db"), StoreConfig::default()).unwrap(),
        Vec::new(),
    )
    .await
    .unwrap();
    let store = f.store.clone();
    let stored = |h: InfoHash| store.lock().unwrap().find(&h).unwrap();
    for name in [HELD, MARKER] {
        pipeline.uploads().submit(file(name)).await.unwrap();
    }
    until("the marker stored", || stored(hash_of(MARKER)).is_some()).await;
    assert_eq!(stored(hash), None);

    // Released: it may be fetched again, and nothing is put back.
    let body = json!({
        "change": { "op": "release", "hash": hex(&hash.0) },
        "password": PASSWORD,
    });
    let (status, _, text) = call(&f.app, post("/api/v1/filters/apply", Some(&cookie), &body)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    index(&mut f);
    assert!(naming_it(&f, &cookie, &key).await.is_empty());
    assert_eq!(page(&f, &cookie).await, [StatusCode::NOT_FOUND; 2]);

    // Seen again: stored, indexed and matched afresh, as any torrent is.
    pipeline.uploads().submit(file(HELD)).await.unwrap();
    until("the released torrent stored", || stored(hash).is_some()).await;
    pipeline.shutdown().await.unwrap();
    let id = stored(hash).unwrap();
    index(&mut f);
    let hits = [SearchHits {
        saved_search_id: f.search,
        torrent_ids: &[id],
    }];
    let off = AdultVisibility::follow(|| false);
    {
        let mut s = f.store.lock().unwrap();
        let created = s.record_percolation(id, &hits, 1_700_000_900).unwrap();
        assert_eq!(alerts::announce(&f.hub, &s, &created, &off).unwrap(), 1);
    }
    // A collection kept the other one only: it's yours to add again.
    let of_collection = format!("&collection={}", f.collection);
    let want: Vec<String> = all
        .iter()
        .filter(|w| !w.ends_with(&of_collection) && **w != collection_page(&f))
        .cloned()
        .collect();
    assert_eq!(naming_it(&f, &cookie, &key).await, want);
    f.store
        .lock()
        .unwrap()
        .add_to_collection(f.collection, &[id], 2)
        .unwrap();
    assert_eq!(naming_it(&f, &cookie, &key).await, all);
    assert_eq!(unread(&f, &cookie).await, 2);
    assert_eq!(page(&f, &cookie).await, [StatusCode::OK; 2]);
}

#[tokio::test]
async fn a_quarantined_torrent_is_in_none_of_these_until_released_and_seen_again() {
    a_held_torrent_leaves_these_outputs(Held::Quarantine).await;
}

#[tokio::test]
async fn a_dropped_torrent_is_in_none_of_these_until_released_and_seen_again() {
    a_held_torrent_leaves_these_outputs(Held::Tombstone).await;
}

/// A match on a torrent held between the percolation run and its
/// announcement sends no `alerts` event.
#[tokio::test]
async fn a_match_held_before_its_event_is_not_announced() {
    let f = fixture();
    let mut s = f.store.lock().unwrap();
    let id = s.find(&hash_of(HELD)).unwrap().unwrap();
    let ast = serde_json::to_string(&lodestar_search::parse("walk").unwrap()).unwrap();
    let search = s
        .create_saved_search(
            &SavedSearchInput {
                name: "again",
                query: "walk",
                ast: &ast,
                sort: None,
                alert: true,
                rss: false,
                channels: 0,
                paused: false,
            },
            0,
            0,
        )
        .unwrap();
    let hits = [SearchHits {
        saved_search_id: search,
        torrent_ids: &[id],
    }];
    let through = s.find(&hash_of(KEPT)).unwrap().unwrap();
    let created = s.record_percolation(through, &hits, 1).unwrap();
    assert_eq!(created.len(), 1);
    let off = AdultVisibility::follow(|| false);
    // Announced while it's shown, so the silence below means something.
    assert_eq!(alerts::announce(&f.hub, &s, &created, &off).unwrap(), 1);
    s.write(&WriteBatch {
        filtered: &[Filtered {
            hashes: &[hash_of(HELD).0],
            rule: "U-1",
            action: Action::Quarantine.code(),
            held: Some(Held::Quarantine),
            sealed: None,
            evidence: &[],
            at: 1,
            expires_at: i64::MAX,
            adult_hold: false,
        }],
        ..Default::default()
    })
    .unwrap();
    assert_eq!(alerts::announce(&f.hub, &s, &created, &off).unwrap(), 0);
}
