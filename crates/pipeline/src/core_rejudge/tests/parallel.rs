//! X-rejudge-parallel: the first two phases read and judged by the pool's
//! readers ([`Prefetch`]) write what the serial pass writes, in id order,
//! whatever order the readers finish in. A stand-in judge holds every
//! torrent with `bad` in its name, so what a batch holds turns on the name
//! it read.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lodestar_classify::FileInfo;
use lodestar_filter::reclassify::Stored;
use lodestar_filter::{
    CORE_VERSION, Core, CsList, Decision, Engine, Handle, Lists, Sealer, Switches, TermSet,
};
use lodestar_store::{CORE_GATE_AFTER_KEY, CORE_GATE_KEY, Error, Store, StoreConfig, TorrentRow};

use super::{UNREACHED, add};
use crate::core_rejudge::{
    CoreRejudged, Judge, Prefetch, READER_KEY, STALLS_KEY, Setup, rejudge_in, rejudge_with,
};
use crate::enrich::Backfill;
use crate::readings::Other;

/// The writer's batch in these tests, and a chunk of two of them.
const LIMIT: usize = 40;
const CHUNK: usize = 80;
const QUARANTINE: i64 = 30 * 86_400;
/// How long a test waits on the pool before it fails.
const DEADLINE: Duration = Duration::from_secs(20);

fn judge(
    row: &TorrentRow,
    _: &[FileInfo],
    _: &Other<'_>,
    _: &Stored<'_>,
    e: &Engine,
    _: i64,
) -> Option<(Decision, bool)> {
    row.name.contains("bad").then(|| (e.unjudgeable(), false))
}

fn filter() -> Arc<Handle> {
    Arc::new(Handle::new(Engine::new(Core::new(
        Lists {
            sexual: TermSet::of(&["lexa"]),
            child_roles: TermSet::of(&["rolea"]),
            codes: TermSet::of(&["codex"]),
        },
        CsList::default(),
        Switches::default(),
    ))))
}

/// A stored store on disk, so readers can open it.
struct Fixture {
    path: PathBuf,
    store: Store,
    ids: Vec<i64>,
    hashes: Vec<[u8; 20]>,
    /// Last: the store closes before its folder goes (Windows).
    _dir: tempfile::TempDir,
}

/// `n` torrents: every seventh named `bad`, every other one long (judged
/// in the first phase), and those at `unreadable` with a file list that
/// won't read. Under the core gate when `gate`.
fn fixture(n: usize, unreadable: std::ops::Range<usize>, gate: bool) -> Fixture {
    fixture_named(n, unreadable, gate, |i| {
        let name = if i % 7 == 3 {
            format!("bad film {i}.mkv")
        } else {
            format!("plain film {i}.mkv")
        };
        if i % 2 == 0 { long(&name) } else { name }
    })
}

/// `name` after many plain words: judged in the first phase.
fn long(name: &str) -> String {
    format!("{}{name}", "word ".repeat(600))
}

/// [`fixture`] with each torrent named by `name`.
fn fixture_named(
    n: usize,
    unreadable: std::ops::Range<usize>,
    gate: bool,
    name: impl Fn(usize) -> String,
) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.db");
    let mut store = Store::open(&path, StoreConfig::default()).unwrap();
    let (mut ids, mut hashes) = (Vec::new(), Vec::new());
    for i in 0..n {
        let (id, hash) = add(&mut store, &name(i));
        ids.push(id);
        hashes.push(hash);
    }
    for i in unreadable {
        store
            .connection()
            .execute(
                "UPDATE torrent_files SET codec = 250 WHERE torrent_id = ?1",
                [ids[i]],
            )
            .unwrap();
    }
    if gate {
        store.set_setting_i64(CORE_GATE_KEY, 1).unwrap();
        store.set_setting_i64(CORE_GATE_AFTER_KEY, 0).unwrap();
    }
    Fixture {
        _dir: dir,
        path,
        store,
        ids,
        hashes,
    }
}

/// What a pass wrote: each torrent's flags (none once held), the rule
/// that holds each hash, and the pass's settings.
type Written = (Vec<Option<i64>>, Vec<Option<String>>, Vec<(String, String)>);

fn written(fx: &Fixture) -> Written {
    let flags = fx
        .ids
        .iter()
        .map(|&id| fx.store.torrent_any(id).unwrap().map(|r| r.flags))
        .collect();
    let rules = fx
        .hashes
        .iter()
        .map(|h| fx.store.quarantine_rule(h).unwrap())
        .collect();
    let mut stmt = fx
        .store
        .connection()
        .prepare("SELECT key, CAST(value AS TEXT) FROM settings WHERE key LIKE 'filter.core%' ORDER BY key")
        .unwrap();
    let settings = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    (flags, rules, settings)
}

fn ctx<'a>(filter: &'a Handle, sealer: &'a Sealer) -> Backfill<'a> {
    Backfill {
        filter: Some(filter),
        sealer: Some(sealer),
        quarantine_secs: QUARANTINE,
        adult: Default::default(),
    }
}

/// The readers for `fx`, judging as [`judge`] does.
fn setup(fx: &Fixture, filter: &Arc<Handle>, sealer: &Arc<Sealer>, readers: usize) -> Setup {
    Setup {
        sealer: Some(sealer.clone()),
        quarantine_secs: QUARANTINE,
        judge: Arc::new(judge),
        readers,
        chunk: CHUNK,
        ..Setup::core(fx.path.clone(), StoreConfig::default(), filter.clone())
    }
}

