//! A report that adds a payload signature puts aside, at the change,
//! every stored torrent the search index finds by either signature
//! variant: its `payload_sig`, or the one its padding flags alone give
//! (`payload_sig_flags`, schema v9), as CS-8a matches either. An index
//! that doesn't carry both variants on every document can't say which
//! torrents match, so the change sets the core gate.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use lodestar_api::dto::filters::{Assessment, Change};
use lodestar_api::filters::FiltersApi;
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_filter::Handle;
use lodestar_metainfo::Info;
use lodestar_pipeline::enrich::Backfill;
use lodestar_search::{Availability, Generations, SearchIndex};
use lodestar_store::{CORE_GATE_KEY, NewTorrent, SourceId, Store, StoreConfig};

const NOW: i64 = 1_800_000_000;
/// Two sizes over 64 KiB and not multiples of it: a specific payload.
const SPECIFIC: [i64; 2] = [70_001, 90_003];
const OTHER: [i64; 2] = [80_011, 100_013];
/// A file flagged as padding that isn't honoured as padding (its name
/// isn't a padding file's): content to `payload_sig`, left out by the
/// flags alone.
const ODD: i64 = 777;

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

/// A multi-file info dict with files of these sizes, each flagged as
/// padding or not.
fn raw(name: &str, files: &[(i64, bool)]) -> Vec<u8> {
    raw_in_pieces(name, files, 16_384)
}

/// [`raw`] with pieces of `piece_len` bytes.
fn raw_in_pieces(name: &str, files: &[(i64, bool)], piece_len: i64) -> Vec<u8> {
    let list = files
        .iter()
        .enumerate()
        .map(|(n, &(len, pad))| {
            let mut e = vec![
                ("length", OwnedValue::Int(len)),
                (
                    "path",
                    OwnedValue::List(vec![OwnedValue::Bytes(format!("part{n}.bin").into_bytes())]),
                ),
            ];
            if pad {
                e.push(("attr", OwnedValue::Bytes(b"p".to_vec())));
            }
            d(e)
        })
        .collect();
    let total: i64 = files.iter().map(|(len, _)| len).sum();
    let pieces = (total + piece_len - 1) / piece_len;
    to_vec(&d(vec![
        ("files", OwnedValue::List(list)),
        ("name", OwnedValue::Bytes(name.as_bytes().to_vec())),
        ("piece length", OwnedValue::Int(piece_len)),
        ("pieces", OwnedValue::Bytes(vec![0; pieces as usize * 20])),
    ]))
}

fn plain(sizes: &[i64]) -> Vec<(i64, bool)> {
    sizes.iter().map(|&s| (s, false)).collect()
}

/// `SPECIFIC` and a flagged file that isn't padding: only its flags'
/// variant is `SPECIFIC`'s signature.
fn flagged() -> Vec<(i64, bool)> {
    let mut f = plain(&SPECIFIC);
    f.push((ODD, true));
    f
}

/// The three torrents: the original upload, one whose flags' variant is
/// its signature, and an unrelated upload.
fn torrents() -> Vec<(String, Vec<(i64, bool)>)> {
    vec![
        ("Original Upload".into(), plain(&SPECIFIC)),
        ("Variant Match".into(), flagged()),
        ("Unrelated Upload".into(), plain(&OTHER)),
    ]
}

/// A store of [`torrents`], indexed by `index` (with its generations),
/// and the API over it; the stored ids in order.
fn setup(index: Option<SearchIndex>) -> (FiltersApi, Vec<i64>, tempfile::TempDir) {
    setup_of(index, torrents())
}

