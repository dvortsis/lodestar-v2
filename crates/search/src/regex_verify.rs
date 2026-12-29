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
//! - **Two threads** (X-regex-verify-speed). A verify that has checked
//!   [`HELP_AFTER`] candidates and has more to do starts a second thread,
//!   if a permit is free that no other verify waits for
//!   ([`crate::regex_permit`]). They share what's left in pieces of
//!   [`PIECE_DOCS`] documents, under the same deadline and token, and the
//!   matches are the same as one thread's. Once another verify waits for
//!   a permit, the second thread gives its own up at its next look at the
//!   clock and leaves the rest of its piece to the caller's thread. So
//!   patterns never hold more threads than there are permits, and a busy
//!   server verifies on one thread a search, as before.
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
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ::regex::{Regex, RegexBuilder};
use tantivy::index::SegmentId;
use tantivy::query::{
    AllQuery, BooleanQuery, ConstScorer, EmptyScorer, EnableScoring, Explanation, Occur, Query,
    Scorer, TermQuery, Weight,
};
use tantivy::schema::document::{DeserializeError, DocumentDeserialize, DocumentDeserializer};
use tantivy::schema::{Field, IndexRecordOption, OwnedValue};
use tantivy::store::StoreReader;
use tantivy::{BitSet, DocId, DocSet, Score, Searcher, SegmentReader, TERMINATED, Term};

use crate::CancelToken;
use crate::regex::{Pattern, Plan};
use crate::regex_permit::{Permit, Permits};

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
/// Documents in one [`Pieces`] piece: the unit two verify threads share a
/// clause's segments by. About 150 docstore blocks of names, so a block
/// read twice at a piece's edge costs nothing that shows, and one thread
/// waits at most one piece for the other at the end.
const PIECE_DOCS: DocId = 1 << 15;
/// Candidates a verify checks alone before it asks for a second thread
/// ([`RegexQuery::walk`]): about 0.15 ms of work where most names are
/// candidates, 1 to 2 ms where each is in a docstore block of its own. So
/// a selective pattern never starts a thread it wouldn't use.
const HELP_AFTER: u32 = 256;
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
    /// The verify permits a verify holds one or two of while it runs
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

/// A segment to verify, and its candidates' weight; `None`: every
/// document.
struct Part<'a> {
    reader: &'a SegmentReader,
    weight: Option<&'a dyn Weight>,
}

/// How a verify is shared out: [`PIECE_DOCS`], [`HELP_AFTER`] and
/// [`CHECK_EVERY`], smaller in the tests that share small indexes.
#[derive(Clone, Copy)]
struct Split {
    piece_docs: DocId,
    help_after: u32,
    check_every: u32,
}

fn split() -> Split {
    #[cfg(test)]
    if let Some(split) = tests::SPLIT.with(std::cell::Cell::get) {
        return split;
    }
    Split {
        piece_docs: PIECE_DOCS,
        help_after: HELP_AFTER,
        check_every: CHECK_EVERY,
    }
}

/// A verify's segments cut into pieces of [`PIECE_DOCS`] documents, which
/// its threads take one after another, in order: a thread's scorers only
/// ever move forward.
struct Pieces<'a> {
    parts: &'a [Part<'a>],
    split: Split,
    all: Vec<(usize, Range<DocId>)>,
    next: AtomicUsize,
    /// Each part's pieces not verified whole yet.
    left: Vec<AtomicUsize>,
    /// What the second thread left of its piece when it gave its permit up.
    back: Mutex<Option<(usize, Range<DocId>)>>,
    /// A piece left unverified makes the whole verify worthless
    /// ([`RegexQuery::widen`]): it ends there.
    all_or_nothing: bool,
    #[cfg(test)]
    probe: Option<tests::Probe>,
}

/// Ends the pieces when a thread's share of them fails or panics, so the
/// other doesn't go on for nothing.
struct EndUnlessDone<'a>(&'a Pieces<'a>);

impl Drop for EndUnlessDone<'_> {
    fn drop(&mut self) {
        self.0.end();
        #[cfg(test)]
        self.0.tell(tests::Step::Ended);
    }
}

