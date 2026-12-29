//! The relevance pass: every match visited once, the best kept by phase-1
//! score and all of them counted. A lease's first page takes both from one
//! pass; its later pages use only the best (each starts at another bound).
//!
//! A segment is one task for the index's threads, except under a query
//! that is a single phrase and cheap clauses ([`Pieces::of`]). A phrase
//! reads word positions, which costs most of its time, and merged segments
//! are uneven, so its big ones are cut into document ranges the threads
//! share.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Range;

use tantivy::query::{AllQuery, BooleanQuery, EnableScoring, Occur, Query, TermQuery, Weight};
use tantivy::{DocAddress, DocId, Score, Searcher, SegmentOrdinal, SegmentReader};

use super::{ByRank, Scored};
use crate::cancel::{self, CHECK_EVERY, CancelToken};
use crate::filter::{self, CHECK_BLOCK, Checks};
use crate::index::{Compiled, Result};
use crate::query::Node;
use crate::seek_guard::{SeekGuard, Within};
use crate::{prefix, recovery};

/// How a query's relevance scan cuts a segment ([`Pieces::of`]): the
/// documents a piece covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pieces(u32);

impl Pieces {
    /// Each segment as it is.
    pub(crate) const WHOLE: Pieces = Pieces(u32::MAX);

    /// Pieces of `docs` documents when `node` is one phrase beside clauses
    /// that are cheap to start partway into a segment, else whole segments.
    /// The phrase keeps the scan of a piece inside it ([`Within`]).
    ///
    /// Words are never cut: their postings are read about as fast as memory
    /// gives them, so sharing a segment gains nothing. Two more things keep
    /// a query whole:
    /// - A prefix, fuzzy, file or `/…/` clause finds all its matches in a
    ///   segment before the first one is read, so every piece would repeat
    ///   it.
    /// - A match's score must not depend on where the scan started
    ///   ([`adds_alike`]), which `query`, `node` compiled, answers.
    pub(crate) fn of(node: &Node, query: &dyn Query, docs: u32) -> Pieces {
        let mut phrases = 0;
        let cheap = recovery::top_level(node).iter().all(|n| match n {
            Node::Phrase { .. } => {
                phrases += 1;
                true
            }
            n => starts_anywhere(n),
        });
        if cheap && phrases == 1 && adds_alike(query) {
            Pieces(docs.max(1))
        } else {
            Pieces::WHOLE
        }
    }

    /// The document ranges a segment of `max` documents is scanned in.
    pub(super) fn ranges(self, max: DocId) -> impl Iterator<Item = Range<DocId>> {
        (0..max.div_ceil(self.0).max(1)).map(move |i| {
            let from = i.saturating_mul(self.0);
            from..from.saturating_add(self.0).min(max)
        })
    }
}

/// Whether a match's score is the same sum, to the last bit, wherever in
/// the segment a scan starts. `f32` addition rounds by order, and Tantivy
/// adds a conjunction's scores cheapest clause first, by what each costs
/// once all of them stand on their first shared document. So the order is
/// fixed only when either
/// - **at most two clauses are required:** `a + b` is `b + a`; or
/// - **each costs the same from any start** ([`costs_alike`]): a term, or a
///   phrase, costs what its posting lists are long. A union costs what's left
///   of it: past the last document of one of its alternatives, it costs less.
fn adds_alike(query: &dyn Query) -> bool {
    let Some(all) = query.downcast_ref::<BooleanQuery>() else {
        return true;
    };
    let required = || all.clauses().iter().filter(|(o, _)| *o == Occur::Must);
    required().count() <= 2 || required().all(|(_, q)| costs_alike(q.as_ref()))
}

/// Whether a clause costs the same wherever its scorer stands: everything,
/// one posting list, a phrase, or such clauses all required, which cost what
/// the cheapest does, less what exclusions leave out (`hidden:false`).
fn costs_alike(query: &dyn Query) -> bool {
    if let Some(all) = query.downcast_ref::<BooleanQuery>() {
        return all.clauses().iter().all(|(occur, q)| match occur {
            Occur::Must => costs_alike(q.as_ref()),
            Occur::MustNot => true,
            Occur::Should => false,
        });
    }
    query.is::<AllQuery>() || query.is::<TermQuery>() || query.is::<SeekGuard>()
}