/// [`setup`] with these torrents, stored and indexed in this order.
fn setup_of(
    index: Option<SearchIndex>,
    torrents: Vec<(String, Vec<(i64, bool)>)>,
) -> (FiltersApi, Vec<i64>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    store.register_source("dht", "1", 1).unwrap();
    let ids: Vec<i64> = torrents
        .iter()
        .map(|(name, files)| {
            let raw = raw(name, files);
            let info = Info::parse(&raw).unwrap();
            store
                .insert(&[NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: NOW - 100,
                    metadata_at: NOW - 100,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                }])
                .unwrap()[0]
                .id()
        })
        .collect();
    let index = index.map(|index| {
        let mut w = index.writer(15 << 20).unwrap();
        while w.catch_up(&mut store, 10_000).unwrap() > 0 {}
        w.commit().unwrap();
        index.into()
    });
    let api = FiltersApi {
        store: Arc::new(Mutex::new(store)),
        engine: Arc::new(lodestar_pipeline::default_filter()),
        held: Default::default(),
        sealer: None,
        ips: Default::default(),
        index,
        reenrich: Arc::new(AtomicBool::new(false)),
        jobs: Default::default(),
        quarantine_secs: 30 * 86_400,
        shutdown: Default::default(),
        adult_sources: 0,
    };
    (api, ids, dir)
}

fn served(api: &FiltersApi, id: i64) -> bool {
    api.store.lock().unwrap().torrent(id).unwrap().is_some()
}

fn gated(api: &FiltersApi) -> bool {
    api.store
        .lock()
        .unwrap()
        .setting_i64(CORE_GATE_KEY)
        .unwrap()
        .is_some()
}

fn report(api: &FiltersApi, id: i64) {
    let hash = api
        .store
        .lock()
        .unwrap()
        .torrent(id)
        .unwrap()
        .unwrap()
        .info_hash
        .0;
    let hashes = vec![hash.iter().map(|b| format!("{b:02x}")).collect()];
    api.apply(&Change::ReportAbuse { hashes }, Assessment::default(), NOW)
        .unwrap();
}

/// Judges what waits, as the writer does.
fn judge_waiting(api: &FiltersApi) {
    let handle: &Handle = &api.engine;
    let ctx = Backfill {
        filter: Some(handle),
        quarantine_secs: 30 * 86_400,
        ..Backfill::default()
    };
    let mut store = api.store.lock().unwrap();
    let mut after = 0;
    for _ in 0..16 {
        let Some(b) = lodestar_pipeline::core_rejudge::judge_pending(
            &mut store,
            handle,
            after,
            64,
            &ctx,
            None,
            &|_, _| {},
        )
        .unwrap() else {
            return;
        };
        assert!(!b.engine_behind && !b.rejected);
        if b.wrapped {
            return;
        }
        after = b.last;
    }
    panic!("what waits was never judged");
}

#[test]
fn a_signature_change_puts_aside_a_match_by_either_variant() {
    let (api, ids, _dir) = setup(Some(SearchIndex::in_memory().unwrap()));
    // The fixture is what it says: the second torrent's own signature differs
    // from the original's, its flags' variant doesn't.
    let variants = |files: &[(i64, bool)]| {
        let info = Info::parse(&raw("x", files)).unwrap();
        let f = lodestar_classify::file_infos(
            &info.files,
            info.path_encoding,
            lodestar_classify::payload::Layout::of(&info),
        );
        (
            lodestar_classify::payload::payload_sig(&f),
            lodestar_classify::payload::payload_sig_by_flags(&f),
        )
    };
    let (original, _) = variants(&plain(&SPECIFIC));
    let (own, by_flags) = variants(&flagged());
    assert_ne!(own, original);
    assert_eq!(by_flags, original);

    report(&api, ids[0]);
    assert!(
        !served(&api, ids[1]),
        "the variant match: put aside at the change"
    );
    assert!(served(&api, ids[2]), "an unrelated upload stays served");
    assert!(!gated(&api), "the search covered it");
    judge_waiting(&api);
    assert!(!served(&api, ids[1]), "held once judged");
    assert!(served(&api, ids[2]));
}

