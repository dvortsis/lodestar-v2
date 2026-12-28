//! Zero-result recovery (architecture §10.4 "No results"): what a query
//! would match with one of its top-level clauses removed, counted on the
//! snapshot the empty answer came from.
//!
//! The cost is bounded three ways: at most [`MAX_CLAUSES`] clauses, one
//! deadline shared by every count, and a count that's exact only up to
//! [`EXACT_UP_TO`] matches and estimated (`approx`) above it, sooner than
//! a total is: up to eight of them share the deadline. A count the deadline cut off, anywhere in it, is `None`,
//! never 0 or a rough estimate, and so is every count after it.

use std::time::Duration;

use crate::cancel::CancelToken;
use crate::compile::has_stem_alternative;
use crate::count::{self, Policy, Total};
use crate::index::{Error, Result, STEM_FALLBACK_BELOW};
use crate::lease::Lease;
use crate::query::{Node, TextField};

/// Clauses counted at most. The active-filter strip rarely holds more,
/// and on the bench corpus all of them together fit [`RECOVERY_BUDGET`]
/// (decision B-search-recovery).
pub const MAX_CLAUSES: usize = 8;

/// The deadline every count of one response shares, after the search
/// itself.
pub const RECOVERY_BUDGET: Duration = Duration::from_millis(20);

/// A count of up to this many matches is exact, a larger one the sampled
/// estimate: within about 4% at this size (one standard deviation,
/// `count.rs`), less above it, and never under this. A suggestion says about how much removing
/// a clause gives; the search it leads to counts for itself.
pub const EXACT_UP_TO: usize = 10_000;

/// The top-level clauses of `node` (the `of` of a root `And`, else the
/// root alone; `All` has none).
pub fn top_level(node: &Node) -> &[Node] {
    match node {
        Node::All => &[],
        Node::And { of } => of,
        n => std::slice::from_ref(n),
    }
}

/// `node` with top-level clause `index` removed: one left is unwrapped,
/// none is `All`. The UI's `rootWithout` does the same, so a clause's
/// index removes the clause that was counted.
pub fn without_clause(node: &Node, index: usize) -> Node {
    let mut kept: Vec<Node> = top_level(node)
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != index)
        .map(|(_, n)| n.clone())
        .collect();
    match kept.len() {
        0 => Node::All,
        1 => kept.pop().expect("one"),
        _ => Node::And { of: kept },
    }
}

/// The removals worth counting: the top-level clauses of a query that
/// has at least two (removing a query's only clause browses everything),
/// at most [`MAX_CLAUSES`] of them: structured clauses (the filter
/// strip's chips) first, then free text, each group in query order. Each
/// is the clause's index and the query without it.
pub fn removals(node: &Node) -> Vec<(usize, Node)> {
    let clauses = top_level(node);
    if clauses.len() < 2 {
        return Vec::new();
    }
    let (text, chips): (Vec<usize>, Vec<usize>) =
        (0..clauses.len()).partition(|&i| free_text(&clauses[i]));
    chips
        .into_iter()
        .chain(text)
        .take(MAX_CLAUSES)
        .map(|i| (i, without_clause(node, i)))
        .collect()
}

/// Free text in any field, which stays in the search bar rather than
/// getting a chip (`clauses.ts`'s `isFreeText`).
fn free_text(node: &Node) -> bool {
    match node {
        Node::Word { field, .. }
        | Node::Phrase { field, .. }
        | Node::Near { field, .. }
        | Node::Prefix { field, .. }
        | Node::Fuzzy { field, .. } => *field == TextField::Any,
        Node::Or { of } => of.iter().all(free_text),
        _ => false,
    }
}

/// The total of each of `queries` on `lease`'s snapshot (at its `now` and
/// time zone, with the same stem fallback a search takes), all within
/// one `budget`. `None` for every query the deadline reached first.
/// Callers pass queries already restricted to what the user may see.
pub fn totals_on(
    lease: &Lease,
    queries: &[Node],
    cancel: &CancelToken,
    budget: Duration,
) -> Result<Vec<Option<Total>>> {
    let policy = Policy {
        exact_up_to: EXACT_UP_TO,
        ..Policy::default()
    };
    totals_with(lease, queries, cancel, budget, policy)
}

pub(crate) fn totals_with(
    lease: &Lease,
    queries: &[Node],
    cancel: &CancelToken,
    budget: Duration,
    policy: Policy,
) -> Result<Vec<Option<Total>>> {
    // Under what's left of the search's regex budget (S8-11).
    let deadline = lease.regex_token(cancel).with_budget(budget);
    let mut out = Vec::with_capacity(queries.len());
    for q in queries {
        match total(lease, q, &deadline, policy) {
            Ok(t) => out.push(t),
            // Out of time: this one and every later one are absent.
            Err(Error::OutOfTime) => break,
            Err(e) => return Err(e),
        }
    }
    out.resize(queries.len(), None);
    Ok(out)
}

