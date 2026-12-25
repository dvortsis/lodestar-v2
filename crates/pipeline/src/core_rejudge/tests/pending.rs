//! Stored torrents waiting to be judged by today's filter are judged only
//! by an engine that has caught up with the store's lists: each is held
//! back, or served again with the marks today's rules give it. And a
//! change to your rules has every stored torrent judged again (§20.3):
//! marks a rule gives are set, marks no rule gives any more are cleared.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;

use crate::core_rejudge::{PendingJudged, judge_pending_with, rejudge_with};
use crate::enrich::Backfill;
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_filter::{
    Action, CORE_VERSION, Core, CsList, Engine, Handle, ListLayer, Lists, Sealer, Switches, TermSet,
};
use lodestar_metainfo::Info;
use lodestar_store::{NewSubscription, NewTorrent, Refresh, SourceId, Store, StoreConfig, flags};

use super::UNREACHED;

fn add(store: &mut Store, name: &str) -> (i64, [u8; 20]) {
    let bytes = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    let info = vec![
        (b"name".to_vec(), bytes(name)),
        (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
        (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        (b"length".to_vec(), OwnedValue::Int(1 << 30)),
    ];
    let raw = to_vec(&OwnedValue::Dict(info.into_iter().collect()));
    let info = Info::parse(&raw).unwrap();
    let id = store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_000,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        }])
        .unwrap()[0]
        .id();
    (id, store.torrent(id).unwrap().unwrap().info_hash.0)
}

fn handle() -> Handle {
    let lists = Lists {
        sexual: TermSet::of(&["lexa"]),
        child_roles: TermSet::of(&["rolea"]),
        codes: TermSet::of(&["codex"]),
    };
    Handle::new(Engine::new(Core::new(
        lists,
        CsList::default(),
        Switches::default(),
    )))
}

/// A dropping list that isn't part of the floor, with `hashes` applied.
fn dropping_list(store: &mut Store, hashes: &[[u8; 20]]) -> i64 {
    let id = store
        .add_subscription(&NewSubscription {
            url: "https://lists.invalid/plain",
            name: "list",
            kind: 0,
            format: None,
            action: Action::Drop.code(),
            floor: false,
            interval_secs: 86_400,
        })
        .unwrap();
    refresh(store, id, hashes);
    id
}

fn refresh(store: &mut Store, id: i64, hashes: &[[u8; 20]]) {
    let data: Vec<u8> = hashes.iter().flatten().copied().collect();
    store
        .record_refresh(
            id,
            1_700_000_000,
            &Refresh::Updated {
                data: &data,
                entries: hashes.len() as i64,
                etag: None,
                last_modified: None,
            },
        )
        .unwrap();
}

fn ctx<'a>(filter: &'a Handle, sealer: &'a Sealer) -> Backfill<'a> {
    Backfill {
        filter: Some(filter),
        sealer: Some(sealer),
        quarantine_secs: 30 * 86_400,
        adult: Default::default(),
    }
}

/// One batch of the waiting torrents, and the hashes it marked.
fn judge(store: &mut Store, filter: &Handle) -> (Option<PendingJudged>, Vec<[u8; 20]>) {
    judge_from(store, filter, 0, 256)
}

/// One batch of up to `limit` after `after`.
fn judge_from(
    store: &mut Store,
    filter: &Handle,
    after: i64,
    limit: usize,
) -> (Option<PendingJudged>, Vec<[u8; 20]>) {
    let sealer = Sealer::new(&[7; 32]);
    let marked = RefCell::new(Vec::new());
    let mark = |_: &Store, hs: &[[u8; 20]]| marked.borrow_mut().extend_from_slice(hs);
    let judge = lodestar_filter::reclassify::rejudge_core_views;
    let r = judge_pending_with(
        store,
        filter,
        after,
        limit,
        &ctx(filter, &sealer),
        None,
        &mark,
        &judge,
        UNREACHED,
    )
    .unwrap();
    (r, marked.into_inner())
}

fn waiting(store: &Store) -> i64 {
    store.list_pending_count().unwrap()
}

fn flags_of(store: &Store, id: i64) -> i64 {
    store.torrent_any(id).unwrap().unwrap().flags
}

