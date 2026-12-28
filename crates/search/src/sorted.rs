//! Top-k by a fast field or a hot column, with a per-segment result cache
//! (architecture §8: browse is "cached per index generation").
//!
//! A filter-only browse visits every match, which at 10M torrents costs
//! far more than its budget. Segments never change once written apart
//! from deletions, so one segment's top-k and match count for a query
//! stay valid until its deletions change. Caching per segment rather than
//! per searcher means a near-real-time commit, which adds a small
//! segment, only costs a search of that segment.
//!
//! Hot columns (§7) change without the segment changing, so a query or
//! order that reads them carries the hot columns' epoch in its key: its
//! cached tops last until the epoch moves, at most a minute after the
//! scraper writes.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::{Arc, Mutex};

use lodestar_store::{Col, HotColumns, NEVER};
use tantivy::columnar::Column;
use tantivy::index::SegmentId;
use tantivy::query::EnableScoring;
use tantivy::{COLLECT_BLOCK_BUFFER_LEN, DocAddress, DocId, DocSet, Searcher, SegmentReader};

use crate::cancel::{self, CHECK_EVERY, CancelToken};
use crate::filter;
use crate::index::{Compiled, Result};
use crate::seek_guard::Within;

/// Cached entries before the cache is emptied.
const CACHE_ENTRIES: usize = 4096;
/// Deeper pages than this aren't cached.
const CACHE_MAX_K: usize = 1000;
/// Documents per parallel piece of a segment. Merged segments are uneven
/// (one can hold most of the index), so a cold top-k splits each into
/// doc ranges and the executor's threads share them.
pub(crate) const PIECE_DOCS: u32 = 1 << 19;

/// Where an order's values come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum By {
    Fast {
        field: &'static str,
        signed: bool,
    },
    /// A hot column, read through the document's torrent id; "never
    /// scraped" has no value.
    Hot(Col),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Order {
    pub by: By,
    pub desc: bool,
}

/// Higher is better: documents with a value first, then by value in the
/// requested direction, then by address so pages are stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Rank {
    pub present: bool,
    pub value: u64,
    addr: Reverse<(u32, DocId)>,
}

impl Rank {
    pub fn addr(&self) -> DocAddress {
        DocAddress::new(self.addr.0.0, self.addr.0.1)
    }
}

type Key = (String, Order, usize, SegmentId, u32);
/// One segment's best documents as (has a value, sort value, doc) and
/// its number of matches. The segment isn't kept: a searcher numbers it.
type SegmentTop = (Vec<(bool, u64, DocId)>, usize);
type Top = Arc<SegmentTop>;

#[derive(Default)]
pub(crate) struct SegmentCache {
    map: Mutex<HashMap<Key, Top>>,
}

impl SegmentCache {
    pub fn clear(&self) {
        self.map.lock().expect("cache lock").clear();
    }

    /// Entries held and their estimated bytes: each key's string and
    /// each top's list, at capacity, plus the map's slots.
    pub fn usage(&self) -> (u64, u64) {
        let map = self.map.lock().expect("cache lock");
        let held: usize = map
            .iter()
            .map(|(k, top)| {
                k.0.capacity()
                    + top.0.capacity() * std::mem::size_of::<(bool, u64, DocId)>()
                    + std::mem::size_of::<SegmentTop>()
                    + 2 * std::mem::size_of::<usize>()
            })
            .sum();
        let slots = map.capacity() * (std::mem::size_of::<(Key, Top)>() + 1);
        (map.len() as u64, (held + slots) as u64)
    }
}

/// Maps a fast value to a `u64` that sorts the same way.
pub(crate) fn sortable(v: u64, signed: bool) -> u64 {
    if signed { v ^ (1 << 63) } else { v }
}

/// The `page` (result positions) of `query` ordered by `order`, and the
/// number of matches. Cold segments are searched in pieces of
/// `piece_docs` documents.
pub(crate) fn search(
    searcher: &Searcher,
    cache: &SegmentCache,
    query: &Compiled,
    order: Order,
    page: std::ops::Range<usize>,
    piece_docs: u32,
) -> Result<(Vec<DocAddress>, usize)> {
    let (page, total) = search_cancellable(
        searcher,
        cache,
        query,
        order,
        page,
        piece_docs,
        &CancelToken::new(),
    )?;
    Ok((page.iter().map(Rank::addr).collect(), total))
}

