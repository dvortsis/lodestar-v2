//! The API end to end through the router: auth, CSRF checks, search,
//! parse and torrent detail.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use lodestar_api::testing::router;
use lodestar_api::{ApiEvents, ApiState, Auth, SearchGate};
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_search::SearchIndex;
use lodestar_store::{
    HotColumns, NewTorrent, SourceId, Store, StoreConfig, SwarmUpdate, TrackerCounts, WriteBatch,
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn torrent(name: &str, files: &[&str]) -> Vec<u8> {
    let d = |e: Vec<(&str, OwnedValue)>| {
        OwnedValue::Dict(
            e.into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
        )
    };
    let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    let files = files
        .iter()
        .map(|p| {
            d(vec![
                ("length", OwnedValue::Int(1 << 20)),
                ("path", OwnedValue::List(p.split('/').map(b).collect())),
            ])
        })
        .collect();
    to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", b(name)),
        ("piece length", OwnedValue::Int(1 << 16)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]))
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    hashes: Vec<String>,
    events: Arc<Recorder>,
    _dir: tempfile::TempDir,
}

/// Records what the API reports.
#[derive(Debug, Default)]
struct Recorder {
    interest: Mutex<Vec<i64>>,
    opened: Mutex<Vec<i64>>,
    searches: Mutex<Vec<Option<usize>>>,
}

impl ApiEvents for Recorder {
    fn interest(&self, id: i64) {
        self.interest.lock().unwrap().push(id);
    }

    fn opened(&self, id: i64) {
        self.opened.lock().unwrap().push(id);
        self.interest(id);
    }

    fn searched(&self, _took: std::time::Duration, total: Option<usize>) {
        self.searches.lock().unwrap().push(total);
    }
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let raws = [
        torrent(
            "The.Dark.Knight.2008.1080p",
            &["The.Dark.Knight.mkv", "Subs/en.srt"],
        ),
        torrent("Batman Begins 720p", &["batman.mkv"]),
    ];
    let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(&raws)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_001,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    let ids: Vec<i64> = store
        .insert(&batch)
        .unwrap()
        .iter()
        .map(|i| i.id())
        .collect();
    // The first torrent has been scraped; the second never has.
    let tracker = store.upsert_tracker("udp://t.example:1337", 1).unwrap();
    store
        .write(&WriteBatch {
            swarm: &[SwarmUpdate {
                torrent_id: ids[0],
                at: 1_700_000_100,
                seeders: 12,
                leechers: 3,
                completed: 90,
                trackers_reporting: 1,
                trackers_checked: 2,
                dht: Some((10, 4)),
                per_tracker: vec![TrackerCounts {
                    tracker,
                    seeders: 12,
                    leechers: 3,
                    completed: 90,
                }],
                next_scrape_at: 1_700_021_700,
                flags: 0,
                interest: false,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
    let hot = Arc::new(HotColumns::new());
    store.load_hot(&hot).unwrap();
    let index = SearchIndex::in_memory().unwrap().with_hot(hot.clone());
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 10).unwrap();
    w.commit().unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let events = Arc::new(Recorder::default());
    let app = Router::new().nest(
        "/api/v1",
        router(ApiState {
            auth: auth.clone(),
            index: Some(index.into()),
            reader: Arc::new(Mutex::new(reader)),
            hot: Some(hot),
            events: Some(events.clone()),
            filters: None,
            settings: None,
            ops: None,
            user_data: None,
            adult: Default::default(),
            insights: None,
        }),
    );
    let hashes = infos
        .iter()
        .map(|i| {
            i.primary_hash()
                .0
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        })
        .collect();
    Fixture {
        app,
        auth,
        hashes,
        events,
        _dir: dir,
    }
}

async fn call(app: &Router, req: Request<Body>) -> (StatusCode, Option<String>, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string());
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, cookie, body)
}

fn get(uri: &str, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::get(uri);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::empty()).unwrap()
}

