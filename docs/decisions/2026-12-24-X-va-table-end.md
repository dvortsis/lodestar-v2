# X-va-table-end: Table's end line is under its last row, and the count belongs to its rows

What `2026-12-23-X-va-results-list-b.md` left open, and three small points from its review. No owner decision changes.

## Table's foot is in its own scroll box
- **What was wrong:** in Table, "Load more", the end line and a failed page's message stood under the box, always in sight. "End of results" read as if the first rows were all.
- **Now they follow the last row inside the box,** as they follow the last row of the page in List. They stay in view when the columns scroll sideways.
- **Table keeps its box.** The column names stay at its top, and at a narrow width it scrolls sideways inside itself, not the page (§10.4). Letting the page scroll it would lose one or the other.
- A next page asked for from the foot lands on its first new row, unless the reader has scrolled away in the box. `j` and `k` from the foot go to the row last active, as in List, and `c`, `o` and `s` act on no row there.

## "N new results" lasts as long as its rows
- **The count starts over with every answer from the top,** and only then: a new query or sort, Show, or an expired page that brings the first rows again. That last case used to keep the old count over rows that already held what was new.
- **Another view keeps it.** Changing between List, Compact and Table lost the banner, because the reset followed the address.
- **An expired page may bring rows that are all new.** The row with focus went with the old ones, and the keyboard was left nowhere, in List too. Row 1 takes focus now.
- While a new search is out, the banner stays with the old rows until the answer replaces them.

## From the review
- **Forced colours** drop shadows and tints, so the rule between rows is a border there.
- **At 200% text** the hover actions covered only the top half of a long title's end. They now reach down to where the title ends, and stay clear of the facts.
- **In Compact, a version's name keeps its last 12 characters** and gives way before them. Versions of one resolution, alike up to their end, looked the same. A name that isn't plain ASCII is cut at its end as before: split, a right-to-left name could read in another order. The two parts are drawn as one run of text, so a copied name is whole, and a screen reader hears the whole name once.

## Size (granted by the runner, `docs/owner-decisions.md` §2.26)
Measured with `size:ci`.

| Budget | Limit before | This change | |
|---|---|---|---|
| Search results | 48,330 B | 48,595 B | +265 B |
| Discover route | 37,059 B | 37,143 B | +84 B |
| Alert route | 37,506 B | 37,582 B | +76 B |
| Search table mode | 6,801 B | 6,859 B | +58 B |
| Search collapse rows | 3,080 B | 3,129 B | +49 B |

Discover and the alert page pay for the shared row: its rule in forced colours, and a title that a feature can set out its own way.
