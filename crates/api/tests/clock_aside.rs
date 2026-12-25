//! Filter changes that come with time take the paths a change in Settings
//! takes (`FiltersApi::clock_tick`): an override reaching its end gates
//! the core, as taking it out does, and a rule leaving shadow mode puts
//! aside what its query matches, as adding it does. The time applied up
//! to is kept in the store, so a restart applies what fell due meanwhile.
//!
//! The engine and the re-judges read the system clock, so the changes
//! here fall due at times before it.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use lodestar_api::dto::filters::{Assessment, Change, MatchInput};
use lodestar_api::filters::{ClockTick, FiltersApi};
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_filter::Handle;
use lodestar_metainfo::Info;
use lodestar_pipeline::core_rejudge;
use lodestar_pipeline::enrich::Backfill;
use lodestar_search::SearchIndex;
use lodestar_store::{
    CORE_GATE_KEY, FILTER_CLOCK_KEY, NewTorrent, SourceId, Store, StoreConfig, flags,
};

const DAY: i64 = 86_400;

/// The system clock.
fn clock() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Ten days ago: changes made then with a one-day term have ended by the
/// system clock.
fn then() -> i64 {
    clock() - 10 * DAY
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

/// The API over the store at `db`, with a fresh index of it.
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

/// A store of `names`, indexed, and the API over it; the stored ids in
/// order.
fn setup(names: &[&str]) -> (FiltersApi, Vec<i64>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    store.register_source("dht", "1", 1).unwrap();
    let raws: Vec<Vec<u8>> = names.iter().map(|n| raw(n)).collect();
    let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(&raws)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: then() - 100,
            metadata_at: then() - 100,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    let ids = store
        .insert(&batch)
        .unwrap()
        .iter()
        .map(|w| w.id())
        .collect();
    drop(store);
    (api_over(&db), ids, dir)
}

fn apply(api: &FiltersApi, change: Change, now: i64) {
    api.apply(&change, Assessment::default(), now).unwrap();
}

fn rule(query: &str, shadow_days: Option<u32>) -> Change {
    Change::AddRule {
        query: query.into(),
        action: "hide".into(),
        unless: None,
        shadow_days,
    }
}

/// An override for the torrent `id`, ending after `days`.
fn override_for(api: &FiltersApi, id: i64, days: Option<u32>) -> Change {
    Change::AddOverride {
        what: MatchInput {
            hashes: Some(vec![hex(api, id)]),
            ..MatchInput::default()
        },
        neutralize: false,
        scope: None,
        expires_days: days,
        shadow_days: None,
    }
}

fn hex(api: &FiltersApi, id: i64) -> String {
    let store = api.store.lock().unwrap();
    store
        .torrent_any(id)
        .unwrap()
        .unwrap()
        .info_hash
        .0
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn served(api: &FiltersApi, id: i64) -> bool {
    api.store.lock().unwrap().torrent(id).unwrap().is_some()
}

fn hidden(api: &FiltersApi, id: i64) -> bool {
    let store = api.store.lock().unwrap();
    store.torrent(id).unwrap().unwrap().flags & flags::HIDDEN != 0
}

/// Served with no hold: shown, and not hidden.
fn shown(api: &FiltersApi, id: i64) -> bool {
    served(api, id) && !hidden(api, id)
}

fn gated(api: &FiltersApi) -> bool {
    api.store
        .lock()
        .unwrap()
        .setting_i64(CORE_GATE_KEY)
        .unwrap()
        .is_some()
}

fn recorded(api: &FiltersApi) -> Option<i64> {
    api.store
        .lock()
        .unwrap()
        .setting_i64(FILTER_CLOCK_KEY)
        .unwrap()
}

fn tick(api: &FiltersApi, now: i64) -> ClockTick {
    api.clock_tick(now).unwrap()
}

fn ctx(handle: &Handle) -> Backfill<'_> {
    Backfill {
        filter: Some(handle),
        quarantine_secs: 30 * DAY,
        ..Backfill::default()
    }
}

/// Judges what waits, as the writer does.
fn judge_waiting(api: &FiltersApi) {
    let handle: &Handle = &api.engine;
    let ctx = ctx(handle);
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

/// Runs the re-judge of every stored torrent to its end, as the writer
/// does.
fn rejudge_all(api: &FiltersApi) {
    let handle: &Handle = &api.engine;
    let ctx = ctx(handle);
    let mut store = api.store.lock().unwrap();
    // No torrent here has a claim: the re-judge alone moves the gate.
    store
        .set_core_gate_claims(lodestar_store::GATE_DONE, i64::MAX)
        .unwrap();
    for _ in 0..10_000 {
        match core_rejudge::rejudge_stored(&mut store, handle, 64, &ctx, &|_, _| {}).unwrap() {
            Some(b) if !b.finished => {}
            _ => return,
        }
    }
    panic!("the re-judge ends");
}

/// A hide rule on `garden`, and an override for the first torrent made
/// after it, ending after `days`.
fn rule_and_override(days: Option<u32>) -> (FiltersApi, Vec<i64>, tempfile::TempDir) {
    let (api, ids, dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"]);
    apply(&api, rule("garden", None), then());
    judge_waiting(&api);
    assert!(hidden(&api, ids[0]));
    apply(&api, override_for(&api, ids[0], days), then());
    // One with an end has ended by the system clock the re-judge reads,
    // so only one without shows it here.
    if days.is_none() {
        rejudge_all(&api);
        assert!(shown(&api, ids[0]), "the override shows it");
    }
    (api, ids, dir)
}

#[test]
fn an_override_reaching_its_end_gates_the_core_and_its_rule_holds_once_judged() {
    let (api, ids, _dir) = rule_and_override(Some(1));
    // Before its end: nothing to do but record the time. The time the
    // tick is given is what it records, so it's read once.
    let before = then();
    assert_eq!(tick(&api, before), ClockTick::default());
    assert_eq!(recorded(&api), Some(before));
    assert!(!gated(&api));
    let now = clock();
    assert_eq!(
        tick(&api, now),
        ClockTick {
            override_ended: true,
            ..ClockTick::default()
        }
    );
    assert!(gated(&api), "gated as taking it out gates");
    assert!(!served(&api, ids[0]) && !served(&api, ids[1]));
    rejudge_all(&api);
    assert!(!gated(&api));
    assert!(hidden(&api, ids[0]), "the rule holds it");
    assert!(shown(&api, ids[1]));
    assert_eq!(recorded(&api), Some(now));
}

#[test]
fn a_tick_with_nothing_due_changes_nothing() {
    let (api, _ids, _dir) = rule_and_override(None);
    let now = clock();
    assert_eq!(tick(&api, now), ClockTick::default());
    assert_eq!(recorded(&api), Some(now));
    assert_eq!(tick(&api, now + 60), ClockTick::default());
    assert_eq!(recorded(&api), Some(now), "an idle tick writes nothing");
    assert!(!gated(&api));
}

/// Each change is applied once: a later tick doesn't gate again.
#[test]
fn an_override_end_is_applied_once() {
    let (api, _ids, _dir) = rule_and_override(Some(1));
    tick(&api, then());
    tick(&api, clock());
    rejudge_all(&api);
    assert!(!gated(&api));
    assert_eq!(tick(&api, clock() + 60), ClockTick::default());
    assert!(!gated(&api));
}

#[test]
fn a_rule_leaving_shadow_mode_puts_its_matches_aside() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"]);
    apply(&api, rule("garden", Some(1)), then());
    tick(&api, then());
    assert!(shown(&api, ids[0]), "in shadow mode: nothing put aside");
    assert_eq!(
        tick(&api, clock()),
        ClockTick {
            shadow_ended: 1,
            ..ClockTick::default()
        }
    );
    assert!(!served(&api, ids[0]), "put aside at its end");
    assert!(shown(&api, ids[1]));
    assert!(!gated(&api), "the search covered it");
    judge_waiting(&api);
    assert!(hidden(&api, ids[0]), "held once judged");
    assert!(shown(&api, ids[1]));
}

/// What fell due while the server was down is applied by the first tick
/// after a restart.
#[test]
fn a_restart_applies_what_fell_due_meanwhile() {
    let (api, ids, dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"]);
    apply(&api, rule("garden", Some(1)), then());
    tick(&api, then());
    drop(api);
    let api = api_over(&dir.path().join("t.db"));
    assert_eq!(tick(&api, clock()).shadow_ended, 1);
    assert!(!served(&api, ids[0]));
    assert!(shown(&api, ids[1]));
}

/// With no time recorded, every change already due is applied once: one
/// gate for the overrides that ended, and each rule whose shadow mode
/// ended.
#[test]
fn a_first_tick_applies_every_change_already_due() {
    let (api, ids, _dir) = rule_and_override(Some(1));
    let shadowed = {
        let mut store = api.store.lock().unwrap();
        let raw = raw("Pond Walk 2020");
        let info = Info::parse(&raw).unwrap();
        store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: then(),
                metadata_at: then(),
                extra_flags: 0,
                source: SourceId::new(0).unwrap(),
            }])
            .unwrap()[0]
            .id()
    };
    apply(&api, rule("pond", Some(1)), then());
    assert_eq!(recorded(&api), None);
    assert_eq!(
        tick(&api, clock()),
        ClockTick {
            override_ended: true,
            shadow_ended: 1,
            ..ClockTick::default()
        }
    );
    assert!(gated(&api));
    rejudge_all(&api);
    assert!(hidden(&api, ids[0]));
    assert!(
        !served(&api, shadowed),
        "it waits until its claims are judged"
    );
    judge_waiting(&api);
    assert!(hidden(&api, shadowed));
}

