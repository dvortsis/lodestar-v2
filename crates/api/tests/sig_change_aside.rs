//! A report or a confirmation that adds a payload signature (CS-8a)
//! takes effect on what's stored at the change: the stored torrents the
//! search index finds with that payload, and every one stored after what
//! the index has read, are put aside in the change's own transaction, so
//! nothing serves them from that moment, and the writer's judgment of what
//! waits holds them. Without a search to rely on, the core gate is set.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use lodestar_api::dto::filters::{Assessment, Change};
use lodestar_api::filters::FiltersApi;
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_filter::Handle;
use lodestar_metainfo::Info;
use lodestar_pipeline::enrich::Backfill;
use lodestar_search::SearchIndex;
use lodestar_store::{
    CORE_GATE_KEY, Filtered, Held, NewTorrent, SourceId, Store, StoreConfig, WriteBatch,
};

const NOW: i64 = 1_800_000_000;
/// Two sizes over 64 KiB and not multiples of it: a specific payload.
const SPECIFIC: [i64; 2] = [70_001, 90_003];
const OTHER: [i64; 2] = [80_011, 100_013];

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

/// A multi-file info dict with files of these sizes.
fn raw(name: &str, sizes: &[i64]) -> Vec<u8> {
    let files = sizes
        .iter()
        .enumerate()
        .map(|(n, &len)| {
            d(vec![
                ("length", OwnedValue::Int(len)),
                (
                    "path",
                    OwnedValue::List(vec![OwnedValue::Bytes(format!("part{n}.bin").into_bytes())]),
                ),
            ])
        })
        .collect();
    let total: i64 = sizes.iter().sum();
    let pieces = (total + 16_383) / 16_384;
    to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", OwnedValue::Bytes(name.as_bytes().to_vec())),
        ("piece length", OwnedValue::Int(16_384)),
        ("pieces", OwnedValue::Bytes(vec![0; pieces as usize * 20])),
    ]))
}

fn store_one(store: &mut Store, name: &str, sizes: &[i64]) -> i64 {
    let raw = raw(name, sizes);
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
}

