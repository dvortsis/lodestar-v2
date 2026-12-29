//! A prefix word (`xx*`) as a term range, whose segment scorer stops
//! when the running pass's token does (SEARCH-05).
//!
//! Tantivy's `RegexQuery` for `xx.*` builds a segment's scorer by
//! unioning the postings of every matching term into a bitset, and
//! nothing polls the search's token while it does: two letters can match
//! thousands of terms, and a query may OR 64 of them over two fields, so
//! the collectors' checks every [`crate::cancel::CHECK_EVERY`] documents
//! come too late. [`PrefixQuery`] reads the same terms, `[prefix,
//! prefix_end(prefix))` in the term dictionary, and checks the stop every
//! [`TERMS_PER_CHECK`] terms and [`BLOCKS_PER_CHECK`] posting blocks.
//!
//! The stop is per thread: [`scorer`] sets the pass's token on the thread
//! that builds the scorer, for that call only, and puts back what was
//! there. A compiled query outlives the request that compiled it (a lease
//! serves later pages under their own tokens), so the token can't live in
//! the query. Where no pass set one (a path with no token) the scorer
//! never stops, as before.

use std::cell::RefCell;
use std::marker::PhantomData;

use tantivy::query::{
    BitSetDocSet, ConstScorer, EnableScoring, Explanation, Query, Scorer, Weight,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{BitSet, DocId, Score, SegmentReader, TantivyError, Term};

use crate::cancel::{self, CancelToken};

/// Terms read between two checks of the stop.
pub(crate) const TERMS_PER_CHECK: u32 = 256;
/// Posting blocks (128 documents each) read between two checks.
pub(crate) const BLOCKS_PER_CHECK: u32 = 64;

thread_local! {
    static STOP: RefCell<Option<CancelToken>> = const { RefCell::new(None) };
}

/// The pass's token on this thread until dropped; then what was there
/// before. Not `Send`: it must be dropped on the thread that made it.
pub(crate) struct Stop {
    prev: Option<CancelToken>,
    _here: PhantomData<*const ()>,
}

impl Stop {
    pub(crate) fn on_this_thread(token: &CancelToken) -> Stop {
        let prev = STOP.with(|s| s.replace(Some(token.clone())));
        Stop {
            prev,
            _here: PhantomData,
        }
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        let prev = self.prev.take();
        STOP.with(|s| *s.borrow_mut() = prev);
    }
}

fn stopped() -> bool {
    STOP.with(|s| s.borrow().as_ref().is_some_and(CancelToken::is_stopped))
}

/// `weight`'s scorer for `reader`, built under `token`: a prefix inside
/// it stops building when `token` does (an interrupted error, which the
/// pass reads as its token's reason).
pub(crate) fn scorer(
    weight: &dyn Weight,
    reader: &SegmentReader,
    token: &CancelToken,
) -> tantivy::Result<Box<dyn Scorer>> {
    let _stop = Stop::on_this_thread(token);
    weight.scorer(reader, 1.0)
}

/// The first key past every key that starts with `prefix`, or `None`
/// when there is none (empty, or all `0xFF`).
pub(crate) fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut end = prefix.to_vec();
    while let Some(&last) = end.last() {
        if last < u8::MAX {
            *end.last_mut().expect("not empty") = last + 1;
            return Some(end);
        }
        end.pop();
    }
    None
}

/// The terms of `field` that start with `prefix` (its folded word), as
/// `RegexQuery` for `{prefix}.*` matched them.
#[derive(Clone, Debug)]
pub(crate) struct PrefixQuery {
    field: Field,
    prefix: String,
    #[cfg(test)]
    trip: Option<tests::Trip>,
}

impl PrefixQuery {
    pub(crate) fn new(field: Field, prefix: String) -> PrefixQuery {
        PrefixQuery {
            field,
            prefix,
            #[cfg(test)]
            trip: None,
        }
    }
}

impl Query for PrefixQuery {
    fn weight(&self, _: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(PrefixWeight {
            field: self.field,
            prefix: self.prefix.as_bytes().to_vec(),
            #[cfg(test)]
            trip: self.trip.clone(),
        }))
    }

    fn query_terms<'a>(&'a self, _: &mut dyn FnMut(&'a Term, bool)) {}
}

struct PrefixWeight {
    field: Field,
    prefix: Vec<u8>,
    #[cfg(test)]
    trip: Option<tests::Trip>,
}

