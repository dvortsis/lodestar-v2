# X-shell-home-help-link decisions

Slice session, 2026-11-29Z, in a Duet build slot. Source: X-help's follow-up (`docs/decisions/2026-11-28-X-help.md`, "Not in this slice") and its ruling B: no Help link in the Search header, because +271 B on the first-load route isn't worth it. Spec: §10.14.

## What it does
- **The Search home links to Help.** One quiet line under "Focus the search box": "New to Lodestar? Help explains each screen and the words it uses.", a plain anchor to `/help` (`search_home_help`, en and zh). The home is where a first-time user starts.
- **Lazy, so the Search route's first load doesn't grow.** The link lives in `search/home/Home.svelte`, which is already its own chunk, loaded with the results panel at mount and gated by "Search home (lazy)". Its message key is used only there, so it is inlined into that chunk (X-help's finding: a key used by one route costs about 50 B and makes no shared chunk). `/help` itself is a lazy route already in the route table.
- **No layout shift.** The line is static text, placed above the recent and saved lists, which arrive late, so it neither moves nor is moved.

## Size
Pending measurement with `npm run size:ci` (see the PR).
