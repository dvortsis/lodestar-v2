//! A phrase query whose scorer accepts `seek_danger` behind its current
//! document (docs/decisions/2026-10-30-X-ci-health.md).
//!
//! Tantivy 0.27's `Exclude` (a `MustNot` clause) calls
//! `seek_danger(target)` on the excluded scorer with the required side's
//! candidate, and `Intersection`, `BoostQuery`, `ConstScoreQuery` and
//! `RequiredOptional` forward that call to their children (`-(a "b c")`).
//! The target can be behind the phrase's own document: a phrase that starts on a
//! later document, or one that matches nothing in the segment and is
//! already `TERMINATED`. The `DocSet` contract allows that, and the
//! default `seek_danger` answers it, but `PhraseScorer::seek_danger`
//! asserts `target >= doc()`, so a debug build panics on `-"a b"`.
//! In release the call falls through to the intersection's lead posting
//! list's default `seek_danger`, which answers correctly; the guard makes both builds
//! take the same path.
//!
//! **Within a range** ([`Within`]): a pass over part of a segment has a
//! phrase look for matches there and nowhere else. A phrase's `seek` and
//! `advance` read word positions until they find a match, so a rare one,
//! asked for a range that holds none, would read on through the rest of
//! the segment, and never look at the pass's token while it does.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::ops::Range;

use tantivy::query::{
    Bm25Weight, EmptyScorer, EnableScoring, Explanation, PhraseQuery, Query, Scorer, Weight,
};
use tantivy::{DocId, DocSet, Score, SeekDangerResult, SegmentReader, TERMINATED, Term};

use crate::cancel::CancelToken;
use crate::phrase::Walk;

/// A phrase whose scorers answer a `seek_danger`
/// behind them the way the default does: not found, with their current
/// document as the lower bound.
#[derive(Debug, Clone)]
pub(crate) struct SeekGuard {
    phrase: PhraseQuery,
    /// Its terms, each with its place in the phrase, when they have to
    /// stand exactly so (no slop).
    exact: Option<Vec<(usize, Term)>>,
}

impl SeekGuard {
    /// Two terms or more of one field, each with its place in the phrase.
    pub(crate) fn new(terms: Vec<(usize, Term)>, slop: u32) -> SeekGuard {
        SeekGuard {
            exact: (slop == 0).then(|| terms.clone()),
            phrase: PhraseQuery::new_with_offset_and_slop(terms, slop),
        }
    }
}

impl Query for SeekGuard {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        // As Tantivy's phrase weighs itself.
        let bm25 = match scoring {
            EnableScoring::Enabled {
                statistics_provider,
                ..
            } => Some(Bm25Weight::for_terms(
                statistics_provider,
                &self.phrase.phrase_terms(),
            )?),
            EnableScoring::Disabled { .. } => None,
        };
        Ok(Box::new(GuardWeight {
            phrase: self.phrase.weight(scoring)?,
            exact: self.exact.clone(),
            bm25,
        }))
    }

    fn query_terms<'a>(&'a self, visitor: &mut dyn FnMut(&'a Term, bool)) {
        self.phrase.query_terms(visitor);
    }
}

struct GuardWeight {
    phrase: Box<dyn Weight>,
    exact: Option<Vec<(usize, Term)>>,
    bm25: Option<Bm25Weight>,
}

impl Weight for GuardWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        match within() {
            Some(bounds) => {
                let (_, mut scorer) = self.ranged(reader, 0, boost, bounds)?;
                if let Phrase::Ranged(s) = &mut scorer
                    && !s.on
                {
                    s.advance();
                }
                Ok(scorer.boxed())
            }
            None => Ok(guard(self.phrase.scorer(reader, boost)?)),
        }
    }

    fn scorer_danger(
        &self,
        reader: &SegmentReader,
        target: DocId,
        boost: Score,
    ) -> tantivy::Result<(SeekDangerResult, Box<dyn Scorer>)> {
        if let Some(bounds) = within() {
            let (found, scorer) = self.ranged(reader, target, boost, bounds)?;
            return Ok((found, scorer.boxed()));
        }
        let (found, scorer) = self.phrase.scorer_danger(reader, target, boost)?;
        Ok((found, guard(scorer)))
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        self.phrase.explain(reader, doc)
    }
}

