# X-va-search-bar-open decisions

VA-004 and VA-012 of the visual audit (`docs/reviews/2026-12-22-comprehensive-audit/VISUAL_AUDIT.md`). The runner approved the plan on 2026-12-25 (`docs/owner-decisions.md` §2.26).

## Builder and Natural phrasing are always there (VA-004, §10.4)

- **They're under the query field from the first paint.** This replaces the point of `2026-10-31-S-search-4.md` by which they appear only after the user has focused or typed in the bar. Everything behind them still loads on demand, and a press works before it has loaded, as with Syntax. If a part doesn't load, the bar says so and asks for a reload: some browsers, Chromium 141 among them, never ask again for a part that failed, so a second press can't be relied on. The same goes for Syntax, whose button did nothing then, and for the editor itself. A panel that loads slowly opens only if focus is still where the press left it, so it takes nothing from someone who types on. That place is read at the press, not taken to be the button: Safari doesn't focus a button that is pressed, so Builder and Natural phrasing would never have opened there, and Syntax took two presses.
- **The first click moves nothing.** The results used to drop by 36 px, or 48 px under touch, when the buttons arrived. They now start 14 px lower than they did before that click (26 px under touch, whose buttons are 44 px high), and 22 px higher than after it.
- **An error stands beside the buttons,** in the room of the message line that was kept empty before. Where they leave it too little room, on a phone or with large text, it takes a line under them and moves the results by that line while it shows.
- **On a phone the pinned bar is one row of buttons taller** than before the first tap, and lower than after it. In a window of 320 × 480, at 200% text too, a whole row still fits under it.
- **Escape closes the table's column chooser in Safari too,** for the same reason: after a press there, focus is on the page's `<main>`.
- **A long query stays inside the field.** The field's row is as wide as the bar, never as wide as its text.
- **No suggestions while the results couldn't load.** Their list would lie over the alert's Retry, which is higher up now that the bar is shorter after a click. They come back with the results.
- **The Filters button no longer hides under the pinned bar** when Shift+Tab reaches it, an older fault that a low window shows. What brings a covered row into view now does the same for the filters.
- **Not solved:** at 200% text in a window that low, the bulk bar and the query bar together leave no room for a row.

## The results toolbar (VA-012)

- **Two text sizes, not four:** the count at 14 px, everything else at 12 px. The count is the line people read first. 12 px inside the controls stays as recorded in `app.css`, because wider labels would break the toolbar's steps.
- "Group versions" is smaller, so its row is 32 px high, to keep the target from shrinking.
- **8 px between the toolbar and the "Index still growing" banner,** which touched where the Filters button isn't beside the toolbar.
- **On a phone the first result starts up to 34 px lower** than before the first click: 26 for the buttons under touch, 8 for the gap (22 in all with a mouse). `search-toolbar-rail.routes.test.ts` allows for it: 371 px at 320 and 360 px, 349 before.

## One count from X-va-small-marks

- **A floor list that waits for a decision says "Entries: 1",** not "1 entries". `2026-12-25-X-va-small-marks.md` left it for want of a few bytes; the runner granted them (2026-12-25).

## Size

- **Two limits rise** (runner, 2026-12-25), each to the measured size plus the 250 B of room `2026-12-25-X-search-route-room.md` keeps on purpose: the Search route's JS from 43,117 to 43,649 B (measured 43,399 B, 532 B more than before), and the total first load from 80,192 to 80,730 B (measured 80,480 B, 538 B more). It pays for the two buttons and for saying when a part can't load.

- **Owns:** `web/src/lib/features/search/query/**`, `web/src/lib/features/search/assist/**`, `web/src/lib/features/search/toolbar/{toolbar.css,ResultsToolbar.svelte}`, `web/src/lib/features/search/collapse/GroupToggle.svelte`, `web/src/lib/features/search/results/commands.ts`, `web/src/lib/features/search/table/ColumnChooser.svelte`, their tests, `web/src/routes/search/+page.svelte`, `web/e2e/README.md`, `web/e2e/{search-bar-open,search-toolbar-rail,results-scroll}.routes.test.ts`, one text in `web/src/lib/features/filters/messages/en.json`, the Search pictures, two entries of `web/.size-limit.mjs`, its plan entry and placement, this file.