/// Whether a batch ends what these tests run: the pass finished, or only
/// stalled ranges are left.
fn ends(b: &CoreRejudged) -> bool {
    b.finished || b.waiting
}

/// The serial pass to its end (or its stalled ranges).
fn serial(fx: &mut Fixture, filter: &Handle, sealer: &Sealer) {
    serial_by(fx, filter, sealer, &judge, usize::MAX);
}

/// The serial pass judging by `by`, for at most `batches` batches (to its
/// end, or its stalled ranges, before that).
fn serial_by(fx: &mut Fixture, filter: &Handle, sealer: &Sealer, by: &Judge<'_>, batches: usize) {
    let ctx = ctx(filter, sealer);
    for _ in 0..batches.min(10_000) {
        // `None`: the pass ended before (a reload after it).
        let Some(b) = rejudge_with(
            &mut fx.store,
            filter,
            LIMIT,
            &ctx,
            &|_, _| {},
            by,
            UNREACHED,
        )
        .unwrap() else {
            return;
        };
        if ends(&b) {
            return;
        }
    }
    assert!(batches < 10_000, "the serial pass ends");
}

/// One pooled batch, waiting up to `wait` for its chunk.
fn pooled_batch(
    fx: &mut Fixture,
    filter: &Handle,
    sealer: &Sealer,
    pool: &mut Prefetch,
    wait: Duration,
) -> CoreRejudged {
    pooled_batch_by(fx, filter, sealer, pool, wait, &judge)
}

fn pooled_batch_by(
    fx: &mut Fixture,
    filter: &Handle,
    sealer: &Sealer,
    pool: &mut Prefetch,
    wait: Duration,
    by: &Judge<'_>,
) -> CoreRejudged {
    let ctx = ctx(filter, sealer);
    rejudge_in(
        &mut fx.store,
        filter,
        LIMIT,
        &ctx,
        &|_, _| {},
        by,
        UNREACHED,
        Some((pool, wait)),
    )
    .unwrap()
    .unwrap()
}

/// The pooled pass to its end (or its stalled ranges); the pool is
/// stopped after. How many rows the readers' judgments gave.
fn pooled(fx: &mut Fixture, filter: &Handle, sealer: &Sealer, pool: Prefetch) -> u64 {
    pooled_by(fx, filter, sealer, pool, &judge)
}

fn pooled_by(
    fx: &mut Fixture,
    filter: &Handle,
    sealer: &Sealer,
    mut pool: Prefetch,
    by: &Judge<'_>,
) -> u64 {
    let started = Instant::now();
    while started.elapsed() < DEADLINE {
        let b = pooled_batch_by(fx, filter, sealer, &mut pool, DEADLINE, by);
        if ends(&b) {
            let handed = pool.handed();
            pool.stop(&mut fx.store).unwrap();
            return handed;
        }
    }
    panic!("the pooled pass ends");
}

/// The serial pass over the same fixture, for comparison.
fn expected(n: usize, unreadable: std::ops::Range<usize>, gate: bool) -> Written {
    let mut fx = fixture(n, unreadable, gate);
    serial(&mut fx, &filter(), &Sealer::new(&[9; 32]));
    written(&fx)
}

/// Waits for `f` to hold, failing past [`DEADLINE`].
fn until(what: &str, f: impl Fn() -> bool) {
    let started = Instant::now();
    while !f() {
        assert!(started.elapsed() < DEADLINE, "{what}");
        std::thread::yield_now();
    }
}

/// Holds a reader at one torrent until released.
#[derive(Default)]
struct Gate {
    state: Mutex<(bool, bool)>,
    changed: Condvar,
}

impl Gate {
    /// Called by a reader at the torrent: the first to reach it waits for
    /// the release; any later one (the chunk claimed again after a restart)
    /// goes on.
    fn hold(&self) {
        let mut st = self.state.lock().unwrap();
        if st.0 {
            return;
        }
        st.0 = true;
        self.changed.notify_all();
        // Past any test's own deadline, so a test fails before a held
        // reader goes on by itself.
        let started = Instant::now();
        while !st.1 && started.elapsed() < 3 * DEADLINE {
            st = self.changed.wait_timeout(st, DEADLINE).unwrap().0;
        }
    }

    fn reached(&self) -> bool {
        self.state.lock().unwrap().0
    }

    fn released(&self) -> bool {
        self.state.lock().unwrap().1
    }

    fn release(&self) {
        self.state.lock().unwrap().1 = true;
        self.changed.notify_all();
    }
}

/// A judge that holds the reader at torrent `at` until `gate` opens.
fn gated(gate: &Arc<Gate>, at: i64) -> crate::core_rejudge::SharedJudge {
    let gate = gate.clone();
    Arc::new(move |row, files, other, stored, e, now| {
        if row.id == at {
            gate.hold();
        }
        judge(row, files, other, stored, e, now)
    })
}

/// Readers finishing in any order write what the serial pass writes:
/// holds, marks, totals, the place and the stalled range a tripped batch
/// leaves, and, under the core gate, B1's put-aside of what wouldn't read
/// and the gate's mark.
#[test]
fn the_pool_writes_what_the_serial_pass_writes() {
    // Ids 86–125 won't read: the batch 81–120 trips the breaker, the next
    // holds the five it reaches.
    for (gate, readers) in [(false, 3), (true, 2)] {
        let want = expected(300, 85..125, gate);
        let mut fx = fixture(300, 85..125, gate);
        let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
        let pool = Prefetch::start(setup(&fx, &f, &s, readers));
        // Both phases' rows, but for the stalled range's after it trips.
        let handed = pooled(&mut fx, &f, &s, pool);
        assert!(handed >= 500, "the readers judged them: {handed}");
        let got = written(&fx);
        assert_eq!(got, want, "gate {gate}");
        assert!(
            got.2.iter().any(|(k, _)| k == STALLS_KEY),
            "a range stalled"
        );
        assert_eq!(fx.store.setting_i64(READER_KEY).unwrap(), None);
    }
}

