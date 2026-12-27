//! The floor's CS-8a through the operations a user takes (§20.5.1,
//! §20.5.2): reporting a torrent, or confirming a held one, refuses its
//! payload under any other name and hash; removing the CS-1 entry stops
//! that. Every torrent here is synthetic.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use lodestar_api::filters::FiltersApi;
use lodestar_api::testing::router;
use lodestar_api::{ApiState, Auth};
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_classify::{ContentType, FileInfo};
use lodestar_filter::lists::SharedIps;
use lodestar_filter::{
    Action, Core, CsList, Engine, Handle, HeldSet, Item, Lists, Sealer, Switches,
};
use lodestar_metainfo::Info;
use lodestar_store::{Filtered, Held, NewTorrent, SourceId, Store, StoreConfig, WriteBatch};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";
/// Two sizes over 64 KiB and not multiples of it: a specific payload.
const SIZES: [u64; 2] = [70_001, 90_003];

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    api: Arc<FiltersApi>,
    _dir: tempfile::TempDir,
}

fn new_engine() -> Handle {
    Handle::new(Engine::new(Core::new(
        Lists::shipped().unwrap(),
        CsList::default(),
        Switches::default(),
    )))
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let api = Arc::new(FiltersApi {
        store: Arc::new(Mutex::new(store)),
        engine: Arc::new(new_engine()),
        held: Arc::new(HeldSet::default()),
        sealer: Some(Arc::new(Sealer::new(&[7; 32]))),
        ips: Arc::new(SharedIps::default()),
        index: None,
        reenrich: Arc::new(AtomicBool::new(false)),
        jobs: Default::default(),
        quarantine_secs: 30 * 86_400,
        shutdown: Default::default(),
        adult_sources: 0,
    });
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let app = Router::new().nest(
        "/api/v1",
        router(ApiState {
            auth: auth.clone(),
            index: None,
            reader: Arc::new(Mutex::new(reader)),
            filters: Some(api.clone()),
            hot: None,
            events: None,
            settings: None,
            ops: None,
            user_data: None,
            adult: Default::default(),
            insights: None,
        }),
    );
    Fixture {
        app,
        auth,
        api,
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
    (
        status,
        cookie,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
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
            json!({ "token": token, "password": PASSWORD, "notice_version": lodestar_api::legal::NOTICE_VERSION }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    cookie.unwrap()
}

/// Applies `change`, with the password when the server asks for it.
async fn apply(f: &Fixture, cookie: &str, change: Value) -> Value {
    let mut password = None;
    loop {
        let (status, _, body) = call(
            &f.app,
            post(
                "/api/v1/filters/apply",
                Some(cookie),
                json!({ "change": change, "password": password }),
            ),
        )
        .await;
        match status {
            StatusCode::OK => return body,
            StatusCode::PRECONDITION_REQUIRED if password.is_none() => password = Some(PASSWORD),
            s => panic!("{change}: {s} {body}"),
        }
    }
}

fn hex(h: &[u8; 20]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn files(prefix: &str) -> Vec<FileInfo> {
    SIZES
        .iter()
        .enumerate()
        .map(|(i, &s)| FileInfo::new(vec![format!("{prefix}{i}.bin")], s))
        .collect()
}

/// Stores a synthetic torrent with [`SIZES`]: its hash.
fn store_one(f: &Fixture, name: &str) -> [u8; 20] {
    let list = SIZES
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(s as i64)),
                    (
                        b"path".to_vec(),
                        OwnedValue::List(vec![OwnedValue::Bytes(
                            format!("part{i}.bin").into_bytes(),
                        )]),
                    ),
                ]
                .into_iter()
                .collect(),
            )
        })
        .collect();
    let total: u64 = SIZES.iter().sum();
    let raw = to_vec(&OwnedValue::Dict(
        [
            (b"files".to_vec(), OwnedValue::List(list)),
            (
                b"name".to_vec(),
                OwnedValue::Bytes(name.as_bytes().to_vec()),
            ),
            (b"piece length".to_vec(), OwnedValue::Int(16_384)),
            (
                b"pieces".to_vec(),
                OwnedValue::Bytes(vec![0; total.div_ceil(16_384) as usize * 20]),
            ),
        ]
        .into_iter()
        .collect(),
    ));
    let info = Info::parse(&raw).unwrap();
    f.api
        .store
        .lock()
        .unwrap()
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_000,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        }])
        .unwrap();
    info.primary_hash().0
}

/// The rule that refuses a repost of the payload: another name, other
/// file names, another hash.
fn repost_rule(engine: &Handle, hash: u8) -> Option<String> {
    let files = files("renamed-");
    let item = Item {
        hashes: &[[hash; 20]],
        name: "Completely Different Name 2026",
        files: &files,
        content_type: ContentType::Other,
    };
    let v = engine.current().judge(&item, None, now());
    v.decision
        .filter(|d| d.action == Action::Drop)
        .map(|d| d.rule.id())
}