/// An index whose documents don't all carry the flags' variant (an older
/// index serving while the current one is built, or a backfill of the
/// field) can't say which torrents match it: the change gates the core,
/// and nothing that may match is served meanwhile.
#[test]
fn an_index_without_the_flags_variant_gates_the_core() {
    let index = SearchIndex::in_memory()
        .unwrap()
        .with_generations(Generations::current().with("payload_sig_flags", 0))
        .unwrap();
    let (api, ids, _dir) = setup(Some(index));
    let availability = api
        .index
        .as_ref()
        .unwrap()
        .index()
        .availability("payload_sig_flags");
    assert_ne!(availability, Availability::Ready);
    assert_eq!(
        api.index
            .as_ref()
            .unwrap()
            .index()
            .availability("payload_sig"),
        Availability::Ready
    );
    report(&api, ids[0]);
    assert!(gated(&api), "no search to rely on");
    assert!(!served(&api, ids[1]));
}

/// A payload exception is checked against stored torrents found by their
/// own signature: the 16 torrents the check reads aren't all ones that
/// hold it only as their flags' variant. There are 16 of those, rare
/// beside the 200 that hold it (so a ranking by how rare each variant is
/// would put them all first), stored before and after those (so the
/// check finds one whichever way equal ranks fall).
#[test]
fn a_payload_exception_finds_its_torrent_past_flags_variants() {
    let variants =
        |from: usize| (from..from + 8).map(|n| (format!("Variant Match {n}"), flagged()));
    let list: Vec<(String, Vec<(i64, bool)>)> = variants(0)
        .chain((0..200).map(|n| (format!("Original Upload {n}"), plain(&SPECIFIC))))
        .chain(variants(8))
        .collect();
    let (api, _ids, _dir) = setup_of(Some(SearchIndex::in_memory().unwrap()), list);
    let change = Change::AddRule {
        query: "unrelated".into(),
        action: "hide".into(),
        unless: None,
        shadow_days: None,
    };
    api.apply(&change, Assessment::default(), NOW).unwrap();
    let rule = api.store.lock().unwrap().rule_set().unwrap().rules[0].id;
    let info = Info::parse(&raw("x", &plain(&SPECIFIC))).unwrap();
    let files = lodestar_classify::file_infos(
        &info.files,
        info.path_encoding,
        lodestar_classify::payload::Layout::of(&info),
    );
    let sig = lodestar_classify::payload::payload_sig(&files).unwrap();
    let change = Change::AddException {
        rule: format!("U-{rule}"),
        what: lodestar_api::dto::filters::MatchInput {
            payload: Some(lodestar_search::query::sig_hex(sig)),
            ..Default::default()
        },
    };
    api.apply(&change, Assessment::default(), NOW)
        .expect("the stored torrent shows the payload is specific");
}

// ---- the siblings panel ----------------------------------------------------

mod siblings {
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::{Request, StatusCode, header};
    use lodestar_api::testing::router;
    use lodestar_api::{AdultVisibility, ApiState, Auth};
    use lodestar_metainfo::Info;
    use lodestar_search::SearchIndex;
    use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::{raw, raw_in_pieces};

    const PASSWORD: &str = "correct horse battery";
    const GIB: i64 = 1 << 30;

    /// Episode `e` of the season: about 1 GiB, a distinctive size.
    fn episode(e: i64) -> i64 {
        GIB + 1_001 * e + 17
    }

    /// A season of 10 episodes, with `extra` files after them.
    fn season(extra: &[(i64, bool)]) -> Vec<(i64, bool)> {
        let mut f: Vec<(i64, bool)> = (0..10).map(|e| (episode(e), false)).collect();
        f.extend_from_slice(extra);
        f
    }

    /// The season; a torrent that also lists a file flagged as padding
    /// that isn't honoured as padding (so its flags' variant is the
    /// season's signature); and an identical clone.
    fn torrents() -> Vec<(String, Vec<(i64, bool)>)> {
        vec![
            ("Season.Ref".into(), season(&[])),
            ("Season.Variant".into(), season(&[(super::ODD, true)])),
            ("Season.Clone".into(), season(&[])),
        ]
    }

