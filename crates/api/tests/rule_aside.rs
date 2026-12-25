//! A change to one of your rules that hides or holds back puts the stored
//! torrents the search index finds for its query aside, in the change's
//! own transaction (§20.3): nothing serves them from that moment, and the
//! writer's judgment of what waits serves each one the rule doesn't hold
//! with the marks today's filter gives it.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use lodestar_api::dto::filters::{Assessment, Change, MatchInput};
use lodestar_api::filters::FiltersApi;
use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_filter::Handle;
use lodestar_metainfo::Info;
use lodestar_pipeline::enrich::Backfill;
use lodestar_search::SearchIndex;
use lodestar_store::{
    ClassCorrection, HotColumns, NewTorrent, SourceId, Store, StoreConfig, SwarmHot, flags,
};

#[path = "support/older_index.rs"]
mod older_index;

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
        let ids = lodestar_search::hashes::StoreHashes::open(
            &dir.path().join("t.db"),
            StoreConfig::default(),
        );
        let index = SearchIndex::in_memory()
            .unwrap()
            .with_hash_ids(Arc::new(ids.unwrap()));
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
            None,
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

/// A rule in shadow mode and a rule that only flag put nothing aside:
/// their torrents are judged by the re-judge of every stored torrent.
#[test]
fn other_rules_put_nothing_aside() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022"], true);
    add_rule(&api, "garden", "hide", Some(7));
    add_rule(&api, "garden", "flag", None);
    assert!(served(&api, ids[0]));
}

/// With no search index, every stored torrent is read and matched: the
/// rule's own are put aside.
#[test]
fn with_no_index_every_stored_torrent_is_read() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"], false);
    add_rule(&api, "garden", "quarantine", None);
    assert!(!served(&api, ids[0]));
    assert!(served(&api, ids[1]));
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

/// Stores a torrent named `name` after the index was built; its id.
fn store_after(api: &FiltersApi, name: &str) -> i64 {
    let raw = raw(name);
    let info = Info::parse(&raw).unwrap();
    api.store
        .lock()
        .unwrap()
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: NOW - 100,
            metadata_at: NOW - 100,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        }])
        .unwrap()[0]
        .id()
}

/// Torrents stored after the index's watermark: the change reads each
/// from the store and puts aside only those the rule matches.
#[test]
fn a_rule_change_puts_aside_what_it_matches_among_unindexed_torrents() {
    let (api, ids, _dir) = setup(&["Lake Walk 2021"], true);
    let garden = store_after(&api, "Garden Tour 2022");
    let lake = store_after(&api, "Lake Swim 2023");
    add_rule(&api, "garden", "hide", None);
    assert!(!served(&api, garden), "the rule's own, past the watermark");
    assert!(served(&api, lake), "past the watermark, not the rule's");
    assert!(served(&api, ids[0]));
    judge_waiting(&api);
    assert!(served(&api, garden));
}

fn apply(api: &FiltersApi, change: Change) {
    api.apply(&change, Assessment::default(), NOW).unwrap();
}

fn hidden(api: &FiltersApi, id: i64) -> bool {
    let store = api.store.lock().unwrap();
    store.torrent(id).unwrap().unwrap().flags & flags::HIDDEN != 0
}

fn hex(api: &FiltersApi, id: i64) -> String {
    let store = api.store.lock().unwrap();
    store
        .torrent(id)
        .unwrap()
        .unwrap()
        .info_hash
        .0
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A hide rule on `query`, judged: its torrents served with the mark.
fn hide_rule(api: &FiltersApi, query: &str) -> i64 {
    add_rule(api, query, "hide", None);
    judge_waiting(api);
    let store = api.store.lock().unwrap();
    store.rule_set().unwrap().rules.last().unwrap().id
}

fn exception(api: &FiltersApi, rule: i64, what: MatchInput) -> i64 {
    apply(
        api,
        Change::AddException {
            rule: format!("U-{rule}"),
            what,
        },
    );
    judge_waiting(api);
    let store = api.store.lock().unwrap();
    store.rule_set().unwrap().exceptions.last().unwrap().id
}

/// Removing an exception to a rule that hides, by torrent or by query,
/// puts aside what it exempted at the change, and only that: by query,
/// what both its query and the rule's match.
#[test]
fn removing_an_exception_puts_aside_what_it_exempted() {
    let (api, ids, _dir) = setup(
        &[
            "Garden Tour 2022",
            "Garden Party 2019",
            "Lake Walk 2021",
            "Lake Party 2020",
        ],
        true,
    );
    let rule = hide_rule(&api, "garden");
    let by_hash = exception(
        &api,
        rule,
        MatchInput {
            hashes: Some(vec![hex(&api, ids[0])]),
            ..MatchInput::default()
        },
    );
    let by_query = exception(
        &api,
        rule,
        MatchInput {
            query: Some("party".into()),
            ..MatchInput::default()
        },
    );
    apply(&api, Change::RemoveException { id: by_hash });
    assert!(!served(&api, ids[0]), "the exception's torrent");
    assert!(served(&api, ids[1]) && served(&api, ids[2]));
    apply(&api, Change::RemoveException { id: by_query });
    assert!(!served(&api, ids[1]), "what the exception's query matches");
    assert!(served(&api, ids[2]));
    assert!(
        served(&api, ids[3]),
        "the exception's query, not the rule's"
    );
    judge_waiting(&api);
    assert!(served(&api, ids[0]) && hidden(&api, ids[0]));
    assert!(served(&api, ids[1]) && hidden(&api, ids[1]));
}

/// Removing an *Always allow* entry puts aside what it matches at the
/// change.
#[test]
fn removing_an_allow_entry_puts_aside_what_it_matches() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"], true);
    apply(
        &api,
        Change::AddAllow {
            query: "garden".into(),
        },
    );
    let allow = api.store.lock().unwrap().rule_set().unwrap().allow[0].0;
    apply(&api, Change::RemoveAllow { id: allow });
    assert!(!served(&api, ids[0]));
    assert!(served(&api, ids[1]));
    judge_waiting(&api);
    assert!(served(&api, ids[0]));
}