/// Whether a clause beside the phrase is plain postings or a column, and
/// adds at most two scores together.
fn starts_anywhere(n: &Node) -> bool {
    match n {
        Node::Flag { .. }
        | Node::Range { .. }
        | Node::Date { .. }
        | Node::TimeOfDay { .. }
        | Node::Share { .. }
        | Node::IdAtMost { .. } => true,
        Node::Ext { any } | Node::Tag { any, .. } | Node::Source { any } => any.len() <= 2,
        Node::Verified { any } => any.len() <= 2,
        Node::Network { any } => any.len() <= 2,
        Node::Or { of } => of.len() <= 2 && of.iter().all(starts_anywhere),
        // An exclusion adds no score, however many it holds.
        Node::Not { of } => excluded_anywhere(of),
        _ => false,
    }
}

fn excluded_anywhere(n: &Node) -> bool {
    match n {
        Node::Ext { .. }
        | Node::Tag { .. }
        | Node::Source { .. }
        | Node::Verified { .. }
        | Node::Network { .. } => true,
        Node::Or { of } | Node::And { of } => of.iter().all(excluded_anywhere),
        n => starts_anywhere(n),
    }
}

/// The best `k` matches by phase-1 score that rank after `after`, best
/// first, and how many match in all (before `after` too). Segments are
/// scanned in the query's [`Pieces`].
pub(crate) fn score_top(
    searcher: &Searcher,
    compiled: &Compiled,
    after: Option<Scored>,
    k: usize,
    cancel: &CancelToken,
) -> Result<(Vec<Scored>, usize)> {
    // The rebuild yields to this pass while it runs (X-rebuild-scale-cpu).
    let _running = crate::searching::SEARCHES.start();
    cancel.check()?;
    let weight = compiled
        .query
        .weight(EnableScoring::enabled_from_searcher(searcher))?;
    let readers = searcher.segment_readers();
    let pieces = readers.iter().enumerate().flat_map(|(ord, reader)| {
        let ranges = compiled.pieces.ranges(reader.max_doc());
        ranges.map(move |range| (ord as SegmentOrdinal, range))
    });
    let found = searcher
        .index()
        .search_executor()
        .map(
            |(seg, range): (SegmentOrdinal, Range<DocId>)| {
                if cancel.is_stopped() {
                    return Err(cancel::interrupted());
                }
                let reader = &readers[seg as usize];
                let best = Best::new(seg, k, after);
                scan(weight.as_ref(), reader, compiled, range, best, cancel)
            },
            pieces,
        )
        .map_err(|e| cancel::stopped_or(cancel, e))?;
    let count = found.iter().map(|(_, n)| n).sum();
    let mut all: Vec<Scored> = found.into_iter().flat_map(|(top, _)| top).collect();
    all.sort_unstable_by(|a, b| b.rank(a));
    all.truncate(k);
    // What a lease keeps is what it holds, not what every piece offered.
    all.shrink_to_fit();
    Ok((all, count))
}

/// The best matches of one piece so far, offered in document order.
struct Best {
    seg: SegmentOrdinal,
    k: usize,
    after: Option<Scored>,
    /// The best `k`, worst on top.
    heap: BinaryHeap<Reverse<ByRank>>,
    /// The worst one's score once there are `k`. A later document has to
    /// beat it: of two equal scores the earlier document ranks first.
    beat: Score,
}

impl Best {
    fn new(seg: SegmentOrdinal, k: usize, after: Option<Scored>) -> Best {
        Best {
            seg,
            k,
            after,
            heap: BinaryHeap::with_capacity(k.min(4096) + 1),
            beat: Score::NEG_INFINITY,
        }
    }

    #[inline]
    fn offer(&mut self, doc: DocId, score: Score) {
        if score.total_cmp(&self.beat).is_le() {
            return;
        }
        let e = Scored {
            score,
            addr: DocAddress::new(self.seg, doc),
        };
        if self.after.is_some_and(|a| !a.before(&e)) {
            return;
        }
        if self.heap.len() < self.k {
            self.heap.push(Reverse(ByRank(e)));
        } else if let Some(mut worst) = self.heap.peek_mut() {
            *worst = Reverse(ByRank(e));
        }
        if self.heap.len() == self.k {
            self.beat = self.heap.peek().map_or(self.beat, |w| w.0.0.score);
        }
    }

