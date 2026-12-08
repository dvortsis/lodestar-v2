# X-cards-raw-name (builder brief, 2026-12-08)

**Slice:** X-cards-raw-name (runner/slices.yaml). Sonnet, UI. A fresh Opus reviewer checks it.
**Branch:** `slice/X-cards-raw-name` from current `main`.
**PR title (exact):** `X-cards-raw-name: Show the raw name on search cards when it differs from the title`
**Owns:** `web/src/lib/features/search/cards/**`, `docs/decisions/2026-12-08-X-cards-raw-name.md`, and the cards' en/zh message keys if any are needed (say which at step 0).

## Source
`docs/decisions/2026-11-22-X-search-toolbar.md` (the "Raw name only" bullet and its size table): I15's card half was deferred because the Search cards chunk measured 97 B over its limit. List and Table already show the raw name only when it differs from the title; cards should match them.

## Do
1. Step 0 (yourself): read how List shows the raw name and copy its rule and look for cards (tokens only, minimalist style, the spacing ramp).
2. **Size:** `web/.size-limit.mjs` is not in owns. Measure the "Search cards (lazy)" entry with `npm run size:ci` before and after. If it still fits its current limit, no change there. If it doesn't, find savings inside the cards chunk first; if it still doesn't fit, stop and return the measured numbers as a step-0 question. The Search route's first load must not grow.
3. Tests: vitest for the card showing the raw name only when it differs, and the e2e/visual specs that cover cards, if any change (regenerate baselines only through the repo's documented marker process).
4. Checks in `web/`: `npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci`, Playwright with `PW_CHROMIUM_PATH=/opt/pw-browsers/chromium` (never `playwright install`).