/// Taking an override out in Settings holds, once judged, a torrent that
/// one of your rules holds.
#[test]
fn removing_an_override_holds_what_a_rule_holds() {
    let (api, ids, _dir) = rule_and_override(None);
    let id = api.store.lock().unwrap().rule_set().unwrap().overrides[0].id;
    apply(&api, Change::RemoveOverride { id }, then());
    assert!(gated(&api));
    rejudge_all(&api);
    assert!(hidden(&api, ids[0]));
    assert!(shown(&api, ids[1]));
}

/// Taking an override out in Settings holds, once judged, a torrent that
/// a pack holds.
#[test]
fn removing_an_override_holds_what_a_pack_holds() {
    let (api, ids, _dir) = setup(&["Garden.Tour.2022.mkv.exe", "Lake Walk 2021"]);
    apply(&api, override_for(&api, ids[0], None), then());
    apply(
        &api,
        Change::PackSwitch {
            id: "malware".into(),
            on: true,
        },
        then(),
    );
    judge_waiting(&api);
    rejudge_all(&api);
    assert!(shown(&api, ids[0]), "the override shows it");
    let id = api.store.lock().unwrap().rule_set().unwrap().overrides[0].id;
    apply(&api, Change::RemoveOverride { id }, then());
    rejudge_all(&api);
    assert!(!shown(&api, ids[0]), "the pack holds it");
    assert!(shown(&api, ids[1]));
}