impl GuardWeight {
    /// A scorer of the matches inside `bounds`, asked for `target`, as
    /// [`Weight::scorer_danger`] answers it.
    fn ranged(
        &self,
        reader: &SegmentReader,
        target: DocId,
        boost: Score,
        bounds: Bounds,
    ) -> tantivy::Result<(SeekDangerResult, Phrase)> {
        let nothing = SeekDangerResult::SeekLowerBound(TERMINATED);
        let at = target.max(bounds.docs.start);
        if at >= bounds.docs.end {
            return Ok((nothing, Phrase::Empty));
        }
        let (mut found, mut inner) = self.phrase.scorer_danger(reader, at, boost)?;
        if inner.is::<EmptyScorer>() {
            return Ok((nothing, Phrase::Empty));
        }
        if let Some(terms) = &self.exact {
            let bm25 = self.bm25.as_ref().map(|w| w.boost_by(boost));
            if let Some(mut walk) = Walk::in_place_of(inner.as_ref(), terms, bm25, reader)? {
                found = walk.seek_danger(at);
                inner = Box::new(walk);
            }
        }
        let mut s = Ranged {
            inner,
            doc: at,
            on: found == SeekDangerResult::Found,
            next: at + 1,
            end: bounds.docs.end,
            stop: bounds.stop,
            since: 0,
        };
        let found = match found {
            SeekDangerResult::Found if at > target => SeekDangerResult::SeekLowerBound(at),
            SeekDangerResult::Found => SeekDangerResult::Found,
            SeekDangerResult::SeekLowerBound(b) => s.missed(b),
        };
        Ok((found, Phrase::Ranged(s)))
    }
}

/// A clause that, within a range ([`Within`]), holds only its matches
/// there: before the range its scorer stands on the first one in it, and
/// past the range it has ended.
///
/// One such clause bounds the conjunction it's in. Tantivy looks for the
/// next document all clauses share however far it is, and two common words
/// that never meet again would have each piece of a segment read on to the
/// segment's end. Without a range, or with one that is the whole segment,
/// the clause's own scorer is used as it is.
#[derive(Debug)]
pub(crate) struct Fence(Box<dyn Query>);

impl Fence {
    pub(crate) fn new(clause: Box<dyn Query>) -> Fence {
        Fence(clause)
    }

    /// The clause it holds.
    pub(crate) fn clause(&self) -> &dyn Query {
        self.0.as_ref()
    }
}

impl Clone for Fence {
    fn clone(&self) -> Fence {
        Fence(self.0.box_clone())
    }
}

impl Query for Fence {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(FenceWeight(self.0.weight(scoring)?)))
    }

    fn query_terms<'a>(&'a self, visitor: &mut dyn FnMut(&'a Term, bool)) {
        self.0.query_terms(visitor);
    }
}

struct FenceWeight(Box<dyn Weight>);

impl Weight for FenceWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        let inner = self.0.scorer(reader, boost)?;
        let whole = 0..reader.max_doc();
        match within() {
            Some(bounds) if bounds.docs != whole && !inner.is::<EmptyScorer>() => {
                let mut s = Fenced {
                    doc: 0,
                    end: bounds.docs.end,
                    inner,
                };
                s.seek(bounds.docs.start);
                Ok(Box::new(s))
            }
            _ => Ok(inner),
        }
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        self.0.explain(reader, doc)
    }
}

/// A scorer that ends at `end`. It stands where `inner` does, or on
/// `TERMINATED`.
struct Fenced {
    inner: Box<dyn Scorer>,
    doc: DocId,
    end: DocId,
}

impl Fenced {
    #[inline(always)]
    fn at(&mut self, doc: DocId) -> DocId {
        self.doc = if doc < self.end { doc } else { TERMINATED };
        self.doc
    }
}

