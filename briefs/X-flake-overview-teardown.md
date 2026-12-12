# X-flake-overview-teardown (builder brief, 2026-12-12)

**Slice:** X-flake-overview-teardown, a flake seen on #1429's first web run. Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-flake-overview-teardown` from current `main`.
**PR title (exact):** `X-flake-overview-teardown: the Settings overview test waits for its lazy imports`
**Owns:** `web/src/lib/features/settings/overview/OverviewScreen.test.ts` and, only if the cause is there, the smallest change in the module that starts the lazy import (`SettingsShell.svelte` / `find-keys.ts` / `keys/index.ts`), plus this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
`OverviewScreen.test.ts` sometimes throws vitest's `EnvironmentTeardownError`: a lazy import of `src/lib/keys/defaults.ts` (through `SettingsShell.svelte` -> `find-keys.ts` -> `keys/index.ts`) resolves after the test environment is torn down. Green on main most runs.

## Do
1. Step 0: check open PRs for a fix already under way (`gh api 'repos/dvortsis/lodestar-v2/pulls?state=open&per_page=100'`); if one exists, stop and report its number.
2. Find what starts the lazy import during the test and make the test wait for it (or for the condition it produces) with a deadline of at least 10 s, or mock the module if the test doesn't need it. No fixed sleeps. Prefer a test-only fix; change app code only if the import is genuinely left dangling, and then with no size growth.
3. Show the error reproduces before the fix (e.g. a loop of runs, or by making the import slower in a scratch change you revert) and not after. Search the other settings tests for the same pattern and name any in the PR body (fix them only if they're in the same file).
4. Web set: npm run check, npx vitest run, npm run build, npm run size:ci.
