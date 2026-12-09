# X-querybar-static-q (builder brief, 2026-12-09)

**Slice:** X-querybar-static-q (runner/slices.yaml). UI helper. A fresh Opus reviewer checks it.
**Branch:** `slice/X-querybar-static-q` from current `main`.
**PR title (exact):** `X-querybar-static-q: The static query bar shows the query before the live editor mounts`
**Owns:** `web/src/lib/features/search/query/QueryBar.svelte`, `web/src/lib/features/search/query/QueryBar.test.ts`, `web/e2e/ui-checks/chunk-load.routes.test.ts`, `docs/decisions/2026-12-09-X-querybar-static-q.md`. Refine at step 0 if needed (ask).

## Source
`docs/decisions/2026-11-23-runner-records-r16.md` (from #1092): the static bar is empty until the lazy Live editor mounts, so Ctrl+A there selects nothing. Read #1092's decisions file: a q that contains a newline must be handled as it requires.

## Do
1. The static bar shows the current q (from the URL) before Live mounts, with the same value the Live editor will show (no visible jump), handling a q with a newline per #1092.
2. Size: about +16 B to "Search route JS (initial)", which is 7 B under its limit; the slice must save its own bytes in the files it owns. No size-limit raise: if you can't fit, stop and return the numbers and what you tried.
3. failSearch in chunk-load.routes.test.ts also waits for `[data-live]` count 1 (rv1092 nit). Unit test that fails without the fix.
4. All web checks in CLAUDE.md "Before pushing" (Playwright not installed here; CI runs it).
