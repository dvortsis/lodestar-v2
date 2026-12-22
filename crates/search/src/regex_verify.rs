//! Regex search's back half (architecture §8 and §3, plan 2026-11-05
//! RX-1): a `/…/` clause runs its trigram [`Plan`] on `name_trigram` as a
//! prefilter, then verifies each candidate's stored `name` with `regex`,
//! under a hard time budget.
//!
//! - **The prefilter** is `marker OR plan` ([`crate::doc::TRIGRAM_MARKER`]):
//!   the field holds the grams of a name's first
//!   [`crate::doc::TRIGRAM_PREFIX_BYTES`] only, so a longer name always
//!   reaches the verifier. It runs only when the field is complete in
//!   the snapshot (`Cx::trigrams`); otherwise every name is verified.
//! - **The verifier** compiles [`Pattern::verify_pattern`] with Unicode
//!   on, `regex`'s size and lazy-DFA limits spelled out
//!   ([`SIZE_LIMIT`], [`DFA_SIZE_LIMIT`]), so it matches exactly what was
//!   planned. A pattern `regex` still refuses matches nothing.
//! - **The budget** (S8-11). Every clause of one search verifies against
//!   one deadline, [`VERIFY_BUDGET`] from the search's first regex
//!   compile ([`crate::CancelToken::regex_deadline`]), so planning and
//!   compiling count too, and so do the search's facet variants and
//!   recovery passes. A query holds at most
//!   [`crate::query::MAX_REGEX_CLAUSES`] clauses, so one search plans and
//!   compiles at most that many patterns, each bounded by RX-0's limits.
//! - **Verifying.** [`seal`] verifies every segment of a searcher under
//!   the *pass's* cancel token, before the pass runs; a pass that didn't
//!   seal verifies a segment when it first reaches it, under the deadline
//!   only (never under the token of the request that compiled the query,
//!   which may be long gone). Each segment's matches are kept (a sorted
//!   id list, or a bitset when that's smaller), so every pass over one
//!   compiled query sees one answer. A stop leaves the clause **partial**
//!   ([`stopped`]): what was verified, never a silent truncation, for the
//!   UI's "Stopped after 2 s" with a ≈ count.
//! - **A lease** seals its snapshot and then [`release`]s the verifiers
//!   and prefilters: it keeps only the verified matches, whose size
//!   [`retained_bytes`] reports for the lease limits (S8-10).
//! - **Only what the rest of the query keeps** (X-regex-lazy-verify). A
//!   clause verifies the prefilter's candidates within its [`Scope`]: the
//!   query's other required clauses around it, which
//!   [`crate::compile`] compiles a second time for it. A name outside
//!   them can't be in the results whatever the pattern says, so the
//!   results are the same as verifying every candidate, and `word /x/`
//!   verifies only the names `word` keeps. Facet variants and the stem
//!   fallback reuse a lease's clauses as they are ([`Shared`]); a lease
//!   that found nothing [`widen`]s its clauses to every candidate, so
//!   recovery's counts do too. A clause whose scope a kept one doesn't
//!   cover extends it: it verifies only the candidates the kept
//!   clause's scope left out, under what's left of the same deadline.
//!   [`seal_where`] narrows a percolation run's clauses by its range too.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ::regex::{Regex, RegexBuilder};
use tantivy::index::SegmentId;
use tantivy::query::{
    AllQuery, BooleanQuery, ConstScorer, EmptyScorer, EnableScoring, Explanation, Occur, Query,
    Scorer, TermQuery, Weight,
};
use tantivy::schema::{Field, IndexRecordOption, Value};
use tantivy::{
    BitSet, DocId, DocSet, Score, Searcher, SegmentReader, TERMINATED, TantivyDocument, Term,
};

use crate::CancelToken;
use crate::regex::{Pattern, Plan};
use crate::regex_permit::Permits;

/// How long one search's regex clauses may plan, compile and verify,
/// together (§3: p95 < 500 ms; the UI says "Stopped after 2 s"). Past it
/// the clauses not done are partial.
pub const VERIFY_BUDGET: Duration = Duration::from_secs(2);
/// The budget a search's first regex compile starts
/// ([`VERIFY_BUDGET`], or a shorter one tests set on their thread with
/// [`set_budget_on_this_thread`]).
pub(crate) fn budget() -> Duration {
    BUDGET.with(std::cell::Cell::get).unwrap_or(VERIFY_BUDGET)
}

thread_local! {
    static BUDGET: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    static CANCEL_AT_SEAL: std::cell::RefCell<Option<(CancelToken, usize)>> =
        const { std::cell::RefCell::new(None) };
}

