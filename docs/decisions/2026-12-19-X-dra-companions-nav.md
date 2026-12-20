# X-dra-companions-nav decisions (#1590)

DR-a-22 (`docs/review/v1/early/findings.md`): Companions stayed in the Settings navigation and in Settings find while its API answered `503 companions_unavailable`, and the screen only said companions are switched off. Calls were made by message with the runner and are flagged to the owner under §2.19. The size limits are a §2.26 decision of the runner's.

Owns, by the runner's grants:
- `web/src/lib/features/settings/shell/screens.ts`, `SettingsShell.svelte`, `availability.ts` (new), `find-keys.ts`, `find.ts` (one filter), `find-palette.ts` and `FindPanel.svelte`, with their tests (`availability.test.ts` and `find-palette.availability.test.ts`, new);
- `web/e2e/settings-companions-nav.routes.test.ts` (new);
- the eight `.size-limit.mjs` lines below;
- this file.

## Hide the entry (runner, 2026-12-19)
- **§10.10.2 leaves screens that can't act out of the navigation,** and never shows them as empty placeholders. The Settings overview has no "Not available here" list: its parts are Needs attention, Start here and Changed from default. So hiding is what the plan and the overview already support.
- **The navigation, Settings find and the command palette's "Settings: …" rows agree:** each leaves the screen out, its fields included. The palette asks `/system` itself, so it leaves the screen out whether or not Settings has been open in this page load. An open find panel follows when `/system` answers, and a remounted shell starts from what's known.
- **A direct link opens the screen** (`/settings/companions`): the route resolves from the full registry, and the screen explains that companions are switched off in this copy, not a missing page.

## The signal: `/system`'s Companions row (runner, 2026-12-19)
- **Hidden when the row reads `off` with no `count`.** That's how the server says companions are off for this run (`crates/lodestar/src/system.rs` `companions_row`): the fixture; a real install whose companion manager fails to open (`crates/lodestar/src/companions.rs`, `INSTALL_FAILED` with `step = "open"`), where the entry drops out once `/system` answers; and the same case as `503 companions_unavailable`. `off` with a count of 0 means on, with none installed, and keeps the entry.
- **Fail open:** with no row, a failed read, or no answer yet, every screen stays in the navigation and find.
- **One `/system` read per page load, made by `availability.ts`,** which the shell reaches through `find-keys.ts` once the navigation shows, and the palette on its first Settings search. A failure is forgotten, so the next ask tries again. There's no shared `/system` answer on the Settings first view to reuse: the restart store loads lazily with the chrome's watch, and the Overview's own `/system` read isn't shared either, so landing on `/settings` sends two requests. That's fine.
- **Off the first view as far as it goes:** the read and the rule live in `availability.ts`, loaded with `find-keys.ts`; `screens.ts` holds the plain list find reads; the shell keeps its own reactive copy.

## Size (runner §2.26, 2026-12-19)
The Settings shell grows by about 90–100 B on every screen's first view, and Settings find by about 190 B. Eight limits that sat at or near main's size are raised to the measured size plus 64 B, rounded up to the next 64 B (the PR lists each limit and size).

## Tests
- `find-palette.availability.test.ts`: the palette's rows leave Companions out when `/system` says they're off, and keep them when they're on or `/system` fails.
- `availability.test.ts`: the rule (off with no count hides; off with 0, on, no row, and no `connections` keep), one read per page load, a failure that keeps every screen and asks again, the navigation listing Companions until `/system` answers and leaving it out after, and find leaving a hidden screen and its fields out.
- `e2e/settings-companions-nav.routes.test.ts`, against the OpenAPI mock: the navigation leaves Companions out, find doesn't offer it, a direct link shows the screen's explanation, and Companions on with none installed keep the entry. On main the first two fail; on this branch all four pass.
