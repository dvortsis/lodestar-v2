//! The driver over real Magnetico fixtures (Bitmagnet's run in
//! `bitmagnet/pg_tests.rs`, where PostgreSQL is): the filter, crash
//! replay, stopping, merge and removal.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use lodestar_filter::{Core, CsList, Engine, Lists, Origin, Switches};
use lodestar_store::import::{
    Completeness, Control, ImportCounters, NewImportJob, Phase, Privacy, Removed, Revalidation,
    Verification,
};
use lodestar_store::{PreparedTorrent, SourceId, Store, StoreConfig, WriteBatch, flags};
use rusqlite::types::Value;

use super::*;
use crate::magnetico::fixtures::{Layout, TorrentRow, build};
use crate::magnetico::{OpenPolicy, open};

const NOW: i64 = 1_700_000_000;
const ROWS: u32 = 1_200;

fn now() -> i64 {
    NOW
}

fn engine() -> Engine {
    Engine::new(Core::new(
        Lists::shipped().unwrap(),
        CsList::default(),
        Switches::default(),
    ))
}

/// The hash `TorrentRow::good(seed, …)` gets.
fn hash(seed: u32) -> [u8; 20] {
    let mut h = [0u8; 20];
    h[..4].copy_from_slice(&seed.to_be_bytes());
    h[19] = 1;
    h
}

fn rows(seeds: impl Iterator<Item = u32>) -> Vec<TorrentRow> {
    seeds
        .map(|i| TorrentRow::good(i, &[("d/a", 3), ("d/b", 4)]))
        .collect()
}

fn fixture(dir: &Path, name: &str, rows: &[TorrentRow]) -> PathBuf {
    fixture_in(dir, name, Layout::V3, rows)
}

fn fixture_in(dir: &Path, name: &str, layout: Layout, rows: &[TorrentRow]) -> PathBuf {
    let path = dir.join(name);
    build(&path, layout, rows);
    path
}

fn adapter(path: &Path) -> Adapter {
    Adapter::Magnetico(open(path, &OpenPolicy::default()).unwrap())
}

fn mem() -> (Store, SourceId) {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let source = store.register_source(magnetico::ADAPTER, "1", NOW).unwrap();
    assert_eq!(
        store.class_gen().unwrap(),
        0,
        "the generation opts() passes"
    );
    (store, source)
}

fn create(store: &mut Store, a: &Adapter) -> i64 {
    let (dataset, schema_sig) = a.identity();
    store
        .create_import_job(&NewImportJob {
            adapter: a.name(),
            adapter_ver: a.version(),
            dataset: &dataset,
            schema_sig: &schema_sig,
            options: b"",
            credential: None,
            at: NOW,
        })
        .unwrap()
        .id
}

fn opts<'a>(source: SourceId, engine: &'a Engine, stop: &'a AtomicBool) -> Options<'a> {
    Options {
        source,
        filter: Filter {
            engine,
            sealer: None,
            quarantine_secs: 3_600,
            class_gen: 0,
        },
        stop,
        limit: None,
        now,
        progress: None,
        threads: 0,
        room: None,
    }
}

fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(f)
}

fn job(store: &Store, id: i64) -> ImportJob {
    store.import_job(id).unwrap().unwrap()
}

/// Resumes a paused, blocked or interrupted job against `a`.
fn resume(store: &mut Store, id: i64, a: &Adapter) {
    let j = job(store, id);
    let (dataset, schema_sig) = a.identity();
    let j = store
        .resume_import_job(
            id,
            j.revision,
            &Revalidation {
                dataset: &dataset,
                schema_sig: &schema_sig,
                credential_ok: true,
                space_ok: true,
            },
            NOW,
        )
        .unwrap();
    assert_eq!(j.control, Control::Running);
}

#[test]
fn a_magnetico_source_imports_through_the_filter() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "a.sqlite3", &rows(1..=ROWS));
    let (mut store, source) = mem();
    let mut engine = engine();
    // A hash on the floor's list: refused, and tombstoned.
    engine.core.cs.add_hash(hash(7), Origin::Confirmed);
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    assert_eq!(r.ended, Ended::Exhausted);
    assert_eq!((r.batches, r.records), (3, u64::from(ROWS)));
    let c = r.counters;
    assert_eq!(
        (c.read, c.new, c.filtered),
        (u64::from(ROWS), u64::from(ROWS) - 1, 1)
    );
    assert!(c.conserved());
    assert_eq!(job(&store, id).counters, c);
    assert_eq!(job(&store, id).phase, Phase::Indexing);
    assert_eq!(store.count().unwrap(), u64::from(ROWS) - 1);
    assert!(
        store
            .find(&lodestar_metainfo::InfoHash(hash(7)))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .tombstones(10)
            .unwrap()
            .iter()
            .any(|t| t.hash == hash(7))
    );
    let id1 = store
        .find(&lodestar_metainfo::InfoHash(hash(1)))
        .unwrap()
        .unwrap();
    let row = store.torrent(id1).unwrap().unwrap();
    assert_ne!(row.flags & flags::IMPORTED, 0);
    assert_eq!(
        row.sources,
        1u64 << source.get(),
        "the adapter's source only"
    );
    let q = store.import_quality(id1).unwrap().unwrap();
    assert_eq!(
        (q.completeness, q.verification, q.privacy),
        (
            Completeness::ReportedComplete,
            Verification::Unverified,
            Privacy::Unknown
        )
    );
    assert!(
        store.import_job_members(id, 0, 1).unwrap()[0].1,
        "provenance: the job inserted it"
    );

    // A tombstoned hash stays gone, even when the filter no longer holds
    // it: another source with the same torrent can't bring it back.
    let path = fixture(dir.path(), "b.sqlite3", &rows([7, 1].into_iter()));
    let mut b = adapter(&path);
    let id = create(&mut store, &b);
    let r = block_on(run(
        &mut store,
        id,
        &mut b,
        &opts(source, &self::engine(), &stop),
    ))
    .unwrap();
    let c = r.counters;
    assert_eq!((c.read, c.filtered, c.merged, c.new), (2, 1, 1, 0));
    assert!(
        store
            .find(&lodestar_metainfo::InfoHash(hash(7)))
            .unwrap()
            .is_none()
    );
}

/// A clean run's end state, to compare crashed runs with.
fn clean(path: &Path) -> (ImportCounters, u64, Vec<String>) {
    let (mut store, source) = mem();
    let engine = engine();
    let stop = AtomicBool::new(false);
    let mut a = adapter(path);
    let id = create(&mut store, &a);
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    (r.counters, store.count().unwrap(), provenance_rows(&store))
}

/// Every provenance and quality row, in order: a replay must leave the
/// same ones as a clean run.
fn provenance_rows(store: &Store) -> Vec<String> {
    let mut out = Vec::new();
    for sql in [
        "SELECT torrent_id || ',' || job || ',' || created FROM import_membership
         ORDER BY torrent_id, job",
        "SELECT torrent_id || ',' || completeness || ',' || verification || ',' || privacy
             || ',' || repair || ',' || coalesce(source_at, '') FROM import_quality
         ORDER BY torrent_id",
    ] {
        let mut stmt = store.connection().prepare(sql).unwrap();
        out.extend(
            stmt.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(Result::unwrap),
        );
    }
    out
}

#[test]
fn a_crash_anywhere_replays_without_counting_twice() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "a.sqlite3", &rows(1..=ROWS));
    let want = clean(&path);
    for fault in [
        Fault::AfterRead,
        Fault::MidBatch,
        Fault::BeforeCommit,
        Fault::AfterCommit,
    ] {
        let (mut store, source) = mem();
        let engine = engine();
        let stop = AtomicBool::new(false);
        let mut a = adapter(&path);
        let id = create(&mut store, &a);
        CRASH.with(|c| c.set(Some((fault, 2))));
        let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop)));
        CRASH.with(|c| c.set(None));
        assert!(
            matches!(r, Err(DriverError::Crash(f)) if f == fault),
            "{r:?}"
        );
        let committed = if fault == Fault::AfterCommit { 2 } else { 1 };
        assert_eq!(job(&store, id).seq, committed, "{fault:?}");
        assert!(job(&store, id).counters.conserved());
        // The restart: running jobs are interrupted, then resumed after
        // their checks, from the committed cursor.
        assert_eq!(store.interrupt_import_jobs(NOW).unwrap(), 1);
        let mut a = adapter(&path);
        resume(&mut store, id, &a);
        let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
        assert_eq!(r.ended, Ended::Exhausted, "{fault:?}");
        assert_eq!(
            (r.counters, store.count().unwrap(), provenance_rows(&store)),
            want,
            "{fault:?}"
        );
    }
}

