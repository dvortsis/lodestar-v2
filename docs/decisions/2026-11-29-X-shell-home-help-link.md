# X-shell-home-help-link decisions

Slice session, 2026-11-29Z, in a Duet build slot. Source: X-help's follow-up (`docs/decisions/2026-11-28-X-help.md`, "Not in this slice") and its ruling B: no Help link in the Search header, because +271 B on the first-load route isn't worth it. Spec: §10.14.

## What it does

- **The Search home links to Help.** One quiet line under the "Start typing" button: "New here? Help explains each screen.", a plain anchor to `/help` with the global `.target` class, so it is 44 px under a coarse pointer (a standalone link isn't exempt under WCAG 2.5.8; X-help's links do the same) (`search_home_help`, en and zh). The home is where a first-time user starts.
- **Lazy, so the Search route's first load doesn't grow.** The link lives in `search/home/Home.svelte`, which is already its own chunk, loaded with the results panel at mount and gated by "Search home (lazy)". Its message key is used only there, so it is inlined into that chunk (X-help's finding: a key used by one route costs about 50 B and makes no shared chunk). `/help` itself is a lazy route already in the route table.
- **No layout shift.** The line is static text, placed above the recent searches (read from this browser at mount) and the saved searches (which arrive with their request), so it neither moves nor is moved.

## Size

Measured with `npm run size:ci` after bringing in `origin/main` (with #1221 and #1254 merged), gzipped, before → after:

| Entry                     | Before | After  | Change |
| ------------------------- | ------ | ------ | ------ |
| Search route JS (initial) | 45,052 | 45,052 | 0      |
| Search home (lazy)        | 2,717  | 2,849  | +132   |

The "Search home (lazy)" limit goes from 2.72 to 2.85 KB (runner, step 0 on #1225), 1 B above the measure.

The shorter wording was chosen for size: the first draft ("New to Lodestar? Help explains each screen and the words it uses.") measured +155 B, since the chunk carries both the en and the zh text; the shorter one +125 B, and the `target` class 7 B more.

## Files beyond the brief's owns (runner, step 0 on #1225)

- `web/.size-limit.mjs`: the "Search home (lazy)" entry only.
- `web/e2e/search-results.routes.test.ts`: the home's link count is scoped to the examples list, so the Help link and later home links don't break it.
- `web/e2e/shell-home.routes.test.ts`: one case, the home shows the Help link and it opens `/help`.
- The `/search` smoke and theme baselines: regenerated in CI with the `web/e2e/.update-snapshots` marker, and none changed. Those shots show the page before the lazy home appears, so the Help line isn't in them; no PNG is part of this PR.