/// A chunk that's late holds the pass where it stands, and the readers
/// claim no more than two per reader past it; once it comes, the pass goes
/// on as the serial one does.
#[test]
fn a_late_chunk_holds_the_pass_and_the_claims() {
    let want = expected(200, 0..0, false);
    let mut fx = fixture(200, 0..0, false);
    let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
    let gate = Arc::new(Gate::default());
    let mut pool = Prefetch::start(Setup {
        judge: gated(&gate, fx.ids[2]),
        chunk: 10,
        ..setup(&fx, &f, &s, 2)
    });
    let b = pooled_batch(&mut fx, &f, &s, &mut pool, Duration::ZERO);
    assert_eq!((b.judged, b.after), (0, b.before));
    until("the first chunk is held", || gate.reached());
    // Two readers: four chunks claimed, the three past the held one judged.
    until("the window fills", || {
        pool.claims() == 4 && pool.judged_ahead() == 3
    });
    for _ in 0..3 {
        let b = pooled_batch(&mut fx, &f, &s, &mut pool, Duration::from_millis(5));
        assert_eq!((b.judged, b.after.after), (0, 0), "the pass waits");
    }
    assert_eq!(pool.claims(), 4, "no claim past the window");
    gate.release();
    pooled(&mut fx, &f, &s, pool);
    assert_eq!(written(&fx), want);
}

/// A reader stuck on one torrent past the deadline ([`Setup::lost`])
/// loses its chunk: the writer judges that batch itself and starts the
/// readers again, and the pass goes on to the serial pass's end.
#[test]
fn a_chunk_lost_to_a_stuck_reader_is_judged_on_the_writer() {
    let want = expected(200, 0..0, false);
    let mut fx = fixture(200, 0..0, false);
    let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
    let gate = Arc::new(Gate::default());
    let mut pool = Prefetch::start(Setup {
        judge: gated(&gate, fx.ids[2]),
        chunk: 10,
        lost: Duration::from_millis(200),
        ..setup(&fx, &f, &s, 2)
    });
    pooled_batch(&mut fx, &f, &s, &mut pool, Duration::ZERO);
    until("the first chunk is held", || gate.reached());
    let started = Instant::now();
    loop {
        let b = pooled_batch(&mut fx, &f, &s, &mut pool, Duration::from_millis(20));
        if b.after.after > 0 {
            break;
        }
        assert!(started.elapsed() < DEADLINE, "the lost chunk is judged");
    }
    assert!(!gate.released(), "while the reader is still stuck");
    gate.release();
    pooled(&mut fx, &f, &s, pool);
    assert_eq!(written(&fx), want);
}

/// A reader held through a restart (here, past the end of the first phase)
/// posts a chunk judged for a pass the writer has left: it's dropped (its
/// round) or refused (its key), never committed. A first-phase chunk
/// committed in the second phase would leave that phase's torrents
/// unjudged: every seventh, named `bad`, is held only there.
#[test]
fn a_chunk_from_before_a_restart_is_never_committed() {
    let want = expected(200, 0..0, false);
    let mut fx = fixture(200, 0..0, false);
    let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
    let gate = Arc::new(Gate::default());
    // Held at its chunk's last torrent: with more to read once released, it
    // would find the restart and post nothing.
    let mut pool = Prefetch::start(Setup {
        judge: gated(&gate, fx.ids[8]),
        chunk: 9,
        ..setup(&fx, &f, &s, 2)
    });
    pooled_batch(&mut fx, &f, &s, &mut pool, Duration::ZERO);
    until("a first-phase chunk is held", || gate.reached());
    // The first phase ends without it: the writer judges it all itself. Not
    // by losing chunks to a short `lost`: on a slow machine the other reader
    // would lose some too, and three in a row turn the pool off.
    let phase = |fx: &mut Fixture| {
        let pass = fx.store.core_rejudge_due(CORE_VERSION).unwrap();
        pass.expect("a pass under way").phase
    };
    let started = Instant::now();
    while phase(&mut fx) < 2 {
        serial_by(&mut fx, &f, &s, &judge, 1);
        assert!(started.elapsed() < DEADLINE, "the first phase ends");
    }
    // The second phase's readers fill their window, from the same first id.
    pooled_batch(&mut fx, &f, &s, &mut pool, Duration::ZERO);
    until("the second phase's chunks are judged", || {
        pool.judged_ahead() == 4
    });
    let (posted, dropped) = (pool.posted(), pool.dropped());
    gate.release();
    until("the held reader posts", || pool.posted() > posted);
    assert_eq!(
        pool.dropped(),
        dropped + 1,
        "dropped as from before the restart"
    );
    pooled(&mut fx, &f, &s, pool);
    assert_eq!(written(&fx), want);
}