thread_local! {
    static STOP_AT_SEAL: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    static EAGER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    static STOP_AFTER: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// For tests only (no production caller): with `true`, queries compiled
/// and sealed on this thread verify every prefilter candidate, as before
/// X-regex-lazy-verify, so tests can compare the two.
#[doc(hidden)]
pub fn eager_on_this_thread(eager: bool) {
    EAGER.with(|e| e.set(eager));
}

/// Whether this thread verifies eagerly ([`eager_on_this_thread`]).
pub(crate) fn eager() -> bool {
    EAGER.with(std::cell::Cell::get)
}

/// For tests only (no production caller): with `Some(n)`, each segment's
/// verify on this thread stops after `n` candidates, as one out of time
/// does: a stop by work rather than by the clock, so a test can tell a
/// verify that does less work from one that does more.
#[doc(hidden)]
pub fn stop_after_candidates_on_this_thread(n: Option<u32>) {
    STOP_AFTER.with(|c| c.set(n));
}

/// For tests only: with `Some(skip)`, after `skip` more [`seal`]s on
/// this thread, the next one finds its budget spent, as a search's last
/// pass would after its earlier ones used it up: what it would verify
/// stays unverified, and its clauses stop. Clauses already verified
/// (shared ones) are kept. `None` disarms it.
#[doc(hidden)]
pub fn stop_at_seal_on_this_thread(skip: Option<usize>) {
    STOP_AT_SEAL.with(|c| c.set(skip));
}

/// For tests only: after `skip` more [`seal`]s on this thread, cancel
/// `token` as the next one starts, as a run's budget running out
/// mid-verify would (`api`'s live queries).
#[doc(hidden)]
pub fn cancel_at_seal_on_this_thread(token: CancelToken, skip: usize) {
    CANCEL_AT_SEAL.with(|t| *t.borrow_mut() = Some((token, skip)));
}

/// For tests only (no production caller), here and in the crates that
/// percolate (`lodestar`): the budget searches compiled on this thread
/// start, `None` for [`VERIFY_BUDGET`]. A `Duration::ZERO` makes every
/// verify stop.
#[doc(hidden)]
pub fn set_budget_on_this_thread(budget: Option<Duration>) {
    BUDGET.with(|b| b.set(budget));
}

/// `regex`'s compiled-program limit, its default spelled out: the planner's
/// estimate ([`crate::regex::MAX_COMPILED_WEIGHT`]) refuses most patterns
/// over it first; this is the backstop.
pub const SIZE_LIMIT: usize = 10 << 20;
/// `regex`'s lazy-DFA cache limit, its default spelled out. Past it the
/// engine falls back to a slower one; it never grows past it.
pub const DFA_SIZE_LIMIT: usize = 2 << 20;
/// Candidates verified between two looks at the clock and the token.
const CHECK_EVERY: u32 = 64;
/// Docstore blocks each segment's verifier keeps decompressed: names are
/// read in document order, so one is enough to read a block once; a few
/// more cost little.
const STORE_BLOCKS: usize = 4;
/// What [`retained_bytes`] charges a clause, and each segment it holds
/// matches for, beyond the matches themselves.
const CLAUSE_OVERHEAD: usize = 256;
const SEGMENT_OVERHEAD: usize = 64;

type Q = Box<dyn Query>;

/// A pattern's verifier: `None` when `regex` refuses it (its own size
/// limit), which then matches nothing.
pub(crate) fn verifier(pattern: &Pattern) -> Option<Regex> {
    RegexBuilder::new(&pattern.verify_pattern())
        .unicode(true)
        .size_limit(SIZE_LIMIT)
        .dfa_size_limit(DFA_SIZE_LIMIT)
        .build()
        .ok()
}

/// The plan as a query on `field`; `None` for [`Plan::All`] (no
/// constraint). Plans are at most [`crate::regex::MAX_PLAN_NODES`] nodes,
/// so the recursion is bounded.
pub(crate) fn plan_query(plan: &Plan, field: Field) -> Option<Q> {
    Some(match plan {
        Plan::All => return None,
        Plan::Nothing => Box::new(tantivy::query::EmptyQuery),
        Plan::Gram(g) => Box::new(TermQuery::new(
            Term::from_field_text(field, g),
            IndexRecordOption::Basic,
        )),
        Plan::And(kids) | Plan::Or(kids) => {
            let occur = if matches!(plan, Plan::And(_)) {
                Occur::Must
            } else {
                Occur::Should
            };
            let mut clauses = Vec::with_capacity(kids.len());
            for k in kids {
                match plan_query(k, field) {
                    Some(q) => clauses.push((occur, q)),
                    // An OR with an unconstrained child is unconstrained;
                    // an AND just drops it. (The planner never nests
                    // `All`, but a stored plan isn't trusted to.)
                    None if occur == Occur::Should => return None,
                    None => {}
                }
            }
            if clauses.is_empty() {
                return None;
            }
            Box::new(BooleanQuery::new(clauses))
        }
    })
}

/// One clause of a [`Scope`]: a required clause of the query around a
/// `/…/` clause (`Must`), or an excluded one (`MustNot`), as compiled,
/// with a key that names it ([`crate::compile`] writes the node it was
/// compiled from, with what its compile depended on). Compiled once per
/// conjunction a compile walks, and shared (not copied) by every `/…/`
/// clause in it, so a lease holds at most one extra compile of its
/// clauses however many patterns it has (security review, low 2).
#[derive(Clone)]
pub(crate) struct ScopeItem {
    pub(crate) occur: Occur,
    pub(crate) query: Arc<dyn Query>,
    pub(crate) key: Arc<str>,
}

/// What a `/…/` clause verifies within (X-regex-lazy-verify): the other
/// clauses a match must also pass, all of them, so a name outside them
/// is never in the results whatever the pattern says. Empty: every
/// candidate. Each item is a clause the query holds itself, compiled
/// the same way, so verifying within it changes no result, only the
/// work.
#[derive(Default)]
pub(crate) struct Scope {
    items: Vec<(Occur, Arc<dyn Query>)>,
    /// The items' keys, sorted, without repeats.
    keys: Vec<Arc<str>>,
}

impl Scope {
    pub(crate) fn of(items: &[ScopeItem]) -> Scope {
        let mut keys: Vec<Arc<str>> = items.iter().map(|i| i.key.clone()).collect();
        keys.sort_unstable();
        keys.dedup();
        Scope {
            items: items.iter().map(|i| (i.occur, i.query.clone())).collect(),
            keys,
        }
    }

    /// Whether a clause verified within `self` has verified everything
    /// within `narrower`: each of `self`'s clauses is one of
    /// `narrower`'s, so `narrower` keeps no name `self` doesn't.
    fn covers(&self, narrower: &Scope) -> bool {
        self.keys
            .iter()
            .all(|k| narrower.keys.binary_search(k).is_ok())
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The names the scope keeps, as one query; `None` when it keeps
    /// them all.
    fn query(&self) -> Option<Q> {
        conjunction(
            self.items
                .iter()
                .map(|(o, q)| (*o, q.box_clone()))
                .collect(),
        )
    }

    /// What the scope holds beyond its shared queries: its keys and an
    /// overhead an item. (The queries are shared by the clauses of one
    /// compile, and no larger than the query the lease holds anyway.)
    fn bytes(&self) -> usize {
        self.keys.iter().map(|k| k.len()).sum::<usize>() + self.items.len() * SEGMENT_OVERHEAD
    }
}

/// `clauses` all required (or excluded) as one query; `None` for none.
fn conjunction(mut clauses: Vec<(Occur, Q)>) -> Option<Q> {
    match clauses.as_slice() {
        [] => None,
        [(Occur::Must, _)] => clauses.pop().map(|(_, q)| q),
        _ => {
            // Exclusions alone match nothing in Tantivy: they exclude
            // from everything.
            if !clauses.iter().any(|(o, _)| *o == Occur::Must) {
                clauses.push((Occur::Must, Box::new(AllQuery)));
            }
            Some(Box::new(BooleanQuery::new(clauses)))
        }
    }
}

/// A `/…/` clause: the names `pattern` matches, the candidates narrowed
/// by `prefilter` when there is one, and by its [`Scope`].
#[derive(Clone)]
pub(crate) struct RegexQuery {
    source: String,
    name: Field,
    trigram: Option<Field>,
    state: Arc<State>,
}

/// The verifier and the prefilter, built on first use: the compiler may
/// build a clause it then drops, and a pattern costs milliseconds to
/// plan and compile.
struct Prepared {
    /// `None` when the pattern is refused (a stored query may hold one):
    /// it matches nothing.
    verifier: Option<Regex>,
    /// `None`: verify every name.
    prefilter: Option<Q>,
}

enum Prep {
    Unbuilt,
    Ready(Arc<Prepared>),
    /// Dropped by [`release`]: every segment the clause will see is
    /// verified.
    Released,
}

/// One segment's verified matches, in the smaller of two forms.
#[derive(Clone)]
enum Matches {
    /// Ascending ids: 4 bytes a match.
    Sparse(Vec<DocId>),
    /// A bit per document: `max_doc / 8` bytes.
    Dense(BitSet),
}

impl Matches {
    /// Adds `doc` (ascending, below `max_doc`), switching to a bitset
    /// once the ids would take more room than one.
    fn insert(&mut self, doc: DocId, max_doc: DocId) {
        match self {
            Matches::Sparse(ids) => {
                let dense = (max_doc as usize).div_ceil(64) * 8;
                if (ids.len() + 1) * 4 > dense {
                    let mut set = BitSet::with_max_value(max_doc);
                    for id in ids.iter() {
                        set.insert(*id);
                    }
                    set.insert(doc);
                    *self = Matches::Dense(set);
                } else {
                    ids.push(doc);
                }
            }
            Matches::Dense(set) => {
                set.insert(doc);
            }
        }
    }

    fn bytes(&self) -> usize {
        SEGMENT_OVERHEAD
            + match self {
                Matches::Sparse(ids) => ids.capacity() * 4,
                Matches::Dense(set) => (set.max_value() as usize).div_ceil(64) * 8,
            }
    }

    fn is_empty(&self) -> bool {
        match self {
            Matches::Sparse(ids) => ids.is_empty(),
            Matches::Dense(set) => set.len() == 0,
        }
    }

    /// The matches, ascending.
    fn docs(&self) -> Box<dyn Iterator<Item = DocId> + '_> {
        match self {
            Matches::Sparse(ids) => Box::new(ids.iter().copied()),
            Matches::Dense(set) => {
                let buckets = set.max_value().div_ceil(64);
                Box::new((0..buckets).flat_map(move |b| {
                    let mut bits = u64::from_le_bytes(set.tinyset(b).into_bytes());
                    std::iter::from_fn(move || {
                        (bits != 0).then(|| {
                            let low = bits.trailing_zeros();
                            bits &= bits - 1;
                            b * 64 + low
                        })
                    })
                }))
            }
        }
    }
}

/// What every pass over one clause shares.
struct State {
    /// The search's regex deadline ([`crate::CancelToken::regex_deadline`]).
    deadline: Instant,
    prepared: Mutex<Prep>,
    partial: AtomicBool,
    /// Each segment's verified matches.
    done: Mutex<HashMap<SegmentId, Arc<Matches>>>,
    /// The verify permits each segment's verify takes one of first
    /// (X-regex-permit).
    permits: Arc<Permits>,
    /// What each segment's matches are complete within: emptied once
    /// [`widen`] has verified every candidate.
    scope: Mutex<Arc<Scope>>,
    /// A kept clause for the same pattern, verified within a scope that
    /// doesn't cover this one's ([`Shared::get`]): each segment it
    /// verified is read from it, and only what its scope left out is
    /// verified here. Dropped by [`release`].
    base: Mutex<Option<RegexQuery>>,
    /// Verified within more than its scope (a percolation run's range,
    /// [`seal_where`]): its matches are complete only there, so it's
    /// never reused ([`Shared::of`]).
    sealed_within: AtomicBool,
}

/// The candidates a segment's verify walks ([`RegexQuery::candidates`]).
struct Candidates {
    /// The prefilter's within the scope; `None`: every document.
    all: Option<Box<dyn Weight>>,
    /// The same, less what the base clause's scope keeps (it verified
    /// those): only with a base.
    fresh: Option<Box<dyn Weight>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl std::fmt::Debug for RegexQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegexQuery")
            .field("pattern", &self.source)
            .field("prefilter", &self.trigram.is_some())
            .field("scope", &self.scope().keys)
            .finish()
    }
}

