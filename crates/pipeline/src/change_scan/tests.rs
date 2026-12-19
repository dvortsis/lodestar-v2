use super::*;
use std::collections::BTreeMap as Map;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_store::{NewTorrent, SourceId, flags};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

/// A multi-file torrent's info dictionary; `salt` makes its hash unique.
fn info(name: &str, files: &[(String, u64)], salt: u32) -> Vec<u8> {
    let files = files
        .iter()
        .map(|(p, size)| {
            let mut d = std::collections::BTreeMap::new();
            d.insert(b"length".to_vec(), OwnedValue::Int(*size as i64));
            d.insert(
                b"path".to_vec(),
                OwnedValue::List(p.split('/').map(OwnedValue::from).collect()),
            );
            OwnedValue::Dict(d)
        })
        .collect();
    let mut d = std::collections::BTreeMap::new();
    d.insert(b"files".to_vec(), OwnedValue::List(files));
    d.insert(b"name".to_vec(), OwnedValue::from(name));
    d.insert(b"piece length".to_vec(), OwnedValue::Int(1 << 18));
    d.insert(
        b"pieces".to_vec(),
        OwnedValue::Bytes(salt.to_le_bytes().repeat(5)),
    );
    to_vec(&OwnedValue::Dict(d))
}

fn add(store: &mut Store, name: &str, files: &[(String, u64)], salt: u32) -> i64 {
    let raw = info(name, files, salt);
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: 1,
            metadata_at: 1,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        }])
        .unwrap()[0]
        .id()
}

fn memory() -> Store {
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    s.register_source("dht", "1", 1).unwrap();
    s
}

fn on_disk() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    s.register_source("dht", "1", 1).unwrap();
    (dir, s)
}

/// The engine as the pipeline loads it from `store`.
fn loaded(store: &Store) -> Arc<Handle> {
    let h = crate::default_filter();
    let from = crate::StoreFilter::read(store).unwrap();
    crate::load_filter(&h, &from);
    Arc::new(h)
}

fn ctx(filter: &Handle) -> Backfill<'_> {
    Backfill {
        filter: Some(filter),
        sealer: None,
        quarantine_secs: 86_400,
        adult: AdultSources::default(),
    }
}

/// The re-judge of every stored torrent, to its end.
fn rejudge_all(store: &mut Store, filter: &Handle) {
    for _ in 0..10_000 {
        match crate::core_rejudge::rejudge_stored(store, filter, 256, &ctx(filter), &|_, _| {})
            .unwrap()
        {
            None => return,
            Some(b) if b.finished => return,
            Some(_) => {}
        }
    }
    panic!("the re-judge didn't end");
}

/// Today's filter on every torrent waiting, to the last.
fn judge_waiting(store: &mut Store, filter: &Handle) -> usize {
    let mut judged = 0;
    let mut after = 0;
    for _ in 0..10_000 {
        if store.list_pending_count().unwrap() == 0 {
            return judged;
        }
        match crate::core_rejudge::judge_pending(
            store,
            filter,
            after,
            256,
            &ctx(filter),
            &|_, _| {},
        )
        .unwrap()
        {
            None => return judged,
            Some(p) => {
                judged += p.judged;
                after = if p.wrapped { 0 } else { p.last };
            }
        }
    }
    panic!("the torrents waiting weren't all judged");
}

fn waiting(store: &Store, id: i64) -> bool {
    store
        .torrent_any(id)
        .unwrap()
        .is_some_and(|r| r.flags & flags::LIST_PENDING != 0)
}

/// Each torrent's verdict: gone (held), or its filter marks.
fn verdicts(store: &Store, ids: &[i64]) -> Vec<Option<i64>> {
    const MARKS: i64 = flags::HIDDEN | flags::DEMOTED | flags::FLAGGED | flags::LIST_PENDING;
    ids.iter()
        .map(|id| store.torrent_any(*id).unwrap().map(|r| r.flags & MARKS))
        .collect()
}