impl DocSet for Fenced {
    fn advance(&mut self) -> DocId {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        let doc = self.inner.advance();
        self.at(doc)
    }

    fn seek(&mut self, target: DocId) -> DocId {
        if target >= self.end || self.doc == TERMINATED {
            return self.at(TERMINATED);
        }
        // Behind it, or on it: `inner` needn't take that.
        let doc = self.inner.doc();
        let doc = if doc < target {
            self.inner.seek(target)
        } else {
            doc
        };
        self.at(doc)
    }

    fn doc(&self) -> DocId {
        self.doc
    }

    /// The whole segment's, as [`Ranged::size_hint`].
    fn size_hint(&self) -> u32 {
        self.inner.size_hint()
    }

    fn cost(&self) -> u64 {
        self.inner.cost()
    }
}

impl Scorer for Fenced {
    fn score(&mut self) -> Score {
        self.inner.score()
    }
}

/// What [`GuardWeight::ranged`] builds: nothing in the segment (its
/// `EmptyScorer`, which `BooleanWeight` recognises), or a scorer.
enum Phrase {
    Empty,
    Ranged(Ranged),
}

impl Phrase {
    fn boxed(self) -> Box<dyn Scorer> {
        match self {
            Phrase::Empty => Box::new(EmptyScorer),
            Phrase::Ranged(s) => Box::new(s),
        }
    }
}

#[derive(Clone)]
struct Bounds {
    docs: Range<DocId>,
    stop: CancelToken,
}

thread_local! {
    static WITHIN: RefCell<Option<Bounds>> = const { RefCell::new(None) };
}

fn within() -> Option<Bounds> {
    WITHIN.with(|w| w.borrow().clone())
}

/// Until dropped, a phrase scorer or a [`Fence`]'s built on this thread
/// holds only the matches in a range, never looks past its end, and a phrase's ends early
/// once a token stops. So **a pass that uses this checks its token after its
/// last document**: one that ended early must not pass for a whole one.
/// Like [`crate::prefix::Stop`], it's per thread because a compiled query
/// outlives the pass, and it must be dropped on the thread that made it.
pub(crate) struct Within {
    prev: Option<Bounds>,
    _here: PhantomData<*const ()>,
}

impl Within {
    pub(crate) fn on_this_thread(docs: Range<DocId>, stop: &CancelToken) -> Within {
        let bounds = Bounds {
            docs,
            stop: stop.clone(),
        };
        Within {
            prev: WITHIN.with(|w| w.replace(Some(bounds))),
            _here: PhantomData,
        }
    }
}

impl Drop for Within {
    fn drop(&mut self) {
        let prev = self.prev.take();
        WITHIN.with(|w| *w.borrow_mut() = prev);
    }
}

/// Documents a phrase is looked for in between two checks of the stop.
/// Each reads its words' positions, so fewer than a scan's
/// [`crate::cancel::CHECK_EVERY`].
const TRIES_PER_CHECK: u32 = 1024;

/// A phrase's matches in a range. It asks the phrase about one document at
/// a time (`seek_danger`), so it decides itself when to give up.
struct Ranged {
    inner: Box<dyn Scorer>,
    /// The match it stands on, or `TERMINATED`; meaningless while `on` is
    /// false, as after any `seek_danger` that found nothing.
    doc: DocId,
    on: bool,
    /// The least document not yet asked about: every one before it, `doc`
    /// apart, is no match or passed.
    next: DocId,
    /// The range's end; 0 once the stop did.
    end: DocId,
    stop: CancelToken,
    since: u32,
}

impl Ranged {
    /// Asks about `target`, at or after `next` and before `end`.
    fn ask(&mut self, target: DocId) -> SeekDangerResult {
        self.since += 1;
        if self.since == TRIES_PER_CHECK {
            self.since = 0;
            if self.stop.is_stopped() {
                self.end = 0;
                return self.missed(TERMINATED);
            }
        }
        self.next = target + 1;
        match self.inner.seek_danger(target) {
            SeekDangerResult::Found => {
                (self.doc, self.on) = (target, true);
                SeekDangerResult::Found
            }
            SeekDangerResult::SeekLowerBound(b) => self.missed(b),
        }
    }

