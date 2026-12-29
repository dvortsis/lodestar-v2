//! A phrase looked for by reading its words' posting lists a block at a
//! time, positions included.
//!
//! Tantivy's phrase scorer asks each word for one document's positions at
//! a time, and finds where they start by adding up the frequencies before
//! that document in its block. For two common words that stand together
//! in most of the documents that have both, those two lookups are most of
//! a search's time. [`Walk`] reads every block of each word in turn, so it
//! knows where a block's positions start, unpacks them together once, and
//! steps through them.
//!
//! It gives the matches, counts and scores of Tantivy's scorer
//! (`a_walk_is_tantivys_scorer`), and is only for words of like frequency
//! ([`WORTH`]): it can't skip the blocks a rare word would let it.

use tantivy::directory::CompositeFile;
use tantivy::fieldnorm::FieldNormReader;
use tantivy::index::SegmentComponent;
use tantivy::positions::PositionReader;
use tantivy::postings::BlockSegmentPostings;
use tantivy::query::{Bm25Weight, Scorer};
use tantivy::schema::IndexRecordOption;
use tantivy::{DocId, DocSet, Score, SeekDangerResult, SegmentReader, TERMINATED, Term};

/// The words' documents may be this many times those of the rarest one,
/// all added up. Reading a document's place in a block takes about a
/// fiftieth of the time of one positions lookup.
const WORTH: u64 = 16;

/// One word's postings, read block by block.
struct Word {
    postings: BlockSegmentPostings,
    reader: PositionReader,
    /// Added to its positions, so that the words of a match share one.
    shift: u32,
    /// Where in the block it stands, and on which document: `TERMINATED`
    /// past the last.
    at: usize,
    doc: DocId,
    /// How many positions the documents of the blocks before have.
    before: u64,
    /// How many the documents before `at` in the block have.
    skipped: usize,
    /// The block's positions, each as its distance from the one before it
    /// in its document, once `unpacked`.
    gaps: Vec<u32>,
    unpacked: bool,
}

impl Word {
    /// Moves to its first document at or after `target`, or stays when
    /// it's there or past it.
    fn seek(&mut self, target: DocId) -> DocId {
        while self.doc < target {
            let docs = self.postings.docs();
            let Some(&last) = docs.last() else {
                self.doc = TERMINATED;
                break;
            };
            let freqs = self.postings.freqs();
            if last >= target {
                while docs[self.at] < target {
                    self.skipped += freqs[self.at] as usize;
                    self.at += 1;
                }
                self.doc = docs[self.at];
                break;
            }
            self.before += u64::from(freqs.iter().sum::<u32>());
            self.postings.advance();
            (self.at, self.skipped, self.unpacked) = (0, 0, false);
        }
        self.doc
    }

    fn freq(&self) -> usize {
        self.postings.freq(self.at) as usize
    }

    /// The gaps of the document it stands on.
    fn gaps(&mut self) -> &[u32] {
        if !self.unpacked {
            let all = self.postings.freqs().iter().sum::<u32>();
            self.gaps.resize(all as usize, 0);
            self.reader.read(self.before, &mut self.gaps);
            self.unpacked = true;
        }
        &self.gaps[self.skipped..self.skipped + self.freq()]
    }

    /// Its positions in that document, shifted.
    fn positions(&mut self, out: &mut Vec<u32>) {
        let mut at = self.shift;
        out.clear();
        out.extend(self.gaps().iter().map(|gap| {
            at += gap;
            at
        }));
    }
}

/// A phrase's matches in a segment, asked for one document at a time
/// ([`DocSet::seek_danger`]).
pub(crate) struct Walk {
    words: Vec<Word>,
    norms: FieldNormReader,
    /// `None` without scoring.
    bm25: Option<Bm25Weight>,
    doc: DocId,
    /// How often the phrase occurs in `doc`.
    count: u32,
    /// Of Tantivy's scorer, whose place it takes: an intersection orders
    /// its clauses by them, and so adds their scores in that order.
    hint: u32,
    cost: u64,
    found: Vec<u32>,
    next: Vec<u32>,
}

