# X-facetshost-resubmit (builder brief, 2026-12-12)

**Slice:** X-facetshost-resubmit, follow-up from #1430 review (X-facets-regex-off-settle). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-facetshost-resubmit` from current `main`.
**PR title (exact):** `X-facetshost-resubmit: The filter rail recovers when the same search is run again`
**Owns:** `web/src/lib/features/search/facets/FacetsHost.svelte`, `FacetRail.svelte`, `facets.svelte.ts` and their tests, `docs/decisions/2026-12-12-X-facetshost-resubmit.md`, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem (from #1430's decisions file and review)
1. On the x-large rail, after a refused Show more empties the rail, resubmitting the same query doesn't re-ask `/facets`: the results store treats the query as settled, so FacetsHost's effect (query, lease, limits) doesn't re-run, and the user has no control left.
2. When the rail empties, focus goes to the rail root, which has no name and the browser's default ring; a screen reader may announce nothing.
3. Focus on Retry is lost when Retry disappears before any counts (as on main).
4. The bottom sheet's "Show N results" still counts the last staged query after the new staged query is refused.

## Do
1. A user resubmit of the same query re-asks `/facets` when the rail is empty because of a refusal (for example via a submit counter the results store already has, or a new one), without extra requests in the normal case (no request when counts are fine). No loops.
2. Focus goes to a named target (the host's rail heading, or a region with the existing "Filters" name) with the token focus ring (`ls-focus`); no new strings if an existing label fits.
3. Retry before any counts: focus moves to the same target.
4. The sheet's "Show N results" doesn't show a stale count for a refused staged query (use the existing wording without a number, if there is one).
5. Vitest cases that fail on main; no fixed sleeps. Keep each item small; if one needs much more than the others, leave it, record it and say why.

## Runner grant (2026-12-12T17:20Z)
§2.26: up to +120 B over 'Facet rail (lazy)' at the measured value. `web/.size-limit.mjs` joins owns for that entry only, with a comment naming this slice. More: stop and report with measurements. Record the size call in the decisions file.

6. Web set: npm run check, npx vitest run, npm run build, npm run size:ci.
