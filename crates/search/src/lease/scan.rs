//! The relevance pass: every match visited once, the best kept by phase-1
//! score and all of them counted. A lease's first page takes both from one
//! pass; its later pages use only the best (each starts at another bound).
//!
//! A segment is one task for the index's threads, except under a query
//! that is a single phrase and cheap clauses ([`piece_of`]). A phrase reads
//! word positions, which costs most of its time, and merged segments are
//! uneven, so its big ones are cut into document ranges the threads share.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Range;

use tantivy::query::{EnableScoring, Weight};
use tantivy::{DocAddress, DocId, Score, Searcher, SegmentOrdinal, SegmentReader};

use super::{ByRank, Scored};
use crate::cancel::{self, CHECK_EVERY, CancelToken};
use crate::index::{Compiled, Result};
use crate::query::Node;
use crate::seek_guard::Within;
use crate::{filter, prefix, recovery};

/// Documents a piece of `node`'s relevance scan covers: `piece` when it's
/// one phrase beside clauses that are cheap to start partway into a
/// segment, else a whole segment.
///
/// Two things keep other queries whole:
/// - A prefix, fuzzy, file or `/…/` clause finds all its matches in a
///   segment before the first one is read, so every piece would repeat it.
/// - A match's score must not depend on where the scan started. Tantivy
///   adds a union's scores in an order that changes as its terms run out,
///   and `f32` addition rounds by order. One phrase and constants have no
///   such union of three or more.
pub(super) fn piece_of(node: &Node, piece: u32) -> u32 {
    let mut phrases = 0;
    let cheap = recovery::top_level(node).iter().all(|n| match n {
        Node::Phrase { .. } => {
            phrases += 1;
            phrases == 1
        }
        n => starts_anywhere(n),
    });
    if cheap && phrases == 1 {
        piece.max(1)
    } else {
        u32::MAX
    }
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
/// scanned in pieces of `piece` documents.
pub(super) fn score_top(
    searcher: &Searcher,
    compiled: &Compiled,
    after: Option<Scored>,
    k: usize,
    piece: u32,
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
        let max = reader.max_doc();
        (0..max.div_ceil(piece).max(1)).map(move |i| {
            let from = i.saturating_mul(piece);
            (
                ord as SegmentOrdinal,
                from..from.saturating_add(piece).min(max),
            )
        })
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

/// The best matches of one piece so far.
struct Best {
    seg: SegmentOrdinal,
    k: usize,
    after: Option<Scored>,
    /// The best `k`, worst on top.
    heap: BinaryHeap<Reverse<ByRank>>,
}

impl Best {
    fn new(seg: SegmentOrdinal, k: usize, after: Option<Scored>) -> Best {
        Best {
            seg,
            k,
            after,
            heap: BinaryHeap::with_capacity(k.min(4096) + 1),
        }
    }

    fn offer(&mut self, doc: DocId, score: Score) {
        let e = Scored {
            score,
            addr: DocAddress::new(self.seg, doc),
        };
        if self.after.is_some_and(|a| !a.before(&e)) {
            return;
        }
        if self.heap.len() < self.k {
            self.heap.push(Reverse(ByRank(e)));
        } else if self.heap.peek().is_some_and(|w| e.before(&w.0.0)) {
            self.heap.pop();
            self.heap.push(Reverse(ByRank(e)));
        }
    }
}

/// Tantivy's collecting loop over the documents of `range`, with the range
/// checks before scoring and the token checked as it goes.
fn scan(
    weight: &dyn Weight,
    reader: &SegmentReader,
    compiled: &Compiled,
    range: Range<DocId>,
    mut best: Best,
    cancel: &CancelToken,
) -> tantivy::Result<(Vec<Scored>, usize)> {
    let checks = filter::checks(&compiled.filters, reader, compiled.hot.as_ref())?;
    let alive = reader.alive_bitset();
    let mut scorer = {
        let _within = Within::on_this_thread(range.clone(), cancel);
        prefix::scorer(weight, reader, cancel)?
    };
    if scorer.doc() < range.start {
        scorer.seek(range.start);
    }
    let (mut count, mut since) = (0, 0);
    let mut doc = scorer.doc();
    while doc < range.end {
        if alive.is_none_or(|a| a.is_alive(doc)) && checks.iter().all(|c| c.passes(doc)) {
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
    // A phrase ends early once the token stops ([`Within`]).
    if cancel.is_stopped() {
        return Err(cancel::interrupted());
    }
    Ok((best.heap.into_iter().map(|r| r.0.0).collect(), count))
}