impl Walk {
    /// A walk over `terms` (each with its place in the phrase, all in one
    /// field) in place of `scorer`; `None` when it isn't worth it, or when
    /// the positions can't be opened, which `scorer` holds open already.
    pub(crate) fn in_place_of(
        scorer: &dyn Scorer,
        terms: &[(usize, Term)],
        bm25: Option<Bm25Weight>,
        reader: &SegmentReader,
    ) -> tantivy::Result<Option<Walk>> {
        let Some((_, first)) = terms.first() else {
            return Ok(None);
        };
        let field = first.field();
        let postings = reader.inverted_index(field)?;
        let mut infos = Vec::with_capacity(terms.len());
        for (_, term) in terms {
            match postings.get_term_info(term)? {
                Some(info) => infos.push(info),
                None => return Ok(None),
            }
        }
        let docs = infos.iter().map(|i| u64::from(i.doc_freq));
        let rarest = docs.clone().min().unwrap_or(0);
        if docs.sum::<u64>() > rarest.saturating_mul(WORTH) {
            return Ok(None);
        }
        let Some(positions) = reader
            .open_read(SegmentComponent::Positions)
            .ok()
            .and_then(|file| CompositeFile::open(&file).ok()?.open_read(field))
        else {
            return Ok(None);
        };
        let end = terms.iter().map(|(at, _)| *at).max().unwrap_or(0);
        let mut words = Vec::with_capacity(terms.len());
        for ((at, _), info) in terms.iter().zip(&infos) {
            let bytes = positions.read_bytes_slice(info.positions_range.clone())?;
            let postings = postings.read_block_postings_from_terminfo(
                info,
                IndexRecordOption::WithFreqsAndPositions,
            )?;
            words.push(Word {
                doc: postings.docs().first().copied().unwrap_or(TERMINATED),
                postings,
                reader: PositionReader::open(bytes)?,
                shift: (end - at) as u32,
                at: 0,
                before: 0,
                skipped: 0,
                gaps: Vec::new(),
                unpacked: false,
            });
        }
        let norms = match &bm25 {
            Some(_) => reader.fieldnorms_readers().get_field(field)?,
            None => None,
        };
        Ok(Some(Walk {
            words,
            norms: norms.unwrap_or_else(|| FieldNormReader::constant(reader.max_doc(), 1)),
            bm25,
            doc: 0,
            count: 0,
            hint: scorer.size_hint(),
            cost: scorer.cost(),
            found: Vec::new(),
            next: Vec::new(),
        }))
    }

    /// How often the phrase occurs in the document every word stands on.
    fn occurs(&mut self) -> u32 {
        // Nearly always: each word once.
        if self.words.iter().all(|w| w.freq() == 1) {
            let mut at = self.words.iter_mut().map(|w| w.shift + w.gaps()[0]);
            let first = at.next();
            return u32::from(at.all(|p| Some(p) == first));
        }
        let (first, rest) = self.words.split_first_mut().expect("a phrase has words");
        first.positions(&mut self.found);
        for word in rest {
            word.positions(&mut self.next);
            in_both(&mut self.found, &self.next);
        }
        self.found.len() as u32
    }
}

/// Keeps what `a` has in common with `b`, both sorted.
fn in_both(a: &mut Vec<u32>, b: &[u32]) {
    let mut b = b.iter().copied().peekable();
    a.retain(|x| {
        while b.next_if(|y| y < x).is_some() {}
        b.next_if_eq(x).is_some()
    });
}

impl DocSet for Walk {
    fn advance(&mut self) -> DocId {
        self.seek(self.doc.saturating_add(1))
    }

    fn seek(&mut self, target: DocId) -> DocId {
        let mut at = target;
        while at < TERMINATED {
            match self.seek_danger(at) {
                SeekDangerResult::Found => return at,
                SeekDangerResult::SeekLowerBound(b) => at = b,
            }
        }
        self.doc = TERMINATED;
        TERMINATED
    }

    fn seek_danger(&mut self, target: DocId) -> SeekDangerResult {
        for word in &mut self.words {
            let doc = word.seek(target);
            if doc != target {
                return SeekDangerResult::SeekLowerBound(doc);
            }
        }
        self.count = self.occurs();
        if self.count == 0 {
            return SeekDangerResult::SeekLowerBound(target + 1);
        }
        self.doc = target;
        SeekDangerResult::Found
    }

    fn doc(&self) -> DocId {
        self.doc
    }

    fn size_hint(&self) -> u32 {
        self.hint
    }

    fn cost(&self) -> u64 {
        self.cost
    }
}