/// A judged library, covered under its engine: as a completed re-judge
/// leaves it.
fn judged_and_covered(store: &mut Store) {
    let filter = loaded(store);
    rejudge_all(store, &filter);
    let engine = filter.current();
    assert!(
        store
            .seed_pack_scan_covered(&target(&engine), engine.core_epoch)
            .unwrap(),
        "covered"
    );
}

const WORDS: &[&str] = &[
    "Film",
    "2021",
    "1080p",
    "720p",
    "WEB-DL",
    "BluRay",
    "x264",
    "-GRP",
    "Crack",
    "keygen",
    "Spotify",
    "Premium",
    "Free",
    "Robux",
    "Generator",
    "HDCAM",
    "TS",
    "www.site.com",
    "[site.org]",
    "password",
    "Setup",
    "codec",
    "Album",
    "FLAC",
    "S01E02",
    "Editor",
    "v2.1",
    "x64",
    "trailer",
    "sample",
    "survey",
    "unlock",
];

const EXTS: &[&str] = &[
    "mkv", "mp4", "exe", "scr", "url", "rar", "txt", "nfo", "mp3", "jpg", "iso", "pdf", "mp4.exe",
    "bat", "sfv", "r00",
];

const SIZES: &[u64] = &[0, 10, 64 * 1024 - 1, (40 << 20) - 1, 700 << 20];

#[derive(Debug, Clone)]
struct Torrent {
    name: String,
    files: Vec<(String, u64)>,
}

fn text(max: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(WORDS), 1..max).prop_map(|w| w.join("."))
}

fn torrent() -> impl Strategy<Value = Torrent> {
    (
        text(6),
        prop::collection::vec(
            (
                text(3),
                prop::sample::select(EXTS),
                prop::sample::select(SIZES),
            ),
            1..4,
        ),
    )
        .prop_map(|(name, files)| Torrent {
            name,
            files: files
                .into_iter()
                .map(|(stem, ext, size)| (format!("{stem}.{ext}"), size))
                .collect(),
        })
}

