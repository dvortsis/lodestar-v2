//! Searcher leases (architecture §8, "Stable pagination"): a lease pins
//! one index snapshot (a Tantivy `Searcher`) with the compiled query and
//! sort, so every page a cursor reads comes from the same documents.
//! Near-real-time commits and an index swap (`rebuild.rs`) then can't
//! cause a duplicate or a gap while someone scrolls.
//!
//! A lease holds the index it was taken from (an `Arc`), the searcher,
//! the compiled query and the count: nothing per hit once its first page
//! is read. Until then it also keeps the best matches it met while
//! counting ([`FirstRead`]), so counting and the first page are one pass.
//! A query with
//! `/…/` clauses also holds each clause's verified matches, and nothing
//! else of them: the lease verifies its whole snapshot when it's taken
//! and drops the verifiers, so every page reads the same matches and
//! none verifies again (RX-1, S8-10). [`Leases`] keeps them under random
//! ids for [`LeaseConfig::ttl`] from their last use, bounded in number
//! overall and per client, and in the regex matches they hold
//! ([`LeaseConfig::max_regex_bytes`], each client at most a quarter of
//! it), the least recently used going first. A retired index stays open
//! (and on disk) until its last lease is gone.

use std::cmp::{Ordering as Cmp, Reverse};
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lodestar_store::{Col as HotCol, HotColumns, NEVER};
use tantivy::query::EnableScoring;
use tantivy::{COLLECT_BLOCK_BUFFER_LEN, DocAddress, DocSet, Score, Searcher, SegmentReader};

use crate::cancel::{self, CHECK_EVERY, CancelToken};
use crate::count::{self, Total};
use crate::cursor::{LeaseId, Mark, Position, StepId};
use crate::filter;
use crate::index::{
    self, Compiled, Error, Hit, RERANK_WINDOW, Result, STEM_FALLBACK_BELOW, ScoreParts,
    SearchIndex, Sort,
};
use crate::prefix;
use crate::query::Node;
use crate::seek_guard::Within;
use crate::sorted::{self, By, Order};

mod scan;

use scan::score_top;

/// What a lease is read for first, which decides how it counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstRead {
    /// A page: these hits, from the top. Finding them visits every match,
    /// so that pass counts them too, and the count is exact. The lease
    /// keeps what the page needs until it's read (12 bytes a candidate in
    /// relevance order, 24 in a field's: 2.4 KB for a relevance page of up
    /// to 200 hits, 1.2 KB for 50 hits by a field), and a
    /// page of more hits than asked for here scans again.
    Page { offset: usize, limit: usize },
    /// Only the count, by the rules of `count.rs`: sampled, then exact
    /// up to twice [`count::EXACT_UP_TO`], else the estimate. For facets
    /// and other callers that read no page, or not right away.
    Count,
}

impl FirstRead {
    /// Enough for a page of up to 100 hits.
    const USUAL: FirstRead = FirstRead::Page {
        offset: 0,
        limit: 100,
    };
}

/// The best matches in a lease's order, found while it counted them:
/// `k` of them, or fewer when fewer match.
#[derive(Debug)]
enum First {
    Scored { k: usize, top: Vec<Scored> },
    Field { k: usize, top: Vec<sorted::Rank> },
}

/// How long an exact count on demand may run before the estimate stands.
pub const EXACT_BUDGET: Duration = Duration::from_secs(5);

/// A pinned snapshot of one search, for paging through it.
pub struct Lease {
    index: Arc<SearchIndex>,
    searcher: Searcher,
    /// The query it was taken for, as given.
    node: Node,
    compiled: Compiled,
    stemmed: bool,
    sort: Sort,
    total: Mutex<Total>,
    /// The groups count once collapse-by-group computed it (GS-3).
    groups: Mutex<Option<Total>>,
    /// What the first page needs, until any page is read ([`FirstRead`]).
    first: Mutex<Option<First>>,
    /// Documents a piece of a relevance scan covers ([`scan::piece_of`]).
    /// One value for every page, so a match's score is summed the same
    /// way on each of them.
    piece: u32,
    /// The time relative dates were resolved against.
    now: i64,
    /// The offset `time:` clauses were resolved in (seconds east of UTC).
    utc_offset: i32,
    /// What its `/…/` clauses keep ([`crate::regex_verify::retained_bytes`]).
    regex_bytes: usize,
    /// The search's regex deadline, when it has a `/…/` clause: later
    /// passes over the lease spend what's left of it
    /// ([`Lease::regex_token`]).
    regex_deadline: Option<Instant>,
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease")
            .field("sort", &self.sort)
            .field("stemmed", &self.stemmed)
            .field("total", &self.total())
            .finish_non_exhaustive()
    }
}

/// Where a page starts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Start {
    /// This many hits in (the first pages, and offset paging).
    Offset(usize),
    /// After a cursor's position.
    After(Position),
}

/// One page, and where the next one starts (`None`: this was the last).
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub hits: Vec<Hit>,
    pub next: Option<Position>,
    /// Each hit's score breakdown, when the order is relevance with a
    /// second phase (§8 `explain`); empty otherwise.
    pub explain: Vec<ScoreParts>,
}

/// How a lease's results are ordered.
#[derive(Debug, Clone, Copy)]
enum Mode {
    /// Phase-1 score only (a query with nothing to re-rank).
    Plain,
    /// Phase-1 windows re-ranked with the name boosts and, with hot
    /// columns, the swarm and freshness priors (§8).
    TwoPhase,
    Field(Order),
}

/// The order `sort` gives `compiled`'s matches.
fn mode_of(sort: Sort, compiled: &Compiled) -> Mode {
    let (by, desc) = match sort {
        Sort::Relevance => {
            return if compiled.boosts.is_some() || compiled.hot.is_some() {
                Mode::TwoPhase
            } else {
                Mode::Plain
            };
        }
        Sort::Seeders { desc } => (By::Hot(HotCol::Seeders), desc),
        Sort::Leechers { desc } => (By::Hot(HotCol::Leechers), desc),
        Sort::Trackers { desc } => (By::Hot(HotCol::Trackers), desc),
        Sort::Seen { desc } => (By::Hot(HotCol::LastSeen), desc),
        Sort::Discovered { desc } | Sort::Size { desc } | Sort::Files { desc } => {
            let (field, signed) = index::sort_field(sort).expect("a field sort");
            (By::Fast { field, signed }, desc)
        }
    };
    Mode::Field(Order { by, desc })
}

