# X-shell-nav-cls (builder brief, second attempt, 2026-12-09)

**Slice:** X-shell-nav-cls (runner/slices.yaml). UI, Opus. A fresh Opus reviewer checks it.
**Branch:** `slice/X-shell-nav-cls` from current `main` (the old branch holds the reverted first attempt; start the branch again from main: `git checkout -B slice/X-shell-nav-cls origin/main`, then push with `--force-with-lease` once, since its PR #1378 is merged and reverted).
**PR title (exact):** `X-shell-nav-cls: The shell's nav links don't shift at boot`
**Owns:** `web/src/lib/shell/**`, `web/src/app.html`, one new e2e spec under `web/e2e/` named for the slice, `docs/decisions/2026-12-09-X-shell-nav-cls-2.md`. Refine at step 0: if the cause is in a file outside these, stop and return the question.

## Source
- `docs/decisions/2026-11-23-runner-records-r16.md`: the nav links shift about 9e-5 (CLS) at boot at 1440 px under 4x CPU throttling, on main too.
- `docs/decisions/2026-12-09-X-shell-nav-cls-revert.md` (read it first): the first attempt held the nav at opacity 0 until the font loaded. It was reverted because its e2e case flaked: a shift of 5.35e-5 moving the four links after Search, at about 330 to 490 ms. The value is a whole-pixel figure (area × distance = 99,840 px³ at 1440 × 900), which fits Search's link changing width by 8 px (its `gap-2` with the current-page indicator span entering or leaving the flex flow) late in boot, around the app's mount and `Shell.svelte`'s move of `#boot-header`. It is not the font swap.

## Do
1. Evidence first, in a real browser: Playwright with Chromium here (`PW_CHROMIUM_PATH=/opt/pw-browsers/chromium`), 1440 × 900, 4x CPU throttling via CDP. Log per frame (requestAnimationFrame from an init script) the current-page indicator span's presence and box, and each nav link's width and x, from first paint to settle, plus the layout-shift entries and their sources. Find exactly which change moves the links and why (for example the boot markup in `app.html` lacking the indicator span the app renders, or rendering it on a different link until the route is known).
2. Fix it so the nav's first-paint geometry equals its settled geometry (same span, same widths) without hiding anything. No opacity or visibility hold.
3. A layout-shift e2e that fails on main and passes with the fix, run here at least 10 times in a row under 4x throttling with no failure (say so in the report with the counts). Condition waits with deadlines >= 10 s; no fixed sleeps. It must not change any screenshot baseline.
4. No size-limit raise: run `npm run size:ci`; if any entry goes over, stop and return the numbers.
5. All web checks in CLAUDE.md "Before pushing", including `npx playwright test` for the new spec and the shell's existing specs.
6. Decisions file: the cause found, with the evidence in a sentence or two, and the fix.
