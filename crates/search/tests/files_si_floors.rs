//! X-files-si-floors: a size bound typed in decimal units (`size:>50MB`,
//! `size:<1GB`, read in 1,000s since X-units-typed) lands on a floor of
//! the torrent index's size codes, so `file:(… size:…)` is answered from
//! whole `file_bucket` / `file_ext_bucket` terms and reads no file's size
//! from the file index. The codes changed, so both fields moved to a new
//! population generation: an existing index backfills them, answering
//! from the file index meanwhile, resumably across restarts.
//!
//! Every answer here is checked against a scan of every file's size.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_search::files::{code_floor, code_floor_count};
use lodestar_search::query::NumField;
use lodestar_search::{Availability, Generations, Node, SearchIndex, Units, index_dir, parse_with};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig};
use proptest::prelude::*;

const NOW: i64 = 1_700_000_100;
/// The two fields whose terms are the size codes.
const FIELDS: [&str; 2] = ["file_bucket", "file_ext_bucket"];
/// The generation both had before this change (X-search-files-6).
const BEFORE: u32 = 2;
/// The SI multiples that are floors, times each power of 1,000.
const SI: [u64; 9] = [1, 2, 5, 10, 20, 50, 100, 200, 500];
/// The units `size:` reads in 1,000s when typed, and their value.
const UNITS: [(&str, u64); 4] = [
    ("KB", 1_000),
    ("MB", 1_000_000),
    ("GB", 1_000_000_000),
    ("TB", 1_000_000_000_000),
];
/// Extensions given out in turn to the corpus's sized files.
const EXTS: [&str; 3] = ["flac", "mkv", "bin"];
/// The largest length a store holds (bencode lengths are signed).
const MAX_LEN: u64 = i64::MAX as u64;

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn b(s: &str) -> OwnedValue {
    OwnedValue::Bytes(s.as_bytes().to_vec())
}

/// A torrent of files `(path, length)`.
fn sized(name: &str, files: &[(String, u64)]) -> Vec<u8> {
    let files = files
        .iter()
        .map(|(p, len)| {
            d(vec![
                ("length", OwnedValue::Int(*len as i64)),
                ("path", OwnedValue::List(p.split('/').map(b).collect())),
            ])
        })
        .collect();
    to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", b(name)),
        ("piece length", OwnedValue::Int(1 << 16)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]))
}

/// One torrent per size: `f{i}.{ext}` of that size, its extension from
/// [`EXTS`] in turn, every third also with a 7-byte `x.txt` (when the
/// total stays a valid length). Ids are given out from 1, in order.
fn corpus_files(sizes: &[u64]) -> Vec<Vec<(String, u64)>> {
    sizes
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            let mut files = vec![(format!("f{i}.{}", EXTS[i % EXTS.len()]), s)];
            if i % 3 == 0 && s <= MAX_LEN - 7 {
                files.push(("x.txt".to_owned(), 7));
            }
            files
        })
        .collect()
}

fn store_of(files: &[Vec<(String, u64)>]) -> Store {
    let torrents: Vec<Vec<u8>> = files
        .iter()
        .enumerate()
        .map(|(i, f)| sized(&format!("torrent {i}"), f))
        .collect();
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let infos: Vec<Info> = torrents.iter().map(|t| Info::parse(t).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(&torrents)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_001,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    store.insert(&batch).unwrap();
    store
}

/// Indexes everything `store` holds into `index` and commits.
fn index_all(index: &SearchIndex, store: &mut Store) {
    let mut w = index.writer(30 << 20).unwrap();
    while w.catch_up(store, 100_000).unwrap() > 0 {}
    w.commit().unwrap();
}

/// What a scan of every file gives for `file:(ext:e size:lo..=hi)`
/// (`ext` `None`: any file).
fn scanned(files: &[Vec<(String, u64)>], ext: Option<&str>, lo: u64, hi: u64) -> Vec<u64> {
    files
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            f.iter().any(|(name, s)| {
                (lo..=hi).contains(s) && ext.is_none_or(|e| name.ends_with(&format!(".{e}")))
            })
        })
        .map(|(i, _)| i as u64 + 1)
        .collect()
}