impl<'a> Pieces<'a> {
    fn of(parts: &'a [Part<'a>], split: Split, all_or_nothing: bool) -> Pieces<'a> {
        let size = split.piece_docs;
        let (mut all, mut left) = (Vec::new(), Vec::new());
        for (i, part) in parts.iter().enumerate() {
            let max = part.reader.max_doc();
            let had = all.len();
            all.extend(
                (0..max)
                    .step_by(size as usize)
                    .map(|from| (i, from..max.min(from + size))),
            );
            left.push(AtomicUsize::new(all.len() - had));
        }
        Pieces {
            parts,
            split,
            all,
            next: AtomicUsize::new(0),
            left,
            back: Mutex::new(None),
            all_or_nothing,
            #[cfg(test)]
            probe: tests::PROBE.with(|p| p.borrow().clone()),
        }
    }

    #[cfg(test)]
    fn tell(&self, step: tests::Step) {
        if let Some(probe) = &self.probe {
            probe(step);
        }
    }

    /// The next piece: its part and its documents.
    fn take(&self) -> Option<(usize, Range<DocId>)> {
        self.all
            .get(self.next.fetch_add(1, Ordering::Relaxed))
            .cloned()
    }

    fn any_left(&self) -> bool {
        self.next.load(Ordering::Relaxed) < self.all.len()
    }

    /// Leaves the pieces not taken yet.
    fn end(&self) {
        self.next.store(self.all.len(), Ordering::Relaxed);
    }

    /// Makes what the second thread left of its piece the one piece to
    /// take, if it left any. Only once both threads are done: it lies
    /// behind what the caller's thread has verified since.
    fn take_back(&mut self) -> bool {
        let back = self
            .back
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let any = back.is_some();
        if let Some(piece) = back {
            self.all = vec![piece];
            self.next = AtomicUsize::new(0);
        }
        any
    }

    /// One piece of `part` had every candidate verified.
    fn verified(&self, part: usize) {
        self.left[part].fetch_sub(1, Ordering::Relaxed);
    }

    /// Whether every candidate of `part` was verified. Read once the
    /// threads are joined, which is what orders their counts before it.
    fn whole(&self, part: usize) -> bool {
        self.left[part].load(Ordering::Relaxed) == 0
    }
}

/// A part a thread is verifying.
struct OpenPart<'a> {
    reader: &'a SegmentReader,
    /// `None`: every document is a candidate.
    candidates: Option<Box<dyn Scorer>>,
    /// Opened for the first candidate: a segment with none reads nothing.
    store: Option<StoreReader>,
}

impl<'a> OpenPart<'a> {
    fn of(part: &Part<'a>) -> tantivy::Result<OpenPart<'a>> {
        Ok(OpenPart {
            reader: part.reader,
            candidates: part
                .weight
                .map(|w| w.scorer(part.reader, 1.0))
                .transpose()?,
            store: None,
        })
    }

    /// The first candidate at `target` or after it, [`TERMINATED`] for
    /// none.
    fn seek(&mut self, target: DocId) -> DocId {
        match &mut self.candidates {
            Some(c) if c.doc() < target => c.seek(target),
            Some(c) => c.doc(),
            None => target,
        }
    }

    /// The candidate after `doc`, the current one.
    fn next(&mut self, doc: DocId) -> DocId {
        match &mut self.candidates {
            Some(c) => c.advance(),
            None => doc + 1,
        }
    }

    /// Whether the segment has no candidate left.
    fn spent(&self) -> bool {
        self.candidates
            .as_ref()
            .is_some_and(|c| c.doc() == TERMINATED)
    }

    /// Whether `doc` is alive and `re` matches its stored `name`.
    fn name_matches(&mut self, name: Field, re: &Regex, doc: DocId) -> tantivy::Result<bool> {
        if self.reader.alive_bitset().is_some_and(|a| !a.is_alive(doc)) {
            return Ok(false);
        }
        let store = match &mut self.store {
            Some(store) => store,
            none => none.insert(self.reader.get_store_reader(STORE_BLOCKS)?),
        };
        let stored: Stored = store.get(doc)?;
        Ok(stored
            .0
            .iter()
            .find(|(f, _)| *f == name)
            .is_some_and(|(_, v)| matches!(v, OwnedValue::Str(s) if re.is_match(s))))
    }
}

/// A stored document's fields as they're read: the verifier reads every
/// candidate's, and a `TantivyDocument` would copy each into its own
/// buffers first.
struct Stored(Vec<(Field, OwnedValue)>);

impl DocumentDeserialize for Stored {
    fn deserialize<'de, D: DocumentDeserializer<'de>>(
        mut fields: D,
    ) -> Result<Stored, DeserializeError> {
        let mut out = Vec::with_capacity(fields.size_hint());
        while let Some(field) = fields.next_field()? {
            out.push(field);
        }
        Ok(Stored(out))
    }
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
    /// `None`: every name is then verified. A verify holds one of
    /// `permits`, or two, while it runs. `base` is a kept clause for the same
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
    ///
    /// What's kept stands for the whole segment. The candidates can hold a
    /// phrase beside the clause (its scope), and a phrase scorer built
    /// under a [`crate::seek_guard::Within`] finds only its range's
    /// matches. So a pass over a piece of a segment must never verify
    /// here: the piece's matches would be kept as the segment's. A search
    /// seals its clauses before it scans any piece ([`seal`]).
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
        self.verify(prepared, candidates, &[reader], cancel)?;
        Ok(self
            .done(id)
            .unwrap_or_else(|| Arc::new(Matches::Sparse(Vec::new()))))
    }