    /// Notes that nothing before `bound` matches.
    fn missed(&mut self, bound: DocId) -> SeekDangerResult {
        self.on = false;
        self.next = self.next.max(bound);
        if self.next >= self.end {
            (self.doc, self.next) = (TERMINATED, TERMINATED);
        }
        SeekDangerResult::SeekLowerBound(self.next)
    }

    /// Moves to the first match at or after `target`.
    fn from(&mut self, target: DocId) -> DocId {
        let mut at = target.max(self.next);
        loop {
            if at >= self.end {
                self.missed(TERMINATED);
                (self.doc, self.on) = (TERMINATED, true);
                return TERMINATED;
            }
            match self.ask(at) {
                SeekDangerResult::Found => return at,
                SeekDangerResult::SeekLowerBound(b) => at = b,
            }
        }
    }
}

impl DocSet for Ranged {
    fn advance(&mut self) -> DocId {
        self.from(self.next)
    }

    fn seek(&mut self, target: DocId) -> DocId {
        if self.on && target <= self.doc {
            return self.doc;
        }
        self.from(target)
    }

    fn seek_danger(&mut self, target: DocId) -> SeekDangerResult {
        if self.on && target <= self.doc {
            // Behind it: see `GuardScorer`. `TERMINATED` never matches.
            return if target == self.doc && target != TERMINATED {
                SeekDangerResult::Found
            } else {
                SeekDangerResult::SeekLowerBound(self.doc)
            };
        }
        if target < self.next {
            return SeekDangerResult::SeekLowerBound(self.next);
        }
        if target >= self.end {
            return self.missed(TERMINATED);
        }
        self.ask(target)
    }

    fn doc(&self) -> DocId {
        self.doc
    }

    /// The whole segment's, as `cost`: what an intersection orders its
    /// clauses by, and so adds their scores in, is the same in each range.
    fn size_hint(&self) -> u32 {
        self.inner.size_hint()
    }

    fn cost(&self) -> u64 {
        self.inner.cost()
    }
}

impl Scorer for Ranged {
    fn score(&mut self) -> Score {
        self.inner.score()
    }
}

/// Wraps a phrase's scorer, except an `EmptyScorer` (a term the segment
/// lacks): `BooleanWeight` recognises that one and prunes the clause.
fn guard(scorer: Box<dyn Scorer>) -> Box<dyn Scorer> {
    if scorer.is::<EmptyScorer>() {
        scorer
    } else {
        Box::new(GuardScorer(scorer))
    }
}

struct GuardScorer(Box<dyn Scorer>);

impl DocSet for GuardScorer {
    fn advance(&mut self) -> DocId {
        self.0.advance()
    }

    fn seek(&mut self, target: DocId) -> DocId {
        self.0.seek(target)
    }

    fn seek_danger(&mut self, target: DocId) -> SeekDangerResult {
        // A phrase's `doc()` is its intersection's lead posting list's
        // document, which only moves forward to a seek target or past a document checked
        // for the phrase, so no match lies between `target` and it: it's
        // a valid lower bound (TERMINATED included).
        let doc = self.0.doc();
        if target < doc {
            return SeekDangerResult::SeekLowerBound(doc);
        }
        self.0.seek_danger(target)
    }

    fn doc(&self) -> DocId {
        self.0.doc()
    }

    fn size_hint(&self) -> u32 {
        self.0.size_hint()
    }

    fn cost(&self) -> u64 {
        self.0.cost()
    }
}

impl Scorer for GuardScorer {
    fn score(&mut self) -> Score {
        self.0.score()
    }
}

#[cfg(test)]
mod tests {
    use tantivy::query::{BooleanQuery, Occur, TermQuery};
    use tantivy::schema::{Field, IndexRecordOption, Schema, TEXT};
    use tantivy::{Index, IndexWriter, TantivyDocument, doc};

    use super::*;