#[test]
fn stopping_pauses_with_exactly_what_was_committed() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "a.sqlite3", &rows(1..=ROWS));
    let (mut store, source) = mem();
    let engine = engine();
    let stop = AtomicBool::new(true);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    assert_eq!((r.ended, r.batches), (Ended::Paused, 0));
    assert_eq!(job(&store, id).control, Control::Paused);

    // A paused job doesn't run until it's resumed.
    stop.store(false, Ordering::Relaxed);
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    assert_eq!(r.ended, Ended::NotRunning(Control::Paused));

    // The limit pauses after the batch that reaches it.
    resume(&mut store, id, &a);
    let o = Options {
        limit: Some(400),
        ..opts(source, &engine, &stop)
    };
    let r = block_on(run(&mut store, id, &mut a, &o)).unwrap();
    assert_eq!((r.ended, r.records), (Ended::Paused, 500));
    let j = job(&store, id);
    assert_eq!(
        (j.control, j.counters.read, j.seq),
        (Control::Paused, 500, 1)
    );
    assert_eq!(store.count().unwrap(), 500);

    // Cancelling the adapter's read pauses too, with nothing half-done.
    resume(&mut store, id, &a);
    a.canceller().store(true, Ordering::Relaxed);
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    assert_eq!(r.ended, Ended::Paused);
    assert_eq!(job(&store, id).counters.read, 500);

    // Resumed with a fresh adapter, it finishes from where it stopped.
    let mut a = adapter(&path);
    resume(&mut store, id, &a);
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    assert_eq!((r.ended, r.records), (Ended::Exhausted, 700));
    assert_eq!(r.counters.read, u64::from(ROWS));
    assert_eq!(store.count().unwrap(), u64::from(ROWS));

    // Cancel keeps what was committed; a cancelled job never runs again.
    let j = job(&store, id);
    store.cancel_import_job(id, j.revision, NOW).unwrap();
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop)));
    assert!(matches!(r, Err(DriverError::Job(_))), "{r:?}");
    assert_eq!(store.count().unwrap(), u64::from(ROWS));
}

#[test]
fn another_source_blocks_the_job() {
    let dir = tempfile::tempdir().unwrap();
    let a_path = fixture(dir.path(), "a.sqlite3", &rows(1..=3));
    let b_path = fixture(dir.path(), "b.sqlite3", &rows(4..=7));
    let (mut store, source) = mem();
    let engine = engine();
    let stop = AtomicBool::new(false);
    let a = adapter(&a_path);
    let id = create(&mut store, &a);
    let mut b = adapter(&b_path);
    let r = block_on(run(&mut store, id, &mut b, &opts(source, &engine, &stop))).unwrap();
    assert_eq!(r.ended, Ended::Blocked(Reason::SourceChanged));
    let j = job(&store, id);
    assert_eq!(
        (j.control, j.reason),
        (Control::Blocked, Some(Reason::SourceChanged))
    );
    assert_eq!(store.count().unwrap(), 0, "nothing was read");
}

#[test]
fn an_import_never_overwrites_a_verified_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut source_rows = rows(1..=2);
    source_rows[0].name = Value::Text("Imported name".into());
    let path = fixture(dir.path(), "a.sqlite3", &source_rows);
    let (mut store, source) = mem();
    // The crawler fetched torrent 1 from the network first, verified.
    let info = lodestar_metainfo::Info {
        name: lodestar_metainfo::Text {
            raw: b"Network name".to_vec(),
            encoding: lodestar_metainfo::TextEncoding::UTF8,
        },
        ..magnetico::TorrentRecord {
            hash: hash(1),
            name: Vec::new(),
            size: 7,
            source_at: None,
            files: Vec::new(),
            completeness: Completeness::ReportedComplete,
            repair: 0,
            files_dropped: 0,
        }
        .info()
    };
    let p = store.preparer().prepare(&info, None).unwrap();
    let dht = SourceId::new(0).unwrap();
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &p,
                discovered_at: NOW - 10,
                metadata_at: NOW - 10,
                extra_flags: 0,
                source: dht,
                verified: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
    let engine = engine();
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    assert_eq!((r.counters.merged, r.counters.new), (1, 1));
    let tid = store
        .find(&lodestar_metainfo::InfoHash(hash(1)))
        .unwrap()
        .unwrap();
    let row = store.torrent(tid).unwrap().unwrap();
    assert_eq!(row.name, "Network name");
    assert_eq!(row.flags & flags::IMPORTED, 0);
    assert_eq!(row.discovered_at, NOW - 10);
    let q = store.import_quality(tid).unwrap().unwrap();
    assert_eq!(q.verification, Verification::Verified);
    assert_eq!(
        store.import_job_members(id, 0, 10).unwrap()[0],
        (tid, false),
        "provenance only"
    );
}

#[test]
fn a_pilot_can_be_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "a.sqlite3", &rows(1..=ROWS));
    let (mut store, source) = mem();
    let engine = engine();
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let o = Options {
        limit: Some(1),
        ..opts(source, &engine, &stop)
    };
    let r = block_on(run(&mut store, id, &mut a, &o)).unwrap();
    assert_eq!((r.ended, store.count().unwrap()), (Ended::Paused, 500));
    let j = job(&store, id);
    store.cancel_import_job(id, j.revision, NOW).unwrap();
    let mut removed = Removed::default();
    while !removed.done {
        removed.add(store.remove_import_job_records(id, 200).unwrap());
    }
    assert_eq!(removed.torrents, 500);
    assert_eq!(store.count().unwrap(), 0);
}

fn named(seed: u32, name: &str) -> TorrentRow {
    TorrentRow {
        name: Value::Text(name.into()),
        ..TorrentRow::good(seed, &[("d/a", 3)])
    }
}

/// Your rules judge each record's name, as at ingest: a drop leaves a
/// tombstone, a quarantine a sealed name, a flag a mark, a shadow rule a
/// logged hit only; a candidate is judged by its name too.
#[test]
fn rules_judge_names_and_candidates_as_at_ingest() {
    use lodestar_filter::{Action, Sealer};
    let dir = tempfile::tempdir().unwrap();
    let mut nameless_size = named(6, "dropme candidate");
    nameless_size.total_size = Value::Integer(0);
    let path = fixture_in(
        dir.path(),
        "a.sqlite3",
        Layout::Lax,
        &[
            named(1, "alpha dropme"),
            named(2, "beta quarantineme"),
            named(3, "gamma flagme"),
            named(4, "delta shadowme"),
            named(5, "epsilon"),
            nameless_size,
            named(7, "zeta hideme"),
        ],
    );
    let (mut store, source) = mem();
    for (word, action, shadow) in [
        ("dropme", Action::Drop, None),
        ("quarantineme", Action::Quarantine, None),
        ("flagme", Action::Flag, None),
        ("hideme", Action::Hide, None),
        ("shadowme", Action::Drop, Some(NOW + 3_600)),
    ] {
        store.add_rule(word, action.code(), shadow, None).unwrap();
    }
    let mut engine = engine();
    assert_eq!(
        engine.load_rules(&store.rule_set().unwrap()),
        Vec::<String>::new()
    );
    let sealer = Sealer::new(&[7; 32]);
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let mut o = opts(source, &engine, &stop);
    o.filter.sealer = Some(&sealer);
    let r = block_on(run(&mut store, id, &mut a, &o)).unwrap();
    let c = r.counters;
    assert_eq!(
        (c.read, c.new, c.filtered, c.quarantined, c.candidates),
        (7, 4, 2, 1, 0),
        "{c:?}"
    );
    let stored = |seed| {
        store
            .find(&lodestar_metainfo::InfoHash(hash(seed)))
            .unwrap()
    };
    assert!(stored(1).is_none() && stored(2).is_none() && stored(6).is_none());
    let tombstoned: Vec<[u8; 20]> = store
        .tombstones(10)
        .unwrap()
        .iter()
        .map(|t| t.hash)
        .collect();
    assert!(tombstoned.contains(&hash(1)) && tombstoned.contains(&hash(6)));
    let q = store.quarantined(10).unwrap();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].hash, hash(2));
    assert_eq!(
        sealer.open(q[0].sealed.as_deref().unwrap()).unwrap(),
        "beta quarantineme"
    );
    let flagged = store.torrent(stored(3).unwrap()).unwrap().unwrap();
    assert_ne!(flagged.flags & flags::FLAGGED, 0);
    // An import's marks come from rules the re-judge of stored torrents
    // judges again, so none is kept from commit: the re-judge sets them.
    let hidden = store.torrent(stored(7).unwrap()).unwrap().unwrap();
    assert_ne!(hidden.flags & flags::HIDDEN, 0);
    for t in [&flagged, &hidden] {
        assert_eq!(t.flags & flags::MARKS_KEPT, 0, "{:#x}", t.flags);
    }
    let shadowed = store.torrent(stored(4).unwrap()).unwrap().unwrap();
    assert_eq!(
        shadowed.flags & (flags::FLAGGED | flags::HIDDEN),
        0,
        "shadow only logs"
    );
    let hits = store.filter_hits(0).unwrap();
    let shadow_hit = hits.iter().find(|h| h.hash == hash(4)).unwrap();
    assert_ne!(shadow_hit.action & lodestar_store::SHADOW, 0);
    assert!(
        hits.iter()
            .any(|h| h.hash == hash(3) && h.action == Action::Flag.code())
    );
    assert!(store.import_quality(stored(5).unwrap()).unwrap().is_some());
}

