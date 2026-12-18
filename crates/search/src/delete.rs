//! A delete by term that holds only the term until the writer's next
//! commit (X-delete-weight-lite).
//!
//! tantivy's `IndexWriter::delete_term` queues a `TermQuery`'s weight,
//! which builds a BM25 weight with a 1 KiB term-frequency cache even with
//! scoring off. tantivy keeps every queued delete until the next commit,
//! so a commit window of 100,000 deletes held about 120 MB. [`TermDelete`]'s
//! weight is the term alone, about 72 B a queued delete.
//!
//! The documents it deletes are exactly the term's postings, as with
//! `delete_term`. A field that isn't indexed has none: there it hands over
//! to tantivy's `TermQuery` (which reads a fast field instead, or fails
//! and deletes nothing), so the result is tantivy's in every case. The property test below compares the two on every
//! `cargo test`, so a tantivy upgrade that changes how `delete_query`
//! applies a weight fails there.

use tantivy::query::{
    ConstScorer, EmptyScorer, EnableScoring, Explanation, Query, Scorer, TermQuery, Weight,
};
use tantivy::schema::IndexRecordOption;
use tantivy::{DocId, IndexWriter, Opstamp, Score, SegmentReader, Term};

/// Queues a delete of every document with `term`, for the writer's next
/// commit. Never fails, as `IndexWriter::delete_term`.
pub(crate) fn delete_term(writer: &IndexWriter, term: Term) -> Opstamp {
    match writer.delete_query(Box::new(TermDelete(term.clone()))) {
        Ok(stamp) => stamp,
        // Unreachable: the weight can't fail. tantivy's own path keeps the
        // never-fail signature.
        Err(_) => writer.delete_term(term),
    }
}

/// The documents with one term, as a delete target: no scoring state.
#[derive(Clone, Debug)]
pub(crate) struct TermDelete(pub(crate) Term);

impl Query for TermDelete {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        let entry = scoring.schema().get_field_entry(self.0.field());
        if !entry.is_indexed() {
            // tantivy's path, not ours: never one of the index's own
            // deletes, whose fields are all indexed.
            return TermQuery::new(self.0.clone(), IndexRecordOption::Basic).weight(scoring);
        }
        Ok(Box::new(TermDeleteWeight(self.0.clone())))
    }
}

struct TermDeleteWeight(Term);

