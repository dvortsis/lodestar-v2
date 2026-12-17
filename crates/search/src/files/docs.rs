//! A `file:(…)` clause's torrent-index documents (X-search-load-10m).
//!
//! The file pass gives a clause's torrents as an id set ([`IdSet`]); the
//! torrent query needs their documents, segment by segment. Two ways to
//! find them, chosen per segment:
//!
//! - **The scan** reads every document's `id` (a block at a time) and
//!   tests it against the set: about 4.5 ns a document, so 5–6 ms for a
//!   segment of 1.25M torrents whatever the set holds.
//! - **The lookup** ([`sparse_docs`]) reads each id's postings in the
//!   segment's `id` field: about 140 ns an id. Only ids inside the
//!   segment's id range (its `id` column's least and greatest) are looked
//!   up. It's taken when the ids in range are fewer than the segment's
//!   documents by [`SPARSE_RATIO`].
//!
//! Both mark the same documents, deleted ones included (a scorer's
//! caller skips those), so the path never changes a result.
//!
//! **Across searches** ([`DocSetCache`]) a clause's documents are kept by
//! the id set's parts, which the file-set cache shares between searches
//! of one clause on one file-index snapshot, and by the torrent-index
//! segment. Equal parts (the same allocations, held by the entry so none
//! is reused) are the same ids, so a hit can't be stale. A set built
//! afresh for one search isn't kept: no later search could find it.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tantivy::index::SegmentId;
use tantivy::schema::IndexRecordOption;
use tantivy::{BitSet, DocId, DocSet, SegmentReader, TERMINATED, Term};

use super::{IdPart, IdSet};

/// A segment's documents are looked up by id when the ids in its range,
/// times this, are fewer than its documents (and scanned otherwise). The
/// measured break-even at 10M torrents is about 30 documents an id
/// (`docs/decisions/2026-12-16-X-search-load-10m.md`); this leaves a
/// margin for colder term dictionaries.
pub(crate) const SPARSE_RATIO: u64 = 16;

/// The cache's own budget, apart from the file-set cache's.
pub const DOC_CACHE_BYTES: usize = 8 << 20;

/// `set`'s documents in `reader` by looking each id up, or `None` when
/// the segment should be scanned instead: its `id` field isn't indexed,
/// it has no `id` column, or too many of the ids fall in its range. The
/// ids in range are gathered part by part, and the gathering stops as
/// soon as there are too many, so a broad set costs little here.
pub(crate) fn sparse_docs(reader: &SegmentReader, set: &IdSet) -> tantivy::Result<Option<BitSet>> {
    let Ok(field) = reader.schema().get_field("id") else {
        return Ok(None);
    };
    if !reader.schema().get_field_entry(field).is_indexed() {
        return Ok(None);
    }
    let Ok(column) = reader.fast_fields().u64("id") else {
        return Ok(None);
    };
    let max_doc = reader.max_doc();
    let mut docs = BitSet::with_max_value(max_doc);
    if max_doc == 0 {
        return Ok(Some(docs));
    }
    // Looked up only while ids in range × the ratio stay under the
    // segment's documents.
    let limit = ((u64::from(max_doc) - 1) / SPARSE_RATIO) as usize;
    let (lo, hi) = (column.min_value(), column.max_value());
    let mut ids = Vec::new();
    for part in &set.parts {
        if !part.in_range(lo, hi, limit, &mut ids) {
            return Ok(None);
        }
    }
    // Parts of different file-index segments can share a torrent.
    ids.sort_unstable();
    ids.dedup();
    let inverted = reader.inverted_index(field)?;
    for id in ids {
        let term = Term::from_field_u64(field, id);
        if let Some(mut postings) = inverted.read_postings(&term, IndexRecordOption::Basic)? {
            let mut doc = postings.doc();
            while doc != TERMINATED {
                docs.insert(doc);
                doc = postings.advance();
            }
        }
    }
    Ok(Some(docs))
}

/// One segment's documents as kept: a sorted list when that's smaller
/// than a bitset over the segment. Cloned out of the cache cheaply.
#[derive(Clone)]
enum Docs {
    List(Arc<[DocId]>),
    Bits(Arc<BitSet>),
}

impl Docs {
    /// Whether `n` documents of a segment of `max_doc` are kept as a list:
    /// 4 bytes a document against an eighth of a byte a segment's doc.
    fn listed(n: usize, max_doc: DocId) -> bool {
        (n as u64).saturating_mul(32) < u64::from(max_doc)
    }

