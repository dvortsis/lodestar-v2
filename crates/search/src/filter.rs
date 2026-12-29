//! Range filters checked in the collector (architecture §8).
//!
//! A fast-field range inside a Tantivy intersection is a docset that
//! scans or seeks the column for every candidate. When the query has
//! another clause to drive it, reading the candidate's value straight
//! from the column is several times cheaper, so top-level ranges are
//! lifted out of the query and checked here.
//!
//! Hot columns (§7: seeders, trackers, the DHT estimate, last seen) and
//! times of day are always checked this way: they aren't in the index,
//! so the check reads the document's torrent id and looks the value up.
//! Where such a clause has to select by itself (under `|` or `-`),
//! [`CheckQuery`] runs the same check over a whole segment.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use lodestar_store::{Col, HotColumns, NEVER};
use tantivy::collector::{Collector, SegmentCollector};
use tantivy::columnar::{Column, ColumnIndex};
use tantivy::index::SegmentId;
use tantivy::query::{
    BitSetDocSet, ConstScorer, EnableScoring, Explanation, Query, Scorer, Weight,
};
use tantivy::{BitSet, DocId, Score, SegmentOrdinal, SegmentReader};

use crate::files::IdSet;

/// An inclusive range on a fast field.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FastRange {
    U64 {
        field: String,
        lo: u64,
        hi: u64,
        /// The value of a document without one (category shares are only
        /// written when non-zero); `None` fails it.
        missing: Option<u64>,
    },
    /// The first of two columns the document has a value in.
    First {
        fields: [&'static str; 2],
        lo: u64,
        hi: u64,
    },
    I64 {
        field: &'static str,
        lo: i64,
        hi: i64,
    },
    /// The torrent id is one of these (sorted): a `file:(…)` clause.
    Ids { ids: Arc<IdSet> },
    /// A hot column, read by torrent id. "Never scraped" (and a search
    /// without hot columns) matches no range.
    Hot { col: Col, lo: u64, hi: u64 },
    /// Discovered at a time of day: minutes after midnight in the zone
    /// `offset` seconds east of UTC, inclusive, wrapping when `from > to`.
    TimeOfDay { from: u16, to: u16, offset: i32 },
    /// Passes what the inner check fails: a negated hot-column or
    /// time-of-day clause, checked on the candidates alone instead of
    /// scanning a segment for what to exclude.
    Not(Box<FastRange>),
    /// Passes when any inner check does: an OR of checked clauses.
    Any(Vec<FastRange>),
    /// Passes when every inner check does.
    All(Vec<FastRange>),
}

/// Wraps a collector, passing on only documents inside every range.
pub(crate) struct PostFilter<'a, C> {
    pub ranges: &'a [FastRange],
    pub hot: Option<&'a Arc<HotColumns>>,
    pub inner: C,
}

pub(crate) enum Check {
    /// No column: no document in the segment has the field.
    U64(Option<Column<u64>>, u64, u64, Option<u64>),
    First([Option<Column<u64>>; 2], u64, u64),
    I64(Column<i64>, i64, i64),
    Ids(Column<u64>, Arc<IdSet>),
    /// The segment's id column, and the hot columns (`None`: nothing
    /// passes).
    Hot(Column<u64>, Option<Arc<HotColumns>>, Col, u64, u64),
    /// The `discovered` column, the minutes and the zone offset.
    Time(Column<i64>, u16, u16, i32),
    Not(Box<Check>),
    Any(Vec<Check>),
    All(Vec<Check>),
}

/// Whether `minute` falls in `from..=to`, wrapping past midnight.
pub fn in_time(minute: u16, from: u16, to: u16) -> bool {
    if from <= to {
        from <= minute && minute <= to
    } else {
        minute >= from || minute <= to
    }
}

/// The minute of the day of unix time `t`, in the zone `offset` seconds
/// east of UTC.
pub fn minute_of_day(t: i64, offset: i32) -> u16 {
    (t.saturating_add(i64::from(offset)).rem_euclid(86_400) / 60) as u16
}

