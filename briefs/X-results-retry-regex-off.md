# X-results-retry-regex-off (builder brief, 2026-12-12)

**Slice:** X-results-retry-regex-off, follow-up from #1422 review (X-search-pattern-refused-message). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-results-retry-regex-off` from current `main`.
**PR title (exact):** `X-results-retry-regex-off: Search hides Retry when pattern searches are turned off`
**Owns:** the Search results error banner (`ResultsPanel` and its error logic from #1422; find the files in step 0), the facets and live-search error text if they show the same refusal, the Search feature's en/zh messages, their vitest tests, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
Since #1422, a pattern search refused because `search.trigram` is off shows a specific message, but the banner still offers Retry, which can only fail again until the setting changes. Facets and live search may still show generic error text for the same refusal.

## Do
1. Step 0: read #1422's decisions file and code; find every place that shows an error for this refusal (results banner, facets, live search). Match on the same stable code #1422 uses, never on English text.
2. Hide Retry for this refusal only; keep it for every other error. Where facets or live search show generic text for it, show nothing extra (no duplicate banner) or the same specific message, whichever the existing layout already does for other errors; report which.
3. Vitest cases that fail on main; no fixed sleeps. size:ci within limits; report the delta. No limit raise without asking the builder first (stop and report).
4. Web set: npm run check, npx vitest run, npm run build, npm run size:ci, and Playwright for any touched e2e spec.

## Runner grant after step 0 (2026-12-12T13:40Z)
§2.26 size calls, granted:
- 'Search results (lazy)' 45,489 -> 45,524 B (+35 B): the results banner hides Retry for this refusal.
- Facets: option 2 (no facets banner for this refusal; the results banner already explains it). 'Facet rail (lazy)' 20,669 -> 20,704 B (+35 B). Option 1 (+227 B) declined: the extra message repeats what the results banner says.
`web/.size-limit.mjs` joins owns for those two entries only, each with a comment naming this slice. Record both calls in docs/decisions/2026-12-12-X-results-retry-regex-off.md (also owned). Use the measured values rounded up only as far as the existing entries' convention does.