impl RegexQuery {
    /// The clause for `pattern` on the stored `name` field, verifying
    /// until `deadline`, within `scope`. `trigram` is `name_trigram` when
    /// it's complete in the snapshot searched (a prefilter on a field
    /// still being filled would drop names it hasn't reached), else
    /// `None`: every name is then verified. Each segment's verify takes
    /// one of `permits` first. `base` is a kept clause for the same
    /// pattern whose scope doesn't cover `scope` ([`Shared::get`]).
    pub(crate) fn new(
        pattern: &str,
        name: Field,
        trigram: Option<Field>,
        deadline: Instant,
        permits: Arc<Permits>,
        scope: Scope,
        base: Option<RegexQuery>,
    ) -> RegexQuery {
        RegexQuery {
            source: pattern.to_owned(),
            name,
            trigram,
            state: Arc::new(State {
                deadline,
                prepared: Mutex::new(Prep::Unbuilt),
                partial: AtomicBool::new(false),
                done: Mutex::default(),
                permits,
                scope: Mutex::new(Arc::new(scope)),
                base: Mutex::new(base),
                sealed_within: AtomicBool::new(false),
            }),
        }
    }

    /// What the clause's matches are complete within.
    fn scope(&self) -> Arc<Scope> {
        lock(&self.state.scope).clone()
    }

    fn out_of_time(&self, cancel: Option<&CancelToken>) -> bool {
        Instant::now() >= self.state.deadline || cancel.is_some_and(CancelToken::is_stopped)
    }

    fn stop(&self) {
        self.state.partial.store(true, Ordering::Relaxed);
    }

    /// The verifier and prefilter; `None` once [`release`]d.
    fn prepared(&self) -> Option<Arc<Prepared>> {
        let mut prep = lock(&self.state.prepared);
        match &*prep {
            Prep::Ready(p) => return Some(p.clone()),
            Prep::Released => return None,
            Prep::Unbuilt => {}
        }
        let built = Arc::new(self.build());
        *prep = Prep::Ready(built.clone());
        Some(built)
    }

    fn build(&self) -> Prepared {
        let nothing = || Prepared {
            verifier: None,
            prefilter: Some(Box::new(tantivy::query::EmptyQuery) as Q),
        };
        // Out of time before planning: nothing is planned or compiled,
        // and the clause is partial.
        if self.out_of_time(None) {
            self.stop();
            return nothing();
        }
        // Checked again here: the node may not come from the parser.
        let Ok(pattern) = crate::regex::parse(&self.source) else {
            return nothing();
        };
        let prefilter = match (pattern.plan(), self.trigram) {
            // Nothing can match: no candidate at all.
            (Plan::Nothing, _) => Some(Box::new(tantivy::query::EmptyQuery) as Q),
            (plan, Some(field)) => plan_query(plan, field).map(|q| {
                let marker: Q = Box::new(TermQuery::new(
                    Term::from_field_text(field, crate::doc::TRIGRAM_MARKER),
                    IndexRecordOption::Basic,
                ));
                Box::new(BooleanQuery::new(vec![
                    (Occur::Should, marker),
                    (Occur::Should, q),
                ])) as Q
            }),
            (_, None) => None,
        };
        Prepared {
            verifier: verifier(&pattern),
            prefilter,
        }
    }

    /// Whether the budget or a pass's cancel token stopped this clause
    /// (or the clause it extends) before it had verified every
    /// candidate.
    pub(crate) fn stopped(&self) -> bool {
        self.state.partial.load(Ordering::Relaxed)
            || lock(&self.state.base)
                .as_ref()
                .is_some_and(RegexQuery::stopped)
    }

    /// The candidates of each segment's verify: the prefilter's within
    /// the scope and `within` (a seal's more), and, with a base, those
    /// less the base's scope. `None` once released.
    fn candidates(
        &self,
        prepared: Option<&Prepared>,
        scoring: EnableScoring<'_>,
        within: &[(Occur, Q)],
    ) -> tantivy::Result<Option<Candidates>> {
        let Some(prepared) = prepared else {
            return Ok(None);
        };
        // The candidates only select: no scores.
        let unscored = match scoring.searcher() {
            Some(s) => EnableScoring::disabled_from_searcher(s),
            None => EnableScoring::disabled_from_schema(scoring.schema()),
        };
        let mut clauses: Vec<(Occur, Q)> = Vec::new();
        if let Some(p) = &prepared.prefilter {
            clauses.push((Occur::Must, p.box_clone()));
        }
        let scope = self.scope();
        for (o, q) in &scope.items {
            clauses.push((*o, q.box_clone()));
        }
        for (o, q) in within {
            clauses.push((*o, q.box_clone()));
        }
        let all = conjunction(clauses.iter().map(|(o, q)| (*o, q.box_clone())).collect())
            .map(|q| q.weight(unscored))
            .transpose()?;
        let skip = lock(&self.state.base)
            .as_ref()
            .and_then(|b| b.scope().query());
        let fresh = match skip {
            Some(skip) => {
                clauses.push((Occur::MustNot, skip));
                conjunction(clauses)
                    .map(|q| q.weight(unscored))
                    .transpose()?
            }
            None => None,
        };
        Ok(Some(Candidates { all, fresh }))
    }

    /// This segment's matches when they're known: verified already, by
    /// this clause or any clone of it.
    fn done(&self, id: SegmentId) -> Option<Arc<Matches>> {
        lock(&self.state.done).get(&id).cloned()
    }

    /// This segment's matches, verified now (under `cancel`, when the
    /// pass gives one) or by an earlier pass.
    fn matches(
        &self,
        prepared: Option<&Prepared>,
        candidates: Option<&Candidates>,
        reader: &SegmentReader,
        cancel: Option<&CancelToken>,
    ) -> tantivy::Result<Arc<Matches>> {
        let id = reader.segment_id();
        if let Some(set) = self.done(id) {
            return Ok(set);
        }
        let set = Arc::new(match (prepared, candidates) {
            (Some(p), Some(c)) => self.verify(p, c, reader, cancel)?,
            // Released, yet a segment wasn't sealed: never, since a lease
            // seals its whole snapshot. Reported as a stop, not answered
            // as "nothing".
            _ => {
                debug_assert!(false, "a released regex clause met a new segment");
                self.stop();
                Matches::Sparse(Vec::new())
            }
        });
        // Two passes may race on one segment, such as an unsealed sorted
        // search's parallel pieces of it: both verify (accepted: it only
        // happens outside a lease, within one budget), and the first kept
        // wins, so every pass sees one answer.
        Ok(lock(&self.state.done).entry(id).or_insert(set).clone())
    }

    fn verify(
        &self,
        prepared: &Prepared,
        candidates: &Candidates,
        reader: &SegmentReader,
        cancel: Option<&CancelToken>,
    ) -> tantivy::Result<Matches> {
        let max = reader.max_doc();
        // What the base clause verified of this segment, if it did: only
        // the candidates its scope left out are verified here.
        let base = lock(&self.state.base)
            .as_ref()
            .and_then(|b| b.done(reader.segment_id()));
        let Some(re) = &prepared.verifier else {
            return Ok(union(base.as_deref(), Matches::Sparse(Vec::new()), max));
        };
        #[cfg(test)]
        tests::VERIFIED_ON
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((self.source.clone(), std::thread::current().id()));
        let weight = match (&base, &candidates.fresh) {
            (Some(_), Some(fresh)) => Some(fresh),
            _ => candidates.all.as_ref(),
        };
        let (found, whole) = self.walk(re, weight.map(AsRef::as_ref), reader, cancel)?;
        if !whole {
            self.stop();
        }
        Ok(union(base.as_deref(), found, max))
    }

