# X-fixture-hidden-note decisions (PR pending)

Slice `X-fixture-hidden-note`, opened by the runner on #1221 to mend the two fixture specs that fail on `main` (`search-keyboard.fixture.test.ts` and `search-facets.fixture.test.ts`), so the marked run on #1221 can commit its baselines.

## What the fixture does now (measured 2026-11-30, a debug build of `main` at c17e61ce)
- **A fresh `lodestar serve --fixture` is as the fixture builds it:** 2,201 torrents with hidden ones included, 2,196 without (the five rule-hidden ones), and `lantern` has 12 matches, none hidden, six of them movies.
- **The `fixture-writes` project changes the filter before the read-only specs run:** `filters-flows.fixture.test.ts` switches CS-4a off and on again. That puts the re-judge of stored torrents due (#1218), and it runs a few seconds later (`core_rejudge_done judged=2208`).
- **After that re-judge:** 1,071 torrents are shown and 1,130 hidden. All six Lantern Keeper movie versions (and the Brine Lantern Society series) carry `hidden`, so `lantern` shows 6 matches with "6 hidden by filters" and `/facets` has no `movie` value. The five rule-hidden promo torrents no longer carry `hidden`. Both spec failures follow from this.

The cause is outside the specs, so this slice asks the runner before changing anything (its instruction on #1221).