    /// What a scan that ran to its end found: `count` matches, these best.
    /// One that the token stopped only looks as if it did: a phrase ends
    /// early ([`Within`]), and a word's loop passes the rest over.
    fn done(self, count: usize, cancel: &CancelToken) -> tantivy::Result<(Vec<Scored>, usize)> {
        if cancel.is_stopped() {
            return Err(cancel::interrupted());
        }
        Ok((self.heap.into_iter().map(|r| r.0.0).collect(), count))
    }
}

/// Tantivy's collecting loop over the documents of `range`, with the range
/// checks, and the token checked as it goes.
fn scan(
    weight: &dyn Weight,
    reader: &SegmentReader,
    compiled: &Compiled,
    range: Range<DocId>,
    mut best: Best,
    cancel: &CancelToken,
) -> tantivy::Result<(Vec<Scored>, usize)> {
    let checks = Checks::new(&compiled.filters, reader, compiled.hot.as_ref())?;
    let alive = reader.alive_bitset();
    let is_alive = |doc| alive.is_none_or(|a| a.is_alive(doc));
    let (mut count, mut since) = (0_usize, 0);
    // One word alone: Tantivy's own loop reads its postings without a
    // dynamic call a document. It takes the whole segment, and can't be
    // left early, so once the token stops the rest is passed over.
    let word = compiled.query.as_ref().is::<TermQuery>();
    if word && checks.is_empty() && range == (0..reader.max_doc()) {
        let mut stopped = false;
        weight.for_each(reader, &mut |doc, score| {
            if stopped || !is_alive(doc) {
                return;
            }
            count += 1;
            if count.is_multiple_of(CHECK_EVERY as usize) {
                stopped = cancel.is_stopped();
            }
            best.offer(doc, score);
        })?;
        return best.done(count, cancel);
    }
    let mut scorer = {
        let _within = Within::on_this_thread(range.clone(), cancel);
        prefix::scorer(weight, reader, cancel)?
    };
    if scorer.doc() < range.start {
        scorer.seek(range.start);
    }
    let mut doc = scorer.doc();
    if checks.is_empty() {
        while doc < range.end {
            if is_alive(doc) {
                count += 1;
                best.offer(doc, scorer.score());
            }
            since += 1;
            if since == CHECK_EVERY {
                since = 0;
                if cancel.is_stopped() {
                    return Err(cancel::interrupted());
                }
            }
            doc = scorer.advance();
        }
    }
    // With checks, a block at a time. Each document is scored on the way,
    // where the scorer stands on it, though a check may then drop it: a
    // score costs less than a check read by itself.
    let mut docs = [0; CHECK_BLOCK];
    let mut scores = [0.0; CHECK_BLOCK];
    while doc < range.end {
        let mut n = 0;
        while n < CHECK_BLOCK && doc < range.end {
            (docs[n], scores[n]) = (doc, scorer.score());
            n += 1;
            doc = scorer.advance();
        }
        let docs = &docs[..n];
        let found = filter::bits(docs, is_alive);
        let mut found = checks.pass(docs, found);
        count += found.count_ones() as usize;
        while found != 0 {
            let i = found.trailing_zeros() as usize;
            best.offer(docs[i], scores[i]);
            found &= found - 1;
        }
        since += n as u32;
        if since >= CHECK_EVERY {
            since = 0;
            if cancel.is_stopped() {
                return Err(cancel::interrupted());
            }
        }
    }
    best.done(count, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::index_with;

    /// A word's own loop runs on once the token stops, and gives nothing.
    #[test]
    fn a_stopped_word_is_no_short_answer() {
        for docs in [100, 3 * u64::from(CHECK_EVERY)] {
            let (index, _) = index_with(docs, 1);
            let compiled = index.query(&crate::parse("common").unwrap(), 0);
            assert!(compiled.query.as_ref().is::<TermQuery>());
            let searcher = index.searcher();
            let scoring = EnableScoring::enabled_from_searcher(&searcher);
            let weight = compiled.query.weight(scoring).unwrap();
            let reader = searcher.segment_reader(0);
            let run = |cancel: &CancelToken| {
                let best = Best::new(0, 5, None);
                scan(
                    weight.as_ref(),
                    reader,
                    &compiled,
                    0..reader.max_doc(),
                    best,
                    cancel,
                )
            };
            let cancel = CancelToken::new();
            let (top, n) = run(&cancel).unwrap();
            assert_eq!(top.len(), 5);
            assert!(n > 5 && n as u64 <= docs, "{n} of {docs}");
            cancel.cancel();
            assert!(run(&cancel).is_err());
        }
    }
}
