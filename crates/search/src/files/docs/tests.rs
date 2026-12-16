//! The two join paths agree, one search finds each segment's documents
//! once, and the cache keeps, misses and evicts as it says
//! (X-search-load-10m).

use std::sync::{Arc, OnceLock};

use proptest::prelude::*;
use tantivy::query::{EnableScoring, Query};
use tantivy::schema::{FAST, INDEXED, Schema};
use tantivy::{BitSet, Index, IndexWriter, Searcher, TantivyDocument, Term};

use super::super::{IdPart, IdSet, IdsQuery, IdsWeight};
use super::*;

/// An index of documents with these ids, one segment per slice of
/// `segments`, the `id` field indexed (as the torrent index's is) or
/// only a fast field.
fn index_of(segments: &[Vec<u64>], indexed: bool) -> (Index, IndexWriter) {
    let mut b = Schema::builder();
    let id = if indexed {
        b.add_u64_field("id", FAST | INDEXED)
    } else {
        b.add_u64_field("id", FAST)
    };
    let index = Index::create_in_ram(b.build());
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 64 << 20).unwrap();
    // One segment a commit: merges off, so the segments stay as given.
    writer.set_merge_policy(Box::new(tantivy::indexer::NoMergePolicy));
    for seg in segments {
        for i in seg {
            let mut doc = TantivyDocument::new();
            doc.add_u64(id, *i);
            writer.add_document(doc).unwrap();
        }
        writer.commit().unwrap();
    }
    // One segment a commit, no flush on the way: a test that takes
    // `segment_readers()[0]` of a one-commit index knows what it holds.
    assert_eq!(
        index.searchable_segment_ids().unwrap().len(),
        segments.len(),
        "one segment a commit"
    );
    (index, writer)
}

fn searcher(index: &Index) -> Searcher {
    index.reader().unwrap().searcher()
}

fn set_of(parts: &[Vec<u64>]) -> IdSet {
    IdSet {
        parts: parts
            .iter()
            .map(|p| {
                let mut p = p.clone();
                p.sort_unstable();
                p.dedup();
                Arc::new(IdPart::from_sorted(p))
            })
            .collect(),
        union: OnceLock::new(),
    }
}

fn bits(set: &BitSet, max_doc: u32) -> Vec<u32> {
    (0..max_doc).filter(|d| set.contains(*d)).collect()
}

/// What the join must give: the documents whose id is in the set.
fn expected(reader: &tantivy::SegmentReader, ids: &[u64]) -> Vec<u32> {
    let column = reader.fast_fields().u64("id").unwrap();
    (0..reader.max_doc())
        .filter(|d| column.first(*d).is_some_and(|i| ids.contains(&i)))
        .collect()
}

#[test]
fn the_lookup_marks_exactly_the_scans_documents() {
    // Ids out of order within a segment, a merged segment's runs; one id
    // twice (an updated torrent's old document, deleted below).
    let seg: Vec<u64> = (0..5_000u64)
        .map(|d| (d * 7_919) % 10_007)
        .chain([42])
        .collect();
    let (index, mut writer) = index_of(&[seg], true);
    let id = index.schema().get_field("id").unwrap();
    writer.delete_term(Term::from_field_u64(id, 7_919));
    writer.commit().unwrap();
    let s = searcher(&index);
    let r = &s.segment_readers()[0];
    let ids: Vec<u64> = vec![0, 42, 7_919, 9_000, 10_006, 20_000];
    let w = IdsWeight(IdsQuery::new(
        Arc::new(set_of(std::slice::from_ref(&ids))),
        None,
    ));
    let looked = sparse_docs(r, &set_of(std::slice::from_ref(&ids)))
        .unwrap()
        .expect("few ids: the lookup");
    let scanned = w.scan(r).unwrap();
    assert_eq!(bits(&looked, r.max_doc()), bits(&scanned, r.max_doc()));
    // Deleted documents are marked by both, as the scan always did:
    // the scorer's caller skips them.
    assert_eq!(bits(&looked, r.max_doc()), expected(r, &ids));
}