impl Check {
    pub(crate) fn passes(&self, doc: DocId) -> bool {
        match self {
            Check::U64(col, lo, hi, missing) => col
                .as_ref()
                .and_then(|c| c.first(doc))
                .or(*missing)
                .is_some_and(|v| *lo <= v && v <= *hi),
            Check::First(cols, lo, hi) => cols
                .iter()
                .find_map(|c| c.as_ref()?.first(doc))
                .is_some_and(|v| *lo <= v && v <= *hi),
            Check::I64(col, lo, hi) => col.first(doc).is_some_and(|v| *lo <= v && v <= *hi),
            Check::Ids(col, ids) => col.first(doc).is_some_and(|id| ids.contains(id)),
            Check::Hot(ids, hot, c, lo, hi) => hot.as_ref().is_some_and(|hot| {
                ids.first(doc).is_some_and(|id| {
                    let v = hot.get(*c, id);
                    v != NEVER && *lo <= u64::from(v) && u64::from(v) <= *hi
                })
            }),
            Check::Time(col, from, to, offset) => col
                .first(doc)
                .is_some_and(|t| in_time(minute_of_day(t, *offset), *from, *to)),
            Check::Not(inner) => !inner.passes(doc),
            Check::Any(of) => of.iter().any(|c| c.passes(doc)),
            Check::All(of) => of.iter().all(|c| c.passes(doc)),
        }
    }
}

/// The column checks for `ranges` in one segment.
pub(crate) fn checks(
    ranges: &[FastRange],
    reader: &SegmentReader,
    hot: Option<&Arc<HotColumns>>,
) -> tantivy::Result<Vec<Check>> {
    ranges.iter().map(|r| check(r, reader, hot)).collect()
}

fn check(
    r: &FastRange,
    reader: &SegmentReader,
    hot: Option<&Arc<HotColumns>>,
) -> tantivy::Result<Check> {
    let fast = reader.fast_fields();
    Ok(match r {
        FastRange::U64 {
            field,
            lo,
            hi,
            missing,
        } => Check::U64(fast.column_opt(field)?, *lo, *hi, *missing),
        FastRange::First {
            fields: [a, b],
            lo,
            hi,
        } => Check::First([fast.column_opt(a)?, fast.column_opt(b)?], *lo, *hi),
        FastRange::I64 { field, lo, hi } => Check::I64(fast.i64(field)?, *lo, *hi),
        FastRange::Ids { ids } => Check::Ids(fast.u64("id")?, ids.clone()),
        FastRange::Hot { col, lo, hi } => Check::Hot(fast.u64("id")?, hot.cloned(), *col, *lo, *hi),
        FastRange::TimeOfDay { from, to, offset } => {
            Check::Time(fast.i64("discovered")?, *from, *to, *offset)
        }
        FastRange::Not(inner) => Check::Not(Box::new(check(inner, reader, hot)?)),
        FastRange::Any(of) => Check::Any(checks(of, reader, hot)?),
        FastRange::All(of) => Check::All(checks(of, reader, hot)?),
    })
}

/// Documents a [`Checks`] looks at together: a bit each in a `u64`.
pub(crate) const CHECK_BLOCK: usize = 64;

/// One segment's checks, run on a block of candidates at a time. The
/// answer is [`Check::passes`]'s for each, at a fraction of its cost: a
/// column is read once for the block instead of through a dynamic call a
/// document, and a document's torrent id, which every hot-column check
/// reads, once however many of them there are.
pub(crate) struct Checks(Vec<Check>);

/// The candidates of one block, and their torrent ids once read.
struct Block<'a> {
    docs: &'a [DocId],
    ids: [u64; CHECK_BLOCK],
    ids_read: bool,
}

