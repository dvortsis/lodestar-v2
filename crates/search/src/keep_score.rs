//! A clause that keeps its score when it matches everything
//! (docs/decisions/2026-12-22-X-regex-tie-order.md).
//!
//! Tantivy's boolean query takes an [`AllScorer`] for no clause at all:
//! beside a required clause it adds nothing, and under `|` several add 1
//! between them, last. Which clauses are one varies by segment: a range
//! that covers it, `-x` where no document has `x`, and any query left with
//! only such a clause once its others match nothing there. With a `/…/`
//! clause among those others, it also varies by how much that clause
//! verified, and so would the score. A clause wrapped here is never taken
//! for one.

use std::sync::Arc;

use tantivy::query::{AllScorer, ConstScorer, EnableScoring, Explanation, Query, Scorer, Weight};
use tantivy::{DocId, Score, SeekDangerResult, SegmentReader, Term};

/// A query whose scorer is never a bare [`AllScorer`]: it matches and
/// scores as the query it holds, which never holds a `/…/` clause: the
/// passes over those ([`crate::regex_verify::seal`]) don't look in here.
#[derive(Debug, Clone)]
pub(crate) struct KeepScore(Arc<dyn Query>);

impl KeepScore {
    pub(crate) fn new(query: Box<dyn Query>) -> KeepScore {
        debug_assert!(!crate::regex_verify::holds_regex(query.as_ref()));
        KeepScore(Arc::from(query))
    }
}

impl Query for KeepScore {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        let inner = self.0.weight(scoring)?;
        // Without scores there's nothing to keep, and the shortcut helps.
        Ok(match scoring.is_scoring_enabled() {
            true => Box::new(KeepWeight(inner)),
            false => inner,
        })
    }

    fn query_terms<'a>(&'a self, visitor: &mut dyn FnMut(&'a Term, bool)) {
        self.0.query_terms(visitor);
    }
}

struct KeepWeight(Box<dyn Weight>);

impl Weight for KeepWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        Ok(keep(self.0.scorer(reader, boost)?))
    }

    fn scorer_danger(
        &self,
        reader: &SegmentReader,
        target: DocId,
        boost: Score,
    ) -> tantivy::Result<(SeekDangerResult, Box<dyn Scorer>)> {
        let (found, scorer) = self.0.scorer_danger(reader, target, boost)?;
        Ok((found, keep(scorer)))
    }

    fn count(&self, reader: &SegmentReader) -> tantivy::Result<u32> {
        self.0.count(reader)
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        self.0.explain(reader, doc)
    }
}

/// An [`AllScorer`] as a constant of the same score; any other as it is.
fn keep(mut scorer: Box<dyn Scorer>) -> Box<dyn Scorer> {
    if scorer.is::<AllScorer>() {
        let score = scorer.score();
        Box::new(ConstScorer::new(scorer, score))
    } else {
        scorer
    }
}

#[cfg(test)]
mod tests {
    use tantivy::collector::TopDocs;
    use tantivy::query::{AllQuery, BooleanQuery, Occur};

    use super::*;

    /// Beside a required clause, everything adds 0 bare and 1 kept.
    #[test]
    fn a_kept_clause_that_matches_everything_adds_its_score() {
        let (index, _) = crate::testing::index_with(10, 1);
        let word = || {
            Box::new(tantivy::query::ConstScoreQuery::new(
                index
                    .query(&crate::parse("half").unwrap(), 0)
                    .query
                    .box_clone(),
                2.0,
            )) as Box<dyn Query>
        };
        let scores = |all: Box<dyn Query>| -> Vec<(Score, DocId)> {
            let q = BooleanQuery::new(vec![(Occur::Must, word()), (Occur::Must, all)]);
            index
                .raw()
                .1
                .searcher()
                .search(&q, &TopDocs::with_limit(10).order_by_score())
                .unwrap()
                .into_iter()
                .map(|(s, a)| (s, a.doc_id))
                .collect()
        };
        let each = |s: Score| [0, 2, 4, 6, 8].map(|d| (s, d)).to_vec();
        assert_eq!(scores(Box::new(AllQuery)), each(2.0));
        assert_eq!(
            scores(Box::new(KeepScore::new(Box::new(AllQuery)))),
            each(3.0)
        );
    }
}
