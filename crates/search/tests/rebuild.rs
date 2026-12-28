//! Rebuilding the index for a new version while the old one serves, the
//! swap, resuming an interrupted build, and the root's lock.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{FileAttrs, Info};
use lodestar_search::{
    Error, FreeSpace, IndexVersion, LiveConfig, Rebuild, RebuildPhase, SearchIndex, Serving,
    ServingConfig,
};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig};

const OLD: IndexVersion = IndexVersion {
    schema: 1,
    tokenizer: 1,
};
const NEW: IndexVersion = IndexVersion {
    schema: 2,
    tokenizer: 1,
};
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
    torrent_of(name, &[2_000_000_000])
}

/// A torrent with a file of each of `lengths` bytes.
fn torrent_of(name: &str, lengths: &[i64]) -> Vec<u8> {
    let files = lengths
        .iter()
        .enumerate()
        .map(|(i, &length)| {
            d(vec![
                ("length", OwnedValue::Int(length)),
                (
                    "path",
                    OwnedValue::List(vec![b(&if lengths.len() == 1 {
                        format!("{name}.mkv")
                    } else {
                        format!("{name}.{i}.mkv")
                    })]),
                ),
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

fn add(store: &mut Store, names: impl IntoIterator<Item = String>) {
    add_raw(store, names.into_iter().map(|n| torrent(&n)).collect());
}

fn add_raw(store: &mut Store, raws: Vec<Vec<u8>>) {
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

/// A store of `n` torrents, and its writer connection.
fn store(dir: &Path, n: usize) -> Store {
    let mut store = Store::open(dir.join("s.db"), StoreConfig::default()).unwrap();
    add(&mut store, movies(0..n));
    store
}

/// A complete index of the store under `root`, at `version`.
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

/// A config whose rebuild waits, once caught up, until the flag clears.
fn held(version: IndexVersion) -> (ServingConfig, Arc<AtomicBool>) {
    let hold = Arc::new(AtomicBool::new(true));
    let config = ServingConfig {
        hold_before_finish: Some(hold.clone()),
        ..config(version)
    };
    (config, hold)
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

/// A rebuild whose progress doesn't change this long is hung.
const STALL: Duration = Duration::from_secs(60);
/// One that keeps moving without finishing (retrying an error forever)
/// fails here rather than hanging the run.
const NEVER: Duration = Duration::from_secs(600);

/// Waits for the rebuild to swap in. It fails at once, saying why, if the
/// rebuild stopped on an error, and when its progress stops changing for
/// [`STALL`]. A deadline on the whole wait is a time budget: Windows CI
/// runs this suite in 40-70 s (Linux in about 11), and its 30 s deadline
/// failed three different tests there.
fn finished(serving: &Serving) {
    let (mut last, start) = (serving.progress(), Instant::now());
    let mut moved = start;
    while let Some(p) = serving.progress() {
        assert!(start.elapsed() < NEVER, "the rebuild never finished: {p:?}");
        assert_ne!(p.phase, RebuildPhase::Failed, "the rebuild failed: {p:?}");
        if last.as_ref() != Some(&p) {
            last = Some(p);
            moved = Instant::now();
        }
        assert!(moved.elapsed() < STALL, "the rebuild stalled: {last:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn names_in(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".lock")
        .collect();
    v.sort();
    v
}

#[test]
fn searches_keep_working_through_a_rebuild_and_the_swap() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let n = 3000;
    let mut writer = store(dir.path(), n);
    build_complete(&root, OLD, &mut writer);

    let (config, hold) = held(NEW);
    let serving =
        Arc::new(Serving::open_or_rebuild(&root, &dir.path().join("s.db"), config).unwrap());
    let p = serving.progress().expect("rebuilding");
    assert_eq!((p.from, p.to, p.total), (OLD, NEW, n as u64));
    assert!(p.unavailable.is_empty(), "same schema");

    let stop = Arc::new(AtomicBool::new(false));
    // Searches each thread ran on the old index and on the new one.
    let counts: Arc<[(AtomicUsize, AtomicUsize); 3]> = Arc::new(Default::default());
    let searchers: Vec<_> = (0..3)
        .map(|i| {
            let (serving, stop, counts) = (serving.clone(), stop.clone(), counts.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let rebuilding = serving.rebuilding();
                    // Every answer, from either index, has every torrent.
                    assert_eq!(total(&serving.index(), "common movie"), n);
                    let c = if rebuilding {
                        &counts[i].0
                    } else {
                        &counts[i].1
                    };
                    c.fetch_add(1, Ordering::Relaxed);
                }
            })
        })
        .collect();
    let all = |pick: fn(&(AtomicUsize, AtomicUsize)) -> &AtomicUsize| {
        counts.iter().all(|c| pick(c).load(Ordering::Relaxed) > 0)
    };
    wait("searches run during the rebuild", || all(|c| &c.0));
    assert!(serving.rebuilding());
    hold.store(false, Ordering::Relaxed);
    finished(&serving);
    wait("searches run after the swap", || all(|c| &c.1));
    stop.store(true, Ordering::Relaxed);
    for s in searchers {
        s.join().unwrap();
    }
    let index = serving.index();
    assert_eq!(index.num_docs(), n as u64);
    assert_eq!(index.watermark().unwrap(), n as i64);
    assert_eq!(index.files_watermark().unwrap(), n as i64);
    wait("the old index is deleted", || {
        names_in(&root) == vec![NEW.dir_name()]
    });
}

#[test]
fn no_torrent_visible_before_the_swap_is_missing_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let n = 1000;
    let mut writer = store(dir.path(), n);
    build_complete(&root, OLD, &mut writer);
    let (config, hold) = held(NEW);
    let serving =
        Arc::new(Serving::open_or_rebuild(&root, &dir.path().join("s.db"), config).unwrap());

    // Torrents keep arriving through the swap; each search must see at
    // least what the one before it saw.
    let stop = Arc::new(AtomicBool::new(false));
    let adder = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut i = n;
            while !stop.load(Ordering::Relaxed) {
                add(&mut writer, movies(i..i + 5));
                i += 5;
                std::thread::sleep(Duration::from_millis(2));
            }
            i
        })
    };
    let searcher = {
        let (serving, stop) = (serving.clone(), stop.clone());
        std::thread::spawn(move || {
            let (mut seen, mut searches) = (0, 0);
            while !stop.load(Ordering::Relaxed) {
                let now = total(&serving.index(), "common movie");
                assert!(now >= seen, "{now} visible after {seen}");
                seen = now;
                searches += 1;
            }
            searches
        })
    };
    // The old index takes new torrents while it serves.
    wait("the old index follows the store", || {
        total(&serving.index(), "common movie") > n
    });
    hold.store(false, Ordering::Relaxed);
    finished(&serving);
    let at_swap = total(&serving.index(), "common movie");
    wait("the new index follows the store", || {
        total(&serving.index(), "common movie") > at_swap
    });
    stop.store(true, Ordering::Relaxed);
    let added = adder.join().unwrap();
    assert!(searcher.join().unwrap() > 0);
    wait("everything is indexed", || {
        total(&serving.index(), "common movie") == added
    });
}

#[test]
fn an_interrupted_rebuild_resumes_from_its_watermarks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let n = 2000;
    let mut writer = store(dir.path(), n);
    build_complete(&root, OLD, &mut writer);

    let mut reader = Store::open_reader(dir.path().join("s.db"), StoreConfig::default()).unwrap();
    let mut b = Rebuild::open(&root, NEW, HEAP).unwrap();
    for _ in 0..10 {
        assert_eq!(b.step(&mut reader, 100).unwrap().added, 100);
    }
    b.commit().unwrap();
    // Uncommitted work is lost in the crash.
    b.step(&mut reader, 100).unwrap();
    drop(b);
    let building = root.join(format!("{}.building", NEW.dir_name()));
    assert!(building.exists());

    // Held before its first step: read unheld, the progress could
    // already count a step (1050).
    let start = Arc::new(AtomicBool::new(true));
    let config = ServingConfig {
        hold_before_start: Some(start.clone()),
        ..config(NEW)
    };
    let serving = Serving::open_or_rebuild(&root, &dir.path().join("s.db"), config).unwrap();
    let p = serving.progress().unwrap();
    assert_eq!(p.done, 1000, "resumed, not started over");
    start.store(false, Ordering::Relaxed);
    finished(&serving);
    let index = serving.index();
    assert_eq!(index.num_docs(), reader.count().unwrap());
    assert_eq!(total(&index, "common movie"), n);
    assert!(!building.exists());
    assert!(root.join(NEW.dir_name()).exists());
}

#[test]
fn a_stopped_rebuild_resumes_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let n = 800;
    let mut writer = store(dir.path(), n);
    build_complete(&root, OLD, &mut writer);
    let db = dir.path().join("s.db");

    let (config, _hold) = held(NEW);
    let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
    wait("the build catches up", || {
        serving.progress().is_some_and(|p| p.done == n as u64)
    });
    // Stopping commits the build; the old index still serves.
    serving.shutdown().unwrap();
    assert!(root.join(OLD.dir_name()).exists());

    let (config, hold) = held(NEW);
    let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
    let p = serving.progress().unwrap();
    assert_eq!(
        (p.done, p.total),
        (n as u64, n as u64),
        "nothing rebuilt twice"
    );
    hold.store(false, Ordering::Relaxed);
    finished(&serving);
    assert_eq!(serving.index().num_docs(), n as u64);
}

