//! A filter change that ends where it started changes no stored torrent:
//! once a store is judged by today's filter, a core rule switched off and
//! on again has every stored torrent judged again, and each keeps its
//! decision and its kept marks, whatever corrections it carries. And the packs the re-judge reads are the
//! ones the store records: a store an earlier build seeded keeps its
//! packs as they were. Stand-in terms as in `stored.rs`.

use proptest::prelude::*;

use crate::core_rejudge::rejudge_with;
use crate::enrich::Backfill;
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_filter::packs::upgrade::ensure_seeded;
use lodestar_filter::{Action, Core, CsList, Engine, Handle, Lists, Pack, Switches, TermSet};
use lodestar_metainfo::Info;
use lodestar_store::{
    ClassCorrection, NewTorrent, PACKS_FRESH_KEY, SourceId, Store, StoreConfig, flags,
};

use super::UNREACHED;

const MARKS: i64 = flags::HIDDEN | flags::DEMOTED | flags::FLAGGED;

/// Release names the store is built from: plain ones, scene-style rips
/// (what a copy pack reads), names your rules match, and the stand-in
/// child-safety terms, which the core holds.
const NAMES: &[&str] = &[
    "Another.Film.2001.1080p.mkv",
    "Quiet Lake Photographs (2019)",
    "King.Infinite.1989.480p.BluRay.DD5.1.x264-DQMTRL.mkv",
    "Vertex.S11E03.720p.BluRay.x264-NebulQRG.mkv",
    "The.Lantern.Keeper.2021.CAM.x264-OAKUM.mkv",
    "FREE.Promo.Pack.Click.Here",
    "Spam.Bundle.Visit.Our.Site",
    "Mountain.Walk.Flagme.2015.mp3",
    "rolea lexa.mkv",
];

/// Your rules a store may carry: query and action.
const RULES: &[(&str, Action)] = &[
    ("promo", Action::Hide),
    ("spam", Action::Demote),
    ("flagme", Action::Flag),
];

/// The filter as a server loads it from `store`: the stand-in core's
/// terms, then the store's switches, packs and rules.
pub(super) fn served(store: &Store) -> Handle {
    let lists = Lists {
        sexual: TermSet::of(&["lexa"]),
        child_roles: TermSet::of(&["rolea"]),
        codes: TermSet::of(&["codex"]),
    };
    let filter = Handle::new(Engine::new(Core::new(
        lists,
        CsList::default(),
        Switches::default(),
    )));
    let from = crate::StoreFilter::read(store).unwrap();
    assert!(crate::load_filter(&filter, &from).is_empty());
    filter
}

fn add(store: &mut Store, name: &str, n: usize) -> i64 {
    let raw = to_vec(&OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(1 << 30)),
            (
                b"name".to_vec(),
                OwnedValue::Bytes(name.as_bytes().to_vec()),
            ),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
            // Distinct pieces, so each torrent has its own hash.
            (
                b"pieces".to_vec(),
                OwnedValue::Bytes((n as u32).to_be_bytes().repeat(5)),
            ),
        ]
        .into_iter()
        .collect(),
    ));
    let info = Info::parse(&raw).unwrap();
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_000,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        }])
        .unwrap()[0]
        .id()
}

/// Runs the re-judge of stored torrents to its end with the filter the
/// store now records, and returns how many torrents it judged.
pub(super) fn judge_all(store: &mut Store) -> usize {
    let filter = served(store);
    let ctx = Backfill {
        filter: Some(&filter),
        sealer: None,
        quarantine_secs: 30 * 86_400,
        adult: Default::default(),
    };
    let judge = lodestar_filter::reclassify::rejudge_core_views;
    let mut judged = 0;
    for _ in 0..10_000 {
        let Some(b) = rejudge_with(store, &filter, 4, &ctx, &|_, _| {}, &judge, UNREACHED).unwrap()
        else {
            return judged;
        };
        assert!(!b.rejected && !b.engine_behind, "{b:?}");
        judged += b.judged;
        if b.finished {
            return judged;
        }
    }
    panic!("the re-judge ends");
}