    /// Verifies `readers`, none of them done yet, and keeps their matches.
    /// Two passes over whole segments may race on one: both verify
    /// (accepted: it only happens outside a lease, within one budget), and
    /// the first kept wins, so every pass sees one answer.
    fn verify(
        &self,
        prepared: Option<&Prepared>,
        candidates: Option<&Candidates>,
        readers: &[&SegmentReader],
        cancel: Option<&CancelToken>,
    ) -> tantivy::Result<()> {
        let keep = |reader: &SegmentReader, set: Matches| {
            lock(&self.state.done)
                .entry(reader.segment_id())
                .or_insert_with(|| Arc::new(set));
        };
        let (Some(prepared), Some(candidates)) = (prepared, candidates) else {
            // Released, yet a segment wasn't sealed: never, since a lease
            // seals its whole snapshot. Reported as a stop, not answered
            // as "nothing".
            debug_assert!(false, "a released regex clause met a new segment");
            self.stop();
            for reader in readers {
                keep(reader, Matches::Sparse(Vec::new()));
            }
            return Ok(());
        };
        // What the base clause verified of each segment, if it did: only
        // the candidates its scope left out are verified here.
        let bases: Vec<Option<Arc<Matches>>> = {
            let base = lock(&self.state.base);
            readers
                .iter()
                .map(|r| base.as_ref().and_then(|b| b.done(r.segment_id())))
                .collect()
        };
        let found = match &prepared.verifier {
            // A refused pattern matches nothing.
            None => readers
                .iter()
                .map(|_| (Matches::Sparse(Vec::new()), true))
                .collect(),
            Some(re) => {
                let parts: Vec<Part<'_>> = readers
                    .iter()
                    .zip(&bases)
                    .map(|(reader, base)| Part {
                        reader,
                        weight: match (base, &candidates.fresh) {
                            (Some(_), Some(fresh)) => Some(fresh.as_ref()),
                            _ => candidates.all.as_deref(),
                        },
                    })
                    .collect();
                self.walk(re, &parts, cancel, false)?
            }
        };
        for ((reader, base), (found, whole)) in readers.iter().zip(&bases).zip(found) {
            if !whole {
                self.stop();
            }
            keep(reader, union(base.as_deref(), found, reader.max_doc()));
        }
        Ok(())
    }