/// Each record is judged in each of its readings: with no info dict, a
/// name that isn't ASCII is read in each candidate legacy encoding, and a
/// rule that matches only such a reading drops it.
#[test]
fn rules_judge_every_reading() {
    use lodestar_filter::Action;
    let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
    let name = "Caf\u{e9}";
    let read = gbk.decode(name.as_bytes()).into_owned();
    let word = read.trim_start_matches("Caf").to_owned();
    let dir = tempfile::tempdir().unwrap();
    let path = fixture_in(
        dir.path(),
        "a.sqlite3",
        Layout::Lax,
        &[named(1, name), named(2, "Cafe")],
    );
    let (mut store, source) = mem();
    store
        .add_rule(&word, Action::Drop.code(), None, None)
        .unwrap();
    let mut engine = engine();
    assert_eq!(
        engine.load_rules(&store.rule_set().unwrap()),
        Vec::<String>::new()
    );
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let o = opts(source, &engine, &stop);
    let r = block_on(run(&mut store, id, &mut a, &o)).unwrap();
    let c = r.counters;
    assert_eq!((c.read, c.new, c.filtered), (2, 1, 1), "{c:?}");
    let stored = |seed| {
        store
            .find(&lodestar_metainfo::InfoHash(hash(seed)))
            .unwrap()
    };
    assert!(stored(1).is_none() && stored(2).is_some());
}

/// A candidate's name held as bytes that aren't UTF-8 is judged as read in
/// each candidate legacy encoding too: a rule that matches only such a
/// reading drops it.
#[test]
fn candidates_judge_every_reading() {
    use lodestar_filter::Action;
    let dir = tempfile::tempdir().unwrap();
    let mut legacy = named(1, "");
    legacy.name = Value::Blob(b"Caf\xe9".to_vec());
    legacy.total_size = Value::Integer(0);
    let mut plain = named(2, "Caf");
    plain.total_size = Value::Integer(0);
    let path = fixture_in(dir.path(), "a.sqlite3", Layout::Lax, &[legacy, plain]);
    let (mut store, source) = mem();
    store
        .add_rule("caf\u{e9}", Action::Drop.code(), None, None)
        .unwrap();
    let mut engine = engine();
    assert_eq!(
        engine.load_rules(&store.rule_set().unwrap()),
        Vec::<String>::new()
    );
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let o = opts(source, &engine, &stop);
    let r = block_on(run(&mut store, id, &mut a, &o)).unwrap();
    let c = r.counters;
    assert_eq!((c.read, c.filtered, c.candidates), (2, 1, 1), "{c:?}");
    let tombstoned: Vec<[u8; 20]> = store
        .tombstones(10)
        .unwrap()
        .iter()
        .map(|t| t.hash)
        .collect();
    assert_eq!(tombstoned, vec![hash(1)]);
}

/// X-import-rate-1m: the same source imported with one thread and with four
/// leaves the same store. The 1,200 records include, across the batches:
/// - your drop, quarantine and flag rules;
/// - a hash on the floor;
/// - records an always-adult source claims, some of which only the adult
///   reading holds.
///
/// The rows, filter hits, tombstones, quarantine (less its sealed bytes,
/// whose nonces are random), provenance and counters all match.
#[test]
fn one_thread_and_four_import_the_same() {
    use lodestar_filter::{Action, Sealer};
    let dir = tempfile::tempdir().unwrap();
    let rows: Vec<TorrentRow> = (1..=ROWS)
        .map(|i| match i % 50 {
            7 => named(i, &format!("alpha dropme {i}")),
            13 => named(i, &format!("beta quarantineme {i}")),
            21 => named(i, &format!("gamma flagme {i}")),
            33 => named(i, SPREAD),
            _ => TorrentRow::good(i, &[("d/a", i64::from(i)), ("d/b", 4)]),
        })
        .collect();
    let path = fixture(dir.path(), "a.sqlite3", &rows);
    let sealer = Sealer::new(&[7; 32]);
    let import = |threads: usize| {
        let (mut store, source) = mem();
        let (adult, _) = adult_source(&mut store);
        // Every SPREAD record (held only on the adult reading) and a few
        // plain ones are claimed.
        for i in (33..=ROWS).step_by(50).chain([2, 300, 1_150]) {
            claim(&mut store, adult, i);
        }
        for (word, action) in [
            ("dropme", Action::Drop),
            ("quarantineme", Action::Quarantine),
            ("flagme", Action::Flag),
        ] {
            store.add_rule(word, action.code(), None, None).unwrap();
        }
        let mut engine = stand_in();
        assert!(engine.load_rules(&store.rule_set().unwrap()).is_empty());
        engine.core.cs.add_hash(hash(400), Origin::Confirmed);
        let stop = AtomicBool::new(false);
        let mut a = adapter(&path);
        let id = create(&mut store, &a);
        let mut o = opts(source, &engine, &stop);
        o.filter.sealer = Some(&sealer);
        o.threads = threads;
        let r = block_on(run(&mut store, id, &mut a, &o)).unwrap();
        assert_eq!(r.ended, Ended::Exhausted);
        (r.counters, dump(&store))
    };
    let (one, rows_one) = import(1);
    let (four, rows_four) = import(4);
    assert_eq!(one, four);
    assert!(
        one.filtered > 0 && one.quarantined > 0 && one.new > 0,
        "the fixture exercises the filter: {one:?}"
    );
    assert_eq!(rows_one.len(), rows_four.len());
    for (a, b) in rows_one.iter().zip(&rows_four) {
        assert_eq!(a, b);
    }
}

/// Every row an import writes, as text, in a stable order, less the
/// quarantine's sealed bytes.
fn dump(store: &Store) -> Vec<String> {
    let mut out = provenance_rows(store);
    for sql in [
        "SELECT id || '|' || hex(info_hash) || '|' || hex(name) || '|' || size || '|' || flags
             || '|' || coalesce(content_type, '') || '|' || coalesce(junk_score, '')
             || '|' || coalesce(hex(comp), '') || '|' || sources || '|' || discovered_at
         FROM torrents ORDER BY id",
        "SELECT torrent_id || '|' || codec || '|' || coalesce(dict_id, '') || '|' || hex(data)
         FROM torrent_files ORDER BY torrent_id",
        "SELECT torrent_id || '|' || parser_ver || '|' || hex(data) FROM torrent_parsed
         ORDER BY torrent_id",
        "SELECT hex(hash) || '|' || hex(rule) || '|' || action || '|' || at || '|'
             || coalesce(hex(evidence), '')
         FROM filter_hits ORDER BY id",
        "SELECT hex(hash) || '|' || hex(rule) || '|' || at FROM tombstones ORDER BY hash",
        "SELECT hex(hash) || '|' || hex(rule) || '|' || at || '|' || expires_at
             || '|' || (sealed IS NOT NULL)
         FROM quarantine ORDER BY hash",
    ] {
        let mut stmt = store.connection().prepare(sql).unwrap();
        out.extend(
            stmt.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(Result::unwrap),
        );
    }
    out
}