    /// Verifies `weight`'s candidates in `reader` (every document for
    /// `None`) until the deadline or `cancel`: the matches found, and
    /// whether every candidate was verified. The clock and a permit come
    /// before the candidates' scorer is built, so no work is done past the
    /// deadline or beside the permits (security review, low 1); a
    /// segment with no candidate gives its permit back at once.
    fn walk(
        &self,
        re: &Regex,
        weight: Option<&dyn Weight>,
        reader: &SegmentReader,
        cancel: Option<&CancelToken>,
    ) -> tantivy::Result<(Matches, bool)> {
        let max = reader.max_doc();
        if self.out_of_time(cancel) {
            return Ok((Matches::Sparse(Vec::new()), false));
        }
        // At most a few segments verify at once, process-wide
        // (X-regex-permit). Waiting spends this clause's budget; a verify
        // that gets no permit in time stops as one out of time does. The
        // permit goes back when this returns, or unwinds.
        let Some(_permit) = self.state.permits.acquire(self.state.deadline, cancel) else {
            return Ok((Matches::Sparse(Vec::new()), false));
        };
        let mut walk = weight.map(|w| w.scorer(reader, 1.0)).transpose()?;
        // The first candidate: with none, every one is verified.
        let first = walk.as_ref().map_or(0, |w| w.doc());
        if first >= max {
            return Ok((Matches::Sparse(Vec::new()), true));
        }
        let store = reader.get_store_reader(STORE_BLOCKS)?;
        let alive = reader.alive_bitset();
        let stop_after = STOP_AFTER.with(std::cell::Cell::get);
        // Ids until they'd outgrow a bitset, then the bitset: never more
        // than the smaller of the two while verifying, either.
        let mut found = Matches::Sparse(Vec::new());
        let mut n = 0u32;
        let mut check = |doc: DocId| -> tantivy::Result<bool> {
            n += 1;
            if (n.is_multiple_of(CHECK_EVERY) && self.out_of_time(cancel))
                || stop_after.is_some_and(|limit| n > limit)
            {
                return Ok(false);
            }
            if alive.is_some_and(|a| !a.is_alive(doc)) {
                return Ok(true);
            }
            let d: TantivyDocument = store.get(doc)?;
            if d.get_first(self.name)
                .and_then(|v| v.as_str())
                .is_some_and(|name| re.is_match(name))
            {
                found.insert(doc, max);
            }
            Ok(true)
        };
        let mut whole = true;
        match &mut walk {
            Some(candidates) => {
                let mut doc = first;
                while doc != TERMINATED {
                    if !check(doc)? {
                        whole = false;
                        break;
                    }
                    doc = candidates.advance();
                }
            }
            None => {
                for doc in 0..max {
                    if !check(doc)? {
                        whole = false;
                        break;
                    }
                }
            }
        }
        if let Matches::Sparse(ids) = &mut found {
            ids.shrink_to_fit();
        }
        Ok((found, whole))
    }

    /// Verifies every segment of `searcher` not done yet, under `cancel`,
    /// within the scope and `within`.
    fn seal(
        &self,
        searcher: &Searcher,
        cancel: &CancelToken,
        only: &dyn Fn(&SegmentReader) -> bool,
        within: &[(Occur, Q)],
    ) -> tantivy::Result<()> {
        if !within.is_empty() {
            self.state.sealed_within.store(true, Ordering::Relaxed);
        }
        // Nothing to verify (a lease's clause reused as it is): nothing is
        // planned, so a pass after the deadline doesn't stop at planning.
        let todo = {
            let done = lock(&self.state.done);
            searcher
                .segment_readers()
                .iter()
                .any(|r| only(r) && !done.contains_key(&r.segment_id()))
        };
        if !todo {
            return Ok(());
        }
        let prepared = self.prepared();
        let candidates = self.candidates(
            prepared.as_deref(),
            EnableScoring::disabled_from_searcher(searcher),
            within,
        )?;
        for reader in searcher.segment_readers().iter().filter(|r| only(r)) {
            self.matches(
                prepared.as_deref(),
                candidates.as_ref(),
                reader,
                Some(cancel),
            )?;
        }
        Ok(())
    }

    /// Verifies the candidates the scope left out, in every segment of
    /// `searcher`, and empties the scope: the clause then holds every
    /// match of its prefilter's candidates, as verifying eagerly did, so
    /// a later compile whatever its scope reuses it as it is
    /// ([`Kept::Same`]). All or nothing: a stop (the deadline, `cancel`,
    /// no permit) leaves the clause as it was, whole within its scope,
    /// and not stopped. `false` then.
    fn widen(&self, searcher: &Searcher, cancel: &CancelToken) -> tantivy::Result<bool> {
        let scope = self.scope();
        if scope.is_empty() {
            return Ok(true);
        }
        if self.stopped() || self.state.sealed_within.load(Ordering::Relaxed) {
            return Ok(false);
        }
        // Built by the seal that verified it; never built here, where a
        // late build would stop the clause.
        let prepared = match &*lock(&self.state.prepared) {
            Prep::Ready(p) => p.clone(),
            Prep::Unbuilt | Prep::Released => return Ok(false),
        };
        let Some(re) = &prepared.verifier else {
            // A refused pattern matches nothing anywhere: nothing is left
            // out.
            *lock(&self.state.scope) = Arc::new(Scope::default());
            return Ok(true);
        };
        let mut clauses: Vec<(Occur, Q)> = Vec::new();
        if let Some(p) = &prepared.prefilter {
            clauses.push((Occur::Must, p.box_clone()));
        }
        if let Some(q) = scope.query() {
            clauses.push((Occur::MustNot, q));
        }
        let weight = conjunction(clauses)
            .map(|q| q.weight(EnableScoring::disabled_from_searcher(searcher)))
            .transpose()?;
        let mut wider = Vec::new();
        for reader in searcher.segment_readers() {
            let id = reader.segment_id();
            // Every segment was sealed first; one that wasn't isn't widened.
            let Some(had) = self.done(id) else {
                return Ok(false);
            };
            let (found, whole) = self.walk(re, weight.as_deref(), reader, Some(cancel))?;
            if !whole {
                return Ok(false);
            }
            wider.push((id, union(Some(&had), found, reader.max_doc())));
        }
        let mut done = lock(&self.state.done);
        for (id, m) in wider {
            done.insert(id, Arc::new(m));
        }
        *lock(&self.state.scope) = Arc::new(Scope::default());
        Ok(true)
    }

    /// Every segment of `searcher` not verified yet stays unverified, and
    /// the clause stops: what a pass out of budget leaves ([`seal`]'s
    /// test hook).
    fn stop_unverified(&self, searcher: &Searcher, only: &dyn Fn(&SegmentReader) -> bool) {
        let mut done = lock(&self.state.done);
        for reader in searcher.segment_readers().iter().filter(|r| only(r)) {
            if let std::collections::hash_map::Entry::Vacant(e) = done.entry(reader.segment_id()) {
                e.insert(Arc::new(Matches::Sparse(Vec::new())));
                self.stop();
            }
        }
    }

    /// Drops the verifier, the prefilter and the base (keeping its stop):
    /// every segment the clause will see is verified.
    fn release(&self) {
        *lock(&self.state.prepared) = Prep::Released;
        if let Some(base) = lock(&self.state.base).take()
            && base.stopped()
        {
            self.stop();
        }
    }

    fn retained_bytes(&self) -> usize {
        CLAUSE_OVERHEAD
            + self.source.len()
            + self.scope().bytes()
            + lock(&self.state.done)
                .values()
                .map(|m| m.bytes())
                .sum::<usize>()
            + lock(&self.state.base)
                .as_ref()
                .map_or(0, RegexQuery::retained_bytes)
    }
}

/// A segment's matches: `found`, and `base`'s when there is one, in one
/// set of the smaller form.
fn union(base: Option<&Matches>, found: Matches, max: DocId) -> Matches {
    let Some(base) = base.filter(|b| !b.is_empty()) else {
        return found;
    };
    if found.is_empty() {
        return base.clone();
    }
    let (mut a, mut b) = (base.docs().peekable(), found.docs().peekable());
    let mut out = Matches::Sparse(Vec::new());
    loop {
        let next = match (a.peek(), b.peek()) {
            (None, None) => break,
            (Some(&x), None) => {
                a.next();
                x
            }
            (None, Some(&y)) => {
                b.next();
                y
            }
            (Some(&x), Some(&y)) => {
                if x <= y {
                    a.next();
                }
                if y <= x {
                    b.next();
                }
                x.min(y)
            }
        };
        out.insert(next, max);
    }
    if let Matches::Sparse(ids) = &mut out {
        ids.shrink_to_fit();
    }
    out
}

impl Query for RegexQuery {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        let prepared = self.prepared();
        let candidates = self.candidates(prepared.as_deref(), scoring, &[])?;
        Ok(Box::new(RegexWeight {
            query: self.clone(),
            prepared,
            candidates,
        }))
    }
}

struct RegexWeight {
    query: RegexQuery,
    prepared: Option<Arc<Prepared>>,
    candidates: Option<Candidates>,
}

/// A segment's sparse matches as a doc set.
struct IdsDocSet {
    matches: Arc<Matches>,
    at: usize,
}

impl IdsDocSet {
    fn ids(&self) -> &[DocId] {
        match &*self.matches {
            Matches::Sparse(ids) => ids,
            Matches::Dense(_) => &[],
        }
    }
}

impl DocSet for IdsDocSet {
    fn advance(&mut self) -> DocId {
        self.at += 1;
        self.doc()
    }