impl Weight for TermDeleteWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        let postings = reader
            .inverted_index(self.0.field())?
            .read_postings(&self.0, IndexRecordOption::Basic)?;
        Ok(match postings {
            Some(p) => Box::new(ConstScorer::new(p, boost)),
            None => Box::new(EmptyScorer),
        })
    }

    fn explain(&self, _: &SegmentReader, _: DocId) -> tantivy::Result<Explanation> {
        Ok(Explanation::new("TermDelete", 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use tantivy::collector::DocSetCollector;
    use tantivy::query::AllQuery;
    use tantivy::schema::{FAST, INDEXED, STORED, Schema, Value};
    use tantivy::{Index, TantivyDocument, doc};

    #[derive(Clone, Debug)]
    enum Op {
        Add(u64),
        Delete(u64),
        Commit,
    }

    fn op() -> impl Strategy<Value = Op> {
        // Few distinct ids, so ids repeat, deletes hit, and some miss.
        prop_oneof![
            4 => (0u64..12).prop_map(Op::Add),
            3 => (0u64..14).prop_map(Op::Delete),
            1 => Just(Op::Commit),
        ]
    }

    /// How the id field is stored: the index's own are all indexed.
    #[derive(Clone, Copy, Debug)]
    enum Kind {
        Indexed,
        FastOnly,
        StoredOnly,
    }

    fn kind() -> impl Strategy<Value = Kind> {
        prop_oneof![
            6 => Just(Kind::Indexed),
            1 => Just(Kind::FastOnly),
            1 => Just(Kind::StoredOnly),
        ]
    }

    /// The alive documents, as (stored id, add order), after `ops` with
    /// either delete. The add order tells duplicates apart.
    fn alive(ops: &[Op], kind: Kind, lite: bool) -> Vec<(u64, u64)> {
        let mut b = Schema::builder();
        let id = match kind {
            Kind::Indexed => b.add_u64_field("id", FAST | INDEXED | STORED),
            Kind::FastOnly => b.add_u64_field("id", FAST | STORED),
            Kind::StoredOnly => b.add_u64_field("id", STORED),
        };
        let seq = b.add_u64_field("seq", STORED);
        let index = Index::create_in_ram(b.build());
        let mut w: IndexWriter = index.writer_with_num_threads(1, 15 << 20).unwrap();
        let mut n = 0u64;
        for op in ops {
            match *op {
                Op::Add(i) => {
                    w.add_document(doc!(id => i, seq => n)).unwrap();
                    n += 1;
                }
                Op::Delete(i) => {
                    let t = Term::from_field_u64(id, i);
                    if lite {
                        delete_term(&w, t);
                    } else {
                        w.delete_term(t);
                    }
                }
                Op::Commit => {
                    w.commit().unwrap();
                }
            }
        }
        w.commit().unwrap();
        let searcher = index.reader().unwrap().searcher();
        let docs = searcher.search(&AllQuery, &DocSetCollector).unwrap();
        let mut out: Vec<(u64, u64)> = docs
            .into_iter()
            .map(|a| {
                let d: TantivyDocument = searcher.doc(a).unwrap();
                let get = |f| d.get_first(f).and_then(|v| v.as_u64()).unwrap();
                (get(id), get(seq))
            })
            .collect();
        out.sort_unstable();
        out
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(96))]
        /// The same documents survive as with tantivy's `delete_term`,
        /// whatever the order of adds, deletes and commits (a delete
        /// reaches only documents added before it) and however the field
        /// is stored. It runs on every `cargo test`: a tantivy upgrade
        /// that changes how `delete_query` applies a weight fails here.
        #[test]
        fn deletes_exactly_what_delete_term_does(
            ops in proptest::collection::vec(op(), 0..60),
            kind in kind(),
        ) {
            prop_assert_eq!(alive(&ops, kind, true), alive(&ops, kind, false));
        }
    }

    #[test]
    fn a_delete_reaches_only_what_was_added_before_it() {
        use Op::*;
        let ops = [Add(1), Commit, Add(1), Delete(1), Add(1)];
        assert_eq!(alive(&ops, Kind::Indexed, true), vec![(1, 2)]);
        assert_eq!(alive(&ops, Kind::Indexed, false), vec![(1, 2)]);
    }

    #[test]
    fn an_absent_term_deletes_nothing() {
        use Op::*;
        let ops = [Add(1), Add(2), Commit, Delete(9)];
        assert_eq!(alive(&ops, Kind::Indexed, true), vec![(1, 0), (2, 1)]);
    }

    #[test]
    fn a_field_that_isnt_indexed_deletes_as_tantivy() {
        use Op::*;
        let ops = [Add(1), Commit, Delete(1), Add(2), Delete(2), Add(3)];
        // A fast field: tantivy reads it instead of postings.
        assert_eq!(alive(&ops, Kind::FastOnly, true), vec![(3, 2)]);
        assert_eq!(alive(&ops, Kind::FastOnly, false), vec![(3, 2)]);
        // Neither: tantivy's delete fails and deletes nothing.
        let all = vec![(1, 0), (2, 1), (3, 2)];
        assert_eq!(alive(&ops, Kind::StoredOnly, true), all);
        assert_eq!(alive(&ops, Kind::StoredOnly, false), all);
    }

    #[test]
    fn uncommitted_documents_are_deleted_too() {
        use Op::*;
        let ops = [Add(3), Add(4), Delete(3)];
        assert_eq!(alive(&ops, Kind::Indexed, true), vec![(4, 1)]);
    }
}