/// Undo puts aside what the set it goes back to acts on and the current
/// one doesn't: a hide rule it brings back, and an exception it drops.
#[test]
fn undo_puts_aside_what_it_brings_back() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"], true);
    let rule = hide_rule(&api, "garden");
    apply(&api, Change::RemoveRule { id: rule });
    judge_waiting(&api);
    assert!(served(&api, ids[0]));
    // Undo brings the rule back.
    apply(&api, Change::Undo);
    assert!(!served(&api, ids[0]), "the rule it brings back");
    assert!(served(&api, ids[1]));
    judge_waiting(&api);
    assert!(served(&api, ids[0]));

    // An exception added, then undone.
    let rule = api.store.lock().unwrap().rule_set().unwrap().rules[0].id;
    exception(
        &api,
        rule,
        MatchInput {
            hashes: Some(vec![hex(&api, ids[0])]),
            ..MatchInput::default()
        },
    );
    apply(&api, Change::Undo);
    assert!(!served(&api, ids[0]), "the exception it drops");
    assert!(served(&api, ids[1]));
}

/// Among torrents stored after the watermark, the pre-scan matches a rule
/// by hash, and puts aside one whose file list won't read.
#[test]
fn the_pre_scan_matches_by_hash_and_puts_aside_what_wont_read() {
    let (api, _, _dir) = setup(&["Lake Walk 2021"], true);
    let by_hash = store_after(&api, "Harbour Tour 2022");
    let unread = store_after(&api, "Hill Walk 2023");
    let other = store_after(&api, "River Swim 2023");
    api.store
        .lock()
        .unwrap()
        .connection()
        .execute("DELETE FROM torrent_files WHERE torrent_id = ?1", [unread])
        .unwrap();
    let rule = format!("hash:{}", hex(&api, by_hash));
    add_rule(&api, &rule, "hide", None);
    assert!(!served(&api, by_hash), "matched by hash");
    assert!(!served(&api, unread), "won't read");
    assert!(served(&api, other));
}

/// The info dict of a torrent of `files`: each one's path, length and
/// `attr`. Its pieces are 64 KiB.
fn raw_listed(name: &str, files: &[(&str, i64, &str)]) -> Vec<u8> {
    let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    let list = files
        .iter()
        .map(|(path, length, attr)| {
            OwnedValue::Dict(
                [
                    (b"attr".to_vec(), b(attr)),
                    (b"length".to_vec(), OwnedValue::Int(*length)),
                    (
                        b"path".to_vec(),
                        OwnedValue::List(path.split('/').map(b).collect()),
                    ),
                ]
                .into_iter()
                .collect(),
            )
        })
        .collect();
    to_vec(&OwnedValue::Dict(
        [
            (b"files".to_vec(), OwnedValue::List(list)),
            (b"name".to_vec(), b(name)),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 16)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .collect(),
    ))
}

/// Stores a torrent of `files`, whole or as a `partial` list; its id and
/// the size shown. A partial list's torrent states 12,345 bytes more than
/// the list holds.
fn store_listed(
    api: &FiltersApi,
    name: &str,
    files: &[(&str, i64, &str)],
    partial: bool,
) -> (i64, u64) {
    let raw = raw_listed(name, files);
    let info = Info::parse(&raw).unwrap();
    let new = NewTorrent {
        info: &info,
        raw_info: (!partial).then_some(raw.as_slice()),
        discovered_at: NOW - 100,
        metadata_at: NOW - 100,
        extra_flags: if partial { flags::FILES_PARTIAL } else { 0 },
        source: SourceId::new(0).unwrap(),
    };
    let mut store = api.store.lock().unwrap();
    let id = store.insert(&[new]).unwrap()[0].id();
    if partial {
        store
            .connection()
            .execute(
                "UPDATE torrents SET size = size + 12345 WHERE id = ?1",
                [id],
            )
            .unwrap();
    }
    (id, store.torrent(id).unwrap().unwrap().size)
}

