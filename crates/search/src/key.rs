//! The 32-bit key terms of schema v10 (X-index-bytes), checked against
//! their 64-bit columns.
//!
//! `payload_sig_key` and `title_identity` hold [`narrow`](crate::schema::narrow)ed keys: half
//! the term dictionary of a 64-bit key, but two keys can share a term.
//! [`KeyQuery`] reads the term's postings and keeps a document only where
//! its 64-bit column (`payload_sig`, `group_key`) holds the key itself,
//! so it matches exactly the documents a 64-bit term would: a collision
//! of the narrow terms neither adds a document nor drops one. On an older
//! index ([`Fields::narrow_keys`] false) the term is the key and nothing
//! is checked.

use tantivy::columnar::Column;
use tantivy::query::{EmptyQuery, EmptyScorer, EnableScoring, Explanation, Query, Scorer, Weight};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DocId, DocSet, Score, SegmentReader, TERMINATED, Term};

use crate::compile::ABSENT;
use crate::schema::Fields;

type Q = Box<dyn Query>;

/// The documents whose key is `key`: those with its term in `field`
/// whose `column` (a 64-bit fast field) holds `key`; with no column, all
/// of the term's documents. Scores a constant (the boost).
#[derive(Clone, Debug)]
pub(crate) struct KeyQuery {
    term: Term,
    key: u64,
    column: Option<Field>,
}

impl KeyQuery {
    /// The documents whose own `payload_sig` is `sig`: by
    /// `payload_sig_key`, checked against `payload_sig` (v10), or by
    /// `payload_sig`'s own term on an older index. Nothing where the
    /// index lacks the field.
    pub(crate) fn sig(f: &Fields, sig: u64) -> Q {
        KeyQuery::of(f, f.sig_terms(), f.payload_sig, sig)
    }

    /// The documents whose title identity is `key`: by `title_identity`,
    /// checked against `group_key`, which holds the same value (v10), or
    /// by its 64-bit term on an older index.
    pub(crate) fn identity(f: &Fields, key: u64) -> Q {
        KeyQuery::of(f, f.title_identity, f.group_key, key)
    }

    fn of(f: &Fields, field: Field, column: Field, key: u64) -> Q {
        if field == ABSENT || (f.narrow_keys && column == ABSENT) {
            return Box::new(EmptyQuery);
        }
        Box::new(KeyQuery {
            term: Term::from_field_u64(field, f.key_term(key)),
            key,
            column: f.narrow_keys.then_some(column),
        })
    }
}

impl Query for KeyQuery {
    fn weight(&self, _: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(self.clone()))
    }

    fn query_terms<'a>(&'a self, visitor: &mut dyn FnMut(&'a Term, bool)) {
        visitor(&self.term, false);
    }
}

impl KeyQuery {
    /// The checked postings in one segment, at their first match.
    fn checked(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Option<Checked>> {
        let Some(postings) = reader
            .inverted_index(self.term.field())?
            .read_postings(&self.term, IndexRecordOption::Basic)?
        else {
            return Ok(None);
        };
        let column = match self.column {
            Some(field) => {
                let name = reader.schema().get_field_name(field);
                // A segment without the column holds no checked key.
                match reader.fast_fields().column_opt::<u64>(name)? {
                    Some(c) => Some(c),
                    None => return Ok(None),
                }
            }
            None => None,
        };
        Ok(Some(Checked::new(
            Box::new(postings),
            column,
            self.key,
            boost,
        )))
    }
}

impl Weight for KeyQuery {
    fn count(&self, reader: &SegmentReader) -> tantivy::Result<u32> {
        // Unchecked and nothing deleted: the term's own count, as
        // Tantivy's term weight reads it.
        if self.column.is_none() && reader.num_deleted_docs() == 0 {
            let info = reader
                .inverted_index(self.term.field())?
                .get_term_info(&self.term)?;
            return Ok(info.map_or(0, |i| i.doc_freq));
        }
        let mut scorer = self.scorer(reader, 1.0)?;
        Ok(match reader.alive_bitset() {
            Some(alive) => scorer.count(alive),
            None => scorer.count_including_deleted(),
        })
    }

    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        Ok(match self.checked(reader, boost)? {
            Some(c) => Box::new(c),
            None => Box::new(EmptyScorer),
        })
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let mut scorer = self.scorer(reader, 1.0)?;
        // A scorer already past `doc` can't seek back to it.
        if scorer.doc() > doc || scorer.seek(doc) != doc {
            return Err(tantivy::TantivyError::InvalidArgument(format!(
                "document {doc} has no key {:016x}",
                self.key
            )));
        }
        Ok(Explanation::new("KeyQuery", scorer.score()))
    }
}