/// A torrent written after its chunk was read, and logged for reindexing,
/// is judged again on the writer before its batch commits: what it reads
/// now holds it. So is every torrent left in a chunk once entries past its
/// head are gone.
#[test]
fn a_torrent_changed_after_its_read_is_judged_again() {
    for pruned in [false, true] {
        let mut fx = fixture(40, 0..0, false);
        let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
        let gate = Arc::new(Gate::default());
        // A long name, judged in the first phase, read before the change.
        let changed = fx.ids[4];
        let mut pool = Prefetch::start(Setup {
            judge: gated(&gate, fx.ids[8]),
            chunk: 10,
            ..setup(&fx, &f, &s, 1)
        });
        let _ = pooled_batch(&mut fx, &f, &s, &mut pool, Duration::ZERO);
        until("the chunk is read", || gate.reached());
        let c = fx.store.connection();
        c.execute(
            "UPDATE torrents SET name = name || ' bad' WHERE id = ?1",
            [changed],
        )
        .unwrap();
        c.execute(
            "INSERT INTO reindex_log (torrent_id) VALUES (?1)",
            [changed],
        )
        .unwrap();
        if pruned {
            c.execute("DELETE FROM reindex_log", []).unwrap();
        }
        gate.release();
        assert!(pooled(&mut fx, &f, &s, pool) > 0, "the readers judged");
        assert!(
            fx.store.torrent_any(changed).unwrap().is_none(),
            "held (pruned {pruned})"
        );
        assert_eq!(
            fx.store.quarantine_rule(&fx.hashes[4]).unwrap().as_deref(),
            Some("CS-0a")
        );
    }
}

/// The rules change mid-pass (their generation moves): the batch in hand
/// is rejected, the readers start again from where the pass stands, and
/// the pass ends as the serial one does.
#[test]
fn a_rule_change_mid_pass_starts_the_readers_again() {
    let want = expected(200, 0..0, false);
    let mut fx = fixture(200, 0..0, false);
    let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
    let mut pool = Prefetch::start(setup(&fx, &f, &s, 2));
    for _ in 0..2 {
        let b = pooled_batch(&mut fx, &f, &s, &mut pool, DEADLINE);
        assert!(!b.rejected);
    }
    // The next chunk is claimed under the old generation.
    until("the next chunk is claimed", || pool.claims() >= 2);
    fx.store.bump_class_gen().unwrap();
    let b = pooled_batch(&mut fx, &f, &s, &mut pool, DEADLINE);
    assert!(b.rejected, "under the old generation");
    pooled(&mut fx, &f, &s, pool);
    assert_eq!(written(&fx), want);
}

/// Readers that won't open, or that keep failing, turn the pool off: the
/// serial pass judges on, to the same end.
#[test]
fn failing_readers_leave_the_pass_to_the_writer() {
    let want = expected(200, 0..0, false);
    // None opens.
    let mut fx = fixture(200, 0..0, false);
    let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
    let pool = Prefetch::start(Setup {
        path: fx.path.with_file_name("missing.db"),
        ..setup(&fx, &f, &s, 2)
    });
    until("the readers give up", || pool.is_off());
    assert_eq!(pooled(&mut fx, &f, &s, pool), 0);
    assert_eq!(written(&fx), want);
    // Every chunk past the first fails to list.
    let mut fx = fixture(200, 0..0, false);
    let cut = fx.ids[CHUNK - 1];
    let pool = Prefetch::start(Setup {
        ids: Arc::new(move |s: &Store, after, limit| {
            if after >= cut {
                Err(Error::Invalid("a reader failed"))
            } else {
                s.ids_after(after, limit)
            }
        }),
        ..setup(&fx, &f, &s, 2)
    });
    pooled(&mut fx, &f, &s, pool);
    assert_eq!(written(&fx), want);
}

/// Readers that won't open and are gone before they're counted leave the
/// pool off at once: one that ended is never counted back in, so the
/// writer doesn't wait out [`Setup::lost`] on chunk after chunk, and the
/// serial pass judges on, to the same end.
#[test]
fn readers_gone_before_the_count_leave_the_pool_off_at_once() {
    let want = expected(200, 0..0, false);
    let mut fx = fixture(200, 0..0, false);
    let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
    let mut pool = Prefetch::start(Setup {
        path: fx.path.with_file_name("missing.db"),
        count_after_exit: true,
        ..setup(&fx, &f, &s, 2)
    });
    assert!(pool.is_off(), "every reader ended before the count");
    // No batch waits for a chunk: the writer judges each itself.
    let b = pooled_batch(&mut fx, &f, &s, &mut pool, DEADLINE);
    assert!(!b.waited, "the batch was judged on the writer");
    assert!(b.after.after > b.before.after, "the pass moved");
    assert_eq!(pooled(&mut fx, &f, &s, pool), 0);
    assert_eq!(written(&fx), want);
}

/// A stop part way drops the readers' record; readers started again go
/// on from where the pass stands, to the serial pass's end.
#[test]
fn a_stop_and_a_restart_resume_the_pass() {
    let want = expected(300, 0..0, false);
    let mut fx = fixture(300, 0..0, false);
    let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
    let mut pool = Prefetch::start(setup(&fx, &f, &s, 2));
    for _ in 0..3 {
        pooled_batch(&mut fx, &f, &s, &mut pool, DEADLINE);
    }
    let head = fx.store.reindex_head().unwrap();
    let recorded = fx.store.setting_i64(READER_KEY).unwrap();
    assert!(recorded.is_some_and(|r| r <= head), "{recorded:?} {head}");
    pool.stop(&mut fx.store).unwrap();
    assert_eq!(fx.store.setting_i64(READER_KEY).unwrap(), None);
    let pass = fx.store.core_rejudge_due(CORE_VERSION).unwrap().unwrap();
    assert!(pass.after > 0, "the pass moved");
    let pool = Prefetch::start(setup(&fx, &f, &s, 2));
    pooled(&mut fx, &f, &s, pool);
    assert_eq!(written(&fx), want);
}

