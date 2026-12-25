//! The Search API key scope (APISEC-01) through the router: a key with
//! `search` reaches `/parse`, `/search`, `/facets` and a torrent's detail
//! and files, reading only, and nothing else; a key without it, or a feed
//! token, gets the guard's existing refusal; and a key sees exactly what
//! Torznab shows one, whatever the query, `hidden` or a facet asks: no
//! private, private-source, remote-unverified, filter-hidden, unverified
//! or Adult torrent, in hits, counts or detail. A session's cursor isn't
//! a key's, nor the other way round.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use lodestar_api::keys::{self, scope};
use lodestar_api::testing::router;
use lodestar_api::{AdultVisibility, ApiState, Auth};
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_classify::Correction;
use lodestar_metainfo::Info;
use lodestar_search::SearchIndex;
use lodestar_store::claims::Claims;
use lodestar_store::unverified::{Network, NewUnverified};
use lodestar_store::{KeyKind, NewApiKey, NewTorrent, SourceId, Store, StoreConfig, flags};
use serde_json::{Value, json};
use tower::ServiceExt;

#[path = "support/remote.rs"]
mod remote;

const PASSWORD: &str = "correct horse battery";

static NEXT_IP: AtomicU32 = AtomicU32::new(1);

/// A fresh address per call, so tests don't share failure buckets.
fn fresh_ip() -> SocketAddr {
    let n = NEXT_IP.fetch_add(1, Ordering::Relaxed);
    SocketAddr::from(([10, 71, (n >> 8) as u8, n as u8], 40000))
}

/// One fixture torrent: its name, whether it's corrected to Adult, and
/// its extra flags. Single-file, 1 MiB.
#[derive(Clone)]
struct T {
    name: &'static str,
    adult: bool,
    flags: i64,
}

fn t(name: &'static str) -> T {
    T {
        name,
        adult: false,
        flags: 0,
    }
}

fn metainfo(name: &[u8]) -> Vec<u8> {
    let entries = vec![
        ("name", OwnedValue::Bytes(name.to_vec())),
        ("piece length", OwnedValue::Int(1 << 16)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
        ("length", OwnedValue::Int(1 << 20)),
    ];
    to_vec(&OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    ))
}