fn ids(index: &SearchIndex, node: &Node) -> Vec<u64> {
    let mut ids: Vec<u64> = index
        .search(&index.query(node, NOW), 10_000)
        .unwrap()
        .hits
        .into_iter()
        .map(|h| h.id)
        .collect();
    ids.sort_unstable();
    ids
}

/// `file:(size:lo..=hi)`, with `ext:e` beside it when given.
fn file_range(ext: Option<&str>, lo: u64, hi: u64) -> Node {
    let range = Node::Range {
        field: NumField::Size,
        lo: Some(lo),
        hi: Some(hi),
    };
    let of = match ext {
        None => range,
        Some(e) => Node::And {
            of: vec![
                Node::Ext {
                    any: vec![e.to_owned()],
                },
                range,
            ],
        },
    };
    Node::File { of: Box::new(of) }
}

/// Every SI floor (`m × 1000^k`) a store's lengths can reach.
fn si_floors() -> Vec<u64> {
    let mut out = Vec::new();
    let mut unit = 1u64;
    loop {
        out.extend(SI.iter().filter_map(|m| m.checked_mul(unit)));
        match unit.checked_mul(1_000) {
            Some(u) => unit = u,
            None => break,
        }
    }
    out.retain(|&f| f <= MAX_LEN);
    out.sort_unstable();
    out.dedup();
    out
}

/// Sizes at and beside every SI floor and every code floor.
fn boundary_sizes() -> Vec<u64> {
    let mut sizes: Vec<u64> = si_floors()
        .into_iter()
        .chain((0..code_floor_count()).filter_map(code_floor))
        .filter(|&f| f <= MAX_LEN)
        .flat_map(|f| [f.saturating_sub(1), f, f.saturating_add(1)])
        .chain([0, MAX_LEN])
        .filter(|&s| s <= MAX_LEN)
        .collect();
    sizes.sort_unstable();
    sizes.dedup();
    sizes
}

/// The `(lo, hi)` a typed `file:(size:…)` query reads, from the parser.
fn typed_range(q: &str) -> (Option<String>, u64, u64) {
    let node = parse_with(q, Units::Typed).unwrap();
    let Node::File { of } = node else {
        panic!("{q}: {node:?}")
    };
    let (ext, range) = match *of {
        Node::And { of } => {
            let Node::Ext { any } = &of[0] else {
                panic!("{q}")
            };
            (Some(any[0].clone()), of[1].clone())
        }
        n => (None, n),
    };
    let Node::Range {
        field: NumField::Size,
        lo,
        hi,
    } = range
    else {
        panic!("{q}")
    };
    (ext, lo.unwrap_or(0), hi.unwrap_or(u64::MAX))
}