impl Scorer for Walk {
    fn score(&mut self) -> Score {
        match &self.bm25 {
            Some(w) => w.score(self.norms.fieldnorm_id(self.doc), self.count),
            None => 1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tantivy::indexer::NoMergePolicy;
    use tantivy::query::{EnableScoring, PhraseQuery, Query};
    use tantivy::schema::{Field, Schema, TEXT};
    use tantivy::{Index, IndexWriter, TantivyDocument, doc};

    use super::*;

    const WORDS: [&str; 4] = ["a", "b", "c", "d"];

    fn index(docs: &[Vec<usize>], per: usize) -> (Index, Field) {
        let mut schema = Schema::builder();
        let body = schema.add_text_field("body", TEXT);
        let index = Index::create_in_ram(schema.build());
        let mut w: IndexWriter<TantivyDocument> =
            index.writer_with_num_threads(1, 15 << 20).unwrap();
        w.set_merge_policy(Box::new(NoMergePolicy));
        for part in docs.chunks(per) {
            for words in part {
                let text: Vec<&str> = words.iter().map(|w| WORDS[*w]).collect();
                w.add_document(doc!(body => text.join(" "))).unwrap();
            }
            w.commit().unwrap();
        }
        (index, body)
    }

    proptest! {
        /// Asked about the same documents, a walk says what Tantivy's own
        /// scorer says, and counts and scores each match alike, to the bit:
        /// words that repeat in a name and in the phrase, places left out,
        /// posting blocks begun, crossed and left unread.
        #[test]
        fn a_walk_is_tantivys_scorer(
            docs in proptest::collection::vec(
                proptest::collection::vec(0..WORDS.len(), 0..9), 1..700),
            per in 100usize..700,
            words in proptest::collection::vec((0..WORDS.len(), 1usize..3), 2..5),
            steps in proptest::collection::vec(prop_oneof![9 => 1u32..4, 1 => 1u32..400], 1..700),
            scored in any::<bool>(),
        ) {
            let (index, body) = index(&docs, per);
            let mut at = 0;
            let terms: Vec<(usize, Term)> = words
                .iter()
                .map(|(w, gap)| {
                    at += gap;
                    (at, Term::from_field_text(body, WORDS[*w]))
                })
                .collect();
            let searcher = index.reader().unwrap().searcher();
            let scoring = || match scored {
                true => EnableScoring::enabled_from_searcher(&searcher),
                false => EnableScoring::disabled_from_searcher(&searcher),
            };
            let phrase = PhraseQuery::new_with_offset_and_slop(terms.clone(), 0);
            let weight = phrase.weight(scoring()).unwrap();
            for reader in searcher.segment_readers() {
                let bm25 = scored.then(|| {
                    let all: Vec<Term> = terms.iter().map(|(_, t)| t.clone()).collect();
                    Bm25Weight::for_terms(&searcher, &all).unwrap()
                });
                let mut own = weight.scorer(reader, 1.0).unwrap();
                let walk = Walk::in_place_of(own.as_ref(), &terms, bm25, reader).unwrap();
                let Some(mut walk) = walk else { continue };
                prop_assert_eq!((walk.size_hint(), walk.cost()), (own.size_hint(), own.cost()));
                let mut target = 0;
                for step in &steps {
                    target += step;
                    if target >= reader.max_doc() {
                        break;
                    }
                    if own.doc() < target {
                        own.seek(target);
                    }
                    let found = walk.seek_danger(target);
                    if own.doc() == target {
                        prop_assert_eq!(found, SeekDangerResult::Found, "{}", target);
                        prop_assert_eq!(walk.doc(), target);
                        prop_assert_eq!(walk.score().to_bits(), own.score().to_bits());
                    } else {
                        let SeekDangerResult::SeekLowerBound(b) = found else {
                            return Err(TestCaseError::fail(format!("found {target}")));
                        };
                        prop_assert!(target < b && b <= own.doc(), "{} {}", target, b);
                    }
                }
            }
        }
    }

    /// Beside a word far rarer than the others, a phrase is left to
    /// Tantivy, which skips to the rare word's documents.
    #[test]
    fn a_rare_word_is_not_walked_to() {
        let mut docs = vec![vec![0]; 400];
        docs[200] = vec![0, 1];
        let (index, body) = index(&docs, 400);
        let searcher = index.reader().unwrap().searcher();
        let reader = searcher.segment_reader(0);
        let term = |w| Term::from_field_text(body, w);
        for (words, walks) in [(["a", "b"], false), (["a", "a"], true)] {
            let terms = vec![(0, term(words[0])), (1, term(words[1]))];
            let scoring = EnableScoring::disabled_from_searcher(&searcher);
            let own = PhraseQuery::new_with_offset(terms.clone())
                .weight(scoring)
                .unwrap()
                .scorer(reader, 1.0)
                .unwrap();
            let walk = Walk::in_place_of(own.as_ref(), &terms, None, reader).unwrap();
            assert_eq!(walk.is_some(), walks, "{words:?}");
        }
    }
}
