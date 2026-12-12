# X-discover-adult-arrival-scroll (builder brief, 2026-12-12)

**Slice:** X-discover-adult-arrival-scroll, follow-up from #1426 review (X-discover-tabs-font-test). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-discover-adult-arrival-scroll` from current `main`.
**PR title (exact):** `X-discover-adult-arrival-scroll: The Discover tab strip keeps a user's scroll when the Adult tab appears`
**Owns:** `web/src/lib/features/discover/DiscoverPage.svelte` and `DiscoverPage.test.ts`, `docs/decisions/2026-12-12-X-discover-adult-arrival-scroll.md`, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
Since #1426 the font-load re-check is skipped once the user has scrolled the tab strip. But the run after the Adult tab arrives still calls `showCurrent` whatever the user-scroll flag says, so a user who scrolled the strip before the settings answered is scrolled back (for example with `?type=other` open).

## Do
1. Gate the Adult-arrival run on the same user-scroll flag, unless the current tab itself changed (then showing it is right). Read #1406's and #1426's decisions files first; this supersedes #1406's line that the Adult-arrival re-check always runs, so record it in the decisions file.
2. Vitest cases that fail on main (user scrolled before arrival: no scroll-back; untouched strip: still shows the current tab); no fixed sleeps.

## Runner grant (2026-12-12T21:30Z)
§2.26: the Discover route has 0 B headroom. Up to +24 B over its entry at the measured value; `web/.size-limit.mjs` joins owns for that entry only, with a comment naming this slice; record it in the decisions file. More: stop and report with measurements.

3. Web set: npm run check, npx vitest run, npm run build, npm run size:ci.
