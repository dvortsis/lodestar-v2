# X-facets-live-stale-count (builder brief, 2026-12-12)

**Slice:** X-facets-live-stale-count, follow-up from #1432 review (X-facetshost-resubmit). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-facets-live-stale-count` from current `main` (after #1432 merges; the builder will say).
**PR title (exact):** `X-facets-live-stale-count: The filter sheet's button never shows another search's count`
**Owns:** `web/src/lib/features/search/facets/FacetsHost.svelte` and its tests (including `FacetsHost.test-double.svelte.ts`), the headings of `docs/decisions/2026-12-12-X-results-regex-off-settle.md`, `docs/decisions/2026-12-12-X-facets-regex-off-settle.md` and `docs/decisions/2026-12-12-X-facetshost-resubmit.md` (heading line only), and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
Since #1432 the bottom sheet's "Show N results" ignores a staged count after a failure. When nothing is staged it still uses the live counts whatever the live store's error holds, and the live store keeps the previous query's counts across queries. So if the first `/facets` for the shown query fails (a `regex_off` refusal or a 503), the button shows the previous query's total. Separately, three decisions files lack the PR number in their heading that docs/decisions/README.md asks for (#1429, #1430, #1432).

## Do
1. Use the same "loaded with no error" test for the live counts as #1432 uses for staged ones: after a live failure the button reads "Show … results" (existing wording) and the live region stays silent. Normal case unchanged.
2. A vitest case that fails on main; no fixed sleeps.
3. Fix the three headings to the README's form (`# … decisions (#NNNN)`); change nothing else in those files.

## Runner grant (2026-12-12T18:25Z)
§2.26: up to +40 B over 'Facet rail (lazy)' at the measured value. `web/.size-limit.mjs` joins owns for that entry only, with a comment naming this slice. More: stop and report. No decisions file of its own unless a size raise is used; then record it in docs/decisions/2026-12-12-X-facets-live-stale-count.md (owned).

4. Web set: npm run check, npx vitest run, npm run build, npm run size:ci.
