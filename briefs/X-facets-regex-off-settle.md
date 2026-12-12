# X-facets-regex-off-settle (builder brief, 2026-12-12)

**Slice:** X-facets-regex-off-settle, follow-up from #1429 review (X-results-regex-off-settle). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-facets-regex-off-settle` from current `main`.
**PR title (exact):** `X-facets-regex-off-settle: the filter counts recover after a pattern search is refused`
**Owns:** `web/src/lib/features/search/facets/facets.svelte.ts` and its tests, `FacetRail.svelte` and its tests, `web/src/lib/features/search/results/README.md` (one line), `docs/decisions/2026-12-12-X-facets-regex-off-settle.md`, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
Since #1429 the results store doesn't settle a `regex_off` refusal, but the facets store still does. If `/facets` is refused (for example a Show more after the setting was turned off), the rail shows its empty state with no message, focus on Show more is lost, and the rail stays blank after the setting is back on until the query or lease changes. The results README still says "only `retry` reloads".

## Do
1. The facets store doesn't settle a `regex_off` refusal, matching #1429's results store; the next request for the same query runs again. Every other failure as today.
2. When the rail empties while one of its controls has focus, focus goes to a stable target (the rail heading or region), not the body.
3. Fix the README line to describe #1429's behaviour.
4. Vitest cases that fail on main; no fixed sleeps.

## Runner grant (2026-12-12T15:40Z)
§2.26: up to +60 B over 'Facet rail (lazy)' (and the facets store's chunk if separate), at the measured values. `web/.size-limit.mjs` joins owns for those entries only, each with a comment naming this slice. More: stop and report with measurements. Record the size call in the decisions file.

5. Web set: npm run check, npx vitest run, npm run build, npm run size:ci.