/// A rule's `size:` puts aside what the filter reads that size for: the
/// content files' sizes, not the size shown, where the two differ.
#[test]
fn a_size_rule_puts_aside_by_the_content_files_sizes() {
    let (mut api, ids, _dir) = setup(&["Garden Tour 2022"], true);
    // Both are content files by the rule.
    let files = [("walk.mkv", 1_000, ""), ("more.mkv", 500, "p")];
    let (walk, shown) = store_listed(&api, "Lake Walk 2021", &files, false);
    assert_eq!(shown, 1_000, "the size shown");
    index(&mut api, None);
    add_rule(&api, "size:1500", "hide", None);
    assert!(!served(&api, walk), "found by the index");
    assert!(served(&api, ids[0]));
}

/// Torrents to try `size:` rules on: each one's id with the size a rule
/// reads, worked out here; the sizes to ask for; and, for each torrent
/// read at another size than the one shown, a limit between the two.
struct Sized {
    torrents: Vec<(i64, u64)>,
    /// The file count a rule reads for each, in the same order.
    counts: Vec<u64>,
    sizes: BTreeSet<u64>,
    limits: BTreeSet<u64>,
}

/// Stores, beside `lone` of one 1 GiB file, whole and partial file lists
/// with a file that has padding's attribute, name and place in the pieces
/// in every combination. Each is named *Lake Walk*.
fn store_sized(api: &FiltersApi, lone: i64) -> Sized {
    const PIECE: i64 = 1 << 16;
    let mut torrents: Vec<(i64, u64)> = vec![(lone, 1 << 30)];
    let mut sizes = BTreeSet::from([1u64 << 30]);
    let mut limits = BTreeSet::new();
    let mut counts = vec![1];
    for path in [".pad/7", "_____padding_file_7_", "more.mkv"] {
        for attr in ["", "p"] {
            for to_the_piece in [true, false] {
                for partial in [false, true] {
                    // A length of its own, 1,000 bytes into a piece.
                    let n = torrents.len() as i64;
                    let first = n * PIECE + 1_000;
                    let second = PIECE - 1_000 - i64::from(!to_the_piece);
                    let files = [("walk.mkv", first, ""), (path, second, attr)];
                    let name = format!("Lake Walk {n}");
                    let (id, shown) = store_listed(api, &name, &files, partial);
                    // A padding name claims padding as the attribute does;
                    // the attribute alone doesn't make it so.
                    let padding = path != "more.mkv" && to_the_piece;
                    let read = match (partial, padding) {
                        (true, _) => shown,
                        (false, true) => first as u64,
                        (false, false) => (first + second) as u64,
                    };
                    if read != shown {
                        limits.insert(read.midpoint(shown));
                    }
                    torrents.push((id, read));
                    // What's listed, whole or not.
                    counts.push(if padding { 1 } else { 2 });
                    sizes.extend([read, shown, first as u64, (first + second) as u64]);
                }
            }
        }
    }
    assert!(!limits.is_empty(), "some are read at another size");
    Sized {
        torrents,
        counts,
        sizes,
        limits,
    }
}

/// The index and the filter read one size. Over [`store_sized`]'s
/// torrents, a `size:` rule, its negation, and one on each side of a limit
/// between the size read and the size shown put aside exactly the torrents
/// the filter then hides, judging every one.
#[test]
fn a_size_rule_puts_aside_exactly_what_the_filter_hides() {
    let (mut api, ids, _dir) = setup(&["Lake Walk 2021"], false);
    let Sized {
        torrents,
        sizes,
        limits,
        ..
    } = store_sized(&api, ids[0]);
    // Each query with the sizes it matches.
    let mut rules: Vec<(String, std::ops::RangeInclusive<u64>, bool)> = Vec::new();
    for n in sizes {
        rules.push((format!("walk size:{n}B..{n}B"), n..=n, true));
        rules.push((format!("walk -size:{n}B..{n}B"), n..=n, false));
    }
    for n in limits {
        rules.push((format!("size:<{n}B"), 0..=n - 1, true));
        rules.push((format!("size:>{n}B"), n + 1..=u64::MAX, true));
        rules.push((format!("walk -size:<{n}B"), 0..=n - 1, false));
        rules.push((format!("walk -size:>{n}B"), n + 1..=u64::MAX, false));
    }
    puts_aside_what_the_filter_hides(&mut api, &torrents, rules);
}

/// The same for the number of files.
#[test]
fn a_file_count_rule_puts_aside_exactly_what_the_filter_hides() {
    let (mut api, ids, _dir) = setup(&["Lake Walk 2021"], false);
    let sized = store_sized(&api, ids[0]);
    let read: Vec<(i64, u64)> = (sized.torrents.iter().zip(sized.counts))
        .map(|((id, _), n)| (*id, n))
        .collect();
    let store = api.store.lock().unwrap();
    let shown = |id: i64| store.torrent(id).unwrap().unwrap().file_count;
    assert!(read.iter().any(|&(id, n)| shown(id) != n), "some differ");
    drop(store);
    let rules = vec![
        ("walk files:1".to_owned(), 1..=1, true),
        ("walk files:2".to_owned(), 2..=2, true),
        ("walk -files:2".to_owned(), 2..=2, false),
        ("files:>1".to_owned(), 2..=u64::MAX, true),
        ("walk -files:<2".to_owned(), 0..=1, false),
    ];
    puts_aside_what_the_filter_hides(&mut api, &read, rules);
}