/// Changes made elsewhere between batches: a job paused by another
/// connection commits nothing more, and a source written mid-import
/// blocks the job, each with exactly the committed batches kept.
#[test]
fn changes_between_batches_stop_the_run_truthfully() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "a.sqlite3", &rows(1..=ROWS));
    let db = dir.path().join("lodestar.db");
    let engine = engine();
    let stop = AtomicBool::new(false);

    // Paused by another connection while batch 2 is judged.
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let source = store.register_source(magnetico::ADAPTER, "1", NOW).unwrap();
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let other = db.clone();
    HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(move |at, n| {
            if (at, n) == (Fault::BeforeCommit, 2) {
                let mut s = Store::open(&other, StoreConfig::default()).unwrap();
                let j = s.import_job(id).unwrap().unwrap();
                s.pause_import_job(id, j.revision, NOW).unwrap();
            }
        }))
    });
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop)));
    HOOK.with(|h| *h.borrow_mut() = None);
    let r = r.unwrap();
    assert_eq!(r.ended, Ended::NotRunning(Control::Paused));
    assert_eq!((r.batches, r.counters.read), (1, 500));
    assert_eq!(job(&store, id).seq, 1);
    assert_eq!(store.count().unwrap(), 500);

    // The source is written once this run's first batch is judged, before
    // it commits and before the next batch is read (ahead of the commit):
    // that batch commits, read before the change, and the next read is
    // refused. Blocked, not fed a moving source.
    resume(&mut store, id, &a);
    let src = path.clone();
    HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(move |at, n| {
            if (at, n) == (Fault::BeforeCommit, 1) {
                let mut conn = rusqlite::Connection::open(&src).unwrap();
                crate::magnetico::fixtures::insert(&mut conn, &rows(ROWS + 1..=ROWS + 1));
                conn.close().unwrap();
            }
        }))
    });
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop)));
    HOOK.with(|h| *h.borrow_mut() = None);
    let r = r.unwrap();
    assert!(matches!(r.ended, Ended::Blocked(_)), "{:?}", r.ended);
    assert!(r.refusal.is_some());
    let j = job(&store, id);
    assert_eq!(
        (j.control, j.seq, j.counters.read),
        (Control::Blocked, 2, 1_000)
    );
    assert!(j.counters.conserved());
}

/// X-import-rate-1m: a batch prepared on several threads gives exactly
/// the rows one preparer gives, record for record and in order.
#[test]
fn preparing_on_several_threads_matches_one() {
    let dir = tempfile::tempdir().unwrap();
    let rows: Vec<TorrentRow> = (1..=300u32)
        .map(|i| {
            let files: Vec<(String, i64)> = (0..(i % 7 + 1))
                .map(|f| (format!("d{}/f{f}.bin", i % 5), i64::from(f + 1) * 1000))
                .collect();
            let files: Vec<(&str, i64)> = files.iter().map(|(p, s)| (p.as_str(), *s)).collect();
            TorrentRow::good(i, &files)
        })
        .collect();
    let path = fixture(dir.path(), "p.sqlite3", &rows);
    let mut a = adapter(&path);
    let batch = block_on(a.read(&[], NOW)).unwrap().unwrap();
    assert!(
        batch.records.len() >= MIN_PARALLEL_RECORDS,
        "{}",
        batch.records.len()
    );
    let (store, _) = mem();
    let shown = |v: Vec<Option<(lodestar_metainfo::Info, Result<Prepared, Error>)>>| {
        v.into_iter()
            .map(|r| r.map(|(info, p)| (info.name.raw, p.map_err(|e| e.to_string()))))
            .collect::<Vec<_>>()
    };
    let one = shown(prepare_all(&mut [store.preparer()], &batch.records));
    let mut four: Vec<Preparer> = (0..4).map(|_| store.preparer()).collect();
    let many = shown(prepare_all(&mut four, &batch.records));
    assert_eq!(one.len(), batch.records.len());
    assert_eq!(one, many);
    // Preparers keep no state between batches: the same batch again
    // gives the same rows.
    assert_eq!(shown(prepare_all(&mut four, &batch.records)), many);
}

/// The pilots' pass line (IMP-4b decisions file): 100,000 synthetic
/// Magnetico torrents, three files each, into a file-backed store through
/// the full filter. Run it in release, on its own:
/// `cargo test --release -p lodestar-sources-importers -- --ignored throughput --nocapture`.
#[test]
#[ignore = "a measurement: run in release, see the decisions file"]
fn throughput_on_a_synthetic_100k_source() {
    const N: u32 = 100_000;
    let dir = tempfile::tempdir().unwrap();
    let rows: Vec<TorrentRow> = (1..=N)
        .map(|i| TorrentRow {
            name: Value::Text(format!(
                "Some.Show.S01E{:02}.1080p.WEB.h264-GROUP {i}",
                i % 24
            )),
            ..TorrentRow::good(
                i,
                &[
                    ("Show/ep.mkv", 1_000_000),
                    ("Show/ep.nfo", 900),
                    ("Show/Sample/s.mkv", 50_000),
                ],
            )
        })
        .collect();
    let path = fixture(dir.path(), "a.sqlite3", &rows);
    let source_bytes = std::fs::metadata(&path).unwrap().len();
    let db = dir.path().join("lodestar.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let source = store.register_source(magnetico::ADAPTER, "1", NOW).unwrap();
    let engine = engine();
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    // As the offline CLI runs it.
    store
        .set_bulk_writes(Some(lodestar_store::BULK_CACHE_MIB))
        .unwrap();
    let started = std::time::Instant::now();
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    let secs = started.elapsed().as_secs_f64();
    store.checkpoint().unwrap();
    assert_eq!((r.ended, r.counters.new), (Ended::Exhausted, u64::from(N)));
    let store_bytes = std::fs::metadata(&db).unwrap().len();
    println!(
        "throughput: {N} torrents in {secs:.1} s = {:.0}/s; source {} MiB, store {} MiB = {} B a torrent",
        f64::from(N) / secs,
        source_bytes >> 20,
        store_bytes >> 20,
        store_bytes / u64::from(N)
    );
}

/// The job paused or cancelled elsewhere just as the source ends or is
/// refused: the run reports it as not running, not as a store fault
/// (runner, #253 review).
#[test]
fn a_job_stopped_elsewhere_at_the_end_is_reported_not_running() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine();
    let stop = AtomicBool::new(false);
    for refused in [false, true] {
        let path = fixture(dir.path(), &format!("s{refused}.sqlite3"), &rows_n(600));
        let db = dir.path().join(format!("l{refused}.db"));
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let source = store.register_source(magnetico::ADAPTER, "1", NOW).unwrap();
        let mut a = adapter(&path);
        let id = create(&mut store, &a);
        let (other, src) = (db.clone(), path.clone());
        // After the last batch (no more rows), or after the first one with
        // the source written to before that batch commits, so before the
        // next is read ahead of the commit (refused at the next read).
        let at = if refused { 1 } else { 2 };
        HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |f, n| {
                if refused && (f, n) == (Fault::BeforeCommit, 1) {
                    let mut conn = rusqlite::Connection::open(&src).unwrap();
                    crate::magnetico::fixtures::insert(&mut conn, &rows_n(601)[600..]);
                    conn.close().unwrap();
                }
                if (f, n) == (Fault::AfterCommit, at) {
                    let mut s = Store::open(&other, StoreConfig::default()).unwrap();
                    let j = s.import_job(id).unwrap().unwrap();
                    if refused {
                        s.pause_import_job(id, j.revision, NOW).unwrap();
                    } else {
                        s.cancel_import_job(id, j.revision, NOW).unwrap();
                    }
                }
            }))
        });
        let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop)));
        HOOK.with(|h| *h.borrow_mut() = None);
        let r = r.unwrap();
        let want = if refused {
            Control::Paused
        } else {
            Control::Cancelled
        };
        assert_eq!(r.ended, Ended::NotRunning(want), "refused={refused}");
        assert_eq!(r.refusal.is_some(), refused, "the path taken");
        assert_eq!(r.batches, at);
        assert_eq!(r.counters, job(&store, id).counters);
    }
}