/// The cache key of `query` in `order` on `searcher`: hot values change
/// under an unchanged segment, so a query or order that reads them
/// carries the hot columns' epoch, which keeps cached tops honest.
///
/// A `sig:<info hash>` reference resolves against the whole snapshot, so
/// one segment's matches also depend on what it resolves to: the key
/// carries that, read from the resolution the query's weight shares
/// (SEARCH-02). A query without one keeps its key.
fn cache_key(query: &Compiled, order: Order, searcher: &Searcher) -> Result<String> {
    let mut key = match &query.hot {
        Some(h) if query.reads_hot || matches!(order.by, By::Hot(_)) => {
            format!("{}@hot{}", query.key, h.epoch())
        }
        _ => query.key.clone(),
    };
    for r in &query.refs {
        key.push_str(&r.key_part(searcher)?);
    }
    Ok(key)
}

/// [`search`], stopping between pieces and every few thousand documents
/// once `cancel` is, and giving each document with the value it was ranked
/// by.
pub(crate) fn search_cancellable(
    searcher: &Searcher,
    cache: &SegmentCache,
    query: &Compiled,
    order: Order,
    page: std::ops::Range<usize>,
    piece_docs: u32,
    cancel: &CancelToken,
) -> Result<(Vec<Rank>, usize)> {
    // The rebuild yields to this pass while it runs (X-rebuild-scale-cpu).
    let _running = crate::searching::SEARCHES.start();
    let piece_docs = piece_docs.max(1);
    let key = cache_key(query, order, searcher)?;
    let (offset, k) = (page.start, page.end);
    let limit = k.saturating_sub(offset);
    let weight = query
        .query
        .weight(EnableScoring::disabled_from_searcher(searcher))?;
    let readers = searcher.segment_readers();
    let keys: Vec<Key> = readers
        .iter()
        .map(|reader| {
            (
                key.to_owned(),
                order,
                k,
                reader.segment_id(),
                reader.num_deleted_docs(),
            )
        })
        .collect();
    // A regex query's tops aren't kept: a clause stopped by its budget
    // makes them partial, and a later search must not read them as
    // complete (RX-1).
    let keep = !query.regex;
    let mut tops: Vec<Option<Top>> = if keep {
        let map = cache.map.lock().expect("cache lock");
        keys.iter().map(|key| map.get(key).cloned()).collect()
    } else {
        vec![None; keys.len()]
    };
    // The segments not cached, in pieces the threads share.
    let pieces: Vec<(usize, std::ops::Range<DocId>)> = tops
        .iter()
        .enumerate()
        .filter(|(_, t)| t.is_none())
        .flat_map(|(ord, _)| {
            let max = readers[ord].max_doc();
            (0..max.div_ceil(piece_docs).max(1))
                .map(move |i| (ord, i * piece_docs..((i + 1) * piece_docs).min(max)))
        })
        .collect();
    let found = searcher
        .index()
        .search_executor()
        .map(
            |(ord, range): (usize, std::ops::Range<DocId>)| {
                if cancel.is_stopped() {
                    return Err(cancel::interrupted());
                }
                let top = segment_top(
                    weight.as_ref(),
                    &readers[ord],
                    query,
                    order,
                    k,
                    range,
                    cancel,
                )?;
                Ok((ord, top))
            },
            pieces.into_iter(),
        )
        .map_err(|e| cancel::stopped_or(cancel, e))?;
    let mut merged: HashMap<usize, SegmentTop> = HashMap::new();
    for (ord, (part, count)) in found {
        let e = merged.entry(ord).or_default();
        e.0.extend(part);
        e.1 += count;
    }
    for (ord, (mut part, count)) in merged {
        // Best first, as `Rank` orders them, then the segment's top k.
        part.sort_unstable_by_key(|a| Reverse((a.0, a.1, Reverse(a.2))));
        part.truncate(k);
        let top = Arc::new((part, count));
        if keep && k <= CACHE_MAX_K {
            let mut map = cache.map.lock().expect("cache lock");
            if map.len() >= CACHE_ENTRIES {
                map.clear();
            }
            map.insert(keys[ord].clone(), top.clone());
        }
        tops[ord] = Some(top);
    }
    let tops = tops
        .into_iter()
        .enumerate()
        .map(|(ord, t)| (ord as u32, t.expect("every segment searched")));
    let mut total = 0;
    let mut all = Vec::new();
    for (seg, top) in tops {
        total += top.1;
        all.extend(top.0.iter().map(|&(present, value, doc)| Rank {
            present,
            value,
            addr: Reverse((seg, doc)),
        }));
    }
    all.sort_unstable_by(|a, b| b.cmp(a));
    let mut page: Vec<Rank> = all.into_iter().skip(offset).take(limit).collect();
    // A lease may keep it: what it holds, not what every segment offered.
    page.shrink_to_fit();
    Ok((page, total))
}

