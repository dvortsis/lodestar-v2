# X-va-results-list decisions (#1664)

The visual audit of 2026-12-22 found that 50 results looked like 11, and that some rows were cut (VA-001, VA-002, VA-003, VA-016 and VA-062). Step 0 and the answers to it went by message with the runner. VA-006, VA-007 and VA-108 follow in a second pull request.

## One scroll region: the page (VA-001, VA-062, §10.4)
- **The page scrolls the rows** on Search (List and Cards), Discover and an alert. The list was a box about 200 px shorter than the window that started 260 to 460 px down it, with "End of the results" under the box. Now the end line follows the last row.
- **Why not a list that fills the rest of the window:** on a touch phone the rows would get about 420 px of 800 in Search and 344 px in an alert, less in a real browser or at 200% zoom.
- **Rows stay virtualised,** against the window. `VirtualList` takes an optional `pageScroll` (`ui/lists/page-scroll.svelte.ts`). A list that passes none, as Logs and the file tree do, scrolls itself as before.
- **The reader's place is kept by the list itself,** not by the browser's scroll anchoring, which the list turns off while it's on the page. Rows that arrive above, a banner that comes or goes, and a toolbar that wraps move the page by as much. As far as we know Safari has no scroll anchoring; `results-scroll.routes.test.ts` runs these cases with it on and off.
- **Back and closing the drawer** return to the same row at the same place. After `j`/`k` in the drawer, the row it ended on is brought into view. Cards draws its tiles anew when the drawer changes its columns, so it finds its tile again and keeps it in view. When the window's width changes the columns, it keeps the active tile if that shows whole, else the first tile on screen; a tile with focus keeps it, on screen or not. If the window's width changed while the drawer was open (a phone turned round), closing it brings its tile into view instead of going back to a position that belonged to the other layout.

## Messages above the rows, and focus under them
- **A failed search, or a list that started over because its cursor expired,** brings the reader to its message, as a new query brings them to its rows. The filter shows as applied while the rows are the old ones, so a message out of sight would mislead.
- **"N new results · Show"** moves nobody: it stays in view under what is pinned, over the rows. A row brought into view stops under it.
- **Load more, and Retry after a failed page, hand focus to the page's first new row,** on Search and Discover. Search's went to the end line, past every new row of the last page, and on a middle page stayed on a button far below the window.
- **A focused row that a new answer moves** keeps its focus and is brought into view.

## What stays on screen (§10.4, §10.15)
| Window | Pinned |
|---|---|
| Below 640 px wide | The query bar, as §10.15 already says |
| 640 to 1023 px wide | The query bar |
| From 1024 px wide | The query bar, the toolbar with the count, the filter rail and the drawer |
| 640 px or wider, under 640 px tall | Nothing, so the rows keep the room (200% zoom on a laptop) |

- §10 settles only the phone. On wider windows, what stayed in view while the old box scrolled still does. `search-query.routes.test.ts` held that the query bar scrolls away from 640 px up; it now holds that it stays, and scrolls away in a short window.
- **The rail and the drawer scroll inside themselves,** beside the page and at most a window tall. The wheel moves on to the page at the rail's end.
- A row brought into view (arrows, Page keys, Home, End, Tab, Skip to results) stops clear of what is pinned, by the least scrolling. The list works this out itself: the virtualiser takes the page's end for the list's, which on Discover is far below the last row.
- `pinBars` (`results/commands.ts`) measures the bars and sets them on the page's frame, not on the root element: applying a theme clears the root's own custom properties.

- **What the bars cover is the results' own scroll margin, not the page's scroll padding.** With the page's padding, the browser took the bars themselves for covered: a click in the pinned search box moved a page scrolled to 1,500 px up to 1,055, and each key moved it further. The same goes for the toolbar, the bulk bar, the banner's Show and the drawer, which now leave the page where it is.
- **"N new results" lies over the rows, so only they allow for it.** When it arrives over the focused row, the row is brought out from under it (WCAG 2.4.11); nobody else is moved.
- **Nothing the keyboard reaches is covered.** A test walks the whole page both ways, with and without the bulk bar, at 390, 768 and 1366 px and at 200% text. Older browsers (Chrome 141) leave what is on screen where it is, whatever its margin, so `pinBars` moves what has keyboard focus clear by itself; the same walk passes with every margin switched off. Table's rows rely on that too, as their own box would take the margin for itself.
- **The bulk bar comes for the row just selected,** so that row is brought out from under it. When something is pinned, only what has focus and fits the room moves: "N hidden · Show" and Skip to results can give focus to the results as a whole, and a reader far down in them stays there.
- Find in page and the `#results` anchor land clear of the bars. Rows far off screen aren't in the page, so find in page doesn't reach them, as before.
- **"On screen" means clear of the bars** wherever the code asks: Load more's focus, the failed-search and started-over messages, and Cards when its columns change.

## A new answer starts at its first row
- With a reader far down, a new sort or query landed mid-list when something above the list came or went with it, such as the notice about hidden adult results: the list took the page back to a position it remembered from the old rows. Going to the first row now updates what it remembers.
- A notice that goes doesn't pull the first row up under the bars. Without a new answer, a reader further down stays where they are.

## When a page arrives late, or not at all
- **A reader who scrolled away while a page loaded isn't pulled back** (Search and Discover). Focus moves to the first new row only if the end of the list is still on screen. Otherwise it stays under the rows, without scrolling.
- **An expired cursor starts the list over, and keyboard focus goes to row 1,** beside the message. On "Load more" it would ask for page 2 at once, far from the message.

