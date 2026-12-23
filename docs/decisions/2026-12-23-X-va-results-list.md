# X-va-results-list decisions

The visual audit of 2026-12-22 found that 50 results looked like 11, and that some rows were cut (VA-001, VA-002, VA-003, VA-016 and VA-062). Step 0 and the answers to it went by message with the runner. VA-006, VA-007 and VA-108 follow in a second pull request.

## One scroll region: the page (VA-001, VA-062, §10.4)
- **The page scrolls the rows** on Search (List and Cards), Discover and an alert. The list was a box about 200 px shorter than the window that started 260 to 460 px down it, with "End of the results" under the box. Now the end line follows the last row.
- **Why not a list that fills the rest of the window:** on a touch phone the rows would get about 420 px of 800 in Search and 344 px in an alert, less in a real browser or at 200% zoom.
- **Rows stay virtualised,** against the window. `VirtualList` takes an optional `pageScroll` (`ui/lists/page-scroll.svelte.ts`). A list that passes none, as Logs and the file tree do, scrolls itself as before.
- **The reader's place is kept by the list itself,** not by the browser's scroll anchoring, which the list turns off while it's on the page. Rows that arrive above, a banner that comes or goes, and a toolbar that wraps move the page by as much. As far as we know Safari has no scroll anchoring; `results-scroll.routes.test.ts` runs these cases with it on and off.
- **Back and closing the drawer** return to the same row at the same place. After `j`/`k` in the drawer, the row it ended on is brought into view.

## What stays on screen (§10.4, §10.15)
| Window | Pinned |
|---|---|
| Below 640 px wide | The query bar, as §10.15 already says |
| 640 to 1023 px wide | The query bar |
| From 1024 px wide | The query bar, the toolbar with the count, the filter rail and the drawer |
| 640 px or wider, under 640 px tall | Nothing, so the rows keep the room (200% zoom on a laptop) |

- §10 settles only the phone. On wider windows, what stayed in view while the old box scrolled still does.
- **The rail and the drawer scroll inside themselves,** beside the page and at most a window tall. The wheel moves on to the page at the rail's end.
- A row brought into view (arrows, Page keys, Home, End, Tab, Skip to results) stops clear of what is pinned.
- `pinBars` (`results/commands.ts`) measures the bars and sets them on the page's frame, not on the root element: applying a theme clears the root's own custom properties.

## Discover in one column
Below 1024 px, Rising and Recently resolved come under Newest. Rows that kept arriving would keep them out of reach, so there a **Load more** button asks for the next page. From 1024 px the next page still loads by itself.

## No row is cut (VA-002, VA-003, VA-016)
- **The cause of VA-002:** a global rule makes every button 44 px tall under touch, inside a facts line that is 18 px tall. It hit the versions control and, at every width, the badges that filter.
- **The versions control** ("+5 other versions") has its own line in a List row 480 px wide or less, where the raw name's line is already hidden. Its 44 px touch area lies over the row and takes no height.
- **Badges are one line.** The Suspect seeders badge stacked its icon over its words.
- **Badges that filter are plain text under touch, at every width.** The line has no room for a touch area. A tap there opens the row, and the filters offer the same values.
- **Compact takes two lines in a row 480 px wide or less,** at the same height (36 px, or 44 px under touch): the title on its own line, then "+5", the badges that must show and the facts. On one line at 320 px under touch, nothing was left for the title. No fact is removed to make room, so `2026-12-06-X-dra-results-rows.md` stands: a fact that doesn't fit drops whole.
- **Rows grow with the reader's text size** (`rowHeightOf`), in all three lists: a facts line is measured, and the row's height scales by it. With the text at 200% on a phone, a fact wider than the line drops whole, and a badge that must show gets narrower rather than dropping; its whole text is still read out.

## Speed and memory with 10,000 rows
The same script on `main` and on this branch, in this container.

FIGURES

## Size (granted by the runner, `docs/owner-decisions.md` §2.26)
Measured with `size:ci`, `main` at `0a0dd284`.

| Budget | `main` | This change | |
|---|---|---|---|
| Search results (lazy) | 45,819 B | 47,678 B | +1,859 B |
| Discover route | 35,366 B | 36,390 B | +1,024 B |
| Alert route | 36,050 B | 36,926 B | +876 B |
| Search results key commands | 3,215 B | 3,509 B | +294 B |
| Detail sections | 51,117 B | 51,321 B | +204 B |
| Search table mode | 6,726 B | 6,801 B | +75 B |
| Detail drawer | 28,476 B | 28,546 B | +70 B |
| Logs route (within its limit) | 31,898 B | 32,116 B | +218 B |
| **Search's total first load** | **81,867 B** | **81,871 B** | **+4 B** |

- **What it buys:** about 870 B is shared by Search, Discover and an alert: page scroll with the reader's place kept, the row fixes, and rows that grow with the text. Search also carries the pinned bars and rail, and the versions control's short form.
- **The first load's 4 B** are the route table and chunk names; no code was added to it.
- One trimming round took about 0.3 kB off Search and 0.6 kB off Discover. Measuring the pinned bars moved to the key commands' chunk, which loads after the rows.

## Left out
- **Table view** keeps its own box, for sideways scrolling and its sticky header (§10.4). Its end line has the same fault as VA-001: it sits under the box. Moving it inside means moving Load more and its focus handling with it, which is more than a few lines, so it's a follow-up.
- **From 640 to 1023 px** the count and the Filters button scroll away with the page.