/// Adds each rule in turn, with what the torrents it matches are read at
/// (or, `false`, those it doesn't): it puts aside exactly the torrents the
/// filter then hides, judging every one.
fn puts_aside_what_the_filter_hides(
    api: &mut FiltersApi,
    torrents: &[(i64, u64)],
    rules: Vec<(String, std::ops::RangeInclusive<u64>, bool)>,
) {
    let all: Vec<i64> = torrents.iter().map(|(id, _)| *id).collect();
    let judge_every = |api: &FiltersApi| {
        judge_waiting(api);
        {
            let store = api.store.lock().unwrap();
            let c = store.connection();
            c.execute(
                "UPDATE torrents SET flags = flags | ?1",
                [flags::LIST_PENDING],
            )
            .unwrap();
            c.execute("INSERT INTO list_pending (id) SELECT id FROM torrents", [])
                .unwrap();
        }
        judge_waiting(api);
    };
    for (query, range, inside) in rules {
        let want: Vec<i64> = torrents
            .iter()
            .filter(|(_, read)| range.contains(read) == inside)
            .map(|(id, _)| *id)
            .collect();
        // Indexed as stored now, so the change reads the index for
        // every torrent and none from the store.
        index(api, None);
        {
            let index = api.index.as_ref().unwrap().index();
            let store = api.store.lock().unwrap();
            assert_eq!(index.watermark().unwrap(), store.max_id().unwrap());
            let seq = index.reindex_watermark().unwrap();
            assert!(store.reindex_after(seq, 1).unwrap().is_empty());
        }
        add_rule(api, &query, "hide", None);
        let aside: Vec<i64> = all.iter().copied().filter(|&id| !served(api, id)).collect();
        assert_eq!(aside, want, "put aside for {query}");
        judge_every(api);
        let hides: Vec<i64> = all.iter().copied().filter(|&id| hidden(api, id)).collect();
        assert_eq!(hides, want, "hidden by {query}");
        let id = api.store.lock().unwrap().rule_set().unwrap().rules[0].id;
        apply(api, Change::RemoveRule { id });
        judge_every(api);
        assert!(all.iter().all(|&id| !hidden(api, id)));
    }
}

/// Serves `api`'s store as it stands from an index of the version before
/// this one, as during a rebuild.
fn index_older(api: &mut FiltersApi, dir: &std::path::Path) {
    let mut store = api.store.lock().unwrap();
    {
        let index = SearchIndex::open(&lodestar_search::index_dir(dir)).unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        while w.catch_up(&mut store, 1_000).unwrap() > 0 {}
        w.commit().unwrap();
        w.finish().unwrap();
    }
    let older = (&lodestar_search::schema::V10_FIELDS[..], &[][..]);
    let handle = older_index::serve_older(dir, &dir.join("t.db"), &mut store, older);
    assert!(!handle.index().reads_rule_sizes());
    drop(store);
    api.index = Some(handle);
}

/// While an index without the filter's size and file count serves, a rule on either
/// puts aside at least what the filter hides, however the clause is
/// nested, and nothing the rest of the rule leaves out.
#[test]
fn an_older_index_puts_aside_every_torrent_a_size_rule_may_match() {
    let (mut api, ids, dir) = setup(&["Lake Walk 2021", "Garden Tour 2022"], false);
    let sized = store_sized(&api, ids[0]);
    let garden = ids[1];
    index_older(&mut api, dir.path());
    let all: Vec<i64> = sized.torrents.iter().map(|(id, _)| *id).collect();
    let log = api.index.as_ref().unwrap().index().reindex_watermark();
    let log = log.unwrap();
    let aside = |query: &str| {
        {
            let index = api.index.as_ref().unwrap().index();
            let store = api.store.lock().unwrap();
            assert_eq!(index.watermark().unwrap(), store.max_id().unwrap());
            let seq = index.reindex_watermark().unwrap();
            assert!(store.reindex_after(seq, 1).unwrap().is_empty());
        }
        add_rule(&api, query, "hide", None);
        let every = all.iter().copied().chain([garden]);
        let aside: Vec<i64> = every.filter(|&id| !served(&api, id)).collect();
        // Back as it was indexed, for the next rule.
        let id = api.store.lock().unwrap().rule_set().unwrap().rules[0].id;
        apply(&api, Change::RemoveRule { id });
        let store = api.store.lock().unwrap();
        let c = store.connection();
        let clear = "UPDATE torrents SET flags = flags & ~?1";
        c.execute(clear, [flags::LIST_PENDING]).unwrap();
        c.execute_batch("DELETE FROM list_pending").unwrap();
        // The log as it was too: a seq missing from it reads as pruned.
        c.execute("DELETE FROM reindex_log WHERE seq > ?1", [log])
            .unwrap();
        c.execute(
            "UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'reindex_log'",
            [log],
        )
        .unwrap();
        aside
    };
    for n in &sized.limits {
        let over = |read: u64| read > *n;
        // Each query with whether it matches a *Lake Walk* read over the
        // limit, and one read under it.
        for (query, matches) in [
            (format!("walk size:>{n}B"), [true, false]),
            (format!("walk size:<{n}B"), [false, true]),
            (format!("walk -size:<{n}B"), [true, false]),
            (format!("walk -size:>{n}B"), [false, true]),
            (format!("walk (size:>{n}B | tour)"), [true, false]),
            (format!("walk -(size:<{n}B | tour)"), [true, false]),
            (format!("walk -(lake size:<{n}B)"), [true, false]),
            (format!("walk -(lake -size:>{n}B)"), [true, false]),
        ] {
            let aside = aside(&query);
            for (id, read) in &sized.torrents {
                if matches[usize::from(!over(*read))] {
                    assert!(aside.contains(id), "{query} at {read}");
                }
            }
            assert!(!aside.contains(&garden), "{query}: not a walk");
        }
    }
    // And one on the number of files.
    for (query, matches) in [
        ("walk files:1", [true, false]),
        ("walk files:2", [false, true]),
        ("walk -files:1", [false, true]),
        ("walk -(files:2 | tour)", [true, false]),
    ] {
        let aside = aside(query);
        for ((id, _), n) in sized.torrents.iter().zip(&sized.counts) {
            if matches[usize::from(*n == 2)] {
                assert!(aside.contains(id), "{query} at {n}");
            }
        }
        assert!(!aside.contains(&garden), "{query}: not a walk");
    }
    // A rule that reads neither is searched for as it is.
    assert_eq!(aside("tour"), [garden]);
}