/// How many of the best matches a page of `limit` hits from `offset`
/// reads in `mode`: one more than it shows, or than the windows it's
/// re-ranked in hold, which says whether another page follows.
fn candidates(mode: Mode, offset: usize, limit: usize) -> usize {
    match mode {
        Mode::Plain | Mode::Field(_) => offset + limit + 1,
        Mode::TwoPhase => ((offset + limit - 1) / RERANK_WINDOW + 1) * RERANK_WINDOW + 1,
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Lease {
    /// [`Lease::new_at`] with times of day in UTC, for a first page of up
    /// to 100 hits.
    pub fn new(
        index: Arc<SearchIndex>,
        node: &Node,
        now: i64,
        sort: Sort,
        cancel: &CancelToken,
    ) -> Result<Lease> {
        Lease::new_at(index, node, now, 0, sort, FirstRead::USUAL, cancel)
    }

    /// Takes `index`'s current snapshot and compiles `node` for it
    /// (`now` resolves relative dates, once for every page, and
    /// `utc_offset`, seconds east of UTC, times of day). The stem
    /// fallback (§8) is decided here by the count, so every page takes
    /// the same branch; a sort on a field the index lacks becomes
    /// relevance. `first` says what it's read for first: with a page, one
    /// pass finds that page's candidates and counts every match.
    ///
    /// Swarm values (§7) aren't pinned: hot sorts and priors read them as
    /// each page is served (a hot sort's first page as the lease is taken),
    /// so a torrent scraped between two pages can move across the cursor.
    pub fn new_at(
        index: Arc<SearchIndex>,
        node: &Node,
        now: i64,
        utc_offset: i32,
        sort: Sort,
        first: FirstRead,
        cancel: &CancelToken,
    ) -> Result<Lease> {
        let searcher = index.searcher();
        let sort = if index.sort_available(sort) {
            sort
        } else {
            Sort::Relevance
        };
        let piece = scan::piece_of(node, index.sort_piece());
        let read = |compiled: &Compiled| -> Result<(Total, Option<First>)> {
            match first {
                FirstRead::Count => Ok((count::total(&searcher, compiled, cancel)?, None)),
                FirstRead::Page { offset, limit } => {
                    let mode = mode_of(sort, compiled);
                    let k = candidates(mode, offset, limit.max(1));
                    let (first, value) = match mode {
                        Mode::Plain | Mode::TwoPhase => {
                            let (top, n) = score_top(&searcher, compiled, None, k, piece, cancel)?;
                            (First::Scored { k, top }, n)
                        }
                        Mode::Field(order) => {
                            let (top, n) = sorted::search_cancellable(
                                &searcher,
                                index.segment_cache(),
                                compiled,
                                order,
                                0..k,
                                index.sort_piece(),
                                cancel,
                            )?;
                            (First::Field { k, top }, n)
                        }
                    };
                    let total = Total {
                        value,
                        approx: false,
                    };
                    Ok((total, Some(first)))
                }
            }
        };
        // Compiled for this snapshot: a field completed after it isn't
        // read from it (X-search-files-5).
        let at = Some(searcher.generation().generation_id());
        // A `/…/` clause verifies the whole snapshot now, under this
        // request's token, so every later page reads the same matches.
        let exact = index.compile_at(node, now, utc_offset, false, cancel, at)?;
        crate::regex_verify::seal(exact.query.as_ref(), &searcher, cancel)?;
        let (mut total, mut top) = read(&exact)?;
        let (mut compiled, mut stemmed) = (exact, false);
        if total.value < STEM_FALLBACK_BELOW && crate::compile::has_stem_alternative(node) {
            // Its `/…/` clauses are the exact pass's, already verified: a
            // wide pass that ran out of budget could otherwise replace a
            // complete answer with a partial one that happens to count
            // more, and nothing verifies twice.
            let shared = crate::regex_verify::Shared::of(compiled.query.as_ref());
            let how = index::How {
                regex: Some(&shared),
                hashes: Some(&compiled.hashes),
                ..index::How::default()
            };
            let wide = index.compile_shared(node, now, utc_offset, true, cancel, at, how)?;
            crate::regex_verify::seal(wide.query.as_ref(), &searcher, cancel)?;
            let (wider, wide_top) = read(&wide)?;
            if wider.value > total.value {
                (compiled, stemmed, total, top) = (wide, true, wider, wide_top);
            }
        }
        // Nothing found, and recovery will count the query without each
        // top-level clause: its `/…/` clauses verify what the clauses
        // beside them left out too, under this search's own budget, so
        // recovery's counts reuse them as they are and spend none of
        // their own (X-regex-lazy-verify; as every search did before).
        if total.value == 0
            && crate::recovery::top_level(node).len() >= 2
            && node.has_regex()
            && !crate::regex_verify::stopped(&compiled)
        {
            crate::regex_verify::widen(compiled.query.as_ref(), &searcher, cancel)?;
        }
        // Only the verified matches stay (S8-10).
        crate::regex_verify::release(compiled.query.as_ref());
        // And no file clause's document sets: the next pass finds them
        // again, from the budgeted document cache when it kept them
        // (X-search-load-10m).
        compiled.release_joins();
        let regex_bytes = crate::regex_verify::retained_bytes(compiled.query.as_ref());
        // The one `compile_at` started.
        let regex_deadline = node
            .has_regex()
            .then(|| cancel.regex_deadline(crate::regex_verify::budget()));
        Ok(Lease {
            index,
            searcher,
            node: node.clone(),
            compiled,
            stemmed,
            sort,
            total: Mutex::new(total),
            groups: Mutex::new(None),
            first: Mutex::new(top),
            piece,
            now,
            utc_offset,
            regex_bytes,
            regex_deadline,
        })
    }

    /// A lease over `index`'s current snapshot that runs `compiled` as is
    /// (tests: slow or tripwire queries).
    #[cfg(test)]
    pub(crate) fn raw(index: Arc<SearchIndex>, compiled: Compiled, total: Total) -> Lease {
        Lease {
            searcher: index.searcher(),
            index,
            node: crate::Node::All,
            compiled,
            stemmed: false,
            sort: Sort::Relevance,
            total: Mutex::new(total),
            groups: Mutex::new(None),
            first: Mutex::new(None),
            piece: u32::MAX,
            now: 0,
            utc_offset: 0,
            regex_bytes: 0,
            regex_deadline: None,
        }
    }

    /// The snapshot, for facets over the same documents (`facets.rs`).
    pub(crate) fn searcher(&self) -> &Searcher {
        &self.searcher
    }

    pub(crate) fn compiled(&self) -> &Compiled {
        &self.compiled
    }

    /// What the lease's `/…/` clauses keep alive: their verified matches
    /// (a sorted id list or a bitset per segment, whichever is smaller)
    /// and a fixed overhead each. Zero without one. [`Leases`] charges
    /// it against [`LeaseConfig::max_regex_bytes`].
    pub fn regex_bytes(&self) -> usize {
        self.regex_bytes
    }

    /// `cancel` for a pass over this lease that compiles its own `/…/`
    /// clauses (facet variants, recovery counts): it spends what's left
    /// of the search's regex budget, never a fresh one, whichever
    /// request asks (S8-11).
    pub(crate) fn regex_token(&self, cancel: &CancelToken) -> CancelToken {
        match self.regex_deadline {
            Some(d) => cancel.regex_scope_until(d),
            None => cancel.clone(),
        }
    }

    /// Whether a `/…/` clause stopped before verifying the snapshot: every
    /// page is then what was verified in time, the same set the count
    /// counted ([`crate::regex_verify::stopped`]).
    pub fn regex_stopped(&self) -> bool {
        crate::regex_verify::stopped(&self.compiled)
    }

    /// The query this lease was taken for.
    pub fn node(&self) -> &Node {
        &self.node
    }

    /// The time the query's relative dates resolved against: facets
    /// compile their variants of it at the same instant.
    pub fn now(&self) -> i64 {
        self.now
    }

    /// The offset (seconds east of UTC) `time:` clauses resolved in:
    /// facets compile their variants in it too.
    pub fn utc_offset(&self) -> i32 {
        self.utc_offset
    }

    /// The index the snapshot belongs to (for matched files).
    pub fn index(&self) -> &Arc<SearchIndex> {
        &self.index
    }

    /// The sort in effect.
    pub fn sort(&self) -> Sort {
        self.sort
    }

    pub fn stemmed(&self) -> bool {
        self.stemmed
    }

    /// The count: exact when the lease was taken for a page
    /// ([`FirstRead`]) or an exact count was asked for, else exact up to
    /// [`count::EXACT_UP_TO`] and estimated above it.
    pub fn total(&self) -> Total {
        *lock(&self.total)
    }

    /// Whether this many matches would only ever be estimated by a count
    /// alone (`count.rs`), though the lease may know their number from its
    /// first page: another walk over all of them (a groups count) is as
    /// long as it ever was, so it stays an estimate unless asked for.
    pub(crate) fn many(&self) -> bool {
        self.total().value > 2 * count::EXACT_UP_TO
            && self
                .searcher
                .segment_readers()
                .iter()
                .any(|r| r.max_doc() > count::SAMPLE_ABOVE)
    }

    /// The groups count kept for later pages (`collapse.rs`).
    pub(crate) fn kept_groups(&self) -> Option<Total> {
        *lock(&self.groups)
    }

    pub(crate) fn keep_groups(&self, t: Total) {
        *lock(&self.groups) = Some(t);
    }

    /// Counts every match, under `cancel` and [`EXACT_BUDGET`], and keeps
    /// the result for later pages. Out of time, the estimate stands.
    pub fn exact_total(&self, cancel: &CancelToken) -> Result<Total> {
        self.exact_total_within(cancel, EXACT_BUDGET)
    }

    pub(crate) fn exact_total_within(
        &self,
        cancel: &CancelToken,
        budget: Duration,
    ) -> Result<Total> {
        let now = self.total();
        if !now.approx {
            return Ok(now);
        }
        let _pass = self.compiled.pass();
        match count::exact(&self.searcher, &self.compiled, &cancel.with_budget(budget)) {
            Ok(value) => {
                let t = Total {
                    value,
                    approx: false,
                };
                *lock(&self.total) = t;
                Ok(t)
            }
            Err(Error::OutOfTime) => Ok(now),
            Err(e) => Err(e),
        }
    }

    /// The sampled estimate alone, as an index too large to count would
    /// show it, for checking its error (the search bench).
    pub fn sampled_estimate(&self, cancel: &CancelToken) -> Result<Total> {
        let _pass = self.compiled.pass();
        count::estimate_with(&self.searcher, &self.compiled, cancel, count::SAMPLE_ABOVE)
    }

    fn mode(&self) -> Mode {
        mode_of(self.sort, &self.compiled)
    }

    /// Whether `p` is a position in this lease's order: a cursor's
    /// kind matches its lease's sort unless it was forged.
    pub fn fits(&self, p: &Position) -> bool {
        matches!(
            (self.mode(), p),
            (Mode::Plain, Position::Score { .. })
                | (Mode::TwoPhase, Position::Window { .. })
                | (Mode::Field(_), Position::Field { .. })
        )
    }

    /// Up to `limit` hits from `start`, and the position after them.
    pub fn page(&self, start: Start, limit: usize, cancel: &CancelToken) -> Result<Page> {
        Ok(self.page_at(start, limit, cancel)?.0)
    }

    /// [`Lease::page`], with each hit's address (`explain.rs`).
    pub(crate) fn page_at(
        &self,
        start: Start,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<(Page, Vec<DocAddress>)> {
        let (page, addrs, _) = self.page_ranked(start, limit, cancel)?;
        Ok((page, addrs))
    }

    /// [`Lease::page_at`], with each hit's own position: a cursor at it
    /// resumes right after that hit (collapse-by-group, GS-3, stops a
    /// page partway through what it read).
    pub(crate) fn page_ranked(
        &self,
        start: Start,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<(Page, Vec<DocAddress>, Vec<Position>)> {
        // A page's file-clause sets go with it (X-search-load-10m).
        let _pass = self.compiled.pass();
        cancel.check()?;
        let limit = limit.max(1);
        let s = &self.searcher;
        // Found by the pass that counted, for the first page read. Later
        // ones scan the snapshot again, so nothing is kept for them.
        let first = lock(&self.first).take();
        let mut explain = Vec::new();
        let mut positions = Vec::new();
        let (ranked, next) = match (self.mode(), start) {
            (Mode::Plain, Start::Offset(o)) => {
                let top = self.best(first, o + limit + 1, cancel)?;
                cut_scored(top.into_iter().skip(o).collect(), limit)
            }
            (Mode::Plain, Start::After(Position::Score { score, addr })) => {
                let after = Scored { score, addr };
                cut_scored(self.score_top(Some(after), limit + 1, cancel)?, limit)
            }
            (Mode::TwoPhase, Start::Offset(o)) => {
                let (ranked, parts, next) =
                    self.windows_from_offset(o, limit, first, &mut positions, cancel)?;
                explain = parts;
                (ranked, next)
            }
            (Mode::TwoPhase, Start::After(Position::Window { start, last })) => {
                let start = start.map(|(score, addr)| Scored { score, addr });
                let last = last.map(|(score, addr)| Scored { score, addr });
                let (ranked, parts, next) = self.windows(
                    Windows::Live,
                    start,
                    From::After(last),
                    limit,
                    &mut positions,
                    cancel,
                )?;
                explain = parts;
                (ranked, next)
            }
            (Mode::Field(order), Start::Offset(o)) => {
                let need = o + limit + 1;
                let top = match first {
                    Some(First::Field { k, mut top }) if k >= need => {
                        top.truncate(need);
                        top.drain(..o.min(top.len()));
                        top
                    }
                    _ => {
                        let cache = self.index.segment_cache();
                        let piece = self.index.sort_piece();
                        let page = o..need;
                        sorted::search_cancellable(
                            s,
                            cache,
                            &self.compiled,
                            order,
                            page,
                            piece,
                            cancel,
                        )?
                        .0
                    }
                };
                // The next page starts after the value this one was ranked
                // by, read again it could have moved past other hits.
                let ranks: Vec<FieldRank> = top.iter().map(FieldRank::of).collect();
                positions = field_positions(&ranks, limit);
                cut_field(ranks, limit)
            }
            (Mode::Field(order), Start::After(Position::Field { present, key, addr })) => {
                let after = FieldRank { present, key, addr };
                let top = field_top(s, &self.compiled, order, Some(after), limit + 1, cancel)?;
                positions = field_positions(&top, limit);
                cut_field(top, limit)
            }
            _ => return Err(Error::Corrupt("the cursor doesn't fit its lease")),
        };
        let addrs: Vec<DocAddress> = ranked.iter().map(|r| r.addr).collect();
        // Two-phase and field pages named their positions as they went
        // (from the ranks they served by); phase-1 ones are the hit.
        if let Mode::Plain = self.mode() {
            positions = ranked
                .iter()
                .map(|r| Position::Score {
                    score: r.score,
                    addr: r.addr,
                })
                .collect();
        }
        debug_assert_eq!(positions.len(), addrs.len());
        let page = Page {
            hits: hits(s, &ranked)?,
            next,
            explain,
        };
        Ok((page, addrs, positions))
    }

    /// For each of `addrs` (matches of this lease's query), whether it
    /// ranks at or before `p` in this lease's order: whether a page that
    /// ended at `p` has already passed it (collapse-by-group, GS-3, asks
    /// this of a group's members to tell whether the group was served).
    /// Checks `cancel` between segments and every
    /// [`CHECK_EVERY`] documents.
    /// `bound` keeps the two-phase window bound for `p` once found, so a
    /// page asks for it once, however many batches it checks.
    pub(crate) fn ranks_at_or_before(
        &self,
        addrs: &[DocAddress],
        p: &Position,
        bound: &mut WindowBound,
        cancel: &CancelToken,
    ) -> Result<Vec<bool>> {
        if addrs.is_empty() {
            return Ok(Vec::new());
        }
        cancel.check()?;
        if !self.fits(p) {
            return Err(Error::Corrupt("the cursor doesn't fit its lease"));
        }
        match (self.mode(), *p) {
            (Mode::Field(order), Position::Field { present, key, addr }) => {
                let at = FieldRank { present, key, addr };
                Ok(field_ranks(&self.searcher, &self.compiled, order, addrs)?
                    .into_iter()
                    .map(|r| r >= at)
                    .collect())
            }
            (Mode::Plain, Position::Score { score, addr }) => {
                let at = Scored { score, addr };
                let scored = self.phase1_scores(addrs, cancel)?;
                // By address too: a score recomputed by seeking can differ
                // from the one ranked by a rounding step (a union sums in
                // another order), and the cursor's own row was served.
                Ok(scored
                    .iter()
                    .map(|m| !at.before(m) || m.addr == at.addr)
                    .collect())
            }
            (Mode::TwoPhase, Position::Window { start, last }) => {
                let start = start.map(|(score, addr)| Scored { score, addr });
                let last = last.map(|(score, addr)| Scored { score, addr });
                let scored = self.phase1_scores(addrs, cancel)?;
                let bound = match bound.0 {
                    Some(b) => b,
                    None => {
                        let b = self.window_bound(start, cancel)?;
                        bound.0 = Some(b);
                        b
                    }
                };
                let mut out = vec![false; addrs.len()];
                let mut inside = Vec::new();
                for (i, m) in scored.iter().enumerate() {
                    // The bounds' own documents by address too (see Plain).
                    if start.is_some_and(|s| !s.before(m) || s.addr == m.addr) {
                        // An earlier window: all served.
                        out[i] = true;
                    } else if bound.is_some_and(|b| !b.before(m) || b.addr == m.addr) {
                        // This window, which the page served down to `last`.
                        inside.push(i);
                    }
                }
                if let (Some(last), false) = (last, inside.is_empty()) {
                    let priors = self.index.priors(self.compiled.now);
                    let reranked = index::rerank(
                        &self.searcher,
                        self.compiled.boosts.as_deref(),
                        priors.as_ref(),
                        inside
                            .iter()
                            .map(|&i| (scored[i].score, scored[i].addr))
                            .collect(),
                    )?;
                    let at: HashMap<DocAddress, usize> =
                        inside.iter().map(|&i| (addrs[i], i)).collect();
                    for (addr, parts) in reranked {
                        let m = Scored {
                            score: parts.score,
                            addr,
                        };
                        // Served down to and including `last` (by address:
                        // its priors may have moved since).
                        if (m.before(&last) || addr == last.addr)
                            && let Some(&i) = at.get(&addr)
                        {
                            out[i] = true;
                        }
                    }
                }
                Ok(out)
            }
            _ => Err(Error::Corrupt("the cursor doesn't fit its lease")),
        }
    }

    /// The last phase-1 candidate of the two-phase window after `start`:
    /// the window's lower bound (`None`: no window there).
    fn window_bound(&self, start: Option<Scored>, cancel: &CancelToken) -> Result<Option<Scored>> {
        Ok(self
            .score_top(start, RERANK_WINDOW, cancel)?
            .last()
            .copied())
    }

    /// The best `k` matches by phase-1 score that rank after `after`,
    /// best first.
    fn score_top(
        &self,
        after: Option<Scored>,
        k: usize,
        cancel: &CancelToken,
    ) -> Result<Vec<Scored>> {
        let (s, c) = (&self.searcher, &self.compiled);
        Ok(score_top(s, c, after, k, self.piece, cancel)?.0)
    }

    /// The best `k` matches by phase-1 score: from `first` when it holds
    /// that many, else by a scan.
    fn best(&self, first: Option<First>, k: usize, cancel: &CancelToken) -> Result<Vec<Scored>> {
        match first {
            Some(First::Scored { k: held, mut top }) if held >= k => {
                top.truncate(k);
                Ok(top)
            }
            _ => self.score_top(None, k, cancel),
        }
    }

    /// Each of `addrs`' phase-1 score under this lease's query, as
    /// [`score_top`] scores it (0 for a document it doesn't match).
    fn phase1_scores(&self, addrs: &[DocAddress], cancel: &CancelToken) -> Result<Vec<Scored>> {
        let weight = self
            .compiled
            .query
            .weight(EnableScoring::enabled_from_searcher(&self.searcher))?;
        let mut order: Vec<usize> = (0..addrs.len()).collect();
        order.sort_unstable_by_key(|&i| addrs[i]);
        let mut out: Vec<Scored> = addrs
            .iter()
            .map(|&addr| Scored { score: 0.0, addr })
            .collect();
        let mut i = 0;
        let mut since = 0u32;
        while i < order.len() {
            cancel.check()?;
            let seg = addrs[order[i]].segment_ord;
            let reader = self.searcher.segment_reader(seg);
            let mut scorer = prefix::scorer(weight.as_ref(), reader, cancel)
                .map_err(|e| cancel::stopped_or(cancel, e))?;
            while let Some(&j) = order.get(i).filter(|&&j| addrs[j].segment_ord == seg) {
                let doc = addrs[j].doc_id;
                if scorer.doc() < doc {
                    scorer.seek(doc);
                }
                if scorer.doc() == doc {
                    out[j].score = scorer.score();
                }
                i += 1;
                since += 1;
                if since >= CHECK_EVERY {
                    since = 0;
                    cancel.check()?;
                }
            }
        }
        Ok(out)
    }

    /// The windows covering hits `o..o + limit`, from one phase-1 pass
    /// (the one that counted, when `first` holds enough of it).
    fn windows_from_offset(
        &self,
        o: usize,
        limit: usize,
        first: Option<First>,
        positions: &mut Vec<Position>,
        cancel: &CancelToken,
    ) -> Result<Windowed> {
        let w = RERANK_WINDOW;
        let at = o / w;
        let cands = self.best(first, candidates(Mode::TwoPhase, o, limit), cancel)?;
        let start = at
            .checked_sub(1)
            .and_then(|p| cands.get(p * w + w - 1))
            .copied();
        let src = Windows::Fixed { cands, at };
        self.windows(src, start, From::Skip(o - at * w), limit, positions, cancel)
    }

    /// Serves `limit` hits window by window, from the window after the
    /// phase-1 bound `start`.
    fn windows(
        &self,
        mut src: Windows,
        mut start: Option<Scored>,
        mut from: From,
        limit: usize,
        positions: &mut Vec<Position>,
        cancel: &CancelToken,
    ) -> Result<Windowed> {
        let boosts = self.compiled.boosts.as_deref();
        let priors = self.index.priors(self.compiled.now);
        if boosts.is_none() && priors.is_none() {
            return Err(Error::Corrupt("a two-phase lease with nothing to re-rank"));
        }
        let mut out = Vec::with_capacity(limit);
        let mut parts = Vec::with_capacity(limit);
        loop {
            let (cands, more) = match &mut src {
                Windows::Fixed { cands, at } => {
                    let lo = (*at * RERANK_WINDOW).min(cands.len());
                    let hi = (lo + RERANK_WINDOW).min(cands.len());
                    *at += 1;
                    (cands[lo..hi].to_vec(), cands.len() > hi)
                }
                Windows::Live => {
                    let mut c = self.score_top(start, RERANK_WINDOW + 1, cancel)?;
                    let more = c.len() > RERANK_WINDOW;
                    c.truncate(RERANK_WINDOW);
                    (c, more)
                }
            };
            let Some(&bound) = cands.last() else {
                return Ok((out, parts, None));
            };
            cancel.check()?;
            let reranked = index::rerank(
                &self.searcher,
                boosts,
                priors.as_ref(),
                cands.iter().map(|c| (c.score, c.addr)).collect(),
            )?;
            let ranked: Vec<Scored> = reranked
                .iter()
                .map(|(addr, p)| Scored {
                    score: p.score,
                    addr: *addr,
                })
                .collect();
            let begin = match from {
                From::Skip(n) => n.min(ranked.len()),
                From::After(None) => 0,
                From::After(Some(last)) => ranked
                    .iter()
                    .position(|e| last.before(e))
                    .unwrap_or(ranked.len()),
            };
            for (i, e) in ranked.iter().enumerate().skip(begin) {
                out.push(*e);
                parts.push(reranked[i].1);
                positions.push(Position::Window {
                    start: start.map(Scored::pair),
                    last: Some(e.pair()),
                });
                if out.len() == limit {
                    let next = if i + 1 < ranked.len() {
                        Some(Position::Window {
                            start: start.map(Scored::pair),
                            last: Some(e.pair()),
                        })
                    } else if more {
                        Some(Position::Window {
                            start: Some(bound.pair()),
                            last: None,
                        })
                    } else {
                        None
                    };
                    return Ok((out, parts, next));
                }
            }
            if !more {
                return Ok((out, parts, None));
            }
            start = Some(bound);
            from = From::After(None);
        }
    }
}

/// The two-phase window bound of one cursor position, once found
/// ([`Lease::ranks_at_or_before`]); empty until then. Kept for one page
/// only: a page's position is fixed.
#[derive(Debug, Default)]
pub(crate) struct WindowBound(Option<Option<Scored>>);

/// A page of re-ranked hits, their score parts, and where the next starts.
type Windowed = (Vec<Scored>, Vec<ScoreParts>, Option<Position>);

/// Where in a window the page starts.
#[derive(Debug, Clone, Copy)]
enum From {
    /// After this many re-ranked hits.
    Skip(usize),
    /// After this re-ranked hit (`None`: from the top).
    After(Option<Scored>),
}

/// Where windows come from: already fetched (offset paging), or one
/// phase-1 pass each (cursors).
enum Windows {
    Fixed { cands: Vec<Scored>, at: usize },
    Live,
}

/// A hit in relevance order: higher scores first, then lower addresses.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Scored {
    score: Score,
    addr: DocAddress,
}

impl Scored {
    /// `Greater` when `self` ranks first.
    fn rank(&self, other: &Scored) -> Cmp {
        self.score
            .total_cmp(&other.score)
            .then_with(|| other.addr.cmp(&self.addr))
    }

    fn before(&self, other: &Scored) -> bool {
        self.rank(other) == Cmp::Greater
    }

    fn pair(self) -> (f32, DocAddress) {
        (self.score, self.addr)
    }
}

/// [`Scored`] ordered by rank, for heaps.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ByRank(Scored);

impl Eq for ByRank {}

impl PartialOrd for ByRank {
    fn partial_cmp(&self, other: &Self) -> Option<Cmp> {
        Some(self.cmp(other))
    }
}

impl Ord for ByRank {
    fn cmp(&self, other: &Self) -> Cmp {
        self.0.rank(&other.0)
    }
}

fn cut_scored(mut top: Vec<Scored>, limit: usize) -> (Vec<Scored>, Option<Position>) {
    if top.len() <= limit {
        return (top, None);
    }
    top.truncate(limit);
    let next = top.last().map(|s| Position::Score {
        score: s.score,
        addr: s.addr,
    });
    (top, next)
}

/// A hit in a fast-field order, as `sorted.rs` ranks it: documents with a
/// value first, then by the ordered key, then lower addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FieldRank {
    present: bool,
    key: u64,
    addr: DocAddress,
}

impl FieldRank {
    fn of(r: &sorted::Rank) -> FieldRank {
        FieldRank {
            present: r.present,
            key: r.value,
            addr: r.addr(),
        }
    }
}

impl PartialOrd for FieldRank {
    fn partial_cmp(&self, other: &Self) -> Option<Cmp> {
        Some(self.cmp(other))
    }
}

/// `Greater` ranks first.
impl Ord for FieldRank {
    fn cmp(&self, other: &Self) -> Cmp {
        (self.present, self.key)
            .cmp(&(other.present, other.key))
            .then_with(|| other.addr.cmp(&self.addr))
    }
}

/// Reads one segment's sort values the way `sorted::segment_top` does.
struct Values {
    col: Col,
    order: Order,
}

enum Col {
    I64(tantivy::columnar::Column<i64>),
    U64(tantivy::columnar::Column<u64>),
    /// The id column, read through the hot columns (`None`: no values).
    Hot(
        tantivy::columnar::Column<u64>,
        Option<Arc<HotColumns>>,
        HotCol,
    ),
}

impl Values {
    fn new(
        reader: &SegmentReader,
        order: Order,
        hot: Option<&Arc<HotColumns>>,
    ) -> tantivy::Result<Values> {
        let fast = reader.fast_fields();
        let col = match order.by {
            By::Fast {
                field,
                signed: true,
            } => Col::I64(fast.i64(field)?),
            By::Fast {
                field,
                signed: false,
            } => Col::U64(fast.u64(field)?),
            By::Hot(c) => Col::Hot(fast.u64("id")?, hot.cloned(), c),
        };
        Ok(Values { col, order })
    }

    fn rank(&self, addr: DocAddress) -> FieldRank {
        let v = match &self.col {
            Col::I64(c) => c.first(addr.doc_id).map(|v| v as u64),
            Col::U64(c) => c.first(addr.doc_id),
            Col::Hot(ids, hot, c) => hot.as_ref().and_then(|hot| {
                let v = hot.get(*c, ids.first(addr.doc_id)?);
                (v != NEVER).then_some(u64::from(v))
            }),
        };
        let signed = matches!(self.order.by, By::Fast { signed: true, .. });
        let mut key = v.map_or(0, |v| sorted::sortable(v, signed));
        if !self.order.desc {
            key = !key;
        }
        FieldRank {
            present: v.is_some(),
            key,
            addr,
        }
    }
}

fn field_ranks(
    searcher: &Searcher,
    compiled: &Compiled,
    order: Order,
    addrs: &[DocAddress],
) -> Result<Vec<FieldRank>> {
    let mut values: HashMap<u32, Values> = HashMap::new();
    let mut out = Vec::with_capacity(addrs.len());
    for &a in addrs {
        let v = match values.entry(a.segment_ord) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => e.insert(Values::new(
                searcher.segment_reader(a.segment_ord),
                order,
                compiled.hot.as_ref(),
            )?),
        };
        out.push(v.rank(a));
    }
    Ok(out)
}

/// The positions of the first `limit` of `ranks`.
fn field_positions(ranks: &[FieldRank], limit: usize) -> Vec<Position> {
    ranks
        .iter()
        .take(limit)
        .map(|r| Position::Field {
            present: r.present,
            key: r.key,
            addr: r.addr,
        })
        .collect()
}

fn cut_field(mut top: Vec<FieldRank>, limit: usize) -> (Vec<Scored>, Option<Position>) {
    let next = if top.len() > limit {
        top.truncate(limit);
        top.last().map(|r| Position::Field {
            present: r.present,
            key: r.key,
            addr: r.addr,
        })
    } else {
        None
    };
    let hits = top
        .into_iter()
        .map(|r| Scored {
            score: 0.0,
            addr: r.addr,
        })
        .collect();
    (hits, next)
}

/// The best `k` matches in `order` that rank after `after`, best first:
/// `sorted::search`'s order without its cache (each cursor page is a
/// different bound).
fn field_top(
    searcher: &Searcher,
    compiled: &Compiled,
    order: Order,
    after: Option<FieldRank>,
    k: usize,
    cancel: &CancelToken,
) -> Result<Vec<FieldRank>> {
    // The rebuild yields to this pass while it runs (X-rebuild-scale-cpu).
    let _running = crate::searching::SEARCHES.start();
    cancel.check()?;
    let weight = compiled
        .query
        .weight(EnableScoring::disabled_from_searcher(searcher))?;
    let segments = searcher.segment_readers().iter().enumerate();
    let tops = searcher.index().search_executor().map(
        |(ord, reader): (usize, &SegmentReader)| {
            if cancel.is_stopped() {
                return Err(cancel::interrupted());
            }
            let values = Values::new(reader, order, compiled.hot.as_ref())?;
            let checks = filter::checks(&compiled.filters, reader, compiled.hot.as_ref())?;
            let alive = reader.alive_bitset();
            let mut heap: BinaryHeap<Reverse<FieldRank>> = BinaryHeap::with_capacity(k + 1);
            let mut docs = {
                let _within = Within::on_this_thread(0..reader.max_doc(), cancel);
                prefix::scorer(weight.as_ref(), reader, cancel)?
            };
            let mut buf = [0; COLLECT_BLOCK_BUFFER_LEN];
            let mut since = 0;
            loop {
                let n = docs.fill_buffer(&mut buf);
                for &doc in &buf[..n] {
                    if alive.is_some_and(|a| !a.is_alive(doc))
                        || !checks.iter().all(|c| c.passes(doc))
                    {
                        continue;
                    }
                    let r = values.rank(DocAddress::new(ord as u32, doc));
                    if after.is_some_and(|a| r >= a) {
                        continue;
                    }
                    if heap.len() < k {
                        heap.push(Reverse(r));
                    } else if heap.peek().is_some_and(|w| r > w.0) {
                        heap.pop();
                        heap.push(Reverse(r));
                    }
                }
                since += n as u32;
                if since >= CHECK_EVERY {
                    since = 0;
                    if cancel.is_stopped() {
                        return Err(cancel::interrupted());
                    }
                }
                if n < buf.len() {
                    break;
                }
            }
            // A phrase ends early once the token stops ([`Within`]).
            if cancel.is_stopped() {
                return Err(cancel::interrupted());
            }
            Ok(heap.into_iter().map(|r| r.0).collect::<Vec<_>>())
        },
        segments,
    );
    let mut all: Vec<FieldRank> = tops.map_err(|e| cancel::stopped_or(cancel, e))?.concat();
    all.sort_unstable_by(|a, b| b.cmp(a));
    all.truncate(k);
    Ok(all)
}

/// Torrent ids from the `id` fast field (the docstore is only for names).
fn hits(searcher: &Searcher, ranked: &[Scored]) -> Result<Vec<Hit>> {
    let mut columns = HashMap::new();
    let mut out = Vec::with_capacity(ranked.len());
    for s in ranked {
        let col = match columns.entry(s.addr.segment_ord) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => e.insert(
                searcher
                    .segment_reader(s.addr.segment_ord)
                    .fast_fields()
                    .u64("id")?,
            ),
        };
        let id = col
            .first(s.addr.doc_id)
            .ok_or(Error::Corrupt("document without an id"))?;
        out.push(Hit { id, score: s.score });
    }
    Ok(out)
}

