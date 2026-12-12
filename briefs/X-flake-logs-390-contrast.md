# X-flake-logs-390-contrast (builder brief, 2026-12-12)

**Slice:** X-flake-logs-390-contrast, a flake seen on #1408 and again on #1432. Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-flake-logs-390-contrast` from current `main`.
**PR title (exact):** `X-flake-logs-390-contrast: the narrow Logs axe check waits for the list to settle`
**Owns:** `web/e2e/narrow-states.routes.test.ts` (the "Logs at 390 px" test), and only if the cause is in the app, the smallest change in the Logs screen file that renders `#logs-more-b`; plus this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
`e2e/narrow-states.routes.test.ts` "Logs at 390 px › wraps the message by default, labels the filters and never shifts the list" sometimes fails with one axe colour-contrast violation on `#logs-more-b` at /logs?density=comfortable. It passes on re-run.

## Do
1. Step 0: check open PRs for a fix already under way; if one exists, stop and report its number.
2. Find why contrast is sometimes low: most likely axe runs while the element is mid-transition (opacity/colour fade-in, skeleton, or a hover/focus state), or before the theme's tokens apply. Fix the test to wait for the settled state (a condition with a deadline of at least 10 s; no fixed sleeps), or, if the app really shows a low-contrast state a user can see for a meaningful time, fix that state with tokens (no hex), no size growth.
3. Show the failure reproduces before the fix (e.g. by slowing the transition or running the test in a loop with `--repeat-each`) and not after. Use `PW_CHROMIUM_PATH=/opt/pw-browsers/chromium`; never run `playwright install`. Keep local Playwright runs to this one spec.
4. Web set: npm run check, npx vitest run, npm run build, npm run size:ci, and the touched e2e spec.