/// A change that makes the packs hold more, and nothing less.
#[derive(Debug, Clone)]
enum Change {
    Pack(&'static str),
    /// An override at drop on a rule of a pack that's on.
    Drop(&'static str),
}

const PACKS: &[&str] = &[
    "malware",
    "lures",
    "fakes",
    "spam",
    "scams",
    "unauthorised-copy",
];
const DROPS: &[&str] = &["MW-2", "LU-3", "SP-1", "SC-1", "UC-1", "FK-5"];

fn change() -> impl Strategy<Value = Change> {
    prop_oneof![
        prop::sample::select(PACKS).prop_map(Change::Pack),
        prop::sample::select(DROPS).prop_map(Change::Drop),
    ]
}

/// The store before the change: `on` packs switched on, the corpus
/// stored and judged.
fn library(corpus: &[Torrent], on: &[&str]) -> (Store, Vec<i64>) {
    let mut s = memory();
    for p in PACKS {
        s.set_pack_switch(p, on.contains(p)).unwrap();
    }
    let ids = corpus
        .iter()
        .enumerate()
        .map(|(i, t)| add(&mut s, &t.name, &t.files, i as u32))
        .collect();
    (s, ids)
}

fn apply(store: &mut Store, change: &Change) {
    match change {
        Change::Pack(p) => store.set_pack_switch(p, true).unwrap(),
        Change::Drop(rule) => {
            let base = Manifest::current_version(rule);
            store
                .set_pack_override_strengthening(rule, Some(&format!("1\n{base}\ndrop")))
                .unwrap()
        }
    }
}

struct Manifest;

impl Manifest {
    fn current_version(rule: &str) -> u32 {
        let r = PackRule::from_id(rule).unwrap();
        lodestar_filter::packs::manifest::Manifest::builtin()
            .entry(r)
            .current()
            .version
    }
}

/// The equivalence for one corpus and change: the scan and the judgment
/// of what it put aside leave every torrent as the re-judge of every
/// stored torrent does. Returns how many torrents the scan put aside.
fn equivalent(corpus: &[Torrent], on: &[&str], change: &Change) -> Result<usize, String> {
    // By the re-judge of every stored torrent: nothing covered.
    let (mut full, ids) = library(corpus, on);
    let f = loaded(&full);
    rejudge_all(&mut full, &f);
    apply(&mut full, change);
    if full.pack_scan_covered().unwrap().is_some() {
        return Err("covered with no scan".into());
    }
    let f = loaded(&full);
    rejudge_all(&mut full, &f);
    // By the scan: covered, so the change puts no re-judge due.
    let (mut scanned, same) = library(corpus, on);
    assert_eq!(ids, same);
    judged_and_covered(&mut scanned);
    apply(&mut scanned, change);
    let filter = loaded(&scanned);
    let engine = filter.current();
    if scanned
        .core_rejudge_due(lodestar_filter::CORE_VERSION)
        .unwrap()
        .is_some()
    {
        return Err("a strengthening change put the re-judge due".into());
    }
    look(&mut scanned, &engine, false).unwrap();
    scan_to_end(&mut scanned, &engine, &ctx(&filter)).unwrap();
    let aside = scanned.list_pending_count().unwrap() as usize;
    judge_waiting(&mut scanned, &filter);
    let (a, b) = (verdicts(&full, &ids), verdicts(&scanned, &ids));
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        if x != y {
            return Err(format!(
                "{:?}: by the re-judge {x:?}, by the scan {y:?}",
                corpus[i]
            ));
        }
    }
    Ok(aside)
}

fn library_strategy() -> impl Strategy<Value = (Vec<Torrent>, Vec<&'static str>, Change)> {
    (
        prop::collection::vec(torrent(), 200),
        prop::sample::subsequence(PACKS, 0..3),
        change(),
    )
}

fn equivalence_cases() -> u32 {
    std::env::var("CHANGE_SCAN_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(equivalence_cases()))]

    /// A change that makes the packs hold more, handled by the scan and
    /// the judgment of what it put aside, leaves every torrent's verdict
    /// exactly as the re-judge of every stored torrent leaves it.
    #[test]
    fn the_scan_judges_as_the_re_judge((corpus, on, change) in library_strategy()) {
        if let Err(e) = equivalent(&corpus, &on, &change) {
            prop_assert!(false, "{:?}: {}", change, e);
        }
    }
}

/// More cases: `CHANGE_SCAN_CASES=2000 cargo test -p lodestar-pipeline
/// --lib change_scan -- --ignored`.
#[test]
#[ignore = "long: run with CHANGE_SCAN_CASES"]
fn the_scan_judges_as_the_re_judge_at_length() {
    let mut runner = TestRunner::deterministic();
    let strategy = library_strategy();
    for _ in 0..equivalence_cases() {
        let (corpus, on, change) = strategy.new_tree(&mut runner).unwrap().current();
        equivalent(&corpus, &on, &change).unwrap_or_else(|e| panic!("{change:?}: {e}"));
    }
}

/// The torrents of the end-to-end tests: one of each kind a malware rule
/// holds, and many that no malware rule can hold.
fn malware_library(store: &mut Store) -> (Vec<i64>, Vec<i64>) {
    let f = |files: &[(&str, u64)]| -> Vec<(String, u64)> {
        files.iter().map(|(p, s)| ((*p).to_owned(), *s)).collect()
    };
    let mut held = Vec::new();
    let mut plain = Vec::new();
    for i in 0..300u32 {
        let id = match i % 50 {
            0 => {
                let id = add(
                    store,
                    &format!("Film.{i}.2021.1080p"),
                    &f(&[("film.mp4.exe", 900)]),
                    i,
                );
                held.push(id);
                id
            }
            1 => {
                let id = add(
                    store,
                    &format!("Album {i}"),
                    &f(&[("a.mp3", 9 << 20), ("x.scr", 1)]),
                    i,
                );
                held.push(id);
                id
            }
            _ => {
                let id = add(
                    store,
                    &format!("Walk.{i}.2021.1080p.WEB-DL"),
                    &f(&[("walk.mkv", 900 << 20)]),
                    i,
                );
                plain.push(id);
                id
            }
        };
        let _ = id;
    }
    (held, plain)
}

/// Turns the writer's side until the scan under way ends, with a deadline.
fn run(scan: &mut ChangeScan, store: &mut Store, filter: &Arc<Handle>, setup: &Setup) -> Turn {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let turn = scan
            .turn(store, &filter.current(), false, Some(setup))
            .unwrap();
        if turn.finished
            || turn.stopped
            || (!scan.scanning() && store.pack_scan().unwrap().is_none())
        {
            return turn;
        }
        assert!(Instant::now() < deadline, "the scan didn't end");
        std::thread::yield_now();
    }
}

fn setup(dir: &tempfile::TempDir, filter: &Arc<Handle>) -> Setup {
    Setup {
        readers: 2,
        chunk: 16,
        ..Setup::new(
            dir.path().join("t.db"),
            StoreConfig::default(),
            filter.clone(),
        )
    }
}

#[test]
fn every_match_is_put_aside_and_judged_and_nothing_else_is() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    let (held, plain) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_none()
    );
    let filter = loaded(&store);
    let mut scan = ChangeScan::new();
    let turn = run(&mut scan, &mut store, &filter, &setup(&dir, &filter));
    assert!(turn.finished);
    scan.stop();
    // Every torrent a malware rule holds waits; no other does.
    assert!(held.iter().all(|id| waiting(&store, *id)));
    assert!(plain.iter().all(|id| !waiting(&store, *id)));
    // Judged by today's filter: what malware holds is gone, and only the
    // torrents put aside were judged.
    let judged = judge_waiting(&mut store, &filter);
    assert_eq!(judged, held.len());
    assert!(held.iter().all(|id| {
        store
            .torrent_any(*id)
            .unwrap()
            .is_none_or(|r| r.flags & flags::HIDDEN != 0 && r.flags & flags::LIST_PENDING == 0)
    }));
    assert!(plain.iter().all(|id| store.torrent(*id).unwrap().is_some()));
    // What's covered is the engine's state.
    assert_eq!(
        store.pack_scan_covered().unwrap(),
        Some(target(&filter.current()))
    );
}