/// Where one segment's sort values come from.
enum Values {
    I64(Column<i64>),
    U64(Column<u64>),
    /// The id column, read through the hot columns (`None`: no values).
    Hot(Column<u64>, Option<Arc<HotColumns>>, Col),
}

impl Values {
    /// The values of `docs` into `out`: a block at a time, so the column
    /// reads (and the hot columns' random ones) overlap instead of
    /// waiting on each other.
    fn fill(&self, docs: &[DocId], out: &mut [Option<u64>]) {
        match self {
            Values::U64(col) => col.first_vals(docs, out),
            Values::I64(col) => {
                let mut tmp = [None; COLLECT_BLOCK_BUFFER_LEN];
                col.first_vals(docs, &mut tmp[..docs.len()]);
                for (o, v) in out.iter_mut().zip(&tmp) {
                    *o = v.map(|v| v as u64);
                }
            }
            Values::Hot(ids, hot, c) => {
                let Some(hot) = hot else {
                    out.fill(None);
                    return;
                };
                ids.first_vals(docs, out);
                for o in out.iter_mut() {
                    *o = o.and_then(|id| {
                        let v = hot.get(*c, id);
                        (v != NEVER).then_some(u64::from(v))
                    });
                }
            }
        }
    }
}

fn segment_top(
    weight: &dyn tantivy::query::Weight,
    reader: &SegmentReader,
    query: &Compiled,
    order: Order,
    k: usize,
    range: std::ops::Range<DocId>,
    cancel: &CancelToken,
) -> tantivy::Result<SegmentTop> {
    let hot = query.hot.as_ref();
    let fast = reader.fast_fields();
    let values = match order.by {
        By::Fast {
            field,
            signed: true,
        } => Values::I64(fast.i64(field)?),
        By::Fast {
            field,
            signed: false,
        } => Values::U64(fast.u64(field)?),
        By::Hot(c) => Values::Hot(fast.u64("id")?, hot.cloned(), c),
    };
    let signed = matches!(order.by, By::Fast { signed: true, .. });
    let checks = filter::checks(&query.filters, reader, hot)?;
    let alive = reader.alive_bitset();
    let mut heap: BinaryHeap<Reverse<Rank>> = BinaryHeap::with_capacity(k + 1);
    // The worst rank kept, address apart, once `k` are. Most matches of a
    // broad query are no better, so they're told from it by value alone.
    let mut floor: Option<(bool, u64)> = None;
    let mut count = 0;
    // This piece's documents only: seek to its start, stop at its end.
    let mut scorer = {
        let _within = Within::on_this_thread(range.clone(), cancel);
        crate::prefix::scorer(weight, reader, cancel)?
    };
    if scorer.doc() < range.start {
        scorer.seek(range.start);
    }
    let mut buf = [0; COLLECT_BLOCK_BUFFER_LEN];
    let mut kept = [0; COLLECT_BLOCK_BUFFER_LEN];
    let mut vals = [None; COLLECT_BLOCK_BUFFER_LEN];
    let mut seen = 0u32;
    loop {
        let n = scorer.fill_buffer(&mut buf);
        seen += n as u32;
        if seen >= CHECK_EVERY {
            seen = 0;
            if cancel.is_stopped() {
                return Err(cancel::interrupted());
            }
        }
        let inside = buf[..n].partition_point(|d| *d < range.end);
        let mut m = 0;
        for &doc in &buf[..inside] {
            if alive.is_none_or(|a| a.is_alive(doc)) && checks.iter().all(|c| c.passes(doc)) {
                kept[m] = doc;
                m += 1;
            }
        }
        count += m;
        if k > 0 && m > 0 {
            values.fill(&kept[..m], &mut vals[..m]);
            for (&doc, &v) in kept[..m].iter().zip(&vals[..m]) {
                let mut key = v.map_or(0, |v| sortable(v, signed));
                if !order.desc {
                    key = !key;
                }
                // An equal value never gets in: it's the later document,
                // since a piece's come in ascending order.
                if floor.is_some_and(|f| (v.is_some(), key) <= f) {
                    continue;
                }
                let rank = Rank {
                    present: v.is_some(),
                    value: key,
                    addr: Reverse((0, doc)),
                };
                if heap.len() < k {
                    heap.push(Reverse(rank));
                } else if heap.peek().is_some_and(|worst| rank > worst.0) {
                    heap.pop();
                    heap.push(Reverse(rank));
                }
                if heap.len() == k {
                    floor = heap.peek().map(|w| (w.0.present, w.0.value));
                }
            }
        }
        if inside < n || n < buf.len() {
            break;
        }
    }
    // A phrase ends early once the token stops ([`Within`]).
    if cancel.is_stopped() {
        return Err(cancel::interrupted());
    }
    let top = heap
        .into_iter()
        .map(|Reverse(r)| (r.present, r.value, r.addr.0.1))
        .collect();
    Ok((top, count))
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn usage_counts_entries_and_their_tops() {
        let cache = SegmentCache::default();
        assert_eq!(cache.usage().0, 0);
        let order = Order {
            by: By::Hot(Col::Seeders),
            desc: true,
        };
        let top: Top = Arc::new((vec![(true, 1, 0); 1000], 1000));
        let key = ("q".to_owned(), order, 1000, SegmentId::generate_random(), 0);
        cache.map.lock().unwrap().insert(key, top);
        let (entries, bytes) = cache.usage();
        assert_eq!(entries, 1);
        let list = 1000 * std::mem::size_of::<(bool, u64, DocId)>() as u64;
        assert!(bytes >= list, "{bytes} < {list}");
        cache.clear();
        assert_eq!(cache.usage().0, 0);
    }
}