/// Every stored torrent's id and flags, and the hashes held back.
pub(super) fn snapshot(store: &Store) -> (Vec<(i64, i64)>, usize) {
    let rows = store
        .ids_after(0, usize::MAX)
        .unwrap()
        .into_iter()
        .map(|id| (id, store.torrent_any(id).unwrap().expect("stored").flags))
        .collect();
    let held: i64 = store
        .connection()
        .query_row(
            "SELECT (SELECT count(*) FROM tombstones) + (SELECT count(*) FROM quarantine)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    (rows, held as usize)
}

/// How a generated store is set up before its first judgment.
#[derive(Debug, Clone)]
pub(super) struct Setup {
    names: Vec<usize>,
    rules: Vec<bool>,
    /// The store is new (its packs seeded on), or an earlier build's
    /// (seeded off); `None`: the packs never seeded.
    packs: Option<bool>,
    copy_off: bool,
    /// Marks the re-judge can't give again (kept), by torrent.
    kept: Vec<Option<i64>>,
    /// Your correction (Is adult or Not adult, Not junk), by torrent.
    corrections: Vec<Option<ClassCorrection>>,
}

pub(super) fn setup() -> impl Strategy<Value = Setup> {
    (1usize..10)
        .prop_flat_map(|n| {
            (
                prop::collection::vec(0..NAMES.len(), n),
                prop::collection::vec(any::<bool>(), RULES.len()),
                prop::option::of(any::<bool>()),
                any::<bool>(),
                prop::collection::vec(
                    prop::option::weighted(
                        0.3,
                        prop::sample::select(vec![flags::HIDDEN, flags::DEMOTED, flags::FLAGGED]),
                    ),
                    n,
                ),
                prop::collection::vec(
                    prop::option::weighted(
                        0.4,
                        (prop::option::of(any::<bool>()), any::<bool>())
                            .prop_map(|(adult, not_junk)| ClassCorrection { adult, not_junk }),
                    ),
                    n,
                ),
            )
        })
        .prop_map(|(names, rules, packs, copy_off, kept, corrections)| Setup {
            names,
            rules,
            packs,
            copy_off,
            kept,
            corrections,
        })
}

pub(super) fn build(s: &Setup) -> Store {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let manifest = served(&store).current().manifest.clone();
    match s.packs {
        Some(true) => {
            ensure_seeded(&mut store, &manifest, 1).unwrap();
        }
        Some(false) => {
            store.update_settings_text(&[], &[PACKS_FRESH_KEY]).unwrap();
            ensure_seeded(&mut store, &manifest, 1).unwrap();
        }
        None => {}
    }
    if s.copy_off {
        store
            .set_pack_switch(Pack::UnauthorisedCopy.as_str(), false)
            .unwrap();
    }
    for (on, (query, action)) in s.rules.iter().zip(RULES) {
        if *on {
            store.add_rule(query, action.code(), None, None).unwrap();
        }
    }
    for (n, &name) in s.names.iter().enumerate() {
        let id = add(&mut store, NAMES[name], n);
        if let Some(c) = s.corrections[n] {
            store.set_correction(id, c).unwrap();
        }
        if let Some(mark) = s.kept[n] {
            store
                .connection()
                .execute(
                    "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1",
                    [id, mark | flags::MARKS_KEPT],
                )
                .unwrap();
        }
    }
    store
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    /// A store judged by today's filter, then a core rule switched off and
    /// on again: every torrent is judged again, and every decision, mark
    /// and kept mark is as it was.
    #[test]
    fn a_rule_switched_off_and_on_again_changes_no_torrent(s in setup()) {
        let mut store = build(&s);
        judge_all(&mut store);
        let before = snapshot(&store);
        // A kept mark survives the first judgment.
        for (n, kept) in s.kept.iter().enumerate() {
            let Some(mark) = kept else { continue };
            if let Some((_, f)) = before.0.iter().find(|(id, _)| *id == n as i64 + 1) {
                prop_assert!(f & mark != 0 && f & flags::MARKS_KEPT != 0, "{f:#x}");
            }
        }

        store.set_core_switch("CS-4a", false).unwrap();
        store.set_core_switch("CS-4a", true).unwrap();
        let judged = judge_all(&mut store);
        prop_assert_eq!(judged, before.0.len(), "every stored torrent judged again");
        prop_assert_eq!(snapshot(&store), before);
    }
}

/// A store an earlier build seeded keeps its packs off at its first
/// re-judge: no pack is switched on, and nothing gets a pack's mark. The
/// same torrents in a new store, whose packs are seeded on, do: the names
/// are ones a pack marks.
#[test]
fn an_earlier_builds_packs_stay_as_seeded_through_a_rejudge() {
    let scene = [2, 3, 4];
    let marked = |earlier: bool| {
        let s = Setup {
            names: scene.to_vec(),
            rules: vec![false; RULES.len()],
            packs: Some(!earlier),
            copy_off: false,
            kept: vec![None; scene.len()],
            corrections: vec![None; scene.len()],
        };
        let mut store = build(&s);
        let switches = store.rule_set().unwrap().pack_switches;
        assert_eq!(judge_all(&mut store), scene.len());
        assert_eq!(
            store.rule_set().unwrap().pack_switches,
            switches,
            "the re-judge changes no pack"
        );
        if earlier {
            assert!(switches.iter().all(|(_, on)| !on), "{switches:?}");
        }
        snapshot(&store)
            .0
            .iter()
            .filter(|(_, f)| f & MARKS != 0)
            .count()
    };
    assert_eq!(marked(true), 0);
    assert_eq!(marked(false), scene.len());
}