/// A store of `torrents`, indexed when `indexed`, and the API over it;
/// the stored ids in order.
fn setup(torrents: &[(&str, &[i64])], indexed: bool) -> (FiltersApi, Vec<i64>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    store.register_source("dht", "1", 1).unwrap();
    let ids: Vec<i64> = torrents
        .iter()
        .map(|(name, sizes)| store_one(&mut store, name, sizes))
        .collect();
    let index = indexed.then(|| {
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 10_000).unwrap();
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

fn apply(api: &FiltersApi, change: Change) {
    api.apply(&change, Assessment::default(), NOW).unwrap();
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

fn hex(h: &[u8; 20]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_of(api: &FiltersApi, id: i64) -> [u8; 20] {
    api.store
        .lock()
        .unwrap()
        .torrent(id)
        .unwrap()
        .unwrap()
        .info_hash
        .0
}

fn report(api: &FiltersApi, id: i64) {
    let hashes = vec![hex(&hash_of(api, id))];
    apply(api, Change::ReportAbuse { hashes });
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
fn a_signature_change_puts_its_matches_aside() {
    let (api, ids, _dir) = setup(
        &[
            ("Original Upload", &SPECIFIC),
            ("Renamed Repost", &SPECIFIC),
            ("Unrelated Upload", &OTHER),
        ],
        true,
    );
    report(&api, ids[0]);
    assert!(!served(&api, ids[1]), "the repost: put aside at the change");
    assert!(served(&api, ids[2]));
    assert!(!gated(&api), "the search covered it");
    judge_waiting(&api);
    assert!(!served(&api, ids[1]), "held once judged");
    assert!(served(&api, ids[2]));
}

#[test]
fn rows_past_the_index_are_put_aside_too() {
    let (api, ids, _dir) = setup(
        &[("Original Upload", &SPECIFIC), ("Unrelated Upload", &OTHER)],
        true,
    );
    // Stored after the index last read: the search can't see them.
    let (repost, later) = {
        let mut store = api.store.lock().unwrap();
        (
            store_one(&mut store, "Renamed Repost", &SPECIFIC),
            store_one(&mut store, "Later Upload", &OTHER),
        )
    };
    report(&api, ids[0]);
    assert!(!served(&api, repost));
    assert!(!served(&api, later), "past the index: judged before served");
    assert!(served(&api, ids[1]));
    assert!(!gated(&api));
    judge_waiting(&api);
    assert!(!served(&api, repost));
    assert!(served(&api, later), "not the payload: served again");
}

#[test]
fn a_confirmation_puts_its_signatures_matches_aside() {
    let (api, ids, _dir) = setup(
        &[("Renamed Repost", &SPECIFIC), ("Unrelated Upload", &OTHER)],
        true,
    );
    // A hold that kept the payload's signature of a torrent never stored.
    let held = [0x51; 20];
    let sig = lodestar_store::hold_sig::specific_sig(SPECIFIC.iter().map(|&s| s as u64).collect())
        .unwrap();
    {
        let hashes = [held];
        let mut store = api.store.lock().unwrap();
        store
            .write(&WriteBatch {
                filtered: &[Filtered {
                    hashes: &hashes,
                    rule: "CS-2a",
                    action: 3,
                    held: Some(Held::Quarantine),
                    sealed: Some(b"sealed"),
                    evidence: &[],
                    at: NOW - 10,
                    expires_at: NOW + 86_400,
                    adult_hold: false,
                }],
                hold_sigs: &[(held, sig.into())],
                ..WriteBatch::default()
            })
            .unwrap();
    }
    apply(&api, Change::Confirm { hash: hex(&held) });
    assert!(!served(&api, ids[0]));
    assert!(served(&api, ids[1]));
    assert!(!gated(&api));
    judge_waiting(&api);
    assert!(!served(&api, ids[0]));
}

#[test]
fn with_no_index_a_signature_change_gates_the_core() {
    let (api, ids, _dir) = setup(
        &[
            ("Original Upload", &SPECIFIC),
            ("Renamed Repost", &SPECIFIC),
            ("Unrelated Upload", &OTHER),
        ],
        false,
    );
    report(&api, ids[0]);
    assert!(gated(&api));
    assert!(!served(&api, ids[1]));
    assert!(!served(&api, ids[2]), "the gate serves none until judged");
}

/// A torrent indexed before its file list was complete: its index entry
/// has no payload signature yet, and its re-index is pending. The change
/// puts it aside too.
#[test]
fn a_torrent_waiting_to_be_indexed_again_is_put_aside_too() {
    let (api, ids, _dir) = setup(
        &[("Original Upload", &SPECIFIC), ("Unrelated Upload", &OTHER)],
        false,
    );
    let repost_raw = raw("Renamed Repost", &SPECIFIC);
    let repost = {
        let mut store = api.store.lock().unwrap();
        let mut partial = Info::parse(&repost_raw).unwrap();
        partial.files.truncate(1);
        partial.info_size = 0;
        store
            .insert(&[NewTorrent {
                info: &partial,
                raw_info: None,
                discovered_at: NOW - 100,
                metadata_at: NOW - 100,
                extra_flags: lodestar_store::flags::IMPORTED | lodestar_store::flags::FILES_PARTIAL,
                source: SourceId::new(0).unwrap(),
            }])
            .unwrap()[0]
            .id()
    };
    // Indexed while its list is partial.
    let api = with_index(api);
    // Its whole list arrives: the row changes, its re-index waits.
    {
        let mut store = api.store.lock().unwrap();
        let info = Info::parse(&repost_raw).unwrap();
        let p = store.preparer().prepare(&info, Some(&repost_raw)).unwrap();
        store
            .write(&WriteBatch {
                prepared: &[lodestar_store::PreparedTorrent {
                    torrent: &p,
                    discovered_at: NOW - 50,
                    metadata_at: NOW - 50,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                    verified: true,
                }],
                ..WriteBatch::default()
            })
            .unwrap();
        let tree = store.files(repost).unwrap().unwrap();
        assert_eq!(tree.files.len(), SPECIFIC.len(), "upgraded");
    }
    report(&api, ids[0]);
    assert!(!gated(&api));
    assert!(!served(&api, repost), "its re-index pending: put aside");
    assert!(served(&api, ids[1]));
}

/// `api` with an index of what it stores.
fn with_index(api: FiltersApi) -> FiltersApi {
    let index = SearchIndex::in_memory().unwrap();
    {
        let mut store = api.store.lock().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 10_000).unwrap();
        w.commit().unwrap();
    }
    FiltersApi {
        index: Some(index.into()),
        ..api
    }
}

/// An index whose documents don't all carry their payload signature yet
/// (a backfill under way, or an index from before the field) can't say
/// which torrents have one: the change gates the core.
#[test]
fn an_index_filling_its_signatures_gates_the_core() {
    let (api, ids, _dir) = setup(
        &[
            ("Original Upload", &SPECIFIC),
            ("Renamed Repost", &SPECIFIC),
        ],
        false,
    );
    let index = SearchIndex::in_memory()
        .unwrap()
        .with_generations(lodestar_search::Generations::current().with("payload_sig", 0))
        .unwrap();
    {
        let mut store = api.store.lock().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 10_000).unwrap();
        w.commit().unwrap();
    }
    assert_ne!(
        index.availability("payload_sig"),
        lodestar_search::Availability::Ready
    );
    let api = FiltersApi {
        index: Some(index.into()),
        ..api
    };
    report(&api, ids[0]);
    assert!(gated(&api));
    assert!(!served(&api, ids[1]));
}

/// An index catching up with the store (a walk that reads every stored
/// torrent again, in the torrent index or the file index) may not match a
/// row yet: the change gates the core.
#[test]
fn an_index_catching_up_with_the_store_gates_the_core() {
    for files in [false, true] {
        let (api, ids, _dir) = setup(
            &[
                ("Original Upload", &SPECIFIC),
                ("Renamed Repost", &SPECIFIC),
            ],
            true,
        );
        let index = api.index.as_ref().unwrap().index();
        index.start_resync_for_test(files, ids[1]);
        assert!(index.resyncing());
        report(&api, ids[0]);
        assert!(gated(&api), "files: {files}");
        assert!(!served(&api, ids[1]));
    }
}

/// The pin that holds the log for the change goes with it.
#[test]
fn the_change_lets_the_log_go() {
    let (api, ids, _dir) = setup(
        &[
            ("Original Upload", &SPECIFIC),
            ("Renamed Repost", &SPECIFIC),
        ],
        true,
    );
    report(&api, ids[0]);
    assert!(!gated(&api));
    assert_eq!(pins(&api), 0);
}

/// The change's records that hold the log.
fn pins(api: &FiltersApi) -> i64 {
    api.store
        .lock()
        .unwrap()
        .connection()
        .query_row(
            "SELECT count(*) FROM settings WHERE substr(key, 1, ?1) = ?2",
            lodestar_store::rusqlite::params![
                lodestar_store::ASIDE_PIN_PREFIX.len() as i64,
                lodestar_store::ASIDE_PIN_PREFIX
            ],
            |r| r.get(0),
        )
        .unwrap()
}

/// A change to your rules searches the same index: while it catches up
/// with the store, the rule's torrents are left to the core re-judge,
/// which reads each from the store.
#[test]
fn a_rule_change_reads_no_index_catching_up_with_the_store() {
    let rule = |api: &FiltersApi| {
        apply(
            api,
            Change::AddRule {
                query: "renamed".into(),
                action: "hide".into(),
                unless: None,
                shadow_days: None,
            },
        );
    };
    let (api, ids, _dir) = setup(&[("Renamed Repost", &OTHER)], true);
    rule(&api);
    assert!(!served(&api, ids[0]), "put aside from the index");
    let (api, ids, _dir) = setup(&[("Renamed Repost", &OTHER)], true);
    api.index
        .as_ref()
        .unwrap()
        .index()
        .start_resync_for_test(false, ids[0]);
    rule(&api);
    assert!(served(&api, ids[0]), "left to the re-judge");
    assert!(!gated(&api));
}

/// A change to your rules reads the `reindex_log` past its index: an
/// entry the prune took before that read is a torrent changed since the
/// index that it can't read, so the rule's torrents are left to the core
/// re-judge, with no gate.
#[test]
fn a_rule_change_whose_log_is_pruned_before_its_read_leaves_its_torrents_to_the_re_judge() {
    let (api, ids, _dir) = setup(&[("Renamed Repost", &OTHER)], true);
    {
        let store = api.store.lock().unwrap();
        let c = store.connection();
        c.execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [ids[0]])
            .unwrap();
        c.execute("DELETE FROM reindex_log", []).unwrap();
    }
    apply(
        &api,
        Change::AddRule {
            query: "renamed".into(),
            action: "hide".into(),
            unless: None,
            shadow_days: None,
        },
    );
    assert!(served(&api, ids[0]), "left to the re-judge");
    assert!(!gated(&api));
}