    /// Verifies each part's candidates until the deadline or `cancel`: for
    /// each, the matches found, and whether every candidate was verified.
    /// With `all_or_nothing`, it ends at the first piece left unverified.
    ///
    /// The caller's thread takes the pieces in order; once it has checked
    /// [`HELP_AFTER`] candidates it starts a second thread for the pieces
    /// left, if a permit is to spare ([`Permits::spare`]).
    fn walk(
        &self,
        re: &Regex,
        parts: &[Part<'_>],
        cancel: Option<&CancelToken>,
        all_or_nothing: bool,
    ) -> tantivy::Result<Vec<(Matches, bool)>> {
        let mut pieces = Pieces::of(parts, split(), all_or_nothing);
        let stop_after = STOP_AFTER.with(std::cell::Cell::get);
        // The caller's thread's permit goes back when this returns, or
        // unwinds.
        let mut permit = None;
        let (mine, theirs) = std::thread::scope(|s| {
            let mut second = None;
            let mut help = || {
                // The tests' work limit counts one thread's candidates.
                if second.is_some() || stop_after.is_some() || !pieces.any_left() {
                    return;
                }
                let Some(spare) = self.state.permits.spare() else {
                    return;
                };
                let pieces = &pieces;
                // A thread the system refuses is one less: the caller's
                // carries on, and the permit goes back.
                second = std::thread::Builder::new()
                    .name("regex-verify".into())
                    .spawn_scoped(s, move || {
                        // A clone has a lazy DFA of its own: two threads on
                        // one would take turns.
                        let re = re.clone();
                        self.work(&re, pieces, cancel, &mut Some(spare), None, None)
                    })
                    .ok();
                #[cfg(test)]
                if second.is_some() {
                    pieces.tell(tests::Step::Started);
                }
            };
            let mine = self.work(
                re,
                &pieces,
                cancel,
                &mut permit,
                stop_after,
                Some(&mut help),
            );
            let theirs = second.map(|t| {
                t.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            });
            (mine, theirs)
        });
        let mut found = vec![mine?];
        found.extend(theirs.transpose()?);
        if pieces.take_back() {
            found.push(self.work(
                re,
                &pieces,
                cancel,
                &mut permit,
                stop_after,
                Some(&mut || ()),
            )?);
        }
        drop(permit);
        let mut found: Vec<_> = found.into_iter().map(Vec::into_iter).collect();
        Ok(parts
            .iter()
            .enumerate()
            .map(|(i, part)| {
                let mut all = found
                    .iter_mut()
                    .filter_map(Iterator::next)
                    .reduce(|a, b| union(Some(&b), a, part.reader.max_doc()))
                    .unwrap_or(Matches::Sparse(Vec::new()));
                if let Matches::Sparse(ids) = &mut all {
                    ids.shrink_to_fit();
                }
                (all, pieces.whole(i))
            })
            .collect())
    }

    /// One thread's share of a [`walk`](Self::walk): takes pieces until
    /// none is left, or the clock or `cancel` stops it. Its matches in each
    /// part.
    ///
    /// `help`, the caller's thread's, is called while there's work a second
    /// thread could take. The second thread has none, and comes with its
    /// permit: once another verify waits for one it ends, giving back what
    /// it hasn't verified of its piece ([`Pieces::back`]).
    ///
    /// The clock and a permit come before a part's scorer is built, so no
    /// work is done past the deadline or beside the permits (security
    /// review, low 1).
    fn work(
        &self,
        re: &Regex,
        pieces: &Pieces<'_>,
        cancel: Option<&CancelToken>,
        permit: &mut Option<Permit>,
        stop_after: Option<u32>,
        mut help: Option<&mut dyn FnMut()>,
    ) -> tantivy::Result<Vec<Matches>> {
        let second = help.is_none();
        let permits = &self.state.permits;
        let end_unless_done = EndUnlessDone(pieces);
        // Ids until they'd outgrow a bitset, then the bitset: never more
        // than the smaller of the two while verifying, either.
        let mut found: Vec<Matches> = pieces
            .parts
            .iter()
            .map(|_| Matches::Sparse(Vec::new()))
            .collect();
        let mut open: Option<(usize, OpenPart<'_>)> = None;
        // Candidates checked: in the part, and in all.
        let (mut n, mut all) = (0u32, 0u32);
        'pieces: while let Some((i, docs)) = pieces.take() {
            #[cfg(test)]
            pieces.tell(tests::Step::Took { second });
            let same = open.as_ref().filter(|(at, _)| *at == i);
            // Past the segment's last candidate there's nothing to verify,
            // so nothing to be too late for.
            if same.is_some_and(|(_, part)| part.spent()) {
                pieces.verified(i);
                continue;
            }
            let moved = same.is_none();
            if self.out_of_time(cancel) {
                break;
            }
            let part = &pieces.parts[i];
            // At most a few threads verify at once, process-wide
            // (X-regex-permit). Waiting spends this clause's budget; a
            // verify that gets no permit in time stops, as one out of time
            // does. Between two segments one that waits goes first.
            let deadline = self.state.deadline;
            *permit = match permit.take() {
                Some(held) if moved && !second => permits.take_turns(held, deadline, cancel),
                Some(held) => Some(held),
                None => permits.acquire(deadline, cancel),
            };
            if permit.is_none() {
                break;
            }
            if moved {
                #[cfg(test)]
                tests::VERIFIED_ON
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((self.source.clone(), std::thread::current().id()));
                n = 0;
                open = Some((i, OpenPart::of(part)?));
            }
            let Some((_, at)) = &mut open else { continue };
            if let Some(help) = &mut help
                && all >= pieces.split.help_after
            {
                help();
            }
            let max = part.reader.max_doc();
            let mut done = true;
            let mut doc = at.seek(docs.start);
            while doc < docs.end {
                (n, all) = (n + 1, all.saturating_add(1));
                let look = n.is_multiple_of(pieces.split.check_every);
                if (look && self.out_of_time(cancel)) || stop_after.is_some_and(|limit| n > limit) {
                    done = false;
                    break;
                }
                // The second thread only borrows a permit no one waits for.
                if look && second && permits.wanted() {
                    *lock(&pieces.back) = Some((i, doc..docs.end));
                    break 'pieces;
                }
                #[cfg(test)]
                pieces.tell(tests::Step::Checks { second });
                if at.name_matches(self.name, re, doc)? {
                    found[i].insert(doc, max);
                }
                if let Some(help) = &mut help
                    && all == pieces.split.help_after
                {
                    help();
                }
                doc = at.next(doc);
            }
            if done {
                pieces.verified(i);
            } else if pieces.all_or_nothing {
                pieces.end();
            }
            if second && permits.wanted() {
                break;
            }
        }
        std::mem::forget(end_unless_done);
        Ok(found)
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
        let todo: Vec<&SegmentReader> = {
            let done = lock(&self.state.done);
            searcher
                .segment_readers()
                .iter()
                .filter(|r| only(r) && !done.contains_key(&r.segment_id()))
                .collect()
        };
        if todo.is_empty() {
            return Ok(());
        }
        let prepared = self.prepared();
        let candidates = self.candidates(
            prepared.as_deref(),
            EnableScoring::disabled_from_searcher(searcher),
            within,
        )?;
        self.verify(
            prepared.as_deref(),
            candidates.as_ref(),
            &todo,
            Some(cancel),
        )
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
        let readers = searcher.segment_readers();
        // Every segment was sealed first; one that wasn't isn't widened.
        let Some(had) = readers
            .iter()
            .map(|r| self.done(r.segment_id()))
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(false);
        };
        let parts: Vec<Part<'_>> = readers
            .iter()
            .map(|reader| Part {
                reader,
                weight: weight.as_deref(),
            })
            .collect();
        let found = self.walk(re, &parts, Some(cancel), true)?;
        if found.iter().any(|(_, whole)| !whole) {
            return Ok(false);
        }
        let wider: Vec<(SegmentId, Matches)> = readers
            .iter()
            .zip(&had)
            .zip(found)
            .map(|((r, had), (found, _))| (r.segment_id(), union(Some(had), found, r.max_doc())))
            .collect();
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
    use proptest::prelude::*;
    use std::collections::BTreeSet;
    use std::sync::atomic::AtomicU32;
    use tantivy::collector::DocSetCollector;
    use tantivy::schema::Value;
    use tantivy::{DocAddress, Index, IndexWriter, Searcher, TantivyDocument};

    use crate::schema::{self, Fields};

    /// What a verify's threads do, told to a test's [`PROBE`] on the
    /// thread that does it. `second`: the thread a verify started.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Step {
        /// The caller's thread has started the second one.
        Started,
        /// A thread took a piece.
        Took { second: bool },
        /// A thread is about to check a candidate.
        Checks { second: bool },
        /// A thread's share failed or panicked, and ended the pieces.
        Ended,
    }