#[test]
fn a_second_change_mid_scan_starts_it_again() {
    let mut store = memory();
    store.set_pack_switch("malware", false).unwrap();
    store.set_pack_switch("lures", false).unwrap();
    let (held, _) = malware_library(&mut store);
    let f = |p: &str, s: u64| vec![(p.to_owned(), s)];
    let lure = add(&mut store, "Film 2021 1080p", &f("site.url", 1), 9_000);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let first = look(&mut store, &filter.current(), false).unwrap().unwrap();
    // Part way through.
    store
        .pack_scan_progress(first.generation, &[], &[], held[2])
        .unwrap();
    store.set_pack_switch("lures", true).unwrap();
    let filter = loaded(&store);
    let second = look(&mut store, &filter.current(), false).unwrap().unwrap();
    assert_eq!(second.generation, first.generation + 1);
    assert_eq!(second.through, 0);
    assert_eq!(rules(second.rules).len(), rules(first.rules).len() + 4);
    assert!(scan_to_end(&mut store, &filter.current(), &ctx(&filter)).unwrap());
    assert!(held.iter().all(|id| waiting(&store, *id)));
    assert!(waiting(&store, lure));
}

#[test]
fn a_reader_that_fails_puts_its_chunks_aside_and_the_re_judge_stands_for_the_scan() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    let (held, plain) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let setup = Setup {
        readers: 1,
        fail_chunks: true,
        ..setup(&dir, &filter)
    };
    let mut scan = ChangeScan::new();
    let turn = run(&mut scan, &mut store, &filter, &setup);
    assert!(turn.stopped);
    scan.stop();
    // A failed chunk is put aside whole.
    let first = held.iter().chain(&plain).copied().min().unwrap();
    assert!(waiting(&store, first));
    // Stopped: the re-judge of every stored torrent is due.
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_some()
    );
    assert_eq!(store.pack_scan().unwrap(), None);
}