/// A classification rule on the size or the number of files marks every
/// torrent it matches for detection, whichever index serves.
#[test]
fn a_size_rule_marks_what_it_matches_on_either_index() {
    for older in [false, true] {
        for (query, one, two) in [
            ("walk size:1500B..1500B", true, false),
            ("walk -size:1000B..1000B", true, false),
            ("walk files:2", true, true),
            ("walk -files:1", true, true),
        ] {
            let (mut api, ids, dir) = setup(&["Garden Tour 2022"], false);
            // All are content files by the rule.
            let files = [("walk.mkv", 1_000, ""), ("more.mkv", 500, "p")];
            let (walk, _) = store_listed(&api, "Lake Walk 2021", &files, false);
            let files = [("walk.mkv", 600, ""), ("more.mkv", 400, "p")];
            let (other, _) = store_listed(&api, "Lake Walk 2022", &files, false);
            for (id, name) in [
                (ids[0], "Garden Tour 2022"),
                (walk, "Lake Walk 2021"),
                (other, "Lake Walk 2022"),
            ] {
                set_class(&api, id, name, None);
            }
            if older {
                index_older(&mut api, dir.path());
            } else {
                index(&mut api, None);
            }
            let marked = || {
                let store = api.store.lock().unwrap();
                store
                    .unenriched(0, lodestar_classify::ENRICHMENT_VERSION, 10)
                    .unwrap()
            };
            assert!(marked().is_empty(), "all are classified");
            let body = lodestar_api::dto::filters::ClassRuleBody {
                query: query.into(),
                adult: true,
            };
            let queued = api.add_class_rule(&body, NOW).unwrap().queued;
            let marked = marked();
            assert_eq!(queued, Some(marked.len()), "{query}, older: {older}");
            assert!(!one || marked.contains(&walk), "{query}, older: {older}");
            assert!(!two || marked.contains(&other), "{query}, older: {older}");
            assert!(!marked.contains(&ids[0]), "{query}: not a walk");
        }
    }
}

/// Past the bound with an excluded `largest:` left open too, an older index
/// is searched with the sizes left open and `largest:` as it's indexed.
#[test]
fn an_older_index_past_the_bound_still_leaves_the_size_open() {
    let (mut api, ids, dir) = setup(&["Lake Walk 2021", "Garden Tour 2022"], false);
    let files = [("walk.mkv", 1_000, ""), ("more.mkv", 500, "p")];
    let (walk, _) = store_listed(&api, "Lake Walk 2022", &files, false);
    index_older(&mut api, dir.path());
    fill_up_to(&api, lodestar_store::MAX_ASIDE - 1);
    let rule = "walk size:1500B..1500B -largest:>1MB";
    add_rule(&api, rule, "hide", None);
    assert!(!served(&api, walk));
    assert!(served(&api, ids[0]) && served(&api, ids[1]));
}