    /// "a b" matches docs 2 and 4, "x b" docs 0 and 3, "b a" doc 3; "b x"
    /// has both terms but never in that order; "a zz" has a term no
    /// document holds.
    const DOCS: &[&str] = &["a x b", "c d", "a b", "x b a", "a b c", "x"];

    fn index() -> (Index, Field) {
        let mut schema = Schema::builder();
        let body = schema.add_text_field("body", TEXT);
        let index = Index::create_in_ram(schema.build());
        let mut w: IndexWriter<TantivyDocument> = index.writer(15 << 20).unwrap();
        for d in DOCS {
            w.add_document(doc!(body => *d)).unwrap();
        }
        w.commit().unwrap();
        (index, body)
    }

    fn phrase(body: Field, words: &str) -> SeekGuard {
        let terms = words.split(' ').map(|w| Term::from_field_text(body, w));
        SeekGuard::new(terms.enumerate().collect(), 0)
    }

    fn scorer(index: &Index, q: &dyn Query) -> Box<dyn Scorer> {
        let searcher = index.reader().unwrap().searcher();
        let weight = q
            .weight(EnableScoring::disabled_from_searcher(&searcher))
            .unwrap();
        weight.scorer(searcher.segment_reader(0), 1.0).unwrap()
    }

    fn matches(index: &Index, q: &dyn Query) -> Vec<DocId> {
        let mut s = scorer(index, q);
        let mut out = Vec::new();
        while s.doc() != TERMINATED {
            out.push(s.doc());
            s.advance();
        }
        out
    }

    #[test]
    fn a_target_behind_the_phrase_is_a_lower_bound() {
        let (index, body) = index();
        let mut s = scorer(&index, &phrase(body, "a b"));
        assert_eq!(s.doc(), 2);
        // Unguarded, each of these asserted in a debug build.
        assert_eq!(s.seek_danger(0), SeekDangerResult::SeekLowerBound(2));
        assert_eq!(s.seek_danger(1), SeekDangerResult::SeekLowerBound(2));
        assert_eq!(s.seek_danger(2), SeekDangerResult::Found);
        assert_eq!(s.advance(), 4);
        assert_eq!(s.seek_danger(3), SeekDangerResult::SeekLowerBound(4));
        assert_eq!(s.seek_danger(4), SeekDangerResult::Found);
    }

    #[test]
    fn a_phrase_that_never_occurs_is_terminated_from_the_start() {
        let (index, body) = index();
        let mut s = scorer(&index, &phrase(body, "b x"));
        assert!(s.is::<GuardScorer>());
        assert_eq!(s.doc(), TERMINATED);
        assert_eq!(
            s.seek_danger(0),
            SeekDangerResult::SeekLowerBound(TERMINATED)
        );
        assert_eq!(
            s.seek_danger(3),
            SeekDangerResult::SeekLowerBound(TERMINATED)
        );
    }

    #[test]
    fn a_missing_term_stays_an_empty_scorer() {
        let (index, body) = index();
        let s = scorer(&index, &phrase(body, "a zz"));
        assert!(s.is::<EmptyScorer>());
    }

    /// Every increasing run of targets, on one scorer, agrees with the
    /// phrase's matches: `Found` exactly on a match, else a bound in
    /// `(target, next match]` or TERMINATED.
    #[test]
    fn seek_danger_agrees_with_the_matches() {
        let (index, body) = index();
        let n = DOCS.len() as DocId;
        for words in ["a b", "b x", "x b", "b a"] {
            let q = phrase(body, words);
            let hits = matches(&index, &q);
            for mask in 1u32..(1 << n) {
                let mut s = scorer(&index, &q);
                for t in (0..n).filter(|t| mask & (1 << t) != 0) {
                    let next = hits.iter().copied().find(|&h| h >= t).unwrap_or(TERMINATED);
                    match s.seek_danger(t) {
                        SeekDangerResult::Found => assert_eq!(next, t, "{words} {mask:b} {t}"),
                        SeekDangerResult::SeekLowerBound(b) => {
                            assert_ne!(next, t, "{words} {mask:b} {t}");
                            assert!(b > t && (b <= next || b == TERMINATED), "{words} {t} {b}");
                        }
                    }
                }
            }
        }
    }