/// One query's total, of what a lease taken for it would match. Out of
/// time anywhere, the stem fallback's pass included, it's `OutOfTime`:
/// a count without its fallback could be lower than the search shows.
/// `None` when a `/…/` clause stopped at the regex budget: that count
/// isn't offered, but the next removal (perhaps of the regex) still is.
fn total(
    lease: &Lease,
    node: &Node,
    deadline: &CancelToken,
    policy: Policy,
) -> Result<Option<Total>> {
    let index = lease.index();
    let searcher = lease.searcher();
    let count = |compiled: &crate::Compiled| -> Result<Option<Total>> {
        crate::regex_verify::seal(compiled.query.as_ref(), searcher, deadline)?;
        let total = count::total_up_to(searcher, compiled, deadline, policy)?;
        Ok((!crate::regex_verify::stopped(compiled)).then_some(total))
    };
    // The lease's own `/…/` clauses where the pattern is the same:
    // already verified, no budget spent again (RX-1). A lease that found
    // nothing verified them within no other clause (`Lease::new_at`), so
    // that's every count.
    let exact = index.compile_on_lease(lease, node, false, deadline)?;
    let Some(mut best) = count(&exact)? else {
        return Ok(None);
    };
    if best.value < STEM_FALLBACK_BELOW && has_stem_alternative(node) {
        // The exact pass's `/…/` clauses, so what one of them verified
        // beyond the lease's isn't verified again: a stem-tier word
        // narrows them as its exact form does.
        let shared = crate::regex_verify::Shared::of(exact.query.as_ref());
        let wide = index.compile_shared(
            node,
            lease.now(),
            lease.utc_offset(),
            true,
            deadline,
            Some(searcher.generation().generation_id()),
            crate::index::How {
                regex: Some(&shared),
                hashes: Some(&exact.hashes),
                ..crate::index::How::default()
            },
        )?;
        let Some(wider) = count(&wide)? else {
            return Ok(None);
        };
        if wider.value > best.value {
            best = wider;
        }
    }
    Ok(Some(best))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::index::Sort;
    use crate::parse;
    use crate::testing::index_with;

    const NOW: i64 = 1_700_000_100;

    fn lease(index: &Arc<crate::SearchIndex>, q: &str) -> Lease {
        Lease::new(
            index.clone(),
            &parse(q).unwrap(),
            NOW,
            Sort::Relevance,
            &CancelToken::new(),
        )
        .unwrap()
    }

    fn queries(q: &str) -> Vec<Node> {
        removals(&parse(q).unwrap())
            .into_iter()
            .map(|(_, n)| n)
            .collect()
    }

    #[test]
    fn a_clause_index_removes_that_clause() {
        let ast =
            parse(r#"rare common size:>1500 -half "big movie" alpha NEAR beta (x OR y)"#).unwrap();
        let kinds: Vec<_> = top_level(&ast).iter().map(std::mem::discriminant).collect();
        assert_eq!(kinds.len(), 7);
        let phrase = parse(r#""big movie""#).unwrap();
        let near = parse("alpha NEAR beta").unwrap();
        let or = parse("x OR y").unwrap();
        assert!(matches!(phrase, Node::Phrase { .. }));
        assert!(matches!(near, Node::Near { .. }));
        assert!(matches!(or, Node::Or { .. }));
        assert_eq!(&top_level(&ast)[4..], [phrase, near, or]);
        let got = removals(&ast);
        assert_eq!(got.len(), 7);
        for (i, without) in &got {
            let mut want = top_level(&ast).to_vec();
            want.remove(*i);
            assert_eq!(top_level(without), &want[..], "clause {i}");
            // The text round-trips to the same query.
            assert_eq!(&parse(&without.to_query()).unwrap(), without);
        }
        // Two clauses: the one left is unwrapped.
        let ast = parse("rare common").unwrap();
        assert_eq!(without_clause(&ast, 0), parse("common").unwrap());
        // One clause, or none: nothing to remove.
        assert!(removals(&parse("rare").unwrap()).is_empty());
        assert!(removals(&Node::All).is_empty());
        // An `or` at the root is one clause.
        assert!(removals(&parse("rare OR common").unwrap()).is_empty());
    }

    #[test]
    fn filters_are_counted_before_free_text() {
        let ast = parse("the big film 1998 extended trackers:>=3 size:>1GB").unwrap();
        let order: Vec<usize> = removals(&ast).iter().map(|(i, _)| *i).collect();
        assert_eq!(order, [5, 6, 0, 1, 2, 3, 4]);
        // Past eight, free text is what's left out.
        let ast = parse("a b c d e f g h trackers:>=3").unwrap();
        let order: Vec<usize> = removals(&ast).iter().map(|(i, _)| *i).collect();
        assert_eq!(order, [8, 0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn at_most_eight_clauses_are_counted() {
        let q: Vec<String> = (0..12).map(|i| format!("w{i}")).collect();
        let got = removals(&parse(&q.join(" ")).unwrap());
        assert_eq!(got.len(), MAX_CLAUSES);
        assert_eq!(got.last().unwrap().0, MAX_CLAUSES - 1);
    }

    #[test]
    fn each_count_is_the_total_of_the_query_without_its_clause() {
        let (index, names) = index_with(2_000, 3);
        let index = Arc::new(index);
        let q = "rare nosuchword size:>1500";
        let l = lease(&index, q);
        assert_eq!(l.total().value, 0);
        let got = totals_on(
            &l,
            &queries(q),
            &CancelToken::new(),
            Duration::from_secs(10),
        )
        .unwrap();
        let count = |f: &dyn Fn(usize, &str) -> bool| {
            names.iter().enumerate().filter(|(i, n)| f(*i, n)).count()
        };
        let rare = |n: &str| n.contains("Rare");
        let big = |i: usize| 1000 + i as u64 > 1500;
        // In counting order: the size filter first, then the free text.
        let want = [
            0,                                // without the size
            0,                                // without `rare`
            count(&|i, n| rare(n) && big(i)), // without `nosuchword`
        ];
        for (i, w) in want.iter().enumerate() {
            assert_eq!(
                got[i],
                Some(Total {
                    value: *w,
                    approx: false
                }),
                "clause {i}"
            );
        }
        assert!(want[2] > 0);
    }

    #[test]
    fn a_count_the_deadline_missed_is_absent_not_zero() {
        let (index, _) = index_with(2_000, 2);
        let index = Arc::new(index);
        let q = "rare nosuchword";
        let l = lease(&index, q);
        let got = totals_on(&l, &queries(q), &CancelToken::new(), Duration::ZERO).unwrap();
        assert_eq!(got, vec![None, None]);
        // A cancelled client is an error, not an absent count.
        let cancel = CancelToken::new();
        cancel.cancel();
        let r = totals_on(&l, &queries(q), &cancel, Duration::from_secs(10));
        assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    }

    #[test]
    fn a_sampled_count_is_approximate() {
        // 40,000 torrents in one segment, sampled above 2,048 documents,
        // and "large" above 1,000 matches: `common` (36,000) is estimated.
        let (index, names) = index_with(40_000, 1);
        let index = Arc::new(index);
        let policy = Policy {
            exact_up_to: 1_000,
            sample_above: 2_048,
        };
        let q = "common nosuchword";
        let l = lease(&index, q);
        let got = totals_with(
            &l,
            &queries(q),
            &CancelToken::new(),
            Duration::from_secs(10),
            policy,
        )
        .unwrap();
        // Without `common`, nothing; without `nosuchword`, an estimate.
        assert_eq!(
            got[0],
            Some(Total {
                value: 0,
                approx: false
            })
        );
        let est = got[1].expect("counted");
        assert!(est.approx);
        let truth = names.iter().filter(|n| n.contains("Common")).count();
        let err = (est.value as f64 - truth as f64).abs() / truth as f64;
        assert!(err < 0.05, "{} against {truth}", est.value);
    }

    #[test]
    fn a_count_is_exact_up_to_ten_thousand_matches() {
        // One segment, large enough to sample: 35,000 `half`, 700 `rare`,
        // and 14,000 `recent`, one after another: packed matches, which a
        // sample is worst at.
        let (index, _) = index_with(70_000, 1);
        crate::testing::merge(&index);
        let index = Arc::new(index);
        for (word, truth, exact) in [
            ("half", 35_000, false),
            ("rare", 700, true),
            ("recent", 14_000, false),
        ] {
            let q = format!("{word} nosuchword");
            let l = lease(&index, &q);
            let budget = Duration::from_secs(10);
            let got = totals_on(&l, &queries(&q), &CancelToken::new(), budget).unwrap();
            let t = got[1].expect("counted");
            assert_eq!(t.approx, !exact, "{word}: {t:?}");
            let off = t.value.abs_diff(truth);
            assert!(off <= if exact { 0 } else { truth / 10 }, "{word}: {t:?}");
            assert!(
                exact || t.value > EXACT_UP_TO,
                "{word}: under what it counted"
            );
        }
    }
}