fn post(uri: &str, cookie: Option<&str>, body: Value) -> Request<Body> {
    let mut b = Request::post(uri).header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

async fn logged_in(f: &Fixture) -> String {
    let token = f.auth.setup_token().unwrap();
    let (status, cookie, _) = call(
        &f.app,
        post(
            "/api/v1/setup",
            None,
            json!({ "token": token, "password": "correct horse battery", "notice_version": lodestar_api::legal::NOTICE_VERSION }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    cookie.unwrap()
}

/// GET /auth is never cached, signed in or out: the web UI decides from a
/// fresh answer whether the session is live (X-auth-early-401).
#[tokio::test]
async fn auth_status_is_never_cached() {
    let f = fixture();
    let cache = |cookie: Option<String>| {
        let app = f.app.clone();
        async move {
            let resp = app
                .oneshot(get("/api/v1/auth", cookie.as_deref()))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            resp.headers()
                .get(header::CACHE_CONTROL)
                .map(|v| v.to_str().unwrap().to_string())
        }
    };
    assert_eq!(cache(None).await.as_deref(), Some("no-store"));
    let cookie = logged_in(&f).await;
    assert_eq!(cache(Some(cookie)).await.as_deref(), Some("no-store"));
}

/// Every API answer tells the browser and any cache on the way not to
/// keep it, signed in or out, refusals and unknown routes included.
#[tokio::test]
async fn api_answers_are_not_stored() {
    let f = fixture();
    let cache = |uri: String, cookie: Option<String>| {
        let app = f.app.clone();
        async move {
            let resp = app.oneshot(get(&uri, cookie.as_deref())).await.unwrap();
            let cache = resp
                .headers()
                .get(header::CACHE_CONTROL)
                .map(|v| v.to_str().unwrap().to_string());
            (resp.status(), cache)
        }
    };
    let none = Some("no-store".to_string());
    for uri in [
        "/api/v1/search?q=dark",
        "/api/v1/facets",
        "/api/v1/no-such-route",
    ] {
        let (status, cache) = cache(uri.to_string(), None).await;
        assert!(status.is_client_error(), "{uri}: {status}");
        assert_eq!(cache, none, "{uri}");
    }
    let cookie = logged_in(&f).await;
    for uri in [
        "/api/v1/search?q=dark".to_string(),
        "/api/v1/facets".to_string(),
        format!("/api/v1/torrents/{}", f.hashes[0]),
    ] {
        let (status, cache) = cache(uri.clone(), Some(cookie.clone())).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(cache, none, "{uri}");
    }
}

#[tokio::test]
async fn setup_login_and_protection() {
    let f = fixture();
    let (_, _, body) = call(&f.app, get("/api/v1/auth", None)).await;
    assert_eq!(
        body,
        json!({ "setup_required": true, "logged_in": false, "notice_required": false })
    );
    let (status, _, body) = call(&f.app, get("/api/v1/search?q=knight", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["setup_required"], json!(true));
    let (status, _, _) = call(
        &f.app,
        post(
            "/api/v1/setup",
            None,
            json!({ "token": "nope", "password": "correct horse battery", "notice_version": lodestar_api::legal::NOTICE_VERSION }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let cookie = logged_in(&f).await;
    let (_, _, body) = call(&f.app, get("/api/v1/auth", Some(&cookie))).await;
    assert_eq!(
        body,
        json!({ "setup_required": false, "logged_in": true, "notice_required": false })
    );
    let (status, _, _) = call(&f.app, get("/api/v1/search?q=knight", Some(&cookie))).await;
    assert_eq!(status, StatusCode::OK);

    let (status, again, _) = call(
        &f.app,
        post(
            "/api/v1/login",
            None,
            json!({ "password": "correct horse battery" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(again.unwrap().starts_with("lodestar_session="));
    let (status, _, _) = call(
        &f.app,
        post(
            "/api/v1/login",
            None,
            json!({ "password": "wrong password!" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (_, cleared, _) = call(&f.app, post("/api/v1/logout", Some(&cookie), json!({}))).await;
    assert_eq!(cleared.as_deref(), Some("lodestar_session="));
}

/// `POST /setup/token` (X-setup-token-boot): the first-run form's Continue
/// check. Same answers as `/setup` gives for the token, nothing claimed,
/// JSON from the same origin only.
#[tokio::test]
async fn the_setup_token_check_answers_without_claiming() {
    let f = fixture();
    let check = |token: &str| post("/api/v1/setup/token", None, json!({ "token": token }));
    let (status, cookie, body) = call(&f.app, check("0000-0000-0000-0000")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], json!("bad_token"));
    assert!(cookie.is_none());
    let token = f.auth.setup_token().unwrap();
    let (status, cookie, body) = call(&f.app, check(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert!(cookie.is_none(), "a token check never signs in");
    let (_, _, body) = call(&f.app, get("/api/v1/auth", None)).await;
    assert_eq!(body["setup_required"], json!(true));
    let form = Request::post("/api/v1/setup/token")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("token=x"))
        .unwrap();
    let (status, _, _) = call(&f.app, form).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    logged_in(&f).await;
    let (status, _, body) = call(&f.app, check(&token)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], json!("setup_done"));
}

#[tokio::test]
async fn cross_site_writes_are_refused() {
    let f = fixture();
    let form = Request::post("/api/v1/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("password=x"))
        .unwrap();
    assert_eq!(
        call(&f.app, form).await.0,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let foreign = Request::post("/api/v1/login")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::HOST, "lodestar.lan:8090")
        .header(header::ORIGIN, "https://evil.example")
        .body(Body::from(r#"{"password":"x"}"#))
        .unwrap();
    assert_eq!(call(&f.app, foreign).await.0, StatusCode::FORBIDDEN);
    let same = Request::post("/api/v1/login")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::HOST, "lodestar.lan:8090")
        .header(header::ORIGIN, "http://lodestar.lan:8090")
        .body(Body::from(r#"{"password":"x"}"#))
        .unwrap();
    assert_eq!(
        call(&f.app, same).await.0,
        StatusCode::CONFLICT,
        "not set up yet, but allowed through"
    );
}

#[tokio::test]
async fn search_parse_and_detail() {
    let f = fixture();
    let c = logged_in(&f).await;
    let c = Some(c.as_str());

    let (status, _, body) = call(&f.app, get("/api/v1/search?q=dark%20knight", c)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], json!(1));
    assert_eq!(body["hits"][0]["name"], json!("The.Dark.Knight.2008.1080p"));
    assert_eq!(body["hits"][0]["hash"], json!(f.hashes[0]));
    assert_eq!(body["hits"][0]["files"], json!(2));
    assert_eq!(body["stemmed"], json!(false));

    // A file clause lists the matching files of each hit.
    let (_, _, body) = call(&f.app, get("/api/v1/search?q=file:(ext:srt)", c)).await;
    assert_eq!(body["total"], json!(1));
    assert_eq!(body["hits"][0]["matched_files"], json!([1]));
    // How many files match in all: the row says this, never the list's length.
    assert_eq!(body["hits"][0]["matched_file_count"], json!(1));
    let (_, _, body) = call(&f.app, get("/api/v1/search?q=dark", c)).await;
    assert!(body["hits"][0].get("matched_files").is_none());
    assert!(body["hits"][0].get("matched_file_count").is_none());

    let (_, _, body) = call(&f.app, get("/api/v1/search?q=mkv&sort=%2Bsize&limit=1", c)).await;
    assert_eq!(
        (
            body["total"].clone(),
            body["hits"].as_array().unwrap().len()
        ),
        (json!(2), 1)
    );
    assert_eq!(body["hits"][0]["name"], json!("Batman Begins 720p"));

    let (status, _, body) = call(&f.app, get("/api/v1/search?q=sise:1", c)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        (body["error"]["start"].clone(), body["error"]["end"].clone()),
        (json!(0), json!(5))
    );
    let (status, _, _) = call(&f.app, get("/api/v1/search?q=x&sort=popularity", c)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = call(&f.app, get("/api/v1/search?q=x&offset=9990&limit=50", c)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_, _, parsed) = call(&f.app, get("/api/v1/parse?q=batman%20-cam", c)).await;
    assert_eq!(parsed["canonical"], json!("batman -cam"));
    let (status, _, body) = call(
        &f.app,
        post("/api/v1/search", c, json!({ "ast": parsed["ast"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["hits"][0]["name"], json!("Batman Begins 720p"));
    let bad_ast = json!({ "ast": { "op": "word", "field": "any", "word": "two words" } });
    let (status, _, _) = call(&f.app, post("/api/v1/search", c, bad_ast)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, body) =
        call(&f.app, get(&format!("/api/v1/torrents/{}", f.hashes[0]), c)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["file_list_total"], json!(2));
    assert_eq!(body["file_list"][1]["path"], json!("Subs/en.srt"));
    assert!(
        body["magnet"]
            .as_str()
            .unwrap()
            .starts_with(&format!("magnet:?xt=urn:btih:{}", f.hashes[0]))
    );
    let (_, _, body) = call(
        &f.app,
        get(
            &format!("/api/v1/torrents/{}/files?offset=1&limit=5", f.hashes[0]),
            c,
        ),
    )
    .await;
    assert_eq!(body["files"].as_array().unwrap().len(), 1);
    let (status, _, _) = call(
        &f.app,
        get(&format!("/api/v1/torrents/{}", "0".repeat(40)), c),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = call(&f.app, get("/api/v1/torrents/xyz", c)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn swarm_health_in_search_and_detail() {
    let f = fixture();
    let cookie = logged_in(&f).await;
    let c = Some(cookie.as_str());

    let (status, _, body) = call(&f.app, get("/api/v1/search?q=&sort=seeders", c)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let hits = body["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    let h = &hits[0];
    assert_eq!(h["seeders"], 12, "scraped first: {body}");
    assert_eq!(
        (&h["trackers_reporting"], &h["trackers_checked"]),
        (&json!(1), &json!(2))
    );
    assert_eq!(h["last_scrape_at"], 1_700_000_100);
    assert_eq!(
        (&h["seeders_approx"], &h["swarm_suspect"]),
        (&json!(false), &json!(false))
    );
    assert!(h.get("dht_seeds").is_none(), "detail only");
    // Never scraped: unknown, not zero, all six together.
    for k in [
        "seeders",
        "leechers",
        "completed",
        "trackers_reporting",
        "trackers_checked",
        "last_scrape_at",
    ] {
        assert_eq!(hits[1][k], Value::Null, "{k}");
    }
    assert_eq!(hits[1]["seeders_approx"], false);
    assert!(hits[1]["last_seen_at"].is_i64());
    assert_eq!(*f.events.searches.lock().unwrap(), [Some(2)]);
    assert_eq!(f.events.interest.lock().unwrap().len(), 2, "top hits");
    // One asked for a single hit is a count or a lookup, not a page
    // somebody looks at (X-open-means-open).
    for q in ["", "&hidden=true&exact=true"] {
        let uri = format!("/api/v1/search?limit=1{q}");
        let (status, _, body) = call(&f.app, get(&uri, c)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["total"], body["hits"].as_array().unwrap().len()),
            (&json!(2), 1)
        );
    }
    assert_eq!(f.events.interest.lock().unwrap().len(), 2, "counted");
    f.events.searches.lock().unwrap().truncate(1);

    let (status, _, body) = call(&f.app, get("/api/v1/search?q=seeders:%3E%3D10", c)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1);
    // Explain (B5c's block) carries the swarm priors relevance ranked by.
    let (_, _, body) = call(&f.app, get("/api/v1/search?q=knight&explain=true", c)).await;
    let explain = &body["explain"];
    assert_eq!(explain["two_phase"], true, "{body}");
    let first = &explain["hits"][0];
    assert_eq!(first["id"], body["hits"][0]["id"]);
    let priors = &first["priors"];
    assert!(priors["seeders"].as_f64().unwrap() > 1.0, "{body}");
    let product: f64 = [
        "seeders",
        "freshness",
        "trackers",
        "junk",
        "swarm_consistency",
    ]
    .iter()
    .map(|k| priors[k].as_f64().unwrap())
    .product();
    let text = first["phase1"].as_f64().unwrap()
        + first["phase2"]["name"].as_f64().unwrap()
        + first["phase2"]["title"].as_f64().unwrap();
    let score = first["score"].as_f64().unwrap();
    assert!(
        (text * product - score).abs() <= 1e-3 * score.abs().max(1.0),
        "{body}"
    );
    assert!(
        body["hits"][0].get("explain").is_none(),
        "one explain shape only"
    );
    for bad in ["sort=sideways", "tz=900"] {
        let (status, _, _) = call(&f.app, get(&format!("/api/v1/search?q=x&{bad}"), c)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (status, _, _) = call(&f.app, get("/api/v1/search?q=time:22:00..02:00&tz=-300", c)).await;
    assert_eq!(status, StatusCode::OK);

    f.events.interest.lock().unwrap().clear();
    let (status, _, body) =
        call(&f.app, get(&format!("/api/v1/torrents/{}", f.hashes[0]), c)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["seeders"], 12);
    assert_eq!(body["trackers_reporting"], 1);
    assert_eq!(body["trackers_checked"], 2);
    assert_eq!(
        (&body["dht_seeds"], &body["dht_peers"]),
        (&json!(10), &json!(4))
    );
    assert_eq!(body["last_scrape_at"], 1_700_000_100);
    assert_eq!(body["swarm_trackers"][0]["url"], "udp://t.example:1337");
    let day = &body["swarm_history"]["daily"][0];
    assert_eq!(day["seeders"], 12);
    assert_eq!(
        day["at"],
        1_700_000_100 / 86_400 * 86_400,
        "start of the UTC day"
    );
    let week = &body["swarm_history"]["weekly"][0];
    assert_eq!(week["at"].as_i64().unwrap() % (7 * 86_400), 0);
    assert_eq!(body["swarm_suspect"], false);
    let interest = &f.events.interest;
    assert!(interest.lock().unwrap().is_empty(), "loaded, not opened");
    let uri = format!("/api/v1/torrents/{}/opened", f.hashes[0]);
    let (status, _, _) = call(&f.app, post(&uri, c, json!({}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(interest.lock().unwrap().len(), 1, "opening is interest");
    assert_eq!(f.events.opened.lock().unwrap().len(), 1);

    let (_, _, body) = call(&f.app, get(&format!("/api/v1/torrents/{}", f.hashes[1]), c)).await;
    assert_eq!(body["seeders"], Value::Null, "never scraped");
    assert_eq!(body["last_scrape_at"], Value::Null);
    assert_eq!(body["dht_seeds"], Value::Null);
    assert_eq!(body["swarm_history"], Value::Null);
    assert_eq!(body["swarm_trend"], Value::Null);
    assert_eq!(body["swarm_trackers"], json!([]));
}

#[tokio::test]
async fn errors_share_one_envelope() {
    let f = fixture();
    // Without a session, a protected path's wrong method is still a 401.
    for req in [
        post("/api/v1/parse", None, json!({})),
        Request::delete("/api/v1/search")
            .body(Body::empty())
            .unwrap(),
        Request::delete("/api/v1/password")
            .body(Body::empty())
            .unwrap(),
        get("/api/v1/facets", None),
        get("/api/v1/settings", None),
        get("/api/v1/settings/crawler", None),
        get("/api/v1/settings/nope", None),
        get("/api/v1/insights/overview", None),
        get("/api/v1/insights/events?from=0&to=1", None),
        get("/api/v1/insights/discover", None),
        get("/api/v1/insights/fetch?reason=timed_out", None),
        get("/api/v1/insights/understand", None),
        get("/api/v1/insights/index", None),
        get("/api/v1/insights/serve", None),
        get("/api/v1/insights/export.csv?panel=trend", None),
        get("/api/v1/digest/preview", None),
        get("/api/v1/user-items", None),
        get("/api/v1/user-items/labels", None),
        get(
            "/api/v1/user-items/abababababababababababababababababababab",
            None,
        ),
        get("/api/v1/collections", None),
        get("/api/v1/collections/1", None),
        post("/api/v1/collections/1/items", None, json!({})),
        post("/api/v1/collections/1/items/remove", None, json!({})),
        Request::put("/api/v1/collections/1/order")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap(),
        get("/api/v1/saved-searches", None),
        get("/api/v1/saved-searches/1", None),
        get("/api/v1/export", None),
        get("/api/v1/jobs", None),
        get("/api/v1/jobs/1", None),
        get("/api/v1/saved-searches/1/alerts", None),
        get("/api/v1/alerts/unread", None),
        post("/api/v1/alerts/read", None, json!({ "through": 1 })),
        get("/api/v1/feeds/1", None),
        get("/api/v1/logs/catalog", None),
        get("/api/v1/logs", None),
        get("/api/v1/logs/stream", None),
        get("/api/v1/logs/files", None),
        get("/api/v1/logs/files/lodestar.jsonl", None),
        get("/api/v1/logs/archive.zip", None),
        Request::delete("/api/v1/logs/files")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"which":"all"}"#))
            .unwrap(),
        Request::patch("/api/v1/settings/crawler")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"intensity":"low"}"#))
            .unwrap(),
        Request::delete("/api/v1/settings/crawler")
            .body(Body::empty())
            .unwrap(),
        get("/api/v1/keys", None),
        post("/api/v1/keys", None, json!({})),
        Request::delete("/api/v1/keys/1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap(),
        post("/api/v1/keys/1/regenerate", None, json!({})),
        post("/api/v1/keys/1/revoke", None, json!({})),
        get("/api/v1/auth/proxy", None),
        Request::put("/api/v1/auth/proxy")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"enabled":false}"#))
            .unwrap(),
        post("/api/v1/sessions/revoke-others", None, json!({})),
        // A key or the proxy header alone is no session (on a route no
        // key scope opens).
        Request::get("/api/v1/search/state")
            .header(
                "x-api-key",
                "lsk_AAAAAAAA_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            )
            .body(Body::empty())
            .unwrap(),
        Request::get("/api/v1/search?q=x")
            .header("remote-user", "admin")
            .body(Body::empty())
            .unwrap(),
        get("/api/v1/system", None),
        post("/api/v1/system/restart", None, json!({})),
        get("/api/v1/updates", None),
        post("/api/v1/updates/check", None, json!({})),
        post("/api/v1/updates/install", None, json!({})),
    ] {
        let (status, _, body) = call(&f.app, req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["code"], json!("login_required"));
    }
    // 401 before login, with the hint the login screen needs.
    let (status, _, body) = call(&f.app, get("/api/v1/search?q=x", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], json!("login_required"));
    assert!(body["error"]["message"].is_string());
    assert_eq!(body["setup_required"], json!(true));

    let cookie = logged_in(&f).await;
    let c = Some(cookie.as_str());
    // 400: a parse error keeps its span.
    let (status, _, body) = call(&f.app, get("/api/v1/parse?q=sise:1", c)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let e = &body["error"];
    assert_eq!(
        (&e["code"], &e["field"], &e["start"], &e["end"]),
        (&json!("query_syntax"), &json!("q"), &json!(0), &json!(5))
    );
    assert!(e["message"].as_str().is_some_and(|m| !m.is_empty()));
    let (_, _, body) = call(&f.app, get("/api/v1/search?q=x&sort=popularity", c)).await;
    assert_eq!(
        body,
        json!({ "error": {
            "code": "unknown_sort",
            "message": body["error"]["message"],
            "field": "sort",
        } })
    );

    // 404: an unknown torrent, and an unknown endpoint.
    let (status, _, body) = call(
        &f.app,
        get(&format!("/api/v1/torrents/{}", "0".repeat(40)), c),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], json!("torrent_not_found"));
    let (status, _, body) = call(&f.app, get("/api/v1/nope", c)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], json!("no_route"));
    // 503: no settings registry behind this router.
    let (status, _, body) = call(&f.app, get("/api/v1/settings/crawler", c)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], json!("settings_unavailable"));

    // 405: a known path with the wrong method (with a session, for a
    // protected one).
    for req in [
        post("/api/v1/parse", c, json!({})),
        Request::delete(format!("/api/v1/torrents/{}", f.hashes[0]))
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap(),
        get("/api/v1/login", None),
    ] {
        let (status, _, body) = call(&f.app, req).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(body["error"]["code"], json!("method_not_allowed"));
    }

    // A huge offset is refused, not overflowed.
    let (status, _, body) = call(
        &f.app,
        get("/api/v1/search?q=x&offset=18446744073709551615", c),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        (&body["error"]["code"], &body["error"]["field"]),
        (&json!("window_too_deep"), &json!("offset"))
    );
    let (status, _, body) = call(&f.app, get("/api/v1/search?q=x&limit=lots", c)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        json!({
            "code": "bad_parameter",
            "message": "A query parameter has the wrong type or value.",
            "field": "limit",
        })
    );

    // Rejected bodies and wrong passwords use it too, with their field.
    let form = Request::post("/api/v1/login")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from("x"))
        .unwrap();
    let (status, _, body) = call(&f.app, form).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(body["error"]["code"], json!("unsupported_media_type"));
    let (status, _, body) = call(&f.app, post("/api/v1/login", None, json!({}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body["error"],
        json!({
            "code": "bad_body",
            "message": "The request body isn't valid JSON for this endpoint.",
            "field": "password",
        })
    );
    let (_, _, body) = call(
        &f.app,
        post("/api/v1/search", c, json!({ "q": "x", "limit": "ten" })),
    )
    .await;
    assert_eq!(body["error"]["field"], json!("limit"));
    let broken = Request::post("/api/v1/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{\"password\": "))
        .unwrap();
    let (status, _, body) = call(&f.app, broken).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], json!("bad_json"));
    let (status, _, body) = call(
        &f.app,
        post(
            "/api/v1/password",
            c,
            json!({ "old": "not the password", "new": "whatever whatever" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        (&body["error"]["code"], &body["error"]["field"]),
        (&json!("bad_password"), &json!("old"))
    );
}

#[tokio::test]
async fn protected_routes_fail_closed_outside_the_router() {
    let f = fixture();
    let cookie = logged_in(&f).await;
    let reader = Store::open_reader(f._dir.path().join("t.db"), StoreConfig::default()).unwrap();
    // Mounted without `router`, the guard has nothing to check against.
    let stray = lodestar_api::auth::protected(
        Router::new().route("/x", axum::routing::get(|| async { "secret" })),
    )
    .with_state(ApiState {
        auth: f.auth.clone(),
        index: None,
        reader: Arc::new(Mutex::new(reader)),
        filters: None,
        hot: None,
        events: None,
        settings: None,
        ops: None,
        user_data: None,
        adult: Default::default(),
        insights: None,
    });
    let (status, _, body) = call(&stray, get("/x", Some(&cookie))).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["error"]["code"], json!("internal"));
}

/// The status, `Retry-After` and body of `req` sent to `app`.
async fn call_with_retry(app: &Router, req: Request<Body>) -> (StatusCode, Option<String>, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let retry = resp
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        retry,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// SEARCH-05: a search past its budget is `503 search_timeout`, GET and
/// POST alike; with every slot taken it waits the gate's wait, then is
/// `503 search_busy` with `Retry-After`; a freed slot serves it.
#[tokio::test]
async fn searches_answer_within_their_budget_and_slots() {
    use std::time::Duration;
    let f = fixture();
    let c = logged_in(&f).await;
    let c = Some(c.as_str());
    // A budget spent before the search starts: it stops at its first check.
    let spent = f.app.clone().layer(axum::Extension(SearchGate::new(
        Duration::ZERO,
        Duration::from_secs(10),
        8,
    )));
    for req in [
        get("/api/v1/search?q=dark%20knight", c),
        post("/api/v1/search", c, json!({ "q": "dark knight" })),
    ] {
        let (status, retry, body) = call_with_retry(&spent, req).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"]["code"], json!("search_timeout"));
        assert_eq!(body["error"]["field"], json!("q"));
        assert_eq!(retry, None, "the same search would time out again");
    }
    // One slot, held: the search waits 50 ms for it, then is turned away.
    let gate = SearchGate::new(Duration::from_secs(10), Duration::from_millis(50), 1);
    let held = gate.hold().await;
    let app = f.app.clone().layer(axum::Extension(gate.clone()));
    let (status, retry, body) =
        call_with_retry(&app, get("/api/v1/search?q=dark%20knight", c)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], json!("search_busy"));
    assert_eq!(retry.as_deref(), Some("2"));
    // Freed, the same search runs, and gives its slot back.
    drop(held);
    let (status, _, body) = call_with_retry(&app, get("/api/v1/search?q=dark%20knight", c)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1));
    assert_eq!(gate.free(), 1);
}

/// Facets, suggestions, the hidden count and Discover's Newest share the
/// search slots: with every slot taken each waits the gate's wait, then
/// is `503 search_busy` with `Retry-After`; a freed slot serves it, and
/// gives the slot back.
#[tokio::test]
async fn facets_suggest_and_hidden_count_share_the_search_slots() {
    use std::time::Duration;
    let f = fixture();
    let c = logged_in(&f).await;
    let c = Some(c.as_str());
    let gate = SearchGate::new(Duration::from_secs(10), Duration::from_millis(50), 1);
    let app = f.app.clone().layer(axum::Extension(gate.clone()));
    let requests = || {
        [
            get("/api/v1/facets?q=dark", c),
            post("/api/v1/facets", c, json!({ "q": "dark" })),
            get("/api/v1/suggest?q=dark&pos=4", c),
            post("/api/v1/search/hidden", c, json!({ "q": "dark" })),
            get("/api/v1/discover", c),
        ]
    };
    let held = gate.hold().await;
    for req in requests() {
        let what = format!("{} {}", req.method(), req.uri());
        let (status, retry, body) = call_with_retry(&app, req).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{what}: {body}");
        assert_eq!(body["error"]["code"], json!("search_busy"), "{what}");
        assert_eq!(retry.as_deref(), Some("2"), "{what}");
        assert_eq!(gate.free(), 0, "{what}");
    }
    drop(held);
    for req in requests() {
        let what = format!("{} {}", req.method(), req.uri());
        let (status, _, body) = call_with_retry(&app, req).await;
        assert_eq!(status, StatusCode::OK, "{what}: {body}");
        assert_eq!(gate.free(), 1, "{what}");
    }
}

/// A suggestion gives up on a slot sooner than a search does: with the
/// gate's wait far longer, it is still `search_busy` well within it.
#[tokio::test]
async fn a_suggestion_waits_less_for_a_search_slot() {
    use std::time::{Duration, Instant};
    let f = fixture();
    let c = logged_in(&f).await;
    let gate = SearchGate::new(Duration::from_secs(10), Duration::from_secs(60), 1);
    let app = f.app.clone().layer(axum::Extension(gate.clone()));
    let _held = gate.hold().await;
    let start = Instant::now();
    let (status, _, body) =
        call_with_retry(&app, get("/api/v1/suggest?q=dark&pos=4", Some(c.as_str()))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], json!("search_busy"));
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "it waited {:?}, not its own shorter wait",
        start.elapsed()
    );
}