#[test]
fn a_failed_rebuild_keeps_the_old_index_serving() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let n = 300;
    let mut writer = store(dir.path(), n);
    build_complete(&root, OLD, &mut writer);
    let db = dir.path().join("s.db");

    let (cfg, hold) = held(NEW);
    let serving = Serving::open_or_rebuild(&root, &db, cfg).unwrap();
    wait("the build catches up", || {
        serving.progress().is_some_and(|p| p.done == n as u64)
    });
    // Something in the way of the rename.
    // A non-empty directory: every platform refuses to rename onto one
    // (Windows replaces a plain file).
    let blocker = root.join(NEW.dir_name());
    std::fs::create_dir_all(blocker.join("in-the-way")).unwrap();
    hold.store(false, Ordering::Relaxed);
    wait("the rebuild fails", || {
        serving
            .progress()
            .is_some_and(|p| p.phase == RebuildPhase::Failed)
    });
    // The failure says why, for the banner and for tests.
    let failed = serving.progress().expect("still rebuilding");
    assert!(
        failed.error.as_deref().is_some_and(|e| !e.is_empty()),
        "a failed rebuild carries its error: {failed:?}"
    );
    let old = serving.index();
    assert_eq!(total(&old, "common movie"), n);
    // The old index still follows the store.
    add(&mut writer, ["Still.Followed.2013".to_string()]);
    wait("the old index takes new torrents", || {
        total(&serving.index(), "still followed") == 1
    });
    drop(old);
    serving.shutdown().unwrap();

    // Out of the way, the next start only needs the rename: the build
    // was marked complete.
    std::fs::remove_dir_all(&blocker).unwrap();
    let serving = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    assert!(!serving.rebuilding());
    wait("it catches up", || {
        total(&serving.index(), "common movie | still followed") == n + 1
    });
}

#[test]
fn an_older_index_that_fails_to_open_fails_the_start_and_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let mut writer = store(dir.path(), 100);
    build_complete(&root, OLD, &mut writer);
    let meta = root.join(OLD.dir_name()).join("meta.json");
    let good = std::fs::read(&meta).unwrap();
    std::fs::write(&meta, b"{ not json").unwrap();

    let db = dir.path().join("s.db");
    assert!(Serving::open_or_rebuild(&root, &db, config(NEW)).is_err());
    assert_eq!(names_in(&root), vec![OLD.dir_name()], "nothing discarded");
    // Readable again, it serves.
    std::fs::write(&meta, good).unwrap();
    let serving = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    assert_eq!(serving.progress().unwrap().from, OLD);
    assert_eq!(total(&serving.index(), "common movie"), 100);
}

#[test]
fn a_build_marked_complete_only_needs_its_rename() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let mut writer = store(dir.path(), 300);
    build_complete(&root, OLD, &mut writer);
    // Built and marked, then the crash before the rename.
    let building = root.join(format!("{}.building", NEW.dir_name()));
    build_complete(
        &root,
        IndexVersion {
            schema: 2,
            tokenizer: 0,
        },
        &mut writer,
    );
    std::fs::rename(root.join("v2-t0"), &building).unwrap();
    std::fs::write(building.join("COMPLETE"), "x").unwrap();

    let serving = Serving::open_or_rebuild(&root, &dir.path().join("s.db"), config(NEW)).unwrap();
    assert!(!serving.rebuilding());
    assert_eq!(serving.index().num_docs(), 300);
    drop(serving);
    assert_eq!(names_in(&root), vec![NEW.dir_name()]);
}

#[test]
fn after_the_swap_new_torrents_go_to_the_new_index_only() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let n = 500;
    let mut writer = store(dir.path(), n);
    build_complete(&root, OLD, &mut writer);

    let (config, hold) = held(NEW);
    let serving = Serving::open_or_rebuild(&root, &dir.path().join("s.db"), config).unwrap();
    let old = serving.index();
    // The old index follows the store while it serves.
    add(&mut writer, ["During.The.Rebuild.2011".to_string()]);
    wait("the old index takes new torrents", || {
        total(&old, "during rebuild") == 1
    });
    hold.store(false, Ordering::Relaxed);
    finished(&serving);
    let new = serving.index();
    assert!(!Arc::ptr_eq(&old, &new));
    assert_eq!(total(&new, "during rebuild"), 1);
    drop(new);

    // The old indexer stopped before the swap, so this can only reach
    // the new index.
    add(&mut writer, ["After.The.Swap.2012".to_string()]);
    wait("the new index takes new torrents", || {
        total(&serving.index(), "after swap") == 1
    });
    assert_eq!(old.num_docs(), n as u64 + 1);
    assert_eq!(total(&old, "after swap"), 0);
    assert_eq!(
        serving.stats().watermark.load(Ordering::Relaxed),
        n as i64 + 2
    );
    // Unmapped, the old directory can go (Windows needs that).
    drop(old);
    wait("the old index is deleted", || {
        names_in(&root) == vec![NEW.dir_name()]
    });
    serving.shutdown().unwrap();
}

#[test]
fn a_second_handle_on_the_same_root_fails_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let mut writer = store(dir.path(), 300);
    build_complete(&root, OLD, &mut writer);
    let db = dir.path().join("s.db");
    let first = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    match Serving::open_or_rebuild(&root, &db, config(NEW)) {
        Err(Error::Locked(r)) => assert_eq!(r, root),
        other => panic!("expected Locked, got {other:?}"),
    }
    // The first is untouched by the attempt.
    finished(&first);
    assert_eq!(first.index().num_docs(), 300);
    first.shutdown().unwrap();
    let again = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    assert!(!again.rebuilding());
    assert_eq!(again.index().num_docs(), 300);
}