/// Torrents today's core judges by its term lists: every fifth names a
/// child role beside `zeta`, which [`with_zeta`] makes a sexual term.
fn zeta_fixture() -> Fixture {
    fixture_named(200, 0..0, false, |i| {
        if i % 5 == 0 {
            long(&format!("rolea zeta {i}.mkv"))
        } else {
            long(&format!("plain film {i}.mkv"))
        }
    })
}

/// Reloads the engine with `zeta` among the sexual terms.
fn with_zeta(f: &Handle) {
    f.update(|core| {
        core.set_lists(Lists {
            sexual: TermSet::of(&["lexa", "zeta"]),
            child_roles: TermSet::of(&["rolea"]),
            codes: TermSet::of(&["codex"]),
        });
    });
}

/// The serial pass by today's core, with the engine reloaded after
/// `before` batches.
fn serial_reloaded(before: usize) -> Written {
    let real = lodestar_filter::reclassify::rejudge_core_views;
    let mut fx = zeta_fixture();
    let (f, s) = (filter(), Sealer::new(&[9; 32]));
    serial_by(&mut fx, &f, &s, &real, before);
    with_zeta(&f);
    serial_by(&mut fx, &f, &s, &real, usize::MAX);
    written(&fx)
}

/// The engine is reloaded while the writer is part way through a chunk,
/// or while chunks the old engine judged wait: the writer judges those
/// batches itself and starts the readers again, and the pass writes what
/// a serial pass reloaded at the same place writes.
#[test]
fn an_engine_reloaded_mid_pass_leaves_no_old_judgment() {
    let real = lodestar_filter::reclassify::rejudge_core_views;
    // The reload changes what's held: the test can tell the two engines'
    // judgments apart.
    assert_ne!(serial_reloaded(1), serial_reloaded(usize::MAX));
    // After one batch, the writer holds the rest of the first chunk; after
    // two, the next chunk waits, judged.
    for before in [1, 2] {
        let want = serial_reloaded(before);
        let mut fx = zeta_fixture();
        let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
        let mut pool = Prefetch::start(Setup {
            judge: Arc::new(real),
            ..setup(&fx, &f, &s, 2)
        });
        for _ in 0..before {
            pooled_batch_by(&mut fx, &f, &s, &mut pool, DEADLINE, &real);
        }
        until("a chunk the old engine judged waits", || {
            pool.judged_ahead() >= 1
        });
        with_zeta(&f);
        let handed = pooled_by(&mut fx, &f, &s, pool, &real);
        assert_eq!(written(&fx), want, "reloaded after {before}");
        // Both phases' 400 rows, but a batch's worth at least judged here.
        assert!(handed <= 400 - LIMIT as u64, "{handed}");
    }
}

/// The WAL scrub after a delete (owner decision: deleted data is
/// overwritten) isn't held off by the readers: they keep each read
/// transaction short and judge between them. A held torrent's name is gone
/// from the WAL once its batch commits, though a reader is part way through
/// judging the next chunk.
#[test]
fn the_readers_leave_the_wal_scrub_room_to_run() {
    const MARK: &str = "zqxwalmark";
    let mut fx = fixture_named(120, 0..0, false, |i| {
        if i == 5 {
            long(&format!("bad {MARK}.mkv"))
        } else {
            long(&format!("plain film {i}.mkv"))
        }
    });
    let wal_path = {
        let mut p = fx.path.clone().into_os_string();
        p.push("-wal");
        PathBuf::from(p)
    };
    let wal = || std::fs::read(&wal_path).unwrap_or_default();
    let has = |bytes: &[u8]| bytes.windows(MARK.len()).any(|w| w == MARK.as_bytes());
    assert!(has(&wal()), "the name is in the WAL to begin with");
    let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
    // One reader, held judging the second chunk while the first commits.
    // Judged inside its read transaction, it would hold the scrub off. The
    // first chunk is held too, until the batch that starts the pass is
    // over, so that batch can't commit it.
    let (first, second) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
    let (at_first, at_second) = (fx.ids[0], fx.ids[10]);
    let gates = (first.clone(), second.clone());
    let held: crate::core_rejudge::SharedJudge =
        Arc::new(move |row, files, other, stored, e, now| {
            if row.id == at_first {
                gates.0.hold();
            } else if row.id == at_second {
                gates.1.hold();
            }
            judge(row, files, other, stored, e, now)
        });
    let mut pool = Prefetch::start(Setup {
        judge: held,
        chunk: 10,
        ..setup(&fx, &f, &s, 1)
    });
    let b = pooled_batch(&mut fx, &f, &s, &mut pool, Duration::ZERO);
    assert_eq!(b.judged, 0);
    first.release();
    until("the second chunk is being judged", || second.reached());
    // Checked as soon as the batch that holds it commits.
    let b = pooled_batch(&mut fx, &f, &s, &mut pool, DEADLINE);
    assert_eq!((b.judged, pool.handed()), (10, 10), "the reader's chunk");
    assert!(fx.store.torrent_any(fx.ids[5]).unwrap().is_none(), "held");
    assert!(!has(&wal()), "scrubbed from the WAL");
    second.release();
    pool.stop(&mut fx.store).unwrap();
}

/// How a store write that changes what a stored torrent's judgment reads
/// reaches a chunk read before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reaches {
    /// It logs the torrent in `reindex_log`, in its own transaction: the
    /// writer judges it again ([`Prefetch`]).
    Logs,
    /// Something else does; the reason says what.
    Otherwise(&'static str),
}

const COPY: Reaches = Reaches::Otherwise("a snapshot's copy, not the live store");
const AT_OPEN: Reaches = Reaches::Otherwise("at open or in a migration, before the writer runs");

