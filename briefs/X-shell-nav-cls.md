# X-shell-nav-cls (builder brief, 2026-12-09)

**Slice:** X-shell-nav-cls (runner/slices.yaml). UI helper. A fresh Opus reviewer checks it.
**Branch:** `slice/X-shell-nav-cls` from current `main`.
**PR title (exact):** `X-shell-nav-cls: The shell's nav links don't shift at boot`
**Owns:** `web/src/lib/shell/**`, one new e2e spec under `web/e2e/` (name it for the slice), `docs/decisions/2026-12-09-X-shell-nav-cls.md`. Refine at step 0: if the shift comes from a file outside these (fonts, app.css, tokens), stop and return the question.

## Source
`docs/decisions/2026-11-23-runner-records-r16.md`: seen in #1093's checks, the nav links shift about 9e-5 (CLS) at boot at 1440 px under 4x CPU throttling, on main too.

## Do
1. Find the cause (late-arriving content, width change of a nav item, a badge or status pill mounting, a font swap) and fix it so the nav reserves its final geometry at first paint.
2. A layout-shift e2e (PerformanceObserver 'layout-shift' entries whose sources are inside the nav, at 1440 px, with CPU throttling via CDP where the existing e2e helpers do so) that would fail on main. Look for existing CLS specs under web/e2e and follow their pattern. Condition waits with deadlines >= 10 s; no fixed sleeps.
3. No size-limit raise: run `npm run size:ci`; if any entry goes over, stop and return the numbers.
4. All web checks in CLAUDE.md "Before pushing" (Playwright is not installed here; CI runs it, so make the spec's logic obviously correct and say in the report it ran only in CI).