#[test]
fn reindex_entries_logged_during_the_rebuild_are_never_lost() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let n = 600;
    let mut writer = store(dir.path(), n);
    build_complete(&root, OLD, &mut writer);
    let enriched = |index: &SearchIndex| total(index, "res:1080p");

    // Half built, then the backfill enriches torrents on both sides of
    // the build's watermark and logs them for reindexing.
    let mut reader = Store::open_reader(dir.path().join("s.db"), StoreConfig::default()).unwrap();
    let mut b = Rebuild::open(&root, NEW, HEAP).unwrap();
    for _ in 0..3 {
        b.step(&mut reader, 100).unwrap();
    }
    b.commit().unwrap();
    drop(b);
    let (_, done) = lodestar_pipeline::enrich::enrich_stored(&mut writer, 0, 400)
        .unwrap()
        .unwrap();
    assert_eq!(done, 400);

    let serving = Serving::open_or_rebuild(&root, &dir.path().join("s.db"), config(NEW)).unwrap();
    // Logged before the swap: the old index applies them while serving,
    // and the new one before it's swapped in.
    wait("the old index applies the log", || {
        enriched(&serving.index()) == 400
    });
    finished(&serving);
    assert_eq!(enriched(&serving.index()), 400);
    assert_eq!(
        serving.index().num_docs(),
        n as u64,
        "replaced, not duplicated"
    );

    // Logged after the swap: the live indexer applies them.
    lodestar_pipeline::enrich::enrich_stored(&mut writer, 400, 1000)
        .unwrap()
        .unwrap();
    wait("the live indexer applies the log", || {
        enriched(&serving.index()) == n
    });
    assert_eq!(serving.index().num_docs(), n as u64);
}

#[test]
fn a_new_install_or_a_current_index_needs_no_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let mut writer = store(dir.path(), 100);
    let db = dir.path().join("s.db");
    {
        // Nothing to serve meanwhile: this version fills live.
        let serving = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
        assert!(!serving.rebuilding());
        wait("the live indexer fills it", || {
            serving.index().num_docs() == 100
        });
    }
    // Stale directories go: an older index, another version's partial
    // build, trash. A newer version stays for a downgrade's sake.
    build_complete(&root, OLD, &mut writer);
    for stale in ["v1-t1.building", "v1-t0.trash", "v9-t9"] {
        std::fs::create_dir_all(root.join(stale)).unwrap();
    }
    let serving = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    assert!(!serving.rebuilding());
    assert_eq!(serving.index().num_docs(), 100);
    wait("stale directories are deleted", || {
        names_in(&root) == vec![NEW.dir_name(), "v9-t9".to_string()]
    });
}

/// Bytes in the files under `dir`, at any depth. `dir` itself must be
/// readable; an entry under it that can't be opened because it is being
/// deleted counts as nothing. Any other error, including one from inside a
/// directory that did open, fails the test.
fn dir_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .and_then(tree_bytes)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
}

