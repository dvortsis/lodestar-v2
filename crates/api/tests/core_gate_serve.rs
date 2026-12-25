//! Through the router: while a change that makes the core hold more is
//! judged (a core rule switched on, an override list entry taken out),
//! the store serves a stored torrent once the core re-judge has judged it
//! (`Store::serves`). Search, a torrent's own page, an alert's feed,
//! Torznab and export serve none until the pass reaches them, return in
//! id order as it does, and serve every one once it finishes. The same
//! query's totals and facet counts follow at each step.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use lodestar_api::export::{ExportAdult, ExportConfig};
use lodestar_api::keys::{self, scope};
use lodestar_api::testing::router;
use lodestar_api::torznab::TorznabAdult;
use lodestar_api::{AdultVisibility, ApiState, Auth};
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_classify::Correction;
use lodestar_metainfo::Info;
use lodestar_search::SearchIndex;
use lodestar_store::{
    CorePass, KeyKind, NewApiKey, NewTorrent, SavedSearchInput, SearchHits, SourceId, Store,
    StoreConfig,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";
const FIRST: &str = "Big.Buck.Bunny.2008.1080p.mkv";
const SECOND: &str = "Bunny.Tales.2010.720p.mkv";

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
    ids: Vec<i64>,
    hashes: Vec<[u8; 20]>,
    alert: i64,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let raws = [raw(FIRST), raw(SECOND)];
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
    for id in &ids {
        let row = store.torrent(*id).unwrap().unwrap();
        let tree = store.files(*id).unwrap().unwrap();
        let files = lodestar_classify::file_infos(
            &tree.files,
            tree.encoding,
            lodestar_store::hold_sig::layout(row.piece_len, row.flags),
        );
        let (e, _) =
            lodestar_filter::reclassify::enrich_corrected(&row.name, &files, Correction::default());
        store.set_enrichments(&[(*id, e)]).unwrap();
    }
    let ast = serde_json::to_string(&lodestar_search::parse("bunny").unwrap()).unwrap();
    let alert = store
        .create_saved_search(
            &SavedSearchInput {
                name: "bunny",
                query: "bunny",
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
    store
        .record_percolation(
            ids[1],
            &[SearchHits {
                saved_search_id: alert,
                torrent_ids: &ids,
            }],
            1_700_000_500,
        )
        .unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut writer = index.writer(15 << 20).unwrap();
    writer.catch_up(&mut store, 100).unwrap();
    writer.commit().unwrap();
    index.titles().rebuild_from(&store).unwrap();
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
        .layer(Extension(TorznabAdult(AdultVisibility::follow(|| false))))
        .layer(Extension(ExportConfig::default()))
        .layer(Extension(ExportAdult(AdultVisibility::follow(|| false))));
    Fixture {
        app,
        auth,
        users,
        store,
        writer,
        ids,
        hashes: infos.iter().map(|i| i.primary_hash().0).collect(),
        alert,
        _dir: dir,
    }
}

async fn call(app: &Router, mut req: Request<Body>) -> (StatusCode, Option<String>, String) {
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 0, 9, 2], 1))));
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

async fn get(f: &Fixture, cookie: Option<&str>, uri: &str) -> (StatusCode, String) {
    let mut req = Request::get(uri);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    let (status, _, body) = call(&f.app, req.body(Body::empty()).unwrap()).await;
    (status, body)
}

/// Which of the two torrents each path serves: search, each one's own
/// page, the alert's feed, Torznab and export.
struct Served {
    /// The search's total, its type facet's counts summed, and Torznab's
    /// total: each counts only what's served.
    counts: [u64; 3],
    search: [bool; 2],
    detail: [bool; 2],
    feed: [bool; 2],
    torznab: [bool; 2],
    export: [bool; 2],
}