#[test]
fn waiting_torrents_are_judged_only_by_an_engine_that_caught_up() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let (a, ha) = add(&mut store, "Garden Walk 2020");
    let (b, hb) = add(&mut store, "Lake Walk 2021");
    let list = dropping_list(&mut store, &[ha]);
    assert_eq!(waiting(&store), 1);
    assert!(
        store.torrent(a).unwrap().is_none(),
        "not served while waiting"
    );
    assert!(store.torrent(b).unwrap().is_some());

    // An engine loaded before the change judges nothing.
    let filter = handle();
    let (r, marked) = judge(&mut store, &filter);
    assert!(r.unwrap().engine_behind);
    assert!(marked.is_empty());
    assert_eq!(waiting(&store), 1);

    // One that caught up but doesn't hold it: served again.
    let epoch = store.lists_epoch().unwrap();
    filter.update_engine(|e| e.lists_epoch = epoch);
    let (r, _) = judge(&mut store, &filter);
    assert_eq!(r.unwrap().judged, 1);
    assert_eq!(waiting(&store), 0);
    assert!(store.torrent(a).unwrap().is_some(), "served again");
    assert_eq!(flags_of(&store, a) & flags::LIST_PENDING, 0);
    assert_eq!(judge(&mut store, &filter).0, None, "none waits");

    // The list grows: what it adds waits, and an engine that holds it
    // holds it back.
    refresh(&mut store, list, &[ha, hb]);
    assert_eq!(waiting(&store), 1);
    assert!(store.torrent(b).unwrap().is_none());
    let epoch = store.lists_epoch().unwrap();
    filter.update_engine(|e| {
        e.lists_epoch = epoch;
        e.set_list(
            Some(ListLayer {
                id: list as u32,
                action: Action::Drop,
                hashes: Arc::new(HashSet::from([ha, hb])),
            }),
            list as u32,
        );
    });
    let (r, marked) = judge(&mut store, &filter);
    let r = r.unwrap();
    assert_eq!((r.judged, r.held.as_slice()), (1, &[hb][..]));
    assert_eq!(marked, [hb]);
    assert!(store.torrent_any(b).unwrap().is_none(), "held back");
    assert_eq!(store.held_among(&[hb]).unwrap(), [true]);
    assert_eq!(waiting(&store), 0);
}

#[test]
fn a_waiting_row_that_wont_read_is_held() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let (a, ha) = add(&mut store, "Garden Walk 2020");
    dropping_list(&mut store, &[ha]);
    store
        .connection()
        .execute(
            "UPDATE torrent_files SET data = x'ff00' WHERE torrent_id = ?1",
            [a],
        )
        .unwrap();
    let filter = handle();
    let epoch = store.lists_epoch().unwrap();
    filter.update_engine(|e| e.lists_epoch = epoch);
    let (r, _) = judge(&mut store, &filter);
    assert_eq!(r.unwrap().held, [ha]);
    assert!(store.torrent_any(a).unwrap().is_none());
    assert_eq!(store.held_among(&[ha]).unwrap(), [true]);
    assert_eq!(waiting(&store), 0);
}

#[test]
fn a_batch_that_mostly_wont_read_holds_up_none_after_it() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let mut hashes = Vec::new();
    let mut ids = Vec::new();
    for i in 0..18 {
        let (id, h) = add(&mut store, &format!("Walk {i}"));
        ids.push(id);
        hashes.push(h);
    }
    dropping_list(&mut store, &hashes);
    // The first 17 won't read: the store failing, not the torrents.
    for &id in &ids[..17] {
        store
            .connection()
            .execute(
                "UPDATE torrent_files SET data = x'ff00' WHERE torrent_id = ?1",
                [id],
            )
            .unwrap();
    }
    let filter = handle();
    let epoch = store.lists_epoch().unwrap();
    filter.update_engine(|e| e.lists_epoch = epoch);
    let (r, _) = judge_from(&mut store, &filter, 0, 17);
    let r = r.unwrap();
    assert!(r.tripped && r.held.is_empty(), "{r:?}");
    assert_eq!(r.last, ids[16]);
    assert_eq!(waiting(&store), 18, "nothing it couldn't read is held");
    // The next batch starts past it: the one that reads is judged.
    let (r, _) = judge_from(&mut store, &filter, r.last, 17);
    let r = r.unwrap();
    assert!(!r.tripped && r.judged == 1, "{r:?}");
    assert!(store.torrent(ids[17]).unwrap().is_some(), "served again");
    // Past the last, it starts again from the first.
    let (r, _) = judge_from(&mut store, &filter, r.last, 17);
    assert!(r.unwrap().wrapped);
}

/// The re-judge to its end, with `filter` at the store's core epoch.
fn rejudge(store: &mut Store, filter: &Handle) {
    let sealer = Sealer::new(&[7; 32]);
    let state = store.filter_state().unwrap();
    let rules = store.rule_set().unwrap();
    filter.update_engine(|e| {
        e.core_epoch = state.core_epoch;
        e.load_rules(&rules);
    });
    let mark = |_: &Store, _: &[[u8; 20]]| {};
    let judge = lodestar_filter::reclassify::rejudge_core_views;
    let ctx = ctx(filter, &sealer);
    for _ in 0..100 {
        match rejudge_with(store, filter, 256, &ctx, &mark, &judge, UNREACHED).unwrap() {
            Some(b) if b.finished => return,
            Some(b) => assert!(!b.engine_behind && !b.rejected, "{b:?}"),
            None => return,
        }
    }
    panic!("the re-judge didn't finish");
}

