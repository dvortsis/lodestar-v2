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
    CoreRejudged, Prefetch, READER_KEY, STALLS_KEY, Setup, rejudge_in, rejudge_with,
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
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.db");
    let mut store = Store::open(&path, StoreConfig::default()).unwrap();
    let (mut ids, mut hashes) = (Vec::new(), Vec::new());
    for i in 0..n {
        let name = if i % 7 == 3 {
            format!("bad film {i}.mkv")
        } else {
            format!("plain film {i}.mkv")
        };
        let name = if i % 2 == 0 {
            format!("{}{name}", "word ".repeat(600))
        } else {
            name
        };
        let (id, hash) = add(&mut store, &name);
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
    let ctx = ctx(filter, sealer);
    for _ in 0..10_000 {
        let b = rejudge_with(
            &mut fx.store,
            filter,
            LIMIT,
            &ctx,
            &|_, _| {},
            &judge,
            UNREACHED,
        )
        .unwrap()
        .unwrap();
        if ends(&b) {
            return;
        }
    }
    panic!("the serial pass ends");
}

/// One pooled batch, waiting up to `wait` for its chunk.
fn pooled_batch(
    fx: &mut Fixture,
    filter: &Handle,
    sealer: &Sealer,
    pool: &mut Prefetch,
    wait: Duration,
) -> CoreRejudged {
    let ctx = ctx(filter, sealer);
    rejudge_in(
        &mut fx.store,
        filter,
        LIMIT,
        &ctx,
        &|_, _| {},
        &judge,
        UNREACHED,
        Some((pool, wait)),
    )
    .unwrap()
    .unwrap()
}

