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
    // X-index-watermark-guard's gauges: published after the prune.
    let stats = live.stats();
    until("the published status", || {
        stats
            .reindex_log
            .lock()
            .unwrap()
            .is_some_and(|s| s.pruned_through == head && s.floor == Some(head))
    });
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
    // The build waits before its first step, so it can't follow the
    // touches below: only its record keeps what it still has to replay.
    let hold = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let config = |hold: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>| ServingConfig {
        live: live_config(),
        rebuild_commit_docs: 5,
        version: new,
        hold_before_start: hold,
        ..ServingConfig::default()
    };
    let serving = Serving::open_or_rebuild(&root, &db, config(Some(hold.clone()))).unwrap();
    assert!(serving.rebuilding());
    // Written before the start returns: a new build's, at zero.
    assert_eq!(readers.get(REBUILD).unwrap(), Some(0));
    // Logged during the build: the old live index applies them and
    // records its watermark, but none goes while the build holds the floor.
    touch(&mut writer, "nyaa", 0..N);
    let head = writer.reindex_head().unwrap();
    until("the old index's replay", || {
        count(&serving.index(), "source:nyaa") == N
    });
    until("the old index's record", || {
        readers.get(LIVE).unwrap() == Some(head)
    });
    assert_eq!(readers.floor().unwrap(), Some(0));
    assert_eq!(readers.prune(1000).unwrap(), 0, "held by the build");
    assert_eq!(readers.entries().unwrap(), N as i64);
    // X-index-watermark-guard's gauges: a prune that deletes nothing still
    // refreshes them, so the stuck floor shows with its holder.
    let stats = serving.stats();
    let status = || *stats.reindex_log.lock().unwrap();
    until("the gauges at the stuck floor", || {
        status().is_some_and(|s| s.live == Some(head))
    });
    let first = status().unwrap();
    assert_eq!(first.head - first.pruned_through, N as i64, "entries");
    assert_eq!(first.floor, Some(0), "flat at the build's");
    assert_eq!(first.rebuild, Some(0), "the build's pin shows");
    touch(&mut writer, "anime", 0..N);
    let head2 = writer.reindex_head().unwrap();
    until("the gauges after more changes", || {
        status().is_some_and(|s| s.live == Some(head2))
    });
    let second = status().unwrap();
    assert_eq!(
        second.head - second.pruned_through,
        2 * N as i64,
        "entries grow"
    );
    assert_eq!(second.floor, Some(0), "the floor stays");
    assert_eq!(second.rebuild, Some(0));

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
    remove_index_folder(&root);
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

/// A resumed build refused at its first record (the store's writer held
/// past the wait) is discarded with it: kept with no record, the live
/// index would prune what it still has to replay, and a later start would
/// resume from it and lose those changes.
#[test]
fn a_build_refused_at_start_is_discarded_and_a_later_build_loses_nothing() {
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
    {
        let index = SearchIndex::open(&root.join(old.dir_name())).unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        while w.catch_up(&mut writer, 1000).unwrap() > 0 {}
        w.commit().unwrap();
        w.finish().unwrap();
    }
    let building = root.join(format!("{}.building", new.dir_name()));
    let hold = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let config = |hold: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>| ServingConfig {
        live: live_config(),
        rebuild_commit_docs: 5,
        version: new,
        hold_before_finish: hold,
        ..ServingConfig::default()
    };
    // Start 1: the build indexes everything, then stops at its hold; what
    // it did is committed and its folder kept.
    let serving = Serving::open_or_rebuild(&root, &db, config(Some(hold.clone()))).unwrap();
    until("the build", || {
        serving.progress().is_some_and(|p| p.done == N as u64)
    });
    serving.shutdown().unwrap();
    assert!(building.is_dir(), "the build's folder kept");
    // As an older release would have left it: no record.
    readers.clear(REBUILD).unwrap();

    // Start 2: the resumed build can't write its first record; refused.
    writer
        .connection()
        .execute_batch("BEGIN IMMEDIATE")
        .unwrap();
    let serving = Serving::open_or_rebuild(&root, &db, config(None)).unwrap();
    until("the failed start", || {
        serving
            .progress()
            .is_some_and(|p| p.phase == lodestar_search::RebuildPhase::Failed)
    });
    writer.connection().execute_batch("COMMIT").unwrap();
    assert!(!building.exists(), "the refused build's folder goes");
    assert_eq!(readers.get(REBUILD).unwrap(), None);
    touch(&mut writer, "nyaa", 0..N);
    until("the old index's replay", || {
        count(&serving.index(), "source:nyaa") == N
    });
    until("the prune", || readers.entries().unwrap() == 0);
    serving.shutdown().unwrap();

    // Start 3: a build from the rows, which carry every change.
    let serving = Serving::open_or_rebuild(&root, &db, config(None)).unwrap();
    until("the swap", || !serving.rebuilding());
    let got = count(&serving.index(), "source:nyaa");
    serving.shutdown().unwrap();
    assert_eq!(got, N);
}

