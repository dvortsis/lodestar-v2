//! Percolation (architecture §8, "Saved searches → alerts"): after an NRT
//! commit, each saved search runs against only the torrents indexed since
//! its watermark.
//!
//! - **Exact tier only:** the query as [`SearchIndex::query`] compiles it,
//!   never the stem fallback, so an alert is a torrent the search's own
//!   first page could have shown.
//! - **One searcher snapshot per run**, taken once and shared by every
//!   search in it. Neither a lease nor the result cache is involved: the
//!   ranges are new every run, so nothing would be reused.
//! - **No visibility clauses.** An alert is stored for every match (B8);
//!   what's hidden is left out when alerts are read (the API).
//! - **Cost tracks the new data, not the index:** only segments whose
//!   ids can fall in a search's range are collected (by the `id`
//!   column's minimum and maximum), so a run over the last commit reads
//!   the newest segments, not the whole corpus.
//! - **Bounded:** each search covers at most `max_range` ids per run and
//!   keeps at most `keep` hits (the highest ids). The token is checked
//!   between searches and between segments, and, once a search has
//!   completed in the run, every few thousand documents inside a scan
//!   too, so one heavy search can't overrun the budget by much. The same
//!   holds for a search's `file:(…)` clauses, whose file-index scan stops
//!   under the token too. A run's first search is never stopped inside
//!   its scans, so a run that starts one always finishes one. A search
//!   the token stops is reported as not run; what a run didn't reach
//!   runs next time.
//! - **Regex** (RX-1, S8-12): each search's `/…/` clauses verify under a
//!   regex budget of their own ([`CancelToken::regex_scope`]). A search
//!   whose verify stopped there is left out of [`Percolation::matched`]
//!   and listed in [`Percolation::regex_stopped`]: its watermark stays,
//!   so the range is retried next run, and an alert is never lost to a
//!   partial verify. It doesn't make [`Percolation::more`] true by
//!   itself; a search the run's token cut mid-verify is also listed in
//!   [`Percolation::regex_cut`], for callers that pace those entries
//!   (live queries). Every search, a run's first and a promoted row's
//!   included, verifies only the names in its range (r17,
//!   X-regex-percolate-scope), before it's collected.
//!
//! No store writes here: the caller records the result in one
//! transaction per range ([`lodestar_store::Store::record_percolation`]).
//!
//! **Live queries** (`POST /search/live`, B-search-live) run here too, as
//! [`Due::count_only`] entries: they keep no ids, only
//! [`Matched::count`], and carry their own visibility clauses, time zone
//! ([`Due::utc_offset`]) and tier ([`Due::stems`]). A [`Due::stoppable`]
//! one can be stopped inside its scan even when it's a run's first.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Bound;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tantivy::collector::{Collector, SegmentCollector};
use tantivy::query::{BooleanQuery, EmptyQuery, EnableScoring, Occur, Query, RangeQuery};
use tantivy::{DocId, Score, Searcher, SegmentOrdinal, SegmentReader, Term};

use crate::cancel::{CHECK_EVERY, CancelToken};
use crate::filter::PostFilter;
use crate::index::{Error, How, Result, SearchIndex};
use crate::query::Node;

/// How far one run goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PercolateLimits {
    /// Hits kept per search per run: the highest ids.
    pub keep: usize,
    /// Torrent ids one search covers per run, so a catch-up after
    /// downtime takes several runs instead of one long one.
    pub max_range: i64,
}

/// A saved search (or a live query) due to run.
#[derive(Debug, Clone, Copy)]
pub struct Due<'a> {
    pub id: i64,
    /// The highest id already evaluated against it.
    pub watermark: i64,
    pub query: &'a Node,
    /// The user's zone for `time:`, in seconds east of UTC. Saved
    /// searches run at 0.
    pub utc_offset: i32,
    /// Keep no ids, only [`Matched::count`] (a live query's count).
    pub count_only: bool,
    /// Compile with the stem tier, as a search that fell back to it
    /// (§8). Saved searches run exact.
    pub stems: bool,
    /// The token may stop it inside its scan even as the call's first:
    /// for entries that run on what another call left of a budget.
    pub stoppable: bool,
    /// Hold it while `sig:<info hash>` can't resolve every reference
    /// (see [`percolate`]): a forward run, whose watermark would move past
    /// clones that then never alert. A one-off pass that records no
    /// watermark (a promoted torrent's) runs at once instead, finding the
    /// clones of references already backfilled.
    pub hold_unresolved: bool,
}

/// One search's result: every torrent id in `(watermark, through]` it
/// matched, at most [`PercolateLimits::keep`] of them, highest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matched {
    pub id: i64,
    /// Where its watermark moves once this is recorded.
    pub through: i64,
    pub torrent_ids: Vec<i64>,
    /// More matched than `keep`; the lowest were left out.
    pub truncated: bool,
    /// Every match in the range, kept or not.
    pub count: u64,
}

