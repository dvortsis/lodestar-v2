//! The relevance pass: every match visited once, the best kept by phase-1
//! score and all of them counted. A lease's first page takes both from one
//! pass; its later pages use only the best (each starts at another bound).
//!
//! Merged segments are uneven, and at 10 million torrents a few hold nearly
//! all: whole, they'd keep some of the index's threads waiting for the
//! rest. So big ones are cut into document ranges the threads share, for the
//! queries where that changes nothing else ([`Pieces::of`]).

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Range;

use tantivy::query::{EnableScoring, Weight};
use tantivy::{DocAddress, DocId, Score, Searcher, SegmentOrdinal, SegmentReader};

use super::{ByRank, Scored};
use crate::cancel::{self, CHECK_EVERY, CancelToken};
use crate::filter::{self, CHECK_BLOCK, Checks};
use crate::index::{Compiled, Result};
use crate::query::{Node, TextField};
use crate::seek_guard::Within;
use crate::tokenizer::{self, TokKind};
use crate::{prefix, recovery};

/// How a query's relevance scan cuts a segment ([`Pieces::of`]): the
/// documents a piece covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pieces(u32);

impl Pieces {
    /// Each segment as it is.
    pub(crate) const WHOLE: Pieces = Pieces(u32::MAX);

    /// Pieces of `docs` documents when `node` is one phrase, or words whose
    /// matches the scan checks against columns (`checked`), beside clauses
    /// that are cheap to start partway into a segment; else whole segments.
    /// The phrase, or the first word, keeps the scan of a piece inside it
    /// ([`Within`]).
    ///
    /// Words without a check gain nothing from it: their postings are read
    /// about as fast as memory gives them, and staying inside a piece costs
    /// a step a document.
    ///
    /// Two things keep other queries whole:
    /// - A prefix, fuzzy, file or `/…/` clause finds all its matches in a
    ///   segment before the first one is read, so every piece would repeat
    ///   it.
    /// - A match's score must not depend on where the scan started. Tantivy
    ///   adds a union's scores in an order that changes as its terms run
    ///   out, and `f32` addition rounds by order. A phrase, a word written
    ///   at most two ways ([`one_or_two_ways`]) and constants have no such
    ///   union of three or more. A conjunction adds its clauses' scores
    ///   cheapest first, by what they cost in the whole segment.
    pub(crate) fn of(node: &Node, docs: u32, checked: bool) -> Pieces {
        let (mut phrases, mut words) = (0, 0);
        let cheap = recovery::top_level(node).iter().all(|n| match n {
            Node::Phrase { .. } => {
                phrases += 1;
                true
            }
            Node::Word {
                field: TextField::Any,
                word,
            } => {
                words += 1;
                one_or_two_ways(word)
            }
            n => starts_anywhere(n),
        });
        match (cheap, phrases, words) {
            (true, 1, 0) => Pieces(docs.max(1)),
            (true, 0, 1..) if checked => Pieces(docs.max(1)),
            _ => Pieces::WHOLE,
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

/// Whether a word matches in at most two ways: its parts together, and at
/// most one joined form of them.
fn one_or_two_ways(word: &str) -> bool {
    let joined = tokenizer::tokenize(word)
        .iter()
        .filter(|t| t.kind == TokKind::Compound)
        .count();
    joined <= 1
}

/// Whether a clause beside the phrase or the words is plain postings or a
/// column, and adds at most two scores together.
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
    let mut scorer = {
        let _within = Within::on_this_thread(range.clone(), cancel);
        prefix::scorer(weight, reader, cancel)?
    };
    if scorer.doc() < range.start {
        scorer.seek(range.start);
    }
    let is_alive = |doc| alive.is_none_or(|a| a.is_alive(doc));
    let (mut count, mut since) = (0, 0);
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
    // A phrase ends early once the token stops ([`Within`]).
    if cancel.is_stopped() {
        return Err(cancel::interrupted());
    }
    Ok((best.heap.into_iter().map(|r| r.0.0).collect(), count))
}