/// An engine loaded from the store, as a restart or a worker's
/// snapshot builds it.
fn reloaded(f: &Fixture) -> Handle {
    let engine = new_engine();
    let from = lodestar_pipeline::StoreFilter::read(&f.api.store.lock().unwrap()).unwrap();
    lodestar_pipeline::load_filter(&engine, &from);
    engine
}

#[tokio::test]
async fn a_reported_torrents_renamed_repost_is_refused() {
    let f = fixture();
    let c = logged_in(&f).await;
    let reported = store_one(&f, "Synthetic.Original.Upload");
    assert_eq!(repost_rule(&f.api.engine, 0x51), None);

    let body = apply(
        &f,
        &c,
        json!({ "op": "report_abuse", "hashes": [hex(&reported)] }),
    )
    .await;
    assert_eq!(body["deleted"], json!(1));
    assert_eq!(repost_rule(&f.api.engine, 0x51).as_deref(), Some("CS-8a"));
    assert_eq!(repost_rule(&reloaded(&f), 0x52).as_deref(), Some("CS-8a"));

    // Removing the entry lets the payload through again.
    apply(
        &f,
        &c,
        json!({ "op": "remove_cs1", "hashes": [hex(&reported)] }),
    )
    .await;
    assert_eq!(repost_rule(&f.api.engine, 0x51), None);
    assert_eq!(repost_rule(&reloaded(&f), 0x52), None);
}

#[tokio::test]
async fn a_confirmed_holds_renamed_repost_is_refused() {
    let f = fixture();
    let c = logged_in(&f).await;
    // Held by a pattern rule at ingest, with its payload's signature as
    // the writer keeps it.
    let held = [0x61; 20];
    let sig = lodestar_filter::payload_sig(&files("held-")).unwrap();
    assert!(sig.specific);
    let sealed = f
        .api
        .sealer
        .as_ref()
        .unwrap()
        .seal("Synthetic Held Name")
        .unwrap();
    f.api
        .store
        .lock()
        .unwrap()
        .write(&WriteBatch {
            filtered: &[Filtered {
                hashes: &[held],
                rule: "CS-3a",
                action: Action::Quarantine.code(),
                held: Some(Held::Quarantine),
                sealed: Some(&sealed),
                evidence: &[],
                at: now(),
                expires_at: now() + 86_400,
                adult_hold: false,
            }],
            hold_sigs: &[(held, sig.sig.into())],
            ..WriteBatch::default()
        })
        .unwrap();
    f.api.held.insert(held);
    assert_eq!(repost_rule(&f.api.engine, 0x62), None);

    apply(&f, &c, json!({ "op": "confirm", "hash": hex(&held) })).await;
    assert_eq!(repost_rule(&f.api.engine, 0x62).as_deref(), Some("CS-8a"));
    assert_eq!(repost_rule(&reloaded(&f), 0x63).as_deref(), Some("CS-8a"));

    // Taken back: intake stops refusing it, with no restart.
    assert!(f.api.held.contains(&held));
    apply(
        &f,
        &c,
        json!({ "op": "remove_cs1", "hashes": [hex(&held)] }),
    )
    .await;
    assert!(!f.api.held.contains(&held));
}

/// The engine keeps what the store does: an entry a file lists too.
#[tokio::test]
async fn a_file_that_lists_it_too_keeps_a_torrent_refused() {
    let f = fixture();
    let c = logged_in(&f).await;
    let own = store_one(&f, "Synthetic.Listed");
    apply(
        &f,
        &c,
        json!({ "op": "report_abuse", "hashes": [hex(&own)] }),
    )
    .await;
    f.api
        .store
        .lock()
        .unwrap()
        .sync_floor_file("/config/blocked.txt", &[own], now())
        .unwrap();
    let undo = json!({ "op": "remove_cs1", "hashes": [hex(&own)] });
    let done = apply(&f, &c, undo).await;
    assert_eq!(done["removed"], json!(1));
    for engine in [&f.api.engine, &reloaded(&f)] {
        let d = engine.current().blocked_hash(&[own]).expect("refused");
        assert_eq!(d.rule.id(), "CS-1b");
        assert_eq!(repost_rule(engine, 0x73), None);
    }
}