/// What one run did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Percolation {
    /// Searches that ran, in the order given. A held search (see
    /// [`percolate`]) isn't here and keeps its watermark.
    pub matched: Vec<Matched>,
    /// The highest id in the snapshot, which bounds every range: a
    /// search never moves past what it could see.
    pub snapshot_max: i64,
    /// The token stopped the run before every search ran.
    pub stopped: bool,
    /// Searches whose range was cut by `max_range`: they're still behind.
    pub capped: usize,
    /// Searches that failed in the index, by id. They keep their
    /// watermark and run again next time.
    pub failed: Vec<i64>,
    /// Searches whose `/…/` verify stopped at its regex budget, by id
    /// (S8-12). They keep their watermark and run again next time.
    pub regex_stopped: Vec<i64>,
    /// The search the run's token stopped while its `/…/` verify was
    /// partial, by id: the run stopped there (`stopped`), and its regex
    /// was part of why. A caller whose entries take only what's left of
    /// a run's budget (live queries) treats it as [`Self::regex_stopped`],
    /// so a heavy pattern can't be first in every run.
    pub regex_cut: Vec<i64>,
}

impl Percolation {
    /// Whether another run right away would find more to do.
    pub fn more(&self) -> bool {
        self.stopped || self.capped > 0
    }
}