impl Checks {
    pub(crate) fn new(
        ranges: &[FastRange],
        reader: &SegmentReader,
        hot: Option<&Arc<HotColumns>>,
    ) -> tantivy::Result<Checks> {
        Ok(Checks(checks(ranges, reader, hot)?))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Which of `docs` (at most [`CHECK_BLOCK`]) of those in `of` pass every
    /// check: bit `i` stands for `docs[i]`.
    pub(crate) fn pass(&self, docs: &[DocId], of: u64) -> u64 {
        debug_assert!(docs.len() <= CHECK_BLOCK);
        let mut block = Block {
            docs,
            ids: [0; CHECK_BLOCK],
            ids_read: false,
        };
        self.0
            .iter()
            .fold(of, |left, check| check.pass(&mut block, left))
    }
}

/// The bits of `of` whose document `f` holds for, asked one by one.
fn each(of: u64, mut f: impl FnMut(usize) -> bool) -> u64 {
    let (mut left, mut out) = (of, 0);
    while left != 0 {
        let i = left.trailing_zeros() as usize;
        out |= u64::from(f(i)) << i;
        left &= left - 1;
    }
    out
}

/// A bit for each of `vals` that `f` holds for.
pub(crate) fn bits<T: Copy>(vals: &[T], f: impl Fn(T) -> bool) -> u64 {
    vals.iter()
        .enumerate()
        .fold(0, |out, (i, v)| out | (u64::from(f(*v)) << i))
}

impl Block<'_> {
    /// The values of a column that has one for every document, for the
    /// whole block; `None` for another column, or when so few of the block
    /// are left in `of` that asking for each is cheaper.
    fn values<T: PartialOrd + Copy + Default + std::fmt::Debug + Send + Sync + 'static>(
        &self,
        column: &Column<T>,
        of: u64,
    ) -> Option<[T; CHECK_BLOCK]> {
        let dense = of.count_ones() as usize * 4 >= self.docs.len();
        if !dense || !matches!(column.index, ColumnIndex::Full) {
            return None;
        }
        let mut vals = [T::default(); CHECK_BLOCK];
        column
            .values
            .get_vals(self.docs, &mut vals[..self.docs.len()]);
        Some(vals)
    }

    /// Reads the block's torrent ids from their column, unless they were.
    /// False where [`Block::values`] has none.
    fn read_ids(&mut self, ids: &Column<u64>, of: u64) -> bool {
        if !self.ids_read
            && let Some(vals) = self.values(ids, of)
        {
            (self.ids, self.ids_read) = (vals, true);
        }
        self.ids_read
    }
}

impl Check {
    /// Which documents of `of` pass, as [`Check::passes`] says of each.
    fn pass(&self, block: &mut Block<'_>, of: u64) -> u64 {
        if of == 0 {
            return 0;
        }
        let n = block.docs.len();
        match self {
            Check::U64(Some(col), lo, hi, _) => match block.values(col, of) {
                Some(vals) => of & bits(&vals[..n], |v| *lo <= v && v <= *hi),
                None => each(of, |i| self.passes(block.docs[i])),
            },
            Check::I64(col, lo, hi) => match block.values(col, of) {
                Some(vals) => of & bits(&vals[..n], |v| *lo <= v && v <= *hi),
                None => each(of, |i| self.passes(block.docs[i])),
            },
            // The id column is the segment's one, whichever check reads it.
            Check::Ids(col, ids) if block.read_ids(col, of) => {
                each(of, |i| ids.contains(block.ids[i]))
            }
            Check::Hot(col, Some(hot), c, lo, hi) if block.read_ids(col, of) => {
                let in_range = |id| {
                    let v = hot.get(*c, id);
                    (v != NEVER) & (*lo <= u64::from(v)) & (u64::from(v) <= *hi)
                };
                of & bits(&block.ids[..n], in_range)
            }
            Check::Not(inner) => of & !inner.pass(block, of),
            Check::Any(any) => any
                .iter()
                .fold(0, |found, c| found | c.pass(block, of & !found)),
            Check::All(all) => all.iter().fold(of, |left, c| c.pass(block, left)),
            _ => each(of, |i| self.passes(block.docs[i])),
        }
    }
}

pub(crate) struct PostFilterSegment<S> {
    checks: Vec<Check>,
    inner: S,
}

impl<C: Collector> Collector for PostFilter<'_, C> {
    type Fruit = C::Fruit;
    type Child = PostFilterSegment<C::Child>;

    fn for_segment(
        &self,
        ord: SegmentOrdinal,
        reader: &SegmentReader,
    ) -> tantivy::Result<Self::Child> {
        Ok(PostFilterSegment {
            checks: checks(self.ranges, reader, self.hot)?,
            inner: self.inner.for_segment(ord, reader)?,
        })
    }

    fn requires_scoring(&self) -> bool {
        self.inner.requires_scoring()
    }

    fn merge_fruits(
        &self,
        fruits: Vec<<C::Child as SegmentCollector>::Fruit>,
    ) -> tantivy::Result<C::Fruit> {
        self.inner.merge_fruits(fruits)
    }
}