#[test]
fn the_lookup_declines_what_it_cant_win_or_cant_read() {
    let seg: Vec<u64> = (0..1_000).collect();
    // Not indexed: the scan.
    let (index, _w) = index_of(std::slice::from_ref(&seg), false);
    let s = searcher(&index);
    assert!(
        sparse_docs(&s.segment_readers()[0], &set_of(&[vec![1, 2]]))
            .unwrap()
            .is_none()
    );
    // Indexed, but ids in range times the ratio reach the documents.
    let (index, _w) = index_of(&[seg], true);
    let s = searcher(&index);
    let r = &s.segment_readers()[0];
    let n = 1_000usize.div_ceil(SPARSE_RATIO as usize);
    let many: Vec<u64> = (0..n as u64).collect();
    assert!(
        sparse_docs(r, &set_of(std::slice::from_ref(&many)))
            .unwrap()
            .is_none()
    );
    assert!(
        sparse_docs(r, &set_of(&[many[..n - 1].to_vec()]))
            .unwrap()
            .is_some()
    );
    // Ids outside the segment's range don't count against it.
    let outside: Vec<u64> = [3]
        .into_iter()
        .chain(5_000..5_000 + 10 * n as u64)
        .collect();
    let got = sparse_docs(r, &set_of(&[outside]))
        .unwrap()
        .expect("one id in range");
    assert_eq!(bits(&got, r.max_doc()), vec![3]);
}

#[test]
fn one_query_finds_each_segments_documents_once() {
    let (index, _w) = index_of(&[(0..500).collect(), (500..1_000).collect()], true);
    let s = searcher(&index);
    let cache = Arc::new(DocSetCache::default());
    let q = IdsQuery::new(Arc::new(set_of(&[vec![3, 700]])), Some(cache.clone()));
    // A count and a page each build a weight; both read the query's sets.
    for _ in 0..3 {
        let w = q.weight(EnableScoring::disabled_from_searcher(&s)).unwrap();
        for r in s.segment_readers() {
            w.scorer(r, 1.0).unwrap();
        }
    }
    // Two segments looked up in the cache once each, both missing; the
    // later weights never asked again.
    assert_eq!(cache.hits(), (0, 2));
    // A second query on the same set finds them kept.
    let again = IdsQuery::new(q.ids.clone(), Some(cache.clone()));
    let w = again
        .weight(EnableScoring::disabled_from_searcher(&s))
        .unwrap();
    for r in s.segment_readers() {
        w.scorer(r, 1.0).unwrap();
    }
    assert_eq!(cache.hits(), (2, 2));
}

#[test]
fn the_cache_misses_on_new_parts_and_new_deletes() {
    let (index, mut writer) = index_of(&[(0..2_000).collect()], true);
    let cache = DocSetCache::default();
    let set = set_of(&[vec![5, 6, 7]]);
    let s = searcher(&index);
    let r = &s.segment_readers()[0];
    let docs = sparse_docs(r, &set_of(&[vec![5, 6, 7]])).unwrap().unwrap();
    cache.insert(&set, r, &docs);
    assert_eq!(
        bits(&cache.get(&set, r).unwrap(), r.max_doc()),
        vec![5, 6, 7]
    );
    // The same ids in parts of their own (a set built afresh): a miss.
    assert!(cache.get(&set_of(&[vec![5, 6, 7]]), r).is_none());
    // A clone shares the parts: a hit.
    assert!(cache.get(&set.clone(), r).is_some());
    // The segment with a delete is a key of its own.
    let id = index.schema().get_field("id").unwrap();
    writer.delete_term(Term::from_field_u64(id, 1_000));
    writer.commit().unwrap();
    let s2 = searcher(&index);
    let r2 = &s2.segment_readers()[0];
    assert_eq!(r2.segment_id(), r.segment_id());
    assert!(cache.get(&set, r2).is_none());
    // Another segment: a miss.
    let (other, _w) = index_of(&[(0..2_000).collect()], true);
    let s3 = searcher(&other);
    assert!(cache.get(&set, &s3.segment_readers()[0]).is_none());
    cache.clear();
    assert!(cache.get(&set, r).is_none());
    assert_eq!(cache.usage(), (0, 0));
}