    /// Within every range, each phrase holds exactly its matches there,
    /// walked, sought, and asked in every increasing run of targets.
    #[test]
    fn a_range_holds_exactly_the_matches_inside_it() {
        let (index, body) = index();
        let n = DOCS.len() as DocId;
        let token = CancelToken::new();
        for words in ["a b", "b x", "x b", "b a", "a zz"] {
            let q = phrase(body, words);
            let all = matches(&index, &q);
            for lo in 0..n {
                for hi in lo..=n {
                    let hits: Vec<DocId> = all
                        .iter()
                        .copied()
                        .filter(|d| (lo..hi).contains(d))
                        .collect();
                    let build = || {
                        let _within = Within::on_this_thread(lo..hi, &token);
                        scorer(&index, &q)
                    };
                    let what = format!("{words} in {lo}..{hi}");
                    let mut walked = Vec::new();
                    let mut s = build();
                    while s.doc() != TERMINATED {
                        walked.push(s.doc());
                        s.advance();
                    }
                    assert_eq!(s.advance(), TERMINATED);
                    assert_eq!(walked, hits, "{what}");
                    let next = |t| hits.iter().copied().find(|&h| h >= t).unwrap_or(TERMINATED);
                    for t in 0..=n {
                        let mut s = build();
                        let at = t.max(s.doc());
                        assert_eq!(s.seek(at), next(t), "{what} seek {t}");
                    }
                    for mask in 1u32..(1 << n) {
                        let mut s = build();
                        for t in (0..n).filter(|t| mask & (1 << t) != 0) {
                            match s.seek_danger(t) {
                                SeekDangerResult::Found => {
                                    assert_eq!((next(t), s.doc()), (t, t), "{what} {mask:b}")
                                }
                                SeekDangerResult::SeekLowerBound(b) => {
                                    assert_ne!(next(t), t, "{what} {mask:b} {t}");
                                    assert!(b > t && (b <= next(t) || b == TERMINATED));
                                    assert!(b != TERMINATED || next(t) == TERMINATED);
                                }
                            }
                        }
                    }
                    // Built around a target, as an intersection builds it.
                    let searcher = index.reader().unwrap().searcher();
                    let weight = q
                        .weight(EnableScoring::disabled_from_searcher(&searcher))
                        .unwrap();
                    for t in 0..n {
                        let _within = Within::on_this_thread(lo..hi, &token);
                        let (found, mut s) = weight
                            .scorer_danger(searcher.segment_reader(0), t, 1.0)
                            .unwrap();
                        let mut at = match found {
                            SeekDangerResult::Found => t,
                            SeekDangerResult::SeekLowerBound(b) => b,
                        };
                        while at != TERMINATED {
                            match s.seek_danger(at) {
                                SeekDangerResult::Found => break,
                                SeekDangerResult::SeekLowerBound(b) => at = b,
                            }
                        }
                        assert_eq!(at, next(t), "{what} from {t}");
                    }
                }
            }
        }
        assert!(within().is_none(), "nothing left on the thread");
    }

    /// Looking for a match far off, it ends within one check of the stop.
    #[test]
    fn a_range_ends_early_once_the_token_stops() {
        let mut schema = Schema::builder();
        let body = schema.add_text_field("body", TEXT);
        let index = Index::create_in_ram(schema.build());
        let mut w: IndexWriter<TantivyDocument> =
            index.writer_with_num_threads(1, 15 << 20).unwrap();
        let last = 3 * TRIES_PER_CHECK;
        for i in 0..=last {
            let text = if i == 0 || i == last { "a b" } else { "b a" };
            w.add_document(doc!(body => text)).unwrap();
        }
        w.commit().unwrap();
        let q = phrase(body, "a b");
        for stop in [false, true] {
            let token = CancelToken::new();
            let mut s = {
                let _within = Within::on_this_thread(0..last + 1, &token);
                scorer(&index, &q)
            };
            assert_eq!(s.doc(), 0);
            if stop {
                token.cancel();
            }
            assert_eq!(s.advance(), if stop { TERMINATED } else { last });
        }
    }