/// A rule that excludes a size of the largest file puts a torrent that is
/// only padding aside too, whichever index serves: the filter reads no
/// largest file there. One that asks for a size leaves it.
#[test]
fn an_excluded_largest_file_puts_only_padding_aside_too() {
    for older in [false, true] {
        for (query, want) in [
            ("walk -largest:<1KB", [true, true, false]),
            ("walk -(largest:<1KB | tour)", [true, true, false]),
            ("walk -largest:>1KB", [true, false, false]),
            ("walk largest:>1KB", [false, true, false]),
            ("walk -(tour -largest:<1KB)", [true, true, false]),
        ] {
            let (mut api, ids, dir) = setup(&["Lake Walk 2021", "Garden Tour 2022"], false);
            let (padding, _) = store_listed(&api, "Lake Walk 2022", &[(".pad/0", 0, "p")], false);
            if older {
                index_older(&mut api, dir.path());
            } else {
                index(&mut api, None);
            }
            let torrents = [padding, ids[0], ids[1]];
            add_rule(&api, query, "hide", None);
            let aside = torrents.map(|id| !served(&api, id));
            for (aside, want) in aside.iter().zip(want) {
                assert!(*aside || !want, "{query}, older: {older}: {aside:?}");
            }
            assert!(!aside[2], "{query}: not a walk");
            if query == "walk largest:>1KB" {
                assert_eq!(aside, want, "one that asks for a size is as it was");
            }
            judge_waiting(&api);
            // The filter keeps no torrent that is only padding, rule or not.
            assert_eq!(
                ids.iter().map(|&id| hidden(&api, id)).collect::<Vec<_>>(),
                want[1..],
                "{query}"
            );
        }
    }
}

/// Past the bound with it left open, the index is searched for the rule as
/// it is.
#[test]
fn an_excluded_largest_file_past_the_bound_is_read_as_indexed() {
    let (mut api, ids, _dir) = setup(&["Lake Walk 2021", "Garden Tour 2022"], false);
    let files = [("walk.mkv", 1_000, "")];
    let (small, _) = store_listed(&api, "Lake Walk 2022", &files, false);
    index(&mut api, None);
    fill_up_to(&api, lodestar_store::MAX_ASIDE - 1);
    add_rule(&api, "walk -largest:>1MB", "hide", None);
    assert!(!served(&api, small));
    assert!(served(&api, ids[0]) && served(&api, ids[1]));
}

/// Stores `n` torrents past the watermark, with no file list to read, so
/// each is put aside whatever the rule.
fn fill_up_to(api: &FiltersApi, n: usize) {
    api.store
        .lock()
        .unwrap()
        .connection()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
             SELECT randomblob(20), 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1 FROM n",
            [n as i64],
        )
        .unwrap();
}

/// Where an older index finds more than the bound allows with the size
/// left open, it's searched with the rule as it is.
#[test]
fn an_older_index_past_the_bound_reads_the_size_shown() {
    let (mut api, ids, dir) = setup(&["Lake Walk 2021", "Garden Tour 2022"], false);
    let files = [("walk.mkv", 1_000, "")];
    let (small, _) = store_listed(&api, "Lake Walk 2022", &files, false);
    index_older(&mut api, dir.path());
    // With one more torrent they're as many as the bound allows, with two
    // too many.
    fill_up_to(&api, lodestar_store::MAX_ASIDE - 1);
    add_rule(&api, "walk size:<1MB", "hide", None);
    assert!(!served(&api, small));
    assert!(served(&api, ids[0]) && served(&api, ids[1]));
}

/// More than `MAX_ASIDE` torrents to put aside: none are, and the re-judge
/// of every stored torrent judges them.
#[test]
fn a_change_past_the_bound_puts_nothing_aside() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022"], true);
    api.store
        .lock()
        .unwrap()
        .connection()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
             SELECT randomblob(20), 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1 FROM n",
            [lodestar_store::MAX_ASIDE as i64],
        )
        .unwrap();
    add_rule(&api, "garden", "hide", None);
    assert!(served(&api, ids[0]));
}

/// Removing an exception to a rule that's off puts nothing aside; once
/// it's on, removing one puts aside what the exception covered.
#[test]
fn removing_an_exception_follows_its_rule_and_kind() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"], true);
    let rule = hide_rule(&api, "garden");
    let by_query = exception(
        &api,
        rule,
        MatchInput {
            query: Some("tour".into()),
            ..MatchInput::default()
        },
    );
    let by_hash = exception(
        &api,
        rule,
        MatchInput {
            hashes: Some(vec![hex(&api, ids[0])]),
            ..MatchInput::default()
        },
    );
    apply(
        &api,
        Change::UpdateRule {
            id: rule,
            query: None,
            action: None,
            enabled: Some(false),
            unless: None,
            shadow_days: None,
        },
    );
    apply(&api, Change::RemoveException { id: by_hash });
    assert!(served(&api, ids[0]), "the rule is off");
    apply(
        &api,
        Change::UpdateRule {
            id: rule,
            query: None,
            action: None,
            enabled: Some(true),
            unless: None,
            shadow_days: None,
        },
    );
    judge_waiting(&api);
    assert!(served(&api, ids[0]));
    apply(&api, Change::RemoveException { id: by_query });
    assert!(!served(&api, ids[0]), "the rule is on");
    assert!(served(&api, ids[1]));
}

/// Undo puts aside what an *Always allow* entry it drops matches, and the
/// torrents of a rule it changes back into one that hides.
#[test]
fn undo_puts_aside_for_dropped_entries_and_changed_rules() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022", "Lake Walk 2021"], true);
    apply(
        &api,
        Change::AddAllow {
            query: "lake".into(),
        },
    );
    apply(&api, Change::Undo);
    assert!(!served(&api, ids[1]), "the entry it drops");
    assert!(served(&api, ids[0]));
    judge_waiting(&api);

    let rule = hide_rule(&api, "garden");
    apply(
        &api,
        Change::UpdateRule {
            id: rule,
            query: None,
            action: Some("flag".into()),
            enabled: None,
            unless: None,
            shadow_days: None,
        },
    );
    judge_waiting(&api);
    assert!(served(&api, ids[0]));
    apply(&api, Change::Undo);
    assert!(!served(&api, ids[0]), "the rule it changes back");
    assert!(served(&api, ids[1]));
}

