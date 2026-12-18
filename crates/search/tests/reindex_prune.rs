//! X-reindex-log-prune against a real store, live indexer and blue/green
//! build: `reindex_log` is pruned at or below every reader's committed
//! watermark, and nothing an index still has to apply goes, across a
//! restart, a swap, and an index folder wiped and built again.

use std::path::Path;
use std::time::{Duration, Instant};

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_search::{
    IndexVersion, LiveConfig, LiveIndexer, SearchIndex, Serving, ServingConfig, index_dir, parse,
};
use lodestar_store::reindex_prune::{LIVE, REBUILD, ReindexReaders};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig, Touch, WriteBatch};

const N: usize = 20;
const NOW: i64 = 1_700_000_100;
const T: i64 = 1_700_000_000;

fn raw(i: usize) -> Vec<u8> {
    let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    to_vec(&OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(1000)),
            (b"name".to_vec(), b(&format!("Prune.Item.{i}.mkv"))),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 16)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .collect(),
    ))
}

/// A store of `N` torrents found by `dht`.
fn store(db: &Path) -> Store {
    let mut store = Store::open(db, StoreConfig::default()).unwrap();
    let dht = store.register_source("dht", "1", T).unwrap();
    assert_eq!(dht, SourceId::new(0).unwrap());
    let raws: Vec<Vec<u8>> = (0..N).map(raw).collect();
    let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(&raws)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: T,
            metadata_at: T + 1,
            extra_flags: 0,
            source: dht,
        })
        .collect();
    store.insert(&batch).unwrap();
    store
}

/// `source` sees torrents `ids` again: one `reindex_log` entry each.
fn touch(store: &mut Store, source: &str, ids: std::ops::Range<usize>) {
    let src = store.register_source(source, "1", T).unwrap();
    let touches: Vec<Touch> = ids
        .map(|i| Touch {
            hash: Info::parse(&raw(i)).unwrap().v1.unwrap(),
            sources: 1u64 << src.get(),
            at: T + 30,
            public: false,
        })
        .collect();
    store
        .write(&WriteBatch {
            touches: &touches,
            ..WriteBatch::default()
        })
        .unwrap();
}

fn count(index: &SearchIndex, q: &str) -> usize {
    index
        .search(&index.query(&parse(q).unwrap(), NOW), 1000)
        .unwrap()
        .hits
        .len()
}

fn live_config() -> LiveConfig {
    LiveConfig {
        heap_bytes: 15 << 20,
        poll: Duration::from_millis(20),
        commit_every: Duration::from_millis(50),
        batch: 10,
        ..LiveConfig::default()
    }
}

/// Waits for `done` with a deadline that only stops a hang.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "waited for {what}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_live_index_prunes_what_it_applied_and_a_restart_loses_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("s.db");
    let mut writer = store(&db);
    let readers = ReindexReaders::open(&db).unwrap();
    let index = SearchIndex::open(&index_dir(tmp.path())).unwrap();
    let live = LiveIndexer::spawn(
        index.clone(),
        Store::open_reader(&db, StoreConfig::default()).unwrap(),
        live_config(),
    )
    .unwrap();
    until("the first commit", || index.num_docs() == N as u64);
    touch(&mut writer, "nyaa", 0..N);
    assert_eq!(readers.entries().unwrap(), N as i64);
    until("the replay", || count(&index, "source:nyaa") == N);
    until("the prune", || readers.entries().unwrap() == 0);
    let head = writer.reindex_head().unwrap();
    assert_eq!(readers.get(LIVE).unwrap(), Some(head));
    live.stop().unwrap();

    // Logged while no indexer runs: kept, then applied after a restart.
    touch(&mut writer, "feed", 0..5);
    assert_eq!(
        readers.prune(1000).unwrap(),
        0,
        "above the live index's watermark"
    );
    assert_eq!(readers.entries().unwrap(), 5);
    assert_eq!(
        writer.reindex_head().unwrap(),
        head + 5,
        "the head never went back"
    );
    let live = LiveIndexer::spawn(
        index.clone(),
        Store::open_reader(&db, StoreConfig::default()).unwrap(),
        live_config(),
    )
    .unwrap();
    until("the replay after the restart", || {
        count(&index, "source:feed") == 5
    });
    until("the second prune", || readers.entries().unwrap() == 0);
    live.stop().unwrap();
    assert_eq!(count(&index, "source:nyaa"), N);
    assert_eq!(index.num_docs(), N as u64, "replaced, not duplicated");
}