#[test]
fn a_rule_change_sets_and_clears_the_marks_it_gives() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    lodestar_store::Store::seed_core_marker(&mut store, CORE_VERSION).unwrap();
    let (garden, _) = add(&mut store, "Garden Walk 2020");
    let (lake, _) = add(&mut store, "Lake Walk 2021");
    let filter = handle();
    rejudge(&mut store, &filter);
    assert_eq!(flags_of(&store, garden) & flags::HIDDEN, 0);

    // A rule that hides one: the change puts every stored torrent due, and
    // the pass marks it.
    let rule = store
        .add_rule("garden", Action::Hide.code(), None, None)
        .unwrap();
    assert!(store.core_rejudge_due(CORE_VERSION).unwrap().is_some());
    rejudge(&mut store, &filter);
    assert_ne!(flags_of(&store, garden) & flags::HIDDEN, 0, "marked");
    assert_eq!(flags_of(&store, lake) & flags::HIDDEN, 0, "left alone");

    // The rule removed: no rule gives the mark any more, so it goes.
    assert!(store.remove_rule(rule).unwrap());
    rejudge(&mut store, &filter);
    assert_eq!(flags_of(&store, garden) & flags::HIDDEN, 0, "cleared");
    assert!(store.core_rejudge_due(CORE_VERSION).unwrap().is_none());
}

#[test]
fn a_burst_of_changes_puts_one_walk_due_from_the_last() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    lodestar_store::Store::seed_core_marker(&mut store, CORE_VERSION).unwrap();
    for i in 0..5 {
        add(&mut store, &format!("Walk {i}"));
    }
    let filter = handle();
    rejudge(&mut store, &filter);
    let before = store.filter_state().unwrap().core_epoch;
    for q in ["garden", "lake", "river"] {
        store.add_rule(q, Action::Flag.code(), None, None).unwrap();
    }
    let pass = store.core_rejudge_due(CORE_VERSION).unwrap().unwrap();
    // One pass, from the first torrent, under the last change's epoch...
    assert_eq!((pass.phase, pass.after), (1, 0));
    assert_eq!(pass.epoch, before + 3);
    // ...that one walk finishes, with nothing due after it.
    rejudge(&mut store, &filter);
    assert!(store.core_rejudge_due(CORE_VERSION).unwrap().is_none());
}

/// A stored torrent is judged under the hashes paired with its own too: a
/// dropping list holding only its partner puts it aside and holds it back,
/// with the hold under its own hash.
#[test]
fn a_waiting_torrent_is_judged_under_its_partners_too() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let (a, ha) = add(&mut store, "Garden Walk 2020");
    let (b, _) = add(&mut store, "Lake Walk 2021");
    let partner = [0x5a; 20];
    store
        .connection()
        .execute(
            "INSERT INTO swarm_pair_keys (k, sealed)
             VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))",
            [&ha[..], &partner[..]],
        )
        .unwrap();
    let list = dropping_list(&mut store, &[partner]);
    assert_eq!(waiting(&store), 1);
    assert!(
        store.torrent(a).unwrap().is_none(),
        "not served while waiting"
    );
    let filter = handle();
    let epoch = store.lists_epoch().unwrap();
    filter.update_engine(|e| {
        e.lists_epoch = epoch;
        e.set_list(
            Some(ListLayer {
                id: list as u32,
                action: Action::Drop,
                hashes: Arc::new(HashSet::from([partner])),
            }),
            list as u32,
        );
    });
    let (r, _) = judge(&mut store, &filter);
    assert_eq!(r.unwrap().judged, 1);
    assert!(store.torrent_any(a).unwrap().is_none(), "held back");
    assert_eq!(store.held_among(&[ha]).unwrap(), [true]);
    assert!(store.torrent(b).unwrap().is_some());
}

/// The re-judge classifies with your Not junk correction: a junk-score
/// rule marks the torrent you didn't correct, never the one you did.
#[test]
fn the_rejudge_classifies_with_a_not_junk_correction() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    lodestar_store::Store::seed_core_marker(&mut store, CORE_VERSION).unwrap();
    let (corrected, _) = add(&mut store, "Garden.Walk.2020.mp4.exe");
    let (plain, _) = add(&mut store, "Lake.Walk.2021.mp4.exe");
    assert!(
        store
            .set_correction(
                corrected,
                lodestar_store::ClassCorrection {
                    adult: None,
                    not_junk: true,
                },
            )
            .unwrap()
    );
    let filter = handle();
    store
        .add_rule("junk:>=50", Action::Hide.code(), None, None)
        .unwrap();
    rejudge(&mut store, &filter);
    assert_ne!(flags_of(&store, plain) & flags::HIDDEN, 0, "marked");
    assert_eq!(
        flags_of(&store, corrected) & flags::HIDDEN,
        0,
        "kept as you said"
    );
}