    fn seek(&mut self, target: DocId) -> DocId {
        let ids = self.ids();
        let rest = &ids[self.at.min(ids.len())..];
        self.at += rest.partition_point(|&d| d < target);
        self.doc()
    }

    fn doc(&self) -> DocId {
        self.ids().get(self.at).copied().unwrap_or(TERMINATED)
    }

    fn size_hint(&self) -> u32 {
        u32::try_from(self.ids().len().saturating_sub(self.at)).unwrap_or(u32::MAX)
    }
}

/// A segment's dense matches as a doc set, reading the shared bitset a
/// 64-document bucket at a time.
struct DenseDocSet {
    matches: Arc<Matches>,
    bucket: u32,
    /// The current bucket's documents not yet visited.
    rest: u64,
    doc: DocId,
}

impl DenseDocSet {
    fn new(matches: Arc<Matches>) -> DenseDocSet {
        let mut d = DenseDocSet {
            matches,
            bucket: 0,
            rest: 0,
            doc: TERMINATED,
        };
        d.seek_bucket(0);
        d
    }

    fn bits(&self) -> Option<&BitSet> {
        match &*self.matches {
            Matches::Dense(bits) => Some(bits),
            Matches::Sparse(_) => None,
        }
    }

    /// Moves to the first document in bucket `from` or later.
    fn seek_bucket(&mut self, from: u32) {
        let next = self.bits().and_then(|bits| {
            let buckets = bits.max_value().div_ceil(64);
            if from >= buckets {
                return None;
            }
            let b = bits.first_non_empty_bucket(from)?;
            Some((b, u64::from_le_bytes(bits.tinyset(b).into_bytes())))
        });
        match next {
            Some((b, set)) => {
                self.bucket = b;
                self.rest = set;
                self.pop();
            }
            None => self.doc = TERMINATED,
        }
    }

    /// The lowest document left in the current bucket, else the next.
    fn pop(&mut self) {
        if self.rest == 0 {
            self.seek_bucket(self.bucket + 1);
            return;
        }
        let low = self.rest.trailing_zeros();
        self.rest &= self.rest - 1;
        self.doc = self.bucket * 64 + low;
    }
}

impl DocSet for DenseDocSet {
    fn advance(&mut self) -> DocId {
        if self.doc != TERMINATED {
            self.pop();
        }
        self.doc
    }

    fn seek(&mut self, target: DocId) -> DocId {
        if self.doc != TERMINATED && self.doc < target && target / 64 > self.bucket {
            self.seek_bucket(target / 64);
        }
        while self.doc < target {
            self.advance();
        }
        self.doc
    }

    fn doc(&self) -> DocId {
        self.doc
    }

    fn size_hint(&self) -> u32 {
        self.bits()
            .map_or(0, |b| u32::try_from(b.len()).unwrap_or(u32::MAX))
    }
}

impl Weight for RegexWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        // A pass that didn't seal: verified now, under the deadline only.
        let set = self.query.matches(
            self.prepared.as_deref(),
            self.candidates.as_ref(),
            reader,
            None,
        )?;
        if set.is_empty() {
            return Ok(Box::new(EmptyScorer));
        }
        Ok(match &*set {
            // Shared, not cloned: a lease's every page reads it.
            Matches::Dense(_) => Box::new(ConstScorer::new(DenseDocSet::new(set.clone()), boost)),
            Matches::Sparse(_) => Box::new(ConstScorer::new(
                IdsDocSet {
                    matches: set.clone(),
                    at: 0,
                },
                boost,
            )),
        })
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let mut scorer = self.scorer(reader, 1.0)?;
        if scorer.seek(doc) != doc {
            return Err(tantivy::TantivyError::InvalidArgument(format!(
                "document {doc} doesn't match the regex"
            )));
        }
        Ok(Explanation::new("regex", scorer.score()))
    }
}

/// Every `/…/` clause of `query`, looking through the boolean queries
/// [`crate::compile`] builds, which are the only ones a regex clause
/// sits in.
fn each_clause(query: &dyn Query, f: &mut dyn FnMut(&RegexQuery)) {
    if let Some(r) = query.downcast_ref::<RegexQuery>() {
        f(r);
    } else if let Some(b) = query.downcast_ref::<BooleanQuery>() {
        for (_, q) in b.clauses() {
            each_clause(q.as_ref(), f);
        }
    }
}

/// Whether `query` holds a `/…/` clause ([`each_clause`]).
pub(crate) fn holds_regex(query: &dyn Query) -> bool {
    let mut any = false;
    each_clause(query, &mut |_| any = true);
    any
}

/// A query's `/…/` clauses by pattern and prefilter field, for a query
/// compiled later on the same snapshot to reuse ([`crate::compile::Cx::regex_shared`]).
#[derive(Default)]
pub(crate) struct Shared(HashMap<(String, Option<Field>), Vec<RegexQuery>>);

/// What a query compiled later takes from [`Shared`] for a clause.
pub(crate) enum Kept {
    /// A kept clause whose scope covers the new one's: used as it is,
    /// its matches and its stop, with nothing verified again.
    Same(RegexQuery),
    /// A kept clause whose scope doesn't: the new clause extends it
    /// (its `base`), verifying only what the kept one's scope left out.
    Base(RegexQuery),
}

impl Shared {
    pub(crate) fn of(query: &dyn Query) -> Shared {
        let mut map: HashMap<_, Vec<RegexQuery>> = HashMap::new();
        each_clause(query, &mut |r| {
            // Complete only within a percolation range: never reused.
            if r.state.sealed_within.load(Ordering::Relaxed) {
                return;
            }
            let kept = map.entry((r.source.clone(), r.trigram)).or_default();
            if !kept.iter().any(|k| Arc::ptr_eq(&k.state, &r.state)) {
                kept.push(r.clone());
            }
        });
        Shared(map)
    }

    /// The kept clause for `pattern` with prefilter `trigram`, for a new
    /// clause verified within `scope`: a clone that shares its state.
    /// One whose scope covers `scope` is used as it is; otherwise one is
    /// extended. Either way a stopped one comes first, as a pattern held
    /// twice keeps a stopped clause over a whole one: nothing reusing it
    /// reports whole while the lease reports stopped.
    pub(crate) fn get(&self, pattern: &str, trigram: Option<Field>, scope: &Scope) -> Option<Kept> {
        let kept = self.0.get(&(pattern.to_owned(), trigram))?;
        let pick = |of: &mut dyn Iterator<Item = &RegexQuery>| -> Option<RegexQuery> {
            let of: Vec<&RegexQuery> = of.collect();
            of.iter()
                .find(|r| r.stopped())
                .or(of.first())
                .map(|r| (*r).clone())
        };
        if let Some(same) = pick(&mut kept.iter().filter(|r| r.scope().covers(scope))) {
            return Some(Kept::Same(same));
        }
        pick(&mut kept.iter()).map(Kept::Base)
    }
}

/// Whether any `/…/` clause of `query` stopped before verifying every
/// candidate ([`RegexQuery::stopped`]): the results are then partial.
/// The count is a lower bound, or an upper one for a negated clause.
pub(crate) fn query_stopped(query: &dyn Query) -> bool {
    let mut any = false;
    each_clause(query, &mut |r| any |= r.stopped());
    any
}

/// Verifies every segment of `searcher` for each `/…/` clause of
/// `query`, under the pass's `cancel` (S8-10 item 6: never the token of
/// the request that compiled it). Passes over `searcher` then read the
/// kept matches. A stop leaves the clause partial, not an error.
pub(crate) fn seal(
    query: &dyn Query,
    searcher: &Searcher,
    cancel: &CancelToken,
) -> crate::index::Result<()> {
    // Its clauses' scopes are what they're verified within: a lease's
    // later passes reuse them by scope ([`Shared`]).
    let out_of_budget = seal_hooks();
    seal_within(query, searcher, cancel, &|_| true, out_of_budget, false)
}

/// [`seal`] for a percolation run: the segments `only` picks (those that
/// can hold its range), and only the names the query's other top-level
/// clauses keep (its range), r17: `query` is the saved search's clauses
/// beside the range, and a clause sealed so is complete only within the
/// range, which is all the run reads.
pub(crate) fn seal_where(
    query: &dyn Query,
    searcher: &Searcher,
    cancel: &CancelToken,
    only: &dyn Fn(&SegmentReader) -> bool,
) -> crate::index::Result<()> {
    let out_of_budget = seal_hooks();
    seal_within(query, searcher, cancel, only, out_of_budget, !eager())
}