#[test]
fn readers_that_wont_open_stop_the_scan() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let setup = Setup {
        no_open: true,
        ..setup(&dir, &filter)
    };
    let mut scan = ChangeScan::new();
    let turn = run(&mut scan, &mut store, &filter, &setup);
    assert!(turn.stopped);
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_check_that_panics_counts_as_a_match() {
    let mut store = memory();
    store.set_pack_switch("malware", false).unwrap();
    let (_, plain) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    look(&mut store, &filter.current(), false).unwrap();
    test_hooks::PANIC_ON.with(|p| p.set(Some(plain[7])));
    scan_to_end(&mut store, &filter.current(), &ctx(&filter)).unwrap();
    test_hooks::PANIC_ON.with(|p| p.set(None));
    assert!(waiting(&store, plain[7]));
    assert!(!waiting(&store, plain[8]));
}

#[test]
fn a_scan_goes_on_after_a_stop_and_starts_again_for_a_change_made_while_down() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    let (held, _) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let setup = Setup {
        readers: 1,
        chunk: 8,
        ..setup(&dir, &filter)
    };
    // Read part way, then stop.
    let mut scan = ChangeScan::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    let generation = loop {
        scan.turn(&mut store, &filter.current(), false, Some(&setup))
            .unwrap();
        let s = store.pack_scan().unwrap().unwrap();
        if s.through > 0 {
            break s.generation;
        }
        assert!(Instant::now() < deadline, "no progress");
        std::thread::yield_now();
    };
    scan.stop();
    drop(scan);
    let stopped_at = store.pack_scan().unwrap().unwrap();
    assert!(stopped_at.through < stopped_at.top);
    // Started again: on from where it stood, the same generation.
    let mut again = ChangeScan::new();
    again
        .turn(&mut store, &filter.current(), false, Some(&setup))
        .unwrap();
    let resumed = store.pack_scan().unwrap().unwrap();
    assert_eq!(resumed.generation, generation);
    assert!(resumed.through >= stopped_at.through);
    again.stop();
    // A change while down: the next start finds the state differs from the
    // scan's and starts again from the first torrent.
    let base = Manifest::current_version("MW-1");
    store
        .set_pack_override_strengthening("MW-1", Some(&format!("1\n{base}\ndrop")))
        .unwrap();
    let filter = loaded(&store);
    let mut third = ChangeScan::new();
    third
        .turn(&mut store, &filter.current(), false, Some(&setup))
        .unwrap();
    let restarted = store.pack_scan().unwrap().unwrap();
    assert_eq!(restarted.generation, generation + 1);
    assert!(
        restarted.through < stopped_at.through
            || restarted.through == 0
            || restarted.top == restarted.through
    );
    let turn = run(&mut third, &mut store, &filter, &setup);
    assert!(turn.finished);
    third.stop();
    assert!(held.iter().all(|id| waiting(&store, *id)));
}