/// Every typed decimal bound on an SI floor (`>`, `>=`, `<`, `<=`, and
/// a span between two), bare and beside an extension, finds exactly the
/// torrents a scan does, and reads its answer from whole codes: the
/// compiled query holds no file-index edge (an `IdsQuery` of the edge's
/// torrents), though the corpus has files one byte either side of every
/// floor. Before the SI floors, `size:>50MB` left 50,000,001 to
/// 50,331,647 bytes (a binary code) to the file index.
#[test]
fn typed_decimal_bounds_are_whole_codes_and_match_a_scan() {
    let files = corpus_files(&boundary_sizes());
    let mut store = store_of(&files);
    let index = SearchIndex::in_memory().unwrap();
    index_all(&index, &mut store);
    for f in FIELDS {
        assert_eq!(index.availability(f), Availability::Ready, "{f}");
    }
    let mut checked = 0;
    for (unit, value) in UNITS {
        for m in SI {
            let next = SI.iter().find(|&&n| n > m).map_or(1_000, |&n| n);
            let bounds = [
                format!("size:>{m}{unit}"),
                format!("size:>={m}{unit}"),
                format!("size:<{m}{unit}"),
                format!("size:<={m}{unit}"),
                format!("size:{m}{unit}..{next}{unit}"),
                format!("size:{m}{unit}..<{next}{unit}"),
            ];
            for bound in bounds {
                for ext in ["", "ext:flac "] {
                    let q = format!("file:({ext}{bound})");
                    let (e, lo, hi) = typed_range(&q);
                    // The parser read the unit in 1,000s.
                    assert!(lo == 0 || lo % value <= 1, "{q}: {lo}");
                    let node = parse_with(&q, Units::Typed).unwrap();
                    assert_eq!(
                        ids(&index, &node),
                        scanned(&files, e.as_deref(), lo, hi),
                        "{q}"
                    );
                    let plan = format!("{:?}", index.query(&node, NOW));
                    assert!(!plan.contains("IdsQuery"), "{q} checks an edge: {plan}");
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 300, "{checked}");
    // A typed bound off the SI floors still has its edge, still exact.
    for q in ["file:(size:>700MB)", "file:(ext:flac size:<1.5GB)"] {
        let node = parse_with(q, Units::Typed).unwrap();
        let (e, lo, hi) = typed_range(q);
        assert_eq!(
            ids(&index, &node),
            scanned(&files, e.as_deref(), lo, hi),
            "{q}"
        );
        let plan = format!("{:?}", index.query(&node, NOW));
        assert!(plan.contains("IdsQuery"), "{q} has an edge: {plan}");
    }
}

/// An index whose `file_bucket` and `file_ext_bucket` record generation
/// 2 (X-search-files-6's codes, as every index built before this change
/// does) opened by this build backfills both. The walk goes a bounded
/// step at a time, its cursor commits with the documents, and a restart
/// (the index reopened from disk) resumes it from there. Every typed
/// bound finds the same torrents as a scan before, during and after.
#[test]
fn a_generation_2_index_backfills_the_si_codes_resumably() {
    let files = corpus_files(&boundary_sizes());
    let n = files.len() as i64;
    let mut store = store_of(&files);
    let tmp = tempfile::tempdir().unwrap();
    let dir = index_dir(tmp.path());
    let mut old = Generations::current();
    for f in FIELDS {
        assert!(old.get(f).unwrap() > BEFORE, "{f} moved on");
        old = old.with(f, BEFORE);
    }
    let index = SearchIndex::open(&dir)
        .unwrap()
        .with_generations(old)
        .unwrap();
    index_all(&index, &mut store);
    drop(index);

    let queries: Vec<String> = ["size:>50MB", "size:<1GB", "size:>=2KB", "size:<=500GB"]
        .iter()
        .flat_map(|b| [format!("file:({b})"), format!("file:(ext:flac {b})")])
        .chain(["file:(size:20MB..200MB)".to_owned()])
        .collect();
    let check = |index: &SearchIndex, when: &str| {
        for q in &queries {
            let (e, lo, hi) = typed_range(q);
            let node = parse_with(q, Units::Typed).unwrap();
            assert_eq!(
                ids(index, &node),
                scanned(&files, e.as_deref(), lo, hi),
                "{when}: {q}"
            );
        }
    };

    // This build opens it: both fields walk every torrent.
    let index = SearchIndex::open(&dir).unwrap();
    for f in FIELDS {
        assert_eq!(
            index.availability(f),
            Availability::Backfilling { done: 0, upto: n },
            "{f}"
        );
    }
    check(&index, "before the walk");
    // One bounded step, committed, then a stop.
    let step = 10;
    let mut w = index.writer(30 << 20).unwrap();
    let c = w.catch_up_counted(&mut store, step).unwrap();
    assert!(c.backfilled > 0 && c.backfilled <= step, "{c:?}");
    w.commit().unwrap();
    check(&index, "mid-walk");
    drop(w);
    drop(index);

    // A restart resumes from the committed cursor, not from 0.
    let index = SearchIndex::open(&dir).unwrap();
    let done = match index.availability("file_bucket") {
        Availability::Backfilling { done, upto } => {
            assert_eq!(upto, n);
            done
        }
        a => panic!("{a:?}"),
    };
    assert!(done > 0 && done < n, "{done}");
    assert_eq!(
        index.availability("file_ext_bucket"),
        Availability::Backfilling { done, upto: n }
    );
    check(&index, "after the restart");
    let mut w = index.writer(30 << 20).unwrap();
    let mut walked = 0;
    loop {
        let c = w.catch_up_counted(&mut store, step).unwrap();
        assert!(c.backfilled <= step, "{c:?}");
        walked += c.backfilled;
        if c.added + c.replayed + c.backfilled + c.passed == 0 {
            break;
        }
    }
    w.commit().unwrap();
    drop(w);
    // Only the rest was walked again.
    assert_eq!(walked as i64, n - done);
    for f in FIELDS {
        assert_eq!(index.availability(f), Availability::Ready, "{f}");
    }
    check(&index, "after the walk");
    drop(index);
    // Complete for good: the next open starts no walk.
    let index = SearchIndex::open(&dir).unwrap();
    for f in FIELDS {
        assert_eq!(index.availability(f), Availability::Ready, "{f}");
    }
    check(&index, "reopened");
}

/// A size near a floor (an SI one or a code floor), or any length.
fn size() -> impl Strategy<Value = u64> {
    let si = si_floors();
    let near = |f: u64, d: i64| f.saturating_add_signed(d).min(MAX_LEN);
    prop_oneof![
        (0..si.len(), -2i64..=2).prop_map(move |(i, d)| near(si[i], d)),
        (0..code_floor_count(), -2i64..=2).prop_map(move |(i, d)| near(code_floor(i).unwrap(), d)),
        0u64..100_000,
        0..=MAX_LEN,
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Any bound reads the same torrents from the new codes (the index
    /// ready), from the file index (a generation-2 index this build opened,
    /// before its walk), and partway through the walk: each exactly a
    /// scan's, bare and beside an extension.
    #[test]
    fn every_bound_finds_the_same_torrents_through_the_backfill(
        sizes in prop::collection::vec(size(), 1..40),
        bounds in prop::collection::vec((size(), size()), 1..12),
        half in 0.0f64..1.0,
    ) {
        let files = corpus_files(&sizes);
        let mut store = store_of(&files);
        let ready = SearchIndex::in_memory().unwrap();
        index_all(&ready, &mut store);
        let old = FIELDS
            .iter()
            .fold(Generations::current(), |g, f| g.with(f, BEFORE));
        let index = SearchIndex::in_memory().unwrap().with_generations(old).unwrap();
        index_all(&index, &mut store);
        let index = index.with_generations(Generations::current()).unwrap();
        let backfilling = matches!(
            index.availability("file_bucket"),
            Availability::Backfilling { .. }
        );
        prop_assert!(backfilling);
        let mut queries = Vec::new();
        for &(a, b) in &bounds {
            let (lo, hi) = (a.min(b), a.max(b));
            for ext in [None, Some("flac")] {
                queries.push((file_range(ext, lo, hi), scanned(&files, ext, lo, hi)));
                // Open each way, as `>` and `<` give.
                queries.push((file_range(ext, lo, u64::MAX), scanned(&files, ext, lo, u64::MAX)));
                queries.push((file_range(ext, 0, hi), scanned(&files, ext, 0, hi)));
            }
        }
        for (q, want) in &queries {
            prop_assert_eq!(&ids(&ready, q), want, "ready {:?}", q);
            prop_assert_eq!(&ids(&index, q), want, "before the walk {:?}", q);
        }
        let mut w = index.writer(30 << 20).unwrap();
        let step = ((files.len() as f64 * half) as usize).max(1);
        w.catch_up(&mut store, step).unwrap();
        w.commit().unwrap();
        for (q, want) in &queries {
            prop_assert_eq!(&ids(&index, q), want, "mid-walk {:?}", q);
        }
        while w.catch_up(&mut store, 100_000).unwrap() > 0 {}
        w.commit().unwrap();
        prop_assert_eq!(index.availability("file_ext_bucket"), Availability::Ready);
        for (q, want) in &queries {
            prop_assert_eq!(&ids(&index, q), want, "after the walk {:?}", q);
        }
    }
}
