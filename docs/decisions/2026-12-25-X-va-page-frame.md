# X-va-page-frame: one page frame and one page header

Package VP-3 of the visual audit (2026-12-22), part 2 of 3: VA-036, VA-040, VA-066 and VA-074. The runner approved the plan on 2026-12-25. It finishes `X-page-frame` (2026-11-21).

## Two widths, both centred (runner, §2.26)

This takes back "left-aligned, never centred" (X-page-frame, 2026-11-21), a runner's call. On a 1920 px screen, the most common large one, every page hugged the left edge and stopped at one of five widths.

- **Up to 1920 px:** the top bar's contents, Search, Discover and Logs. Search's results need the room (§10.15). The top bar's background and line still run from edge to edge.
- **Up to 1536 px:** every other page.
- **In a window up to 1536 px, no page's left edge moves.** These get wider at their right, as they stopped at 1280 px: **Alerts, an alert's page and Compare**, in windows from about 1330 px (at 1366 px, 1318 px instead of 1280).
- **Text for reading keeps its own width** (§10.2), and so do Settings' and Help's 720 px columns and an alert's feed address. A torrent's page still stops at 1280 px inside the box, until part 3.
- **Pages of one kind share a left edge:** all Settings screens, Insights and its stage pages, Alerts and an alert's page.

## One header (VA-040, VA-066, VA-074)

- **The order:** a way back above the row; the title; the page's actions; Help last, at the row's end; a line on what the page is for under it, 16 px everywhere.
- **Search has no Help link:** Syntax is the help there, and Help is in the menu.
- **In Settings, Help stays in the side list,** one link for all its screens.
- **An alert's page has a way back to Alerts,** also when the alert can't be loaded, and its state, channel and actions share a row.
- **About shows its title,** which was for screen readers only. Filters' title is as large as the others, and Keyboard's column is as wide as every Settings screen's.
- **Help's index is one 720 px column.**

## Titles

Every page sets its own tab title, "… · Lodestar", so none keeps the last page's, and a screen reader hears the right one on arrival. The error pages do too. An Insights stage's is "Discover · Insights · Lodestar", as Discover is also a page of its own. A page whose code loads later sets it in its route. It's a small function, not `<svelte:head>`, whose helper costs about 170 B on each route. The two "gone" pages no longer give the earlier title back when the reader leaves (X-va-page-frame-a), since the next page always sets its own.

## Small things found on the way

- The paused notice had a space before its full stop, from the relative time.
- "Each percentage is of the stage before." is as small as the captions around it.
- At 320 px, Insights' updated time and "Times in UTC" both start at the left.

## Size (granted by the runner, `docs/owner-decisions.md` §2.26)

| Budget                        | Limit before | Measured | Limit now |
| ----------------------------- | ------------ | -------- | --------- |
| Total first load              | 81,792 B     | 81,845 B | 81,857 B  |
| Alert route                   | 38,166 B     | 38,272 B | 38,284 B  |
| Compare route                 | 23,398 B     | 23,443 B | 23,455 B  |
| Insights overview             | 51,770 B     | 51,833 B | 51,844 B  |
| Filters packs list, on demand | 1,920 B      | 1,930 B  | 1,936 B   |

The 12 Settings screens' first views are about 243 B smaller, so their limits come down to measured + 12 B.