fn rows_n(n: u32) -> Vec<TorrentRow> {
    rows(1..=n)
}

/// A child-role and a sexual stand-in ten words apart: only the Adult-only
/// CS-5a (window 12) catches them, and only on an adult item.
const SPREAD: &str = "Studiox Rolea one two three four five six seven eight nine Lexa";

fn stand_in() -> Engine {
    Engine::new(Core::new(
        Lists {
            sexual: lodestar_filter::TermSet::of(&["lexa"]),
            child_roles: lodestar_filter::TermSet::of(&["rolea"]),
            codes: lodestar_filter::TermSet::of(&["codex"]),
        },
        CsList::default(),
        Switches::default(),
    ))
}

/// An always-adult source ("sukebei") registered in `store`, with its mark
/// set on the connection as the CLI sets it.
fn adult_source(store: &mut Store) -> (SourceId, lodestar_pipeline::source_adult::AdultSources) {
    let s = store.register_source("sukebei", "1", NOW).unwrap();
    let mask = lodestar_pipeline::source_adult::AdultSources(1 << s.get());
    store.set_adult_mark(mask.store_mark());
    (s, mask)
}

/// The always-adult source's claims under `hash(seed)`, as an unverified
/// item.
fn claim(store: &mut Store, source: SourceId, seed: u32) {
    let c = lodestar_store::claims::Claims {
        name: Some(format!("claimed {seed}")),
        ..Default::default()
    };
    let put = store
        .put_unverified(&[lodestar_store::unverified::NewUnverified {
            network: lodestar_store::unverified::Network::Bt,
            key: &hash(seed),
            source,
            private_source: false,
            claims: Some(&c),
            at: NOW,
        }])
        .unwrap();
    assert!(matches!(put[0], lodestar_store::unverified::Put::New(_)));
}

fn adult_code() -> Option<u8> {
    Some(lodestar_classify::ContentType::Adult.code())
}

fn stored(store: &Store, seed: u32) -> Option<(i64, u64, Option<u8>)> {
    let id = store
        .find(&lodestar_metainfo::InfoHash(hash(seed)))
        .unwrap()?;
    let row = store.torrent(id).unwrap().unwrap();
    Some((id, row.sources, store.content_type(id).unwrap()))
}

/// A dump holding a hash only an always-adult source has claimed: the
/// record is stored Adult, with that source's bit, so the backfill keeps
/// it adult; it's judged as adult too, so the Adult-only core holds a name
/// only that reading meets. An unclaimed record isn't affected
/// (X-source-adult-2).
#[test]
fn a_dump_holding_a_hash_an_always_adult_source_claims_is_stored_adult() {
    let dir = tempfile::tempdir().unwrap();
    let rows = [
        named(1, "Garden.Tour.2022.1080p"),
        named(2, SPREAD),
        named(3, SPREAD),
        named(4, "Lake.Walk.2021.1080p"),
    ];
    let path = fixture(dir.path(), "a.sqlite3", &rows);
    let (mut store, source) = mem();
    let (adult, mask) = adult_source(&mut store);
    claim(&mut store, adult, 1);
    claim(&mut store, adult, 2);
    let engine = stand_in();
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    assert_eq!(r.ended, Ended::Exhausted);

    // Claimed: Adult with the source's bit, and not left for the backfill.
    let (t1, sources, class) = stored(&store, 1).expect("stored");
    assert_eq!(class, adult_code());
    assert!(mask.any(sources) && sources & (1 << source.get()) != 0);
    assert!(
        !store
            .unenriched(0, lodestar_classify::ENRICHMENT_VERSION, 10)
            .unwrap()
            .contains(&t1)
    );
    // Claimed, and only the adult reading meets CS-5a: held, as an adult
    // hold (a tombstone when the quarantine ends, §20.9).
    assert!(stored(&store, 2).is_none());
    assert_eq!(r.counters.quarantined, 1);
    assert!(store.adult_hold(&hash(2)).unwrap());
    // Unclaimed: the dump's own classification.
    let (_, sources, class) = stored(&store, 3).expect("unclaimed is stored");
    assert!(!mask.any(sources));
    assert_ne!(class, adult_code());
    assert_ne!(stored(&store, 4).unwrap().2, adult_code());

    // The backfill keeps it adult.
    let filter = lodestar_filter::Handle::new(stand_in());
    let ctx = lodestar_pipeline::enrich::Backfill {
        filter: Some(&filter),
        adult: mask,
        ..Default::default()
    };
    store.mark_unenriched(&[t1]).unwrap();
    while lodestar_pipeline::enrich::enrich_stored_with(&mut store, 0, 10, &ctx)
        .unwrap()
        .is_some()
    {}
    assert_eq!(stored(&store, 1).unwrap().2, adult_code());
}

/// The importer refuses a record whose hash is held already before it
/// judges it, so the hold stays as it was, an adult one here, whatever a
/// rule of yours says of the record.
#[test]
fn a_later_dump_leaves_a_held_hash_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, source) = mem();
    let (adult, _) = adult_source(&mut store);
    claim(&mut store, adult, 1);
    let mut yours = stand_in();
    yours.load_rules(&lodestar_store::RuleSet {
        rules: vec![lodestar_store::RuleRow {
            id: 1,
            query: "studiox".into(),
            action: lodestar_filter::Action::Quarantine.code(),
            enabled: true,
            shadow_until: None,
            unless_query: None,
        }],
        ..Default::default()
    });
    let stop = AtomicBool::new(false);
    let rows = [named(1, SPREAD), named(2, SPREAD)];
    for (n, engine) in [stand_in(), yours].iter().enumerate() {
        let path = fixture(dir.path(), &format!("{n}.sqlite3"), &rows[..=n]);
        let mut a = adapter(&path);
        let id = create(&mut store, &a);
        let r = block_on(run(&mut store, id, &mut a, &opts(source, engine, &stop))).unwrap();
        assert_eq!(r.ended, Ended::Exhausted);
        assert!(store.adult_hold(&hash(1)).unwrap(), "{n}");
    }
    // The later dump's own record is held by your rule alone.
    assert_eq!(store.held_among(&[hash(2)]).unwrap(), [true]);
    assert!(!store.adult_hold(&hash(2)).unwrap());
}

/// The claim lands between the driver's read and the commit (another
/// connection, mid-run): the driver judged the record plain, but the
/// commit's own transaction gives the row the source's bit and marks it
/// for the backfill, which then classifies it Adult. Nothing between the
/// two steps can leave it un-adult with no retry.
#[test]
fn a_claim_landing_before_the_commit_is_marked_and_the_backfill_makes_it_adult() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(
        dir.path(),
        "a.sqlite3",
        &[named(1, "Garden.Tour.2022.1080p")],
    );
    let db = dir.path().join("lodestar.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let source = store.register_source(magnetico::ADAPTER, "1", NOW).unwrap();
    let (adult, mask) = adult_source(&mut store);
    let engine = engine();
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let other = db.clone();
    HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(move |at, n| {
            if (at, n) == (Fault::BeforeCommit, 1) {
                let mut s = Store::open(&other, StoreConfig::default()).unwrap();
                claim(&mut s, adult, 1);
            }
        }))
    });
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop)));
    HOOK.with(|h| *h.borrow_mut() = None);
    assert_eq!(r.unwrap().ended, Ended::Exhausted);

    // Stored as the driver judged it, with the bit and the retry mark.
    let (t, sources, class) = stored(&store, 1).expect("stored");
    assert_ne!(class, adult_code());
    assert!(mask.any(sources));
    assert!(
        store
            .unenriched(0, lodestar_classify::ENRICHMENT_VERSION, 10)
            .unwrap()
            .contains(&t)
    );

    // The backfill (after a restart, say) finds the mark.
    let filter = lodestar_filter::Handle::new(engine);
    let ctx = lodestar_pipeline::enrich::Backfill {
        filter: Some(&filter),
        adult: mask,
        ..Default::default()
    };
    while lodestar_pipeline::enrich::enrich_stored_with(&mut store, 0, 10, &ctx)
        .unwrap()
        .is_some()
    {}
    assert_eq!(stored(&store, 1).unwrap().2, adult_code());
    assert!(
        !store
            .unenriched(0, lodestar_classify::ENRICHMENT_VERSION, 10)
            .unwrap()
            .contains(&t)
    );
}