    /// The bytes `n` documents of a segment of `max_doc` are kept in.
    fn bytes_for(n: usize, max_doc: DocId) -> usize {
        if Docs::listed(n, max_doc) {
            n * std::mem::size_of::<DocId>()
        } else {
            (max_doc as usize).div_ceil(64) * 8
        }
    }

    fn of(set: &BitSet, max_doc: DocId) -> Docs {
        let n = set.len();
        if Docs::listed(n, max_doc) {
            let mut list = Vec::with_capacity(n);
            for bucket in 0..max_doc.div_ceil(64) {
                let mut tiny = set.tinyset(bucket);
                while let Some(low) = tiny.pop_lowest() {
                    list.push(bucket * 64 + low);
                }
            }
            Docs::List(list.into())
        } else {
            Docs::Bits(Arc::new(set.clone()))
        }
    }

    fn to_bitset(&self, max_doc: DocId) -> BitSet {
        match self {
            Docs::List(docs) => {
                let mut set = BitSet::with_max_value(max_doc);
                for d in docs.iter() {
                    set.insert(*d);
                }
                set
            }
            Docs::Bits(set) => BitSet::clone(set),
        }
    }

    fn bytes(&self, max_doc: DocId) -> usize {
        match self {
            Docs::List(docs) => docs.len() * std::mem::size_of::<DocId>(),
            Docs::Bits(_) => (max_doc as usize).div_ceil(64) * 8,
        }
    }
}

/// The parts of an id set, by allocation.
type PartsKey = Vec<usize>;
/// A torrent-index segment. Its deletes aren't part of the key: a
/// segment's documents and their ids never change, and both join paths
/// mark deleted documents too (their callers skip them), so a segment's
/// set is the same before and after a delete. Keyed by deletes, every
/// commit that deletes from a segment (the live indexer's updates) would
/// miss.
type SegKey = SegmentId;

/// Segments kept per entry at most. Past it, a new segment's documents
/// replace the entry's least recently used one: merges retire segments,
/// and those left would otherwise stay charged for as long as the clause
/// stays in use, while the live ones keep being read.
const MAX_SEGS: usize = 64;

/// Charged per segment kept, besides its documents (the map slot, the key).
const SEG_OVERHEAD: usize = 96;
/// Charged per entry, besides its parts and segments.
const ENTRY_OVERHEAD: usize = 256;

struct Entry {
    /// Held so their allocations, the key, aren't reused while it lives.
    _pinned: Vec<Arc<IdPart>>,
    /// Each segment's documents, its `max_doc`, and its last use.
    segs: HashMap<SegKey, (Docs, DocId, u64)>,
    bytes: usize,
    used: u64,
}

#[derive(Default)]
struct State {
    map: HashMap<PartsKey, Entry>,
    order: BTreeMap<u64, PartsKey>,
    bytes: usize,
    clock: u64,
}

impl State {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }
}

