# X-regex-tie-order decisions (#1642)

`lazy_verify_answers_as_eager_verify_did` found one query whose relevance order depended on how its `/…/` clause was verified: `movie (seeders:>5 | 2019) /movies?/` gave `[30, 5, 46]` when every candidate was verified and `[30, 46, 5]` when only the names the other clauses keep were (X-regex-lazy-verify).

## Cause
The scores differed, so the tie-break by address (§8, §16 "Positions are exact within the snapshot") never saw a tie; the tie-break itself was right. Tantivy lets what a clause *holds* reach the score in two ways, and a `/…/` clause holds fewer matches when it verifies less:
- **The order scores are added in.** An intersection adds its clauses cheapest first, as `first + second + (the rest)`, and a `/…/` clause costs as many documents as it verified matches. `f32` addition rounds by order, so with three required clauses or more the last bits differed. This is the seed's case.
- **A clause that matches everything is taken for no clause.** `-/x/` is "everything but `/x/`". Where `/x/` verified no match in a segment, Tantivy drops the exclusion, and the bare "everything" left then adds 0 beside a required clause instead of 1. So `alpha (-/x/ | -/y/)` scored whole points apart on the two paths. A `/…/` beside another clause that matches everything (`-x` where no document has `x`, or a range that covers the segment) did the same, as an alternative (`alpha (size:>1 | /x/)`) or left out of it (`alpha (size:>1 -/x/)`). The property test has none of these shapes; the self-reviews and a wider throwaway fuzz found them.

## Call: a score never depends on what a `/…/` clause verified
- **A clause holding a `/…/` joins a conjunction in a pair** (`compile::pair_regexes`). In a conjunction of three required clauses or more, the ones without a `/…/` stay one flat intersection, whose order depends only on the index, and each one holding a `/…/` then joins it two at a time, where either order gives the same sum. The cheapest clause still drives.
- **Beside a `/…/` that Tantivy may drop, "everything" keeps its score of 1** (`compile::keep_scores`, `keep_score::KeepScore`). That is beside an exclusion holding a `/…/`, and beside an alternative of a `|` holding one: each clause there without a `/…/` is never taken for no clause. So no query holding a `/…/` is ever a bare "everything", whatever was verified, at any depth. Some hits gain a whole point even where verification never mattered, for example `alpha hybrid:no -/x/` in a segment with no hybrid torrents.
- **Not chosen:** rounding scores before comparing them (two scores beside a rounding boundary still part), a fixed cost for `/…/` clauses (a selective pattern could no longer drive), and scoring `/…/` as 0 (the sum's grouping still moves, and a lone `/…/` would lose its ranking by the priors).
- **What changes for a user:** in a query of these shapes, hits may be ordered differently once, on the upgrade. Matches, counts and the scores of queries without `/…/` are the same as before.

## Tests
- `relevance_scores_and_ties_do_not_depend_on_the_verify_path` (`crates/search/tests/regex.rs`) compares score bits on both paths, in a search and in a lease, over one segment and three, for both causes, and checks that equal scores rank by address. Taking out any one of the pairing, the exclusion's `keep_scores` or the `|`'s makes it fail.
- `a_kept_clause_that_matches_everything_adds_its_score` (`crates/search/src/keep_score.rs`) holds the wrapper.
- The property test is unchanged. Its new regression seed fails without `pair_regexes`.
- **Not committed:** a throwaway property test of random nested queries, comparing score bits, ran four times over 12,000 queries each on the final code with no difference, and failed with each of the three parts taken out.

## Cost
`search-bench --torrents 200000 --only regex --queries 200`, three runs of each build in turn on one corpus, on a shared 4 vCPU sandbox. The bench's `regex` class is a lone `/…/`, which this change doesn't touch, so a temporary class (not committed) ran two or three common words beside a pattern. Milliseconds, one figure a run; the budget is p95 ≤ 500 ms (§3):

| Class | Before | After |
|---|---|---|
| `regex`, p95 | 15.23, 16.34, 17.04 | 17.10, 14.80, 17.14 |
| Words and a regex, p95 | 8.73, 9.97, 8.45 | 9.26, 9.25, 9.92 |
| Words and a regex, p50 | 1.32, 1.50, 1.43 | 2.03, 1.95, 2.07 |
| Words and a regex as `/search` runs it, p95 | 118.30, 127.96, 124.85 | 135.05, 120.92, 121.97 |
| Words and a regex as `/search` runs it, p50 | 0.99, 1.01, 1.02 | 1.47, 1.79, 1.46 |

The nesting costs a median multi-clause regex search 0.4 to 0.8 ms, about half as much again. The p95 ranges of the two builds overlap in every row, far inside the budget.