/// Every write to what [`super::super::judge_row`] reads (a torrent's row, its file list, its pairs, its correction), by
/// file and function, and how it reaches a chunk the readers judged
/// before it. X-rejudge-parallel's staleness check rests on this list.
const WRITES: &[(&str, &str, Reaches)] = &[
    ("store/blob_check.rs", "raw_batch", AT_OPEN),
    ("store/blob_check.rs", "names_batch", AT_OPEN),
    ("store/blob_check.rs", "files_batch", AT_OPEN),
    ("store/schema.rs", "-", AT_OPEN),
    ("store/filter.rs", "delete_torrents", Reaches::Logs),
    (
        "store/import.rs",
        "remove_import_job_records",
        Reaches::Logs,
    ),
    ("store/import.rs", "merge", Reaches::Logs),
    ("store/lib.rs", "set_enrichments_at", Reaches::Logs),
    ("store/lib.rs", "write_rejudged", Reaches::Logs),
    ("store/lib.rs", "sweep_by_torrent", Reaches::Logs),
    (
        "store/lib.rs",
        "recompress_files",
        Reaches::Otherwise("the same file list, compressed again"),
    ),
    ("store/lib.rs", "drop_v2_claim", Reaches::Logs),
    (
        "store/lib.rs",
        "insert_new",
        Reaches::Otherwise("a new row: ids only go up, so it's past every chunk claimed"),
    ),
    ("store/lib.rs", "upgrade_unverified", Reaches::Logs),
    ("store/lib.rs", "make_public", Reaches::Logs),
    (
        "store/lib.rs",
        "or_sources",
        Reaches::Otherwise("add_sources logs it, or the promotion that stores the row"),
    ),
    ("store/lib.rs", "delete_stored_exact", Reaches::Logs),
    ("store/lib.rs", "delete_stored_ids", Reaches::Logs),
    ("store/list_pending.rs", "hide_ids", Reaches::Logs),
    ("store/list_pending.rs", "hide_under_lists", Reaches::Logs),
    ("store/list_pending.rs", "hold_in_copy", COPY),
    (
        "store/pair_key.rs",
        "reset",
        Reaches::Otherwise(
            "only `lodestar reset-pair-records`, with the store held exclusively and the \
             server stopped: no batch runs alongside it",
        ),
    ),
    (
        "store/pair_use.rs",
        "drop_pairs",
        Reaches::Otherwise(
            "a pair goes only once no torrent is stored under either hash, and the write that \
             deletes one logs it",
        ),
    ),
    ("store/pair_use.rs", "forget_journalled", COPY),
    (
        "store/pair_use.rs",
        "sweep_pairs",
        Reaches::Otherwise("as drop_pairs: a stored torrent's pair stays"),
    ),
    (
        "store/pairs.rs",
        "record",
        Reaches::Otherwise(
            "a pair is recorded with the verified row it comes from, which that write logs; \
             one recorded after a torrent was read is as one recorded just after a serial batch",
        ),
    ),
    ("store/pairs.rs", "carry_to_copy", COPY),
    (
        "store/rules.rs",
        "set_correction",
        Reaches::Otherwise("moves the rules' generation: the batch is rejected"),
    ),
    ("store/snapshots.rs", "purge_one", COPY),
    ("store/snapshots/purges.rs", "release", COPY),
    ("store/snapshots/purges.rs", "torrents", COPY),
    ("store/unverified.rs", "purge_source_within", Reaches::Logs),
    ("store/workers.rs", "clear_remote", Reaches::Logs),
    ("store/workers.rs", "delete_ids", Reaches::Logs),
];

/// The columns of `torrents` no judgment reads: a write to any other
/// column counts, so a new column counts until it's added here. A
/// judgment reads its row through `Store::torrent_any` and
/// `legacy_encoding`; of the columns those read, these reach no judge
/// (`lodestar_filter` and `lodestar_classify` read none of them).
const NEVER_READ: &[&str] = &[
    "last_seen_at",
    "metadata_at",
    "first_source",
    "info_size",
    "piece_count",
    "file_count",
    "content_type",
    "junk_score",
    "group_key",
    "comp",
];

/// The tables a judgment reads: a torrent's row, its file list, its pairs
/// and your correction.
const TABLES: &[&str] = &[
    "torrents",
    "torrent_files",
    "swarm_pair_keys",
    "class_corrections",
];

/// One write found: `(crate/file, function, its body, the statement's
/// place in the body)`.
type Found = (String, String, String, usize);

/// The writes every crate's own code makes (test modules and test-only
/// files left out) to what a judgment reads. `Store::connection()` is
/// public, so any crate could make one.
fn store_writes() -> Vec<Found> {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut found = Vec::new();
    for krate in std::fs::read_dir(&crates).unwrap() {
        let root = krate.unwrap().path().join("src");
        if !root.is_dir() {
            continue;
        }
        let mut skip: Vec<PathBuf> = Vec::new();
        let mut files = Vec::new();
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "tests") {
                        dirs.push(path);
                    }
                } else if path.extension().is_some_and(|e| e == "rs")
                    && !path.to_string_lossy().ends_with("tests.rs")
                {
                    files.push(path);
                }
            }
        }
        // Test-only files declared by their parent first, so they're known
        // before they're read.
        let mut texts = Vec::new();
        for path in &files {
            let text = strip(&std::fs::read_to_string(path).unwrap(), path, &mut skip);
            texts.push((path.clone(), text));
        }
        for (path, text) in texts {
            if skip.iter().any(|s| path.starts_with(s)) {
                continue;
            }
            let file = format!(
                "{}/{}",
                root.parent()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_string_lossy(),
                path.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            );
            for pos in writes(&text) {
                let (name, body, at) = enclosing_fn(&text, pos);
                if name != "#test" {
                    found.push((file.clone(), name, body, at));
                }
            }
        }
    }
    found
}