/// An exception by payload on complete and partial records.
#[test]
fn exception_scope_on_import() {
    use lodestar_filter::{Action, Exception, Match, RuleRef};
    let dir = tempfile::tempdir().unwrap();
    let files: &[(&str, i64)] = &[("d/f0", 100_001), ("d/f1", 200_003)];
    let name = |r: TorrentRow| TorrentRow {
        name: Value::Text("alpha beta".to_owned()),
        ..r
    };
    let complete = name(TorrentRow::good(1, files));
    let partial = TorrentRow {
        total_size: Value::Integer(300_011),
        ..name(TorrentRow::good(2, files))
    };
    let path = fixture(dir.path(), "a.sqlite3", &[complete, partial]);
    let infos: Vec<lodestar_classify::FileInfo> = files
        .iter()
        .map(|(p, s)| lodestar_classify::FileInfo::new(vec![(*p).to_owned()], *s as u64))
        .collect();
    let sig = lodestar_filter::payload_sig(&infos).unwrap();
    assert!(sig.specific);
    let mut engine = stand_in();
    engine.load_rules(&lodestar_store::RuleSet {
        rules: vec![lodestar_store::RuleRow {
            id: 1,
            query: "alpha".into(),
            action: Action::Quarantine.code(),
            enabled: true,
            shadow_until: None,
            unless_query: None,
        }],
        ..Default::default()
    });
    engine.exceptions.push(Exception {
        id: 1,
        rule: RuleRef::User(1),
        what: Match::Payload(sig.sig),
    });
    let (mut store, source) = mem();
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    assert_eq!(r.ended, Ended::Exhausted);
    assert!(stored(&store, 1).is_some(), "complete: released");
    assert!(stored(&store, 2).is_none(), "partial: held");
}

#[test]
fn no_room_blocks_the_next_batch_with_nothing_committed() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "a.sqlite3", &rows(1..=ROWS));
    let (mut store, source) = mem();
    let engine = engine();
    let stop = AtomicBool::new(false);
    let mut a = adapter(&path);
    let id = create(&mut store, &a);
    // Room for one batch, then none.
    let left = std::cell::Cell::new(1u32);
    let room = || {
        let n = left.get();
        left.set(n.saturating_sub(1));
        n > 0
    };
    let o = Options {
        room: Some(&room),
        ..opts(source, &engine, &stop)
    };
    let r = block_on(run(&mut store, id, &mut a, &o)).unwrap();
    assert_eq!((r.ended, r.batches), (Ended::Blocked(Reason::NoSpace), 1));
    let j = job(&store, id);
    assert_eq!(
        (j.control, j.reason, j.seq),
        (Control::Blocked, Some(Reason::NoSpace), 1)
    );
    assert_eq!(store.count().unwrap(), 500);
    assert_eq!(j.counters.read, 500);
    assert!(j.counters.conserved());

    // With room again, the job resumes from its cursor and finishes.
    resume(&mut store, id, &a);
    let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
    assert_eq!(r.ended, Ended::Exhausted);
    assert_eq!(store.count().unwrap(), u64::from(ROWS));
}

#[test]
fn a_batch_must_move_the_cursor() {
    let batch = |position: &[u8]| SourceBatch {
        records: Vec::new(),
        position: position.to_vec(),
        source_bytes: 0,
        findings: Vec::new(),
    };
    let refused = advances(b"\x01ab", Some(batch(b"\x01ab"))).err().unwrap();
    assert_eq!(
        (refused.label, refused.job_reason),
        ("unexpected_reply", None)
    );
    assert!(
        advances(b"\x01ab", Some(batch(b"\x01ac")))
            .unwrap()
            .is_some()
    );
    assert!(advances(b"", Some(batch(b"\x01"))).unwrap().is_some());
    assert!(advances(b"\x01ab", None).unwrap().is_none());
}

/// X-import-throughput: each batch is read, prepared and judged while the
/// one before it commits. Two legs, the second merging into the first,
/// through your drop, quarantine and flag rules (with a sealer), a floor
/// hash, candidates and invalid records, leave the same rows, file trees,
/// enrichment, filter hits, tombstones, quarantine (less the sealed bytes,
/// whose nonces are random), provenance, counters and cursors whether
/// batches are read ahead or one at a time.
#[test]
fn reading_ahead_imports_the_same_as_one_batch_at_a_time() {
    use lodestar_filter::{Action, Sealer};
    let dir = tempfile::tempdir().unwrap();
    let row = |i: u32, leg: u32| match i % 50 {
        7 => named(i, &format!("alpha dropme {i}")),
        13 => named(i, &format!("beta quarantineme {i}")),
        21 => named(i, &format!("gamma flagme {i}")),
        // A held name over a row the first leg stored.
        27 if leg == 2 => named(i, &format!("delta dropme {i}")),
        // A candidate (no name) and an invalid record (a bad hash).
        31 => TorrentRow {
            name: Value::Text(String::new()),
            ..TorrentRow::good(i, &[("d/a", 3)])
        },
        43 => TorrentRow {
            info_hash: Value::Blob(i.to_be_bytes().to_vec()),
            ..TorrentRow::good(i, &[("d/a", 3)])
        },
        _ => TorrentRow::good(i, &[("d/a", i64::from(i)), ("d/b", i64::from(leg))]),
    };
    let first = fixture(
        dir.path(),
        "a.sqlite3",
        &(1..=ROWS).map(|i| row(i, 1)).collect::<Vec<_>>(),
    );
    let second = fixture(
        dir.path(),
        "b.sqlite3",
        &(ROWS / 2..=ROWS * 3 / 2)
            .map(|i| row(i, 2))
            .collect::<Vec<_>>(),
    );
    let sealer = Sealer::new(&[7; 32]);
    let import = |ahead: bool, adult: bool| {
        READ_AHEAD.with(|r| r.set(ahead));
        STAGED_AHEAD.with(|c| c.set(0));
        let (mut store, source) = mem();
        if adult {
            // Set, though it claims nothing: judging reads the store.
            adult_source(&mut store);
        }
        for (word, action) in [
            ("dropme", Action::Drop),
            ("quarantineme", Action::Quarantine),
            ("flagme", Action::Flag),
        ] {
            store.add_rule(word, action.code(), None, None).unwrap();
        }
        let mut engine = stand_in();
        assert!(engine.load_rules(&store.rule_set().unwrap()).is_empty());
        engine.core.cs.add_hash(hash(400), Origin::Confirmed);
        let stop = AtomicBool::new(false);
        let mut out = Vec::new();
        for path in [&first, &second] {
            let mut a = adapter(path);
            let id = create(&mut store, &a);
            let mut o = opts(source, &engine, &stop);
            o.filter.sealer = Some(&sealer);
            let r = block_on(run(&mut store, id, &mut a, &o)).unwrap();
            assert_eq!(r.ended, Ended::Exhausted);
            let j = job(&store, id);
            out.push((r.batches, r.findings, j.counters, j.seq, j.position));
        }
        READ_AHEAD.with(|r| r.set(true));
        (out, dump(&store), STAGED_AHEAD.with(std::cell::Cell::get))
    };
    let (one, rows_one, staged_one) = import(false, false);
    let (ahead, rows_ahead, staged_ahead) = import(true, false);
    let (adult, rows_adult, staged_adult) = import(true, true);
    // Three batches a leg: the second and third of each are read ahead.
    assert_eq!((staged_one, staged_ahead, staged_adult), (0, 4, 0));
    let c = &one[1].2;
    assert!(
        one[0].2.filtered > 0
            && one[0].2.quarantined > 0
            && c.new > 0
            && c.merged > 0
            && c.filtered > 0
            && c.candidates > 0
            && c.invalid > 0,
        "the fixture exercises the filter and the merge: {one:?}"
    );
    assert_eq!(one, ahead);
    assert_eq!(one, adult);
    assert_eq!(rows_one.len(), rows_ahead.len());
    for (a, b) in rows_one.iter().zip(&rows_ahead) {
        assert_eq!(a, b);
    }
    assert_eq!(rows_one, rows_adult);
}