#[test]
fn the_core_goes_first_and_the_scan_holds_no_read_while_it_waits() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let setup = Setup {
        readers: 2,
        chunk: 4,
        ..setup(&dir, &filter)
    };
    let mut scan = ChangeScan::new();
    scan.turn(&mut store, &filter.current(), false, Some(&setup))
        .unwrap();
    // A pass put due while chunks are in flight.
    scan.permit.set_core(true);
    store.set_pack_override("MW-1", Some("1\n1\nflag")).unwrap();
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_some()
    );
    // The readers finish what they hold and wait with no read open: a
    // checkpoint that needs every reader out of the WAL completes.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let busy: i64 = store
            .connection()
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
            .unwrap();
        if busy == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "a reader held a read");
        std::thread::yield_now();
    }
    // The core's pass runs meanwhile, to its end, with the readers waiting.
    let f = loaded(&store);
    rejudge_all(&mut store, &f);
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_none()
    );
    // The pass took the scan away: its next turn records nothing and stops
    // following it.
    scan.permit.set_core(false);
    scan.turn(&mut store, &filter.current(), true, Some(&setup))
        .unwrap();
    scan.stop();
    assert_eq!(store.pack_scan().unwrap(), None);
}

#[test]
fn a_mixed_change_takes_the_re_judge_of_every_stored_torrent() {
    let mut store = memory();
    store.set_pack_switch("malware", false).unwrap();
    malware_library(&mut store);
    judged_and_covered(&mut store);
    // A pack switched on with versions that change: the re-judge, no scan.
    store
        .write_pack_versions([Some("MW-1@1"), Some("MW-1@1")], Some(("malware", true)))
        .unwrap();
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_some()
    );
    let filter = loaded(&store);
    assert_eq!(look(&mut store, &filter.current(), true).unwrap(), None);
    assert_eq!(store.pack_scan_covered().unwrap(), None);
}

#[test]
fn the_permit_waits_for_the_core_and_lets_a_stop_through() {
    let permit = Arc::new(HeavyPermit::default());
    let stop = Arc::new(AtomicBool::new(false));
    permit.set_core(true);
    let (p, s) = (permit.clone(), stop.clone());
    let waiter = std::thread::spawn(move || p.wait_free(&s));
    stop.store(true, Ordering::Release);
    assert!(!waiter.join().unwrap());
    stop.store(false, Ordering::Release);
    let (p, s) = (permit.clone(), stop.clone());
    let waiter = std::thread::spawn(move || p.wait_free(&s));
    permit.set_core(false);
    assert!(waiter.join().unwrap());
    let _ = Map::<i64, i64>::new();
}

/// The scan records only how far it has read without a gap: a chunk read
/// ahead of one not back yet waits for it.
#[test]
fn progress_never_passes_a_chunk_not_back() {
    let mut store = memory();
    store.set_pack_switch("malware", false).unwrap();
    let (held, _) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let mut scan = ChangeScan::new();
    scan.inline = false;
    scan.turn(&mut store, &filter.current(), false, None)
        .unwrap();
    let s = store.pack_scan().unwrap().unwrap();
    let chunk = |from: i64, to: i64, hits: Vec<i64>| Posted {
        generation: s.generation,
        from,
        to,
        hits,
        failed: false,
    };
    // The second and third chunks are back; the first isn't.
    scan.absorb(
        vec![chunk(16, 32, vec![held[1]]), chunk(32, 48, vec![])],
        s.generation,
    );
    scan.turn(&mut store, &filter.current(), false, None)
        .unwrap();
    let progress = store.pack_scan().unwrap().unwrap();
    assert_eq!(progress.through, 0, "a chunk not back yet");
    // What they found is put aside all the same.
    assert!(waiting(&store, held[1]));
    scan.absorb(vec![chunk(0, 16, vec![held[0]])], s.generation);
    scan.turn(&mut store, &filter.current(), false, None)
        .unwrap();
    assert_eq!(store.pack_scan().unwrap().unwrap().through, 48);
    assert!(waiting(&store, held[0]));
    // A chunk of another generation is dropped.
    scan.absorb(
        vec![Posted {
            generation: s.generation + 1,
            from: 48,
            to: s.top,
            hits: vec![],
            failed: false,
        }],
        s.generation,
    );
    scan.turn(&mut store, &filter.current(), false, None)
        .unwrap();
    assert_eq!(store.pack_scan().unwrap().unwrap().through, 48);
}
