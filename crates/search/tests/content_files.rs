//! What a filter rule's `size:` and the file index read (v10,
//! X-index-bytes): every file that doesn't count as padding, by the one
//! shared rule, as the store's own file list gives it.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_classify::FileInfo;
use lodestar_metainfo::Info;
use lodestar_search::{CancelToken, SearchIndex, Sort, TorrentDoc, parse};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig, flags};
use proptest::prelude::*;

const NOW: i64 = 1_700_000_100;
const PIECE: i64 = 1 << 14;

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

/// One file: its path, size and BEP 47 attributes.
type F = (String, i64, &'static str);

fn raw(name: &str, files: &[F]) -> Vec<u8> {
    let list = files
        .iter()
        .map(|(path, size, attr)| {
            let mut e = Vec::new();
            if !attr.is_empty() {
                e.push(("attr", b(attr)));
            }
            e.push(("length", OwnedValue::Int(*size)));
            e.push(("path", OwnedValue::List(path.split('/').map(b).collect())));
            d(e)
        })
        .collect();
    to_vec(&d(vec![
        ("files", OwnedValue::List(list)),
        ("name", b(name)),
        ("piece length", OwnedValue::Int(PIECE)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]))
}

/// A store of these torrents, `partial` ones with a partial file list,
/// and an index of it.
fn world(torrents: &[(Vec<F>, bool)]) -> (Store, SearchIndex) {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    for (i, (files, partial)) in torrents.iter().enumerate() {
        let raw = raw(&format!("torrent {i}"), files);
        let info = Info::parse(&raw).unwrap();
        let new = NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_001,
            extra_flags: if *partial { flags::FILES_PARTIAL } else { 0 },
            source: SourceId::new(0).unwrap(),
        };
        store.insert(&[new]).unwrap();
        if *partial {
            // A partial list's torrent states more than the list holds.
            store
                .connection()
                .execute(
                    "UPDATE torrents SET size = size + 12345 WHERE id = ?1",
                    [i as i64 + 1],
                )
                .unwrap();
        }
    }
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    while w.catch_up(&mut store, 1000).unwrap() > 0 {}
    w.commit().unwrap();
    (store, index)
}

/// The files of torrent `id` as the filter reads them, from the store.
fn infos(store: &mut Store, id: i64) -> (lodestar_store::TorrentRow, Vec<FileInfo>) {
    let row = store.torrent(id).unwrap().unwrap();
    let tree = store.files(id).unwrap().unwrap();
    let layout = lodestar_store::hold_sig::layout(row.piece_len, row.flags);
    let files = lodestar_classify::file_infos(&tree.files, tree.encoding, layout);
    (row, files)
}

/// The size the filter reads: the store's own answer.
fn filter_size(store: &mut Store, id: i64) -> u64 {
    let (row, files) = infos(store, id);
    if row.flags & flags::FILES_PARTIAL != 0 {
        return row.size;
    }
    files.iter().filter(|f| !f.padding).map(|f| f.size).sum()
}

/// The file count the filter reads: the files it's given, whole list or
/// not.
fn filter_files(store: &mut Store, id: i64) -> u64 {
    let (_, files) = infos(store, id);
    files.iter().filter(|f| !f.padding).count() as u64
}

fn found(index: &SearchIndex, q: &str, rule: bool) -> Vec<i64> {
    let node = parse(q).unwrap();
    let cancel = CancelToken::new();
    let q = if rule {
        index.query_rule(&node, NOW, &cancel).unwrap()
    } else {
        index.query_cancelled(&node, NOW, 0, &cancel).unwrap()
    };
    let (ids, more) = index.matching_ids(&q, 1000).unwrap();
    assert!(!more);
    let mut ids: Vec<i64> = ids.into_iter().map(|id| id as i64).collect();
    ids.sort_unstable();
    ids
}

fn padded() -> Vec<(Vec<F>, bool)> {
    let f = |p: &str, s: i64, a: &'static str| (p.to_owned(), s, a);
    vec![
        // 1: padding that counts as padding.
        (
            vec![f("a.mkv", 100, ""), f(".pad/0", PIECE - 100, "p")],
            false,
        ),
        // 2: two content files by the rule.
        (vec![f("a.mkv", 100, ""), f("b.mkv", 5000, "p")], false),
        // 3: the same with a partial list.
        (vec![f("a.mkv", 100, ""), f("b.mkv", 5000, "p")], true),
        // 4: a hidden file.
        (vec![f("a.mkv", 100, ""), f("c.mkv", 5000, "h")], false),
    ]
}

/// A rule's `size:` reads the content files' sizes, wherever the clause
/// sits; a search's reads the size shown, as sorting does.
#[test]
fn a_rules_size_is_the_content_and_a_searchs_is_the_one_shown() {
    let (_, index) = world(&padded());
    // Alone, beside a word, negated, and as an alternative.
    let shapes = [
        ("size:5100", vec![2, 4], vec![4]),
        ("torrent size:5100", vec![2, 4], vec![4]),
        ("torrent -size:5100", vec![1, 3], vec![1, 2, 3]),
        ("size:100 | size:5100", vec![1, 2, 4], vec![1, 2, 4]),
        ("size:100", vec![1], vec![1, 2]),
        ("size:12445", vec![3], vec![3]),
        ("size:>5000 size:<6000", vec![2, 4], vec![4]),
    ];
    for (q, rule, search) in shapes {
        for _ in 0..2 {
            assert_eq!(found(&index, q, true), rule, "rule {q}");
            assert_eq!(found(&index, q, false), search, "search {q}");
        }
    }
    let all = index.query(&parse("").unwrap(), NOW);
    let by_size = index.search_page(&all, Sort::Size { desc: true }, 10, 0);
    let order: Vec<u64> = by_size.unwrap().hits.iter().map(|h| h.id).collect();
    assert_eq!(order[..2], [3, 4], "by the size shown");
    // `largest:` is the same either way.
    let largest = "largest:>=5000";
    let either = [true, false].map(|rule| found(&index, largest, rule));
    assert_eq!(either[0], either[1]);
}

/// So does its `files:`, a partial list's included.
#[test]
fn a_rules_file_count_is_the_content_and_a_searchs_is_the_one_shown() {
    let (_, index) = world(&padded());
    let shapes = [
        ("files:2", vec![2, 3, 4], vec![4]),
        ("torrent files:2", vec![2, 3, 4], vec![4]),
        ("torrent -files:2", vec![1], vec![1, 2, 3]),
        ("files:1 | files:9", vec![1], vec![1, 2, 3]),
        ("files:>1 files:<3 size:5100", vec![2, 4], vec![4]),
    ];
    for (q, rule, search) in shapes {
        assert_eq!(found(&index, q, true), rule, "rule {q}");
        assert_eq!(found(&index, q, false), search, "search {q}");
    }
}

/// A sorted page is kept per segment by the query's key: a rule's search
/// and a search of the same text never answer from each other's.
#[test]
fn a_rules_search_and_a_search_never_share_a_cached_page() {
    let (_, index) = world(&padded());
    let page = |q: &str, rule: bool| {
        let node = parse(q).unwrap();
        let cancel = CancelToken::new();
        let compiled = if rule {
            index.query_rule(&node, NOW, &cancel).unwrap()
        } else {
            index.query_cancelled(&node, NOW, 0, &cancel).unwrap()
        };
        let sort = Sort::Size { desc: true };
        let hits = index.search_page(&compiled, sort, 10, 0).unwrap().hits;
        let mut ids: Vec<u64> = hits.iter().map(|h| h.id).collect();
        ids.sort_unstable();
        ids
    };
    for (q, rule, search) in [
        ("size:5100", vec![2, 4], vec![4]),
        ("files:2", vec![2, 3, 4], vec![4]),
    ] {
        for _ in 0..2 {
            assert_eq!(page(q, true), rule, "rule {q}");
            assert_eq!(page(q, false), search, "search {q}");
        }
    }
}

/// A list the store refuses is indexed as empty: the stated size stands,
/// not 0.
#[test]
fn a_refused_file_list_keeps_the_stated_size() {
    let (mut store, _) = world(&padded());
    let row = store.torrent(2).unwrap().unwrap();
    let mut tree = store.files(2).unwrap().unwrap();
    let read = |tree: &lodestar_store::FileTree| {
        let doc = TorrentDoc::new(&row, tree);
        (doc.filter_size, doc.filter_files)
    };
    assert_eq!(read(&tree), (Some(5100), Some(2)));
    tree.files.clear();
    // The filter counts none, as it does for such a torrent.
    assert_eq!(read(&tree), (None, Some(0)));
}

/// Every content file, a hidden one included, is found by a `file:(…)`
/// clause and named as a match; padding is neither.
#[test]
fn every_content_file_is_findable() {
    let (_, index) = world(&padded());
    let find = |q: &str| found(&index, q, false);
    assert_eq!(find("file:(b)"), [2, 3]);
    assert_eq!(find("file:(c)"), [4]);
    assert_eq!(find("file:(ext:mkv size:>4000)"), [2, 3, 4]);
    assert_eq!(find("file:(size:>10000)"), [] as [i64; 0], "the padding");
    assert_eq!(index.num_files(), 7);
    let node = parse("file:(ext:mkv size:>4000)").unwrap();
    assert_eq!(index.matched_files(&node, 2, 10).unwrap(), [1]);
    assert_eq!(index.matched_files(&node, 4, 10).unwrap(), [1]);
}

/// A generated file: its name, size and attributes. Padding-like names
/// and sizes that reach the next piece come up often.
fn a_file() -> impl Strategy<Value = (u8, i64, bool, u8)> {
    (0u8..4, 0i64..40_000, any::<bool>(), 0u8..5)
}

fn files_of(parts: Vec<(u8, i64, bool, u8)>) -> Vec<F> {
    let mut end = 0;
    parts
        .into_iter()
        .enumerate()
        .map(|(i, (name, size, to_piece, attr))| {
            let size = if to_piece {
                (PIECE - end % PIECE) % PIECE
            } else {
                size
            };
            end += size;
            let path = match name {
                0 => format!(".pad/{i}"),
                1 => format!("_____padding_file_{i}_"),
                2 => format!("dir/clip{i}.mkv"),
                _ => format!("clip{i}.txt"),
            };
            (path, size, ["", "p", "p", "h", "ph"][usize::from(attr)])
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// For any file list, partial or not: a rule's `size:` finds each
    /// torrent by the size the store's own list gives it and by no
    /// other, a search's by the stored size, and `file:(size:…)` by
    /// every content file.
    #[test]
    fn the_index_answers_as_the_store(
        torrents in prop::collection::vec(
            (prop::collection::vec(a_file(), 1..8), any::<bool>()),
            1..6,
        )
    ) {
        let torrents: Vec<(Vec<F>, bool)> = torrents
            .into_iter()
            .map(|(files, partial)| (files_of(files), partial))
            .collect();
        let (mut store, index) = world(&torrents);
        let ids: Vec<i64> = (1..=torrents.len() as i64).collect();
        let shown: Vec<u64> = ids
            .iter()
            .map(|&id| store.torrent(id).unwrap().unwrap().size)
            .collect();
        let filter: Vec<u64> = ids.iter().map(|&id| filter_size(&mut store, id)).collect();
        let counted: Vec<u64> = ids.iter().map(|&id| filter_files(&mut store, id)).collect();
        let listed: Vec<u64> = ids
            .iter()
            .map(|&id| store.torrent(id).unwrap().unwrap().file_count)
            .collect();
        let content: Vec<Vec<u64>> = ids
            .iter()
            .map(|&id| {
                let (_, files) = infos(&mut store, id);
                files.iter().filter(|f| !f.padding).map(|f| f.size).collect()
            })
            .collect();
        let with = |sizes: &[u64], n: u64| -> Vec<i64> {
            ids.iter().zip(sizes).filter(|(_, s)| **s == n).map(|(id, _)| *id).collect()
        };
        for &n in shown.iter().chain(&filter) {
            // In exact bytes: a range from `n` to itself.
            let q = format!("size:{n}B..{n}B");
            prop_assert_eq!(found(&index, &q, true), with(&filter, n), "rule {}", &q);
            prop_assert_eq!(found(&index, &q, false), with(&shown, n), "search {}", &q);
            let any = format!("nothing | {q}");
            prop_assert_eq!(found(&index, &any, true), with(&filter, n), "rule {}", &any);
        }
        for &n in listed.iter().chain(&counted) {
            let q = format!("files:{n}");
            prop_assert_eq!(found(&index, &q, true), with(&counted, n), "rule {}", &q);
            prop_assert_eq!(found(&index, &q, false), with(&listed, n), "search {}", &q);
        }
        prop_assert_eq!(index.num_files(), content.iter().map(Vec::len).sum::<usize>() as u64);
        for &n in content.iter().flatten() {
            let q = format!("file:(size:{n}B..{n}B)");
            let want: Vec<i64> = ids
                .iter()
                .zip(&content)
                .filter(|(_, sizes)| sizes.contains(&n))
                .map(|(id, _)| *id)
                .collect();
            prop_assert_eq!(found(&index, &q, false), want, "{}", &q);
        }
    }
}