#[test]
fn the_cache_keeps_to_its_budget_least_recently_used_out_first() {
    let (index, _w) = index_of(&[(0..64_000).collect()], true);
    let s = searcher(&index);
    let r = &s.segment_readers()[0];
    // A dense set's documents are a bitset: 8 KB here.
    let dense: Vec<u64> = (0..64_000).step_by(2).collect();
    let docs = {
        let w = IdsWeight(IdsQuery::new(
            Arc::new(set_of(std::slice::from_ref(&dense))),
            None,
        ));
        w.matches(r).unwrap()
    };
    let sets: Vec<IdSet> = (0..6).map(|_| set_of(&[vec![1]])).collect();
    // Room for four entries, not five.
    let probe = DocSetCache::default();
    probe.insert(&sets[0], r, &docs);
    let one = probe.usage().1;
    assert!(one > 4 * 1_000, "a bitset entry: {one}");
    let budget = one * 9 / 2;
    let cache = DocSetCache::with_budget(budget);
    for set in &sets[..2] {
        cache.insert(set, r, &docs);
    }
    // Used again: the second is now the oldest.
    assert!(cache.get(&sets[0], r).is_some());
    for set in &sets[2..5] {
        cache.insert(set, r, &docs);
        assert!(cache.usage().1 <= budget);
    }
    // Five inserted, four kept: the second went, not the first.
    assert_eq!(cache.usage().0, 4);
    assert!(cache.get(&sets[1], r).is_none(), "oldest out first");
    for set in [&sets[0], &sets[2], &sets[3], &sets[4]] {
        assert!(cache.get(set, r).is_some());
    }
    // An entry over the whole budget isn't kept.
    let tiny = DocSetCache::with_budget(one - 1);
    tiny.insert(&sets[0], r, &docs);
    assert_eq!(tiny.usage(), (0, 0));
    // A sparse set is kept as a list, charged by its length.
    let few = sparse_docs(r, &set_of(&[vec![10, 20, 30]]))
        .unwrap()
        .unwrap();
    let small = DocSetCache::with_budget(budget);
    small.insert(&sets[0], r, &few);
    assert!(small.usage().1 < 500, "{:?}", small.usage());
    assert_eq!(
        bits(&small.get(&sets[0], r).unwrap(), r.max_doc()),
        vec![10, 20, 30]
    );
}

fn segments() -> impl Strategy<Value = Vec<Vec<u64>>> {
    // Up to four segments of ids from a shared range, so segments'
    // ranges overlap as merged ones do.
    prop::collection::vec(prop::collection::vec(0u64..4_000, 1..600), 1..4)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// A part's ids in a range, both forms, are the sorted list's, or
    /// nothing (and `out` as it was) when there are more than the limit.
    #[test]
    fn a_parts_ids_in_range_are_its_lists(
        ids in prop::collection::btree_set(0u64..3_000, 0..400),
        lo in 0u64..3_200,
        len in 0u64..3_200,
        limit in 0usize..500,
    ) {
        let ids: Vec<u64> = ids.into_iter().collect();
        let hi = lo.saturating_add(len);
        let want: Vec<u64> = ids.iter().copied().filter(|i| (lo..=hi).contains(i)).collect();
        // `from_sorted` picks the form; a list is forced for the other.
        for part in [IdPart::from_sorted(ids.clone()), IdPart::List(ids.clone())] {
            let mut out = vec![u64::MAX];
            let fits = part.in_range(lo, hi, limit + 1, &mut out);
            prop_assert_eq!(fits, want.len() <= limit);
            if fits {
                prop_assert_eq!(&out[1..], &want[..]);
            } else {
                prop_assert_eq!(&out, &vec![u64::MAX]);
            }
        }
    }

    /// Whatever the sets, segments and deletes, the lookup, the scan,
    /// and the cached and uncached joins mark the same documents.
    #[test]
    fn every_path_marks_the_same_documents(
        segs in segments(),
        parts in prop::collection::vec(prop::collection::vec(0u64..4_400, 0..80), 1..3),
        deletes in prop::collection::vec(0u64..4_000, 0..20),
        rounds in 1usize..3,
    ) {
        let (index, mut writer) = index_of(&segs, true);
        let id = index.schema().get_field("id").unwrap();
        let cache = Arc::new(DocSetCache::with_budget(64 << 10));
        let set = Arc::new(set_of(&parts));
        let mut wanted: Vec<u64> = parts.concat();
        wanted.sort_unstable();
        wanted.dedup();
        for round in 0..rounds {
            if round > 0 {
                for d in &deletes {
                    writer.delete_term(Term::from_field_u64(id, *d));
                }
                writer.commit().unwrap();
            }
            let s = searcher(&index);
            let cached = IdsWeight(IdsQuery::new(set.clone(), Some(cache.clone())));
            let plain = IdsWeight(IdsQuery::new(set.clone(), None));
            for r in s.segment_readers() {
                let want = expected(r, &wanted);
                let scan = bits(&plain.scan(r).unwrap(), r.max_doc());
                prop_assert_eq!(&scan, &want);
                if let Some(looked) = sparse_docs(r, &set).unwrap() {
                    prop_assert_eq!(&bits(&looked, r.max_doc()), &want);
                }
                prop_assert_eq!(&bits(&plain.matches(r).unwrap(), r.max_doc()), &want);
                // Twice: a miss that keeps, then a hit.
                for _ in 0..2 {
                    prop_assert_eq!(&bits(&cached.documents(r).unwrap(), r.max_doc()), &want);
                }
            }
        }
    }
}
