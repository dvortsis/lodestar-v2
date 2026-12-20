//! Rules with relative dates follow the clock: each tick puts aside the
//! stored torrents whose discovery time crossed a date in a query where
//! that can hold them more, and the writer's judgment of what waits
//! serves each one the filter doesn't hold.
//!
//! The judgments read the system clock, so each torrent here crossed its
//! date before it; the entries are written to the store directly, as if
//! the torrents were judged before they crossed.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use lodestar_api::filters::FiltersApi;
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_filter::{Action, Handle};
use lodestar_metainfo::Info;
use lodestar_pipeline::core_rejudge;
use lodestar_pipeline::enrich::Backfill;
use lodestar_search::query::{DateField, When};
use lodestar_search::{Node, SearchIndex, index_dir};
use lodestar_store::{
    CORE_EPOCH_KEY, FILTER_CLOCK_DATES_KEY, NewTorrent, SourceId, Store, StoreConfig, flags,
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
/// before the tick, for each of three bounds, as one query.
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
    let mut times = Vec::new();
    let mut found = Vec::new();
    for k in 0..300 {
        let tick = now - k * 60;
        let compiled = index.query(&band(tick), tick);
        let t = Instant::now();
        let (ids, truncated) = index
            .matching_ids(&compiled, lodestar_store::MAX_ASIDE)
            .unwrap();
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        assert!(!truncated);
        found.push(ids.len());
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f64| times[((times.len() as f64 * p) as usize).min(times.len() - 1)];
    println!(
        "n={n} tick_search_p50_ms={:.3} p99_ms={:.3} band_mean={:.1} band_max={}",
        pct(0.50),
        pct(0.99),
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
            core_rejudge::judge_pending(&mut store, handle, after, 64, &ctx, &|_, _| {}).unwrap()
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
/// before it is judged by the re-judge of every stored torrent.
fn first_tick(api: &FiltersApi, at: i64) {
    let t = api.clock_tick(at).unwrap();
    assert!(t.dates_rejudged);
    assert_eq!(setting(api, FILTER_CLOCK_DATES_KEY), Some(1));
}

/// A hide rule on torrents older than 30 days holds one at the tick in
/// whose window it crossed, not before; the second on either side of the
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
    assert_eq!(api.clock_tick(t0 + 30).unwrap().dates_aside, 0);
    assert!(shown(&api, ids[0]));
    let t = api.clock_tick(t1).unwrap();
    assert_eq!(t.dates_aside, 2, "crossed, and on the date");
    assert!(!t.dates_rejudged);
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
        assert_eq!(api.clock_tick(t1).unwrap().dates_aside, 1, "{how}");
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
    assert!(!t.dates_rejudged, "no date can hold more");
    assert_eq!(api.clock_tick(t1).unwrap().dates_aside, 0);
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
    assert_eq!(api.clock_tick(t1).unwrap().dates_aside, 1);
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
    assert_eq!(api.clock_tick(t1).unwrap().dates_aside, 1);
    assert!(!served(&api, ids[0]));
}

/// A clock set back moves the window back with it: the next tick covers
/// the crossings after it again.
#[test]
fn a_clock_set_back_covers_the_crossings_again() {
    let t1 = clock();
    let (api, ids, _dir) = setup(&[("Crossed Item", t1 - 30 * DAY - 60)]);
    hide(&api, "discovered:>30d", None);
    first_tick(&api, t1 - 120);
    assert_eq!(api.clock_tick(t1 + 3600).unwrap().dates_aside, 1);
    judge_waiting(&api);
    assert!(hidden(&api, ids[0]));
    let back = api.clock_tick(t1 - 120).unwrap();
    assert!(back.behind_from.is_some());
    assert_eq!(back.dates_aside, 0);
    assert_eq!(api.clock_tick(t1).unwrap().dates_aside, 1, "covered again");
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
    assert!(!t.dates_rejudged);
    assert_eq!(setting(&api, FILTER_CLOCK_DATES_KEY), Some(1));
    assert_eq!(setting(&api, CORE_EPOCH_KEY), epoch);
    hide(&api, "discovered:>30d", None);
    assert!(!api.clock_tick(t1).unwrap().dates_rejudged, "once only");

    let (api, _ids, _dir) = setup(&[("Item", t1 - DAY)]);
    hide(&api, "discovered:>30d", None);
    let epoch = setting(&api, CORE_EPOCH_KEY).unwrap_or(0);
    first_tick(&api, t1 - 120);
    assert!(setting(&api, CORE_EPOCH_KEY).unwrap_or(0) > epoch);
}

/// With no index to bound what crossed, the store is read; a store too
/// large to read that way would put the re-judge of every stored torrent
/// due (see the store's tests).
#[test]
fn without_an_index_the_crossed_torrents_are_read_from_the_store() {
    let t1 = clock();
    let (mut api, ids, _dir) = setup(&[
        ("Crossed Item", t1 - 30 * DAY - 60),
        ("Young Item", t1 - DAY),
    ]);
    api.index = None;
    hide(&api, "discovered:>30d", None);
    first_tick(&api, t1 - 120);
    assert_eq!(api.clock_tick(t1).unwrap().dates_aside, 1);
    assert!(!served(&api, ids[0]));
    assert!(served(&api, ids[1]));
}