/// Bounds on [`Leases`].
#[derive(Debug, Clone)]
pub struct LeaseConfig {
    /// A lease expires this long after its last use (§8: 10 minutes).
    pub ttl: Duration,
    /// And this long after it was taken, however busy: a retired index
    /// is deleted at most this long after a swap.
    pub max_age: Duration,
    /// Leases kept in all; past it the least recently used goes.
    pub max_leases: usize,
    /// Leases kept per client (session); past it, that client's least
    /// recently used goes.
    pub per_client: usize,
    /// The regex matches all leases may hold ([`Lease::regex_bytes`]),
    /// each client at most a quarter of it: past its share a client's own
    /// least recently used regex leases go (S8-10). A lease is kept even
    /// when it alone is over it, until the next one comes.
    pub max_regex_bytes: usize,
}

impl Default for LeaseConfig {
    fn default() -> Self {
        LeaseConfig {
            ttl: Duration::from_secs(600),
            max_age: Duration::from_secs(3600),
            max_leases: 1024,
            per_client: 64,
            // 4 clauses × 10M documents / 8 is 5 MB a lease at the
            // worst: a dozen such leases, or many of the usual sparse
            // ones.
            max_regex_bytes: 64 << 20,
        }
    }
}

/// The steps a lease keeps for a key's cursors
/// ([`Leases::remember`]); past it the least recently used goes.
pub const STEPS_PER_LEASE: usize = 64;