/// Runs `due` against `index` up to `through`, on one searcher snapshot,
/// checking `cancel` before each search. `now` resolves relative dates.
///
/// **Held searches** (GS-0): while `payload_sig` isn't complete in the
/// snapshot, a saved search containing `sig:<info hash>` with
/// [`Due::hold_unresolved`] isn't run. It's
/// left out of [`Percolation::matched`], so its watermark stays and it
/// runs once the backfill is done. It isn't counted as stopped, capped
/// or failed: nothing is lost by waiting, and [`Percolation::more`]
/// doesn't spin on it.
///
/// **`search.trigram` off** ([`SearchIndex::regex_off`],
/// X-trigram-switch): a search with a `/…/` clause is passed over the
/// same way, keeping its watermark, so it catches up once the setting is
/// back on. [`percolate_one`] runs it instead.
pub fn percolate(
    index: &SearchIndex,
    due: &[Due<'_>],
    through: i64,
    limits: PercolateLimits,
    now: i64,
    cancel: &CancelToken,
) -> Result<Percolation> {
    percolate_with(index, due, through, limits, now, cancel, false)
}

/// [`percolate`] over the one torrent `torrent_id` (a promoted torrent's
/// one-off pass, SRC-2b): every entry runs over
/// `(torrent_id - 1, torrent_id]`, whatever its watermark, and keeps at
/// most one hit.
///
/// With `search.trigram` off, a `/…/` search runs here too, where
/// [`percolate`] passes over it (X-trigram-switch): its verify reads one
/// name, as cheap as the plain searches beside it, and a pass that
/// records no watermark has no later range to catch up in. Held, it
/// would keep the torrent's promotion queued for as long as the setting
/// stays off.
///
/// Info hashes that can't be looked up are an error of the whole pass,
/// not a failed search: the store is at fault, not the query, and only a
/// pass run again finds what this torrent matches.
pub fn percolate_one(
    index: &SearchIndex,
    due: &[Due<'_>],
    torrent_id: i64,
    now: i64,
    cancel: &CancelToken,
) -> Result<Percolation> {
    let limits = PercolateLimits {
        keep: 1,
        max_range: 1,
    };
    let due: Vec<Due<'_>> = due
        .iter()
        .map(|d| Due {
            watermark: torrent_id - 1,
            ..*d
        })
        .collect();
    percolate_with(index, &due, torrent_id, limits, now, cancel, true)
}

/// [`percolate`], or [`percolate_one`] when `one`.
fn percolate_with(
    index: &SearchIndex,
    due: &[Due<'_>],
    through: i64,
    limits: PercolateLimits,
    now: i64,
    cancel: &CancelToken,
    one: bool,
) -> Result<Percolation> {
    let searcher = index.searcher();
    let mut snapshot_max = 0i64;
    for seg in searcher.segment_readers() {
        let col = seg.fast_fields().u64("id")?;
        if seg.num_docs() > 0 {
            snapshot_max = snapshot_max.max(i64::try_from(col.max_value()).unwrap_or(i64::MAX));
        }
    }
    let upto = through.min(snapshot_max);
    let mut out = Percolation {
        snapshot_max,
        ..Percolation::default()
    };
    let id_field = index.fields().id;
    // Ids start at 1, so a watermark of 0 or below never changes a range.
    let term = |v: i64| Term::from_field_u64(id_field, v.max(0) as u64);
    // Whether `sig:<info hash>` can resolve every reference in this
    // snapshot (see the held searches above).
    let sig_complete = index
        .prefilter("payload_sig", &searcher, Box::new(EmptyQuery))
        .is_some();
    // A one-torrent pass runs a `/…/` search even while it's off (see
    // `percolate_one`), compiled without the refusal searches get.
    let regex_off = index.regex_off() && !one;
    let mut ran = false;
    for d in due {
        // `sig:<info hash>` resolves its reference torrent through the
        // query's own visibility clauses (`compile::SamePayload`). A saved
        // search has none, so a withheld reference's clones would alert
        // where an unknown hash alerts nothing: it runs with the default
        // visibility instead (GS-0). Live queries carry their own.
        //
        // Until `payload_sig` is complete in this snapshot, the reference
        // may not carry its signature yet and would match only itself; the
        // watermark would then move past clones that never alert. So such
        // a search isn't run: it keeps its watermark and runs once the
        // backfill is done. A bare signature looks nothing up and runs:
        // the new torrents it covers are indexed with the field.
        let guarded;
        let query = if !d.count_only && d.query.mentions_same_payload() {
            if d.hold_unresolved && !sig_complete {
                continue;
            }
            guarded = d.query.clone().with_default_visibility();
            &guarded
        } else {
            d.query
        };
        // Over the regex clause cap (a stored node the parser didn't
        // make): it would compile to nothing and move its watermark past
        // every torrent, so it fails instead, logged and kept where it is
        // (S8-10).
        if query.regex_clauses() > crate::query::MAX_REGEX_CLAUSES {
            lodestar_log::log_event!(
                crate::log_events::PERCOLATE_SEARCH_FAILED,
                saved_search = lodestar_log::Count(d.id.unsigned_abs())
            );
            out.failed.push(d.id);
            continue;
        }
        // `search.trigram` off refuses `/…/` searches (X-trigram-switch):
        // such a search isn't run, so it keeps its watermark and catches
        // up once the switch is back on, as a held `sig:` search does.
        if regex_off && query.regex_clauses() > 0 {
            continue;
        }
        let end = upto.min(d.watermark.saturating_add(limits.max_range.max(1)));
        if end <= d.watermark {
            continue;
        }
        if cancel.check().is_err() {
            out.stopped = true;
            break;
        }
        // A search that may stop inside its scan may stop inside its
        // `file:(…)` clauses' file-index scan too, under the same token
        // and budget; the run's first stays whole unless it's stoppable.
        // Each search's regex clauses get a budget of their own, not
        // what the run's earlier searches left of one.
        // "Ran" is any search that got this far, matched or not: one
        // whose regex stopped took its time too (S8-12).
        let scan_cancel = (d.stoppable || ran).then(|| cancel.regex_scope());
        ran = true;
        let compiled = match &scan_cancel {
            Some(token) => {
                if one {
                    index.compile_unrefused(
                        query,
                        now,
                        d.utc_offset,
                        d.stems,
                        token,
                        None,
                        How::default(),
                    )
                } else {
                    index.compile_cancelled(query, now, d.utc_offset, d.stems, token)
                }
            }
            None => index.try_compile(query, now, d.utc_offset, d.stems),
        };
        let compiled = match compiled {
            Ok(compiled) => compiled,
            // Not run: it keeps its watermark, as a stopped scan does.
            Err(Error::Cancelled | Error::OutOfTime) => {
                out.stopped = true;
                break;
            }
            // Its info hashes couldn't be looked up: not "no match", so it
            // keeps its watermark and runs again next time. A one-torrent
            // pass has no watermark to keep: it fails whole, and the
            // caller keeps the torrent queued.
            Err(Error::Store(_) | Error::NoHashes) if !one => {
                lodestar_log::log_event!(
                    crate::log_events::PERCOLATE_SEARCH_FAILED,
                    saved_search = lodestar_log::Count(d.id.unsigned_abs())
                );
                out.failed.push(d.id);
                continue;
            }
            Err(e) => return Err(e),
        };
        let range: Box<dyn Query> = Box::new(RangeQuery::new(
            Bound::Excluded(term(d.watermark)),
            Bound::Included(term(end)),
        ));
        let q = BooleanQuery::new(vec![(Occur::Must, compiled.query), (Occur::Must, range)]);
        // Every search verifies its `/…/` clauses before it's collected,
        // on the segments its range reads and only within the range
        // (r17): a stoppable one under the run's token; the run's first
        // (a promoted row's first due too) under its regex budget only,
        // with a token nothing cancels, so it stays whole as before.
        let whole = CancelToken::new();
        let seal_token = scan_cancel.as_ref().unwrap_or(&whole);
        let (after, last) = (d.watermark, end);
        let sealed = crate::regex_verify::seal_where(&q, &searcher, seal_token, &|seg| {
            may_hold(seg, after, last).unwrap_or(true)
        });
        if sealed.is_err() {
            // As a failed scan: it keeps its watermark.
            lodestar_log::log_event!(
                crate::log_events::PERCOLATE_SEARCH_FAILED,
                saved_search = lodestar_log::Count(d.id.unsigned_abs())
            );
            out.failed.push(d.id);
            continue;
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let collector = PostFilter {
            ranges: &compiled.filters,
            // Swarm clauses read the hot columns as search does; a torrent
            // just indexed is usually not scraped yet, so it matches no
            // swarm range until it is (M4).
            hot: compiled.hot.as_ref(),
            inner: TopIds {
                keep: if d.count_only { 0 } else { limits.keep },
                // The first search of a run always completes, unless
                // it's stoppable.
                cancel: scan_cancel,
                stopped: stopped.clone(),
            },
        };
        match collect(&searcher, &q, &collector, (d.watermark, end), cancel) {
            Ok(_) if stopped.load(Ordering::Relaxed) => {
                if crate::regex_verify::query_stopped(&q) {
                    out.regex_cut.push(d.id);
                }
                out.stopped = true;
                break;
            }
            // A partial verify: not recorded, so the watermark stays and
            // the range runs again (S8-12).
            Ok(_) if crate::regex_verify::query_stopped(&q) => {
                // The caller logs it (`lodestar`'s percolator, at most
                // hourly per saved search).
                out.regex_stopped.push(d.id);
            }
            Ok((ids, truncated, count)) => {
                if end < upto {
                    out.capped += 1;
                }
                out.matched.push(Matched {
                    id: d.id,
                    through: end,
                    torrent_ids: ids,
                    truncated: truncated && !d.count_only,
                    count,
                });
            }
            Err(_) => {
                // The error isn't logged: Tantivy's can carry query terms.
                lodestar_log::log_event!(
                    crate::log_events::PERCOLATE_SEARCH_FAILED,
                    saved_search = lodestar_log::Count(d.id.unsigned_abs())
                );
                out.failed.push(d.id);
            }
        }
    }
    Ok(out)
}

/// Runs `q` over the segments that can hold an id in `(after, upto]`,
/// skipping the rest by their `id` column's range. A token that stops
/// between segments marks the collector stopped.
fn collect(
    searcher: &Searcher,
    q: &dyn Query,
    collector: &PostFilter<'_, TopIds>,
    (after, upto): (i64, i64),
    cancel: &CancelToken,
) -> Result<(Vec<i64>, bool, u64)> {
    let weight = q.weight(EnableScoring::disabled_from_searcher(searcher))?;
    let mut fruits = Vec::new();
    for (ord, seg) in searcher.segment_readers().iter().enumerate() {
        if !may_hold(seg, after, upto)? {
            continue;
        }
        if collector.inner.cancel.is_some() && cancel.is_stopped() {
            collector.inner.stopped.store(true, Ordering::Relaxed);
            break;
        }
        let ord = SegmentOrdinal::try_from(ord).unwrap_or(SegmentOrdinal::MAX);
        fruits.push(collector.collect_segment(weight.as_ref(), ord, seg)?);
    }
    Ok(collector.merge_fruits(fruits)?)
}

/// Whether `seg` may hold a live document with an id in `(after, upto]`.
fn may_hold(seg: &SegmentReader, after: i64, upto: i64) -> Result<bool> {
    if seg.num_docs() == 0 {
        return Ok(false);
    }
    let col = seg.fast_fields().u64("id")?;
    let (lo, hi) = (col.min_value(), col.max_value());
    let after = u64::try_from(after).unwrap_or(0);
    let upto = u64::try_from(upto).unwrap_or(0);
    Ok(hi > after && lo <= upto)
}

/// Collects the `keep` highest torrent ids, highest first, whether any
/// match was left out, and how many matched in all. With a token, it stops collecting once the
/// token does (checked every [`CHECK_EVERY`] documents) and sets
/// `stopped`: the result is then incomplete and isn't used.
pub(crate) struct TopIds {
    pub(crate) keep: usize,
    pub(crate) cancel: Option<CancelToken>,
    pub(crate) stopped: Arc<AtomicBool>,
}

pub(crate) struct TopIdsSegment {
    col: tantivy::columnar::Column<u64>,
    keep: usize,
    /// A min-heap of the highest ids so far.
    heap: BinaryHeap<Reverse<u64>>,
    over: bool,
    count: u64,
    cancel: Option<CancelToken>,
    stopped: Arc<AtomicBool>,
    since_check: u32,
}

/// Up to `keep` highest of `ids`, highest first, and whether any were cut.
fn top(ids: impl IntoIterator<Item = u64>, keep: usize) -> (Vec<i64>, bool) {
    let mut heap: BinaryHeap<Reverse<u64>> = BinaryHeap::with_capacity(keep.min(1024) + 1);
    let mut over = false;
    for id in ids {
        push(&mut heap, keep, id, &mut over);
    }
    let mut out: Vec<i64> = heap
        .into_iter()
        .map(|Reverse(id)| i64::try_from(id).unwrap_or(i64::MAX))
        .collect();
    out.sort_unstable_by(|a, b| b.cmp(a));
    (out, over)
}

fn push(heap: &mut BinaryHeap<Reverse<u64>>, keep: usize, id: u64, over: &mut bool) {
    if heap.len() < keep {
        heap.push(Reverse(id));
        return;
    }
    *over = true;
    if let Some(&Reverse(low)) = heap.peek()
        && id > low
    {
        heap.pop();
        heap.push(Reverse(id));
    }
}

impl Collector for TopIds {
    type Fruit = (Vec<i64>, bool, u64);
    type Child = TopIdsSegment;

    fn for_segment(
        &self,
        _: SegmentOrdinal,
        reader: &SegmentReader,
    ) -> tantivy::Result<Self::Child> {
        Ok(TopIdsSegment {
            col: reader.fast_fields().u64("id")?,
            keep: self.keep,
            heap: BinaryHeap::new(),
            over: false,
            count: 0,
            cancel: self.cancel.clone(),
            stopped: self.stopped.clone(),
            since_check: 0,
        })
    }

    fn requires_scoring(&self) -> bool {
        false
    }

    fn merge_fruits(&self, fruits: Vec<(Vec<u64>, bool, u64)>) -> tantivy::Result<Self::Fruit> {
        let over = fruits.iter().any(|(_, o, _)| *o);
        let count = fruits.iter().map(|(_, _, n)| n).sum();
        let (ids, cut) = top(fruits.into_iter().flat_map(|(ids, _, _)| ids), self.keep);
        Ok((ids, over || cut, count))
    }
}

impl SegmentCollector for TopIdsSegment {
    type Fruit = (Vec<u64>, bool, u64);

    fn collect(&mut self, doc: DocId, _: Score) {
        if let Some(cancel) = &self.cancel {
            if self.stopped.load(Ordering::Relaxed) {
                return;
            }
            self.since_check += 1;
            if self.since_check >= CHECK_EVERY {
                self.since_check = 0;
                if cancel.is_stopped() {
                    self.stopped.store(true, Ordering::Relaxed);
                    return;
                }
            }
        }
        self.count += 1;
        if self.keep > 0
            && let Some(id) = self.col.first(doc)
        {
            push(&mut self.heap, self.keep, id, &mut self.over);
        } else if self.keep == 0 {
            self.over = true;
        }
    }

    fn harvest(self) -> Self::Fruit {
        (
            self.heap.into_iter().map(|Reverse(id)| id).collect(),
            self.over,
            self.count,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::query::parse;
    use crate::testing::{FILE_QUERY, append, append_files, delete, index_with, slow, tripwire};

    const ALL: PercolateLimits = PercolateLimits {
        keep: usize::MAX,
        max_range: i64::MAX,
    };

    fn run(
        index: &SearchIndex,
        q: &str,
        watermark: i64,
        through: i64,
        limits: PercolateLimits,
    ) -> Percolation {
        let node = parse(q).unwrap();
        let due = [Due {
            id: 7,
            watermark,
            query: &node,
            utc_offset: 0,
            count_only: false,
            stems: false,
            stoppable: false,
            hold_unresolved: true,
        }];
        percolate(index, &due, through, limits, 0, &CancelToken::new()).unwrap()
    }

    fn ids(p: &Percolation) -> Vec<i64> {
        p.matched[0].torrent_ids.clone()
    }

    /// The reference: what `(lo, hi]` holds that `q` matches, by brute force
    /// over the names `testing` gives.
    fn expected(q: &str, n: u64, lo: i64, hi: i64) -> Vec<i64> {
        let word = q.to_ascii_lowercase();
        (1..=n as i64)
            .rev()
            .filter(|&id| id > lo && id <= hi)
            .filter(|&id| {
                crate::testing::name((id - 1) as u64, n)
                    .to_ascii_lowercase()
                    .split('.')
                    .any(|w| w == word)
            })
            .collect()
    }

    /// S8-12: a search whose regex verify stopped isn't recorded: it
    /// keeps its watermark, doesn't make the run `more` (no spinning),
    /// the run's other searches still run, and the retry matches.
    #[test]
    fn a_stopped_regex_verify_keeps_its_watermark_and_the_retry_matches() {
        let (index, _) = index_with(300, 4);
        let regex = parse(r"/\brare\b/").unwrap();
        let word = parse("Half").unwrap();
        let due = |id, query| Due {
            id,
            watermark: 0,
            query,
            utc_offset: 0,
            count_only: false,
            stems: false,
            stoppable: false,
            hold_unresolved: true,
        };
        // The regex first (compiled without the run's token) and again
        // later (under its own regex scope).
        let dues = [due(1, &regex), due(2, &word), due(3, &regex)];
        let budget = crate::regex_verify::set_budget_on_this_thread;
        budget(Some(Duration::ZERO));
        let p = percolate(&index, &dues, 300, ALL, 0, &CancelToken::new()).unwrap();
        budget(None);
        assert_eq!(p.regex_stopped, [1, 3]);
        assert!(!p.stopped && !p.more());
        let ran: Vec<i64> = p.matched.iter().map(|m| m.id).collect();
        assert_eq!(
            ran,
            [2],
            "only what ran is recorded; 1 and 3 keep watermark 0"
        );
        // The retry, with time: the same range, and it matches.
        let p = percolate(&index, &dues, 300, ALL, 0, &CancelToken::new()).unwrap();
        assert!(p.regex_stopped.is_empty());
        let rare = expected("rare", 300, 0, 300);
        assert_eq!(p.matched[0].torrent_ids, rare);
        assert_eq!(p.matched[2].torrent_ids, rare);
    }

    /// X-regex-permit: a regex verify that gets no permit stops, and
    /// percolation treats it as any other stop: the search keeps its
    /// watermark, and the run's plain searches still match.
    #[test]
    fn a_verify_with_no_permit_keeps_its_watermark() {
        let (index, _) = index_with(300, 4);
        let index = index.with_regex_permits(0);
        let regex = parse(r"/\brare\b/").unwrap();
        let word = parse("Half").unwrap();
        let due = |id, query| Due {
            id,
            watermark: 0,
            query,
            utc_offset: 0,
            count_only: false,
            stems: false,
            stoppable: false,
            hold_unresolved: true,
        };
        let p = percolate(
            &index,
            &[due(1, &regex), due(2, &word)],
            300,
            ALL,
            0,
            &CancelToken::new(),
        )
        .unwrap();
        assert_eq!(p.regex_stopped, [1]);
        assert!(!p.stopped && !p.more());
        let ran: Vec<i64> = p.matched.iter().map(|m| m.id).collect();
        assert_eq!(ran, [2]);
    }

    /// Each search's regex clauses get a budget of their own: one the
    /// run's token already spent leaves the second regex search whole.
    #[test]
    fn each_search_keeps_its_own_regex_budget() {
        let (index, _) = index_with(300, 4);
        let regex = parse(r"/\brare\b/").unwrap();
        let due = |id| Due {
            id,
            watermark: 0,
            query: &regex,
            utc_offset: 0,
            count_only: false,
            stems: false,
            stoppable: false,
            hold_unresolved: true,
        };
        let run = CancelToken::new();
        run.regex_deadline(Duration::ZERO);
        let p = percolate(&index, &[due(1), due(2)], 300, ALL, 0, &run).unwrap();
        assert!(p.regex_stopped.is_empty(), "{:?}", p.regex_stopped);
        let rare = expected("rare", 300, 0, 300);
        assert_eq!(p.matched.len(), 2);
        assert!(p.matched.iter().all(|m| m.torrent_ids == rare));
    }

    #[test]
    fn only_the_range_matches_highest_first() {
        let (index, _) = index_with(300, 4);
        let p = run(&index, "Rare", 0, 300, ALL);
        assert_eq!(ids(&p), expected("rare", 300, 0, 300));
        assert_eq!(ids(&p), [201, 101, 1]);
        let p = run(&index, "Rare", 1, 200, ALL);
        assert_eq!(ids(&p), [101]);
        assert_eq!(p.matched[0].through, 200);
        for (lo, hi) in [(0, 10), (37, 150), (150, 151), (299, 300)] {
            let p = run(&index, "Half", lo, hi, ALL);
            assert_eq!(ids(&p), expected("half", 300, lo, hi), "({lo}, {hi}]");
        }
        // Nothing new: the search doesn't run and isn't reported.
        assert!(run(&index, "Half", 300, 300, ALL).matched.is_empty());
    }

    #[test]
    fn ranges_on_fast_fields_still_apply() {
        // `size:` is lifted into the post-filter (`filter.rs`): sizes are
        // 1000 + position, so ids 1..=5 are 1000..=1004 bytes.
        let (index, _) = index_with(50, 2);
        let p = run(&index, "Common size:<1003B", 0, 50, ALL);
        assert_eq!(ids(&p), [3, 2]);
    }

    /// A live query keeps no ids but counts every match, past `keep`,
    /// in its own zone.
    #[test]
    fn count_only_counts_every_match_and_keeps_no_ids() {
        let (index, _) = index_with(100, 3);
        let node = parse("Half").unwrap();
        let due = [
            Due {
                id: 1,
                watermark: 10,
                query: &node,
                utc_offset: 0,
                count_only: true,
                stems: false,
                stoppable: false,
                hold_unresolved: true,
            },
            Due {
                id: 2,
                watermark: 10,
                query: &node,
                utc_offset: 3600,
                count_only: false,
                stems: false,
                stoppable: false,
                hold_unresolved: true,
            },
        ];
        let limits = PercolateLimits {
            keep: 3,
            max_range: i64::MAX,
        };
        let p = percolate(&index, &due, 100, limits, 0, &CancelToken::new()).unwrap();
        let want = expected("half", 100, 10, 100).len() as u64;
        assert!(want > 3);
        let (live, saved) = (&p.matched[0], &p.matched[1]);
        assert_eq!(
            (live.count, live.torrent_ids.len(), live.truncated),
            (want, 0, false)
        );
        assert_eq!(
            (saved.count, saved.torrent_ids.len(), saved.truncated),
            (want, 3, true)
        );
        // An empty list of searches still reports the snapshot.
        let p = percolate(&index, &[], i64::MAX, limits, 0, &CancelToken::new()).unwrap();
        assert_eq!((p.snapshot_max, p.matched.len()), (100, 0));
    }

    #[test]
    fn keep_takes_the_highest_ids() {
        let (index, _) = index_with(100, 3);
        let p = run(
            &index,
            "Half",
            0,
            100,
            PercolateLimits {
                keep: 3,
                max_range: i64::MAX,
            },
        );
        assert_eq!(ids(&p), [99, 97, 95]);
        assert!(p.matched[0].truncated);
        let p = run(&index, "Rare", 0, 100, PercolateLimits { keep: 3, ..ALL });
        assert!(!p.matched[0].truncated);
    }

    #[test]
    fn the_range_cap_leaves_the_rest_for_the_next_run() {
        let (index, _) = index_with(100, 2);
        let limits = PercolateLimits {
            keep: usize::MAX,
            max_range: 30,
        };
        let mut watermark = 0;
        let mut all: Vec<i64> = Vec::new();
        let mut runs = 0;
        loop {
            let p = run(&index, "Half", watermark, 100, limits);
            let Some(m) = p.matched.first() else { break };
            all.extend(&m.torrent_ids);
            watermark = m.through;
            runs += 1;
            assert_eq!(p.more(), watermark < 100);
        }
        assert_eq!(runs, 4);
        all.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(
            all,
            expected("half", 100, 0, 100),
            "nothing lost or repeated"
        );
    }

    #[test]
    fn a_range_stops_at_the_snapshot() {
        let (index, _) = index_with(10, 1);
        // The caller asks for more than the snapshot holds: the search
        // moves only as far as the snapshot reaches.
        let p = run(&index, "Show12", 0, 20, ALL);
        assert_eq!(p.snapshot_max, 10);
        assert_eq!(p.matched[0].through, 10);
        assert!(!p.more());
        append(&index, 11..21, 20);
        let p = run(&index, "Common", 10, 20, ALL);
        assert_eq!(p.snapshot_max, 20);
        assert_eq!(ids(&p).len(), 9);
        // A deleted torrent is simply not matched.
        delete(&index, [19]);
        let p = run(&index, "Common", 10, 20, ALL);
        assert!(!ids(&p).contains(&19));
    }

    #[test]
    fn the_token_is_checked_between_searches() {
        let (index, _) = index_with(50, 1);
        let node = parse("Common").unwrap();
        let due: Vec<Due<'_>> = (1..=3)
            .map(|id| Due {
                id,
                watermark: 0,
                query: &node,
                utc_offset: 0,
                count_only: false,
                stems: false,
                stoppable: false,
                hold_unresolved: true,
            })
            .collect();
        let token = CancelToken::new();
        token.cancel();
        let p = percolate(&index, &due, 50, ALL, 0, &token).unwrap();
        assert!(p.stopped && p.more() && p.matched.is_empty());
        let spent = CancelToken::new().with_budget(Duration::ZERO);
        assert!(percolate(&index, &due, 50, ALL, 0, &spent).unwrap().stopped);
        let p = percolate(&index, &due, 50, ALL, 0, &CancelToken::new()).unwrap();
        assert_eq!(p.matched.len(), 3);
        assert!(!p.more());
    }

    /// Only the segments that can hold the range are read.
    #[test]
    fn segments_outside_the_range_are_skipped() {
        // Ids 1-100, 101-200 and 201-300, one segment each.
        let (index, _) = index_with(300, 3);
        let searcher = index.searcher();
        let segs = searcher.segment_readers();
        let held = |after, upto| -> Vec<bool> {
            segs.iter()
                .map(|s| may_hold(s, after, upto).unwrap())
                .collect()
        };
        let want: Vec<Vec<bool>> = vec![
            vec![true, true, true],
            vec![false, false, true],
            vec![false, true, true],
            vec![true, false, false],
            vec![false, false, false],
        ];
        let mut got = vec![
            held(0, 300),
            held(200, 300),
            held(150, 201),
            held(0, 100),
            held(300, 400),
        ];
        // Segment order isn't id order; compare by each segment's ids.
        let order: Vec<u64> = segs
            .iter()
            .map(|s| s.fast_fields().u64("id").unwrap().min_value())
            .collect();
        let mut idx: Vec<usize> = (0..3).collect();
        idx.sort_by_key(|&i| order[i]);
        for g in &mut got {
            *g = idx.iter().map(|&i| g[i]).collect();
        }
        assert_eq!(got, want);
        // A segment whose documents are all deleted holds nothing.
        delete(&index, 201..=300);
        let searcher = index.searcher();
        assert!(
            searcher
                .segment_readers()
                .iter()
                .filter(|s| s.num_docs() > 0)
                .count()
                <= 2
        );
        // Results are what a full scan gives.
        let p = run(&index, "Half", 150, 300, ALL);
        assert_eq!(ids(&p), expected("half", 200, 150, 200));
    }

    /// Inside a scan, a stopped token stops collection within
    /// `CHECK_EVERY` documents and marks the result unusable.
    #[test]
    fn a_scan_stops_once_its_token_does() {
        let (index, _) = index_with(10_000, 1);
        let searcher = index.searcher();
        let token = CancelToken::new();
        token.cancel();
        let stopped = Arc::new(AtomicBool::new(false));
        let collector = TopIds {
            keep: usize::MAX,
            cancel: Some(token),
            stopped: stopped.clone(),
        };
        let all = tantivy::query::AllQuery;
        let weight = all
            .weight(EnableScoring::disabled_from_searcher(&searcher))
            .unwrap();
        let seg = &searcher.segment_readers()[0];
        let (ids, _, _) = collector.collect_segment(weight.as_ref(), 0, seg).unwrap();
        assert!(stopped.load(Ordering::Relaxed));
        assert_eq!(ids.len(), CHECK_EVERY as usize - 1);
        // Without a token the same scan collects every document.
        let free = TopIds {
            keep: usize::MAX,
            cancel: None,
            stopped: Arc::default(),
        };
        let (ids, _, n) = free.collect_segment(weight.as_ref(), 0, seg).unwrap();
        assert_eq!(n, u64::from(seg.num_docs()));
        assert!(seg.num_docs() > CHECK_EVERY);
        assert_eq!(ids.len(), seg.num_docs() as usize);
    }

    fn file_due(id: i64, node: &Node, stoppable: bool) -> Due<'_> {
        Due {
            id,
            watermark: 0,
            query: node,
            utc_offset: 0,
            count_only: false,
            stems: false,
            stoppable,
            hold_unresolved: true,
        }
    }

    /// A stoppable search's `file:(…)` scan stops once the token does,
    /// within `CHECK_EVERY` files, is reported as not run, and caches
    /// no file set.
    #[test]
    fn a_cancelled_file_scan_stops_the_run() {
        let (index, _) = index_with(10, 1);
        let per = u64::from(CHECK_EVERY);
        append_files(&index, 1..11, per);
        // The exclusion keeps it on the file index (a bare range is the
        // torrent index\'s bucket terms, X-search-files-5).
        let node = parse("file:(size:>0 -zzqxnever)").unwrap();
        let token = CancelToken::new();
        let (trip, visits) = tripwire(100, &token);
        FILE_QUERY.with(|q| *q.borrow_mut() = Some(trip.query));
        let p = percolate(&index, &[file_due(1, &node, true)], 10, ALL, 0, &token).unwrap();
        FILE_QUERY.with(|q| q.borrow_mut().take());
        assert!(p.stopped && p.more() && p.matched.is_empty() && p.failed.is_empty());
        let seen = visits.load(Ordering::Relaxed);
        assert!((100..=per as usize).contains(&seen), "{seen} files visited");
        assert_eq!(index.cache_usage().file_set_entries, 0);
    }

    /// The run's first search, not stoppable, keeps its file scan whole
    /// though the token stops partway: a run that starts one finishes
    /// one, and the next search isn't run.
    #[test]
    fn the_first_search_keeps_its_file_scan_whole() {
        let (index, _) = index_with(10, 1);
        let per = u64::from(CHECK_EVERY);
        append_files(&index, 1..11, per);
        // The exclusion keeps it on the file index (a bare range is the
        // torrent index\'s bucket terms, X-search-files-5).
        let files = parse("file:(size:>0 -zzqxnever)").unwrap();
        let plain = parse("Common").unwrap();
        let due = [file_due(1, &files, false), file_due(2, &plain, false)];
        let token = CancelToken::new();
        let (trip, visits) = tripwire(100, &token);
        FILE_QUERY.with(|q| *q.borrow_mut() = Some(trip.query));
        let p = percolate(&index, &due, 10, ALL, 0, &token).unwrap();
        FILE_QUERY.with(|q| q.borrow_mut().take());
        assert!(token.is_stopped());
        assert!(visits.load(Ordering::Relaxed) >= 10 * per as usize);
        assert_eq!(p.matched.len(), 1);
        assert_eq!(p.matched[0].id, 1);
        assert_eq!(p.matched[0].count, 10);
        assert!(p.stopped);
    }

    /// A broad file clause that would take minutes stops at the run's
    /// budget once a search has completed; the first stays whole.
    #[test]
    fn an_over_budget_file_scan_stops_promptly() {
        let (index, _) = index_with(10, 1);
        append_files(&index, 1..11, 10_000);
        let plain = parse("Common").unwrap();
        // The exclusion keeps it on the file index (a bare range is the
        // torrent index\'s bucket terms, X-search-files-5).
        let files = parse("file:(size:>0 -zzqxnever)").unwrap();
        let due = [file_due(1, &plain, false), file_due(2, &files, false)];
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                // 100,000 files at 200 µs each: 20 s, far past the budget.
                let q = slow(&index, Duration::from_micros(200)).query;
                FILE_QUERY.with(|f| *f.borrow_mut() = Some(q));
                let token = CancelToken::new().with_budget(Duration::from_millis(200));
                let p = percolate(&index, &due, 10, ALL, 0, &token);
                FILE_QUERY.with(|f| f.borrow_mut().take());
                let _ = tx.send(p);
            });
            let p = rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the run stops within its budget")
                .unwrap();
            assert!(p.stopped);
            assert_eq!(p.matched.len(), 1);
            assert_eq!(p.matched[0].id, 1);
        });
        assert_eq!(index.cache_usage().file_set_entries, 0);
    }

    #[test]
    fn an_empty_index_matches_nothing() {
        let index = SearchIndex::in_memory().unwrap();
        let p = run(&index, "x", 0, 100, ALL);
        assert_eq!(p.snapshot_max, 0);
        assert!(p.matched.is_empty());
    }

    #[test]
    fn top_keeps_the_highest() {
        assert_eq!(top([5, 1, 9, 3], 2), (vec![9, 5], true));
        assert_eq!(top([5, 1], 2), (vec![5, 1], false));
        assert_eq!(top([5], 0), (vec![], true));
        assert_eq!(top(std::iter::empty(), 3), (vec![], false));
    }
}