/// X-import-throughput: a batch is read before the one ahead of it
/// commits, so a source written while a batch commits is refused one read
/// later: the batch read before the change commits too, and no batch read
/// after it does. One batch at a time, the batch after the change isn't
/// committed.
#[test]
fn a_source_written_mid_commit_is_refused_at_the_read_after_the_batch_ahead() {
    let dir = tempfile::tempdir().unwrap();
    for ahead in [true, false] {
        let path = fixture(dir.path(), &format!("s{ahead}.sqlite3"), &rows(1..=ROWS));
        let (mut store, source) = mem();
        let engine = engine();
        let stop = AtomicBool::new(false);
        let mut a = adapter(&path);
        let id = create(&mut store, &a);
        let src = path.clone();
        HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |at, n| {
                if (at, n) == (Fault::AfterCommit, 1) {
                    let mut conn = rusqlite::Connection::open(&src).unwrap();
                    crate::magnetico::fixtures::insert(&mut conn, &rows(ROWS + 1..=ROWS + 1));
                    conn.close().unwrap();
                }
            }))
        });
        READ_AHEAD.with(|r| r.set(ahead));
        let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop)));
        READ_AHEAD.with(|r| r.set(true));
        HOOK.with(|h| *h.borrow_mut() = None);
        let r = r.unwrap();
        assert!(matches!(r.ended, Ended::Blocked(_)), "{:?}", r.ended);
        assert!(r.refusal.is_some());
        let committed = if ahead { 2 } else { 1 };
        let j = job(&store, id);
        assert_eq!(
            (j.control, j.seq, j.counters.read, store.count().unwrap()),
            (
                Control::Blocked,
                committed,
                committed * 500,
                committed * 500
            ),
            "read ahead: {ahead}"
        );
        assert!(j.counters.conserved());
    }
}

/// An entry of yours in the second dump's engine that reads the junk score.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Entry {
    /// A rule that drops junk.
    Drop,
    /// An Is adult classification rule.
    Adult,
    /// Both.
    DropAdult,
    /// The classification rule, and a rule that drops the name, junk or
    /// not.
    NameAdult,
    /// The classification rule, and an exception to a list that has it.
    ListAdult,
    /// An exception, by query and by scope.
    Query,
    Scope,
}

/// One film, junk by its size, imported by two dumps in turn: the second
/// under an engine that drops junk and reads [`SPREAD`] as the Adult-only
/// core does. `own` is your correction of what the first stored, set
/// `before` the second run or right before its commit.
fn imported_twice(
    name: &str,
    own: Option<lodestar_store::ClassCorrection>,
    before: bool,
    entry: Entry,
) -> (Store, bool) {
    imported_over(name, own, before, entry, |_| {})
}

/// [`imported_twice`], with `then` run on the store after the first dump.
fn imported_over(
    name: &str,
    own: Option<lodestar_store::ClassCorrection>,
    before: bool,
    entry: Entry,
    then: impl Fn(&Store),
) -> (Store, bool) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let source = store.register_source(magnetico::ADAPTER, "1", NOW).unwrap();
    let row = TorrentRow {
        name: Value::Text(name.to_owned()),
        ..TorrentRow::good(1, &[("Garden.Tour.2022.1080p.mkv", 5 << 20)])
    };
    // The second dump holds more, so it's another source, and more than a
    // batch, so one is read ahead.
    let mut more = rows(1..=ROWS);
    more[0] = row;
    let mut strict = stand_in();
    let exception = |kind, value: &str, scope: Option<&str>| lodestar_store::OverrideRow {
        id: 1,
        kind,
        value: value.as_bytes().to_vec(),
        strength: 0,
        scope: scope.map(Into::into),
        created_at: 0,
        expires_at: None,
        shadow_until: None,
        hits: 0,
    };
    let mut set = lodestar_store::RuleSet::default();
    if [
        Entry::Adult,
        Entry::DropAdult,
        Entry::NameAdult,
        Entry::ListAdult,
    ]
    .contains(&entry)
    {
        strict.load_class_rules(&[(1, "junk:>0".into(), true)]);
    }
    match entry {
        Entry::Adult => {}
        Entry::ListAdult => {
            strict.lists = vec![lodestar_filter::ListLayer {
                id: 7,
                action: lodestar_filter::Action::Drop,
                hashes: std::sync::Arc::new([hash(1)].into_iter().collect()),
            }];
            set.exceptions.push(lodestar_store::ExceptionRow {
                id: 1,
                rule: "L-7".into(),
                kind: lodestar_filter::load::KIND_QUERY,
                value: b"junk:<1".to_vec(),
            });
        }
        Entry::Drop | Entry::DropAdult | Entry::NameAdult => {
            set.rules.push(lodestar_store::RuleRow {
                id: 1,
                query: if entry == Entry::NameAdult {
                    "studiox"
                } else {
                    "junk:>0"
                }
                .into(),
                action: lodestar_filter::Action::Drop.code(),
                enabled: true,
                shadow_until: None,
                unless_query: None,
            })
        }
        Entry::Query => set.overrides.push(exception(
            lodestar_filter::load::KIND_QUERY,
            "junk:<1",
            None,
        )),
        Entry::Scope => set.overrides.push(exception(
            lodestar_filter::load::KIND_KEYWORD,
            "lexa",
            Some("junk:<1"),
        )),
    }
    let notes = strict.load_rules(&set);
    assert!(notes.is_empty(), "{notes:?}");
    let stop = AtomicBool::new(false);
    let mut torrent = None;
    for (n, engine) in [stand_in(), strict].iter().enumerate() {
        // The first dump has a name nothing holds.
        let first = if entry == Entry::Drop {
            name
        } else {
            "Garden Tour"
        };
        more[0].name = Value::Text(if n == 0 { first } else { name }.to_owned());
        let path = fixture(
            dir.path(),
            &format!("{n}.sqlite3"),
            &more[..if n == 0 { 1 } else { more.len() }],
        );
        let mut a = adapter(&path);
        let id = create(&mut store, &a);
        if let (Some(t), Some(own)) = (torrent, own) {
            if before {
                assert!(store.set_correction(t, own).unwrap());
            } else {
                let other = db.clone();
                let mut set = false;
                HOOK.with(|h| {
                    *h.borrow_mut() = Some(Box::new(move |at, _| {
                        if at == Fault::BeforeCommit && !std::mem::replace(&mut set, true) {
                            let mut s = Store::open(&other, StoreConfig::default()).unwrap();
                            assert!(s.set_correction(t, own).unwrap());
                        }
                    }))
                });
            }
        }
        let r = block_on(run(&mut store, id, &mut a, &opts(source, engine, &stop)));
        HOOK.with(|h| *h.borrow_mut() = None);
        let r = r.unwrap();
        assert_eq!(r.ended, Ended::Exhausted);
        assert!(r.counters.conserved());
        assert_eq!(r.records, if n == 0 { 1 } else { u64::from(ROWS) });
        torrent = torrent.or_else(|| store.find(&lodestar_metainfo::InfoHash(hash(1))).unwrap());
        assert!(torrent.is_some());
        if n == 0 {
            then(&store);
        }
    }
    let last = lodestar_metainfo::InfoHash(hash(ROWS));
    assert!(store.find(&last).unwrap().is_some(), "every batch is in");
    let kept = store.torrent(torrent.unwrap()).unwrap().is_some();
    assert_eq!(store.held_among(&[hash(1)]).unwrap(), [!kept]);
    (store, kept)
}

