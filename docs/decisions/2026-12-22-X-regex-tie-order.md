# X-regex-tie-order decisions

`lazy_verify_answers_as_eager_verify_did` found one query whose relevance order depended on how its `/…/` clause was verified: `movie (seeders:>5 | 2019) /movies?/` gave `[30, 5, 46]` when every candidate was verified and `[30, 46, 5]` when only the names the other clauses keep were (X-regex-lazy-verify).

## Cause
The scores differed, so the tie-break by address (§8, §16 "Positions are exact within the snapshot") never saw a tie; the tie-break itself was right. Tantivy lets what a clause *holds* reach the score in two ways, and a `/…/` clause holds fewer matches when it verifies less:
- **The order scores are added in.** An intersection adds its clauses cheapest first, as `first + second + (the rest)`, and a `/…/` clause costs as many documents as it verified matches. `f32` addition rounds by order, so with three required clauses or more the last bits differed. This is the seed's case.
- **A clause that matches everything is taken for no clause.** `-/x/` is "everything but `/x/`". Where `/x/` verified no match in a segment, Tantivy drops the exclusion, and the bare "everything" left then adds 0 beside a required clause instead of 1. So `alpha (-/x/ | -/y/)` scored whole points apart on the two paths. A `|` with a `/…/` beside an alternative that matches everything (`-x` where no document has `x`, or a range that covers the segment) did the same. The property test has no such shape; the self-review found the first and a wider throwaway fuzz the second.

## Call: a score never depends on what a `/…/` clause verified
- **A clause holding a `/…/` joins a conjunction in a pair** (`compile::pair_regexes`). In a conjunction of three required clauses or more, the ones without a `/…/` stay one flat intersection, whose order depends only on the index, and each one holding a `/…/` then joins it two at a time, where either order gives the same sum. The cheapest clause still drives.
- **"Everything" keeps its score of 1 where a `/…/` decides whether it stands alone** (`keep_score::KeepScore`): the "everything" an exclusion holding a `/…/` is left out of, and each alternative of a `|` beside one that holds a `/…/`.
- **Not chosen:** rounding scores before comparing them (two scores beside a rounding boundary still part), a fixed cost for `/…/` clauses (a selective pattern could no longer drive), and scoring `/…/` as 0 (the sum's grouping still moves, and a lone `/…/` would lose its ranking by the priors).
- **What changes for a user:** in a query of these shapes, hits may be ordered differently once, on the upgrade. Matches, counts and the scores of queries without `/…/` are the same as before.

## Tests
- `relevance_scores_and_ties_do_not_depend_on_the_verify_path` (`crates/search/tests/regex.rs`) compares score bits on both paths, in a search and in a lease, over one segment and three, for both causes, and checks that equal scores rank by address. It fails without each of the three changes.
- `a_kept_clause_that_matches_everything_adds_its_score` (`crates/search/src/keep_score.rs`) holds the wrapper.
- The property test is unchanged. Its new regression seed fails without `pair_regexes`.

## Cost
`search-bench --torrents 200000 --only regex --queries 200`, three runs of each build in turn on one corpus, on a shared 4 vCPU sandbox. The bench's `regex` class is a lone `/…/`, which this change doesn't touch, so a temporary class (not committed) ran two or three common words beside a pattern. Milliseconds, one figure a run; the budget is p95 ≤ 500 ms (§3):

| Class | Before | After |
|---|---|---|
| `regex`, p95 | 18.49, 14.29, 17.15 | 18.29, 16.67, 17.56 |
| Words and a regex, p95 | 9.13, 9.56, 7.89 | 9.54, 8.38, 8.60 |
| Words and a regex, p50 | 1.36, 1.40, 1.23 | 1.91, 1.77, 1.83 |
| Words and a regex as `/search` runs it, p95 | 121.06, 134.16, 123.31 | 121.88, 120.60, 142.49 |
| Words and a regex as `/search` runs it, p50 | 0.90, 1.04, 0.99 | 1.34, 1.35, 1.29 |

The nesting costs a median multi-clause regex search 0.3 to 0.6 ms. The p95 differences are within the spread between runs, and far inside the budget.