/// `text` without comment lines and test-only modules. A test-only module
/// in a file of its own is added to `skip`.
fn strip(text: &str, path: &std::path::Path, skip: &mut Vec<PathBuf>) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect();
    let test_attr = |l: &str| {
        let l = l.trim();
        l.starts_with("#[cfg(") && l.contains("test")
    };
    let mod_dir = match path.file_stem().and_then(|s| s.to_str()) {
        Some("lib" | "main" | "mod") => path.parent().unwrap().to_path_buf(),
        Some(stem) => path.parent().unwrap().join(stem),
        None => return String::new(),
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if test_attr(lines[i]) && i + 1 < lines.len() {
            let next = lines[i + 1].trim_end();
            let decl = next
                .trim_start()
                .trim_start_matches("pub(crate) ")
                .trim_start_matches("pub ");
            if let Some(name) = decl.strip_prefix("mod ") {
                if let Some(name) = name.strip_suffix(';') {
                    skip.push(mod_dir.join(format!("{name}.rs")));
                    skip.push(mod_dir.join(name));
                    i += 2;
                    continue;
                }
                if name.ends_with('{') {
                    // Its span: to the closing brace at its indent.
                    let indent = &next[..next.len() - next.trim_start().len()];
                    let close = format!("{indent}}}");
                    let mut j = i + 2;
                    while j < lines.len() && lines[j].trim_end() != close {
                        j += 1;
                    }
                    i = j + 1;
                    continue;
                }
            }
        }
        out.push(lines[i]);
        i += 1;
    }
    out.join("\n")
}

/// Where `text` writes one of [`TABLES`]: `UPDATE [OR …] t`, `INSERT [OR
/// …] INTO t`, `REPLACE INTO t` and `DELETE FROM t`, in any spacing. An
/// update of `torrents` counts unless it sets only [`NEVER_READ`]
/// columns; an insert or upsert into it always counts.
fn writes(text: &str) -> Vec<usize> {
    // The words of `text`, with where each starts.
    let mut words: Vec<(usize, &str)> = Vec::new();
    let mut start = None;
    for (i, c) in text
        .char_indices()
        .chain(std::iter::once((text.len(), ' ')))
    {
        let word = c.is_alphanumeric() || c == '_';
        match (word, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                words.push((s, &text[s..i]));
                start = None;
            }
            _ => {}
        }
    }
    let word = |k: usize| words.get(k).map_or("", |w| w.1);
    let mut out = Vec::new();
    for k in 0..words.len() {
        let mut t = k + 1;
        let target = match word(k) {
            "UPDATE" => {
                if word(t) == "OR" {
                    t += 2;
                }
                t
            }
            "INSERT" => {
                if word(t) == "OR" {
                    t += 2;
                }
                if word(t) != "INTO" {
                    continue;
                }
                t + 1
            }
            // Not the `OR REPLACE` of an insert or update.
            "REPLACE" if word(t) == "INTO" && (k == 0 || word(k - 1) != "OR") => t + 1,
            "DELETE" if word(t) == "FROM" => t + 1,
            _ => continue,
        };
        let table = word(target);
        if !TABLES.contains(&table) {
            continue;
        }
        if word(k) == "UPDATE" && table == "torrents" {
            // The columns it sets: the first word of each assignment, to
            // the end of its SET clause or of the string.
            let from = words[target].0;
            let rest = &text[from..];
            let Some(set) = rest.find("SET") else {
                continue;
            };
            let clause = &rest[set + 3..];
            let stop = ["WHERE", "FROM", "RETURNING", "\""]
                .iter()
                .filter_map(|w| clause.find(w))
                .min()
                .unwrap_or(clause.len());
            let only_unread = clause[..stop].split(',').all(|a| {
                let col = a
                    .trim()
                    .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
                    .next()
                    .unwrap_or("");
                let col = col.rsplit('.').next().unwrap_or(col);
                NEVER_READ.contains(&col)
            });
            if only_unread {
                continue;
            }
        }
        out.push(words[k].0);
    }
    out
}