impl<S: SegmentCollector> SegmentCollector for PostFilterSegment<S> {
    type Fruit = S::Fruit;

    fn collect(&mut self, doc: DocId, score: Score) {
        if self.checks.iter().all(|c| c.passes(doc)) {
            self.inner.collect(doc, score);
        }
    }

    fn harvest(self) -> S::Fruit {
        self.inner.harvest()
    }
}

/// A check as a query of its own, for a hot-column range or a time of day
/// that has to select by itself (under `|` or `-`). It reads each segment
/// once into a bitset, like the file clause's `IdsQuery`, and scores a
/// constant.
#[derive(Debug, Clone)]
pub(crate) struct CheckQuery {
    pub range: FastRange,
    pub hot: Option<Arc<HotColumns>>,
}

impl Query for CheckQuery {
    fn weight(&self, _: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(CheckWeight {
            query: self.clone(),
            sets: SegmentSets::default(),
        }))
    }
}

/// A clause's matches per segment, computed once per search: a sorted
/// search asks a weight for a scorer per piece of a segment (`sorted.rs`),
/// and a whole-segment scan per piece would repeat for every piece. The
/// weight lives as long as the search, so does this.
#[derive(Default)]
pub(crate) struct SegmentSets(Mutex<HashMap<SegmentId, Arc<Slot>>>);

/// One segment's set, once computed.
type Slot = Mutex<Option<Arc<BitSet>>>;

impl SegmentSets {
    /// Drops every set held; a later `get` computes again.
    pub(crate) fn clear(&self) {
        let old = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        drop(old);
    }

    /// Segments with a set held (or being computed).
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// `reader`'s set, from `compute` the first time. Pieces of the same
    /// segment wait for the first; other segments don't.
    pub(crate) fn get(
        &self,
        reader: &SegmentReader,
        compute: impl FnOnce(&SegmentReader) -> tantivy::Result<BitSet>,
    ) -> tantivy::Result<Arc<BitSet>> {
        let slot = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(reader.segment_id())
            .or_default()
            .clone();
        let mut set = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(s) = set.as_ref() {
            return Ok(s.clone());
        }
        let s = Arc::new(compute(reader)?);
        *set = Some(s.clone());
        Ok(s)
    }
}

struct CheckWeight {
    query: CheckQuery,
    sets: SegmentSets,
}

impl CheckQuery {
    fn matches(&self, reader: &SegmentReader) -> tantivy::Result<BitSet> {
        let check = checks(std::slice::from_ref(&self.range), reader, self.hot.as_ref())?
            .pop()
            .expect("one check");
        let mut set = BitSet::with_max_value(reader.max_doc());
        for doc in 0..reader.max_doc() {
            if check.passes(doc) {
                set.insert(doc);
            }
        }
        Ok(set)
    }
}