struct Slot {
    lease: Arc<Lease>,
    client: u64,
    taken: Instant,
    used: Instant,
    /// A key's cursors' positions, least recently used first, at most
    /// [`STEPS_PER_LEASE`].
    steps: VecDeque<(StepId, Mark)>,
}

/// The live leases.
pub struct Leases {
    config: LeaseConfig,
    map: Mutex<HashMap<LeaseId, Slot>>,
    /// Keyed by the OS's randomness, so ids can't be predicted from one
    /// another; cursors are authenticated anyway (the API's HMAC).
    keys: RandomState,
    counter: AtomicU64,
}

impl std::fmt::Debug for Leases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Leases")
            .field("config", &self.config)
            .field("live", &self.len())
            .finish()
    }
}

impl Default for Leases {
    fn default() -> Self {
        Leases::new(LeaseConfig::default())
    }
}

impl Leases {
    pub fn new(config: LeaseConfig) -> Leases {
        Leases {
            config,
            map: Mutex::default(),
            keys: RandomState::new(),
            counter: AtomicU64::new(0),
        }
    }

    pub fn config(&self) -> &LeaseConfig {
        &self.config
    }

    fn expired(&self, s: &Slot, now: Instant) -> bool {
        now.duration_since(s.used) >= self.config.ttl
            || now.duration_since(s.taken) >= self.config.max_age
    }

