# X-discover-tabs-font-test (builder brief, 2026-12-12)

**Slice:** X-discover-tabs-font-test, follow-up from #1406 review (X-dra-discover-tabs). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-discover-tabs-font-test` from current `main`.
**PR title (exact):** `X-discover-tabs-font-test: the Discover tab strip keeps a user's scroll when fonts load`
**Owns:** the Discover tab strip component and its logic file (from #1406; find them in step 0), their vitest test files, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Do
1. Read docs/decisions for X-dra-discover-tabs (#1406). Add unit tests: the strip's font-load re-check (scrolling the active tab into view) is skipped once the user has scrolled the strip; and the same holds when the re-check runs again after the Adult tab appears. If the second case fails today, fix the logic minimally (no visual change) and say so.
2. Tests must fail when the skip is removed (show that you checked). No fixed sleeps; size:ci unchanged or within limits (report).
3. Web set: npm run check, npx vitest run, npm run build, npm run size:ci.
