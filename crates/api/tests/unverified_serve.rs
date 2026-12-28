//! No read route returns an unverified item: every GET the API's own
//! document lists, every POST there that only reads, and Torznab, as you
//! and with an API key, asked for the item by its name, its hash, its id
//! and `verified:no`. A stored torrent asked for the same way is the
//! control: the routes that serve torrents do serve it. What has nothing
//! behind it here is listed, and so is every POST that isn't asked, so a
//! new route fails this until it's asked or named.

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

/// The reads that take a body: each is asked in [`read_all`].
const POSTS: [&str; 9] = [
    "/compare",
    "/export",
    "/facets",
    "/filters/preview",
    "/filters/preview/jobs",
    "/filters/test",
    "/search",
    "/search/hidden",
    "/search/live",
];

/// Every other POST. They change something, or read only settings, lists,
/// a companion or a password, and answer with what they did: none looks up
/// a torrent or an item to show.
const NOT_READS: &[&str] = &[
    "/alerts/read",
    "/classify/correct",
    "/classify/rules",
    "/classify/rules/remove",
    "/collections",
    "/collections/{id}/items",
    "/collections/{id}/items/remove",
    "/companions/detect",
    "/companions/{id}/confirm",
    "/companions/{id}/credentials/{field}/regenerate",
    "/companions/{id}/credentials/{field}/reveal",
    "/companions/{id}/guided/forget",
    "/companions/{id}/install",
    "/companions/{id}/login/lodestar",
    "/companions/{id}/paste",
    "/companions/{id}/plan",
    "/companions/{id}/remove",
    "/companions/{id}/restart",
    "/companions/{id}/target",
    "/companions/{id}/template",
    "/crawler/pause",
    "/crawler/resume",
    "/crawler/start",
    "/download-ticket",
    "/filters/apply",
    "/filters/preview/jobs/{id}/cancel",
    "/filters/strictness",
    "/jobs/{id}/cancel",
    "/jobs/{id}/pause",
    "/jobs/{id}/resume",
    "/keys",
    "/keys/{id}/regenerate",
    "/keys/{id}/revoke",
    "/legal/accept",
    "/login",
    "/logout",
    "/network/check",
    "/password",
    "/saved-searches",
    "/send",
    "/sessions/revoke-others",
    "/settings/import",
    "/settings/listener/approve",
    "/settings/notifications/webhook-secret",
    "/settings/preview",
    "/settings/test",
    "/setup",
    "/setup/token",
    "/sources/{id}/listener",
    "/sources/{id}/purge",
    "/system/address/keep",
    "/system/address/revert",
    "/system/restart",
    "/torrents/upload",
    "/torrents/{hash}/opened",
    "/updates/check",
    "/updates/history/clear",
    "/updates/install",
    "/updates/pause",
    "/updates/rollback",
    "/updates/skip",
    "/usage/clear",
    "/webhooks/{integration}",
    "/webhooks/{integration}/token",
    "/workers/tokens",
    "/workers/{id}/drain",
    "/workers/{id}/pause",
    "/workers/{id}/purge",
    "/workers/{id}/quarantine",
    "/workers/{id}/release",
    "/workers/{id}/resume",
    "/workers/{id}/revoke",
];

/// The routes the control torrent's name is served on.
const SERVE: [&str; 15] = [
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
    "POST /export",
    "POST /search",
    "torznab",
];

/// The routes that never answer 200 here: their part of the server isn't
/// behind this fixture, or they're asked for something it doesn't have.
/// None reads the unverified tier beyond counting it.
const UNANSWERED: [&str; 30] = [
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
    "POST /search/live",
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
            if path == "/filters/same-sizes" {
                let uri = format!("/api/v1{p}?hash={hash}");
                out.push((path.clone(), f.get(&uri, &as_you).await));
            }
            // As it's asked with nothing else.
            out.push((path.clone(), f.get(&format!("/api/v1{p}"), &as_you).await));
        }
    }
    let mut bodies = vec![
        ("/compare", json!({ "hashes": [hash, f.dht_only.hash] })),
        ("/export", json!({ "hashes": [hash], "format": "json" })),
        (
            "/filters/test",
            json!({ "samples": [{ "name": word }], "query": word }),
        ),
    ];
    for q in [word, hash, "verified:no", ""] {
        for path in ["/search", "/search/hidden", "/search/live", "/facets"] {
            bodies.push((path, json!({ "q": q, "hidden": true })));
        }
        bodies.push((
            "/export",
            json!({ "q": q, "format": "json", "hidden": true }),
        ));
        for path in ["/filters/preview", "/filters/preview/jobs"] {
            let change = json!({ "op": "add_rule", "query": q, "action": "hide" });
            bodies.push((path, json!({ "change": change })));
        }
        for t in ["search", "movie", "tvsearch"] {
            let uri = format!("/api/v1/torznab/api?t={t}&q={q}&apikey={}", c.key);
            out.push(("torznab".into(), f.get(&uri, &[]).await));
        }
    }
    for (path, body) in bodies {
        let reply = f.post(&format!("/api/v1{path}"), &c.cookie, body).await;
        out.push((format!("POST {path}"), reply));
    }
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
    let doc: Value = serde_json::from_str(&lodestar_api::openapi::json()).unwrap();
    let paths = doc["paths"].as_object().unwrap();
    let posts = paths.iter().filter(|(_, item)| item.get("post").is_some());
    let posts: BTreeSet<String> = posts.map(|(path, _)| path.clone()).collect();
    let mut named = set(&POSTS);
    named.append(&mut set(NOT_READS));
    assert_eq!(posts, named, "ask a new POST that reads, or name it");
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

/// Nor an import record that waits for its details as a candidate.
#[tokio::test]
async fn no_read_returns_an_import_candidate() {
    const NAME: &str = "Qxcandidatewaiting";
    const HASH: [u8; 20] = [0x5b; 20];
    let mut f = fixture();
    with_filters(&mut f);
    let c = f.callers().await;
    f.store
        .lock()
        .unwrap()
        .connection()
        .execute(
            "INSERT INTO import_candidates (hash, job, name, missing, privacy, at)
             SELECT ?1, min(id), CAST(?2 AS BLOB), 6, 0, 0 FROM import_jobs",
            lodestar_store::rusqlite::params![&HASH[..], NAME],
        )
        .unwrap();
    let answers = read_all(&f, &c, NAME, &hex(&HASH)).await;
    assert_eq!(routes(&answers, NAME), BTreeSet::new());
    assert_eq!(routes(&answers, &hex(&HASH)), BTreeSet::new());
}
