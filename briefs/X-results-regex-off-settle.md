# X-results-regex-off-settle (builder brief, 2026-12-12)

**Slice:** X-results-regex-off-settle, follow-up from #1428 review (X-results-retry-regex-off). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-results-regex-off-settle` from current `main`.
**PR title (exact):** `X-results-regex-off-settle: a pattern search refused while the trigram index is off can be run again`
**Owns:** `web/src/lib/features/search/results/results.svelte.ts` (or wherever the shared results store lives; find it in step 0) and its tests, `FacetRail.svelte` and its tests, the results "load more" footer in `ResultsPanel.svelte` and its tests, `docs/decisions/2026-12-12-X-results-regex-off-settle.md`, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
Since #1428 the results banner hides Retry for the pattern-off refusal (code `query_syntax`, reason `regex_off`). But the store treats a failed query as settled until Retry runs, so a user who stays on Search while the setting is turned back on can't re-run the same query without editing it or reloading. The facet rail keeps the last query's counts with no banner over them. The load-more footer shows generic text and Retry for this refusal.

## Do
1. A `regex_off` failure is not settled: submitting the same query again re-runs it. Every other failure behaves as today.
2. The facet rail hides its counts (or shows its existing empty state) for this refusal, instead of the last query's counts; reuse what the rail already has, no new strings if possible.
3. The load-more footer shows the same specific message as #1422's banner and no Retry for this refusal, if that costs little; otherwise leave it and say why.
4. Vitest cases that fail on main; no fixed sleeps.

## Runner grant (2026-12-12T14:15Z)
§2.26: up to +80 B in total over 'Search results (lazy)' and 'Facet rail (lazy)', at the measured values. `web/.size-limit.mjs` joins owns for those two entries only, each with a comment naming this slice. More than that: stop and report with measurements. Record the size calls in the decisions file.

5. Web set: npm run check, npx vitest run, npm run build, npm run size:ci.