/// A key term's postings, each document kept only where `column` holds
/// `key` (every one without a column).
struct Checked {
    postings: Box<dyn DocSet>,
    column: Option<Column<u64>>,
    key: u64,
    boost: Score,
}

impl Checked {
    fn new(
        postings: Box<dyn DocSet>,
        column: Option<Column<u64>>,
        key: u64,
        boost: Score,
    ) -> Checked {
        let mut c = Checked {
            postings,
            column,
            key,
            boost,
        };
        c.settle();
        c
    }

    /// Moves to the first document from here whose key is `key`.
    fn settle(&mut self) -> DocId {
        loop {
            let doc = self.postings.doc();
            if doc == TERMINATED || holds(self.column.as_ref(), doc, self.key) {
                return doc;
            }
            self.postings.advance();
        }
    }
}

/// Whether `doc`'s value in `column` is `key` (always, without one).
/// The key columns hold one value a document.
#[inline]
pub(crate) fn holds(column: Option<&Column<u64>>, doc: DocId, key: u64) -> bool {
    column.is_none_or(|c| c.first(doc) == Some(key))
}

impl DocSet for Checked {
    fn advance(&mut self) -> DocId {
        self.postings.advance();
        self.settle()
    }

    fn seek(&mut self, target: DocId) -> DocId {
        self.postings.seek(target);
        self.settle()
    }

    fn doc(&self) -> DocId {
        self.postings.doc()
    }

    fn size_hint(&self) -> u32 {
        self.postings.size_hint()
    }
}

impl Scorer for Checked {
    fn score(&mut self) -> Score {
        self.boost
    }
}