/// A clock that ran ahead and was set back: the recorded time moves back
/// with it, so an override's end that a later re-judge reads as live is
/// gated again when the clock reaches it.
#[test]
fn a_clock_set_back_applies_each_change_when_it_falls_due() {
    let (api, ids, _dir) = rule_and_override(Some(1));
    let end = then() + DAY;
    assert!(tick(&api, end + 1000).override_ended);
    rejudge_all(&api);
    assert!(!gated(&api));
    let back = tick(&api, end - 400);
    assert_eq!(back.behind_from, Some(end + 1000));
    assert!(!back.override_ended);
    assert_eq!(recorded(&api), Some(end - 400));
    assert!(
        tick(&api, end + 100).override_ended,
        "gated again at its end"
    );
    assert!(gated(&api));
    rejudge_all(&api);
    assert!(hidden(&api, ids[0]));
}

/// A tick whose write fails changes nothing, and the next applies the
/// same window.
#[test]
fn a_failed_tick_is_applied_by_the_next() {
    let (api, ids, dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"]);
    // The time the first tick is given is what it records, and the failed
    // tick must leave it: read once, so a second boundary passed between
    // the tick and the check doesn't move it.
    let before = then();
    apply(&api, rule("garden", Some(1)), before);
    tick(&api, before);
    let db = lodestar_store::rusqlite::Connection::open(dir.path().join("t.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER clock_fails BEFORE UPDATE ON settings
             WHEN NEW.key = 'filter.clock.through'
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    assert!(api.clock_tick(clock()).is_err());
    assert_eq!(recorded(&api), Some(before));
    assert!(served(&api, ids[0]), "nothing put aside");
    db.execute_batch("DROP TRIGGER clock_fails;").unwrap();
    assert_eq!(tick(&api, clock()).shadow_ended, 1);
    assert!(!served(&api, ids[0]));
}