/// An import over a torrent you corrected is judged with your correction,
/// also one set right before its commit.
#[test]
fn an_import_follows_your_correction() {
    let not_junk = lodestar_store::ClassCorrection {
        adult: None,
        not_junk: true,
    };
    let is_adult = lodestar_store::ClassCorrection {
        adult: Some(true),
        not_junk: true,
    };
    let not_adult = lodestar_store::ClassCorrection {
        adult: Some(false),
        not_junk: false,
    };
    for before in [true, false] {
        for (name, own, kept) in [
            ("Garden Tour", None, false),
            ("Garden Tour", Some(not_junk), true),
            ("Garden Tour", Some(not_adult), false),
            (SPREAD, Some(not_junk), true),
            (SPREAD, Some(is_adult), false),
        ] {
            let (store, got) = imported_twice(name, own, before, Entry::Drop);
            assert_eq!(got, kept, "{name} {own:?} {before}");
            let adult = store.adult_hold(&hash(1)).unwrap();
            assert_eq!(adult, own == Some(is_adult), "{name} {own:?} {before}");
        }
    }
}

/// The child-safety core's hold on an import stands with your correction of
/// the torrent it's over.
#[test]
fn the_cores_hold_on_an_import_stands_with_your_correction() {
    let not_junk = lodestar_store::ClassCorrection {
        adult: None,
        not_junk: true,
    };
    for before in [true, false] {
        for (entry, name) in [
            (Entry::Adult, SPREAD),
            (Entry::DropAdult, SPREAD),
            (Entry::ListAdult, SPREAD),
            (Entry::Query, "Rolea Lexa"),
            (Entry::Scope, "Rolea Lexa"),
        ] {
            for own in [None, Some(not_junk)] {
                let (store, kept) = imported_twice(name, own, before, entry);
                let what = format!("{entry:?} {own:?} {before}");
                assert!(!kept, "{what}");
                let quarantined = store.quarantined(10).unwrap();
                assert!(
                    quarantined.iter().all(|q| q.listed == Some(true)),
                    "{what}: an import's record"
                );
                let adult = store.adult_hold(&hash(1)).unwrap();
                let beneath = [Entry::DropAdult, Entry::ListAdult].contains(&entry);
                let named = entry == Entry::Adult || (beneath && own.is_some());
                assert_eq!(adult, named, "{what}");
                // A drop with nothing of yours beneath it holds no name.
                assert_eq!(quarantined.is_empty(), beneath && own.is_none(), "{what}");
            }
        }
    }
}

/// A rule of yours that drops a record with your correction too keeps its
/// place over the core's quarantine beneath it: the hold never ends.
#[test]
fn a_drop_with_your_correction_stands_over_the_cores_quarantine() {
    let not_junk = lodestar_store::ClassCorrection {
        adult: None,
        not_junk: true,
    };
    for before in [true, false] {
        for own in [None, Some(not_junk)] {
            let (store, kept) = imported_twice(SPREAD, own, before, Entry::NameAdult);
            let n =
                |sql: &str| -> i64 { store.connection().query_row(sql, [], |r| r.get(0)).unwrap() };
            assert!(!kept, "{own:?} {before}");
            let dropped = "SELECT count(*) FROM tombstones WHERE rule = 'U-1'";
            assert_eq!(n(dropped), 1, "{own:?} {before}");
            assert_eq!(n("SELECT count(*) FROM quarantine"), 0, "{own:?} {before}");
        }
    }
}

/// A core hold beneath a rule of yours covers the hash paired with the
/// record's, whether only your Is adult makes it or it's made only without
/// your correction.
#[test]
fn a_core_hold_beneath_a_rule_counts_with_your_correction_or_without() {
    let other = [0x5a; 20];
    let own = |adult, not_junk| lodestar_store::ClassCorrection { adult, not_junk };
    for (own, entry, kept) in [
        (own(Some(true), false), Entry::Drop, false),
        (own(None, true), Entry::NameAdult, false),
        (own(Some(false), false), Entry::Drop, true),
    ] {
        let (store, _) = imported_over(SPREAD, Some(own), true, entry, |s| {
            let c = s.connection();
            c.execute(
                "INSERT INTO swarm_pair_keys (k, sealed)
                 VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))",
                [&hash(1)[..], &other[..]],
            )
            .unwrap();
            // Fetched: its details are verified.
            c.execute(
                "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at,
                     last_seen_at)
                 VALUES (1000000, ?1, 'x', 1, 1, 1, 1, 1, 0, 0, 0, 0)",
                [&other[..]],
            )
            .unwrap();
        });
        let found = store.find(&lodestar_metainfo::InfoHash(other)).unwrap();
        assert_eq!(found.is_some(), kept, "{own:?} {entry:?}");
    }
}

/// Core holds rank as the filter ranks them.
#[test]
fn core_holds_rank_as_the_filter_ranks_them() {
    let by = |rule: &str, held, adult_hold| {
        let action = match held {
            Held::Tombstone => lodestar_filter::Action::Drop,
            Held::Quarantine => lodestar_filter::Action::Quarantine,
        };
        let hit = Hit {
            rule: rule.into(),
            action: action.code(),
            held: Some(held),
            sealed: None,
            evidence: Vec::new(),
            adult_hold,
        };
        Judged {
            hits: vec![hit],
            ..Judged::default()
        }
        .core_hold()
    };
    let ranks = [
        by("U-1", Held::Tombstone, false),
        by("CS-4a", Held::Quarantine, false),
        by("CS-5a", Held::Quarantine, false),
        by("CS-5a", Held::Quarantine, true),
        by("CS-0a", Held::Quarantine, false),
        by("CS-1a", Held::Tombstone, false),
    ];
    assert!(ranks[0].is_none());
    assert!(ranks.is_sorted_by(|a, b| a < b), "{ranks:?}");
}

/// A later dump that lists a torrent you corrected with no file list, under
/// a name a rule of yours drops, leaves it stored; one the child-safety
/// core holds takes it.
#[test]
fn a_record_without_files_leaves_a_corrected_torrent() {
    const NEAR: &str = "rolea lexa";
    let not_junk = lodestar_store::ClassCorrection {
        adult: None,
        not_junk: true,
    };
    let beneath = format!("dropme {SPREAD}");
    for (name, own, adult, kept) in [
        ("dropme", None, false, false),
        ("dropme", Some(not_junk), false, true),
        (NEAR, Some(not_junk), false, false),
        // The rule is what's named, over a core hold.
        (&beneath, Some(not_junk), false, true),
        (&beneath, Some(not_junk), true, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, source) = mem();
        let mut engine = stand_in();
        engine.load_rules(&lodestar_store::RuleSet {
            rules: vec![lodestar_store::RuleRow {
                id: 1,
                query: "dropme".into(),
                action: lodestar_filter::Action::Drop.code(),
                enabled: true,
                shadow_until: None,
                unless_query: None,
            }],
            ..Default::default()
        });
        if adult {
            engine.load_class_rules(&[(1, "studiox".into(), true)]);
        }
        let stop = AtomicBool::new(false);
        let mut later = named(1, name);
        later.total_size = Value::Integer(0);
        // The later dump holds one more, so it's another source.
        let dumps = [
            vec![named(1, "Garden Tour")],
            vec![later, named(2, "Another")],
        ];
        for (n, rows) in dumps.iter().enumerate() {
            let path = fixture(dir.path(), &format!("{n}.sqlite3"), rows);
            let mut a = adapter(&path);
            let id = create(&mut store, &a);
            let r = block_on(run(&mut store, id, &mut a, &opts(source, &engine, &stop))).unwrap();
            assert!(r.ended == Ended::Exhausted && r.counters.conserved());
            if let (0, Some(own)) = (n, own) {
                let t = store.find(&lodestar_metainfo::InfoHash(hash(1))).unwrap();
                assert!(store.set_correction(t.unwrap(), own).unwrap());
            }
        }
        let found = store.find(&lodestar_metainfo::InfoHash(hash(1))).unwrap();
        assert_eq!(found.is_some(), kept, "{name} {own:?}");
        assert_eq!(store.held_among(&[hash(1)]).unwrap(), [!kept], "{name}");
    }
}
