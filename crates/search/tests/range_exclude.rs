//! Random boolean queries over Tantivy's own scorers, checked against a
//! plain evaluation of every document (X-range-docset-overflow).
//!
//! An exclusion that holds a range and something else asks the range about
//! documents behind its position. Tantivy 0.27's range cursor subtracts the
//! wrong way round then: with overflow checks it panics, without them it
//! wraps, which only resets how far it reads ahead. The workspace builds
//! Tantivy without the checks in every profile, as releases do, and this
//! checks that the answers are right there.

use std::collections::HashSet;
use std::ops::Bound;

use tantivy::collector::{Count, DocSetCollector, TopDocs};
use tantivy::merge_policy::NoMergePolicy;
use tantivy::query::{AllQuery, BooleanQuery, Occur, Query, RangeQuery, RegexQuery, TermQuery};
use tantivy::schema::{FAST, Field, INDEXED, IndexRecordOption, STRING, Schema};
use tantivy::{DocAddress, Index, IndexWriter, Searcher, Term, doc};

/// xorshift64: the same queries on every run.
struct Rng(u64);

impl Rng {
    /// A number below `n`.
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }

    fn one_of<T: Copy, const N: usize>(&mut self, of: [T; N]) -> T {
        of[self.below(N as u64) as usize]
    }
}

#[derive(Debug, Clone)]
enum Q {
    All,
    Word(u64),
    /// Every word, or `w0` to `w2`.
    Regex(&'static str),
    /// Sizes from the first to before the second.
    Size(u64, u64),
    Bool(Vec<(Occur, Q)>),
}

const EVERY: &str = "w.*";

struct Library {
    size: Field,
    word: Field,
    searcher: Searcher,
    /// Each segment's documents: word and size.
    segments: Vec<Vec<(u64, u64)>>,
}

impl Library {
    fn new(rng: &mut Rng, sizes: &[u32]) -> Library {
        let mut schema = Schema::builder();
        let size = schema.add_u64_field("size", FAST | INDEXED);
        let word = schema.add_text_field("word", STRING);
        let index = Index::create_in_ram(schema.build());
        let mut writer: IndexWriter = index.writer_with_num_threads(1, 20 << 20).unwrap();
        writer.set_merge_policy(Box::new(NoMergePolicy));
        let mut written = Vec::new();
        for &n in sizes {
            let docs: Vec<(u64, u64)> = (0..n)
                .map(|_| {
                    // Mostly one word, so that the others are sparse.
                    let w = if rng.below(5) == 0 { rng.below(6) } else { 5 };
                    (w, rng.below(1500))
                })
                .collect();
            for (w, s) in &docs {
                writer
                    .add_document(doc!(size => *s, word => format!("w{w}")))
                    .unwrap();
            }
            writer.commit().unwrap();
            written.push(docs);
        }
        let searcher = index.reader().unwrap().searcher();
        // The searcher's order of the segments, which differ in length.
        let segments = (searcher.segment_readers().iter())
            .map(|r| {
                let of = |d: &&Vec<(u64, u64)>| d.len() == r.max_doc() as usize;
                written.iter().find(of).unwrap().clone()
            })
            .collect();
        Library {
            size,
            word,
            searcher,
            segments,
        }
    }

    fn query(&self, q: &Q) -> Box<dyn Query> {
        let size = |s: u64| Term::from_field_u64(self.size, s);
        match q {
            Q::All => Box::new(AllQuery),
            Q::Word(w) => Box::new(TermQuery::new(
                Term::from_field_text(self.word, &format!("w{w}")),
                IndexRecordOption::Basic,
            )),
            Q::Regex(p) => Box::new(RegexQuery::from_pattern(p, self.word).unwrap()),
            Q::Size(from, to) => Box::new(RangeQuery::new(
                Bound::Included(size(*from)),
                Bound::Excluded(size(*to)),
            )),
            Q::Bool(clauses) => Box::new(BooleanQuery::new(
                clauses.iter().map(|(o, q)| (*o, self.query(q))).collect(),
            )),
        }
    }

    /// The query's matches, as three ways of collecting them give them.
    fn check(&self, q: &Q) {
        let want: HashSet<DocAddress> = (0u32..)
            .zip(&self.segments)
            .flat_map(|(segment, docs)| {
                (0u32..)
                    .zip(docs)
                    .filter(|(_, (w, s))| matches(q, *w, *s))
                    .map(move |(d, _)| DocAddress::new(segment, d))
            })
            .collect();
        let query = self.query(q);
        let set = self.searcher.search(&query, &DocSetCollector).unwrap();
        assert_eq!(set, want, "{q:?}");
        let count = self.searcher.search(&query, &Count).unwrap();
        assert_eq!(count, want.len(), "{q:?}");
        let top = TopDocs::with_limit(5_000).order_by_score();
        let top = self.searcher.search(&query, &top).unwrap();
        let top: HashSet<DocAddress> = top.into_iter().map(|(_, d)| d).collect();
        assert_eq!(top, want, "{q:?}");
    }
}

fn matches(q: &Q, word: u64, size: u64) -> bool {
    match q {
        Q::All => true,
        Q::Word(w) => word == *w,
        Q::Regex(p) => *p == EVERY || word <= 2,
        Q::Size(from, to) => (*from..*to).contains(&size),
        Q::Bool(clauses) => {
            let has = |o: Occur| clauses.iter().any(|c| c.0 == o);
            let all = clauses.iter().all(|(o, q)| match o {
                Occur::Must => matches(q, word, size),
                Occur::MustNot => !matches(q, word, size),
                Occur::Should => true,
            });
            let any = (clauses.iter()).any(|(o, q)| *o == Occur::Should && matches(q, word, size));
            all && (has(Occur::Must) || any)
        }
    }
}

fn random(rng: &mut Rng, depth: u32) -> Q {
    if depth == 0 || rng.below(4) == 0 {
        return match rng.below(6) {
            0 => Q::All,
            1 => Q::Word(rng.below(6)),
            2 => Q::Regex(EVERY),
            3 => Q::Regex("w[0-2]"),
            _ => {
                let from = rng.below(1000);
                let width = rng.one_of([5, 60, 500, 1000]);
                Q::Size(from, from + width)
            }
        };
    }
    let clauses = (0..1 + rng.below(4))
        .map(|_| {
            let occur = rng.one_of([Occur::Must, Occur::Must, Occur::MustNot, Occur::Should]);
            (occur, random(rng, depth - 1))
        })
        .collect();
    Q::Bool(clauses)
}

/// The shapes that ask a range about documents behind it: excluded, beside
/// something that matches everything.
#[test]
fn an_excluded_range_beside_a_match_all_answers_right() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C11);
    let library = Library::new(&mut rng, &[40, 700, 3000]);
    for beside in [Q::All, Q::Regex(EVERY)] {
        for from in (0..1500).step_by(100) {
            for width in [5, 60, 1000] {
                let excluded = Q::Bool(vec![
                    (Occur::Must, beside.clone()),
                    (Occur::Must, Q::Size(from, from + width)),
                ]);
                library.check(&Q::Bool(vec![
                    (Occur::MustNot, excluded),
                    (Occur::Must, Q::All),
                ]));
            }
        }
    }
}

#[test]
fn random_queries_match_a_plain_evaluation() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C12);
    let library = Library::new(&mut rng, &[40, 700, 3000]);
    for _ in 0..2_000 {
        let q = random(&mut rng, 3);
        library.check(&q);
    }
}