/// A clause's torrent-index documents across searches, least recently
/// used out first, within its own byte budget.
pub(crate) struct DocSetCache {
    state: Mutex<State>,
    budget: usize,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl Default for DocSetCache {
    fn default() -> Self {
        DocSetCache::with_budget(DOC_CACHE_BYTES)
    }
}

fn parts_key(set: &IdSet) -> PartsKey {
    set.parts.iter().map(|p| Arc::as_ptr(p) as usize).collect()
}

fn seg_key(reader: &SegmentReader) -> SegKey {
    reader.segment_id()
}

/// Whether `set`'s parts are also held elsewhere (the file-set cache, or
/// an entry here): a set whose parts were built for one search alone
/// would key an entry no later search can find, so it isn't kept.
///
/// It reads the holders now, so an entry may go on pinning a part the
/// file-set cache evicts later. That's safe and bounded: the entry holds
/// the part (no address reuse), is charged for it, and ages out of this
/// cache's own budget like any entry; a later search of the clause gets
/// new parts from the file pass, and so a new key.
fn shared(set: &IdSet) -> bool {
    !set.parts.is_empty() && set.parts.iter().all(|p| Arc::strong_count(p) >= 2)
}

impl DocSetCache {
    pub(crate) fn with_budget(budget: usize) -> DocSetCache {
        DocSetCache {
            state: Mutex::new(State::default()),
            budget,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lookups that found a segment's documents, and those that didn't.
    pub(crate) fn hits(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    /// Entries held and their charged bytes.
    pub(crate) fn usage(&self) -> (usize, usize) {
        let state = self.lock();
        (state.map.len(), state.bytes)
    }

    pub(crate) fn clear(&self) {
        // Freed after the lock is let go: clearing can drop megabytes.
        let old = std::mem::take(&mut *self.lock());
        drop(old);
    }

    /// `set`'s documents in `reader`, when kept.
    pub(crate) fn get(&self, set: &IdSet, reader: &SegmentReader) -> Option<BitSet> {
        let key = parts_key(set);
        let seg = seg_key(reader);
        let mut state = self.lock();
        let used = state.tick();
        let found = state.map.get_mut(&key).and_then(|e| {
            let (docs, max_doc, seg_used) = e.segs.get_mut(&seg)?;
            *seg_used = used;
            let was = std::mem::replace(&mut e.used, used);
            Some((was, docs.clone(), *max_doc))
        });
        match found {
            Some((was, docs, max_doc)) => {
                state.order.remove(&was);
                state.order.insert(used, key);
                drop(state);
                self.hits.fetch_add(1, Ordering::Relaxed);
                // Copied outside the lock: up to an eighth of a byte a
                // document of the segment.
                Some(docs.to_bitset(max_doc))
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Keeps `docs`, `set`'s documents in `reader`, evicting the least
    /// recently used entries past the budget. Nothing is kept for a set
    /// no other search can share ([`shared`]), nor an entry larger than
    /// the whole budget.
    pub(crate) fn insert(&self, set: &IdSet, reader: &SegmentReader, docs: &BitSet) {
        if !shared(set) {
            return;
        }
        let key = parts_key(set);
        let seg = seg_key(reader);
        let max_doc = reader.max_doc();
        let seg_bytes = Docs::bytes_for(docs.len(), max_doc) + SEG_OVERHEAD;
        let parts_bytes: usize = set.parts.iter().map(|p| p.heap_bytes()).sum();
        // What a new entry is charged; past the whole budget it isn't
        // kept, so nothing is copied.
        let new_bytes = ENTRY_OVERHEAD + key.len() * 16 + parts_bytes + seg_bytes;
        if new_bytes > self.budget {
            return;
        }
        let kept = Docs::of(docs, max_doc);
        let mut state = self.lock();
        let used = state.tick();
        let mut dropped = Vec::new();
        let fresh = match state.map.remove(&key) {
            Some(mut e) => {
                state.order.remove(&e.used);
                state.bytes -= e.bytes;
                if let Some((old, old_max, _)) = e.segs.remove(&seg) {
                    e.bytes -= old.bytes(old_max) + SEG_OVERHEAD;
                    dropped.push(old);
                }
                // Full: the least recently used segment goes (a merged
                // away one, once the live ones are read).
                if e.segs.len() >= MAX_SEGS
                    && let Some(oldest) = e.segs.iter().min_by_key(|(_, v)| v.2).map(|(k, _)| *k)
                    && let Some((old, old_max, _)) = e.segs.remove(&oldest)
                {
                    e.bytes -= old.bytes(old_max) + SEG_OVERHEAD;
                    dropped.push(old);
                }
                e.segs.insert(seg, (kept, max_doc, used));
                e.bytes += seg_bytes;
                e.used = used;
                e
            }
            None => {
                let mut segs = HashMap::new();
                segs.insert(seg, (kept, max_doc, used));
                Entry {
                    _pinned: set.parts.clone(),
                    segs,
                    bytes: new_bytes,
                    used,
                }
            }
        };
        let mut evicted = Vec::new();
        if fresh.bytes > self.budget {
            evicted.push(fresh);
        } else {
            state.bytes += fresh.bytes;
            state.order.insert(used, key.clone());
            state.map.insert(key, fresh);
            while state.bytes > self.budget {
                let Some((_, oldest)) = state.order.pop_first() else {
                    break;
                };
                if let Some(e) = state.map.remove(&oldest) {
                    state.bytes -= e.bytes;
                    evicted.push(e);
                }
            }
        }
        // Freed after the lock is let go.
        drop(state);
        drop(evicted);
        drop(dropped);
    }

    /// Segments kept for `set`, for tests.
    #[cfg(test)]
    pub(crate) fn segments_of(&self, set: &IdSet) -> usize {
        self.lock()
            .map
            .get(&parts_key(set))
            .map_or(0, |e| e.segs.len())
    }
}

#[cfg(test)]
mod tests;