/// Removes an index folder a `Serving` just shut down. `shutdown` stops
/// the live indexer with `LiveIndexer::stop`, which doesn't wait for a
/// merge under way (X-bench-scratch-race): the merge can still be writing
/// in the folder, and on Windows the removal then fails (directory not
/// empty) until it ends. So it's retried until it succeeds, for up to
/// 30 s.
fn remove_index_folder(root: &Path) {
    let start = Instant::now();
    loop {
        match std::fs::remove_dir_all(root) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => assert!(
                start.elapsed() < Duration::from_secs(30),
                "removing {}: {e}",
                root.display()
            ),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).unwrap();
        }
    }
}

/// X-index-watermark-guard: an index folder restored from before the
/// log was pruned past it is resynced at start, so every change it
/// missed is searchable, and a restart doesn't find it behind again.
#[test]
fn an_index_restored_from_before_the_prune_catches_up() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("s.db");
    let root = tmp.path().join("index");
    let backup = tmp.path().join("backup");
    let mut writer = store(&db);
    let readers = ReindexReaders::open(&db).unwrap();
    let config = || ServingConfig {
        live: live_config(),
        ..ServingConfig::default()
    };
    let serving = Serving::open_or_rebuild(&root, &db, config()).unwrap();
    until("the index", || serving.index().num_docs() == N as u64);
    serving.shutdown().unwrap();
    copy_dir(&root, &backup);

    // Changes applied and pruned after the copy: new sources on every
    // torrent, and one torrent deleted (as a blocklist or the floor does).
    let serving = Serving::open_or_rebuild(&root, &db, config()).unwrap();
    touch(&mut writer, "nyaa", 0..N);
    until("the replay", || count(&serving.index(), "source:nyaa") == N);
    let gone = Info::parse(&raw(0)).unwrap().v1.unwrap();
    writer.delete_torrents(&[gone.0]).unwrap();
    until("the deletion", || {
        serving.index().num_docs() == N as u64 - 1
    });
    until("the prune", || readers.entries().unwrap() == 0);
    serving.shutdown().unwrap();

    // The copy restored without the store.
    remove_index_folder(&root);
    copy_dir(&backup, &root);
    let through = writer.reindex_pruned_through().unwrap();
    assert!(through > 0);
    let serving = Serving::open_or_rebuild(&root, &db, config()).unwrap();
    assert!(
        serving.index().reindex_watermark().unwrap() >= through,
        "resynced before it serves"
    );
    until("the missed changes", || {
        count(&serving.index(), "source:nyaa") == N - 1
            && serving.index().num_docs() == N as u64 - 1
    });
    assert_eq!(
        count(&serving.index(), "item 0"),
        0,
        "the deleted torrent went"
    );
    assert_eq!(count(&serving.index(), "item 1"), 1);
    serving.shutdown().unwrap();
}

/// X-index-watermark-guard: a build folder with no record (an older
/// release's, or one whose discard failed) that the prune passed is
/// discarded at start, and the build from the rows loses nothing.
#[test]
fn a_build_folder_the_prune_passed_is_discarded_and_built_again() {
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
    {
        let index = SearchIndex::open(&root.join(old.dir_name())).unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        while w.catch_up(&mut writer, 1000).unwrap() > 0 {}
        w.commit().unwrap();
        w.finish().unwrap();
    }
    let building = root.join(format!("{}.building", new.dir_name()));
    let hold = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let config = |hold: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>| ServingConfig {
        live: live_config(),
        rebuild_commit_docs: 5,
        version: new,
        hold_before_finish: hold,
        ..ServingConfig::default()
    };
    // A build that indexed everything and stopped: its folder is kept.
    let serving = Serving::open_or_rebuild(&root, &db, config(Some(hold.clone()))).unwrap();
    until("the build", || {
        serving.progress().is_some_and(|p| p.done == N as u64)
    });
    serving.shutdown().unwrap();
    assert!(building.is_dir());
    // Its record lost, then changes logged and pruned past it.
    readers.clear(REBUILD).unwrap();
    touch(&mut writer, "nyaa", 0..N);
    readers.set(LIVE, writer.reindex_head().unwrap()).unwrap();
    while readers.prune(1000).unwrap() > 0 {}

    let serving = Serving::open_or_rebuild(&root, &db, config(None)).unwrap();
    until("the swap", || !serving.rebuilding());
    let got = count(&serving.index(), "source:nyaa");
    serving.shutdown().unwrap();
    assert_eq!(got, N, "built afresh from the rows");
}