/// SEARCH-02: a `sig:<info hash>` search's per-segment tops depend on
/// what the reference resolves to on the whole snapshot.
#[cfg(test)]
mod payload_ref_tests {
    use tantivy::TantivyDocument;
    use tantivy::indexer::NoMergePolicy;

    use super::*;
    use crate::SearchIndex;
    use crate::query::parse;

    const SIG: u64 = 0x0123_4567_89ab_cdef;
    const REFERENCE: [u8; 20] = [0xab; 20];

    /// Adds documents `ids`, each with payload `SIG`, in one new segment,
    /// and makes them visible.
    fn append(index: &SearchIndex, ids: std::ops::Range<u64>) {
        let f = *index.fields();
        let (raw, reader) = index.raw();
        let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 15 << 20).unwrap();
        w.set_merge_policy(Box::new(NoMergePolicy));
        for id in ids {
            let mut d = TantivyDocument::new();
            d.add_u64(f.id, id);
            d.add_u64(f.payload_sig, SIG);
            d.add_u64(f.payload_sig_key, f.key_term(SIG));
            d.add_u64(f.size, 1000 + id);
            d.add_i64(f.discovered, 1_700_000_000 + id as i64);
            w.add_document(d).unwrap();
        }
        w.commit().unwrap();
        reader.reload().unwrap();
    }

    /// An index whose store has [`REFERENCE`] as torrent `id`'s hash.
    fn index_with_reference(id: u64) -> SearchIndex {
        let stored = crate::hashes::Resolved::from([(REFERENCE, vec![id])]);
        SearchIndex::in_memory()
            .unwrap()
            .with_hash_ids(std::sync::Arc::new(stored))
    }

    fn by_size() -> Order {
        Order {
            by: By::Fast {
                field: "size",
                signed: false,
            },
            desc: true,
        }
    }

    fn sorted(index: &SearchIndex, q: &Compiled) -> (usize, usize) {
        let s = index.searcher();
        let (page, n) =
            search(&s, index.segment_cache(), q, by_size(), 0..100, PIECE_DOCS).unwrap();
        (page.len(), n)
    }

    #[test]
    fn an_ordinary_query_keeps_its_key() {
        let (index, _) = crate::testing::index_with(50, 2);
        let s = index.searcher();
        let q = index.query(&parse("common half").unwrap(), 0);
        assert!(q.refs.is_empty());
        for order in [
            by_size(),
            Order {
                by: By::Hot(Col::Seeders),
                desc: false,
            },
        ] {
            assert_eq!(cache_key(&q, order, &s).unwrap(), q.key);
        }
        // With hot columns, a hot order keeps the epoch part and nothing else.
        let (hot_index, hot) = crate::testing::hot_index(10);
        let q = hot_index.query(&parse("common").unwrap(), 0);
        let order = Order {
            by: By::Hot(Col::Seeders),
            desc: true,
        };
        assert_eq!(
            cache_key(&q, order, &hot_index.searcher()).unwrap(),
            format!("{}@hot{}", q.key, hot.epoch())
        );
    }

    #[test]
    fn a_reference_indexed_later_reaches_the_cached_segments() {
        let index = index_with_reference(11);
        append(&index, 1..11);
        let hex: String = REFERENCE.iter().map(|b| format!("{b:02x}")).collect();
        let q = index.query(&parse(&format!("sig:{hex}")).unwrap(), 0);
        assert_eq!(q.refs.len(), 1);
        assert!(
            cache_key(&q, by_size(), &index.searcher())
                .unwrap()
                .ends_with("=none")
        );
        assert_eq!(
            sorted(&index, &q),
            (0, 0),
            "unknown: nothing cached as matching"
        );
        append(&index, 11..13);
        let key = cache_key(&q, by_size(), &index.searcher()).unwrap();
        assert!(key.ends_with(&format!("={SIG:016x}")), "{key}");
        assert_eq!(
            sorted(&index, &q),
            (12, 12),
            "the clones in the old segment too"
        );
        // The reverse: the reference deleted, its clones go with it.
        crate::testing::delete(&index, [11]);
        assert_eq!(sorted(&index, &q), (0, 0));
    }

    /// The key and the weight of one search read one resolution (the
    /// runner's condition on SEARCH-02): a cached search resolves once,
    /// a new snapshot once more. "Once" holds on one thread; concurrent
    /// searches on other snapshots sharing a `Compiled` may resolve again,
    /// to the same answer for the same snapshot.
    #[test]
    fn a_reference_resolves_once_per_snapshot() {
        let index = index_with_reference(1);
        append(&index, 1..6);
        let hex: String = REFERENCE.iter().map(|b| format!("{b:02x}")).collect();
        let q = index.query(&parse(&format!("sig:{hex}")).unwrap(), 0);
        assert_eq!(sorted(&index, &q), (5, 5));
        assert_eq!(q.refs[0].resolves(), 1, "key and weight share it");
        assert_eq!(sorted(&index, &q), (5, 5));
        assert_eq!(q.refs[0].resolves(), 1, "same snapshot: no second resolve");
        append(&index, 6..8);
        assert_eq!(sorted(&index, &q), (7, 7));
        assert_eq!(q.refs[0].resolves(), 2);
        // A relevance search on the same snapshot reads the same answer.
        assert_eq!(index.search(&q, 100).unwrap().total, 7);
        assert_eq!(q.refs[0].resolves(), 2);
    }

    /// Every `sig:<info hash>` the compiled query holds is one of its
    /// refs, wherever it sits, and each distinct one adds a key part: a
    /// clause outside them would have no key part (SEARCH-02 again).
    #[test]
    fn every_reference_in_the_tree_is_a_ref() {
        let index = index_with_reference(1);
        append(&index, 1..4);
        let s = index.searcher();
        let h1: String = REFERENCE.iter().map(|b| format!("{b:02x}")).collect();
        let h2 = "cd".repeat(20);
        for (q, refs) in [
            (format!("sig:{h1}"), 1),
            (format!("sig:{h1} | sig:{h2}"), 2),
            (format!("-sig:{h1}"), 1),
            (format!("sig:{h1} sig:{h1}"), 1),
            (format!("x | (y -sig:{h2})"), 1),
            (format!("sig:{h1} | (x sig:{h2})"), 2),
        ] {
            let c = index.query(&parse(&q).unwrap(), 0);
            assert_eq!(c.refs.len(), refs, "{q}");
            let key = cache_key(&c, by_size(), &s).unwrap();
            assert_eq!(key.matches("@sig").count(), refs, "{q}: {key}");
            // Runs without the compile-time check (`compile_opt`) firing.
            search(&s, index.segment_cache(), &c, by_size(), 0..10, PIECE_DOCS).unwrap();
        }
    }
}