/// The function `pos` is in, its text and `pos`'s place in it; `-`
/// outside any, `#test` in one only tests build.
fn enclosing_fn(text: &str, pos: usize) -> (String, String, usize) {
    let before = &text[..pos];
    let mut at = before.len();
    while let Some(i) = before[..at].rfind("fn ") {
        at = i;
        let line_start = before[..i].rfind('\n').map_or(0, |n| n + 1);
        let line = &before[line_start..i];
        // A definition: only visibility and qualifiers before it.
        if line
            .split_whitespace()
            .all(|w| w.starts_with("pub") || ["const", "async", "unsafe"].contains(&w))
        {
            let name: String = before[i + 3..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let indent = &before[line_start..line_start + (line.len() - line.trim_start().len())];
            let end = text[i..]
                .find(&format!("\n{indent}}}\n"))
                .map_or(text.len(), |e| i + e);
            if end < pos {
                break;
            }
            // Its attributes: the lines right above it that are one.
            let test_only = before[..line_start]
                .lines()
                .rev()
                .map(str::trim)
                .take_while(|l| l.starts_with("#["))
                .any(|l| l.starts_with("#[cfg(") && l.contains("test"));
            if test_only {
                return ("#test".into(), String::new(), 0);
            }
            return (name, text[i..end].to_string(), pos - i);
        }
    }
    ("-".into(), String::new(), 0)
}

/// Whether `body` logs a torrent for reindexing after `at`: a
/// `log_reindex` call, a log insert run there, or the run there of a log
/// insert prepared before.
fn logs_after(body: &str, at: usize) -> bool {
    let after = &body[at..];
    if after.contains("log_reindex(") {
        return true;
    }
    body.match_indices("INSERT INTO reindex_log").any(|(i, _)| {
        // Bound to a name (`let mut log = …prepare…("INSERT INTO
        // reindex_log …")`): that name run after `at`.
        let line_start = body[..i]
            .rfind("let ")
            .filter(|&l| !body[l..i].contains(';'));
        match line_start {
            Some(l) => {
                let name: String = body[l + 4..]
                    .trim_start_matches("mut ")
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                after.contains(&format!("{name}.execute(")) || after.contains(&format!("{name}\n"))
            }
            None => i > at,
        }
    })
}

/// The guard knows a write in every form SQLite takes, and an update of
/// `torrents` counts unless it sets only columns no judgment reads.
#[test]
fn the_guard_reads_every_form_of_a_write() {
    for sql in [
        r#""UPDATE torrents SET name = ?1 WHERE id = ?2""#,
        r#""UPDATE OR IGNORE torrents SET flags = 0""#,
        r#""UPDATE OR REPLACE torrents
            SET sources = 1""#,
        r#""UPDATE torrents AS t SET t.size = 0""#,
        r#""UPDATE torrents SET last_seen_at = 1, a_new_column = 2""#,
        r#""INSERT INTO torrents (id) VALUES (1)""#,
        r#""INSERT OR REPLACE INTO torrents (id) VALUES (1)""#,
        r#""INSERT INTO torrents (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET comp = 1""#,
        r#""REPLACE INTO torrent_files (torrent_id) VALUES (1)""#,
        r#""DELETE FROM swarm_pair_keys""#,
        r#""DELETE
            FROM class_corrections WHERE torrent_id = 1""#,
    ] {
        assert_eq!(writes(sql).len(), 1, "{sql}");
    }
    for sql in [
        r#""UPDATE torrents SET last_seen_at = ?2 WHERE id = ?1""#,
        r#""UPDATE torrents SET content_type = ?2, junk_score = ?3, comp = ?4 WHERE id = ?1""#,
        r#""UPDATE torrent_parsed SET parser_ver = 0""#,
        r#""SELECT name FROM torrents""#,
        "let mut delete = tx.prepare(x)?; update(torrents);",
    ] {
        assert_eq!(writes(sql), Vec::<usize>::new(), "{sql}");
    }
}

/// X-rejudge-parallel: every write to what a judgment reads is on the
/// list, and each listed as logging logs the torrent after it, in the same
/// function. A new write, or one that stops logging, fails here until the
/// staleness check is squared with it.
#[test]
fn every_write_a_judgment_reads_reaches_a_chunk_read_before_it() {
    let found = store_writes();
    for (file, name, body, at) in &found {
        let listed = WRITES
            .iter()
            .find(|(f, n, _)| f == file && n == name)
            .unwrap_or_else(|| {
                panic!("{file}: {name} writes what a judgment reads: add it to WRITES")
            });
        if listed.2 == Reaches::Logs {
            assert!(
                logs_after(body, *at),
                "{file}: {name} no longer logs reindex_log after its write"
            );
        }
    }
    for (file, name, _) in WRITES {
        assert!(
            found.iter().any(|(f, n, _, _)| f == file && n == name),
            "{file}: {name} is listed but writes none of it now"
        );
    }
}

/// The pass's rate, serial and with the readers, over
/// `LODESTAR_REJUDGE_ROWS` torrents (10,000 by default). Run by hand, in a
/// release build: `cargo test --release -p lodestar-pipeline --lib
/// pooled_rate -- --ignored --nocapture`.
#[test]
#[ignore]
fn pooled_rate() {
    let n = std::env::var("LODESTAR_REJUDGE_ROWS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    let (f, s) = (filter(), Arc::new(Sealer::new(&[9; 32])));
    let real = lodestar_filter::reclassify::rejudge_core_views;
    let mut fx = fixture(n, 0..0, false);
    let ctx = ctx(&f, &s);
    let started = Instant::now();
    loop {
        let b = rejudge_with(
            &mut fx.store,
            &f,
            256,
            &ctx,
            &|_, _| {},
            &real,
            crate::core_rejudge::BATCH_TIME,
        )
        .unwrap()
        .unwrap();
        if ends(&b) {
            break;
        }
    }
    let serial = started.elapsed();
    let readers = Setup::core(fx.path.clone(), StoreConfig::default(), f.clone()).readers;
    let mut fx = fixture(n, 0..0, false);
    let mut pool = Prefetch::start(Setup {
        sealer: Some(s.clone()),
        quarantine_secs: QUARANTINE,
        ..Setup::core(fx.path.clone(), StoreConfig::default(), f.clone())
    });
    let started = Instant::now();
    loop {
        let b = crate::core_rejudge::rejudge_pooled(
            &mut fx.store,
            &f,
            256,
            &ctx,
            &|_, _| {},
            &mut pool,
        )
        .unwrap()
        .unwrap();
        if ends(&b) {
            break;
        }
    }
    let pooled = started.elapsed();
    println!(
        "{n} rows: serial {serial:?}, {readers} readers {pooled:?} (x{:.1}), handed {}",
        serial.as_secs_f64() / pooled.as_secs_f64(),
        pool.handed()
    );
    pool.stop(&mut fx.store).unwrap();
}