impl Weight for CheckWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        let set = self.sets.get(reader, |r| self.query.matches(r))?;
        // A copy (max_doc / 8 bytes) is far cheaper than another scan.
        Ok(Box::new(ConstScorer::new(
            BitSetDocSet::from(BitSet::clone(&set)),
            boost,
        )))
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        if doc < reader.max_doc()
            && self
                .sets
                .get(reader, |r| self.query.matches(r))?
                .contains(doc)
        {
            Ok(Explanation::new("column check", 1.0))
        } else {
            Err(tantivy::TantivyError::InvalidArgument(format!(
                "document {doc} doesn't match"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn time_of_day_wraps_past_midnight() {
        assert!(in_time(600, 540, 1079));
        assert!(!in_time(1080, 540, 1079));
        // 22:00..02:00
        for m in [1320, 1439, 0, 120] {
            assert!(in_time(m, 1320, 120), "{m}");
        }
        for m in [121, 600, 1319] {
            assert!(!in_time(m, 1320, 120), "{m}");
        }
    }

    #[test]
    fn minutes_follow_the_zone() {
        // 2026-01-01T23:30:00Z
        let t = 1_767_310_200;
        assert_eq!(minute_of_day(t, 0), 23 * 60 + 30);
        assert_eq!(minute_of_day(t, 3600), 30, "UTC+1 is past midnight");
        assert_eq!(minute_of_day(t, -5 * 3600), 18 * 60 + 30);
        assert_eq!(minute_of_day(-1, 0), 1439);
    }

    /// Every kind of check, on columns that have a value for each document
    /// and columns that don't, some documents without an id.
    fn range() -> impl Strategy<Value = FastRange> {
        let hot = prop_oneof![Just(Col::Seeders), Just(Col::Trackers)];
        let leaf = prop_oneof![
            (0u64..9, 0u64..9, proptest::option::of(0u64..9), 0usize..3).prop_map(
                |(lo, hi, missing, f)| FastRange::U64 {
                    field: ["size", "junk", "largest"][f].to_owned(),
                    lo,
                    hi,
                    missing,
                }
            ),
            (0u64..9, 0u64..9).prop_map(|(lo, hi)| FastRange::First {
                fields: ["filter_size", "size"],
                lo,
                hi
            }),
            (0i64..9, 0i64..9).prop_map(|(lo, hi)| FastRange::I64 {
                field: "discovered",
                lo,
                hi
            }),
            (hot, 0u64..9, 0u64..9).prop_map(|(col, lo, hi)| FastRange::Hot { col, lo, hi }),
            (0u16..2, 0u16..2).prop_map(|(from, to)| FastRange::TimeOfDay {
                from,
                to,
                offset: 0
            }),
        ];
        leaf.prop_recursive(3, 12, 3, |inner| {
            prop_oneof![
                inner.clone().prop_map(|r| FastRange::Not(Box::new(r))),
                proptest::collection::vec(inner.clone(), 0..3).prop_map(FastRange::Any),
                proptest::collection::vec(inner, 0..3).prop_map(FastRange::All),
            ]
        })
    }

    proptest! {
        /// A block of candidates passes as each does by itself, whichever
        /// were left when the block came to it.
        #[test]
        fn a_block_passes_as_its_documents_do(
            ranges in proptest::collection::vec(range(), 1..4),
            values in proptest::collection::vec((0u64..9, 0u64..9, 0u64..9), 1..200),
            // One in this many has no id (none at 0), and one no junk score.
            gaps in (0usize..5, 0usize..5),
            step in 1usize..4,
            of in prop_oneof![Just(u64::MAX), any::<u64>(), (0u32..64).prop_map(|b| 1 << b)],
            with_hot in proptest::bool::weighted(0.8),
        ) {
            let index = crate::SearchIndex::in_memory().unwrap();
            let f = *index.fields();
            let hot = Arc::new(HotColumns::new());
            let (raw, reader) = index.raw();
            let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 15 << 20).unwrap();
            for (i, (a, b, c)) in values.iter().enumerate() {
                let mut d = tantivy::TantivyDocument::new();
                let has = |gap: usize| gap == 0 || !i.is_multiple_of(gap);
                if has(gaps.0) {
                    d.add_u64(f.id, i as u64 + 1);
                }
                if has(gaps.1) {
                    d.add_u64(f.junk, *b);
                    d.add_u64(f.filter_size, *b);
                }
                d.add_u64(f.size, *a);
                d.add_i64(f.discovered, *c as i64 * 30);
                w.add_document(d).unwrap();
                if i % 3 > 0 {
                    hot.set(Col::Seeders, i as u64 + 1, *b as u32);
                    hot.set(Col::Trackers, i as u64 + 1, *c as u32);
                }
            }
            w.commit().unwrap();
            reader.reload().unwrap();
            let searcher = reader.searcher();
            let seg = searcher.segment_reader(0);
            let hot = with_hot.then_some(&hot);
            let one_by_one = checks(&ranges, seg, hot).unwrap();
            let together = Checks::new(&ranges, seg, hot).unwrap();
            let docs: Vec<DocId> = (0..seg.max_doc()).step_by(step).collect();
            for docs in docs.chunks(CHECK_BLOCK) {
                let of = of & (u64::MAX >> (CHECK_BLOCK - docs.len()));
                let want = each(of, |i| one_by_one.iter().all(|c| c.passes(docs[i])));
                prop_assert_eq!(together.pass(docs, of), want, "{:?} {:b}", ranges, of);
            }
        }
    }
}