/// The pooled pass to its end (or its stalled ranges); the pool is
/// stopped after. How many rows the readers' judgments gave.
fn pooled(fx: &mut Fixture, filter: &Handle, sealer: &Sealer, mut pool: Prefetch) -> u64 {
    let started = Instant::now();
    while started.elapsed() < DEADLINE {
        let b = pooled_batch(fx, filter, sealer, &mut pool, DEADLINE);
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
    /// Called by the reader at the torrent: waits for the release.
    fn hold(&self) {
        let mut st = self.state.lock().unwrap();
        st.0 = true;
        self.changed.notify_all();
        let started = Instant::now();
        while !st.1 && started.elapsed() < DEADLINE {
            st = self.changed.wait_timeout(st, DEADLINE).unwrap().0;
        }
    }

    fn reached(&self) -> bool {
        self.state.lock().unwrap().0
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
/// the pass ends as the serial one does. So it does when the engine is
/// reloaded part way through a chunk.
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
    fx.store.bump_class_gen().unwrap();
    // And the engine reloaded part way through a chunk: what's left of it
    // was judged by the old one, so the writer judges that batch itself.
    let b = pooled_batch(&mut fx, &f, &s, &mut pool, DEADLINE);
    assert!(b.rejected, "under the old generation");
    for _ in 0..2 {
        pooled_batch(&mut fx, &f, &s, &mut pool, DEADLINE);
    }
    f.update(|_| ());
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

/// Every write in the store crate to what [`super::super::judge_row`]
/// reads (a torrent's row, its file list, its pairs, its correction), by
/// file and function, and how it reaches a chunk the readers judged
/// before it. X-rejudge-parallel's staleness check rests on this list.
const WRITES: &[(&str, &str, Reaches)] = &[
    ("blob_check.rs", "raw_batch", AT_OPEN),
    ("blob_check.rs", "names_batch", AT_OPEN),
    ("blob_check.rs", "files_batch", AT_OPEN),
    ("schema.rs", "-", AT_OPEN),
    ("filter.rs", "delete_torrents", Reaches::Logs),
    ("import.rs", "remove_import_job_records", Reaches::Logs),
    ("import.rs", "merge", Reaches::Logs),
    ("lib.rs", "set_enrichments_at", Reaches::Logs),
    ("lib.rs", "set_rejudged_by", Reaches::Logs),
    ("lib.rs", "sweep_by_torrent", Reaches::Logs),
    (
        "lib.rs",
        "recompress_files",
        Reaches::Otherwise("the same file list, compressed again"),
    ),
    ("lib.rs", "drop_v2_claim", Reaches::Logs),
    (
        "lib.rs",
        "insert_new",
        Reaches::Otherwise("a new row: ids only go up, so it's past every chunk claimed"),
    ),
    ("lib.rs", "upgrade_unverified", Reaches::Logs),
    ("lib.rs", "make_public", Reaches::Logs),
    (
        "lib.rs",
        "or_sources",
        Reaches::Otherwise("add_sources logs it, or the promotion that stores the row"),
    ),
    ("lib.rs", "delete_stored_exact", Reaches::Logs),
    ("lib.rs", "delete_stored_ids", Reaches::Logs),
    ("list_pending.rs", "hide_ids", Reaches::Logs),
    ("list_pending.rs", "hide_under_lists", Reaches::Logs),
    ("list_pending.rs", "hold_in_copy", COPY),
    (
        "pairs.rs",
        "record",
        Reaches::Otherwise(
            "a pair is recorded with the verified row it comes from, which that write logs; \
             one recorded after a torrent was read is as one recorded just after a serial batch",
        ),
    ),
    ("pairs.rs", "carry_to_copy", COPY),
    (
        "rules.rs",
        "set_correction",
        Reaches::Otherwise("moves the rules' generation: the batch is rejected"),
    ),
    ("snapshots.rs", "purge_one", COPY),
    ("unverified.rs", "hold_claims", Reaches::Logs),
    ("unverified.rs", "refile_unverified_keeping", Reaches::Logs),
    ("unverified.rs", "refile_claims", Reaches::Logs),
    ("unverified.rs", "purge_source", Reaches::Logs),
    ("workers.rs", "clear_remote_unverified", Reaches::Logs),
    ("workers.rs", "delete_ids", Reaches::Logs),
];

/// The columns of `torrents` a judgment reads.
const READ: &[&str] = &[
    "name",
    "name_raw",
    "name_enc",
    "legacy_enc",
    "flags",
    "sources",
    "piece_len",
    "info_hash",
    "info_hash_v2",
];

/// The writes the store crate's own code makes (its test modules left
/// out) to what a judgment reads: `(file, function, its body)`.
fn store_writes() -> Vec<(String, String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../store/src");
    let mut files = Vec::new();
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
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
    let statements = [
        "UPDATE torrents SET",
        "DELETE FROM torrents",
        "INTO torrent_files",
        "UPDATE torrent_files",
        "DELETE FROM torrent_files",
        "INTO swarm_pairs",
        "DELETE FROM swarm_pairs",
        "INTO class_corrections",
        "UPDATE class_corrections",
        "DELETE FROM class_corrections",
    ];
    let mut found = Vec::new();
    for path in files {
        // Comments out, and every run of whitespace one space, so a
        // statement split across lines, or a mention in a comment, counts
        // as it runs.
        let mut text = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        // An inline test module ends what the crate itself runs.
        let mut at = 0;
        while let Some(i) = text[at..].find("\n#[cfg(test)]\n") {
            let start = at + i;
            let next = text[start + 14..].lines().next().unwrap_or("");
            if next.contains("mod ") && next.trim_end().ends_with('{') {
                text.truncate(start);
                break;
            }
            at = start + 1;
        }
        let file = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for stmt in statements {
            for pos in statement_at(&text, stmt) {
                if stmt == "UPDATE torrents SET" {
                    let set = &text[pos..];
                    let set = &set[set.find("SET").expect("matched") + 3..];
                    let set = &set[..set.find("WHERE").unwrap_or(set.len()).min(300)];
                    let words: Vec<&str> = set
                        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .collect();
                    if !READ.iter().any(|c| words.contains(c)) {
                        continue;
                    }
                }
                let (name, body) = enclosing_fn(&text, pos);
                if name != "#test" {
                    found.push((file.clone(), name, body));
                }
            }
        }
    }
    found
}

/// Where `stmt` starts in `text`, its words split by any whitespace (a
/// statement written across lines).
fn statement_at(text: &str, stmt: &str) -> Vec<usize> {
    let words: Vec<&str> = stmt.split(' ').collect();
    text.match_indices(words[0])
        .map(|(pos, _)| pos)
        .filter(|&pos| {
            let mut rest = &text[pos + words[0].len()..];
            words[1..].iter().all(|w| {
                let trimmed = rest.trim_start();
                let ok = trimmed.len() < rest.len() && trimmed.starts_with(w);
                rest = &trimmed[w.len().min(trimmed.len())..];
                ok
            })
        })
        .collect()
}

/// The function `pos` is in, and its text; `-` outside any, `#test` in one
/// only tests build.
fn enclosing_fn(text: &str, pos: usize) -> (String, String) {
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
                .any(|l| l == "#[cfg(test)]");
            if test_only {
                return ("#test".into(), String::new());
            }
            return (name, text[i..end].to_string());
        }
    }
    ("-".into(), String::new())
}

/// X-rejudge-parallel: every write to what a judgment reads is on the
/// list, and each listed as logging still logs. A new write, or one that
/// stops logging, fails here until the staleness check is squared with it.
#[test]
fn every_write_a_judgment_reads_reaches_a_chunk_read_before_it() {
    let found = store_writes();
    for (file, name, body) in &found {
        let listed = WRITES
            .iter()
            .find(|(f, n, _)| f == file && n == name)
            .unwrap_or_else(|| {
                panic!("{file}: {name} writes what a judgment reads: add it to WRITES")
            });
        if listed.2 == Reaches::Logs {
            assert!(
                body.contains("reindex_log") || body.contains("log_reindex("),
                "{file}: {name} no longer logs reindex_log"
            );
        }
    }
    for (file, name, _) in WRITES {
        assert!(
            found.iter().any(|(f, n, _)| f == file && n == name),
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