async fn served(f: &Fixture, cookie: &str, key: &str) -> Served {
    let names = |body: &str| [body.contains(FIRST), body.contains(SECOND)];
    let (status, body) = get(f, Some(cookie), "/api/v1/search?q=bunny&hidden=true").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let hits: Vec<String> = v["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["name"].as_str().unwrap().to_owned())
        .collect();
    let search = [
        hits.iter().any(|n| n == FIRST),
        hits.iter().any(|n| n == SECOND),
    ];
    let total = v["total"].as_u64().unwrap();
    let (status, body) = get(f, Some(cookie), "/api/v1/facets?q=bunny&hidden=true").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let facets: u64 = v["facets"]["type"]["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["count"].as_u64().unwrap())
        .sum();
    let mut detail = [false; 2];
    for (i, hash) in f.hashes.iter().enumerate() {
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        let (status, _) = get(f, Some(cookie), &format!("/api/v1/torrents/{hex}")).await;
        detail[i] = status == StatusCode::OK;
    }
    let (status, body) = get(f, Some(cookie), &format!("/api/v1/feeds/{}", f.alert)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let feed = names(&body);
    let (status, body) = get(
        f,
        None,
        &format!("/api/v1/torznab/api?t=search&q=bunny&apikey={key}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let torznab = names(&body);
    let torznab_total: u64 = body
        .split("total=\"")
        .nth(1)
        .and_then(|t| t.split('"').next())
        .unwrap()
        .parse()
        .unwrap();
    let (status, body) = get(
        f,
        Some(cookie),
        "/api/v1/export?q=bunny&format=json&fields=name",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let export = names(&body);
    Served {
        counts: [total, facets, torznab_total],
        search,
        detail,
        feed,
        torznab,
        export,
    }
}

fn assert_served(s: &Served, want: [bool; 2], when: &str) {
    let n = want.iter().filter(|w| **w).count() as u64;
    assert_eq!(
        s.counts, [n; 3],
        "search total, facets, torznab total, {when}"
    );
    assert_eq!(s.search, want, "search, {when}");
    assert_eq!(s.detail, want, "detail, {when}");
    assert_eq!(s.feed, want, "feed, {when}");
    assert_eq!(s.torznab, want, "torznab, {when}");
    assert_eq!(s.export, want, "export, {when}");
}

/// The core re-judge in its second phase, finished up to `after`, with
/// every claim judged.
fn pass_reached(store: &mut Store, after: i64) {
    store
        .set_core_gate_claims(lodestar_store::GATE_DONE, i64::MAX)
        .unwrap();
    let pass = store
        .core_rejudge_due(lodestar_filter::CORE_VERSION)
        .unwrap()
        .unwrap();
    store
        .set_core_rejudge(
            lodestar_filter::CORE_VERSION,
            &CorePass {
                phase: 2,
                after,
                ..pass
            },
        )
        .unwrap();
}

#[tokio::test]
async fn a_core_rule_switched_on_serves_what_the_re_judge_has_judged() {
    let mut f = fixture();
    let cookie = session(&f).await;
    let key = torznab_key(&f);
    f.store.set_core_switch("CS-3a", false).unwrap();
    assert_served(&served(&f, &cookie, &key).await, [true, true], "before");

    f.store.set_core_switch("CS-3a", true).unwrap();
    assert_served(&served(&f, &cookie, &key).await, [false, false], "at once");

    // Indexed again meanwhile, they stay in the index.
    f.store
        .connection()
        .execute(
            "INSERT INTO reindex_log (torrent_id) SELECT id FROM torrents",
            [],
        )
        .unwrap();
    f.writer.catch_up(&mut f.store, 100).unwrap();
    f.writer.commit().unwrap();

    // The pass's first phase serves none; its second, in id order.
    let pass = f
        .store
        .core_rejudge_due(lodestar_filter::CORE_VERSION)
        .unwrap()
        .unwrap();
    f.store
        .set_core_rejudge(
            lodestar_filter::CORE_VERSION,
            &CorePass {
                after: f.ids[1],
                ..pass
            },
        )
        .unwrap();
    assert_served(&served(&f, &cookie, &key).await, [false, false], "phase 1");
    pass_reached(&mut f.store, f.ids[0]);
    assert_served(&served(&f, &cookie, &key).await, [true, false], "phase 2");

    f.store
        .finish_core_rejudge(lodestar_filter::CORE_VERSION)
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let s = served(&f, &cookie, &key).await;
        if s.search == [true, true] {
            assert_served(&s, [true, true], "finished");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "search lost them");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// As above, with the re-judge over first: the claims move the same gate.
#[tokio::test]
async fn a_core_rule_switched_on_serves_what_the_claims_have_reached() {
    let mut f = fixture();
    let cookie = session(&f).await;
    let key = torznab_key(&f);
    f.store.set_core_switch("CS-3a", false).unwrap();
    f.store.set_core_switch("CS-3a", true).unwrap();
    f.store
        .finish_core_rejudge(lodestar_filter::CORE_VERSION)
        .unwrap();
    assert_served(&served(&f, &cookie, &key).await, [false, false], "none");
    f.store.set_core_gate_claims(f.ids[0], i64::MAX).unwrap();
    assert_served(&served(&f, &cookie, &key).await, [true, false], "one");
    f.store
        .set_core_gate_claims(lodestar_store::GATE_DONE, i64::MAX)
        .unwrap();
    assert_served(&served(&f, &cookie, &key).await, [true, true], "both");
}

#[tokio::test]
async fn an_override_entry_taken_out_serves_what_the_re_judge_has_judged() {
    let mut f = fixture();
    let cookie = session(&f).await;
    let key = torznab_key(&f);
    let id = f
        .store
        .add_override(0, &f.hashes[0], 0, None, 1_700_000_000, None, None)
        .unwrap();
    f.store
        .finish_core_rejudge(lodestar_filter::CORE_VERSION)
        .unwrap();
    assert_served(&served(&f, &cookie, &key).await, [true, true], "before");

    assert!(f.store.remove_override(id).unwrap());
    assert_served(&served(&f, &cookie, &key).await, [false, false], "at once");
    pass_reached(&mut f.store, f.ids[1]);
    assert_served(&served(&f, &cookie, &key).await, [true, true], "judged");
}

/// `/suggest?q=…`: each suggestion's kind and text.
async fn suggest(f: &Fixture, cookie: &str, q: &str) -> Vec<(String, String)> {
    let q: String = q
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    let (status, body) = get(f, Some(cookie), &format!("/api/v1/suggest?q={q}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            let kind = i["kind"].as_str().unwrap().to_owned();
            (kind, i["text"].as_str().unwrap_or_default().to_lowercase())
        })
        .collect()
}

/// Suggestions follow the core gate as search does: a torrent it holds
/// back gives no word, tag value or title, even from a title set built
/// while it was served, and its title is offered again once the gate
/// lifts, with no new build.
#[tokio::test]
async fn suggestions_leave_out_what_the_core_gate_holds_back() {
    let mut f = fixture();
    let cookie = session(&f).await;
    let has = |items: &[(String, String)], kind: &str, text: &str| {
        items.iter().any(|(k, t)| k == kind && t.contains(text))
    };
    let (values, titles, words) = (
        suggest(&f, &cookie, "res:").await,
        suggest(&f, &cookie, "bunny t").await,
        suggest(&f, &cookie, "tals ").await,
    );
    assert!(has(&values, "value", "720p") && has(&values, "value", "1080p"));
    assert!(has(&titles, "title", "tales"), "{titles:?}");
    assert!(has(&words, "did_you_mean", "tales"), "{words:?}");

    f.store.set_core_switch("CS-3a", false).unwrap();
    f.store.set_core_switch("CS-3a", true).unwrap();
    pass_reached(&mut f.store, f.ids[0]);
    let (values, titles, words) = (
        suggest(&f, &cookie, "res:").await,
        suggest(&f, &cookie, "bunny t").await,
        suggest(&f, &cookie, "tals ").await,
    );
    assert!(has(&values, "value", "1080p"), "the first, served");
    assert!(!has(&values, "value", "720p"), "{values:?}");
    assert!(!has(&titles, "title", "tales"), "{titles:?}");
    assert!(!has(&words, "did_you_mean", "tales"), "{words:?}");

    // Once the re-judge finishes, every title is offered, with no build.
    f.store
        .finish_core_rejudge(lodestar_filter::CORE_VERSION)
        .unwrap();
    let titles = suggest(&f, &cookie, "bunny t").await;
    assert!(has(&titles, "title", "tales"), "{titles:?}");
}

/// A search's cursor stays good as the core gate's bound moves: the next
/// page answers, and serves nothing past where the gate stands.
#[tokio::test]
async fn a_cursor_outlasts_the_core_gate_moving() {
    let mut f = fixture();
    let cookie = session(&f).await;
    f.store.set_core_switch("CS-3a", false).unwrap();
    f.store.set_core_switch("CS-3a", true).unwrap();
    pass_reached(&mut f.store, f.ids[1]);
    let (status, body) = get(&f, Some(&cookie), "/api/v1/search?q=bunny&limit=1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["total"], 2);
    let cursor = v["next_cursor"].as_str().unwrap().to_owned();
    // Another change: the gate starts over, and serves the first only.
    f.store.set_core_switch("CS-3a", false).unwrap();
    f.store.set_core_switch("CS-3a", true).unwrap();
    pass_reached(&mut f.store, f.ids[0]);
    let (status, body) = get(
        &f,
        Some(&cookie),
        &format!("/api/v1/search?q=bunny&limit=1&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains(SECOND), "{body}");
}
