# X-regex-tie-order decisions

`lazy_verify_answers_as_eager_verify_did` found one query whose relevance order depended on how its `/…/` clause was verified: `movie (seeders:>5 | 2019) /movies?/` gave `[30, 5, 46]` when every candidate was verified and `[30, 46, 5]` when only the names the other clauses keep were (X-regex-lazy-verify).

## Cause
- **The scores differed in their last bits; the tie-break was right.** Tantivy's intersection adds its clauses' scores cheapest clause first, as `first + second + (the rest)`. A `/…/` clause costs as many documents as it verified matches, which is fewer when it verifies less, so the same clauses were added in another order. `f32` addition rounds by order, so hits that tie one way differed by a rounding step the other way, and the tie-break by address (§8, §16 "Positions are exact within the snapshot") never saw a tie.
- **It takes three required clauses or more.** Two add up to the same bits in either order. Tantivy's unions add in the order the clauses are written, so `|` was never affected.

## Call: a `/…/` clause joins a conjunction in a pair
- **In a conjunction of three required clauses or more, the ones without a `/…/` clause stay one flat intersection, and each one holding a `/…/` clause then joins it two at a time** (`compile::pair_regexes`). The flat part's order depends only on the index, and a pair adds up the same either way, so no `/…/` clause's cost can reach a score. The cheapest clause still drives.
- **Every reading of a query agrees,** not only the two the test compares: a clause reused from a lease, extended or widened holds other matches too, and so has another cost.
- **Not chosen:** rounding scores before comparing them (two scores beside a rounding boundary still part), a fixed cost for `/…/` clauses (a selective pattern could no longer drive), and scoring `/…/` as 0 (the sum's grouping still moves, and a lone `/…/` would score 0 and lose its ranking by the priors).
- **What changes for a user:** in such a query, near-equal hits may swap places once, on the upgrade. Matches, counts and queries without `/…/` are the same as before.

## Tests
- `relevance_scores_and_ties_do_not_depend_on_the_verify_path` (`crates/search/tests/regex.rs`) compares score bits on both paths and checks that equal scores rank by address. It fails without the change, as the property test's new regression seed does.

## Cost
`search-bench --torrents 200000 --only regex --queries 200`, three runs of each build in turn on one corpus, on a 4 vCPU sandbox. The bench's `regex` class is a lone `/…/`, which this change doesn't touch, so a temporary class (not committed) ran two or three common words beside a pattern. Milliseconds, one figure a run; the budget is p95 ≤ 500 ms (§3):

| Class | Before | After |
|---|---|---|
| `regex`, p95 | 13.90, 13.96, 14.00 | 14.24, 14.04, 13.76 |
| Words and a regex, p95 | 6.87, 7.01, 7.51 | 7.27, 7.03, 7.10 |
| Words and a regex, p50 | 1.10, 1.09, 1.18 | 1.49, 1.48, 1.53 |
| Words and a regex as `/search` runs it, p95 | 113.59, 113.64, 114.06 | 114.94, 115.54, 115.89 |
| Words and a regex as `/search` runs it, p50 | 0.74, 0.78, 0.76 | 1.03, 1.02, 1.03 |

The nesting costs a median multi-clause regex search 0.3 to 0.4 ms. The p95 stays far inside its budget.