/// Stores and classifies `ts` in a database at `db`, with one feed's
/// unverified claim; their info hashes, in order.
fn build(db: &std::path::Path, ts: &[T]) -> (Store, Vec<String>) {
    let mut store = Store::open(db, StoreConfig::default()).unwrap();
    let raws: Vec<Vec<u8>> = ts.iter().map(|t| metainfo(t.name.as_bytes())).collect();
    // An import from another indexer's database carries no info dict, so
    // its metadata was never hashed here: it reads as `imported`.
    let infos: Vec<Info> = raws
        .iter()
        .zip(ts)
        .map(|(r, t)| {
            let mut info = Info::parse(r).unwrap();
            if t.flags & flags::IMPORTED != 0 {
                info.info_size = 0;
            }
            info
        })
        .collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(&raws)
        .zip(ts)
        .enumerate()
        .map(|(i, ((info, raw), t))| NewTorrent {
            info,
            raw_info: (t.flags & flags::IMPORTED == 0).then_some(raw.as_slice()),
            discovered_at: 1_700_000_000 + i as i64,
            metadata_at: 1_700_000_001 + i as i64,
            extra_flags: t.flags & !flags::REMOTE_UNVERIFIED,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    let ids: Vec<i64> = store
        .insert(&batch)
        .unwrap()
        .into_iter()
        .map(|i| i.id())
        .collect();
    for (id, t) in ids.iter().zip(ts) {
        if t.flags & flags::REMOTE_UNVERIFIED != 0 {
            remote::mark_remote_unverified(&store, *id);
        }
    }
    let mut enriched = Vec::new();
    for (id, t) in ids.iter().zip(ts) {
        let row = store.torrent(*id).unwrap().unwrap();
        let tree = store.files(*id).unwrap().unwrap();
        let files = lodestar_classify::file_infos(
            &tree.files,
            tree.encoding,
            lodestar_store::hold_sig::layout(row.piece_len, row.flags),
        );
        let correction = Correction {
            adult: t.adult.then_some(true),
            not_junk: false,
        };
        let (e, _) = lodestar_filter::reclassify::enrich_corrected(&row.name, &files, correction);
        enriched.push((*id, e));
    }
    store.set_enrichments(&enriched).unwrap();
    let feed = store.register_source("nyaa", "1", 1_700_000_000).unwrap();
    let claims = Claims {
        name: Some("Secret Unverified Claim Thing".into()),
        ..Claims::default()
    };
    store
        .put_unverified(&[NewUnverified {
            network: Network::Bt,
            key: &[7; 20],
            source: feed,
            private_source: false,
            claims: Some(&claims),
            at: 1_700_000_100,
        }])
        .unwrap();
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
    (store, hashes)
}

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    users: Arc<Mutex<Store>>,
    hashes: Vec<String>,
    _dir: tempfile::TempDir,
}

/// The app over `ts`, with "Show adult content" on, so a key's view is
/// narrower than the session's. With `stale_index`, the index is built
/// from the same torrents with no flags and no Adult correction, as one
/// that hasn't caught up would be: only the stored rows decide.
fn fixture(ts: &[T], stale_index: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let (mut store, hashes) = build(&db, ts);
    let mut twin = stale_index.then(|| {
        let plain: Vec<T> = ts.iter().map(|x| t(x.name)).collect();
        build(&dir.path().join("twin.db"), &plain).0
    });
    let ids = lodestar_search::hashes::StoreHashes::open(&db, StoreConfig::default()).unwrap();
    let index = SearchIndex::in_memory()
        .unwrap()
        .with_hash_ids(Arc::new(ids));
    {
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(twin.as_mut().unwrap_or(&mut store), 100_000)
            .unwrap();
        w.commit().unwrap();
    }
    drop(store);
    drop(twin);
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let users = Arc::new(Mutex::new(
        Store::open(&db, StoreConfig::default()).unwrap(),
    ));
    let app = Router::new().nest(
        "/api/v1",
        router(ApiState {
            auth: auth.clone(),
            index: Some(index.into()),
            reader: Arc::new(Mutex::new(
                Store::open_reader(&db, StoreConfig::default()).unwrap(),
            )),
            filters: None,
            settings: None,
            ops: None,
            adult: AdultVisibility::follow(|| true),
            user_data: Some(users.clone()),
            insights: None,
            hot: None,
            events: None,
        }),
    );
    Fixture {
        app,
        auth,
        users,
        hashes,
        _dir: dir,
    }
}

#[derive(Debug)]
struct Reply {
    status: StatusCode,
    body: Value,
}

impl Reply {
    fn code(&self) -> Option<&str> {
        self.body["error"]["code"].as_str()
    }
}

impl Fixture {
    /// A stored secret of `kind` with `scopes`.
    fn key(&self, kind: KeyKind, scopes: u32) -> String {
        let m = keys::mint(kind).unwrap();
        self.users
            .lock()
            .unwrap()
            .create_api_key(
                &NewApiKey {
                    kind,
                    name: "integration",
                    prefix: &m.prefix,
                    hash: m.hash,
                    scopes,
                    saved_search_id: None,
                    expires_at: None,
                },
                0,
            )
            .unwrap();
        m.secret.expose().to_string()
    }

    fn search_key(&self) -> String {
        self.key(KeyKind::ApiKey, scope::SEARCH)
    }

    /// Sets up the admin, accepting the notice: the session cookie.
    async fn session(&self) -> String {
        let token = self.auth.setup_token().unwrap();
        let body = serde_json::json!({
            "token": token,
            "password": PASSWORD,
            "notice_version": lodestar_api::legal::NOTICE_VERSION,
        });
        let mut req = Request::post("/api/v1/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(fresh_ip()));
        let resp = self.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    async fn send(&self, method: Method, uri: &str, headers: &[(&str, &str)]) -> Reply {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let mut req = b.body(Body::empty()).unwrap();
        req.extensions_mut().insert(ConnectInfo(fresh_ip()));
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 24)
            .await
            .unwrap();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    /// `GET /api/v1<path>` with `X-Api-Key: key`.
    async fn as_key(&self, key: &str, path: &str) -> Reply {
        self.send(
            Method::GET,
            &format!("/api/v1{path}"),
            &[("x-api-key", key)],
        )
        .await
    }

    /// `GET /api/v1<path>` with the session cookie.
    async fn as_session(&self, cookie: &str, path: &str) -> Reply {
        self.send(
            Method::GET,
            &format!("/api/v1{path}"),
            &[("cookie", cookie)],
        )
        .await
    }
}

/// The names of a search's hits.
fn names(r: &Reply) -> Vec<String> {
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let mut out: Vec<String> = r.body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["name"].as_str().unwrap().to_string())
        .collect();
    out.sort();
    out
}

#[tokio::test]
async fn a_search_key_reaches_the_search_reads_and_nothing_more() {
    let f = fixture(&[t("Visible Thing.txt")], false);
    let key = f.search_key();
    let hash = f.hashes[0].clone();
    for path in [
        "/parse?q=thing".to_string(),
        "/search?q=thing".to_string(),
        "/facets?q=thing".to_string(),
        format!("/torrents/{hash}"),
        format!("/torrents/{hash}/files"),
    ] {
        let r = f.as_key(&key, &path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
    }
    // Every way a key comes.
    let bearer = format!("Bearer {key}");
    for (uri, h) in [
        (
            "/api/v1/search?q=thing".to_string(),
            Some(("authorization", bearer.as_str())),
        ),
        (format!("/api/v1/search?q=thing&apikey={key}"), None),
    ] {
        let headers: Vec<(&str, &str)> = h.into_iter().collect();
        let r = f.send(Method::GET, &uri, &headers).await;
        assert_eq!(names(&r), ["Visible Thing.txt"]);
    }
    // Reads only: a POST is refused before it runs.
    for path in ["/search", "/facets"] {
        let r = f
            .send(
                Method::POST,
                &format!("/api/v1{path}"),
                &[("x-api-key", &key), ("content-type", "application/json")],
            )
            .await;
        assert_eq!(
            (r.status, r.code()),
            (StatusCode::FORBIDDEN, Some("key_read_only")),
            "{path}"
        );
    }
    // The index's state, the hidden count, siblings and everything else
    // stay the session's.
    for (method, path) in [
        (Method::GET, "/search/state".to_string()),
        (Method::POST, "/search/hidden".to_string()),
        (Method::GET, format!("/torrents/{hash}/siblings")),
        (Method::GET, "/suggest?q=thi".to_string()),
        (Method::GET, "/discover".to_string()),
    ] {
        let r = f
            .send(method, &format!("/api/v1{path}"), &[("x-api-key", &key)])
            .await;
        assert_eq!(
            (r.status, r.code()),
            (StatusCode::UNAUTHORIZED, Some("login_required")),
            "{path}"
        );
    }
    // Torznab wants its own scope.
    let r = f
        .send(
            Method::GET,
            &format!("/api/v1/torznab/api?t=search&apikey={key}"),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_key_without_the_scope_gets_the_existing_refusal() {
    let f = fixture(&[t("Visible Thing.txt")], false);
    let other = f.key(KeyKind::ApiKey, scope::TORZNAB | scope::FEEDS);
    let token = f.key(KeyKind::FeedToken, scope::FEEDS);
    let hash = &f.hashes[0];
    for path in [
        "/parse?q=thing".to_string(),
        "/search?q=thing".to_string(),
        "/facets?q=thing".to_string(),
        format!("/torrents/{hash}"),
        format!("/torrents/{hash}/files"),
    ] {
        let r = f.as_key(&other, &path).await;
        assert_eq!(
            (r.status, r.code()),
            (StatusCode::FORBIDDEN, Some("key_scope")),
            "{path}"
        );
        // A feed token is a token only on feed routes: as a key it's
        // the wrong form, and as `?token=` it isn't read here at all.
        let r = f.as_key(&token, &path).await;
        assert_eq!(
            (r.status, r.code()),
            (StatusCode::UNAUTHORIZED, Some("bad_api_key")),
            "{path}"
        );
        let sep = if path.contains('?') { '&' } else { '?' };
        let r = f
            .send(
                Method::GET,
                &format!("/api/v1{path}{sep}token={token}"),
                &[],
            )
            .await;
        assert_eq!(
            (r.status, r.code()),
            (StatusCode::UNAUTHORIZED, Some("login_required")),
            "{path}"
        );
    }
}

/// Torznab's exclusions (`tests/torznab.rs`,
/// `private_hidden_and_unverified_are_never_served`), plus Adult, which a
/// key never sees: "Show adult content" is on for the session here.
fn withheld_library() -> Vec<T> {
    let mut ts = vec![t("Visible Thing.txt")];
    for (name, flag) in [
        ("Secret Private Source Thing.txt", flags::PRIVATE_SOURCE),
        ("Secret Bep27 Private Thing.txt", flags::PRIVATE),
        (
            "Secret Remote Unverified Thing.txt",
            flags::REMOTE_UNVERIFIED,
        ),
        ("Secret Hidden Thing.txt", flags::HIDDEN),
    ] {
        let mut x = t(name);
        x.flags = flag;
        ts.push(x);
    }
    let mut adult = t("Secret.Adult.Thing.XXX.mp4");
    adult.adult = true;
    ts.push(adult);
    let mut import = t("Visible Imported Thing.txt");
    import.flags = flags::IMPORTED;
    ts.push(import);
    ts
}

/// The import's place in [`withheld_library`].
const IMPORT: usize = 6;

#[tokio::test]
async fn a_key_never_sees_what_torznab_never_serves() {
    let f = fixture(&withheld_library(), false);
    let key = f.search_key();
    let cookie = f.session().await;
    for q in [
        "/search?q=thing",
        "/search?q=secret",
        "/search",
        "/search?hidden=true",
        "/search?q=secret&hidden=true",
        "/search?q=verified:no",
        "/search?q=verified:yes,imported,no+secret",
        "/search?q=flag:hidden",
        "/search?q=hidden:yes",
        "/search?q=flag:private",
        "/search?q=flag:private_source",
        "/search?q=type:adult",
        "/search?q=adult:scene",
        "/search?q=secret+OR+thing&exact=true",
        "/search?q=secret&collapse=group",
    ] {
        let r = f.as_key(&key, q).await;
        assert_eq!(r.status, StatusCode::OK, "{q}: {}", r.body);
        let text = r.body["hits"].to_string();
        assert!(!text.contains("Secret"), "{q}: {text}");
        // Nothing withheld is counted either: the two visible ones (the
        // fetched one and the import) at most.
        assert!(r.body["total"].as_u64().unwrap() <= 2, "{q}: {}", r.body);
        if let Some(rec) = r.body["recovery"].as_object() {
            assert!(!Value::Object(rec.clone()).to_string().contains("Secret"));
        }
    }
    assert_eq!(
        names(&f.as_key(&key, "/search?q=thing").await),
        ["Visible Imported Thing.txt", "Visible Thing.txt"]
    );
    // The session sees them where it asks: the key's view is narrower.
    let session = names(&f.as_session(&cookie, "/search?q=secret&hidden=true").await);
    assert!(
        session.contains(&"Secret Hidden Thing.txt".to_string()),
        "{session:?}"
    );
    assert!(
        session.contains(&"Secret.Adult.Thing.XXX.mp4".to_string()),
        "{session:?}"
    );
    assert!(
        session.contains(&"Secret Private Source Thing.txt".to_string()),
        "{session:?}"
    );

    // Facets count only what the key's search shows, whatever a facet
    // strips: `verified`, `private` and `type` never count a withheld one.
    for q in [
        "/facets?q=thing",
        "/facets?q=thing&hidden=true",
        "/facets?q=verified:no+thing",
        "/facets?q=flag:private",
    ] {
        let r = f.as_key(&key, q).await;
        assert_eq!(r.status, StatusCode::OK, "{q}: {}", r.body);
        assert!(r.body["total"].as_u64().unwrap() <= 2, "{q}: {}", r.body);
        let facets = &r.body["facets"];
        let count = |facet: &str, value: &str| {
            facets[facet]["values"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|v| v["value"] == value)
                .map(|v| v["count"].as_u64().unwrap())
                .sum::<u64>()
        };
        assert_eq!(count("verified", "no"), 0, "{q}: {facets}");
        assert_eq!(count("private", "yes"), 0, "{q}: {facets}");
        assert_eq!(count("type", "adult"), 0, "{q}: {facets}");
    }
    let session = f.as_session(&cookie, "/facets?q=thing&hidden=true").await;
    assert!(
        session.body["total"].as_u64().unwrap() > 2,
        "{}",
        session.body
    );

    // Detail and files: the same 404 as a hash nobody has, so a key can't
    // tell one exists. The session opens each.
    for hash in &f.hashes[1..IMPORT] {
        for path in [
            format!("/torrents/{hash}"),
            format!("/torrents/{hash}/files"),
        ] {
            let r = f.as_key(&key, &path).await;
            assert_eq!(
                (r.status, r.code()),
                (StatusCode::NOT_FOUND, Some("torrent_not_found")),
                "{path}"
            );
            let r = f.as_session(&cookie, &path).await;
            assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
        }
    }
}

/// A remote worker's find the coordinator never hashed reads as
/// `imported`, but has an index term of its own, which a key's view
/// leaves out: by hash, by a prefix of its name, by `verified:imported`,
/// by `sig:` or through a facet narrowed to it, a key counts nothing,
/// where the session does.
#[tokio::test]
async fn a_key_counts_no_remote_unverified_row() {
    let f = fixture(&withheld_library(), false);
    let key = f.search_key();
    let cookie = f.session().await;
    let remote = &f.hashes[3];
    for q in [
        format!("/search?q=hash:{remote}"),
        format!("/search?q={remote}"),
        "/search?q=remot*".to_string(),
        "/search?q=remot*&exact=true".to_string(),
        "/search?q=unverif*+secret".to_string(),
        "/facets?q=remot*".to_string(),
        format!("/facets?q=hash:{remote}"),
        "/search?q=verified:imported+remot*".to_string(),
        "/facets?q=verified:imported+remot*".to_string(),
        format!("/search?q=sig:{remote}+remot*"),
        format!("/search?q=sig:{}+remot*", f.hashes[0]),
    ] {
        let r = f.as_key(&key, &q).await;
        assert_eq!(r.status, StatusCode::OK, "{q}: {}", r.body);
        assert_eq!(r.body["total"], 0, "{q}: {}", r.body);
        let r = f.as_session(&cookie, &q).await;
        assert_eq!(r.status, StatusCode::OK, "{q}: {}", r.body);
        assert_eq!(r.body["total"], 1, "{q}: session: {}", r.body);
    }
}

#[tokio::test]
async fn stored_rows_decide_for_a_key_when_the_index_lags() {
    let f = fixture(&withheld_library(), true);
    let key = f.search_key();
    // The stale index finds every one; only the visible ones are served.
    let visible = ["Visible Imported Thing.txt", "Visible Thing.txt"];
    for q in [
        "/search?q=thing",
        "/search?q=thing&limit=1",
        "/search?q=secret",
    ] {
        let r = f.as_key(&key, q).await;
        let shown = names(&r);
        assert!(
            shown.iter().all(|n| visible.contains(&n.as_str())),
            "{q}: {shown:?}"
        );
    }
    assert_eq!(names(&f.as_key(&key, "/search?q=thing").await), visible);
    for hash in &f.hashes[1..IMPORT] {
        let r = f.as_key(&key, &format!("/torrents/{hash}")).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{hash}");
    }
}

/// A page's total is the index's, less the rows the page left out: exact
/// when the page holds every match, an estimate when more lie past it.
#[tokio::test]
async fn a_page_corrects_its_total_by_what_it_left_out() {
    let f = fixture(&withheld_library(), true);
    let key = f.search_key();
    let r = f.as_key(&key, "/search?q=thing").await;
    let served = r.body["hits"].as_array().unwrap().len();
    assert_eq!(served, 2, "{}", r.body);
    assert_eq!(r.body["total"], served, "{}", r.body);
    assert_eq!(r.body["total_approx"], false, "{}", r.body);
    // The index finds four; the stored rows serve none.
    let r = f.as_key(&key, "/search?q=secret").await;
    assert_eq!(
        (&r.body["total"], &r.body["total_approx"]),
        (&json!(0), &json!(false)),
        "{}",
        r.body
    );
    let r = f.as_key(&key, "/search?q=secret&limit=1").await;
    assert_eq!(r.body["hits"], json!([]), "{}", r.body);
    assert_eq!(r.body["total_approx"], true, "{}", r.body);
    assert!(r.body["total"].as_u64() < Some(4), "{}", r.body);
    // Nothing dropped: the index's count, as it was.
    let cookie = f.session().await;
    let r = f.as_session(&cookie, "/search?q=visible").await;
    assert_eq!(r.body["total"], 2, "{}", r.body);
    assert_eq!(r.body["total_approx"], false, "{}", r.body);
}

/// A match the index finds but the store doesn't hold, before the index's
/// next pass, counts nothing: no hits, a total of 0, exact.
#[tokio::test]
async fn a_match_gone_from_the_store_counts_nothing() {
    let f = fixture(&[t("Gone Thing.txt"), t("Kept Thing.txt")], false);
    let hash: Vec<u8> = (0..20)
        .map(|i| u8::from_str_radix(&f.hashes[0][2 * i..2 * i + 2], 16).unwrap())
        .collect();
    f.users
        .lock()
        .unwrap()
        .delete_torrents(&[hash.try_into().unwrap()])
        .unwrap();
    let cookie = f.session().await;
    let key = f.search_key();
    for r in [
        f.as_session(&cookie, "/search?q=gone").await,
        f.as_key(&key, "/search?q=gone").await,
    ] {
        assert_eq!(r.body["hits"], json!([]), "{}", r.body);
        assert_eq!(r.body["total"], 0, "{}", r.body);
        assert_eq!(r.body["total_approx"], false, "{}", r.body);
    }
}

#[tokio::test]
async fn a_cursor_is_only_for_the_view_that_made_it() {
    let ts = [
        t("Paged Thing One.txt"),
        t("Paged Thing Two.txt"),
        t("Paged Thing Three.txt"),
    ];
    let f = fixture(&ts, false);
    let key = f.search_key();
    let cookie = f.session().await;
    let first = |r: &Reply| r.body["next_cursor"].as_str().unwrap().to_string();
    let by_session = first(&f.as_session(&cookie, "/search?q=paged&limit=1").await);
    let by_key = first(&f.as_key(&key, "/search?q=paged&limit=1").await);
    // Each reads on from its own.
    let r = f
        .as_session(
            &cookie,
            &format!("/search?q=paged&limit=1&cursor={by_session}"),
        )
        .await;
    assert_eq!(names(&r).len(), 1);
    let r = f
        .as_key(&key, &format!("/search?q=paged&limit=1&cursor={by_key}"))
        .await;
    assert_eq!(names(&r).len(), 1);
    // Neither reads the other's: the view is part of the cursor.
    let r = f
        .as_key(
            &key,
            &format!("/search?q=paged&limit=1&cursor={by_session}"),
        )
        .await;
    assert_eq!(
        (r.status, r.code()),
        (StatusCode::BAD_REQUEST, Some("bad_cursor"))
    );
    let r = f
        .as_session(&cookie, &format!("/search?q=paged&limit=1&cursor={by_key}"))
        .await;
    assert_eq!(
        (r.status, r.code()),
        (StatusCode::BAD_REQUEST, Some("bad_cursor"))
    );
    // Nor a facet's lease.
    let r = f
        .as_key(&key, &format!("/facets?q=paged&lease={by_session}"))
        .await;
    assert_eq!(
        (r.status, r.code()),
        (StatusCode::BAD_REQUEST, Some("bad_cursor"))
    );
}

/// `sig:` by info hash resolves its reference within a key's view: a
/// withheld torrent's hash answers as one nobody has (nothing), and a
/// visible one's finds only the visible torrents sharing its payload
/// (every fixture torrent shares one). The session's reference sees what
/// the session sees.
#[tokio::test]
async fn a_keys_sig_reference_resolves_within_its_view() {
    let f = fixture(&withheld_library(), false);
    let key = f.search_key();
    let cookie = f.session().await;
    let unknown = "cd".repeat(20);
    let mut withheld: Vec<&String> = f.hashes[1..IMPORT].iter().collect();
    withheld.push(&unknown);
    for hash in withheld {
        for route in ["search", "facets"] {
            let q = format!("/{route}?q=sig:{hash}");
            let r = f.as_key(&key, &q).await;
            assert_eq!(r.status, StatusCode::OK, "{q}: {}", r.body);
            assert_eq!(r.body["total"], 0, "{q}: {}", r.body);
        }
        // Negated, it excludes nothing: the reference resolves to none.
        let q = format!("/search?q=thing+-sig:{hash}");
        assert_eq!(
            names(&f.as_key(&key, &q).await),
            ["Visible Imported Thing.txt", "Visible Thing.txt"],
            "{q}"
        );
    }
    for hash in [&f.hashes[0], &f.hashes[IMPORT]] {
        let q = format!("/search?q=sig:{hash}");
        let r = f.as_key(&key, &q).await;
        assert_eq!(
            names(&r),
            ["Visible Imported Thing.txt", "Visible Thing.txt"],
            "{q}"
        );
        assert_eq!(r.body["total"], 2, "{q}: {}", r.body);
        let r = f.as_key(&key, &format!("/facets?q=sig:{hash}")).await;
        assert_eq!(r.body["total"], 2, "{q}: {}", r.body);
    }
    let r = f.as_key(&key, "/search?q=sig:0123456789abcdef").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // The session's reference to a private torrent resolves, and finds
    // what the session sees.
    let r = f
        .as_session(&cookie, &format!("/search?q=sig:{}", f.hashes[2]))
        .await;
    assert!(r.body["total"].as_u64().unwrap() > 2, "{}", r.body);
}

/// Imports come back for a key, as Torznab serves them: in hits, totals,
/// the Verified facet and detail, while the remote row stays out.
#[tokio::test]
async fn a_key_sees_imports() {
    let f = fixture(&withheld_library(), false);
    let key = f.search_key();
    let imported = "Visible Imported Thing.txt";
    for q in [
        "/search?q=imported",
        "/search?q=verified:imported",
        "/search?q=verified:imported+thing",
    ] {
        let r = f.as_key(&key, q).await;
        assert_eq!(names(&r), [imported], "{q}");
        assert_eq!(r.body["total"], 1, "{q}: {}", r.body);
        assert_eq!(r.body["hits"][0]["imported"], true, "{q}: {}", r.body);
    }
    let r = f.as_key(&key, "/facets?q=thing").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["total"], 2, "{}", r.body);
    let verified: Vec<(String, u64)> = r.body["facets"]["verified"]["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["value"].as_str().unwrap().to_string(),
                v["count"].as_u64().unwrap(),
            )
        })
        .filter(|(_, c)| *c > 0)
        .collect();
    assert!(
        verified.contains(&("imported".to_string(), 1)),
        "{verified:?}"
    );
    assert!(verified.contains(&("yes".to_string(), 1)), "{verified:?}");
    let hash = &f.hashes[IMPORT];
    for path in [
        format!("/torrents/{hash}"),
        format!("/torrents/{hash}/files"),
    ] {
        let r = f.as_key(&key, &path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
    }
}

/// Without a plugin listing (this fixture has none, as when it fails),
/// no source counts as public: a key's `source:` is refused whatever it
/// names (fails closed), and the session's isn't.
#[tokio::test]
async fn without_a_plugin_listing_a_key_names_no_source() {
    let f = fixture(&[t("Visible Thing.txt")], false);
    let key = f.search_key();
    let cookie = f.session().await;
    for q in ["/search?q=source:dht", "/facets?q=source:dht"] {
        let r = f.as_key(&key, q).await;
        assert_eq!(
            (r.status, r.code()),
            (StatusCode::BAD_REQUEST, Some("key_source")),
            "{q}"
        );
        let r = f.as_session(&cookie, q).await;
        assert_eq!(r.status, StatusCode::OK, "{q}: {}", r.body);
    }
}

/// A key's view also bounds ids, scores and explain: its hits and
/// detail carry no `id`, its hits no `score`, and `explain` is refused
/// with one fixed answer, whatever else the request asks. The session
/// keeps all three.
#[tokio::test]
async fn a_key_gets_no_ids_scores_or_explain() {
    let f = fixture(&withheld_library(), false);
    let key = f.search_key();
    let cookie = f.session().await;
    for q in ["/search?q=thing", "/search?q=thing&sort=size"] {
        let r = f.as_key(&key, q).await;
        assert_eq!(names(&r).len(), 2, "{q}");
        for h in r.body["hits"].as_array().unwrap() {
            let h = h.as_object().unwrap();
            assert!(
                !h.contains_key("id") && !h.contains_key("score"),
                "{q}: {h:?}"
            );
        }
        let r = f.as_session(&cookie, q).await;
        for h in r.body["hits"].as_array().unwrap() {
            assert!(h["id"].is_i64() && h["score"].is_f64(), "{q}: {h}");
        }
    }
    let mut refusals = Vec::new();
    for q in [
        "/search?q=thing&explain=1",
        "/search?q=secret&explain=true",
        "/search?q=thing&explain=1&collapse=group",
        "/search?q=thing&explain=1&offset=5",
    ] {
        let r = f.as_key(&key, q).await;
        assert_eq!(
            (r.status, r.code()),
            (StatusCode::BAD_REQUEST, Some("key_explain")),
            "{q}"
        );
        refusals.push(r.body.to_string());
    }
    assert!(refusals.windows(2).all(|w| w[0] == w[1]), "{refusals:#?}");
    let r = f.as_session(&cookie, "/search?q=thing&explain=1").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["explain"].is_object(), "{}", r.body);
    // Detail too: no `id` for a key, the session's has it.
    for hash in [&f.hashes[0], &f.hashes[IMPORT]] {
        let path = format!("/torrents/{hash}");
        let r = f.as_key(&key, &path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
        assert!(r.body.get("id").is_none(), "{path}: {}", r.body);
        let r = f.as_session(&cookie, &path).await;
        assert!(r.body["id"].is_i64(), "{path}: {}", r.body);
    }
}

/// [`withheld_library`] with more visible torrents, to page through.
fn paging_library() -> Vec<T> {
    let mut ts = withheld_library();
    for name in [
        "Visible Paged Thing Alpha.txt",
        "Visible Paged Thing Beta Thing.txt",
        "Visible Paged Thing Gamma.txt",
        "Visible Paged Thing Delta Thing Thing.txt",
        "Visible Paged Thing Epsilon.txt",
    ] {
        ts.push(t(name));
    }
    ts
}

/// The names of a search's hits, in the order served.
fn in_order(r: &Reply) -> Vec<String> {
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["name"].as_str().unwrap().to_string())
        .collect()
}

fn next_cursor(r: &Reply) -> Option<String> {
    r.body["next_cursor"].as_str().map(str::to_string)
}

/// A sealed cursor's body: its hex without the 4-byte epoch and the
/// 16-byte tag.
fn cursor_body(sealed: &str) -> Vec<u8> {
    let bytes: Vec<u8> = (0..sealed.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&sealed[i..i + 2], 16).unwrap())
        .collect();
    bytes[4..bytes.len() - 16].to_vec()
}

/// Who reads: a key's secret, or a session's cookie.
#[derive(Clone, Copy)]
enum Who<'a> {
    Key(&'a str),
    Session(&'a str),
}

impl Fixture {
    async fn read(&self, who: Who<'_>, path: &str) -> Reply {
        match who {
            Who::Key(k) => self.as_key(k, path).await,
            Who::Session(c) => self.as_session(c, path).await,
        }
    }

    /// Every page of `first` (a path with `limit`) as `who`, following
    /// `next_cursor`: the names in order, and each cursor given out.
    async fn page_all(&self, who: Who<'_>, first: &str) -> (Vec<String>, Vec<String>) {
        let mut r = self.read(who, first).await;
        let mut rows = in_order(&r);
        let mut cursors = Vec::new();
        while let Some(c) = next_cursor(&r) {
            r = self.read(who, &format!("{first}&cursor={c}")).await;
            rows.extend(in_order(&r));
            cursors.push(c);
            assert!(cursors.len() < 100, "paging doesn't end");
        }
        (rows, cursors)
    }
}

const PAGED_QUERIES: [&str; 5] = [
    "q=thing",
    "q=thing&sort=size",
    "q=thing&sort=%2Bdiscovered",
    "q=thing&sort=-discovered",
    "q=thing&collapse=group",
];

/// A key pages through every sort, collapsed or not, at every page
/// size, and gets the rows one large page gives, in the same order;
/// so does a session, through its own cursors.
#[tokio::test]
async fn a_key_pages_through_the_same_rows_as_one_page() {
    let f = fixture(&paging_library(), false);
    let key = f.search_key();
    let cookie = f.session().await;
    for q in PAGED_QUERIES {
        let r = f.as_key(&key, &format!("/search?{q}&limit=100")).await;
        // Collapsed results really are, so their cursors are too.
        assert_eq!(r.body["groups"].is_u64(), q.contains("collapse"), "{q}");
        let whole = in_order(&r);
        assert_eq!(whole.len(), 7, "{q}: {whole:?}");
        for limit in 1..=4 {
            let first = format!("/search?{q}&limit={limit}");
            let (rows, cursors) = f.page_all(Who::Key(&key), &first).await;
            assert_eq!(rows, whole, "{q}, limit {limit}");
            assert_eq!(
                cursors.len(),
                (whole.len() - 1) / limit,
                "{q}, limit {limit}"
            );
            // A key's cursor read again gives the same page again.
            if let Some(c) = cursors.first() {
                let again = format!("{first}&cursor={c}");
                assert_eq!(
                    in_order(&f.as_key(&key, &again).await),
                    whole[limit..(2 * limit).min(whole.len())],
                    "{q}, limit {limit}"
                );
            }
        }
        let session_whole = in_order(
            &f.as_session(&cookie, &format!("/search?{q}&limit=100"))
                .await,
        );
        let (rows, _) = f
            .page_all(Who::Session(&cookie), &format!("/search?{q}&limit=2"))
            .await;
        assert_eq!(rows, session_whole, "{q}: session");
    }
}

/// A key's cursor holds only what its view allows: exactly a version,
/// the lease, the search's fingerprint and a step, the same lease and
/// fingerprint on every page, and none of what a session's cursor of the
/// same search holds. A session's cursor is the full cursor it always
/// was.
#[tokio::test]
async fn a_keys_cursor_is_opaque() {
    use lodestar_search::{Cursor, KeyCursor, Position};
    let f = fixture(&paging_library(), false);
    let key = f.search_key();
    let cookie = f.session().await;
    for q in PAGED_QUERIES {
        let first = format!("/search?{q}&limit=1");
        let (_, by_key) = f.page_all(Who::Key(&key), &first).await;
        let (_, by_key_again) = f.page_all(Who::Key(&key), &first).await;
        let (_, by_session) = f.page_all(Who::Session(&cookie), &first).await;
        // The same search paged again: each page's cursor shares no
        // 8-byte run with the first paging's, beyond the fingerprint
        // (bytes 17 to 25), which names the same search.
        assert_eq!(by_key_again.len(), by_key.len(), "{q}");
        for (a, b) in by_key.iter().zip(&by_key_again) {
            let (a, b) = (cursor_body(a), cursor_body(b));
            assert_eq!(a[17..25], b[17..25], "{q}");
            // Windows overlapping the fingerprint (starting at 10 to 24)
            // share its bytes by design, so only the others are compared.
            for (i, w) in a.windows(8).enumerate() {
                if !(10..25).contains(&i) {
                    assert!(!b.windows(8).any(|v| v == w), "{q}: {a:?} {b:?} at {i}");
                }
            }
        }
        assert_eq!(by_key.len(), 6, "{q}");
        // The session sees more, so it pages further.
        assert!(by_session.len() >= by_key.len(), "{q}");
        let keys: Vec<KeyCursor> = by_key
            .iter()
            .map(|c| {
                let body = cursor_body(c);
                assert_eq!(body.len(), KeyCursor::LEN, "{q}: {body:?}");
                assert_eq!(body[0], 3, "{q}");
                assert_eq!(Cursor::from_bytes(&body), None, "{q}");
                let k = KeyCursor::from_bytes(&body).expect("a key cursor");
                assert_eq!(k.to_bytes(), body, "{q}");
                k
            })
            .collect();
        assert!(
            keys.windows(2).all(|w| w[0].lease == w[1].lease
                && w[0].fingerprint == w[1].fingerprint
                && w[0].step != w[1].step),
            "{q}: {keys:?}"
        );
        // Nothing a session's cursor holds beyond the lease and
        // fingerprint is in the key's.
        for (c, k) in by_session.iter().zip(&keys) {
            let body = cursor_body(c);
            assert!(matches!(body[0], 1 | 2), "{q}");
            let full = Cursor::from_bytes(&body).expect("a session cursor");
            assert_eq!(KeyCursor::from_bytes(&body), None, "{q}");
            let mut beyond_lease: Vec<Vec<u8>> = vec![full.served.to_le_bytes().to_vec()];
            match full.position {
                Position::Score { score, addr: a } => {
                    beyond_lease.push(score.to_bits().to_le_bytes().to_vec());
                    beyond_lease.push(addr_bytes(a.segment_ord, a.doc_id));
                }
                Position::Window { start, last } => {
                    for (score, a) in start.into_iter().chain(last) {
                        beyond_lease.push(score.to_bits().to_le_bytes().to_vec());
                        beyond_lease.push(addr_bytes(a.segment_ord, a.doc_id));
                    }
                }
                Position::Field { key, addr: a, .. } => {
                    beyond_lease.push(key.to_le_bytes().to_vec());
                    beyond_lease.push(addr_bytes(a.segment_ord, a.doc_id));
                }
            }
            // Exactly version ‖ lease ‖ fingerprint ‖ step.
            let kb = k.to_bytes();
            assert_eq!(
                [&[3u8][..], &k.lease.0, &k.fingerprint, &k.step.0].concat(),
                kb,
                "{q}"
            );
            for field in &beyond_lease {
                assert!(
                    !kb.windows(field.len()).any(|w| w == field.as_slice()),
                    "{q}: {field:?} in {kb:?}"
                );
            }
        }
    }
}

/// Two fields as a full cursor writes them.
fn addr_bytes(segment: u32, doc: u32) -> Vec<u8> {
    let mut b = segment.to_le_bytes().to_vec();
    b.extend_from_slice(&doc.to_le_bytes());
    b
}

/// A key's cursor reads on only for the key that got it, only while its
/// lease keeps its step (the newest 64), and only in a key's form: what
/// isn't kept answers as an expired cursor, what isn't a key's cursor as
/// a bad one. `/facets` takes a key's cursor as its `lease`.
#[tokio::test]
async fn a_keys_cursor_reads_on_only_while_kept_and_only_for_its_key() {
    let f = fixture(&paging_library(), false);
    let key = f.search_key();
    let other = f.search_key();
    let cookie = f.session().await;
    let first = "/search?q=thing&limit=1";
    let c1 = next_cursor(&f.as_key(&key, first).await).unwrap();
    let path = |c: &str| format!("{first}&cursor={c}");
    let expired = (StatusCode::GONE, Some("cursor_expired"));
    let bad = (StatusCode::BAD_REQUEST, Some("bad_cursor"));
    // Another key's, as another session's would be.
    let r = f.as_key(&other, &path(&c1)).await;
    assert_eq!((r.status, r.code()), expired, "{}", r.body);
    // Its facets read its lease.
    let r = f.as_key(&key, &format!("/facets?q=thing&lease={c1}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = f
        .as_key(&other, &format!("/facets?q=thing&lease={c1}"))
        .await;
    assert_eq!((r.status, r.code()), expired, "{}", r.body);
    // A session's cursor of the same search, or a key's carrying a full
    // cursor's body under a valid seal, isn't a key's cursor; nor is a
    // tampered one.
    let by_session = next_cursor(&f.as_session(&cookie, first).await).unwrap();
    let r = f.as_key(&key, &path(&by_session)).await;
    assert_eq!((r.status, r.code()), bad, "{}", r.body);
    let mut tampered = c1.clone().into_bytes();
    let at = 2 * (4 + 30);
    tampered[at] = if tampered[at] == b'0' { b'1' } else { b'0' };
    let r = f
        .as_key(&key, &path(&String::from_utf8(tampered).unwrap()))
        .await;
    assert_eq!((r.status, r.code()), bad, "{}", r.body);
    // A collapsed search's cursor continues only a collapsed request,
    // and an ungrouped one only an ungrouped one, as a session's does.
    let grouped = format!("{first}&collapse=group");
    let c_grouped = next_cursor(&f.as_key(&key, &grouped).await).unwrap();
    let r = f.as_key(&key, &path(&c_grouped)).await;
    assert_eq!((r.status, r.code()), bad, "{}", r.body);
    let r = f.as_key(&key, &format!("{grouped}&cursor={c1}")).await;
    assert_eq!((r.status, r.code()), bad, "{}", r.body);
    let r = f
        .as_key(&key, &format!("{grouped}&cursor={c_grouped}"))
        .await;
    assert_eq!(in_order(&r).len(), 1, "{}", r.body);
    // Reading the same page again, any number of times, gives the same
    // cursor and uses up nothing: the cursor first given still reads on.
    let again: Vec<String> = {
        let mut out = Vec::new();
        for _ in 0..70 {
            let r = f.as_key(&key, &path(&c1)).await;
            assert_eq!(in_order(&r).len(), 1, "{}", r.body);
            out.push(next_cursor(&r).unwrap());
        }
        out
    };
    assert!(again.windows(2).all(|w| w[0] == w[1]), "{again:?}");
    let r = f.as_key(&key, &path(&c1)).await;
    assert_eq!(in_order(&r).len(), 1, "{}", r.body);
    let r = f.as_key(&key, &format!("/facets?q=thing&lease={c1}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = f.as_key(&key, &path(&again[0])).await;
    assert_eq!(in_order(&r).len(), 1, "{}", r.body);
}

/// A lease keeps a key's 64 most recently used cursors: paging on past
/// 64 newer pages, the first cursor reads as expired, on search and
/// facets, while the newest still reads on.
#[tokio::test]
async fn a_keys_cursor_goes_after_64_newer_pages() {
    let names: Vec<&'static str> = (0..70)
        .map(|n| &*Box::leak(format!("Visible Long Thing {n:03}.txt").into_boxed_str()))
        .collect();
    let ts: Vec<T> = names.iter().map(|n| t(n)).collect();
    let f = fixture(&ts, false);
    let key = f.search_key();
    let first = "/search?q=thing&sort=%2Bdiscovered&limit=1";
    let path = |c: &str| format!("{first}&cursor={c}");
    let expired = (StatusCode::GONE, Some("cursor_expired"));
    let c1 = next_cursor(&f.as_key(&key, first).await).unwrap();
    let mut c = c1.clone();
    for _ in 0..65 {
        let r = f.as_key(&key, &path(&c)).await;
        assert_eq!(in_order(&r).len(), 1, "{}", r.body);
        c = next_cursor(&r).unwrap();
    }
    let r = f.as_key(&key, &path(&c1)).await;
    assert_eq!((r.status, r.code()), expired, "{}", r.body);
    let r = f
        .as_key(
            &key,
            &format!("/facets?q=thing&sort=%2Bdiscovered&lease={c1}"),
        )
        .await;
    assert_eq!((r.status, r.code()), expired, "{}", r.body);
    let r = f.as_key(&key, &path(&c)).await;
    assert_eq!(in_order(&r).len(), 1, "{}", r.body);
}
