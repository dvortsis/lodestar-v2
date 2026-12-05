//! STORE-03: a store that fell behind its search index, repaired at start.
//! Its own test binary: it counts a process-wide log event.

use std::path::Path;
use std::time::{Duration, Instant};

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_search::{FreeSpace, IndexVersion, LiveConfig, SearchIndex, Serving, ServingConfig};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig};

const NEW: IndexVersion = IndexVersion::CURRENT;
const NOW: i64 = 1_700_000_100;
const HEAP: usize = 15 << 20;

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn b(s: &str) -> OwnedValue {
    OwnedValue::Bytes(s.as_bytes().to_vec())
}

fn torrent(name: &str) -> Vec<u8> {
    let file = d(vec![
        ("length", OwnedValue::Int(2_000_000_000)),
        ("path", OwnedValue::List(vec![b(&format!("{name}.mkv"))])),
    ]);
    to_vec(&d(vec![
        ("files", OwnedValue::List(vec![file])),
        ("name", b(name)),
        ("piece length", OwnedValue::Int(1 << 16)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]))
}

fn add(store: &mut Store, names: impl IntoIterator<Item = String>) {
    let raws: Vec<Vec<u8>> = names.into_iter().map(|n| torrent(&n)).collect();
    let infos: Vec<Info> = raws.iter().map(|t| Info::parse(t).unwrap()).collect();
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
    store.insert(&batch).unwrap();
}

fn movies(range: std::ops::Range<usize>) -> impl Iterator<Item = String> {
    range.map(|i| format!("Common.Movie.{i}.2010.1080p.BluRay.x264-GRP"))
}

fn store(dir: &Path, n: usize) -> Store {
    let mut store = Store::open(dir.join("s.db"), StoreConfig::default()).unwrap();
    add(&mut store, movies(0..n));
    store
}

fn build_complete(root: &Path, version: IndexVersion, store: &mut Store) {
    let index = SearchIndex::open(&root.join(version.dir_name())).unwrap();
    let mut w = index.writer(HEAP).unwrap();
    while w.catch_up(store, 1000).unwrap() > 0 {}
    w.commit().unwrap();
    w.finish().unwrap();
}

fn config(version: IndexVersion) -> ServingConfig {
    ServingConfig {
        live: LiveConfig {
            heap_bytes: HEAP,
            poll: Duration::from_millis(20),
            commit_every: Duration::from_millis(100),
            batch: 50,
            ..LiveConfig::default()
        },
        rebuild_commit_docs: 200,
        version,
        // The test volume's own free space never decides a test.
        free_space: FreeSpace::new(|_| None),
        ..ServingConfig::default()
    }
}

fn total(index: &SearchIndex, q: &str) -> usize {
    let node = lodestar_search::parse(q).unwrap();
    index.search(&index.query(&node, NOW), 10).unwrap().total
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// STORE-03: a power loss rolled back the store's newest commits (its
/// last torrents, `reindex_log` entries and both sequences) after the
/// index took them. The server's start repairs before its own writes:
/// it raises the store's sequences past the index and deletes the lost
/// torrents' documents, so no id is issued twice, and a deletion start-up
/// logs (a blocklist's) is applied. A second start finds nothing to
/// repair and logs nothing.
#[test]
fn a_store_that_fell_behind_its_index_is_repaired_at_start() {
    // The only test in this binary, so the process-wide count is its own.
    let logged = || lodestar_search::log_events::STORE_BEHIND_INDEX::EVENT.count();
    assert_eq!(logged(), 0);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let mut writer = store(dir.path(), 20);
    writer
        .connection()
        .execute(
            "INSERT INTO reindex_log (torrent_id) VALUES (1), (2), (3)",
            [],
        )
        .unwrap();
    build_complete(&root, NEW, &mut writer);
    // The commits after id 15 are lost, sequences and log with them.
    writer
        .connection()
        .execute_batch(
            "DELETE FROM torrents WHERE id > 15;
             DELETE FROM reindex_log;
             UPDATE id_seq SET next = 16;
             UPDATE sqlite_sequence SET seq = 15 WHERE name = 'torrents';
             DELETE FROM sqlite_sequence WHERE name = 'reindex_log';",
        )
        .unwrap();
    assert_eq!(writer.issued().unwrap().id, 15);
    let db = dir.path().join("s.db");

    // The server's start repairs before anything else writes.
    lodestar_search::repair_store_behind_index(&root, &db, &config(NEW)).unwrap();
    assert_eq!(logged(), 1, "logged once");
    let issued = writer.issued().unwrap();
    assert_eq!((issued.id, issued.reindex_seq), (20, 3));
    // Then start-up's own writes: a blocklist deletes torrent 5 and logs
    // it. Its entry's seq is past the index's, so the index applies it.
    writer
        .connection()
        .execute_batch(
            "DELETE FROM torrents WHERE id = 5;
             INSERT INTO reindex_log (torrent_id) VALUES (5);",
        )
        .unwrap();
    assert_eq!(writer.reindex_head().unwrap(), 4);
    let serving = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    assert_eq!(logged(), 1, "the open finds nothing more to repair");
    // The lost torrents' documents are gone, and the deleted one's goes.
    wait("the deletion is applied", || {
        total(&serving.index(), "common movie") == 14
    });
    // A new torrent takes an id past the index, and is followed.
    add(&mut writer, ["Fresh.Torrent.2024.1080p".to_string()]);
    assert_eq!(writer.issued().unwrap().stored, 21);
    wait("the new torrent is searchable", || {
        total(&serving.index(), "fresh torrent") == 1
    });
    serving.shutdown().unwrap();

    // Repaired: the next start changes nothing and logs nothing.
    let before = writer.issued().unwrap();
    let serving = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    assert_eq!(writer.issued().unwrap(), before);
    assert_eq!(logged(), 1);
    assert_eq!(total(&serving.index(), "common movie"), 14);
    serving.shutdown().unwrap();
}