    struct Fixture {
        app: Router,
        auth: Arc<Auth>,
        hashes: Vec<String>,
        _dir: tempfile::TempDir,
    }

    fn fixture() -> Fixture {
        fixture_of(torrents(), 16_384)
    }

    /// These torrents, stored and indexed in this order, in pieces of
    /// `piece_len` bytes.
    fn fixture_of(torrents: Vec<(String, Vec<(i64, bool)>)>, piece_len: i64) -> Fixture {
        fixture_hiding(torrents, piece_len, |_| false)
    }

    /// [`fixture_of`], with the torrents `hidden` names stored hidden by
    /// a filter rule.
    fn fixture_hiding(
        torrents: Vec<(String, Vec<(i64, bool)>)>,
        piece_len: i64,
        hidden: impl Fn(&str) -> bool,
    ) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        store.register_source("dht", "1", 1).unwrap();
        let raws: Vec<Vec<u8>> = torrents
            .iter()
            .map(|(n, f)| raw_in_pieces(n, f, piece_len))
            .collect();
        let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
        let batch: Vec<NewTorrent<'_>> = infos
            .iter()
            .zip(&raws)
            .zip(&torrents)
            .map(|((info, raw), (name, _))| NewTorrent {
                info,
                raw_info: Some(raw),
                discovered_at: super::NOW - 100,
                metadata_at: super::NOW - 100,
                extra_flags: if hidden(name) {
                    lodestar_store::flags::HIDDEN
                } else {
                    0
                },
                source: SourceId::new(0).unwrap(),
            })
            .collect();
        store.insert(&batch).unwrap();
        let index_dir = lodestar_search::index_dir(dir.path());
        {
            let index = SearchIndex::open(&index_dir).unwrap();
            let mut w = index.writer(15 << 20).unwrap();
            while w.catch_up(&mut store, 1000).unwrap() > 0 {}
            w.commit().unwrap();
            w.finish().unwrap();
        }
        let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
        let app = Router::new().nest(
            "/api/v1",
            router(ApiState {
                auth: auth.clone(),
                index: Some(SearchIndex::open(&index_dir).unwrap().into()),
                reader: Arc::new(Mutex::new(
                    Store::open_reader(&db, StoreConfig::default()).unwrap(),
                )),
                filters: None,
                settings: None,
                ops: None,
                user_data: None,
                adult: AdultVisibility::follow(|| false),
                insights: None,
                hot: None,
                events: None,
            }),
        );
        let hashes = infos.iter().map(|i| i.primary_hash().to_string()).collect();
        Fixture {
            app,
            auth,
            hashes,
            _dir: dir,
        }
    }

    async fn send(f: &Fixture, mut req: Request<Body>) -> (StatusCode, Value, Option<String>) {
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([10, 62, 0, 1], 1))));
        let resp = f.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_owned());
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 24)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            cookie,
        )
    }

    async fn session(f: &Fixture) -> String {
        let token = f.auth.setup_token().unwrap();
        let req = Request::post("/api/v1/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "token": token, "password": PASSWORD,
                    "notice_version": lodestar_api::legal::NOTICE_VERSION })
                .to_string(),
            ))
            .unwrap();
        send(f, req).await.2.unwrap()
    }

    fn names(group: &Value) -> Vec<String> {
        let mut v: Vec<String> = group["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["name"].as_str().unwrap().to_owned())
            .collect();
        v.sort();
        v
    }

    /// The identical-clones group still confirms each candidate on its
    /// stored files, so a torrent that has the signature only as its
    /// flags' variant isn't listed as identical; the similar-payloads
    /// group leaves out the identical clones by their own signature.
    #[tokio::test]
    async fn identical_clones_are_confirmed_by_their_own_files() {
        let f = fixture();
        let c = session(&f).await;
        let req = Request::get(format!("/api/v1/torrents/{}/siblings", f.hashes[0]))
            .header(header::COOKIE, &c)
            .body(Body::empty())
            .unwrap();
        let (status, body, _) = send(&f, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(names(&body["identical_payload"]), ["Season.Clone"]);
        assert_eq!(body["identical_payload_partial"], false);
        // Its own signature isn't the season's: it's similar, the
        // clone isn't (it's identical).
        assert_eq!(names(&body["similar_payload"]), ["Season.Variant"]);
        // `sig:` finds it by its flags' variant.
        let sig = {
            let info = Info::parse(&raw("x", &season(&[]))).unwrap();
            let files = lodestar_classify::file_infos(
                &info.files,
                info.path_encoding,
                lodestar_classify::payload::Layout::of(&info),
            );
            lodestar_classify::payload::payload_sig(&files).unwrap()
        };
        let req = Request::get(format!(
            "/api/v1/search?q=sig:{}",
            lodestar_search::query::sig_hex(sig)
        ))
        .header(header::COOKIE, &c)
        .body(Body::empty())
        .unwrap();
        let (status, body, _) = send(&f, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            names(&body),
            ["Season.Clone", "Season.Ref", "Season.Variant"]
        );
    }

    /// The 200 candidates the panel reads aren't all torrents that hold
    /// the season's signature only as their flags' variant. There are
    /// 200 of those, rare beside the 400 copies of the season (so a
    /// ranking by how rare each variant is would put them all first),
    /// stored before and after the copies (so the panel finds clones
    /// whichever way equal ranks fall).
    #[tokio::test]
    async fn flags_variants_take_no_place_among_identical_clones() {
        let variants = |from: usize| {
            (from..from + 100)
                .map(|n| (format!("Season.Variant.{n}"), season(&[(super::ODD, true)])))
        };
        let list: Vec<(String, Vec<(i64, bool)>)> = variants(0)
            .chain([("Season.Ref".to_owned(), season(&[]))])
            .chain((0..399).map(|n| (format!("Season.Clone.{n}"), season(&[]))))
            .chain(variants(100))
            .collect();
        // Large pieces keep the 600 info dicts small.
        let f = fixture_of(list, 256 << 20);
        let c = session(&f).await;
        let req = Request::get(format!("/api/v1/torrents/{}/siblings", f.hashes[100]))
            .header(header::COOKIE, &c)
            .body(Body::empty())
            .unwrap();
        let (status, body, _) = send(&f, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let clones = names(&body["identical_payload"]);
        assert!(!clones.is_empty(), "{}", body["identical_payload"]);
        assert!(
            clones.iter().all(|n| n.starts_with("Season.Clone.")),
            "{clones:?}"
        );
    }

    /// The identical-clones group searches only what's shown: more
    /// hidden copies than the 200 places it reads, stored before and
    /// after the shown clone (so whichever way equal ranks fall), don't
    /// push it out.
    #[tokio::test]
    async fn withheld_clones_take_no_place_among_identical_clones() {
        let hidden =
            |from: usize| (from..from + 200).map(|n| (format!("Season.Hidden.{n}"), season(&[])));
        let list: Vec<(String, Vec<(i64, bool)>)> = hidden(0)
            .chain([
                ("Season.Ref".to_owned(), season(&[])),
                ("Season.Clone".to_owned(), season(&[])),
            ])
            .chain(hidden(200))
            .collect();
        let f = fixture_hiding(list, 256 << 20, |name| name.starts_with("Season.Hidden."));
        let c = session(&f).await;
        let req = Request::get(format!("/api/v1/torrents/{}/siblings", f.hashes[200]))
            .header(header::COOKIE, &c)
            .body(Body::empty())
            .unwrap();
        let (status, body, _) = send(&f, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            names(&body["identical_payload"]),
            ["Season.Clone"],
            "{}",
            body["identical_payload"]
        );
    }
}