/// The tests' seal hooks ([`cancel_at_seal_on_this_thread`],
/// [`stop_at_seal_on_this_thread`]): whether this seal finds its budget
/// spent.
fn seal_hooks() -> bool {
    CANCEL_AT_SEAL.with(|t| {
        let mut t = t.borrow_mut();
        match t.take() {
            Some((token, 0)) => token.cancel(),
            Some((token, n)) => *t = Some((token, n - 1)),
            None => {}
        }
    });
    STOP_AT_SEAL.with(|c| match c.get() {
        Some(0) => {
            c.set(None);
            true
        }
        Some(n) => {
            c.set(Some(n - 1));
            false
        }
        None => false,
    })
}

/// The clauses a seal verifies a part of a query within.
type Within = Vec<(Occur, Q)>;

/// Verifies each `/…/` clause of `query` on the segments `only` picks;
/// with `narrow`, each top-level clause of `query` that holds one is
/// verified within the other top-level clauses without one too.
fn seal_within(
    query: &dyn Query,
    searcher: &Searcher,
    cancel: &CancelToken,
    only: &dyn Fn(&SegmentReader) -> bool,
    out_of_budget: bool,
    narrow: bool,
) -> crate::index::Result<()> {
    // Each top-level clause, with what it's verified within.
    let parts: Vec<(&dyn Query, Within)> =
        match query.downcast_ref::<BooleanQuery>().filter(|_| narrow) {
            Some(b) => {
                let clauses = b.clauses();
                let free: Vec<bool> = clauses
                    .iter()
                    .map(|(_, q)| !holds_regex(q.as_ref()))
                    .collect();
                clauses
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !free[*i])
                    .map(|(i, (_, q))| {
                        // Required or excluded clauses without a regex: a
                        // match passes them all. (An optional one narrows
                        // nothing.)
                        let within = clauses
                            .iter()
                            .enumerate()
                            .filter(|(j, (o, _))| *j != i && free[*j] && *o != Occur::Should)
                            .map(|(_, (o, q))| (*o, q.box_clone()))
                            .collect();
                        (q.as_ref(), within)
                    })
                    .collect()
            }
            None => vec![(query, Vec::new())],
        };
    let mut out = Ok(());
    for (part, within) in &parts {
        each_clause(*part, &mut |r| {
            if out.is_ok() {
                out = if out_of_budget {
                    r.stop_unverified(searcher, only);
                    Ok(())
                } else {
                    r.seal(searcher, cancel, only, within)
                };
            }
        });
    }
    Ok(out?)
}

/// For a lease whose search found nothing and that recovery will count
/// without each top-level clause: each `/…/` clause of `query` verifies
/// the candidates its scope left out too, within what's left of the
/// search's own budget, so every recovery count reuses it as it is and
/// verifies nothing within `recovery::RECOVERY_BUDGET`. Before
/// X-regex-lazy-verify every search verified those candidates; now only
/// one with no results does. A clause that
/// can't finish in time stays as it was, whole within its scope: the
/// search's answer is unchanged, and a recovery count that needs more
/// verifies it then (and stops, the budget being spent, as counts did
/// before when the search itself stopped).
pub(crate) fn widen(
    query: &dyn Query,
    searcher: &Searcher,
    cancel: &CancelToken,
) -> crate::index::Result<()> {
    if eager() {
        return Ok(());
    }
    let mut out = Ok(());
    let mut seen: Vec<Arc<State>> = Vec::new();
    each_clause(query, &mut |r| {
        if out.is_err() || seen.iter().any(|s| Arc::ptr_eq(s, &r.state)) {
            return;
        }
        seen.push(r.state.clone());
        out = r.widen(searcher, cancel).map(|_| ());
    });
    Ok(out?)
}

/// Drops each `/…/` clause's verifier and prefilter, keeping only its
/// verified matches: for a lease, once [`seal`] has verified its
/// snapshot.
pub(crate) fn release(query: &dyn Query) {
    each_clause(query, &mut |r| r.release());
}

/// What `query`'s `/…/` clauses keep alive: their verified matches and
/// a fixed overhead each. Zero for a query without one.
pub(crate) fn retained_bytes(query: &dyn Query) -> usize {
    let mut bytes = 0;
    each_clause(query, &mut |r| bytes += r.retained_bytes());
    bytes
}

/// Whether the search `compiled` describes was cut short by its regex
/// budget (or a pass's cancel token) on any pass so far: its hits are
/// what was verified in time, and its total a lower bound (an upper one
/// when the stopped clause is negated) (UI review 02 §5.2: "Stopped
/// after 2 s", the count marked ≈). A partial result must not be cached
/// as a complete one.
pub fn stopped(compiled: &crate::Compiled) -> bool {
    query_stopped(compiled.query.as_ref())
}