#[tokio::test]
async fn a_payload_two_entries_give_stays_refused_until_both_are_removed() {
    let f = fixture();
    let c = logged_in(&f).await;
    let first = store_one(&f, "Synthetic.First");
    apply(
        &f,
        &c,
        json!({ "op": "report_abuse", "hashes": [hex(&first)] }),
    )
    .await;
    let second = store_one(&f, "Synthetic.Second.Copy");
    assert_ne!(first, second);
    apply(
        &f,
        &c,
        json!({ "op": "report_abuse", "hashes": [hex(&second)] }),
    )
    .await;

    apply(
        &f,
        &c,
        json!({ "op": "remove_cs1", "hashes": [hex(&first)] }),
    )
    .await;
    assert_eq!(repost_rule(&f.api.engine, 0x71).as_deref(), Some("CS-8a"));
    assert_eq!(repost_rule(&reloaded(&f), 0x72).as_deref(), Some("CS-8a"));
    apply(
        &f,
        &c,
        json!({ "op": "remove_cs1", "hashes": [hex(&second)] }),
    )
    .await;
    assert_eq!(repost_rule(&f.api.engine, 0x71), None);
}

fn get(uri: &str, cookie: &str) -> Request<Body> {
    Request::get(uri)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

/// Drops `hash` as ingest does, by today's decision on these files.
fn drop_repost(f: &Fixture, hash: [u8; 20]) {
    let files = files("dropped-");
    let d = f
        .api
        .engine
        .current()
        .judge(
            &Item {
                hashes: &[hash],
                name: "Synthetic.Renamed.Copy",
                files: &files,
                content_type: ContentType::Other,
            },
            None,
            now(),
        )
        .decision
        .expect("refused");
    assert_eq!(d.rule.id(), "CS-8a");
    f.api
        .store
        .lock()
        .unwrap()
        .write(&WriteBatch {
            filtered: &[Filtered {
                hashes: &[hash],
                rule: &d.rule.id(),
                action: d.action.code(),
                held: Some(Held::Tombstone),
                sealed: None,
                evidence: &d.evidence_codes(),
                at: now(),
                expires_at: now() + 86_400,
                adult_hold: false,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
    f.api.held.insert(hash);
}

/// From the warning to taking it back: the preview says what the sizes
/// block, the list shows it, the undo needs the password, and what only
/// the sizes dropped can be fetched again.
#[tokio::test]
async fn a_confirmation_can_be_taken_back_with_what_its_sizes_dropped() {
    let f = fixture();
    let c = logged_in(&f).await;
    let own = store_one(&f, "Synthetic.Marked");
    let report = json!({ "op": "report_abuse", "hashes": [hex(&own)] });
    let (_, _, a) = call(
        &f.app,
        post(
            "/api/v1/filters/preview",
            Some(&c),
            json!({ "change": report }),
        ),
    )
    .await;
    let total: u64 = SIZES.iter().sum();
    assert_eq!(a["blocks_sizes"], json!({ "bytes": total, "files": 2 }));
    assert_eq!(a["confirm"], json!(false), "it only blocks more");
    // Without an index nobody can say how many are stored.
    let uri = format!("/api/v1/filters/same-sizes?hash={}", hex(&own));
    let (status, _, body) = call(&f.app, get(&uri, &c)).await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "stored": null })));
    // One nobody holds blocks only itself.
    let lone = json!({ "op": "report_abuse", "hashes": [hex(&[0x44; 20])] });
    let (_, _, a) = call(
        &f.app,
        post(
            "/api/v1/filters/preview",
            Some(&c),
            json!({ "change": lone }),
        ),
    )
    .await;
    assert!(a.get("blocks_sizes").is_none(), "{a}");

    apply(&f, &c, report).await;
    let copy = [0x71; 20];
    drop_repost(&f, copy);
    let (status, _, body) = call(&f.app, get("/api/v1/filters/confirmed", &c)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entry = &body["entries"][0];
    assert_eq!(entry["hashes"], json!([hex(&own)]));
    assert_eq!(entry["reported"], json!(true));
    assert_eq!(
        entry["by_sizes"],
        json!([{ "bytes": total, "dropped": 1, "files": 2, "shared": false }])
    );
    assert!(!body.to_string().contains("Synthetic"), "no name is kept");

    let undo = json!({ "op": "remove_cs1", "hashes": [hex(&own)] });
    let (status, _, _) = call(
        &f.app,
        post("/api/v1/filters/apply", Some(&c), json!({ "change": undo })),
    )
    .await;
    assert!(!status.is_success(), "it needs the password");
    assert!(f.api.held.contains(&copy));
    let done = apply(&f, &c, undo).await;
    assert_eq!(
        (&done["removed"], &done["released"]),
        (&json!(1), &json!(1))
    );
    assert!(!f.api.held.contains(&copy), "it can be fetched again");
    assert_eq!(repost_rule(&f.api.engine, 0x72), None);
    let (_, _, body) = call(&f.app, get("/api/v1/filters/confirmed", &c)).await;
    assert_eq!(body["entries"], json!([]));
}

#[tokio::test]
async fn the_list_of_confirmed_torrents_needs_a_session() {
    let f = fixture();
    let _ = logged_in(&f).await;
    for uri in ["confirmed", "same-sizes?hash=00"] {
        let uri = format!("/api/v1/filters/{uri}");
        let (status, _, _) = call(&f.app, get(&uri, "")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}