/// With a Neutralize entry on a word, a rule that excludes the word acts
/// on torrents that have it: the change puts those aside, found by the
/// index or read from the store.
#[test]
fn a_neutralized_word_counts_as_absent_for_what_a_change_puts_aside() {
    let (api, ids, _dir) = setup(&["Garden Sample 2022", "Lake Walk 2021"], true);
    let later = store_after(&api, "Garden Sample 2023");
    apply(
        &api,
        Change::AddOverride {
            what: MatchInput {
                keyword: Some("sample".into()),
                ..MatchInput::default()
            },
            neutralize: true,
            scope: None,
            expires_days: None,
            shadow_days: None,
        },
    );
    judge_waiting(&api);
    add_rule(&api, "garden -sample", "hide", None);
    assert!(!served(&api, ids[0]), "found by the index");
    assert!(!served(&api, later), "read from the store");
    assert!(served(&api, ids[1]));
    judge_waiting(&api);
    assert!(hidden(&api, ids[0]) && hidden(&api, later));
}

/// A torrent your Is adult correction makes adult is read as Adult too
/// for what a change puts aside, as the filter judges it.
#[test]
fn an_is_adult_correction_is_read_for_what_a_change_puts_aside() {
    let (api, _ids, _dir) = setup(&["Lake Walk 2021"], true);
    let corrected = store_after(&api, "Garden Tour 2022");
    let plain = store_after(&api, "Garden Party 2019");
    let adult = ClassCorrection {
        adult: Some(true),
        not_junk: false,
    };
    api.store
        .lock()
        .unwrap()
        .set_correction(corrected, adult)
        .unwrap();
    add_rule(&api, "type:adult", "hide", None);
    assert!(!served(&api, corrected));
    assert!(served(&api, plain));
    judge_waiting(&api);
    assert!(hidden(&api, corrected));
    // Removing an Always allow entry reads it the same way.
    let (api, _ids, _dir) = setup(&["Lake Walk 2021"], true);
    let corrected = store_after(&api, "Garden Tour 2022");
    api.store
        .lock()
        .unwrap()
        .set_correction(corrected, adult)
        .unwrap();
    apply(
        &api,
        Change::AddAllow {
            query: "type:adult".into(),
        },
    );
    judge_waiting(&api);
    let allow = api.store.lock().unwrap().rule_set().unwrap().allow[0].0;
    apply(&api, Change::RemoveAllow { id: allow });
    assert!(!served(&api, corrected));
}

/// A torrent an always-adult source found is read as adult whatever
/// type it's stored with: a rule on `type:adult` puts the indexed one
/// aside, and with no always-adult source, leaves it served.
#[test]
fn an_always_adult_source_is_read_for_indexed_torrents() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022"], true);
    add_rule(&api, "type:adult", "hide", None);
    assert!(served(&api, ids[0]));
    let (mut api, ids, _dir) = setup(&["Garden Tour 2022"], true);
    api.adult_sources = u64::MAX;
    add_rule(&api, "type:adult", "hide", None);
    assert!(!served(&api, ids[0]));
}

/// Indexes `api`'s store as it stands, with `hot` for swarm health.
fn index(api: &mut FiltersApi, hot: Option<Arc<HotColumns>>) {
    let mut index = SearchIndex::in_memory().unwrap();
    if let Some(hot) = hot {
        index = index.with_hot(hot);
    }
    {
        let mut store = api.store.lock().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 10_000).unwrap();
        w.commit().unwrap();
    }
    api.index = Some(index.into());
}

/// Stores torrent `id`, named `name`, classified as detection does with
/// `fix` (an Is adult or Not adult rule's), as the index reads it.
fn set_class(api: &FiltersApi, id: i64, name: &str, fix: Option<bool>) {
    let files = [lodestar_classify::FileInfo::new(vec![name.into()], 1 << 30)];
    let e = lodestar_pipeline::enrich::enrich_with_rule(name, &files, fix);
    api.store
        .lock()
        .unwrap()
        .set_enrichments(&[(id, e)])
        .unwrap();
}

/// Where an always-adult source makes a torrent adult, the filter reads
/// its type as adult: a rule that excludes another type acts on an
/// indexed torrent stored with that type.
#[test]
fn an_adult_reading_is_read_for_an_excluded_type() {
    let name = "Lantern.Bay.2019.1080p.WEB-DL.mkv";
    let (mut api, ids, _dir) = setup(&[name], false);
    set_class(&api, ids[0], name, None);
    index(&mut api, None);
    api.adult_sources = u64::MAX;
    add_rule(&api, "lantern -type:movie", "hide", None);
    assert!(!served(&api, ids[0]));
}

