//! A change to one of your rules that hides or holds back puts the stored
//! torrents the search index finds for its query aside, in the change's
//! own transaction (§20.3): nothing serves them from that moment, and the
//! writer's judgment of what waits serves each one the rule doesn't hold
//! with the marks today's filter gives it.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use lodestar_api::dto::filters::{Assessment, Change};
use lodestar_api::filters::FiltersApi;
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_filter::Handle;
use lodestar_metainfo::Info;
use lodestar_pipeline::enrich::Backfill;
use lodestar_search::SearchIndex;
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig, flags};

const NOW: i64 = 1_800_000_000;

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

/// A store of `names`, indexed when `indexed`, and the API over it; the
/// stored ids in order.
fn setup(names: &[&str], indexed: bool) -> (FiltersApi, Vec<i64>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    store.register_source("dht", "1", 1).unwrap();
    let raws: Vec<Vec<u8>> = names.iter().map(|n| raw(n)).collect();
    let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(&raws)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: NOW - 100,
            metadata_at: NOW - 100,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    let ids: Vec<i64> = store
        .insert(&batch)
        .unwrap()
        .iter()
        .map(|w| w.id())
        .collect();
    let index = indexed.then(|| {
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 10_000).unwrap();
        w.commit().unwrap();
        index.into()
    });
    let api = FiltersApi {
        store: Arc::new(Mutex::new(store)),
        engine: Arc::new(lodestar_pipeline::default_filter()),
        held: Default::default(),
        sealer: None,
        ips: Default::default(),
        index,
        reenrich: Arc::new(AtomicBool::new(false)),
        jobs: Default::default(),
        quarantine_secs: 30 * 86_400,
        shutdown: Default::default(),
        adult_sources: 0,
    };
    (api, ids, dir)
}

fn add_rule(api: &FiltersApi, query: &str, action: &str, shadow_days: Option<u32>) {
    let change = Change::AddRule {
        query: query.into(),
        action: action.into(),
        unless: None,
        shadow_days,
    };
    api.apply(&change, Assessment::default(), NOW).unwrap();
}

fn served(api: &FiltersApi, id: i64) -> bool {
    api.store.lock().unwrap().torrent(id).unwrap().is_some()
}

/// Judges what waits, as the writer does.
fn judge_waiting(api: &FiltersApi) {
    let handle: &Handle = &api.engine;
    let ctx = Backfill {
        filter: Some(handle),
        quarantine_secs: 30 * 86_400,
        ..Backfill::default()
    };
    let mut store = api.store.lock().unwrap();
    let mut after = 0;
    for _ in 0..16 {
        let Some(b) = lodestar_pipeline::core_rejudge::judge_pending(
            &mut store,
            handle,
            after,
            64,
            &ctx,
            &|_, _| {},
        )
        .unwrap() else {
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

#[test]
fn a_hide_rule_stops_serving_its_torrents_at_the_change() {
    let (api, ids, _dir) = setup(
        &["Garden Tour 2022", "Lake Walk 2021", "Garden Party 2019"],
        true,
    );
    add_rule(&api, "garden tour", "hide", None);
    assert!(!served(&api, ids[0]), "the rule's own: put aside");
    assert!(served(&api, ids[1]));
    judge_waiting(&api);
    // Judged: each served again, the rule's own with its mark.
    for &id in &ids {
        assert!(served(&api, id));
    }
    let store = api.store.lock().unwrap();
    let hidden = |id| store.torrent(id).unwrap().unwrap().flags & flags::HIDDEN != 0;
    assert!(hidden(ids[0]));
    assert!(!hidden(ids[1]) && !hidden(ids[2]));
}

#[test]
fn a_quarantine_rule_stops_serving_its_torrents_at_the_change() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"], true);
    add_rule(&api, "garden", "quarantine", None);
    assert!(!served(&api, ids[0]));
    assert!(served(&api, ids[1]));
    judge_waiting(&api);
    assert!(!served(&api, ids[0]), "held back");
    assert!(
        api.store
            .lock()
            .unwrap()
            .torrent_any(ids[0])
            .unwrap()
            .is_none()
    );
    assert!(served(&api, ids[1]));
}

/// A rule in shadow mode and a rule that only flag put nothing aside,
/// and nothing is put aside with no search index: their torrents are
/// judged by the re-judge of every stored torrent.
#[test]
fn other_rules_put_nothing_aside() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022"], true);
    add_rule(&api, "garden", "hide", Some(7));
    add_rule(&api, "garden", "flag", None);
    assert!(served(&api, ids[0]));
    let (api, ids, _dir) = setup(&["Garden Tour 2022"], false);
    add_rule(&api, "garden", "quarantine", None);
    assert!(served(&api, ids[0]));
}

/// Changing a rule to one that hides puts its torrents aside too.
#[test]
fn a_rule_changed_to_hide_stops_serving_its_torrents_at_the_change() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"], true);
    add_rule(&api, "garden", "flag", None);
    assert!(served(&api, ids[0]));
    let id = api.store.lock().unwrap().rule_set().unwrap().rules[0].id;
    let change = Change::UpdateRule {
        id,
        query: None,
        action: Some("hide".into()),
        enabled: None,
        unless: None,
        shadow_days: None,
    };
    api.apply(&change, Assessment::default(), NOW).unwrap();
    assert!(!served(&api, ids[0]));
    assert!(served(&api, ids[1]));
    judge_waiting(&api);
    assert!(served(&api, ids[0]));
}

/// An update that switches a rule off, or puts it in shadow mode, puts
/// nothing aside.
#[test]
fn a_rule_switched_off_or_into_shadow_puts_nothing_aside() {
    for (enabled, shadow_days) in [(Some(false), None), (None, Some(7))] {
        let (api, ids, _dir) = setup(&["Garden Tour 2022"], true);
        add_rule(&api, "garden", "flag", None);
        let id = api.store.lock().unwrap().rule_set().unwrap().rules[0].id;
        let change = Change::UpdateRule {
            id,
            query: None,
            action: Some("hide".into()),
            enabled,
            unless: None,
            shadow_days,
        };
        api.apply(&change, Assessment::default(), NOW).unwrap();
        assert!(served(&api, ids[0]), "{enabled:?} {shadow_days:?}");
    }
}