#[test]
fn a_build_holds_the_floor_and_the_swap_hands_it_to_the_new_index() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("s.db");
    let root = tmp.path().join("index");
    let mut writer = store(&db);
    let readers = ReindexReaders::open(&db).unwrap();
    let old = IndexVersion {
        schema: 1,
        tokenizer: 1,
    };
    let new = IndexVersion {
        schema: 2,
        tokenizer: 1,
    };
    // An index of this build's schema under the old version's name: served,
    // writable, while the new version builds beside it.
    {
        let index = SearchIndex::open(&root.join(old.dir_name())).unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        while w.catch_up(&mut writer, 1000).unwrap() > 0 {}
        w.commit().unwrap();
        w.finish().unwrap();
    }
    let hold = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let config = |hold: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>| ServingConfig {
        live: live_config(),
        rebuild_commit_docs: 5,
        version: new,
        hold_before_finish: hold,
        ..ServingConfig::default()
    };
    let serving = Serving::open_or_rebuild(&root, &db, config(Some(hold.clone()))).unwrap();
    assert!(serving.rebuilding());
    // Logged during the build: the old live index applies them and
    // records its watermark, but nothing above the build's goes. (Whether
    // the build has applied them by its hold depends on timing; the
    // invariant holds either way. Entries are read before the build's
    // record, which only rises.)
    until("the build's record", || {
        readers.get(REBUILD).unwrap().is_some()
    });
    touch(&mut writer, "nyaa", 0..N);
    let head = writer.reindex_head().unwrap();
    until("the old index's replay", || {
        count(&serving.index(), "source:nyaa") == N
    });
    until("the old index's record", || {
        readers.get(LIVE).unwrap() == Some(head)
    });
    for _ in 0..20 {
        let left = readers.entries().unwrap();
        let build = readers.get(REBUILD).unwrap().unwrap();
        assert!(
            left >= head - build,
            "{left} left, the build at {build} of {head}"
        );
        assert!(readers.floor().unwrap().unwrap() <= build);
        std::thread::sleep(Duration::from_millis(10)); // the indexer's idle polls run meanwhile
    }

    hold.store(false, std::sync::atomic::Ordering::Relaxed);
    until("the swap", || !serving.rebuilding());
    assert_eq!(
        readers.get(REBUILD).unwrap(),
        None,
        "the build's record goes"
    );
    let index = serving.index();
    assert!(
        readers.get(LIVE).unwrap().unwrap() <= index.reindex_watermark().unwrap(),
        "never above what the new index committed"
    );
    assert_eq!(count(&index, "source:nyaa"), N, "the swap applied them");
    until("the prune after the swap", || {
        readers.entries().unwrap() == 0
    });
    drop(index);
    serving.shutdown().unwrap();

    // A restart on the swapped index: nothing lost, and it follows on.
    let serving = Serving::open_or_rebuild(&root, &db, config(None)).unwrap();
    assert!(!serving.rebuilding());
    assert_eq!(count(&serving.index(), "source:nyaa"), N);
    touch(&mut writer, "feed", 0..3);
    until("a change after the restart", || {
        count(&serving.index(), "source:feed") == 3
    });
    serving.shutdown().unwrap();

    // The folder wiped: the new index is built from the rows, not the
    // log, so the pruned entries were never needed.
    std::fs::remove_dir_all(&root).unwrap();
    let serving = Serving::open_or_rebuild(&root, &db, config(None)).unwrap();
    until("the index built again", || {
        serving.index().num_docs() == N as u64
    });
    assert_eq!(count(&serving.index(), "source:nyaa"), N);
    assert_eq!(count(&serving.index(), "source:feed"), 3);
    serving.shutdown().unwrap();
}

#[test]
fn a_build_that_cant_record_its_watermark_doesnt_start() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("s.db");
    let root = tmp.path().join("index");
    let mut writer = store(&db);
    let readers = ReindexReaders::open(&db).unwrap();
    let old = IndexVersion {
        schema: 1,
        tokenizer: 1,
    };
    {
        let index = SearchIndex::open(&root.join(old.dir_name())).unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        while w.catch_up(&mut writer, 1000).unwrap() > 0 {}
        w.commit().unwrap();
        w.finish().unwrap();
    }
    // The build's record can't be written: another connection holds the
    // store's write lock past the busy timeout, as a stuck writer would.
    writer
        .connection()
        .execute_batch("BEGIN IMMEDIATE")
        .unwrap();
    let serving = Serving::open_or_rebuild(
        &root,
        &db,
        ServingConfig {
            live: live_config(),
            rebuild_commit_docs: 5,
            version: IndexVersion {
                schema: 2,
                tokenizer: 1,
            },
            ..ServingConfig::default()
        },
    )
    .unwrap();
    until("the failed start", || {
        serving
            .progress()
            .is_some_and(|p| p.phase == lodestar_search::RebuildPhase::Failed)
    });
    writer.connection().execute_batch("COMMIT").unwrap();
    assert!(
        !root.join("v2-t1").join("complete").exists(),
        "nothing built or swapped"
    );
    assert_eq!(
        readers.get(REBUILD).unwrap(),
        None,
        "no build without its record"
    );
    // The old index serves and follows the store as before.
    touch(&mut writer, "nyaa", 0..3);
    until("the old index's replay", || {
        count(&serving.index(), "source:nyaa") == 3
    });
    serving.shutdown().unwrap();
}

#[test]
fn a_start_with_no_build_clears_a_record_a_build_left() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("s.db");
    let root = tmp.path().join("index");
    let mut writer = store(&db);
    let readers = ReindexReaders::open(&db).unwrap();
    // A build that stopped and was given up left its record at 0, which
    // holds the floor there.
    readers.set(REBUILD, 0).unwrap();
    touch(&mut writer, "nyaa", 0..N);
    let serving = Serving::open_or_rebuild(
        &root,
        &db,
        ServingConfig {
            live: live_config(),
            ..ServingConfig::default()
        },
    )
    .unwrap();
    until("the record cleared", || {
        readers.get(REBUILD).unwrap().is_none()
    });
    until("the index", || count(&serving.index(), "source:nyaa") == N);
    until("the prune", || readers.entries().unwrap() == 0);
    serving.shutdown().unwrap();
}
