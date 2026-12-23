//! No read route returns an unverified item: every GET the API's own
//! document lists, the reads that take a body, and Torznab, as you and
//! with an API key, asked for the item by its name, its hash, its id and
//! `verified:no`. A stored torrent asked for the same way is the control:
//! the routes that serve torrents do serve it. What has nothing behind it
//! here is listed, so a new route is asked or named.

#[path = "support/purge.rs"]
mod purge;

use std::collections::BTreeSet;

use lodestar_api::ApiState;
use purge::*;

/// The unverified item's key in the fixture.
const KEY: [u8; 20] = [0x5a; 20];

/// Routes not asked: two that stream until the caller leaves, one the
/// fixture has nothing behind, and one that only answers with the query
/// it's given.
const NOT_ASKED: [&str; 4] = ["/events", "/logs/stream", "/parse", "/stats"];

/// The routes the control torrent's name is served on.
const SERVE: [&str; 14] = [
    "/collections/{id}",
    "/discover",
    "/export",
    "/feeds/{id}",
    "/saved-searches/{id}/alerts",
    "/search",
    "/suggest",
    "/torrents/{hash}",
    "/torrents/{hash}/files",
    "/torrents/{hash}/siblings",
    "/user-items",
    "POST /compare",
    "POST /search",
    "torznab",
];

/// The routes that never answer 200 here: their part of the server isn't
/// behind this fixture, or they're asked for something it doesn't have.
/// None reads the unverified tier beyond counting it.
const UNANSWERED: [&str; 29] = [
    "/companions",
    "/companions/{id}",
    "/companions/{id}/install",
    "/companions/{id}/logs",
    "/companions/{id}/remove",
    "/crawler",
    "/digest/preview",
    "/filters/preview/jobs/{id}",
    "/insights/discover",
    "/insights/events",
    "/insights/export.csv",
    "/insights/fetch",
    "/insights/index",
    "/insights/overview",
    "/insights/serve",
    "/insights/understand",
    "/logs",
    "/logs/archive.zip",
    "/logs/files",
    "/logs/files/{name}",
    "/saved-searches",
    "/saved-searches/{id}",
    "/settings",
    "/settings/export",
    "/settings/listeners",
    "/settings/{section}",
    "/system",
    "/updates",
    "/workers/{id}/purge/preview",
];

