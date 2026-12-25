//! Rules with relative dates follow the clock: each tick puts aside the
//! stored torrents whose discovery time crossed a date in a query where
//! that can hold them more, and the writer's judgment of what waits
//! serves each one the filter doesn't hold.
//!
//! The judgments read the system clock, so each torrent here crossed its
//! date earlier than the clock; the entries are written to the store
//! directly, as if the torrents were judged ahead of their crossing.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use lodestar_api::filters::{DatesRetry, FiltersApi};
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_filter::{Action, Handle};
use lodestar_metainfo::Info;
use lodestar_pipeline::core_rejudge;
use lodestar_pipeline::enrich::Backfill;
use lodestar_search::query::{DateField, When};
use lodestar_search::{Node, SearchIndex, index_dir};
use lodestar_store::{
    CORE_AFTER_KEY, CORE_EPOCH_KEY, CORE_GATE_AFTER_KEY, DatesDone, FILTER_CLOCK_DATES_KEY,
    FILTER_CLOCK_DATES_THROUGH_KEY, NewTorrent, SourceId, Store, StoreConfig, flags,
};

const DAY: i64 = 86_400;

/// The system clock.
fn clock() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn raw(name: &str) -> Vec<u8> {
    let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    to_vec(&OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(1 << 30)),
            (b"name".to_vec(), b(name)),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 16)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .collect(),
    ))
}

/// The search one tick runs: the torrents discovered in a 60 s band, `s`
/// back from the tick, for each of three bounds, as one query.
fn band(now: i64) -> Node {
    Node::Or {
        of: [7, 30, 365]
            .iter()
            .map(|d| Node::Date {
                field: DateField::Discovered,
                from: Some(When::At(now - d * DAY - 59)),
                to: Some(When::At(now - d * DAY)),
            })
            .collect(),
    }
}

/// The cost of a tick's search (`CLOCK_DATES_N` torrents, discovered
/// evenly over two years).
#[test]
#[ignore = "a measurement: run by hand, in release"]
fn cost_of_a_ticks_search() {
    let n: usize = std::env::var("CLOCK_DATES_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000_000);
    let now = 1_800_000_000;
    let span = 730 * DAY;
    let tmp = tempfile::tempdir().unwrap();
    let mut store = Store::open(tmp.path().join("s.db"), StoreConfig::default()).unwrap();
    store.register_source("dht", "1", 1).unwrap();
    for chunk in (0..n).collect::<Vec<_>>().chunks(10_000) {
        let raws: Vec<Vec<u8>> = chunk
            .iter()
            .map(|i| raw(&format!("Measured.Item.{i}")))
            .collect();
        let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
        let batch: Vec<NewTorrent<'_>> = infos
            .iter()
            .zip(&raws)
            .zip(chunk)
            .map(|((info, raw), &i)| {
                let at = now - span + (i as i64 * span) / n as i64;
                NewTorrent {
                    info,
                    raw_info: Some(raw),
                    discovered_at: at,
                    metadata_at: at,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                }
            })
            .collect();
        store.insert(&batch).unwrap();
    }
    let index = SearchIndex::open(&index_dir(tmp.path())).unwrap();
    let mut w = index.writer(64 << 20).unwrap();
    while w.catch_up(&mut store, 50_000).unwrap() > 0 {}
    w.commit().unwrap();
    w.finish().unwrap();
    let mut search = Vec::new();
    let mut found = Vec::new();
    for k in 0..300 {
        let tick = now - k * 60;
        let compiled = index.query(&band(tick), tick);
        let t = Instant::now();
        let (ids, truncated) = index
            .matching_ids(&compiled, lodestar_store::MAX_ASIDE)
            .unwrap();
        search.push(t.elapsed().as_secs_f64() * 1000.0);
        assert!(!truncated);
        found.push(ids.len());
    }
    // The whole tick: the rule set read, the search, and the write that
    // puts the crossed torrents aside, for hide rules on the three ages.
    let api = FiltersApi {
        store: Arc::new(Mutex::new(store)),
        engine: Arc::new(lodestar_pipeline::default_filter()),
        held: Default::default(),
        sealer: None,
        ips: Default::default(),
        index: Some(index.into()),
        reenrich: Arc::new(AtomicBool::new(false)),
        jobs: Default::default(),
        quarantine_secs: 30 * DAY,
        shutdown: Default::default(),
        adult_sources: 0,
    };
    for d in [7, 30, 365] {
        hide(&api, &format!("discovered:>{d}d"), None);
    }
    let start = now - 300 * 60;
    api.clock_tick(start).unwrap();
    let mut ticks = Vec::new();
    for k in 1..=300 {
        let t = Instant::now();
        let r = api.clock_tick(start + k * 60).unwrap();
        ticks.push(t.elapsed().as_secs_f64() * 1000.0);
        assert!(matches!(r.dates, DatesDone::Aside(_)), "{r:?}");
    }
    let pct = |v: &mut Vec<f64>, p: f64| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v[((v.len() as f64 * p) as usize).min(v.len() - 1)]
    };
    println!(
        "n={n} search_p50_ms={:.3} search_p99_ms={:.3} tick_p50_ms={:.3} tick_p99_ms={:.3} \
         band_mean={:.1} band_max={}",
        pct(&mut search, 0.50),
        pct(&mut search, 0.99),
        pct(&mut ticks, 0.50),
        pct(&mut ticks, 0.99),
        found.iter().sum::<usize>() as f64 / found.len() as f64,
        found.iter().max().unwrap(),
    );
}