    pub(super) type Probe = Arc<dyn Fn(Step) + Send + Sync>;

    thread_local! {
        /// The split of the verifies called on this thread; `None`: the
        /// product's.
        pub(super) static SPLIT: std::cell::Cell<Option<Split>> =
            const { std::cell::Cell::new(None) };
        /// Told each step of the verifies called on this thread.
        pub(super) static PROBE: std::cell::RefCell<Option<Probe>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Verifies called on this thread share pieces of `piece_docs`
    /// documents from their `help_after`th candidate, look at the clock
    /// every `check_every`, and tell `probe`, until this is dropped.
    struct TwoThreads;
    impl TwoThreads {
        fn new(piece_docs: DocId, help_after: u32, check_every: u32, probe: Probe) -> TwoThreads {
            SPLIT.with(|c| {
                c.set(Some(Split {
                    piece_docs,
                    help_after,
                    check_every,
                }))
            });
            PROBE.with(|p| *p.borrow_mut() = Some(probe));
            TwoThreads
        }
    }
    impl Drop for TwoThreads {
        fn drop(&mut self) {
            SPLIT.with(|c| c.set(None));
            PROBE.with(|p| *p.borrow_mut() = None);
        }
    }

    /// Waits for `done`, at most 10 s.
    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::yield_now();
        }
    }

    fn index(names: &[&str]) -> (Searcher, Fields) {
        index_of(&[names], &[])
    }

    /// An index with a segment for each of `segments`, less the names in
    /// `deleted`.
    fn index_of(segments: &[&[&str]], deleted: &[&str]) -> (Searcher, Fields) {
        let (schema, fields) = schema::build();
        let index = Index::builder()
            .schema(schema)
            .settings(schema::settings())
            .create_in_ram()
            .unwrap();
        index
            .tokenizers()
            .register(schema::TRIGRAM_TOKENIZER, schema::trigram_analyzer());
        index.tokenizers().register(
            crate::tokenizer::NAME_TOKENIZER,
            crate::tokenizer::NameTokenizer::default(),
        );
        let mut w: IndexWriter = index.writer_with_num_threads(1, 15 << 20).unwrap();
        w.set_merge_policy(Box::new(tantivy::indexer::NoMergePolicy));
        for names in segments {
            for n in *names {
                let mut d = TantivyDocument::new();
                d.add_text(fields.name, n);
                // Every name twice over: `ext` holds it whole, to delete by.
                d.add_text(fields.ext, n);
                if let Some(grams) = crate::doc::trigram_tokens(n) {
                    d.add_pre_tokenized_text(fields.name_trigram, grams);
                }
                w.add_document(d).unwrap();
            }
            w.commit().unwrap();
        }
        for n in deleted {
            w.delete_term(Term::from_field_text(fields.ext, n));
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

    /// The names a segment of the shared-verify tests may hold.
    fn a_name() -> impl Strategy<Value = String> {
        let word = prop::sample::select(vec![
            "show", "rare", "needle", "Needle", "S01E02", "s1e2", "1999", "2024", "x264", "剧集",
            "é", "a", "",
        ]);
        (prop::collection::vec(word, 1..5), any::<bool>()).prop_map(|(words, long)| {
            let mut name = words.join(if long { " " } else { "." });
            if long {
                name.push_str(&"-x".repeat(crate::doc::TRIGRAM_PREFIX_BYTES / 2));
            }
            name
        })
    }

    fn a_pattern() -> impl Strategy<Value = &'static str> {
        prop::sample::select(vec![
            "needle",
            "(?-i)Needle",
            r"s\d+e\d+",
            r"(19|20)\d\d",
            r"show.{0,20}(19|20)\d\d",
            r"\brare\b",
            r"\p{Han}+",
            "^a",
            "x$",
            ".",
            "nothing here",
        ])
    }

    fn found(s: &Searcher, q: &RegexQuery) -> BTreeSet<DocAddress> {
        s.search(q, &DocSetCollector).unwrap().into_iter().collect()
    }

    /// X-regex-verify-speed: two threads find what one does, which is what
    /// reading every name finds, whatever the pattern, the segments, the
    /// deletions and the scope. Each case shares pieces of a few documents
    /// from the first candidate, and the caller's thread waits until the
    /// second has taken a piece, so both do work.
    #[test]
    fn two_threads_verify_what_one_does() {
        let helped = Arc::new(AtomicU32::new(0));
        let config = ProptestConfig::with_cases(96);
        proptest!(config, |(
            segments in prop::collection::vec(prop::collection::vec(a_name(), 1..60), 1..5),
            drop_every in 2usize..9,
            pattern in a_pattern(),
            prefilter in any::<bool>(),
            scope in 0usize..4,
            piece in 1u32..12,
            look in 1u32..5,
            // Another verify waits as soon as the second thread starts.
            busy in any::<bool>(),
        )| {
            let views: Vec<Vec<&str>> =
                segments.iter().map(|s| s.iter().map(String::as_str).collect()).collect();
            let views: Vec<&[&str]> = views.iter().map(Vec::as_slice).collect();
            let deleted: Vec<&str> = views.concat().into_iter().step_by(drop_every).collect();
            let (s, f) = index_of(&views, &deleted);
            let items = [
                vec![],
                vec![word(&f, Occur::Must, "show")],
                vec![word(&f, Occur::MustNot, "rare")],
                vec![word(&f, Occur::Must, "show"), word(&f, Occur::MustNot, "rare")],
            ];
            let clause = |permits: usize, scope: &[ScopeItem]| {
                RegexQuery::new(
                    pattern,
                    f.name,
                    prefilter.then_some(f.name_trigram),
                    Instant::now() + Duration::from_secs(60),
                    Permits::new(permits),
                    Scope::of(scope),
                    None,
                )
            };
            let token = CancelToken::new();
            let one = clause(1, &items[scope]);
            seal(&one, &s, &token).unwrap();
            let two = clause(2, &items[scope]);
            let took = Arc::new(AtomicU32::new(0));
            let waiters = Arc::new(Mutex::new(Vec::new()));
            let shared = TwoThreads::new(piece, 1, look, {
                let (took, waiters) = (took.clone(), waiters.clone());
                let pool = two.state.permits.clone();
                Arc::new(move |step| match step {
                    Step::Took { second: true } => {
                        if busy && took.load(Ordering::Relaxed) == 0 {
                            lock(&waiters).push(wait_for_a_turn(&pool));
                        }
                        took.fetch_add(1, Ordering::Relaxed);
                    }
                    Step::Started => until("the second thread takes a piece", || {
                        took.load(Ordering::Relaxed) > 0
                    }),
                    _ => {}
                })
            });
            seal(&two, &s, &token).unwrap();
            for waiter in lock(&waiters).drain(..) {
                prop_assert!(waiter.join().unwrap(), "it got its turn");
            }
            prop_assert!(!one.stopped() && !two.stopped());
            prop_assert_eq!(found(&s, &two), found(&s, &one));
            prop_assert_eq!(two.state.permits.held(), 0);
            // Every live name in the scope that matches, and no other.
            let re = verifier(&crate::regex::parse(pattern).unwrap()).unwrap();
            let within = match conjunction(
                items[scope].iter().map(|i| (i.occur, i.query.box_clone())).collect(),
            ) {
                Some(q) => q,
                None => Box::new(AllQuery),
            };
            let want: BTreeSet<DocAddress> = s
                .search(&within, &DocSetCollector)
                .unwrap()
                .into_iter()
                .filter(|a| {
                    let d: TantivyDocument = s.doc(*a).unwrap();
                    let name = d.get_first(f.name).and_then(|v| v.as_str().map(str::to_owned));
                    re.is_match(&name.unwrap())
                })
                .collect();
            prop_assert_eq!(found(&s, &two), want);
            // Widened by two threads: as a clause without a scope.
            widen(&two, &s, &token).unwrap();
            prop_assert!(two.scope().is_empty());
            drop(shared);
            for waiter in lock(&waiters).drain(..) {
                prop_assert!(waiter.join().unwrap(), "it got its turn");
            }
            prop_assert_eq!(found(&s, &two), found(&s, &clause(1, &[])));
            if took.load(Ordering::Relaxed) > 0 {
                helped.fetch_add(1, Ordering::Relaxed);
            }
        });
        let helped = helped.load(Ordering::Relaxed);
        assert!(helped > 10, "two threads verified in {helped} cases only");
    }

    /// Another search's verify, waiting for one of `pool`'s permits when
    /// this returns: whether it got one, which it gives back at once.
    fn wait_for_a_turn(pool: &Arc<Permits>) -> std::thread::JoinHandle<bool> {
        let waiter = std::thread::spawn({
            let pool = pool.clone();
            move || {
                let later = Instant::now() + Duration::from_secs(60);
                pool.acquire(later, None).is_some()
            }
        });
        until("it waits", || pool.wanted());
        waiter
    }

    /// The names of the tests below: enough pieces for both threads.
    fn many() -> Vec<String> {
        (0..4000).map(|i| format!("needle {i}")).collect()
    }

    /// X-regex-verify-speed: a cancel in the middle stops both threads,
    /// each at its next look at the token; the clause is partial, holds
    /// only true matches, and both permits go back. So does the deadline,
    /// which the two look at together ([`RegexQuery::out_of_time`]).
    #[test]
    fn a_cancel_in_the_middle_stops_both_threads() {
        let names = many();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (s, f) = index_of(&[&names[..2000], &names[2000..]], &[]);
        let token = CancelToken::new();
        let checked = Arc::new([AtomicU32::new(0), AtomicU32::new(0)]);
        let q = RegexQuery::new(
            "needle",
            f.name,
            Some(f.name_trigram),
            Instant::now() + Duration::from_secs(60),
            Permits::new(2),
            Scope::default(),
            None,
        );
        let shared = TwoThreads::new(500, 1, CHECK_EVERY, {
            let (checked, token) = (checked.clone(), token.clone());
            Arc::new(move |step| {
                let Step::Checks { second } = step else {
                    return;
                };
                // At its 10th candidate each waits for the other to be at
                // its own, then the token is cancelled.
                if checked[usize::from(second)].fetch_add(1, Ordering::Relaxed) + 1 == 10 {
                    until("both threads verify", || {
                        checked.iter().all(|c| c.load(Ordering::Relaxed) >= 10)
                    });
                    token.cancel();
                }
            })
        });
        seal(&q, &s, &token).unwrap();
        drop(shared);
        assert!(q.stopped());
        for c in checked.iter() {
            let c = c.load(Ordering::Relaxed);
            assert!((10..=10 + CHECK_EVERY).contains(&c), "checked {c}");
        }
        assert_eq!(q.state.permits.held(), 0);
        // What was verified is kept: some matches, not all 4,000.
        let kept = found(&s, &q).len();
        assert!(
            (1..=2 * (10 + CHECK_EVERY as usize)).contains(&kept),
            "{kept}"
        );
    }

    /// X-regex-verify-speed: the second thread only borrows its permit. A
    /// verify that waits for one gets it at that thread's next look at the
    /// clock, not after its piece, however slow the pattern; the first
    /// verify does what's left of the piece itself, and finishes whole.
    #[test]
    fn a_waiting_verify_gets_the_second_threads_permit() {
        let names = many();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (s, f) = index_of(&[&names], &[]);
        let pool = Permits::new(2);
        let q = RegexQuery::new(
            "needle",
            f.name,
            Some(f.name_trigram),
            Instant::now() + Duration::from_secs(60),
            pool.clone(),
            Scope::default(),
            None,
        );
        let waiter = Arc::new(Mutex::new(None));
        let (took, checked) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let shared = TwoThreads::new(1000, 1, CHECK_EVERY, {
            let (waiter, took, checked) = (waiter.clone(), took.clone(), checked.clone());
            let pool = pool.clone();
            Arc::new(move |step| match step {
                Step::Took { second: true } => {
                    assert_eq!(pool.held(), 2, "a permit a thread");
                    *lock(&waiter) = Some(wait_for_a_turn(&pool));
                    took.fetch_add(1, Ordering::Relaxed);
                }
                Step::Checks { second: true } => {
                    checked.fetch_add(1, Ordering::Relaxed);
                }
                // The caller's thread goes on only once the waiter has had
                // the permit.
                Step::Started => until("the waiter gets the permit", || {
                    took.load(Ordering::Relaxed) == 1 && !pool.wanted()
                }),
                _ => {}
            })
        });
        seal(&q, &s, &CancelToken::new()).unwrap();
        drop(shared);
        assert!(lock(&waiter).take().unwrap().join().unwrap());
        assert_eq!(took.load(Ordering::Relaxed), 1);
        assert_eq!(checked.load(Ordering::Relaxed), CHECK_EVERY - 1);
        assert!(!q.stopped());
        assert_eq!(found(&s, &q).len(), 4000);
        assert_eq!(pool.held(), 0);
    }

    /// A panic on the caller's thread ends the second one's share too:
    /// after the piece it's on, not after all of them.
    #[test]
    fn a_panic_on_one_thread_ends_the_others_share() {
        let names = many();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (s, f) = index_of(&[&names], &[]);
        let pool = Permits::new(2);
        let q = RegexQuery::new(
            "needle",
            f.name,
            Some(f.name_trigram),
            Instant::now() + Duration::from_secs(60),
            pool.clone(),
            Scope::default(),
            None,
        );
        let took = Arc::new(AtomicU32::new(0));
        let shared = TwoThreads::new(10, 1, CHECK_EVERY, {
            let (took, ended) = (took.clone(), AtomicBool::new(false));
            Arc::new(move |step| match step {
                Step::Took { second: true } => {
                    took.fetch_add(1, Ordering::Relaxed);
                    until("the caller's thread unwinds", || {
                        ended.load(Ordering::Relaxed)
                    });
                }
                Step::Started => {
                    until("the second thread takes a piece", || {
                        took.load(Ordering::Relaxed) == 1
                    });
                    panic!("a damaged block");
                }
                Step::Ended => ended.store(true, Ordering::Relaxed),
                _ => {}
            })
        });
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            seal(&q, &s, &CancelToken::new())
        }));
        drop(shared);
        assert!(panicked.is_err());
        assert_eq!(took.load(Ordering::Relaxed), 1);
        assert_eq!(pool.held(), 0);
    }

    /// Past its last candidate a segment has nothing left to be too late
    /// for: a cancel that lands there leaves the clause whole.
    #[test]
    fn a_cancel_after_the_last_candidate_leaves_the_clause_whole() {
        let mut names = many();
        names.insert(3, "wanted".into());
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (s, f) = index_of(&[&names], &[]);
        let q = query("wanted", &f, Duration::from_secs(60));
        let token = CancelToken::new();
        let shared = TwoThreads::new(100, 1000, CHECK_EVERY, {
            let token = token.clone();
            Arc::new(move |step| {
                if matches!(step, Step::Checks { .. }) {
                    token.cancel();
                }
            })
        });
        seal(&q, &s, &token).unwrap();
        drop(shared);
        assert!(!q.stopped());
        assert_eq!(kept(&q), [3]);
    }

    /// With one permit in all, or every other one busy, a verify runs on
    /// the caller's thread alone: never more threads than permits.
    #[test]
    fn without_a_permit_to_spare_a_verify_is_one_thread() {
        let names = many();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (s, f) = index_of(&[&names], &[]);
        let busy = Permits::new(2);
        let _held = busy.spare().unwrap();
        for pool in [Permits::new(1), busy] {
            let q = RegexQuery::new(
                "needle",
                f.name,
                Some(f.name_trigram),
                Instant::now() + Duration::from_secs(60),
                pool,
                Scope::default(),
                None,
            );
            let _shared = TwoThreads::new(
                100,
                1,
                CHECK_EVERY,
                Arc::new(|step| {
                    assert!(!matches!(step, Step::Started | Step::Took { second: true }));
                }),
            );
            seal(&q, &s, &CancelToken::new()).unwrap();
            assert!(!q.stopped());
            assert_eq!(found(&s, &q).len(), 4000);
        }
    }
}