    fn new_id(&self) -> LeaseId {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let a = self.keys.hash_one((n, 0u8)).to_le_bytes();
        let b = self.keys.hash_one((n, 1u8)).to_le_bytes();
        let mut id = [0; 16];
        id[..8].copy_from_slice(&a);
        id[8..].copy_from_slice(&b);
        LeaseId(id)
    }

    /// Keeps `lease` for `client`, making room first: expired leases go,
    /// then the client's least recently used past its cap, then the least
    /// recently used of all past the total cap.
    pub fn insert(&self, lease: Arc<Lease>, client: u64) -> LeaseId {
        self.insert_at(lease, client, Instant::now())
    }

    /// [`Leases::insert`] at `now` (tests pass their own clock).
    pub(crate) fn insert_at(&self, lease: Arc<Lease>, client: u64, now: Instant) -> LeaseId {
        self.insert_with(lease, client, now, VecDeque::new())
    }

    fn insert_with(
        &self,
        lease: Arc<Lease>,
        client: u64,
        now: Instant,
        steps: VecDeque<(StepId, Mark)>,
    ) -> LeaseId {
        // Dropped after the lock: the last lease on a retired index
        // unmaps its files, and no search should wait behind that.
        let mut gone = Vec::new();
        let mut map = lock(&self.map);
        gone.extend(self.take_expired(&mut map, now));
        let lru = |map: &HashMap<LeaseId, Slot>, of: Option<u64>| {
            map.iter()
                .filter(|(_, s)| of.is_none_or(|c| s.client == c))
                .min_by_key(|(_, s)| s.used)
                .map(|(id, _)| *id)
        };
        if map.values().filter(|s| s.client == client).count() >= self.config.per_client.max(1)
            && let Some(id) = lru(&map, Some(client))
        {
            gone.extend(map.remove(&id));
        }
        if map.len() >= self.config.max_leases.max(1)
            && let Some(id) = lru(&map, None)
        {
            gone.extend(map.remove(&id));
        }
        if lease.regex_bytes > 0 {
            gone.extend(self.make_regex_room(&mut map, client, lease.regex_bytes));
        }
        let id = loop {
            let id = self.new_id();
            if !map.contains_key(&id) {
                break id;
            }
        };
        map.insert(
            id,
            Slot {
                lease,
                client,
                taken: now,
                used: now,
                steps,
            },
        );
        drop(map);
        drop(gone);
        id
    }