/// The fixture's app with filtering, and an index with its titles.
fn with_filters(f: &mut Fixture) {
    let db = f._dir.path().join("lodestar.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    // Titles are suggested from enriched torrents.
    let row = store.torrent(f.shared.id).unwrap().unwrap();
    let tree = store.files(row.id).unwrap().unwrap();
    let layout = lodestar_store::hold_sig::layout(row.piece_len, row.flags);
    let (enriched, _) = lodestar_filter::reclassify::enrich_corrected(
        &row.name,
        &lodestar_classify::file_infos(&tree.files, tree.encoding, layout),
        Default::default(),
    );
    store.set_enrichments(&[(row.id, enriched)]).unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    while w.catch_up(&mut store, 100).unwrap() > 0 {}
    w.commit().unwrap();
    index.titles().rebuild_from(&store).unwrap();
    let index: lodestar_search::SearchHandle = index.into();
    let filters = lodestar_api::filters::FiltersApi {
        store: Arc::new(Mutex::new(store)),
        engine: Arc::new(lodestar_pipeline::default_filter()),
        held: Default::default(),
        sealer: None,
        ips: Default::default(),
        index: Some(index.clone()),
        reenrich: Default::default(),
        jobs: Default::default(),
        quarantine_secs: 86_400,
        shutdown: Default::default(),
        adult_sources: 0,
    };
    f.app = Router::new().nest(
        "/api/v1",
        router(ApiState {
            auth: f.auth.clone(),
            index: Some(index),
            reader: Arc::new(Mutex::new(
                Store::open_reader(&db, StoreConfig::default()).unwrap(),
            )),
            filters: Some(Arc::new(filters)),
            hot: None,
            events: None,
            settings: None,
            ops: Some(f.ops.clone() as Arc<dyn OpsApi>),
            user_data: Some(f.store.clone()),
            adult: Default::default(),
            insights: None,
        }),
    );
}

/// Every read, asked about `word` and `hash`: `(route, answer)`.
async fn read_all(f: &Fixture, c: &Callers, word: &str, hash: &str) -> Vec<(String, Reply)> {
    let doc: Value = serde_json::from_str(&lodestar_api::openapi::json()).unwrap();
    let as_you = [(header::COOKIE, c.cookie.as_str())];
    let as_key = [(header::HeaderName::from_static("x-api-key"), c.key.as_str())];
    let asked = [
        word.to_string(),
        hash.to_string(),
        "verified:no".to_string(),
        format!("{word}%20verified:no,yes,imported"),
        String::new(),
    ];
    let mut out = Vec::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        if item.get("get").is_none() || NOT_ASKED.contains(&path.as_str()) {
            continue;
        }
        let mut paths = vec![path.replace("{hash}", hash).replace("{section}", "filters")];
        if path.contains("{id}") {
            // The ids of every torrent, search, collection and item here.
            paths = (1..=8)
                .map(|n| path.replace("{id}", &n.to_string()))
                .collect();
        }
        for p in paths {
            for q in &asked {
                let uri = format!(
                    "/api/v1{p}?q={q}&hidden=true&adult=true&format=json&from=0&to={}",
                    T + 100
                );
                for headers in [&as_you, &as_key] {
                    out.push((path.clone(), f.get(&uri, headers).await));
                }
            }
            // As it's asked with nothing else.
            out.push((path.clone(), f.get(&format!("/api/v1{p}"), &as_you).await));
        }
    }
    for q in [word, hash, "verified:no", ""] {
        for path in ["/search", "/facets"] {
            let body = json!({ "q": q, "hidden": true });
            out.push((
                format!("POST {path}"),
                f.post(&format!("/api/v1{path}"), &c.cookie, body).await,
            ));
        }
        for t in ["search", "movie", "tvsearch"] {
            let uri = format!("/api/v1/torznab/api?t={t}&q={q}&apikey={}", c.key);
            out.push(("torznab".into(), f.get(&uri, &[]).await));
        }
    }
    let body = json!({ "hashes": [hash, f.dht_only.hash] });
    out.push((
        "POST /compare".into(),
        f.post("/api/v1/compare", &c.cookie, body).await,
    ));
    let feed = format!("/api/v1/feeds/{}?token={}", f.saved_search, c.token);
    out.push(("/feeds/{id}".into(), f.get(&feed, &[]).await));
    out
}

/// The routes whose answers hold `needle`, in any case.
fn routes(answers: &[(String, Reply)], needle: &str) -> BTreeSet<String> {
    answers
        .iter()
        .filter(|(_, r)| {
            served_text(r)
                .to_lowercase()
                .contains(&needle.to_lowercase())
        })
        .map(|(route, _)| route.clone())
        .collect()
}

#[tokio::test]
async fn no_read_returns_an_unverified_item() {
    let mut f = fixture();
    with_filters(&mut f);
    let c = f.callers().await;
    let stored = f.store.lock().unwrap().unverified(Network::Bt, &KEY);
    let name = stored.unwrap().unwrap().claims.unwrap().name.unwrap();
    assert!(name.contains(mark::FEED_UNVERIFIED), "{name}");

    let set = |of: &[&str]| of.iter().map(|r| r.to_string()).collect::<BTreeSet<_>>();
    let control = read_all(&f, &c, mark::SHARED, &f.shared.hash).await;
    assert_eq!(routes(&control, mark::SHARED), set(&SERVE));
    let all: BTreeSet<String> = control.iter().map(|(route, _)| route.clone()).collect();
    let answered: BTreeSet<String> = control
        .iter()
        .filter(|(_, r)| r.status.is_success())
        .map(|(route, _)| route.clone())
        .collect();
    let unanswered: BTreeSet<String> = all.difference(&answered).cloned().collect();
    assert_eq!(unanswered, set(&UNANSWERED));

    let answers = read_all(&f, &c, mark::FEED_UNVERIFIED, &hex(&KEY)).await;
    assert_eq!(routes(&answers, mark::FEED_UNVERIFIED), set(&[]));
    assert_eq!(routes(&answers, &hex(&KEY)), set(&[]));
}