fn tree_bytes(dir: std::fs::ReadDir) -> std::io::Result<u64> {
    let mut sum = 0;
    for entry in dir {
        let entry = entry?;
        let opened = entry.file_type().and_then(|t| {
            if t.is_dir() {
                std::fs::read_dir(entry.path()).map(Some)
            } else {
                entry.metadata().map(|m| {
                    sum += m.len();
                    None
                })
            }
        });
        match opened {
            Ok(Some(sub)) => sum += tree_bytes(sub)?,
            Ok(None) => {}
            Err(e) if being_deleted(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(sum)
}

/// An entry that went away between the listing and the open, or (Windows)
/// one that is deleted but still listed because something holds it open:
/// opening it fails with access denied (os error 5) until the last handle
/// closes. The likeliest is the titles suggester's scratch directory under
/// the live index (`titles/build-*`), which a background build removes when
/// it finishes; old segment files and index directories go the same way.
fn being_deleted(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::NotFound
        || (cfg!(windows) && err.kind() == std::io::ErrorKind::PermissionDenied)
}

/// The schema a v9 build wrote: this one without v10's fields, with
/// `payload_sig` indexed and fast (its own 64-bit term), `id` stored,
/// indexed with fieldnorms and fast, and `hash`, as v9 declared them. A
/// file index's schema, which has no `id`, is unchanged.
fn v9_schema(current: &tantivy::schema::Schema) -> tantivy::schema::Schema {
    use tantivy::schema::{FAST, FieldEntry, INDEXED, STORED};
    let mut b = tantivy::schema::Schema::builder();
    for (_, entry) in current.fields() {
        match entry.name() {
            n if lodestar_search::schema::V10_FIELDS.contains(&n) => continue,
            "payload_sig" => b.add_field(FieldEntry::new_u64(
                "payload_sig".into(),
                (INDEXED | FAST).into(),
            )),
            "id" => {
                b.add_bytes_field("hash", INDEXED);
                b.add_field(FieldEntry::new_u64(
                    "id".into(),
                    (FAST | INDEXED | STORED).into(),
                ))
            }
            _ => b.add_field(entry.clone()),
        };
    }
    b.build()
}

/// The schema a v5 build wrote: this one without the fields v6 added
/// (`drop`).
fn v5_schema(current: &tantivy::schema::Schema, drop: &[&str]) -> tantivy::schema::Schema {
    let mut b = tantivy::schema::Schema::builder();
    for (_, entry) in v9_schema(current).fields() {
        if !drop.contains(&entry.name()) {
            b.add_field(entry.clone());
        }
    }
    b.build()
}

/// A v5 index of everything in `store`, at `dir`, as a v5 build left it:
/// its own schemas, documents with only their fields, and v5's commit
/// payload (no population part).
fn build_v5(dir: &Path, store: &mut Store) {
    let schema = lodestar_search::schema::build().0;
    let file_schema = lodestar_search::files::schema().0;
    // v5 has none of v6's, v7's, v9's or v10's fields.
    let newer: Vec<&str> = lodestar_search::schema::V6_FIELDS
        .iter()
        .chain(&lodestar_search::schema::V7_FIELDS)
        .chain(&lodestar_search::schema::V9_FIELDS)
        .chain(&lodestar_search::schema::V10_FIELDS)
        .copied()
        .collect();
    let v5 = v5_schema(&schema, &newer);
    let v5_files = v5_schema(&file_schema, &lodestar_search::files::V6_FIELDS);
    build_old(dir, store, v5, v5_files, &[], None);
}

/// The schema a v7 build wrote: this one with `group_key` indexed and
/// fast, as v6 declared it (GS-2b made it a column only in v8), and
/// without v9's fields. v6 declared it `INDEXED | FAST` and nothing else
/// (not stored, no other options), which is the entry built here.
fn v7_schema(current: &tantivy::schema::Schema) -> tantivy::schema::Schema {
    use tantivy::schema::{FAST, FieldEntry, INDEXED};
    let mut b = tantivy::schema::Schema::builder();
    for (_, entry) in v9_schema(current).fields() {
        if lodestar_search::schema::V9_FIELDS.contains(&entry.name()) {
            continue;
        }
        if entry.name() == "group_key" {
            b.add_field(FieldEntry::new_u64(
                "group_key".into(),
                (INDEXED | FAST).into(),
            ));
        } else {
            b.add_field(entry.clone());
        }
    }
    b.build()
}

/// An index of everything in `store` at `dir` under older schemas, as
/// that build left it: documents with only the fields it has, less
/// `unwritten` (fields it had but didn't produce), and a commit payload
/// with the population it recorded at `gens` (`None`: none, as before
/// SB-6's contract).
fn build_old(
    dir: &Path,
    store: &mut Store,
    old: tantivy::schema::Schema,
    old_files: tantivy::schema::Schema,
    unwritten: &[&str],
    gens: Option<&lodestar_search::Generations>,
) {
    use lodestar_search::tokenizer::{NAME_TOKENIZER, NameTokenizer};
    use tantivy::TantivyDocument;
    let (schema, mut fields) = lodestar_search::schema::build();
    // An index from before v10 holds full 64-bit key terms.
    fields.narrow_keys = old.get_field("payload_sig_key").is_ok();
    let (file_schema, file_fields) = lodestar_search::files::schema();
    std::fs::create_dir_all(dir.join("files")).unwrap();
    let index = tantivy::Index::create_in_dir(dir, old.clone()).unwrap();
    let files = tantivy::Index::builder()
        .schema(old_files.clone())
        .settings(lodestar_search::files::settings())
        .create_in_dir(dir.join("files"))
        .unwrap();
    // A document of this build, with only the fields `to` has.
    let map = |from: &tantivy::schema::Schema, to: &tantivy::schema::Schema, d: TantivyDocument| {
        let mut out = TantivyDocument::new();
        for (f, v) in d.field_values() {
            let name = from.get_field_name(f);
            if unwritten.contains(&name) {
                continue;
            }
            if let Ok(g) = to.get_field(name) {
                out.add_field_value(g, v);
            }
        }
        out
    };
    let writer = |i: &tantivy::Index| {
        i.tokenizers()
            .register(NAME_TOKENIZER, NameTokenizer::default());
        // v6 and later declare the trigram field.
        i.tokenizers().register(
            lodestar_search::schema::TRIGRAM_TOKENIZER,
            lodestar_search::schema::trigram_analyzer(),
        );
        i.writer::<TantivyDocument>(HEAP).unwrap()
    };
    let (mut w, mut fw) = (writer(&index), writer(&files));
    let ids = store.ids_after(0, 100_000).unwrap();
    for &id in &ids {
        let row = store.torrent(id).unwrap().unwrap();
        let tree = store.files(id).unwrap().unwrap();
        let layout = lodestar_store::hold_sig::layout(row.piece_len, row.flags);
        let mut doc = lodestar_search::TorrentDoc::new(&row, &tree);
        // What a v9 build's file index covered.
        let skipped = |f: &lodestar_metainfo::File| {
            f.attrs.contains(FileAttrs::PADDING) || f.attrs.contains(FileAttrs::HIDDEN)
        };
        let mut covered = tree.clone();
        covered.files.retain(|f| !skipped(f));
        (doc.file_buckets, doc.file_ext_buckets) =
            lodestar_search::files::covered_buckets(&covered, layout);
        // Its stored record, as that build's indexer read it.
        if let Some(e) = store.enrichment(id).unwrap() {
            let record = lodestar_classify::Record::decode(&e.data).unwrap();
            doc.enriched = lodestar_search::DocEnrichment::new(&record, None);
        }
        let mut doc = map(&schema, &old, doc.to_document(&fields));
        // Its swarm hashes, which this build's documents don't hold.
        let hash = old.get_field("hash").unwrap();
        doc.add_bytes(hash, &row.info_hash.0);
        if let Some(v2) = row.info_hash_v2.map(|h| h.truncated())
            && v2 != row.info_hash
        {
            doc.add_bytes(hash, &v2.0);
        }
        w.add_document(doc).unwrap();
        for d in lodestar_search::files::file_docs(id as u64, &tree, layout) {
            if skipped(&tree.files[d.index as usize]) {
                continue;
            }
            fw.add_document(map(&file_schema, &old_files, d.to_document(&file_fields)))
                .unwrap();
        }
    }
    let payload = format!(
        "lodestar-watermark:{};reindex:{}",
        ids.last().unwrap(),
        store.reindex_head().unwrap()
    );
    use lodestar_search::population::{PopState, Side};
    let pop = |side| {
        gens.map_or(String::new(), |g| {
            format!(";pop:{}", PopState::fresh(g, side).encode())
        })
    };
    for (w, side) in [(&mut fw, Side::Files), (&mut w, Side::Torrents)] {
        let mut prepared = w.prepare_commit().unwrap();
        prepared.set_payload(&format!("{payload}{}", pop(side)));
        prepared.commit().unwrap();
    }
}

#[test]
/// Straight from v5 to this build's version, three bumps on (v6, SB-6;
/// v7, X-search-files-5; v8, GS-2b): the rebuild builds the current schema from the
/// store, so no version between is ever built (runner, 2026-11-05).
fn a_v5_index_serves_while_current_is_built_resumed_and_swapped_in() {
    use lodestar_search::{
        Availability,
        files::V6_FIELDS as FILE_V6,
        schema::{V6_FIELDS, V7_FIELDS, V9_FIELDS},
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let db = dir.path().join("s.db");
    let n = 600;
    let mut writer = store(dir.path(), n);
    let v5 = IndexVersion {
        schema: 5,
        tokenizer: 1,
    };
    assert_eq!(IndexVersion::CURRENT.schema, 11);
    build_v5(&root.join(v5.dir_name()), &mut writer);
    let v5_bytes = dir_bytes(&root);

    // A first start built part of v7, then stopped (a crash after a
    // commit).
    let mut reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let mut b = Rebuild::open(&root, IndexVersion::CURRENT, HEAP).unwrap();
    for _ in 0..3 {
        assert_eq!(b.step(&mut reader, 100).unwrap().added, 100);
    }
    b.commit().unwrap();
    drop(b);

    let start = Arc::new(AtomicBool::new(true));
    let config = ServingConfig {
        hold_before_start: Some(start.clone()),
        ..config(IndexVersion::CURRENT)
    };
    let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
    let p = serving.progress().unwrap();
    assert_eq!((p.from, p.to), (v5, IndexVersion::CURRENT));
    assert_eq!(p.done, 300, "resumed, not started over");
    // v10's term field isn't reported on its own: `payload_sig` is.
    let mut want: Vec<String> = V6_FIELDS
        .iter()
        .chain(&V7_FIELDS)
        .chain(&V9_FIELDS)
        .map(|f| (*f).to_owned())
        .collect();
    want.extend(FILE_V6.iter().map(|f| format!("file.{f}")));
    let mut got = p.unavailable.clone();
    got.sort();
    want.sort();
    assert_eq!(got, want);
    // Only v5 and the current build: no version between on the way.
    let mut want_names = vec![
        v5.dir_name(),
        format!("{}.building", IndexVersion::CURRENT.dir_name()),
    ];
    want_names.sort();
    assert_eq!(names_in(&root), want_names);

    // The v5 index serves meanwhile, and says what it lacks: a bucketed
    // size clause runs on its file index instead.
    let index = serving.index();
    assert_eq!(total(&index, "common movie"), n);
    assert_eq!(total(&index, "file:(ext:mkv size:>1MB)"), n);
    assert_eq!(total(&index, "file:(size:>1MB)"), n);
    for f in V7_FIELDS {
        assert_eq!(index.availability(f), Availability::Missing, "{f}");
    }
    assert_eq!(index.availability("file.category"), Availability::Missing);
    assert_eq!(index.availability("verified"), Availability::Missing);
    assert_eq!(
        index.availability("file.size_bucket"),
        Availability::Missing
    );
    assert_eq!(index.availability("file.size"), Availability::Ready);
    assert!(!index.availability("file.category").complete());
    drop(index);

    start.store(false, Ordering::Relaxed);
    finished(&serving);
    let index = serving.index();
    assert!(index.missing_fields().is_empty());
    assert_eq!(total(&index, "common movie"), n);
    assert_eq!(total(&index, "file:(ext:mkv size:>1MB)"), n);
    assert_eq!(total(&index, "file:(size:>1MB)"), n);
    // The rebuild filled v7's bucket terms and v9's field.
    for f in V7_FIELDS.iter().chain(&V9_FIELDS) {
        assert_eq!(index.availability(f), Availability::Ready, "{f}");
    }
    // SB-6's own rebuild filled what the store has; fields whose
    // producers haven't shipped say so.
    for f in FILE_V6 {
        assert_eq!(
            index.availability(&format!("file.{f}")),
            Availability::Ready,
            "{f}"
        );
    }
    for f in V6_FIELDS {
        let produced = [
            "verified",
            "source",
            "network",
            "payload_sig",
            "group_key",
            "group_minhash",
            "name_trigram",
        ];
        let want = if produced.contains(&f) {
            // SRC-3's, GS-0's, GS-2's, GS-2b's and RX-1's: a rebuild writes them
            // for every torrent.
            Availability::Ready
        } else {
            Availability::NoProducer
        };
        assert_eq!(index.availability(f), want, "{f}");
    }
    let files =
        tantivy::Index::open_in_dir(root.join(IndexVersion::CURRENT.dir_name()).join("files"))
            .unwrap();
    let category = files.schema().get_field("category").unwrap();
    let video = tantivy::query::TermQuery::new(
        tantivy::Term::from_field_text(category, "video"),
        tantivy::schema::IndexRecordOption::Basic,
    );
    let searcher = files.reader().unwrap().searcher();
    assert_eq!(
        searcher.search(&video, &tantivy::collector::Count).unwrap(),
        n
    );
    drop((searcher, files, index));

    // The high-water mark counts both indexes at once.
    wait("the v5 index is deleted", || {
        names_in(&root) == vec![IndexVersion::CURRENT.dir_name()]
    });
    let hw = serving.disk_high_water();
    assert!(hw > v5_bytes, "{hw} ≤ {v5_bytes}");
    assert!(
        hw >= v5_bytes + dir_bytes(&root) / 2,
        "{hw} vs {v5_bytes} + v7"
    );
    serving.shutdown().unwrap();
}

/// Classifies every torrent in `store` and stores its record, as the
/// pipeline does, so documents carry their title identity.
fn enrich_all(store: &mut Store) {
    let ids = store.ids_after(0, 100_000).unwrap();
    let enriched: Vec<(i64, lodestar_store::Enriched)> = ids
        .iter()
        .map(|&id| {
            let row = store.torrent(id).unwrap().unwrap();
            let tree = store.files(id).unwrap().unwrap();
            let files = lodestar_classify::file_infos(
                &tree.files,
                tree.encoding,
                lodestar_store::hold_sig::layout(row.piece_len, row.flags),
            );
            let c = lodestar_classify::classify(&row.name, &files);
            let e = lodestar_store::Enriched {
                version: lodestar_classify::ENRICHMENT_VERSION,
                content_type: c.content_type.code(),
                junk_score: c.junk.score,
                comp: c.composition.encode(),
                data: lodestar_classify::Record::new(&c).encode(),
            };
            (id, e)
        })
        .collect();
    store.set_enrichments(&enriched).unwrap();
}

/// The title identity the store's record of torrent `id` gives.
fn identity(store: &Store, id: i64) -> Option<u64> {
    let e = store.enrichment(id).unwrap()?;
    let r = lodestar_classify::Record::decode(&e.data).unwrap();
    lodestar_search::title_identity_parts(&r).map(|p| p.key())
}

/// Every document's `group_key` column value, by id, in the index at
/// `dir`.
fn group_keys(dir: &Path) -> Vec<(u64, Option<u64>)> {
    let index = tantivy::Index::open_in_dir(dir).unwrap();
    let searcher = index.reader().unwrap().searcher();
    let mut out = Vec::new();
    for seg in searcher.segment_readers() {
        let ids = seg.fast_fields().u64("id").unwrap();
        let keys = seg.fast_fields().u64("group_key").unwrap();
        for doc in seg.doc_ids_alive() {
            out.push((ids.first(doc).unwrap(), keys.first(doc)));
        }
    }
    out.sort_unstable();
    out
}

#[test]
/// GS-2b: a v7 index (`group_key` indexed and fast, never written) serves
/// while v8 is built, and after the swap `group_key` reads Ready, a
/// column only, every torrent carrying its title identity.
fn a_v7_index_rebuilds_to_v8_and_group_key_reads_ready() {
    use lodestar_search::Availability;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let db = dir.path().join("s.db");
    let n = 300;
    let mut writer = store(dir.path(), n);
    enrich_all(&mut writer);
    let v7 = IndexVersion {
        schema: 7,
        tokenizer: 1,
    };
    assert_eq!(IndexVersion::CURRENT.schema, 11);
    let schema = lodestar_search::schema::build().0;
    let file_schema = lodestar_search::files::schema().0;
    build_old(
        &root.join(v7.dir_name()),
        &mut writer,
        v7_schema(&schema),
        file_schema,
        &["group_key"],
        // GS-2's generations: `group_key` without a producer.
        Some(&lodestar_search::Generations::current().with("group_key", 0)),
    );
    let old = group_keys(&root.join(v7.dir_name()));
    assert_eq!(old.len(), n);
    assert!(old.iter().all(|(_, k)| k.is_none()), "v7 never wrote it");

    let (config, hold) = held(IndexVersion::CURRENT);
    let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
    let p = serving.progress().unwrap();
    assert_eq!((p.from, p.to), (v7, IndexVersion::CURRENT));
    // The v7 index serves meanwhile, read-only for population: it isn't
    // walked, and says `group_key` has no producer, so collapse (GS-3)
    // answers ungrouped from it.
    assert_eq!(total(&serving.index(), "common movie"), n);
    assert_eq!(
        serving.index().availability("group_key"),
        Availability::NoProducer
    );
    // Nor has it v9's field: a `sig:` on it says so.
    assert_eq!(
        serving.index().availability("payload_sig_flags"),
        Availability::Missing
    );
    hold.store(false, Ordering::Relaxed);
    finished(&serving);
    let index = serving.index();
    assert_eq!(index.availability("group_key"), Availability::Ready);
    assert_eq!(index.availability("payload_sig_flags"), Availability::Ready);
    assert_eq!(total(&index, "common movie"), n);
    drop(index);
    let current = root.join(IndexVersion::CURRENT.dir_name());
    let keys = group_keys(&current);
    assert_eq!(keys.len(), n);
    // Every torrent's column holds its record's title identity, and
    // every one has one.
    for (id, key) in &keys {
        let want = identity(&writer, *id as i64);
        assert!(want.is_some(), "torrent {id} has a title");
        assert_eq!(*key, want, "torrent {id}");
    }
    let schema = tantivy::Index::open_in_dir(&current).unwrap().schema();
    let entry = schema.get_field_entry(schema.get_field("group_key").unwrap());
    assert!(entry.is_fast() && !entry.is_indexed());
    serving.shutdown().unwrap();
}

/// The ids a compiled query finds in `index`, sorted.
fn ids_of(index: &SearchIndex, q: &lodestar_search::Compiled) -> Vec<u64> {
    let mut ids: Vec<u64> = index
        .search(q, 10_000)
        .unwrap()
        .hits
        .iter()
        .map(|h| h.id)
        .collect();
    ids.sort_unstable();
    ids
}

/// What `sig:` and "other versions" find, which a v9 index and the v11
/// built from it must answer alike: each signature's torrents, and each
/// probed torrent's same-identity torrents.
fn key_answers(index: &SearchIndex, sigs: &[u64], keys: &[u64], bands: &[u64]) -> Vec<Vec<u64>> {
    let cancel = lodestar_search::CancelToken::new();
    let all = lodestar_search::parse("").unwrap();
    let mut out = Vec::new();
    for sig in sigs {
        let q = index.query(
            &lodestar_search::parse(&format!("sig:{sig:016x}")).unwrap(),
            NOW,
        );
        out.push(ids_of(index, &q));
        out.push(ids_of(
            index,
            &index.query_payload_sig(&all, *sig, NOW, &cancel).unwrap(),
        ));
    }
    for key in keys {
        let q = index
            .query_title_identity(&all, *key, NOW, 0, &cancel)
            .unwrap()
            .expect("a complete identity field");
        out.push(ids_of(index, &q));
    }
    let (mut similar, more) = index
        .torrents_with_minhash_bands(bands, None, &all, 1_000, &cancel)
        .unwrap();
    assert!(!more);
    similar.sort_unstable();
    out.push(similar);
    out
}

/// What each of `hashes` finds, in four shapes: `hash:`, beside a word and
/// negated, as an alternative to an unknown one, and `sig:`.
fn hash_answers(index: &SearchIndex, hashes: &[[u8; 20]]) -> Vec<Vec<u64>> {
    let find = |q: String| {
        let node = lodestar_search::parse(&q).unwrap();
        ids_of(index, &index.query(&node, NOW))
    };
    let mut out = Vec::new();
    for h in hashes {
        let h: String = h.iter().map(|b| format!("{b:02x}")).collect();
        out.push(find(format!("hash:{h}")));
        out.push(find(format!("common -hash:{h}")));
        out.push(find(format!("hash:{} | hash:{h}", "ee".repeat(20))));
        out.push(find(format!("sig:{h}")));
    }
    out
}

/// What `/…/` finds, each pattern's torrents in the order they're listed:
/// prefiltered patterns, one that reads every name, one on a word's
/// matches and one that finds nothing.
fn regex_answers(index: &SearchIndex) -> Vec<Vec<u64>> {
    [
        r"/movie\.1\d\.20/",
        "/(?-i)Common/",
        r"/\d{2}/",
        r"common /\.7\d?\./",
        "/uncommon/",
    ]
    .map(|q| {
        let node = lodestar_search::parse(q).unwrap();
        let found = index.search(&index.query(&node, NOW), 1000).unwrap();
        assert_eq!(found.total, found.hits.len(), "{q}");
        found.hits.iter().map(|h| h.id).collect()
    })
    .to_vec()
}

/// The docstore compressor the index at `dir` writes, and its block size.
fn docstore(dir: &Path) -> (tantivy::store::Compressor, usize) {
    let index = tantivy::Index::open_in_dir(dir).unwrap();
    let s = index.settings();
    (s.docstore_compression, s.docstore_blocksize)
}

#[test]
/// X-regex-verify-speed: a v10 index (this build's fields, its names in
/// zstd) keeps serving, and following the store, while v11 is built. v11
/// finds the same names in the same order, holds them in LZ4, and is
/// built once.
fn a_v10_index_serves_while_v11_is_built_with_its_names_in_lz4() {
    use tantivy::store::{Compressor, ZstdCompressor};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let db = dir.path().join("s.db");
    let n = 300;
    let mut writer = store(dir.path(), n);
    enrich_all(&mut writer);
    let v10 = IndexVersion {
        schema: 10,
        tokenizer: 2,
    };
    // As v10 created it: an index keeps the settings it was created with.
    let old = root.join(v10.dir_name());
    std::fs::create_dir_all(&old).unwrap();
    let zstd = Compressor::Zstd(ZstdCompressor {
        compression_level: Some(3),
    });
    tantivy::Index::builder()
        .schema(lodestar_search::schema::build().0)
        .settings(tantivy::IndexSettings {
            docstore_compression: zstd,
            docstore_blocksize: 16_384,
            ..Default::default()
        })
        .create_in_dir(&old)
        .unwrap();
    build_complete(&root, v10, &mut writer);
    assert_eq!(docstore(&old), (zstd, 16_384));

    let (config, hold) = held(IndexVersion::CURRENT);
    let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
    let p = serving.progress().unwrap();
    assert_eq!((p.from, p.to), (v10, IndexVersion::CURRENT));
    assert!(p.unavailable.is_empty(), "{:?}", p.unavailable);
    assert!(serving.index().missing_fields().is_empty());
    add(&mut writer, movies(n..n + 5));
    wait("v10 follows the store", || {
        total(&serving.index(), "common") == n + 5
    });
    let before = regex_answers(&serving.index());
    let sizes: Vec<usize> = before.iter().map(Vec::len).collect();
    assert_eq!(sizes, [10, n + 5, n + 5, 11, 0]);

    hold.store(false, Ordering::Relaxed);
    finished(&serving);
    assert_eq!(total(&serving.index(), "common"), n + 5);
    assert_eq!(regex_answers(&serving.index()), before);
    let current = root.join(IndexVersion::CURRENT.dir_name());
    assert_eq!(docstore(&current), LZ4);
    wait("v10's folder goes", || !old.exists());
    serving.shutdown().unwrap();
    // Once: the next start opens v11 as it is.
    let serving =
        Serving::open_or_rebuild(&root, &db, crate::config(IndexVersion::CURRENT)).unwrap();
    assert!(serving.progress().is_none());
    assert_eq!(regex_answers(&serving.index()), before);
    serving.shutdown().unwrap();
}

/// How v11 stores names: LZ4 over 16 KiB blocks.
const LZ4: (tantivy::store::Compressor, usize) = (tantivy::store::Compressor::Lz4, 16_384);

#[test]
/// X-index-bytes: a v9 index (64-bit key terms, `payload_sig` its own
/// term, `id` stored) serves `sig:` and "other versions" by its own
/// full-width terms while v11 is built, and v11 answers the same after the
/// swap: its keys are 32-bit terms checked against the columns (since
/// v10), `id` isn't stored and the names are in LZ4. So too for info
/// hashes, which v9 answers from its `hash` terms and v11 from the store,
/// and for `/…/`, which reads each one's stored names. What v10 added for
/// a rule's `size:` and for `file:(…)` starts at the swap.
fn a_v9_index_serves_its_full_keys_while_v11_is_built() {
    use lodestar_search::Availability;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let db = dir.path().join("s.db");
    let n = 200;
    let mut writer = store(dir.path(), n);
    // A second payload: 40 torrents of three files each, enough major
    // files for MinHash bands.
    const OTHER: [i64; 3] = [700_000_000, 300_000_000, 150_000_000];
    add_raw(
        &mut writer,
        (0..40)
            .map(|i| torrent_of(&format!("Other.Show.S01E{i:02}.720p-GRP"), &OTHER))
            .collect(),
    );
    // 241: three content files, one of them hidden, whose sizes add up to
    // more than the size shown. 242 has a v2 hash; 243's is 1's own hash,
    // so one hash names two torrents.
    let file = |attr: &str, length, name: &str| {
        d(vec![
            ("attr", b(attr)),
            ("length", OwnedValue::Int(length)),
            ("path", OwnedValue::List(vec![b(name)])),
        ])
    };
    let odd = to_vec(&d(vec![
        (
            "files",
            OwnedValue::List(vec![
                file("", 1000, "first.odd"),
                file("p", 300, "second.odd"),
                file("h", 50, "third.odd"),
            ]),
        ),
        ("name", b("Odd files")),
        ("piece length", OwnedValue::Int(1 << 16)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]));
    add_raw(&mut writer, vec![odd]);
    add(&mut writer, movies(500..502));
    let own = |id: i64| writer.torrent(id).unwrap().unwrap().info_hash.0;
    let (shared, short) = (own(1), [0xc3u8; 20]);
    let hashes = [shared, short, own(242), own(100), [0xee; 20]];
    for (id, first) in [(242i64, short), (243, shared)] {
        let v2 = [&first[..], &[7; 12]].concat();
        let sql = "UPDATE torrents SET info_hash_v2 = ?2 WHERE id = ?1";
        let params = lodestar_store::rusqlite::params![id, v2];
        writer.connection().execute(sql, params).unwrap();
    }
    enrich_all(&mut writer);
    let v9 = IndexVersion {
        schema: 9,
        tokenizer: 2,
    };
    assert_eq!(IndexVersion::CURRENT.schema, 11);
    let schema = lodestar_search::schema::build().0;
    let file_schema = lodestar_search::files::schema().0;
    build_old(
        &root.join(v9.dir_name()),
        &mut writer,
        v9_schema(&schema),
        file_schema,
        &[],
        Some(&lodestar_search::Generations::current()),
    );
    let old = tantivy::Index::open_in_dir(root.join(v9.dir_name())).unwrap();
    assert!(old.schema().get_field("payload_sig_key").is_err());
    drop(old);

    let sig = |sizes: Vec<u64>| lodestar_classify::payload::payload_sig_of_sizes(sizes).unwrap();
    let other: Vec<u64> = OTHER.iter().map(|&l| l as u64).collect();
    let sigs = [sig(vec![2_000_000_000]), sig(other.clone()), sig(vec![1])];
    let mut major = lodestar_classify::group::major_sizes(&other);
    major.sort_unstable();
    let bands = lodestar_classify::group::MinHash::of_major(&major)
        .expect("three major files")
        .bands()
        .to_vec();
    let keys: Vec<u64> = [1i64, 7, 150, 205]
        .iter()
        .map(|&id| identity(&writer, id).expect("a title identity"))
        .collect();

    let (config, hold) = held(IndexVersion::CURRENT);
    let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
    let p = serving.progress().unwrap();
    assert_eq!((p.from, p.to), (v9, IndexVersion::CURRENT));
    // Nothing a search reads is missing on v9: its `payload_sig` is its
    // own term.
    assert!(p.unavailable.is_empty(), "{:?}", p.unavailable);
    let index = serving.index();
    assert!(
        index.missing_fields().is_empty(),
        "{:?}",
        index.missing_fields()
    );
    assert!(!index.fields().narrow_keys);
    for f in [
        "payload_sig",
        "title_identity",
        "group_minhash",
        "group_key",
    ] {
        assert_eq!(index.availability(f), Availability::Ready, "{f}");
    }
    let before = key_answers(&index, &sigs, &keys, &bands);
    let movies: Vec<u64> = (1..=n as u64).chain([242, 243]).collect();
    assert_eq!(before[0], movies);
    assert_eq!(before[1], before[0]);
    assert_eq!(
        before[2],
        (n as u64 + 1..=n as u64 + 40).collect::<Vec<_>>()
    );
    assert_eq!(before[3], before[2]);
    assert!(before[4].is_empty() && before[5].is_empty());
    for (i, id) in [1u64, 7, 150, 205].iter().enumerate() {
        assert!(
            before[6 + i].contains(id),
            "torrent {id}: {:?}",
            before[6 + i]
        );
    }
    // The bands' candidates: the 40 torrents of that payload.
    assert_eq!(before[10], before[2]);
    // `hash:` and `sig:<info hash>`, from v9's own hash terms.
    let by_hash = hash_answers(&index, &hashes);
    let found: Vec<&[u64]> = by_hash.iter().step_by(4).map(Vec::as_slice).collect();
    assert_eq!(found, [&[1u64, 243][..], &[242], &[242], &[100], &[]]);
    let by_pattern = regex_answers(&index);
    // What v10 added isn't there yet: the size shown, and the first file.
    let cancel = lodestar_search::CancelToken::new();
    let rule = |index: &SearchIndex, q: &str| {
        let node = lodestar_search::parse(q).unwrap();
        ids_of(index, &index.query_rule(&node, NOW, &cancel).unwrap())
    };
    let content = ["size:1050", "size:1350", "file:(second)", "file:(third)"];
    let old_answers = [vec![241u64], vec![], vec![], vec![]];
    assert_eq!(content.map(|q| rule(&index, q)), old_answers);
    drop(index);

    hold.store(false, Ordering::Relaxed);
    finished(&serving);
    let index = serving.index();
    assert!(index.fields().narrow_keys);
    assert!(index.missing_fields().is_empty());
    assert_eq!(key_answers(&index, &sigs, &keys, &bands), before);
    assert_eq!(hash_answers(&index, &hashes), by_hash);
    assert_eq!(regex_answers(&index), by_pattern);
    // A rule reads the content's size, a search the size shown, and both
    // find every content file.
    let new_answers = [vec![], vec![241u64], vec![241], vec![241]];
    assert_eq!(content.map(|q| rule(&index, q)), new_answers);
    assert_eq!(
        (total(&index, "size:1050"), total(&index, "size:1350")),
        (1, 0)
    );
    drop(index);

    let current = tantivy::Index::open_in_dir(root.join(IndexVersion::CURRENT.dir_name())).unwrap();
    assert_eq!(docstore(&root.join(IndexVersion::CURRENT.dir_name())), LZ4);
    let schema = current.schema();
    assert!(schema.get_field("hash").is_err(), "no info-hash terms");
    let id = schema.get_field_entry(schema.get_field("id").unwrap());
    assert!(!id.is_stored() && !id.has_fieldnorms());
    let sig_entry = schema.get_field_entry(schema.get_field("payload_sig").unwrap());
    assert!(sig_entry.is_fast() && !sig_entry.is_indexed());
    // Every term of the key fields is 32 bits wide.
    let searcher = current.reader().unwrap().searcher();
    for name in ["payload_sig_key", "title_identity", "group_minhash"] {
        let field = schema.get_field(name).unwrap();
        let mut seen = 0;
        for seg in searcher.segment_readers() {
            let inverted = seg.inverted_index(field).unwrap();
            let mut terms = inverted.terms().stream().unwrap();
            while terms.advance() {
                let v = u64::from_be_bytes(terms.key().try_into().unwrap());
                assert!(v <= u64::from(u32::MAX), "{name}: {v:#x}");
                seen += 1;
            }
        }
        assert!(seen > 0, "{name} has terms");
    }
    serving.shutdown().unwrap();
    // Once: the next start opens v11 as it is.
    let serving =
        Serving::open_or_rebuild(&root, &db, crate::config(IndexVersion::CURRENT)).unwrap();
    assert!(serving.progress().is_none());
    assert_eq!(hash_answers(&serving.index(), &hashes), by_hash);
    serving.shutdown().unwrap();
}

#[test]
/// Correctness end to end; that the swap leaves the walk to the live
/// indexer is `rebuild::tests::the_swaps_catch_up_…`'s to show.
fn a_build_resumed_with_other_generations_still_completes_its_walk() {
    use lodestar_search::Availability;
    use lodestar_search::tokenizer::{NAME_TOKENIZER, NameTokenizer};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let db = dir.path().join("s.db");
    let n = 400;
    let mut writer = store(dir.path(), n);
    build_complete(&root, OLD, &mut writer);

    // A first build got half way, then stopped.
    let mut reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let mut b = Rebuild::open(&root, NEW, HEAP).unwrap();
    for _ in 0..2 {
        assert_eq!(b.step(&mut reader, 100).unwrap().added, 100);
    }
    b.commit().unwrap();
    drop(b);
    // Its file index recorded `category` at an older generation, as a
    // build from before that producer would have.
    let files = root
        .join(format!("{}.building", NEW.dir_name()))
        .join("files");
    let index = tantivy::Index::open_in_dir(&files).unwrap();
    index
        .tokenizers()
        .register(NAME_TOKENIZER, NameTokenizer::default());
    let payload = index.load_metas().unwrap().payload.unwrap();
    let (watermarks, pop) = payload.split_once(";pop:").unwrap();
    assert!(pop.contains("file.category=1"), "{pop}");
    let mut w = index.writer::<tantivy::TantivyDocument>(HEAP).unwrap();
    let mut prepared = w.prepare_commit().unwrap();
    prepared.set_payload(&format!(
        "{watermarks};pop:{}",
        pop.replace("file.category=1", "file.category=0")
    ));
    prepared.commit().unwrap();
    drop((w, index));

    let serving = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    finished(&serving);
    let index = serving.index();
    assert_eq!(index.num_docs(), n as u64);
    assert_eq!(total(&index, "common movie"), n);
    drop(index);
    // The walk over what the first build wrote ends after the swap, in
    // the live indexer, and the field then reads as complete.
    wait("the walk completes", || {
        serving.index().availability("file.category") == Availability::Ready
    });
    assert_eq!(serving.index().num_files(), n as u64);
    serving.shutdown().unwrap();
}

/// Whether a failed rebuild says it stopped for want of disk space.
fn for_space(serving: &Serving) -> bool {
    serving.progress().is_some_and(|p| {
        p.phase == RebuildPhase::Failed
            && p.error
                .as_deref()
                .is_some_and(|e| e.contains("not enough free disk space"))
    })
}

/// SEARCH-07: a volume without room for the new index beside the old
/// one never starts the build. Nothing is written, the old index serves
/// and follows the store, and once there's room the next start builds
/// and swaps as usual.
#[test]
fn a_rebuild_without_the_space_it_needs_never_starts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let n = 300;
    let mut writer = store(dir.path(), n);
    build_complete(&root, OLD, &mut writer);
    let db = dir.path().join("s.db");
    let asked = Arc::new(AtomicUsize::new(0));
    let short = ServingConfig {
        free_space: {
            let asked = asked.clone();
            FreeSpace::new(move |_| {
                asked.fetch_add(1, Ordering::Relaxed);
                Some(1_000_000)
            })
        },
        ..config(NEW)
    };
    let serving = Serving::open_or_rebuild(&root, &db, short).unwrap();
    wait("the rebuild refuses to start", || for_space(&serving));
    let p = serving.progress().unwrap();
    assert_eq!(p.done, 0, "{p:?}");
    // The error says what it needs and what's free, for the banner.
    let error = p.error.unwrap();
    assert!(error.contains("1 MB is free"), "{error}");
    // Once to check, once more for the error, after any `.building` went.
    assert_eq!(asked.load(Ordering::Relaxed), 2);
    assert_eq!(names_in(&root), vec![OLD.dir_name()]);
    assert_eq!(total(&serving.index(), "common movie"), n);
    add(&mut writer, ["Still.Followed.2013".to_string()]);
    wait("the old index takes new torrents", || {
        total(&serving.index(), "still followed") == 1
    });
    serving.shutdown().unwrap();

    let serving = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    finished(&serving);
    assert_eq!(
        total(&serving.index(), "common movie | still followed"),
        n + 1
    );
    serving.shutdown().unwrap();
}

/// SEARCH-07: free space that falls under the floor while the build runs
/// stops it after that step, and its folder goes, giving the space back.
#[test]
fn a_rebuild_that_runs_short_of_space_stops_and_gives_it_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let n = 300;
    let mut writer = store(dir.path(), n);
    build_complete(&root, OLD, &mut writer);
    let db = dir.path().join("s.db");
    // Room at the start, then none from the first step on.
    let asked = Arc::new(AtomicUsize::new(0));
    let short = ServingConfig {
        free_space: {
            let asked = asked.clone();
            FreeSpace::new(move |_| {
                let first = asked.fetch_add(1, Ordering::Relaxed) == 0;
                Some(if first { u64::MAX } else { 0 })
            })
        },
        ..config(NEW)
    };
    let serving = Serving::open_or_rebuild(&root, &db, short).unwrap();
    wait("the rebuild stops for space", || for_space(&serving));
    let p = serving.progress().unwrap();
    assert!(
        p.done > 0 && p.done < n as u64,
        "it stopped mid-build: {p:?}"
    );
    // The folder went; what the build needs now is recorded beside it.
    assert_eq!(names_in(&root), vec![NEED.to_string(), OLD.dir_name()]);
    assert_eq!(total(&serving.index(), "common movie"), n);
    serving.shutdown().unwrap();

    // The estimate alone (the tiny serving index and 1 GiB) would pass:
    // the record asks for more than the stopped build had, so it isn't
    // begun again only to stop in the same place.
    let estimate_only = ServingConfig {
        free_space: FreeSpace::new(|_| Some(3 << 29)),
        ..config(NEW)
    };
    let serving = Serving::open_or_rebuild(&root, &db, estimate_only).unwrap();
    wait("the rebuild refuses to start again", || for_space(&serving));
    assert_eq!(serving.progress().unwrap().done, 0);
    assert_eq!(names_in(&root), vec![NEED.to_string(), OLD.dir_name()]);
    serving.shutdown().unwrap();

    // With room, it builds and swaps, and the record goes.
    let roomy = ServingConfig {
        free_space: FreeSpace::new(|_| Some(u64::MAX)),
        ..config(NEW)
    };
    let serving = Serving::open_or_rebuild(&root, &db, roomy).unwrap();
    finished(&serving);
    assert_eq!(total(&serving.index(), "common movie"), n);
    serving.shutdown().unwrap();
    assert!(!root.join(NEED).exists());
}

/// What a build that stopped for space records beside the index.
const NEED: &str = "rebuild-space-needed";

/// STORE-03 in a build in progress: the store fell behind a `.building`
/// index while an older one served. The start that resumes the build
/// repairs the store against it too, and the build swaps in without the
/// lost torrents.
#[test]
fn a_store_behind_a_build_in_progress_is_repaired_before_it_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let mut writer = store(dir.path(), 15);
    build_complete(&root, OLD, &mut writer);
    add(&mut writer, movies(15..20));
    let mut build = Rebuild::open(&root, NEW, HEAP).unwrap();
    while !build.reached(20, writer.reindex_head().unwrap()) {
        build.step(&mut writer, 50).unwrap();
    }
    build.commit().unwrap();
    drop(build);
    // The store loses ids 16 to 20 after the build took them.
    writer
        .connection()
        .execute_batch(
            "DELETE FROM torrents WHERE id > 15;
             UPDATE id_seq SET next = 16;
             UPDATE sqlite_sequence SET seq = 15 WHERE name = 'torrents';",
        )
        .unwrap();
    let db = dir.path().join("s.db");
    let serving = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    assert_eq!(writer.issued().unwrap().id, 20);
    finished(&serving);
    assert_eq!(total(&serving.index(), "common movie"), 15);
    serving.shutdown().unwrap();
}

/// STORE-03 with `reindex_log` rolled back: a restored backup (or a power
/// loss) takes the store back past changes the index already applied, at
/// ids below every watermark. The start's repair walks every torrent
/// again from the store, through the same reads as indexing, so each
/// document ends as the store has it now.
#[test]
fn a_rolled_back_reindex_log_has_every_torrent_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("index");
    let db = dir.path().join("s.db");
    let mut writer = store(dir.path(), 10);
    // Torrent 3 waits to be judged by the filter: not served, not indexed.
    writer
        .connection()
        .execute(
            "UPDATE torrents SET flags = flags | ?1 WHERE id = 3",
            [lodestar_store::flags::LIST_PENDING],
        )
        .unwrap();
    build_complete(&root, NEW, &mut writer);
    assert_eq!(
        total(
            &SearchIndex::open(&root.join(NEW.dir_name())).unwrap(),
            "common movie"
        ),
        9
    );
    // The backup, taken now.
    writer
        .connection()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let backup = dir.path().join("backup.db");
    std::fs::copy(&db, &backup).unwrap();
    // Then torrent 7 is deleted, 3 is served and 4 renamed, and the index
    // applies all three.
    writer
        .connection()
        .execute_batch(&format!(
            "DELETE FROM torrents WHERE id = 7;
             UPDATE torrents SET flags = flags & ~{} WHERE id = 3;
             UPDATE torrents SET name = 'Renamed.Torrent.2011' WHERE id = 4;
             INSERT INTO reindex_log (torrent_id) VALUES (7), (3), (4);",
            lodestar_store::flags::LIST_PENDING
        ))
        .unwrap();
    build_complete(&root, NEW, &mut writer);
    // The backup comes back.
    drop(writer);
    for f in ["s.db-wal", "s.db-shm"] {
        let _ = std::fs::remove_file(dir.path().join(f));
    }
    std::fs::copy(&backup, &db).unwrap();
    let writer = Store::open(&db, StoreConfig::default()).unwrap();
    assert_eq!(writer.issued().unwrap().reindex_seq, 0);

    let serving = Serving::open_or_rebuild(&root, &db, config(NEW)).unwrap();
    assert_eq!(writer.issued().unwrap().reindex_seq, 3);
    // 7 is back, 3 isn't served again, and 4 has its name again (torrent
    // `n` is `Common.Movie.{n - 1}`).
    wait("every document is as the store has it", || {
        let index = serving.index();
        total(&index, "renamed torrent") == 0
            && total(&index, "common movie 3") == 1
            && total(&index, "common movie 6") == 1
            && total(&index, "common movie 2") == 0
    });
    assert_eq!(total(&serving.index(), "common movie"), 9);
    serving.shutdown().unwrap();
}