    /// Keeps `mark` in `client`'s lease `id` for a key's cursor, and
    /// returns its step: the step already kept for an equal mark (a page
    /// read again), moved to the newest, or else `fresh`, which the
    /// caller draws from a CSPRNG. Past [`STEPS_PER_LEASE`] the least
    /// recently used step goes. An expired, evicted, unknown or someone
    /// else's lease is [`Error::LeaseExpired`].
    pub fn remember(&self, id: &LeaseId, client: u64, mark: Mark, fresh: StepId) -> Result<StepId> {
        self.remember_at(id, client, mark, fresh, Instant::now())
    }

    pub(crate) fn remember_at(
        &self,
        id: &LeaseId,
        client: u64,
        mark: Mark,
        fresh: StepId,
        now: Instant,
    ) -> Result<StepId> {
        // Declared first, so dropped after the lock.
        let mut gone = None;
        let mut map = lock(&self.map);
        let slot = self.live(&mut map, id, client, now, &mut gone)?;
        if let Some(i) = slot.steps.iter().position(|(_, m)| *m == mark) {
            let kept = slot.steps.remove(i).expect("found above");
            slot.steps.push_back(kept);
            return Ok(kept.0);
        }
        // A fresh step equal to a kept one (2^-128) replaces it rather
        // than standing for two marks.
        slot.steps.retain(|(s, _)| *s != fresh);
        if slot.steps.len() >= STEPS_PER_LEASE {
            slot.steps.pop_front();
        }
        slot.steps.push_back((fresh, mark));
        Ok(fresh)
    }

