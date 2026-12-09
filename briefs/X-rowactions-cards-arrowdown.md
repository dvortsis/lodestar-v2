# X-rowactions-cards-arrowdown (builder brief, 2026-12-09)

**Slice:** X-rowactions-cards-arrowdown (runner/slices.yaml). UI. Fresh Opus review.
**Branch:** `slice/X-rowactions-cards-arrowdown` from current `main`.
**PR title (exact):** `X-rowactions-cards-arrowdown: ArrowDown on a Cards row's loaded menu trigger opens it`
**Owns:** `web/src/lib/features/search/cards/**`, `web/src/lib/features/search/results/RowActions.svelte`, `web/src/lib/features/search/results/RowActions.test.ts`, `docs/decisions/2026-12-09-X-rowactions-cards-arrowdown.md`. Refine at step 0 if the cause is elsewhere: stop and return the question.

## Source
#1377 (X-rowactions-arrowdown, merged) and its decisions file: ArrowDown on the row menu's placeholder trigger (before the menu chunk loads) now opens it; after the menu has loaded, ArrowDown on the trigger in the Cards layout still doesn't (runner records r49). §10.13 for the keyboard model.

## Do
1. Find why the loaded trigger ignores ArrowDown in Cards only (compare with the Rows layout) and fix it so ArrowDown opens the menu with focus on its first item, in both layouts, before and after load.
2. Unit tests (vitest) that fail on main. This machine has no Playwright browser: if an e2e case is the right place, write it so its logic is plainly correct and say it ran only in CI.
3. No size-limit raise: `npm run size:ci`; if any entry goes over, stop and return the numbers.