/// The term a MinHash band is indexed under in `f`'s index: narrowed
/// in v10. Band matches are candidates the caller confirms on the stored
/// sizes, so a shared narrow term only adds a candidate.
pub(crate) fn band_term(f: &Fields, band: u64) -> Term {
    Term::from_field_u64(f.group_minhash, f.key_term(band))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::narrow;
    use tantivy::collector::DocSetCollector;
    use tantivy::{Index, TantivyDocument};

    /// Keys whose 32-bit terms are equal: `a ^ b` has the same bits in
    /// both halves.
    const A: u64 = 0x0123_4567_89ab_cdef;
    const B: u64 = A ^ 0x5a5a_0f0f_5a5a_0f0f;

    #[test]
    fn colliding_keys_share_a_term_and_nothing_else() {
        assert_ne!(A, B);
        assert_eq!(narrow(A), narrow(B));
        assert!(narrow(A) <= u64::from(u32::MAX));
        // Either half alone changes the term.
        assert_ne!(narrow(A), narrow(A ^ 1));
        assert_ne!(narrow(A), narrow(A ^ (1 << 40)));
    }

    /// Documents by id, each with its (sig, identity), in one index with
    /// only the key fields: v10's (`narrow_keys`), or v9's, where
    /// `payload_sig` is indexed and fast and every term is a full key.
    fn index(docs: &[(u64, Option<u64>, Option<u64>)], narrow_keys: bool) -> (Index, Fields) {
        use tantivy::schema::{FAST, INDEXED, Schema};
        let mut b = Schema::builder();
        let (_, mut f) = crate::schema::build();
        f.narrow_keys = narrow_keys;
        f.id = b.add_u64_field("id", INDEXED | FAST);
        if narrow_keys {
            f.payload_sig = b.add_u64_field("payload_sig", FAST);
            f.payload_sig_key = b.add_u64_field("payload_sig_key", INDEXED);
        } else {
            f.payload_sig = b.add_u64_field("payload_sig", INDEXED | FAST);
            f.payload_sig_key = ABSENT;
        }
        f.title_identity = b.add_u64_field("title_identity", INDEXED);
        f.group_key = b.add_u64_field("group_key", FAST);
        let index = Index::create_in_ram(b.build());
        let mut w = index.writer_with_num_threads(1, 15 << 20).unwrap();
        for &(id, sig, identity) in docs {
            let mut d = TantivyDocument::new();
            d.add_u64(f.id, id);
            if let Some(s) = sig {
                d.add_u64(f.payload_sig, s);
                if narrow_keys {
                    d.add_u64(f.payload_sig_key, narrow(s));
                }
            }
            if let Some(k) = identity {
                d.add_u64(f.title_identity, f.key_term(k));
                d.add_u64(f.group_key, k);
            }
            w.add_document(d).unwrap();
        }
        w.commit().unwrap();
        (index, f)
    }

    fn ids(index: &Index, q: &dyn Query) -> Vec<u64> {
        let searcher = index.reader().unwrap().searcher();
        let mut out: Vec<u64> = searcher
            .search(q, &DocSetCollector)
            .unwrap()
            .into_iter()
            .map(|a| {
                searcher
                    .segment_reader(a.segment_ord)
                    .fast_fields()
                    .u64("id")
                    .unwrap()
                    .first(a.doc_id)
                    .unwrap()
            })
            .collect();
        out.sort_unstable();
        out
    }

    #[test]
    fn a_forced_collision_matches_only_the_full_key() {
        // 1 and 3 hold A, 2 holds B: the same 32-bit term.
        let docs = [
            (1, Some(A), Some(B)),
            (2, Some(B), Some(A)),
            (3, Some(A), None),
            (4, None, Some(B)),
            (5, Some(A ^ 1), Some(A ^ 1)),
        ];
        let (index, f) = index(&docs, true);
        assert_eq!(ids(&index, &*KeyQuery::sig(&f, A)), [1, 3]);
        assert_eq!(ids(&index, &*KeyQuery::sig(&f, B)), [2]);
        assert_eq!(ids(&index, &*KeyQuery::identity(&f, A)), [2]);
        assert_eq!(ids(&index, &*KeyQuery::identity(&f, B)), [1, 4]);
        assert_eq!(ids(&index, &*KeyQuery::sig(&f, A ^ 1)), [5]);
        // A key no document holds, whose term a document has.
        let c = A ^ 0x0101_0101_0101_0101;
        assert_eq!(narrow(c), narrow(A));
        assert!(ids(&index, &*KeyQuery::sig(&f, c)).is_empty());
        // The narrow term itself holds every colliding document.
        let raw = tantivy::query::TermQuery::new(
            Term::from_field_u64(f.payload_sig_key, narrow(A)),
            IndexRecordOption::Basic,
        );
        assert_eq!(ids(&index, &raw), [1, 2, 3]);
    }

    #[test]
    fn an_older_index_is_read_by_its_full_terms() {
        let docs = [(1, Some(A), Some(B)), (2, Some(B), Some(A))];
        let (index, f) = index(&docs, false);
        assert_eq!(f.sig_terms(), f.payload_sig);
        assert_eq!(f.key_term(A), A);
        assert_eq!(ids(&index, &*KeyQuery::sig(&f, A)), [1]);
        assert_eq!(ids(&index, &*KeyQuery::identity(&f, A)), [2]);
        // No column is read: the term alone decides, and counts.
        let q = KeyQuery::sig(&f, A);
        assert!(q.downcast_ref::<KeyQuery>().unwrap().column.is_none());
        let searcher = index.reader().unwrap().searcher();
        let w = q
            .weight(EnableScoring::disabled_from_searcher(&searcher))
            .unwrap();
        assert_eq!(w.count(searcher.segment_reader(0)).unwrap(), 1);
    }

    /// The term's own count includes deleted documents, so it isn't used
    /// where a segment has one.
    #[test]
    fn an_older_index_never_counts_a_deleted_document() {
        let docs = [(1, Some(A), None), (2, Some(A), None), (3, Some(B), None)];
        let (index, f) = index(&docs, false);
        let mut w: tantivy::IndexWriter = index.writer_with_num_threads(1, 15 << 20).unwrap();
        w.delete_term(Term::from_field_u64(f.id, 1));
        w.commit().unwrap();
        let searcher = index.reader().unwrap().searcher();
        assert_eq!(searcher.segment_reader(0).num_deleted_docs(), 1);
        let q = KeyQuery::sig(&f, A);
        assert!(q.downcast_ref::<KeyQuery>().unwrap().column.is_none());
        assert_eq!(q.count(&searcher).unwrap(), 1);
    }

    /// The ids a compiled query finds, sorted.
    fn found(index: &crate::SearchIndex, q: &crate::Compiled) -> Vec<u64> {
        let mut ids: Vec<u64> = index
            .search(q, 100)
            .unwrap()
            .hits
            .iter()
            .map(|h| h.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Every search path that reads a key, on documents whose keys share
    /// their 32-bit terms: `sig:` by signature and by info hash, the
    /// payload narrowing, "other versions", the similar-payload window
    /// and its exclusion of identical clones. None finds a torrent by
    /// another key's term or loses one; only MinHash candidates, which
    /// the caller confirms on the stored sizes, include the colliding
    /// band's torrents.
    #[test]
    fn every_key_path_holds_under_a_forced_collision() {
        let hash = |id: u64| [id as u8; 20];
        let stored: crate::hashes::Resolved = (1..=5).map(|id| (hash(id), vec![id])).collect();
        let index = crate::SearchIndex::in_memory()
            .unwrap()
            .with_hash_ids(std::sync::Arc::new(stored));
        let f = *index.fields();
        assert!(f.narrow_keys);
        // (id, signature, identity, band)
        type Keys = (Option<u64>, Option<u64>, Option<u64>);
        let docs: [(u64, Keys); 5] = [
            (1, (Some(A), Some(B), Some(A))),
            (2, (Some(B), Some(A), Some(B))),
            (3, (Some(A), Some(A), Some(A))),
            (4, (None, Some(B), None)),
            (5, (Some(A ^ 1), Some(A ^ 1), Some(A ^ 1))),
        ];
        {
            let (raw, reader) = index.raw();
            let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 15 << 20).unwrap();
            for (id, (sig, identity, band)) in docs {
                let mut d = TantivyDocument::new();
                d.add_u64(f.id, id);
                d.add_text(f.name, format!("doc{id}"));
                d.add_i64(f.discovered, 1_700_000_000);
                if let Some(s) = sig {
                    d.add_u64(f.payload_sig, s);
                    d.add_u64(f.payload_sig_key, narrow(s));
                }
                if let Some(k) = identity {
                    d.add_u64(f.title_identity, narrow(k));
                    d.add_u64(f.group_key, k);
                }
                if let Some(b) = band {
                    d.add_u64(f.group_minhash, narrow(b));
                }
                w.add_document(d).unwrap();
            }
            w.commit().unwrap();
            reader.reload().unwrap();
        }
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let parsed = |q: &str| index.query(&crate::parse(q).unwrap(), 0);
        let by = |q: String| found(&index, &parsed(&q));
        assert_eq!(by(format!("sig:{A:016x}")), [1, 3]);
        assert_eq!(by(format!("sig:{B:016x}")), [2]);
        assert_eq!(
            by(format!("sig:{:016x}", A ^ 0x0101_0101_0101_0101)),
            [] as [u64; 0]
        );
        // Same payload as a torrent: its signature's torrents.
        assert_eq!(by(format!("sig:{}", hex(&hash(1)))), [1, 3]);
        assert_eq!(by(format!("sig:{}", hex(&hash(2)))), [2]);
        assert_eq!(by(format!("sig:{}", hex(&hash(4)))), [4]);
        let cancel = crate::CancelToken::new();
        let all = crate::parse("").unwrap();
        let payload = |sig| {
            found(
                &index,
                &index.query_payload_sig(&all, sig, 0, &cancel).unwrap(),
            )
        };
        assert_eq!(payload(A), [1, 3]);
        assert_eq!(payload(B), [2]);
        let versions = |key| {
            found(
                &index,
                &index
                    .query_title_identity(&all, key, 0, 0, &cancel)
                    .unwrap()
                    .expect("a complete field"),
            )
        };
        assert_eq!(versions(A), [2, 3]);
        assert_eq!(versions(B), [1, 4]);
        assert_eq!(versions(A ^ 1), [5]);
        let similar = |except| {
            let (mut ids, more) = index
                .torrents_with_minhash_bands(&[A], except, &all, 100, &cancel)
                .unwrap();
            assert!(!more);
            ids.sort_unstable();
            ids
        };
        // Band candidates share a term: 2 is one by B's band.
        assert_eq!(similar(None), [1, 2, 3]);
        // A window too small for every candidate says more matched, so a
        // colliding candidate that takes a place in it never hides the
        // cut (the API reports the list as truncated).
        let (ids, more) = index
            .torrents_with_minhash_bands(&[A], None, &all, 2, &cancel)
            .unwrap();
        assert_eq!((ids.len(), more), (2, true));
        // The clones left out are exactly A's, never B's that share its
        // term; and the other way round.
        assert_eq!(similar(Some(A)), [2]);
        assert_eq!(similar(Some(B)), [1, 3]);
    }

    #[test]
    fn a_missing_field_matches_nothing() {
        let (_, mut f) = crate::schema::build();
        f.payload_sig_key = ABSENT;
        assert!(KeyQuery::sig(&f, A).downcast_ref::<EmptyQuery>().is_some());
        let (_, mut f) = crate::schema::build();
        f.group_key = ABSENT;
        assert!(
            KeyQuery::identity(&f, A)
                .downcast_ref::<EmptyQuery>()
                .is_some()
        );
    }

    #[test]
    fn seeks_and_explains_land_on_checked_documents() {
        let docs: Vec<_> = (0..300u64)
            .map(|i| (i, Some(if i % 3 == 0 { A } else { B }), None))
            .collect();
        let (index, f) = index(&docs, true);
        let searcher = index.reader().unwrap().searcher();
        let seg = searcher.segment_reader(0);
        let q = KeyQuery::sig(&f, A);
        let w = q
            .weight(EnableScoring::disabled_from_searcher(&searcher))
            .unwrap();
        let mut s = w.scorer(seg, 2.0).unwrap();
        assert_eq!(s.doc(), 0);
        assert_eq!(s.seek(100), 102);
        assert_eq!(s.score(), 2.0);
        assert_eq!(s.advance(), 105);
        assert!(w.explain(seg, 3).is_ok());
        assert!(w.explain(seg, 4).is_err());
        assert_eq!(w.count(seg).unwrap(), 100);
        // A document before the first match explains as none, without
        // seeking back.
        let b = KeyQuery::sig(&f, B)
            .weight(EnableScoring::disabled_from_searcher(&searcher))
            .unwrap();
        assert!(b.explain(seg, 0).is_err());
        assert!(b.explain(seg, 1).is_ok());
        assert_eq!(b.count(seg).unwrap(), 200);
    }
}
