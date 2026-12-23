//! X-filter03-fix-b through the router: a torrent stored under a hash a
//! dropping list adds waits to be judged, and while it waits nothing
//! serves it: not `/search` (with hidden torrents shown too), not Torznab,
//! not its own page by hash. Its count and facet values drop once the
//! index commits the re-index log, and once judged it's served again.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use lodestar_api::keys::{self, scope};
use lodestar_api::testing::router;
use lodestar_api::torznab::TorznabAdult;
use lodestar_api::{AdultVisibility, ApiState, Auth};
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_classify::Correction;
use lodestar_metainfo::Info;
use lodestar_search::SearchIndex;
use lodestar_store::{
    KeyKind, NewApiKey, NewSubscription, NewTorrent, Refresh, SourceId, Store, StoreConfig,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";
const HELD: &str = "Big.Buck.Bunny.2008.1080p.mkv";
const KEPT: &str = "Bunny.Tales.2010.720p.mkv";

fn raw(name: &str) -> Vec<u8> {
    let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    to_vec(&OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(1 << 30)),
            (b"name".to_vec(), b(name)),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 16)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .collect(),
    ))
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    users: Arc<Mutex<Store>>,
    store: Store,
    writer: lodestar_search::Indexer,
    held: [u8; 20],
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let raws = [raw(HELD), raw(KEPT)];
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
    for id in ids {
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
    let index = SearchIndex::in_memory().unwrap();
    let mut writer = index.writer(15 << 20).unwrap();
    writer.catch_up(&mut store, 100).unwrap();
    writer.commit().unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let users = Arc::new(Mutex::new(
        Store::open(&db, StoreConfig::default()).unwrap(),
    ));
    let app = Router::new()
        .nest(
            "/api/v1",
            router(ApiState {
                auth: auth.clone(),
                index: Some(index.into()),
                reader: Arc::new(Mutex::new(
                    Store::open_reader(&db, StoreConfig::default()).unwrap(),
                )),
                filters: None,
                settings: None,
                adult: AdultVisibility::follow(|| false),
                ops: None,
                insights: None,
                user_data: Some(users.clone()),
                hot: None,
                events: None,
            }),
        )
        .layer(Extension(TorznabAdult(AdultVisibility::follow(|| false))));
    Fixture {
        app,
        auth,
        users,
        store,
        writer,
        held: infos[0].primary_hash().0,
        _dir: dir,
    }
}

async fn call(app: &Router, mut req: Request<Body>) -> (StatusCode, Option<String>, String) {
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 0, 9, 1], 1))));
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

async fn session(f: &Fixture) -> String {
    let token = f.auth.setup_token().unwrap();
    let body = json!({ "token": token, "password": PASSWORD, "notice_version": lodestar_api::legal::NOTICE_VERSION });
    let req = Request::post("/api/v1/setup")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (status, cookie, _) = call(&f.app, req).await;
    assert_eq!(status, StatusCode::OK);
    cookie.unwrap()
}

fn torznab_key(f: &Fixture) -> String {
    let m = keys::mint(KeyKind::ApiKey).unwrap();
    f.users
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

/// `/search?q=bunny` (`&hidden=true` when `hidden`): its total and the
/// names on the page.
async fn search_with(f: &Fixture, cookie: &str, hidden: bool) -> (u64, Vec<String>) {
    let uri = if hidden {
        "/api/v1/search?q=bunny&hidden=true"
    } else {
        "/api/v1/search?q=bunny"
    };
    let req = Request::get(uri)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = call(&f.app, req).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let names = v["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["name"].as_str().unwrap().to_owned())
        .collect();
    (v["total"].as_u64().unwrap(), names)
}

async fn search(f: &Fixture, cookie: &str) -> (u64, Vec<String>) {
    search_with(f, cookie, false).await
}

/// The torrent's own page, by hash.
async fn detail(f: &Fixture, cookie: &str, hash: [u8; 20]) -> StatusCode {
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    let req = Request::get(format!("/api/v1/torrents/{hex}"))
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    call(&f.app, req).await.0
}

/// `/facets?q=bunny`: every facet value's count, summed over the type
/// facet (each torrent has one type).
async fn facet_total(f: &Fixture, cookie: &str) -> u64 {
    let req = Request::get("/api/v1/facets?q=bunny")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = call(&f.app, req).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    v["facets"]["type"]["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["count"].as_u64().unwrap())
        .sum()
}

/// Torznab's search feed for `bunny`.
async fn torznab(f: &Fixture, key: &str) -> String {
    let req = Request::get(format!("/api/v1/torznab/api?t=search&q=bunny&apikey={key}"))
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = call(&f.app, req).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn dropping_list(store: &mut Store, hash: [u8; 20]) {
    let id = store
        .add_subscription(&NewSubscription {
            url: "https://lists.invalid/plain",
            name: "plain",
            kind: 0,
            format: Some("hashes"),
            action: 4,
            floor: false,
            interval_secs: 86_400,
        })
        .unwrap();
    store
        .record_refresh(
            id,
            1,
            &Refresh::Updated {
                data: &hash,
                entries: 1,
                etag: None,
                last_modified: None,
            },
        )
        .unwrap();
}

#[tokio::test]
async fn a_torrent_waiting_to_be_judged_is_served_nowhere() {
    let mut f = fixture();
    let cookie = session(&f).await;
    let key = torznab_key(&f);
    assert_eq!(search(&f, &cookie).await.0, 2);
    assert_eq!(detail(&f, &cookie, f.held).await, StatusCode::OK);

    // The change returns...
    dropping_list(&mut f.store, f.held);

    // ...and nothing serves it, before the index commits.
    assert_eq!(search(&f, &cookie).await.1, [KEPT]);
    assert_eq!(
        search_with(&f, &cookie, true).await.1,
        [KEPT],
        "nor when hidden are shown"
    );
    let feed = torznab(&f, &key).await;
    assert!(!feed.contains(HELD) && feed.contains(KEPT));
    assert_eq!(detail(&f, &cookie, f.held).await, StatusCode::NOT_FOUND);

    // Counts and facets follow once the index commits the re-index log.
    f.writer.catch_up(&mut f.store, 100).unwrap();
    f.writer.commit().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (total, _) = search(&f, &cookie).await;
        let (shown_too, _) = search_with(&f, &cookie, true).await;
        let facets = facet_total(&f, &cookie).await;
        if total == 1 && shown_too == 1 && facets == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "still counted: total {total}, with hidden {shown_too}, facets {facets}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Judged and let through: served again.
    let id = f
        .store
        .find(&lodestar_metainfo::InfoHash(f.held))
        .unwrap()
        .unwrap();
    let generation = f.store.class_gen().unwrap();
    let epoch = f.store.lists_epoch().unwrap();
    f.store
        .set_rejudged_at(generation, epoch, &[], &[id])
        .unwrap()
        .unwrap();
    assert_eq!(detail(&f, &cookie, f.held).await, StatusCode::OK);
    f.writer.catch_up(&mut f.store, 100).unwrap();
    f.writer.commit().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !search(&f, &cookie).await.1.iter().any(|n| n == HELD) {
        assert!(Instant::now() < deadline, "not served again");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