/// The API over a store of `torrents` (name, discovery time), indexed;
/// the stored ids in order.
fn setup(torrents: &[(&str, i64)]) -> (FiltersApi, Vec<i64>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    store.register_source("dht", "1", 1).unwrap();
    let ids = torrents
        .iter()
        .map(|&(name, at)| {
            let raw = raw(name);
            let info = Info::parse(&raw).unwrap();
            store
                .insert(&[NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: at,
                    metadata_at: at,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                }])
                .unwrap()[0]
                .id()
        })
        .collect();
    drop(store);
    (api_over(&db), ids, dir)
}

fn api_over(db: &std::path::Path) -> FiltersApi {
    let mut store = Store::open(db, StoreConfig::default()).unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    while w.catch_up(&mut store, 10_000).unwrap() > 0 {}
    w.commit().unwrap();
    FiltersApi {
        store: Arc::new(Mutex::new(store)),
        engine: Arc::new(lodestar_pipeline::default_filter()),
        held: Default::default(),
        sealer: None,
        ips: Default::default(),
        index: Some(index.into()),
        reenrich: Arc::new(AtomicBool::new(false)),
        jobs: Default::default(),
        quarantine_secs: 30 * DAY,
        shutdown: Default::default(),
        adult_sources: 0,
    }
}

/// A hide rule on `query`, written to the store (the next tick loads it);
/// its id.
fn hide(api: &FiltersApi, query: &str, unless: Option<&str>) -> i64 {
    api.store
        .lock()
        .unwrap()
        .add_rule(query, Action::Hide.code(), None, unless)
        .unwrap()
}

fn served(api: &FiltersApi, id: i64) -> bool {
    api.store.lock().unwrap().torrent(id).unwrap().is_some()
}

fn hidden(api: &FiltersApi, id: i64) -> bool {
    let store = api.store.lock().unwrap();
    store.torrent(id).unwrap().unwrap().flags & flags::HIDDEN != 0
}

fn shown(api: &FiltersApi, id: i64) -> bool {
    served(api, id) && !hidden(api, id)
}

fn setting(api: &FiltersApi, key: &str) -> Option<i64> {
    api.store.lock().unwrap().setting_i64(key).unwrap()
}