## Discover in one column
Below 1024 px, Rising and Recently resolved come under Newest. Rows that kept arriving would keep them out of reach, so there a **Load more** button asks for the next page. Focus moves to the page's first new row, or to Retry if the page failed.

A failed page's message and Retry are now under the rows, at every width, as on Search. `2026-10-23-S-discover.md` put them above the list, which was in view while the list was a box; now a reader at the end of the page would never see them. From 1024 px the next page still loads by itself.

## No row is cut (VA-002, VA-003, VA-016)
- **The cause of VA-002:** a global rule makes every button 44 px tall under touch, inside a facts line that is 18 px tall. It hit the versions control and, at every width, the badges that filter.
- **The versions control** ("+5 other versions") has its own line in a List row 480 px wide or less, where the raw name's line is already hidden. Its 44 px touch area lies over the row and takes no height.
- **Badges are one line.** The Suspect seeders badge stacked its icon over its words.
- **Badges that filter are plain text under touch, at every width.** The line has no room for a touch area. A tap there opens the row, and the filters offer the same values.
- **Compact takes two lines in a row 480 px wide or less,** at the same height (36 px, or 44 px under touch): the title on its own line, then "+5", the badges that must show and the facts. On one line at 320 px under touch, nothing was left for the title. No fact is removed to make room, so `2026-12-06-X-dra-results-rows.md` stands: a fact that doesn't fit drops whole.
- **Rows grow with the reader's text size** (`rowHeightOf`), in all three lists: a facts line is measured, and the row's height scales by it. It's measured when the list is drawn, so a change of text size while the page is open shows after the next visit or change of view. With the text at 200% on a phone, a fact wider than the line drops whole, and a badge that must show gets narrower rather than dropping; its whole text is still read out.

## Speed and memory with 10,000 rows
The same script on `main` (`0a0dd284`) and on this branch: `/search` answered with 10,000 rows in one page, scrolled for 6 s. Headless Chrome for Testing 159.0.8154.112, in a cloud container with 4 cores of an Intel Xeon at 2.10 GHz.

| | `main` | This change |
|---|---|---|
| Frame rate, 1366 px (median of 8 runs) | 59.9 fps | 59.4 fps |
| Slowest 1% of frames, 1366 px | about 23 ms | about 24 ms |
| Answer to first rows, 1366 px (median) | 254 ms | 244 ms |
| Frame rate, 390 px (3 runs) | 59.9 fps | 59.9 fps |
| Memory after scrolling, 1366 / 390 px | 12.1 / 10.3–10.4 MB | 12.2 / 10.5 MB |
| Most rows mounted, 1366 / 390 px | 25 / 24 | 29 / 27 |

- **Scrolling is very slightly slower at 1366 px,** in 8 runs with the two builds alternated. The runner accepted it. More rows are mounted because the window is taller than the old box.

## Size (granted by the runner, `docs/owner-decisions.md` §2.26)
Measured with `size:ci`, `main` at `922b79db`.

| Budget | `main` | This change | |
|---|---|---|---|
| Search results (lazy) | 45,825 B | 48,270 B | +2,445 B |
| Discover route | 35,672 B | 37,028 B | +1,356 B |
| Alert route | 36,358 B | 37,444 B | +1,086 B |
| Search results key commands | 3,215 B | 3,830 B | +615 B |
| Detail sections | 51,118 B | 51,370 B | +252 B |
| Search table mode | 6,726 B | 6,801 B | +75 B |
| Detail drawer | 28,809 B | 28,879 B | +70 B |
| Logs route (within its limit) | 32,206 B | 32,459 B | +253 B |
| **Search's total first load** | **81,907 B** | **81,910 B** | **+3 B** |

- **What it buys:** about 1,100 B is shared by Search, Discover and an alert: page scroll with the reader's place kept, a focused row never hidden, the row fixes, and rows that grow with the text. Search also carries the pinned bars and rail, and the versions control's short form.
- **The last round's four rises,** granted by the runner:
  - Search results, +209 B: an expired list hands focus to row 1, a late page doesn't pull the reader back, and the results, not the page, allow for the bars.
  - Search results key commands, +272 B: what has keyboard focus comes out from under the bars and the banner, in any browser.
  - Discover, +125 B: a late page doesn't pull the reader back, a new answer starts at its first row, and the shared measure of what is covered.
  - Alert, +84 B: the page-scroll module it shares with the other two.
- **The first load's 3 B** come from the route table and chunk names.
- One trimming round took about 0.3 kB off Search and 0.6 kB off Discover. Measuring the pinned bars moved to the key commands' chunk, which loads after the rows.

## Left out
- **Table view** keeps its own box, for sideways scrolling and its sticky header (§10.4). Its end line has the same fault as VA-001: it sits under the box. Moving it inside means moving Load more and its focus handling with it, which is more than a few lines, so it's a follow-up.
- **Cards at 200% text** still overlap, as on `main`, and an alert's row can drop "Suspect seeders" at 320 px, where the alert's own fact comes first. Both are queued for the second pull request.
- **Discover's "started again from the top"** (an expired cursor) still shows above the list, out of sight of a reader at its end. The failed page's message moved; this one is a follow-up.
- **A failed search at 812 × 320 px** (a phone on its side) puts its message below the window, as the bars above it fill it.
- **From 640 to 1023 px** the count and the Filters button scroll away with the page.