/// The scope keys of each `/…/` clause of `query`, for the compile
/// tests.
#[cfg(test)]
pub(crate) fn scope_keys(query: &dyn Query) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    each_clause(query, &mut |r| {
        out.push(r.scope().keys.iter().map(|k| k.to_string()).collect());
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tantivy::collector::DocSetCollector;
    use tantivy::{Index, IndexWriter, Searcher};

    use crate::schema::{self, Fields};

    fn index(names: &[&str]) -> (Searcher, Fields) {
        let (schema, fields) = schema::build();
        let index = Index::create_in_ram(schema);
        index
            .tokenizers()
            .register(schema::TRIGRAM_TOKENIZER, schema::trigram_analyzer());
        index.tokenizers().register(
            crate::tokenizer::NAME_TOKENIZER,
            crate::tokenizer::NameTokenizer::default(),
        );
        let mut w: IndexWriter = index.writer(15 << 20).unwrap();
        for n in names {
            let mut d = TantivyDocument::new();
            d.add_text(fields.name, n);
            if let Some(grams) = crate::doc::trigram_tokens(n) {
                d.add_pre_tokenized_text(fields.name_trigram, grams);
            }
            w.add_document(d).unwrap();
        }
        w.commit().unwrap();
        (index.reader().unwrap().searcher(), fields)
    }

    fn docs(s: &Searcher, q: &dyn Query) -> Vec<DocId> {
        let found = s.search(q, &DocSetCollector).unwrap();
        let mut out: Vec<DocId> = found.into_iter().map(|a| a.doc_id).collect();
        out.sort_unstable();
        out
    }

    fn query(pattern: &str, f: &Fields, budget: Duration) -> RegexQuery {
        RegexQuery::new(
            pattern,
            f.name,
            Some(f.name_trigram),
            Instant::now() + budget,
            Permits::new(1),
            Scope::default(),
            None,
        )
    }

    const NONE: [DocId; 0] = [];

    /// Each verify's pattern and thread, for the test that searches seal
    /// on the caller's thread.
    pub(super) static VERIFIED_ON: Mutex<Vec<(String, std::thread::ThreadId)>> =
        Mutex::new(Vec::new());

    /// X-regex-permit: a search verifies its `/…/` clauses on the
    /// caller's thread before it searches, never inside the scorers on
    /// the index's shared search threads, where a verify waiting for a
    /// permit would hold up plain searches.
    #[test]
    fn a_search_verifies_on_the_callers_thread() {
        let (index, _) = crate::testing::index_with(300, 4);
        assert!(index.segments() > 1);
        let pattern = r"\brare\b.{0}";
        let me = std::thread::current().id();
        let threads = || -> Vec<std::thread::ThreadId> {
            lock(&VERIFIED_ON)
                .iter()
                .filter(|(p, _)| p == pattern)
                .map(|(_, t)| *t)
                .collect()
        };
        let node = crate::parse(&format!("/{pattern}/")).unwrap();
        for sort in [
            crate::Sort::Relevance,
            crate::Sort::Discovered { desc: true },
        ] {
            lock(&VERIFIED_ON).clear();
            let q = index.query(&node, 0);
            let r = index.search_page(&q, sort, 10, 0).unwrap();
            assert!(r.total > 0 && !stopped(&q), "{sort:?}");
            let on = threads();
            assert_eq!(
                on.len(),
                index.segments(),
                "{sort:?}: one verify per segment"
            );
            assert!(on.iter().all(|t| *t == me), "{sort:?}: {on:?}");
        }
        lock(&VERIFIED_ON).clear();
        let q = index.query(&node, 0);
        assert!(!index.matching_ids(&q, 1000).unwrap().0.is_empty());
        assert!(threads().iter().all(|t| *t == me));
    }

    #[test]
    fn the_prefilter_keeps_long_names_and_drops_names_without_the_grams() {
        let long = format!("{}needle", "x".repeat(crate::doc::TRIGRAM_PREFIX_BYTES));
        let (s, f) = index(&["needle in front", "nothing here", &long, "needl"]);
        let q = query("needle", &f, VERIFY_BUDGET);
        let pre = q
            .prepared()
            .unwrap()
            .prefilter
            .as_ref()
            .unwrap()
            .box_clone();
        // The short names without the grams never reach the verifier;
        // the long one does, through the marker.
        assert_eq!(docs(&s, pre.as_ref()), [0, 2]);
        assert_eq!(docs(&s, &q), [0, 2]);
        assert!(!q.stopped());
        // Without the field complete, every name is verified: same answer.
        let all = RegexQuery::new(
            "needle",
            f.name,
            None,
            Instant::now() + VERIFY_BUDGET,
            Permits::new(1),
            Scope::default(),
            None,
        );
        assert!(all.prepared().unwrap().prefilter.is_none());
        assert_eq!(docs(&s, &all), [0, 2]);
    }

    /// X-regex-permit: each segment's verify takes a permit and gives it
    /// back; with none free by its deadline the clause stops, as one out
    /// of time does, and a freed permit lets the next one run.
    #[test]
    fn a_verify_takes_a_permit_and_stops_without_one() {
        let (s, f) = index(&["needle one", "other"]);
        let pool = Permits::new(1);
        let clause = |budget: Duration| {
            RegexQuery::new(
                "needle",
                f.name,
                Some(f.name_trigram),
                Instant::now() + budget,
                pool.clone(),
                Scope::default(),
                None,
            )
        };
        let whole = clause(VERIFY_BUDGET);
        assert_eq!(docs(&s, &whole), [0]);
        assert!(!whole.stopped());
        assert_eq!(pool.held(), 0, "given back");
        // Every permit busy: it waits out its (short) budget, then stops.
        let busy = pool
            .acquire(Instant::now() + Duration::from_secs(60), None)
            .unwrap();
        let cut = clause(Duration::from_millis(50));
        assert_eq!(docs(&s, &cut), NONE);
        assert!(cut.stopped());
        drop(busy);
        let after = clause(VERIFY_BUDGET);
        assert_eq!(docs(&s, &after), [0]);
        assert!(!after.stopped());
        // No permits at all: it stops at once, whatever its budget.
        let none = RegexQuery::new(
            "needle",
            f.name,
            Some(f.name_trigram),
            Instant::now() + Duration::from_secs(60),
            Permits::new(0),
            Scope::default(),
            None,
        );
        let start = Instant::now();
        assert_eq!(docs(&s, &none), NONE);
        assert!(none.stopped());
        assert!(start.elapsed() < Duration::from_secs(30));
    }

    /// A pattern twice in one query: what reuses it shares the stopped
    /// clause, not the whole one.
    #[test]
    fn shared_clauses_prefer_a_stopped_one() {
        let (s, f) = index(&["needle"]);
        let whole = query("needle", &f, VERIFY_BUDGET);
        let cut = query("needle", &f, Duration::ZERO);
        let q = BooleanQuery::new(vec![
            (Occur::Should, Box::new(whole.clone()) as Q),
            (Occur::Should, Box::new(cut.clone()) as Q),
        ]);
        let _ = docs(&s, &q);
        assert!(!whole.stopped() && cut.stopped());
        let shared = Shared::of(&q);
        let Some(Kept::Same(kept)) = shared.get("needle", Some(f.name_trigram), &Scope::default())
        else {
            panic!("an unscoped clause covers an unscoped one");
        };
        assert!(kept.stopped());
    }

    /// The shared dense doc set walks and seeks exactly the bitset's
    /// documents.
    #[test]
    fn a_dense_doc_set_reads_the_shared_bitset() {
        let max = 1000;
        let ids: Vec<DocId> = (0..max).filter(|d| d % 3 == 0 || *d == 999).collect();
        let mut m = Matches::Sparse(Vec::new());
        for id in &ids {
            m.insert(*id, max);
        }
        assert!(matches!(m, Matches::Dense(_)));
        let m = Arc::new(m);
        let mut d = DenseDocSet::new(m.clone());
        let mut got = Vec::new();
        while d.doc() != TERMINATED {
            got.push(d.doc());
            d.advance();
        }
        assert_eq!(got, ids);
        for target in [0, 1, 64, 65, 500, 998, 999, 1000] {
            let mut d = DenseDocSet::new(m.clone());
            let want = ids
                .iter()
                .copied()
                .find(|&i| i >= target)
                .unwrap_or(TERMINATED);
            assert_eq!(d.seek(target), want, "seek {target}");
        }
        let empty = Arc::new(Matches::Dense(BitSet::with_max_value(max)));
        assert_eq!(DenseDocSet::new(empty).doc(), TERMINATED);
    }

    #[test]
    fn plans_become_queries() {
        let (_, f) = index(&[]);
        assert!(plan_query(&Plan::All, f.name_trigram).is_none());
        let g = |s: &str| Plan::Gram(s.into());
        let or = Plan::Or(vec![g("abc"), Plan::All]);
        assert!(plan_query(&or, f.name_trigram).is_none());
        let and = plan_query(&Plan::And(vec![g("abc"), Plan::All]), f.name_trigram).unwrap();
        assert_eq!(
            and.downcast_ref::<BooleanQuery>().unwrap().clauses().len(),
            1
        );
    }

    #[test]
    fn an_empty_budget_stops_and_says_so_on_every_pass() {
        let (s, f) = index(&["needle", "needle two"]);
        let q = query("needle", &f, Duration::ZERO);
        assert_eq!(docs(&s, &q), NONE);
        assert!(q.stopped());
        // A clone (as a lease keeps) shares the state.
        let wrapped = BooleanQuery::new(vec![(Occur::Must, Box::new(q.clone()) as Q)]);
        assert!(query_stopped(&wrapped));
        assert_eq!(docs(&s, &wrapped), NONE);
    }

    #[test]
    fn refused_and_impossible_patterns_match_nothing() {
        let (s, f) = index(&["abc", "a(b"]);
        // A stored node isn't trusted: the planner's limits apply again.
        let long = "a".repeat(600);
        assert_eq!(docs(&s, &query(&long, &f, VERIFY_BUDGET)), NONE);
        assert_eq!(docs(&s, &query("a(b", &f, VERIFY_BUDGET)), NONE);
        assert_eq!(docs(&s, &query(r"[^\s\S]", &f, VERIFY_BUDGET)), NONE);
    }

    #[test]
    fn the_verifier_compiles_what_was_planned() {
        let p = crate::regex::parse("S0[1-9]E").unwrap();
        assert!(verifier(&p).unwrap().is_match("show.s01e02"));
        let p = crate::regex::parse("(?-i)S0").unwrap();
        assert!(!verifier(&p).unwrap().is_match("s0"));
    }

    /// A word on `name` as a scope item.
    fn word(f: &Fields, occur: Occur, w: &str) -> ScopeItem {
        ScopeItem {
            occur,
            query: Arc::new(TermQuery::new(
                Term::from_field_text(f.name, w),
                IndexRecordOption::Basic,
            )),
            key: format!("{occur:?} {w}").into(),
        }
    }

    fn scoped(
        pattern: &str,
        f: &Fields,
        items: &[ScopeItem],
        base: Option<RegexQuery>,
    ) -> RegexQuery {
        RegexQuery::new(
            pattern,
            f.name,
            Some(f.name_trigram),
            Instant::now() + VERIFY_BUDGET,
            Permits::new(1),
            Scope::of(items),
            base,
        )
    }

    /// The names `q`'s clause has verified as matching, in the one
    /// segment of these tests.
    fn kept(q: &RegexQuery) -> Vec<DocId> {
        let done = lock(&q.state.done);
        assert!(done.len() <= 1);
        done.values()
            .flat_map(|m| m.docs().collect::<Vec<_>>())
            .collect()
    }

    /// Each test that sets the work limit clears it, even when it fails.
    struct NoLimit;
    impl Drop for NoLimit {
        fn drop(&mut self) {
            stop_after_candidates_on_this_thread(None);
            eager_on_this_thread(false);
        }
    }

    /// X-regex-lazy-verify: a clause verifies only the candidates its
    /// scope keeps, so a work limit that stops it over every candidate
    /// doesn't within the scope; the scope's exclusions narrow too.
    #[test]
    fn a_scoped_clause_verifies_only_what_its_scope_keeps() {
        let _reset = NoLimit;
        let mut names: Vec<String> = (0..300).map(|i| format!("needle {i}")).collect();
        names.push("needle rare".into());
        names.push("needle rare two".into());
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (s, f) = index(&names);
        stop_after_candidates_on_this_thread(Some(5));
        let all = query("needle", &f, VERIFY_BUDGET);
        let _ = docs(&s, &all);
        assert!(all.stopped(), "300 candidates, 5 verified");
        let rare = scoped("needle", &f, &[word(&f, Occur::Must, "rare")], None);
        let _ = docs(&s, &rare);
        assert!(!rare.stopped());
        assert_eq!(kept(&rare), [300, 301]);
        let not_two = scoped(
            "needle",
            &f,
            &[
                word(&f, Occur::Must, "rare"),
                word(&f, Occur::MustNot, "two"),
            ],
            None,
        );
        let _ = docs(&s, &not_two);
        assert!(!not_two.stopped());
        assert_eq!(kept(&not_two), [300]);
        // Exclusions alone exclude from everything, not from nothing.
        stop_after_candidates_on_this_thread(None);
        let only_not = scoped("needle", &f, &[word(&f, Occur::MustNot, "rare")], None);
        assert_eq!(docs(&s, &only_not).len(), 300);
    }

    /// A clause extending a base verifies only what the base's scope left
    /// out, and its matches are both: what the base found and its own.
    #[test]
    fn an_extending_clause_verifies_only_what_its_base_left_out() {
        let _reset = NoLimit;
        let mut names: Vec<String> = (0..200).map(|i| format!("needle {i} common")).collect();
        names.extend(
            [
                "needle rare a",
                "needle rare b",
                "other rare",
                "needle wide",
            ]
            .map(String::from),
        );
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (s, f) = index(&names);
        let rare = [word(&f, Occur::Must, "rare")];
        let base = scoped("needle", &f, &rare, None);
        let _ = docs(&s, &base);
        assert_eq!(kept(&base), [200, 201]);
        // Its scope covers a narrower one: the same clause again.
        let shared = Shared::of(&base);
        let narrower = Scope::of(&[rare[0].clone(), word(&f, Occur::MustNot, "b")]);
        assert!(matches!(
            shared.get("needle", Some(f.name_trigram), &narrower),
            Some(Kept::Same(_))
        ));
        // Not a wider one: extended. Of the new scope's 3 candidates
        // (the names without `common` that have the `needle` grams), the
        // base verified 2: one is left, within a limit of 1 that stops a
        // clause verifying the whole scope.
        let wider = [word(&f, Occur::MustNot, "common")];
        let Some(Kept::Base(b)) = shared.get("needle", Some(f.name_trigram), &Scope::of(&wider))
        else {
            panic!("a wider scope extends");
        };
        stop_after_candidates_on_this_thread(Some(1));
        let alone = scoped("needle", &f, &wider, None);
        let _ = docs(&s, &alone);
        assert!(alone.stopped());
        let ext = scoped("needle", &f, &wider, Some(b));
        assert_eq!(docs(&s, &ext), [200, 201, 203]);
        assert!(!ext.stopped());
        // A stopped base stops what extends it, until released and after.
        let cut = query("needle", &f, Duration::ZERO);
        let _ = docs(&s, &cut);
        let on_cut = scoped("needle", &f, &wider, Some(cut));
        let _ = docs(&s, &on_cut);
        assert!(on_cut.stopped());
        on_cut.release();
        assert!(lock(&on_cut.state.base).is_none());
        assert!(on_cut.stopped());
    }

    /// r17: a percolation run's clauses verify only within its range,
    /// the query's other top-level clauses; such a clause is never
    /// reused. `seal` alone doesn't narrow by them.
    #[test]
    fn seal_where_narrows_by_the_other_top_level_clauses() {
        let _reset = NoLimit;
        let names: Vec<String> = (0..300).map(|i| format!("needle {i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (s, f) = index(&names);
        let range = || -> Q {
            Box::new(TermQuery::new(
                Term::from_field_text(f.name, "7"),
                IndexRecordOption::Basic,
            ))
        };
        let run = |clause: &RegexQuery| {
            BooleanQuery::new(vec![
                (Occur::Must, Box::new(clause.clone()) as Q),
                (Occur::Must, range()),
            ])
        };
        stop_after_candidates_on_this_thread(Some(5));
        let token = CancelToken::new();
        let whole = query("needle", &f, VERIFY_BUDGET);
        seal(&run(&whole), &s, &token).unwrap();
        assert!(whole.stopped());
        let narrowed = query("needle", &f, VERIFY_BUDGET);
        let q = run(&narrowed);
        seal_where(&q, &s, &token, &|_| true).unwrap();
        assert!(!narrowed.stopped());
        assert_eq!(docs(&s, &q), [7]);
        assert!(
            Shared::of(&q)
                .get("needle", Some(f.name_trigram), &Scope::default())
                .is_none()
        );
        // Eager: every candidate, as before.
        eager_on_this_thread(true);
        let eager = query("needle", &f, VERIFY_BUDGET);
        seal_where(&run(&eager), &s, &token, &|_| true).unwrap();
        assert!(eager.stopped());
    }

    /// A verify with no candidate left verifies nothing: it's whole, and
    /// gives its permit back at once. The clock and the permit come
    /// first (security review, low 1): past the deadline, or with no
    /// permit, it stops before its candidates are looked up.
    #[test]
    fn no_candidates_is_whole_and_the_permit_comes_first() {
        let (s, f) = index(&["needle one", "other"]);
        let clause = |permits: &Arc<Permits>, budget| {
            RegexQuery::new(
                "needle",
                f.name,
                Some(f.name_trigram),
                Instant::now() + budget,
                permits.clone(),
                Scope::of(&[word(&f, Occur::Must, "absent")]),
                None,
            )
        };
        let one = Permits::new(1);
        let none = clause(&one, VERIFY_BUDGET);
        assert_eq!(docs(&s, &none), NONE);
        assert!(!none.stopped());
        assert_eq!(one.held(), 0, "given back");
        let late = clause(&one, Duration::ZERO);
        assert_eq!(docs(&s, &late), NONE);
        assert!(late.stopped());
        let no_permit = clause(&Permits::new(0), VERIFY_BUDGET);
        assert_eq!(docs(&s, &no_permit), NONE);
        assert!(no_permit.stopped());
    }

    /// A widened clause holds every match of its prefilter's candidates,
    /// and its empty scope covers any: what a lease that found nothing
    /// keeps for recovery. A widening that stops changes nothing.
    #[test]
    fn widening_verifies_what_the_scope_left_out_or_nothing() {
        let _reset = NoLimit;
        let mut names: Vec<String> = (0..200).map(|i| format!("needle {i}")).collect();
        names.push("needle rare".into());
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (s, f) = index(&names);
        let token = CancelToken::new();
        let rare = [word(&f, Occur::Must, "rare")];
        let wider = Scope::of(&[word(&f, Occur::MustNot, "rare")]);
        // Stopped by work: as it was, not stopped, still scoped.
        let cut = scoped("needle", &f, &rare, None);
        seal(&cut, &s, &token).unwrap();
        stop_after_candidates_on_this_thread(Some(5));
        widen(&cut, &s, &token).unwrap();
        assert!(!cut.stopped());
        assert_eq!(kept(&cut), [200]);
        assert!(matches!(
            Shared::of(&cut).get("needle", Some(f.name_trigram), &wider),
            Some(Kept::Base(_))
        ));
        stop_after_candidates_on_this_thread(None);
        let whole = scoped("needle", &f, &rare, None);
        seal(&whole, &s, &token).unwrap();
        widen(&whole, &s, &token).unwrap();
        assert!(!whole.stopped());
        assert_eq!(kept(&whole), (0..=200).collect::<Vec<_>>());
        assert!(matches!(
            Shared::of(&whole).get("needle", Some(f.name_trigram), &wider),
            Some(Kept::Same(_))
        ));
    }

    #[test]
    fn unions_keep_both_sides_in_order_and_the_smaller_form() {
        let max = 1000;
        let sparse = |ids: &[DocId]| Matches::Sparse(ids.to_vec());
        let all = |m: &Matches| m.docs().collect::<Vec<_>>();
        let u = union(Some(&sparse(&[1, 5, 9])), sparse(&[2, 5, 999]), max);
        assert_eq!(all(&u), [1, 2, 5, 9, 999]);
        assert!(matches!(u, Matches::Sparse(_)));
        let mut dense = Matches::Sparse(Vec::new());
        for d in (0..max).step_by(2) {
            dense.insert(d, max);
        }
        assert!(matches!(dense, Matches::Dense(_)));
        let u = union(Some(&dense), sparse(&[1, 3, 998, 999]), max);
        let want: Vec<DocId> = (0..max)
            .step_by(2)
            .chain([1, 3, 999])
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        assert_eq!(all(&u), want);
        assert_eq!(all(&union(None, sparse(&[4]), max)), [4]);
        assert_eq!(all(&union(Some(&sparse(&[4])), sparse(&[]), max)), [4]);
    }
}