/// A torrent you corrected Not adult is stored and indexed as corrected,
/// while the filter reads it as detection classifies it: a rule on
/// `type:adult` puts it aside.
#[test]
fn a_corrected_torrent_is_read_for_what_a_change_puts_aside() {
    let name = "Brazzers.24.01.15.Some.Title.1080p.mp4";
    let (mut api, ids, _dir) = setup(&[name], false);
    set_class(&api, ids[0], name, Some(false));
    let not_adult = ClassCorrection {
        adult: Some(false),
        not_junk: false,
    };
    api.store
        .lock()
        .unwrap()
        .set_correction(ids[0], not_adult)
        .unwrap();
    index(&mut api, None);
    assert!(served(&api, ids[0]));
    add_rule(&api, "type:adult", "hide", None);
    assert!(!served(&api, ids[0]));
}

/// A torrent whose re-index is pending is read from the store: the index
/// holds the type it was stored with when indexed.
#[test]
fn a_pending_reindex_is_read_for_what_a_change_puts_aside() {
    let name = "Lantern.Bay.2019.1080p.WEB-DL.mkv";
    let (mut api, ids, _dir) = setup(&[name], false);
    set_class(&api, ids[0], name, Some(true));
    index(&mut api, None);
    set_class(&api, ids[0], name, None);
    api.store
        .lock()
        .unwrap()
        .connection()
        .execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [ids[0]])
        .unwrap();
    assert!(served(&api, ids[0]));
    add_rule(&api, "lantern -type:adult", "hide", None);
    assert!(!served(&api, ids[0]));
}

/// A rule reads swarm health as never scraped: `-seeders:>100` excludes
/// nothing, so a torrent with more seeders is put aside.
#[test]
fn swarm_health_reads_as_never_scraped() {
    let (mut api, ids, _dir) = setup(&["Garden Tour 2022"], false);
    let hot = Arc::new(HotColumns::new());
    let swarm = SwarmHot {
        seeders: 500,
        leechers: 1,
        trackers: 1,
        dht: lodestar_store::NEVER,
    };
    hot.set_swarm(ids[0] as u64, swarm);
    index(&mut api, Some(hot));
    add_rule(&api, "garden -seeders:>100", "hide", None);
    assert!(!served(&api, ids[0]));
}

/// Undo that brings back one of your rules whose query won't read holds
/// every torrent back: the search finds nothing, and the re-judge of
/// every stored torrent judges them.
#[test]
fn undo_with_a_rule_that_wont_read_searches_for_nothing() {
    let (api, ids, _dir) = setup(&["Garden Tour 2022"], true);
    add_rule(&api, "garden", "hide", None);
    judge_waiting(&api);
    let rule = api.store.lock().unwrap().rule_set().unwrap().rules[0].id;
    apply(&api, Change::RemoveRule { id: rule });
    judge_waiting(&api);
    assert!(served(&api, ids[0]));
    let mut store = api.store.lock().unwrap();
    let data = store.previous().unwrap().unwrap();
    let mut previous: serde_json::Value = serde_json::from_slice(&data).unwrap();
    let rules = previous["rules"].as_array_mut().unwrap();
    let mut unreadable = rules[0].clone();
    unreadable["id"] = 99.into();
    unreadable["query"] = "source:dht".into();
    rules.push(unreadable);
    store
        .save_previous(&serde_json::to_vec(&previous).unwrap())
        .unwrap();
    drop(store);
    apply(&api, Change::Undo);
    assert!(served(&api, ids[0]));
}

/// A torrent of `files` files of 1 MiB under a folder named `name`.
fn raw_files(name: &str, files: usize) -> Vec<u8> {
    let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    let list = (0..files)
        .map(|n| {
            OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(1 << 20)),
                    (
                        b"path".to_vec(),
                        OwnedValue::List(vec![b(&format!("{name} part {n}.mkv"))]),
                    ),
                ]
                .into_iter()
                .collect(),
            )
        })
        .collect();
    to_vec(&OwnedValue::Dict(
        [
            (b"files".to_vec(), OwnedValue::List(list)),
            (b"name".to_vec(), b(name)),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 16)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .collect(),
    ))
}

/// The cost of reading `MAX_ASIDE` torrents stored after the watermark at
/// a change, of one file and of 50 files each, for the decisions file.
/// Run with
/// `cargo test --release -p lodestar-api --test rule_aside -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn pre_scan_cost() {
    for files in [1, 50] {
        let (api, _ids, _dir) = setup(&["Lake Walk 2021"], true);
        let total = lodestar_store::MAX_ASIDE;
        for chunk in 0..total / 1_000 {
            let raws: Vec<Vec<u8>> = (0..1_000)
                .map(|n| {
                    let name = format!("Lake Walk {chunk} {n}");
                    if files == 1 {
                        raw(&name)
                    } else {
                        raw_files(&name, files)
                    }
                })
                .collect();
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
            api.store.lock().unwrap().insert(&batch).unwrap();
        }
        let started = std::time::Instant::now();
        add_rule(&api, "garden", "hide", None);
        let took = started.elapsed();
        println!(
            "{total} torrents of {files} files read at the change: {took:?}, {:?} each",
            took / total as u32
        );
    }
}