/// The legacy-encoded torrent of `crate::readings::legacy_torrent`, its
/// id and hash, and a filter whose only rule quarantines a word only a
/// reading of its name holds.
fn legacy_with_rule(store: &mut Store) -> (i64, [u8; 20], Handle) {
    let (raw, info, word) = crate::readings::legacy_torrent();
    let id = store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_000,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        }])
        .unwrap()[0]
        .id();
    store
        .add_rule(&word, Action::Quarantine.code(), None, None)
        .unwrap();
    let filter = crate::default_filter();
    let rules = crate::StoreFilter::read(store).unwrap();
    assert!(crate::load_filter(&filter, &rules).is_empty());
    (id, info.primary_hash().0, filter)
}

/// The core re-judge (`rejudge_stored`) judges each of a stored
/// torrent's readings: a rule that matches only a reading holds it.
#[test]
fn rejudge_stored_judges_every_reading() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let (id, hash, filter) = legacy_with_rule(&mut store);
    let sealer = Sealer::new(&[7; 32]);
    let ctx = ctx(&filter, &sealer);
    let mut held = Vec::new();
    for _ in 0..8 {
        let Some(b) =
            crate::core_rejudge::rejudge_stored(&mut store, &filter, 16, &ctx, &|_, _| {}).unwrap()
        else {
            break;
        };
        held.extend(b.held);
        if b.finished {
            break;
        }
    }
    assert_eq!(held, vec![hash]);
    assert!(store.torrent(id).unwrap().is_none());
}

/// A stored torrent waiting to be judged (`judge_pending`) is judged in
/// each of its readings: a rule that matches only a reading holds it.
#[test]
fn judge_pending_judges_every_reading() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let (id, hash, filter) = legacy_with_rule(&mut store);
    dropping_list(&mut store, &[hash]);
    assert_eq!(waiting(&store), 1);
    let epoch = store.lists_epoch().unwrap();
    filter.update_engine(|e| e.lists_epoch = epoch);
    let sealer = Sealer::new(&[7; 32]);
    let r = crate::core_rejudge::judge_pending(
        &mut store,
        &filter,
        0,
        16,
        &ctx(&filter, &sealer),
        None,
        &|_, _| {},
    )
    .unwrap()
    .unwrap();
    assert_eq!(r.judged, 1);
    assert_eq!(waiting(&store), 0);
    assert!(store.torrent_any(id).unwrap().is_none());
    assert_eq!(store.quarantined(10).unwrap()[0].hash, hash);
}

/// What a change to your rules put aside is judged only by an engine
/// loaded with that change: one loaded at the older core epoch judges
/// nothing, and the torrents stay unserved until the reloaded engine
/// judges them.
#[test]
fn torrents_a_rule_change_put_aside_wait_for_the_engine_it_loads() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let (a, _) = add(&mut store, "Garden Walk 2020");
    let filter = handle();
    filter.update_engine(|e| {
        e.core_epoch = store
            .setting_i64(lodestar_store::CORE_EPOCH_KEY)
            .unwrap()
            .unwrap_or(0)
    });
    let rule = store
        .add_rule_aside("garden", Action::Hide.code(), None, None, Some((&[a], a)))
        .unwrap();
    assert!(store.torrent(a).unwrap().is_none());

    // An engine loaded at the older core epoch.
    let (r, marked) = judge(&mut store, &filter);
    assert!(r.unwrap().engine_behind);
    assert!(marked.is_empty());
    assert_eq!(waiting(&store), 1);
    assert!(store.torrent(a).unwrap().is_none(), "waiting");

    // Reloaded with it: judged, and served again with the rule's mark.
    let epoch = store
        .setting_i64(lodestar_store::CORE_EPOCH_KEY)
        .unwrap()
        .unwrap();
    filter.update_engine(|e| {
        e.core_epoch = epoch;
        let notes = e.load_rules(&store.rule_set().unwrap());
        assert!(notes.is_empty(), "{notes:?}");
    });
    assert!(store.rule_set().unwrap().rules.iter().any(|r| r.id == rule));
    let (r, _) = judge(&mut store, &filter);
    assert_eq!(r.unwrap().judged, 1);
    assert_eq!(waiting(&store), 0);
    assert_ne!(flags_of(&store, a) & flags::HIDDEN, 0);
    assert!(store.torrent(a).unwrap().is_some());
}