/// Judges what waits, as the writer does.
fn judge_waiting(api: &FiltersApi) {
    let handle: &Handle = &api.engine;
    let ctx = Backfill {
        filter: Some(handle),
        quarantine_secs: 30 * DAY,
        ..Backfill::default()
    };
    let mut store = api.store.lock().unwrap();
    let mut after = 0;
    for _ in 0..16 {
        let Some(b) =
            core_rejudge::judge_pending(&mut store, handle, after, 64, &ctx, None, &|_, _| {})
                .unwrap()
        else {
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

/// The tick that first applies relative dates, at `at`: what crossed
/// earlier is judged by the re-judge of every stored torrent.
fn first_tick(api: &FiltersApi, at: i64) {
    let t = api.clock_tick(at).unwrap();
    assert_eq!(t.dates, DatesDone::Rejudged);
    assert_eq!(setting(api, FILTER_CLOCK_DATES_KEY), Some(1));
}

/// A hide rule on torrents older than 30 days holds one at the tick in
/// whose window it crossed, not earlier; the second on either side of the
/// date counts as the filter reads it.
#[test]
fn an_older_than_rule_holds_a_torrent_at_the_tick_it_crosses() {
    let t1 = clock();
    let t0 = t1 - 120;
    let (api, ids, _dir) = setup(&[
        ("Crossed Item", t1 - 30 * DAY - 60),
        ("Young Item", t1 - 30 * DAY + 3600),
        ("Edge Item", t1 - 30 * DAY),
        ("Past Edge Item", t1 - 30 * DAY + 1),
    ]);
    hide(&api, "discovered:>30d", None);
    first_tick(&api, t0);
    // Its date isn't in this window yet.
    assert_eq!(api.clock_tick(t0 + 30).unwrap().dates, DatesDone::Aside(0));
    assert!(shown(&api, ids[0]));
    let t = api.clock_tick(t1).unwrap();
    assert_eq!(t.dates, DatesDone::Aside(2), "crossed, and on the date");
    assert!(!served(&api, ids[0]) && !served(&api, ids[2]));
    assert!(shown(&api, ids[1]) && shown(&api, ids[3]));
    judge_waiting(&api);
    assert!(hidden(&api, ids[0]) && hidden(&api, ids[2]));
    assert!(shown(&api, ids[1]) && shown(&api, ids[3]));
}

/// An exception, an *Always allow* entry and an `unless`, each for
/// torrents newer than 7 days, stop releasing one that grew older.
#[test]
fn a_newer_than_release_stops_releasing_a_torrent_that_crosses() {
    let t1 = clock();
    let t0 = t1 - 120;
    for how in ["exception", "allow", "unless"] {
        let (api, ids, _dir) =
            setup(&[("Garden Old", t1 - 7 * DAY - 60), ("Garden New", t1 - 3600)]);
        let rule = hide(
            &api,
            "garden",
            (how == "unless").then_some("discovered:<7d"),
        );
        {
            let mut store = api.store.lock().unwrap();
            match how {
                "exception" => {
                    store
                        .add_exception(
                            &format!("U-{rule}"),
                            lodestar_filter::load::KIND_QUERY,
                            b"discovered:<7d",
                        )
                        .unwrap();
                }
                "allow" => {
                    store.add_allow("discovered:<7d").unwrap();
                }
                _ => {}
            }
        }
        first_tick(&api, t0);
        assert_eq!(
            api.clock_tick(t1).unwrap().dates,
            DatesDone::Aside(1),
            "{how}"
        );
        assert!(!served(&api, ids[0]), "{how}");
        judge_waiting(&api);
        assert!(hidden(&api, ids[0]), "{how}");
        assert!(shown(&api, ids[1]), "{how}");
    }
}

/// A crossing that can only release puts nothing aside: a hide rule on
/// torrents newer than 7 days lets one go as it grows older, and the
/// re-judge of every stored torrent finds it.
#[test]
fn a_crossing_that_only_releases_puts_nothing_aside() {
    let t1 = clock();
    let (api, ids, _dir) = setup(&[("Leaving Item", t1 - 7 * DAY - 60)]);
    hide(&api, "discovered:<7d", None);
    let t = api.clock_tick(t1 - 120).unwrap();
    assert_eq!(t.dates, DatesDone::Nothing, "no date can hold more");
    assert_eq!(api.clock_tick(t1).unwrap().dates, DatesDone::Nothing);
    assert!(served(&api, ids[0]));
}

/// A negated date counts the other way: `-discovered:<7d` holds one as it
/// grows older.
#[test]
fn a_negated_date_holds_as_its_torrent_crosses() {
    let t1 = clock();
    let (api, ids, _dir) = setup(&[("Garden Old", t1 - 7 * DAY - 60)]);
    hide(&api, "garden -discovered:<7d", None);
    first_tick(&api, t1 - 120);
    assert_eq!(api.clock_tick(t1).unwrap().dates, DatesDone::Aside(1));
    judge_waiting(&api);
    assert!(hidden(&api, ids[0]));
}

/// What crossed while the server was down is put aside by the first tick
/// after a restart.
#[test]
fn a_restart_applies_the_crossings_meanwhile() {
    let t1 = clock();
    let (api, ids, dir) = setup(&[("Crossed Item", t1 - 30 * DAY - 60)]);
    hide(&api, "discovered:>30d", None);
    first_tick(&api, t1 - 3600);
    drop(api);
    let api = api_over(&dir.path().join("t.db"));
    assert_eq!(api.clock_tick(t1).unwrap().dates, DatesDone::Aside(1));
    assert!(!served(&api, ids[0]));
}

/// A clock set back: what crossed which way is unknown, so a re-judge of
/// every stored torrent starts afresh, and the window moves back with the
/// clock, so the next tick covers the crossings after it again.
#[test]
fn a_clock_set_back_covers_the_crossings_again() {
    let t1 = clock();
    let (api, ids, _dir) = setup(&[("Crossed Item", t1 - 30 * DAY - 60)]);
    hide(&api, "discovered:>30d", None);
    first_tick(&api, t1 - 120);
    assert_eq!(
        api.clock_tick(t1 + 3600).unwrap().dates,
        DatesDone::Aside(1)
    );
    judge_waiting(&api);
    assert!(hidden(&api, ids[0]));
    let back = api.clock_tick(t1 - 120).unwrap();
    assert!(back.behind_from.is_some());
    assert_eq!(back.dates, DatesDone::Rejudged);
    assert_eq!(
        setting(&api, FILTER_CLOCK_DATES_THROUGH_KEY),
        Some(t1 - 120)
    );
    assert_eq!(
        api.clock_tick(t1).unwrap().dates,
        DatesDone::Aside(1),
        "covered again"
    );
}

/// The first tick that applies relative dates puts the re-judge of every
/// stored torrent due when a date can hold more, once; with none, it only
/// records that it ran.
#[test]
fn the_first_tick_rejudges_once_when_a_date_can_hold_more() {
    let t1 = clock();
    let (api, _ids, _dir) = setup(&[("Item", t1 - DAY)]);
    hide(&api, "movie", None);
    let epoch = setting(&api, CORE_EPOCH_KEY);
    let t = api.clock_tick(t1 - 120).unwrap();
    assert_eq!(t.dates, DatesDone::Nothing);
    assert_eq!(setting(&api, FILTER_CLOCK_DATES_KEY), Some(1));
    assert_eq!(setting(&api, CORE_EPOCH_KEY), epoch);
    hide(&api, "discovered:>30d", None);
    assert_ne!(
        api.clock_tick(t1).unwrap().dates,
        DatesDone::Rejudged,
        "once only"
    );

    let (api, _ids, _dir) = setup(&[("Item", t1 - DAY)]);
    hide(&api, "discovered:>30d", None);
    let epoch = setting(&api, CORE_EPOCH_KEY).unwrap_or(0);
    first_tick(&api, t1 - 120);
    assert!(setting(&api, CORE_EPOCH_KEY).unwrap_or(0) > epoch);
}

/// With no index, no search can be made: the dates' window stays for the
/// next tick, and a re-judge of every stored torrent starts, but one under
/// way is never started again.
#[test]
fn without_an_index_a_rejudge_runs_and_is_never_restarted() {
    let t1 = clock();
    let (mut api, _ids, _dir) = setup(&[("Crossed Item", t1 - 30 * DAY - 60)]);
    hide(&api, "discovered:>30d", None);
    first_tick(&api, t1 - 300);
    rejudge_all(&api);
    api.index = None;
    let t = api.clock_tick(t1 - 240).unwrap();
    assert_eq!(t.dates_retry, Some(DatesRetry::NoIndex));
    assert_eq!(t.dates, DatesDone::Rejudged);
    assert_eq!(
        setting(&api, FILTER_CLOCK_DATES_THROUGH_KEY),
        Some(t1 - 300)
    );
    // The pass moves on; the next tick leaves it where it is.
    api.store
        .lock()
        .unwrap()
        .set_setting_i64(CORE_AFTER_KEY, 1)
        .unwrap();
    let t = api.clock_tick(t1).unwrap();
    assert_eq!(t.dates, DatesDone::Running);
    assert_eq!(setting(&api, CORE_AFTER_KEY), Some(1));
    assert_eq!(
        setting(&api, FILTER_CLOCK_DATES_THROUGH_KEY),
        Some(t1 - 300)
    );
}

/// A relative date in an override, with no index: the core is gated with
/// the re-judge that starts, once, and the gate shows as the core
/// re-judge's progress (Insights' core-gate exception).
#[test]
fn an_override_date_without_an_index_gates_once_with_the_rejudge() {
    let t1 = clock();
    let (mut api, _ids, _dir) = setup(&[("Garden Item", t1 - DAY)]);
    hide(&api, "garden", None);
    api.store
        .lock()
        .unwrap()
        .add_override(
            lodestar_filter::load::KIND_QUERY,
            b"garden",
            0,
            Some("discovered:<7d"),
            t1 - DAY,
            None,
            None,
        )
        .unwrap();
    first_tick(&api, t1 - 300);
    rejudge_all(&api);
    api.index = None;
    let t = api.clock_tick(t1 - 240).unwrap();
    assert_eq!(t.dates, DatesDone::Gated);
    let gate = api.store.lock().unwrap().core_gate_progress().unwrap();
    assert!(gate.is_some(), "shown as the core re-judge's progress");
    api.store
        .lock()
        .unwrap()
        .set_setting_i64(CORE_GATE_AFTER_KEY, 1)
        .unwrap();
    assert_eq!(api.clock_tick(t1).unwrap().dates, DatesDone::Running);
    assert_eq!(
        setting(&api, CORE_GATE_AFTER_KEY),
        Some(1),
        "not gated again"
    );
}

/// Runs the re-judge of every stored torrent to its end, as the writer
/// does.
fn rejudge_all(api: &FiltersApi) {
    let handle: &Handle = &api.engine;
    let ctx = Backfill {
        filter: Some(handle),
        quarantine_secs: 30 * DAY,
        ..Backfill::default()
    };
    let mut store = api.store.lock().unwrap();
    for _ in 0..10_000 {
        match core_rejudge::rejudge_stored(&mut store, handle, 64, &ctx, &|_, _| {}).unwrap() {
            Some(b) if !b.finished => {}
            _ => return,
        }
    }
    panic!("the re-judge ends");
}

/// An Is adult classification rule on torrents older than 30 days, and a
/// Not adult one on torrents newer than 7 days, each put aside a torrent
/// that crosses: classified again, it may be held as Adult.
#[test]
fn classification_rules_put_aside_a_torrent_that_crosses() {
    let t1 = clock();
    for (query, adult, at) in [
        ("discovered:>30d", true, t1 - 30 * DAY - 60),
        ("discovered:<7d", false, t1 - 7 * DAY - 60),
    ] {
        let (api, ids, _dir) = setup(&[("Crossed Item", at)]);
        api.store
            .lock()
            .unwrap()
            .add_class_rule(query, adult)
            .unwrap();
        first_tick(&api, t1 - 120);
        assert_eq!(
            api.clock_tick(t1).unwrap().dates,
            DatesDone::Aside(1),
            "{query}"
        );
        assert!(!served(&api, ids[0]), "{query}");
    }
}

/// Stores `n` more torrents straight into the database, past the index.
fn store_past_the_index(dir: &tempfile::TempDir, n: usize) {
    let db = lodestar_store::rusqlite::Connection::open(dir.path().join("t.db")).unwrap();
    db.execute(
        "WITH RECURSIVE k(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM k WHERE x < ?1)
         INSERT INTO torrents (info_hash, name, size, piece_len, piece_count, file_count,
             info_size, flags, discovered_at, metadata_at, last_seen_at)
         SELECT randomblob(20), 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1 FROM k",
        [n as i64],
    )
    .unwrap();
}

/// An index more torrents behind the store than a search reads isn't a
/// band too large: the window stays, and a re-judge of every stored
/// torrent starts once (with the core gated, for a date in an override),
/// never again while it runs.
#[test]
fn an_index_far_behind_the_store_waits_and_rejudges_once() {
    let t1 = clock();
    for overridden in [false, true] {
        let (api, _ids, dir) = setup(&[("Garden Item", t1 - DAY)]);
        hide(&api, "garden", None);
        if overridden {
            api.store
                .lock()
                .unwrap()
                .add_override(
                    lodestar_filter::load::KIND_QUERY,
                    b"garden",
                    0,
                    Some("discovered:<7d"),
                    t1 - DAY,
                    None,
                    None,
                )
                .unwrap();
        } else {
            hide(&api, "discovered:>30d", None);
        }
        first_tick(&api, t1 - 300);
        rejudge_all(&api);
        store_past_the_index(&dir, lodestar_store::MAX_ASIDE + 1);
        let t = api.clock_tick(t1 - 240).unwrap();
        assert_eq!(t.dates_retry, Some(DatesRetry::Lag));
        let started = if overridden {
            DatesDone::Gated
        } else {
            DatesDone::Rejudged
        };
        assert_eq!(t.dates, started);
        let epoch = setting(&api, CORE_EPOCH_KEY);
        let gate = setting(&api, CORE_GATE_AFTER_KEY);
        let t = api.clock_tick(t1).unwrap();
        assert_eq!(t.dates, DatesDone::Running);
        assert_eq!(setting(&api, CORE_EPOCH_KEY), epoch, "started once");
        assert_eq!(setting(&api, CORE_GATE_AFTER_KEY), gate, "gated once");
        assert_eq!(
            setting(&api, FILTER_CLOCK_DATES_THROUGH_KEY),
            Some(t1 - 300)
        );
    }
}

/// With no relative date that can hold more, the dates' time moves on
/// once an hour, so a date added later gets a short window; a tick in
/// between writes nothing.
#[test]
fn the_dates_time_moves_on_while_no_date_can_hold_more() {
    let t1 = clock();
    let (api, ids, _dir) = setup(&[("Crossed Item", t1 - 30 * DAY - 60)]);
    hide(&api, "garden", None);
    let t = api.clock_tick(t1 - 10 * DAY).unwrap();
    assert_eq!(t.dates, DatesDone::Nothing);
    assert_eq!(
        setting(&api, FILTER_CLOCK_DATES_THROUGH_KEY),
        Some(t1 - 10 * DAY)
    );
    api.clock_tick(t1 - 120).unwrap();
    assert_eq!(
        setting(&api, FILTER_CLOCK_DATES_THROUGH_KEY),
        Some(t1 - 120)
    );
    api.clock_tick(t1 - 60).unwrap();
    assert_eq!(
        setting(&api, FILTER_CLOCK_DATES_THROUGH_KEY),
        Some(t1 - 120),
        "within the hour, nothing written"
    );
    // A date added at this point gets the window since then, and finds the torrent
    // that crossed in it.
    hide(&api, "discovered:>30d", None);
    assert_eq!(api.clock_tick(t1).unwrap().dates, DatesDone::Aside(1));
    assert!(!served(&api, ids[0]));
}

/// Whether a torrent is Adult feeds every other entry's `type:adult`: an
/// Is adult rule for torrents newer than 7 days stops reading one as Adult
/// once it's older, so an exception for Adult torrents stops releasing it.
#[test]
fn an_adult_reading_that_ends_can_hold_a_torrent() {
    let t1 = clock();
    let (api, ids, _dir) = setup(&[("Garden Item", t1 - 7 * DAY - 60)]);
    let rule = hide(&api, "garden", None);
    {
        let mut store = api.store.lock().unwrap();
        store
            .add_exception(
                &format!("U-{rule}"),
                lodestar_filter::load::KIND_QUERY,
                b"type:adult",
            )
            .unwrap();
        store.add_class_rule("discovered:<7d", true).unwrap();
    }
    first_tick(&api, t1 - 120);
    assert_eq!(api.clock_tick(t1).unwrap().dates, DatesDone::Aside(1));
    judge_waiting(&api);
    assert!(hidden(&api, ids[0]));
}

/// A clock set back to a time between the dates' time (left waiting while
/// no search could be made) and the latest tick's: judgments since read
/// the later clock, so what crossed which way is unknown, and a re-judge
/// of every stored torrent starts afresh.
#[test]
fn a_clock_set_back_while_the_dates_wait_starts_a_rejudge() {
    let t1 = clock();
    let (mut api, _ids, _dir) = setup(&[("Crossed Item", t1 - 30 * DAY - 60)]);
    hide(&api, "discovered:>30d", None);
    first_tick(&api, t1 - 120);
    let index = api.index.take();
    let t = api.clock_tick(t1 + 3600).unwrap();
    assert_eq!(t.dates_retry, Some(DatesRetry::NoIndex));
    assert_eq!(
        setting(&api, FILTER_CLOCK_DATES_THROUGH_KEY),
        Some(t1 - 120)
    );
    api.index = index;
    let back = api.clock_tick(t1).unwrap();
    assert!(back.behind_from.is_some());
    assert_eq!(back.dates, DatesDone::Rejudged);
    assert_eq!(setting(&api, FILTER_CLOCK_DATES_THROUGH_KEY), Some(t1));
}