    #[test]
    fn an_excluded_phrase_removes_exactly_its_matches() {
        let (index, body) = index();
        for words in ["a b", "b x", "x b", "a zz"] {
            let excluded = matches(&index, &phrase(body, words));
            for word in ["a", "b", "x"] {
                let required =
                    TermQuery::new(Term::from_field_text(body, word), IndexRecordOption::Basic);
                let both = BooleanQuery::new(vec![
                    (Occur::Must, Box::new(required.clone()) as Box<dyn Query>),
                    (Occur::MustNot, Box::new(phrase(body, words))),
                ]);
                let expected: Vec<DocId> = matches(&index, &required)
                    .into_iter()
                    .filter(|d| !excluded.contains(d))
                    .collect();
                assert_eq!(matches(&index, &both), expected, "{word} -\"{words}\"");
            }
        }
    }

    /// Two words that share no document from the third on: a piece past it
    /// reads nothing past its own end, so it ends there. What a range holds is what the conjunction
    /// matches there, scored alike.
    #[test]
    fn a_fenced_conjunction_stays_in_its_range() {
        let mut schema = Schema::builder();
        let body = schema.add_text_field("body", TEXT);
        let index = Index::create_in_ram(schema.build());
        let mut w: IndexWriter<TantivyDocument> =
            index.writer_with_num_threads(1, 15 << 20).unwrap();
        for i in 0..2_000 {
            let text = match i {
                0..3 | 1_500 => "a b",
                i if i % 2 == 0 => "a",
                _ => "b b",
            };
            w.add_document(doc!(body => text)).unwrap();
        }
        w.commit().unwrap();
        let searcher = index.reader().unwrap().searcher();
        let reader = searcher.segment_reader(0);
        let term = |w| -> Box<dyn Query> {
            let term = Term::from_field_text(body, w);
            Box::new(TermQuery::new(term, IndexRecordOption::WithFreqs))
        };
        let both = |a, b| {
            BooleanQuery::intersection(vec![a, b])
                .weight(EnableScoring::enabled_from_searcher(&searcher))
                .unwrap()
        };
        let walk = |mut s: Box<dyn Scorer>, from| {
            let mut out = Vec::new();
            if s.doc() < from {
                s.seek(from);
            }
            while s.doc() != TERMINATED {
                out.push((s.doc(), s.score().to_bits()));
                s.advance();
            }
            out
        };
        let all = walk(both(term("a"), term("b")).scorer(reader, 1.0).unwrap(), 0);
        assert_eq!(all.len(), 4);
        let token = CancelToken::new();
        for (a, b) in [("a", "b"), ("b", "a")] {
            let fenced = both(Box::new(Fence::new(term(a))), term(b));
            for docs in [
                0..2_000,
                0..1,
                1..3,
                3..1_500,
                2..1_501,
                1_500..2_000,
                1_501..2_000,
            ] {
                let _within = Within::on_this_thread(docs.clone(), &token);
                let got = walk(fenced.scorer(reader, 1.0).unwrap(), docs.start);
                let want: Vec<_> = all.iter().filter(|(d, _)| docs.contains(d)).collect();
                assert_eq!(got.iter().collect::<Vec<_>>(), want, "{a} {docs:?}");
                // By itself, it never stands outside.
                let alone = Fence::new(term(a));
                let alone = alone
                    .weight(EnableScoring::enabled_from_searcher(&searcher))
                    .unwrap();
                let mut s = alone.scorer(reader, 1.0).unwrap();
                assert!(docs.contains(&s.doc()), "{a} {docs:?}: {}", s.doc());
                assert_eq!(s.seek(docs.end), TERMINATED);
                assert_eq!((s.doc(), s.advance()), (TERMINATED, TERMINATED));
            }
        }
    }
}