impl Weight for PrefixWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        let mut docs = BitSet::with_max_value(reader.max_doc());
        let index = reader.inverted_index(self.field)?;
        let mut range = index.terms().range().ge(&self.prefix);
        if let Some(end) = prefix_end(&self.prefix) {
            range = range.lt(end);
        }
        let mut terms = range.into_stream()?;
        let (mut since_terms, mut since_blocks) = (0u32, 0u32);
        while terms.advance() {
            #[cfg(test)]
            if let Some(t) = &self.trip {
                t.step();
            }
            // The block check below also fires within 64 terms; this one
            // keeps the bound the tests assert in terms read.
            since_terms += 1;
            if since_terms == TERMS_PER_CHECK {
                since_terms = 0;
                if stopped() {
                    return Err(cancel::interrupted());
                }
            }
            let mut postings =
                index.read_block_postings_from_terminfo(terms.value(), IndexRecordOption::Basic)?;
            loop {
                let block = postings.docs();
                if block.is_empty() {
                    break;
                }
                for &doc in block {
                    docs.insert(doc);
                }
                since_blocks += 1;
                if since_blocks == BLOCKS_PER_CHECK {
                    since_blocks = 0;
                    if stopped() {
                        return Err(cancel::interrupted());
                    }
                }
                postings.advance();
            }
        }
        Ok(Box::new(ConstScorer::new(BitSetDocSet::from(docs), boost)))
    }

    /// As `RegexQuery`'s weight explains a match, so `explain` reads the
    /// same.
    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let mut scorer = self.scorer(reader, 1.0)?;
        if scorer.seek(doc) == doc {
            Ok(Explanation::new("AutomatonScorer", 1.0))
        } else {
            Err(TantivyError::InvalidArgument(
                "Document does not exist".to_string(),
            ))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use proptest::prelude::*;
    use tantivy::collector::DocSetCollector;
    use tantivy::query::RegexQuery;
    use tantivy::{DocAddress, TantivyDocument};

    use super::*;
    use crate::compile::{folded_word, regex_escape};
    use crate::index::{Compiled, SearchIndex};

    /// Counts the terms a prefix reads. On the `at`-th it cancels
    /// `token`, or, when `expire`, holds that term until `token`'s budget
    /// has run out (a deadline of 10 s, never a fixed sleep): a pass that
    /// meets a stop mid-prefix, whatever the clock does.
    #[derive(Clone, Debug)]
    pub(crate) struct Trip {
        pub(crate) read: Arc<AtomicUsize>,
        pub(crate) at: usize,
        pub(crate) token: CancelToken,
        pub(crate) expire: bool,
    }

    impl Trip {
        pub(crate) fn step(&self) {
            if self.read.fetch_add(1, Ordering::Relaxed) + 1 != self.at {
                return;
            }
            if !self.expire {
                self.token.cancel();
                return;
            }
            let give_up = Instant::now() + Duration::from_secs(10);
            while !self.token.is_stopped() {
                assert!(Instant::now() < give_up, "the budget never ran out");
                std::thread::yield_now();
            }
        }
    }

    /// The prefix `qz` on the names of an [`index_of`] the [`qz_words`],
    /// tripping at the `at`-th term it reads; and the count of terms read.
    pub(crate) fn qz_trip(
        index: &SearchIndex,
        at: usize,
        token: &CancelToken,
        expire: bool,
    ) -> (Compiled, Arc<AtomicUsize>) {
        let read = Arc::new(AtomicUsize::new(0));
        let mut q = PrefixQuery::new(index.fields().name, "qz".into());
        q.trip = Some(Trip {
            read: read.clone(),
            at,
            token: token.clone(),
            expire,
        });
        (compiled(q), read)
    }

    /// An index whose names are `names`, one per document, in one segment.
    pub(crate) fn index_of(names: &[String]) -> SearchIndex {
        let index = SearchIndex::in_memory().unwrap();
        let f = *index.fields();
        let (raw, reader) = index.raw();
        let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 15 << 20).unwrap();
        for (i, name) in names.iter().enumerate() {
            let mut d = TantivyDocument::new();
            d.add_u64(f.id, i as u64 + 1);
            d.add_text(f.name, name);
            d.add_text(f.path, name);
            d.add_text(f.title, name);
            w.add_document(d).unwrap();
        }
        w.commit().unwrap();
        reader.reload().unwrap();
        index
    }

    fn docs(index: &SearchIndex, q: &dyn Query) -> Vec<DocAddress> {
        let mut v: Vec<_> = index
            .searcher()
            .search(q, &DocSetCollector)
            .unwrap()
            .into_iter()
            .collect();
        v.sort_unstable();
        v
    }

    /// `n` distinct words, each starting with `qz`.
    pub(crate) fn qz_words(n: usize) -> Vec<String> {
        (0..n)
            .map(|mut i| {
                let mut w = String::from("qz");
                for _ in 0..4 {
                    w.push(char::from(b'a' + (i % 26) as u8));
                    i /= 26;
                }
                w
            })
            .collect()
    }

    fn compiled(q: PrefixQuery) -> Compiled {
        Compiled {
            query: Box::new(q),
            filters: Vec::new(),
            boosts: None,
            key: "prefix-trip".into(),
            now: 0,
            reads_hot: false,
            hot: None,
            regex: false,
            refs: Vec::new(),
            hashes: Arc::default(),
            joins: crate::files::Joins::default(),
            pieces: crate::lease::scan::Pieces::WHOLE,
        }
    }

    #[test]
    fn prefix_end_is_the_first_key_past_the_prefix() {
        assert_eq!(prefix_end(b"ab"), Some(b"ac".to_vec()));
        assert_eq!(prefix_end(&[b'a', 0xFF]), Some(b"b".to_vec()));
        assert_eq!(prefix_end(&[0xFF, 0xFF]), None);
        assert_eq!(prefix_end(b""), None);
        // The last code point, U+10FFFF.
        let last = char::MAX.to_string();
        assert_eq!(
            prefix_end(last.as_bytes()),
            Some(vec![0xF4, 0x8F, 0xBF, 0xC0])
        );
    }

    proptest! {
        /// A key is in `[p, prefix_end(p))` exactly when it starts with `p`.
        #[test]
        fn the_range_holds_exactly_the_keys_with_the_prefix(
            p in proptest::collection::vec(prop_oneof![Just(0u8), Just(0xFE), Just(0xFF), any::<u8>()], 0..4),
            k in proptest::collection::vec(prop_oneof![Just(0u8), Just(0xFE), Just(0xFF), any::<u8>()], 0..6),
        ) {
            let end = prefix_end(&p);
            let inside = k.as_slice() >= p.as_slice() && end.as_ref().is_none_or(|e| k.as_slice() < e.as_slice());
            prop_assert_eq!(inside, k.starts_with(&p), "p {:?} k {:?} end {:?}", p, k, end);
        }
    }

    /// Words from ASCII, accented and composed Latin, CJK, an emoji and
    /// the last code points, so folding, multi-byte prefixes and the
    /// top of the range all come up.
    fn word() -> impl Strategy<Value = String> {
        let pieces = prop_oneof![
            Just("a"),
            Just("ab"),
            Just("b"),
            Just("Ab"),
            Just("é"),
            Just("e\u{301}"),
            Just("ß"),
            Just("ss"),
            Just("中"),
            Just("中文"),
            Just("🎬"),
            Just("x2"),
            Just("2"),
            Just("\u{10FFFF}"),
            Just("\u{FFFF}"),
            Just("Ö"),
            Just("o"),
        ];
        proptest::collection::vec(pieces, 1..4).prop_map(|v| v.concat())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// Over every text field a prefix runs on, [`PrefixQuery`] matches
        /// exactly the documents `RegexQuery` for `{folded}.*` did.
        #[test]
        fn a_prefix_matches_what_the_regex_did(
            names in proptest::collection::vec(
                proptest::collection::vec(word(), 1..4).prop_map(|w| w.join(" ")),
                1..24,
            ),
            prefix in word(),
        ) {
            let index = index_of(&names);
            let f = *index.fields();
            // A prefix the tokenizer leaves nothing of compiles to no clause.
            let Some(folded) = folded_word(&prefix) else { return Ok(()) };
            for field in [f.name, f.path, f.title] {
                let ours = docs(&index, &PrefixQuery::new(field, folded.clone()));
                let pattern = format!("{}.*", regex_escape(&folded));
                let theirs = docs(&index, &RegexQuery::from_pattern(&pattern, field).unwrap());
                prop_assert_eq!(&ours, &theirs, "prefix {:?} folded {:?}", prefix, folded);
            }
        }
    }

    #[test]
    fn a_prefix_that_matches_nothing_matches_nothing() {
        let index = index_of(&["alpha beta".into()]);
        let f = *index.fields();
        assert!(docs(&index, &PrefixQuery::new(f.name, "zz".into())).is_empty());
        assert_eq!(
            docs(&index, &PrefixQuery::new(f.name, "al".into())).len(),
            1
        );
    }

    /// The stop is one call's: the next scorer on the thread, built with
    /// no token, never sees the last one's.
    #[test]
    fn a_stop_never_outlives_its_call() {
        let index = index_of(&qz_words(2_000));
        let f = *index.fields();
        let s = index.searcher();
        let reader = s.segment_reader(0);
        let weight = PrefixQuery::new(f.name, "qz".into())
            .weight(EnableScoring::disabled_from_searcher(&s))
            .unwrap();
        let done = CancelToken::new();
        done.cancel();
        assert!(
            scorer(weight.as_ref(), reader, &done).is_err(),
            "a stopped token stops the build"
        );
        assert!(!stopped(), "nothing left on the thread");
        let mut all = weight.scorer(reader, 1.0).expect("no token: it builds");
        let mut n = 0;
        while all.doc() != tantivy::TERMINATED {
            n += 1;
            all.advance();
        }
        assert_eq!(n, 2_000);
        // Nested, the inner one gives the outer one back.
        let outer = Stop::on_this_thread(&done);
        drop(Stop::on_this_thread(&CancelToken::new()));
        assert!(stopped(), "the outer stop is back");
        drop(outer);
        assert!(!stopped());
    }

    /// Cancelled at the 300th of 5,000 terms, a count stops within one
    /// check, however long the scorer would take to finish.
    #[test]
    fn a_count_stops_partway_through_a_prefix() {
        let index = index_of(&qz_words(5_000));
        let f = *index.fields();
        let s = index.searcher();
        let cancel = CancelToken::new();
        let read = Arc::new(AtomicUsize::new(0));
        let mut q = PrefixQuery::new(f.name, "qz".into());
        q.trip = Some(Trip {
            read: read.clone(),
            at: 300,
            token: cancel.clone(),
            expire: false,
        });
        let r = crate::count::exact(&s, &compiled(q), &cancel);
        assert!(matches!(r, Err(crate::Error::Cancelled)), "{r:?}");
        let went = read.load(Ordering::Relaxed);
        let bound = 300 + TERMS_PER_CHECK as usize;
        assert!(bound < 5_000, "the bound means something");
        assert!(went <= bound, "read {went} of 5,000 terms, bound {bound}");
    }

    /// A budget that runs out at the 300th of 4,000 terms ends the count
    /// as out of time, within one check of the stop.
    #[test]
    fn a_budget_stops_a_prefix_partway() {
        let index = index_of(&qz_words(4_000));
        let f = *index.fields();
        let s = index.searcher();
        let budget = CancelToken::new().with_budget(Duration::from_millis(20));
        let read = Arc::new(AtomicUsize::new(0));
        let mut q = PrefixQuery::new(f.name, "qz".into());
        q.trip = Some(Trip {
            read: read.clone(),
            at: 300,
            token: budget.clone(),
            expire: true,
        });
        let r = crate::count::exact(&s, &compiled(q), &budget);
        assert!(matches!(r, Err(crate::Error::OutOfTime)), "{r:?}");
        let went = read.load(Ordering::Relaxed);
        let bound = 300 + TERMS_PER_CHECK as usize;
        assert!(went <= bound, "read {went} of 4,000 terms, bound {bound}");
    }

    /// One term in more documents than a block check covers (64 blocks
    /// of 128): only the posting-block check can stop its build, as for
    /// a short prefix whose few terms each match a large share of the
    /// index.
    #[test]
    fn a_large_posting_list_stops_on_the_block_check() {
        let index = index_of(&vec!["qzz".to_string(); 9_000]);
        let f = *index.fields();
        let s = index.searcher();
        let reader = s.segment_reader(0);
        let weight = PrefixQuery::new(f.name, "qz".into())
            .weight(EnableScoring::disabled_from_searcher(&s))
            .unwrap();
        let done = CancelToken::new();
        done.cancel();
        assert!(
            scorer(weight.as_ref(), reader, &done).is_err(),
            "a stopped token stops a one-term build"
        );
        // Unstopped, it builds and matches every document.
        let mut all = scorer(weight.as_ref(), reader, &CancelToken::new()).unwrap();
        let mut n = 0;
        while all.doc() != tantivy::TERMINATED {
            n += 1;
            all.advance();
        }
        assert_eq!(n, 9_000);
    }
}
