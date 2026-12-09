# X-rowactions-arrowdown (builder brief, 2026-12-09)

**Slice:** X-rowactions-arrowdown (runner/slices.yaml). UI helper. A fresh Opus reviewer checks it.
**Branch:** `slice/X-rowactions-arrowdown` from current `main`.
**PR title (exact):** `X-rowactions-arrowdown: ArrowDown on a row's menu trigger opens it before the menu chunk loads`
**Owns:** `web/src/lib/features/search/results/RowActions.svelte`, `web/src/lib/features/search/results/RowActions.test.ts`, `docs/decisions/2026-12-09-X-rowactions-arrowdown.md`.

## Source
`docs/decisions/2026-11-23-runner-records-r14.md` (rv1081 I4): the detail menu's pre-load trigger was fixed in #1081 (find it: `git log --all --oneline | grep 1081`, and the detail menu trigger it changed); RowActions has the same gap: ArrowDown (and Enter/Space, if the detail fix covered them) on the row's menu trigger before the lazy menu chunk has loaded does nothing.

## Do
1. Mirror #1081's fix in RowActions.svelte: a key press on the trigger before the chunk loads is remembered and opens the menu (focus on the first item for ArrowDown, per §10.13 and the detail menu's behaviour) once the chunk mounts.
2. Unit test in RowActions.test.ts that fails without the fix (press ArrowDown before the chunk resolves; the menu opens with focus on the first item after it does).
3. No size-limit raise: run `npm run size:ci`; if any entry goes over, stop and return the numbers. Search results (lazy) is at its limit (45,222 B); the cards chunk now imports RowActions statically (#1375).
4. All web checks in CLAUDE.md "Before pushing" (Playwright is not installed here; CI runs it).