    /// [`Leases::insert`] with `mark` kept under `step` (drawn by the
    /// caller from a CSPRNG), at once: a first page's lease can't go
    /// before its step is kept.
    pub fn insert_remembering(
        &self,
        lease: Arc<Lease>,
        client: u64,
        mark: Mark,
        step: StepId,
    ) -> LeaseId {
        self.insert_remembering_at(lease, client, mark, step, Instant::now())
    }

    pub(crate) fn insert_remembering_at(
        &self,
        lease: Arc<Lease>,
        client: u64,
        mark: Mark,
        step: StepId,
        now: Instant,
    ) -> LeaseId {
        self.insert_with(lease, client, now, VecDeque::from([(step, mark)]))
    }

    /// `client`'s lease `id` and the mark kept under `step`, both
    /// refreshed: the step becomes the most recently used. An expired,
    /// evicted, unknown or someone else's lease, or a step it doesn't
    /// keep, is [`Error::LeaseExpired`].
    pub fn recall(&self, id: &LeaseId, step: &StepId, client: u64) -> Result<(Arc<Lease>, Mark)> {
        self.recall_at(id, step, client, Instant::now())
    }

    pub(crate) fn recall_at(
        &self,
        id: &LeaseId,
        step: &StepId,
        client: u64,
        now: Instant,
    ) -> Result<(Arc<Lease>, Mark)> {
        // Declared first, so dropped after the lock.
        let mut gone = None;
        let mut map = lock(&self.map);
        let slot = self.live(&mut map, id, client, now, &mut gone)?;
        let i = slot
            .steps
            .iter()
            .position(|(s, _)| s == step)
            .ok_or(Error::LeaseExpired)?;
        let kept = slot.steps.remove(i).expect("found above");
        slot.steps.push_back(kept);
        Ok((slot.lease.clone(), kept.1))
    }

