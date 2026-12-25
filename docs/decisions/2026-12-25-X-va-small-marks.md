# X-va-small-marks decisions

Six points of the visual audit (`docs/reviews/2026-12-22-comprehensive-audit/VISUAL_AUDIT.md`) that could mislead someone: VA-014, VA-015, VA-033, VA-067, VA-094 and VA-113. The runner placed them for 1.0 on 2026-12-25 (`docs/owner-decisions.md` §2.26).

- **Compare marks every row that differs** (VA-014): type, size, file count, seeders, leechers, trackers, discovered and composition too. Only the parsed attributes were marked, so two sizes that differ looked the same as two that don't.
  - **The rule is the one of "Differences only":** what the cells show, so two sizes that read the same aren't marked. The attributes keep the server's `differs`. This changes `2026-11-23-X-detail-depth-compare.md`, by which only the server's flag drove the badge.
  - The badge sits on its label's line (part of VA-048).
- **A file list in Compare shows its first 50 files,** with "Show all" above it (VA-015), or "Show the first 2,000" when the server shortened the list. A pack of 1,200 files made the page 53,411 px tall. The button stays where it is and takes the list back.
- **"Ready" has a tick, not the pause symbol** (VA-033), as Insights' "Running" has. On a phone the status is the symbol alone, so Ready looked paused. "VPN down" keeps the pause symbol, as on Workers: the crawl is paused then. The words of the healthy state are left for 1.1.
- **An alert's feed address is whole and has Copy** (VA-067). It was a path, which no feed reader can use. The address starts with the page's own, as Outputs' does, and Copy takes exactly what is shown: no token.
- **The skip link has room round its words** (VA-094).
- **Deleting an alert says "Its matches are deleted"** (VA-113), not "Its alerts are deleted", as an alert is what is being deleted.
- **Most counts read right at 1** (runner, 2026-12-25). Settings said "1 changes apply after a restart."; it now uses the restart line's own two texts. Four more have a text for one: completed downloads, new log lines, new search results, and the button that clears the search log. 24 short texts put the number last ("Unique finds in 24 h: 1") or write seconds as "s". English only: Chinese has no plural.
  - **Left as they are:** "Search 1 searchable torrents" and "1 searchable torrents so far", which a new installation passes within moments and the glossary quotes; the bitmagnet export's lines, one of which the guide quotes; counts of hash and block lists; and "{count} entries" beside a floor list that waits for a decision.
- **The command palette takes the first keys** (runner, 2026-12-25, after a red browser test here). Its field got focus a frame after the dialog showed, so on a busy computer what was typed at once was lost. The dialog now opens with focus in the field.
- **Two size limits rise** (runner, 2026-12-25), each to what `main` with this slice measures plus 12 B: the Compare route from 23,296 to 23,398 B, and the Alert route from 37,660 to 38,166 B, most of it Copy.
- **Owns:** `web/src/lib/features/compare/**`, `web/src/lib/features/alerts/{AlertDetailPage.svelte,components.test.ts,messages/**}`, `web/src/lib/shell/{StatusPill.svelte,StatusPill.test.ts,Shell.svelte,CommandPalette.svelte}`, the skip link in `web/src/app.html`, their browser tests, the counts' texts and their tests in eleven features, entries of `web/.size-limit.mjs`, its plan entries, this file.