    /// `client`'s live lease `id`, refreshed. An expired one is removed
    /// into `gone`, for the caller to drop once it has let go of the lock.
    fn live<'m>(
        &self,
        map: &'m mut HashMap<LeaseId, Slot>,
        id: &LeaseId,
        client: u64,
        now: Instant,
        gone: &mut Option<Slot>,
    ) -> Result<&'m mut Slot> {
        let expired = match map.get(id) {
            None => return Err(Error::LeaseExpired),
            Some(slot) => self.expired(slot, now),
        };
        if expired {
            *gone = map.remove(id);
            return Err(Error::LeaseExpired);
        }
        let slot = map.get_mut(id).expect("checked above");
        if slot.client != client {
            return Err(Error::LeaseExpired);
        }
        slot.used = now;
        Ok(slot)
    }

    /// Makes room for `bytes` more regex matches from `client`
    /// ([`LeaseConfig::max_regex_bytes`]): its own least recently used
    /// regex leases go first, until it's within its share (a quarter of
    /// the limit), so no client can push out another's while under its
    /// share. Only with more than four clients near their shares can the
    /// total still be over; then the least recently used lease of the
    /// client that will hold the most goes (the incoming lease counted
    /// for its own; on a tie the inserter's, then the client whose least
    /// recently used is oldest). Returns what it removed.
    fn make_regex_room(
        &self,
        map: &mut HashMap<LeaseId, Slot>,
        client: u64,
        bytes: usize,
    ) -> Vec<Slot> {
        let max = self.config.max_regex_bytes;
        let share = max / 4;
        // What each client holds, and in all, kept as leases go rather
        // than summed again for each one removed. (Phase 2 still scans the
        // map once per lease it removes, for the oldest of each client;
        // it runs only with more than four clients near their shares.)
        let mut by_client: HashMap<u64, usize> = HashMap::new();
        for s in map.values() {
            *by_client.entry(s.client).or_default() += s.lease.regex_bytes;
        }
        let mut total: usize = by_client.values().sum();
        // Only regex leases free regex bytes.
        let lru_regex = |map: &HashMap<LeaseId, Slot>, of: u64| {
            map.iter()
                .filter(|(_, s)| s.client == of && s.lease.regex_bytes > 0)
                .min_by_key(|(_, s)| s.used)
                .map(|(id, _)| *id)
        };
        let mut gone = Vec::new();
        let mut take = |map: &mut HashMap<LeaseId, Slot>,
                        by_client: &mut HashMap<u64, usize>,
                        total: &mut usize,
                        id: LeaseId| {
            if let Some(s) = map.remove(&id) {
                let b = s.lease.regex_bytes;
                if let Some(held) = by_client.get_mut(&s.client) {
                    *held = held.saturating_sub(b);
                }
                *total = total.saturating_sub(b);
                gone.push(s);
            }
        };
        while by_client
            .get(&client)
            .copied()
            .unwrap_or(0)
            .saturating_add(bytes)
            > share
            && let Some(id) = lru_regex(map, client)
        {
            take(map, &mut by_client, &mut total, id);
        }
        while total.saturating_add(bytes) > max {
            // Each client by what it will hold, the incoming lease
            // counted for its own: the most first, the inserter first of
            // equals, then whose least recently used is oldest.
            let mut oldest: HashMap<u64, Instant> = HashMap::new();
            for s in map.values().filter(|s| s.lease.regex_bytes > 0) {
                oldest
                    .entry(s.client)
                    .and_modify(|t| *t = (*t).min(s.used))
                    .or_insert(s.used);
            }
            let mut order: Vec<(u64, usize)> = by_client
                .iter()
                .map(|(&c, &b)| {
                    (
                        c,
                        if c == client {
                            b.saturating_add(bytes)
                        } else {
                            b
                        },
                    )
                })
                .chain((!by_client.contains_key(&client)).then_some((client, bytes)))
                .filter(|(_, b)| *b > 0)
                .collect();
            order.sort_by_key(|&(c, b)| (Reverse(b), c != client, oldest.get(&c).copied()));
            let Some(id) = order.iter().find_map(|&(c, _)| lru_regex(map, c)) else {
                break;
            };
            take(map, &mut by_client, &mut total, id);
        }
        gone
    }

    /// `client`'s lease `id`, refreshed. An expired, evicted, unknown or
    /// someone else's lease is [`Error::LeaseExpired`].
    pub fn get(&self, id: &LeaseId, client: u64) -> Result<Arc<Lease>> {
        self.get_at(id, client, Instant::now())
    }

    pub(crate) fn get_at(&self, id: &LeaseId, client: u64, now: Instant) -> Result<Arc<Lease>> {
        let mut map = lock(&self.map);
        let Some(slot) = map.get_mut(id) else {
            return Err(Error::LeaseExpired);
        };
        if self.expired(slot, now) {
            let gone = map.remove(id);
            drop(map);
            drop(gone);
            return Err(Error::LeaseExpired);
        }
        if slot.client != client {
            return Err(Error::LeaseExpired);
        }
        slot.used = now;
        Ok(slot.lease.clone())
    }

    /// Removes the expired leases, for the caller to drop once it has
    /// let go of the lock.
    fn take_expired(&self, map: &mut HashMap<LeaseId, Slot>, now: Instant) -> Vec<Slot> {
        let ids: Vec<LeaseId> = map
            .iter()
            .filter(|(_, s)| self.expired(s, now))
            .map(|(id, _)| *id)
            .collect();
        ids.iter().filter_map(|id| map.remove(id)).collect()
    }

    /// Drops expired leases; returns how many are left.
    pub fn sweep(&self) -> usize {
        self.sweep_at(Instant::now())
    }

    pub(crate) fn sweep_at(&self, now: Instant) -> usize {
        let mut map = lock(&self.map);
        let gone = self.take_expired(&mut map, now);
        let left = map.len();
        drop(map);
        drop(gone);
        left
    }

    pub fn len(&self) -> usize {
        lock(&self.map).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod one_pass_tests;
#[cfg(test)]
mod tests;
