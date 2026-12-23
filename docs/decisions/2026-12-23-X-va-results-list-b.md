# X-va-results-list-b: result rows read as rows, and versions can be told apart

The second half of the visual audit's package VP-1 (2026-12-22): VA-006, VA-007 and VA-108, with two faults the first half left. It follows `2026-12-23-X-va-results-list.md`. No owner decision changes.

## Each row is one thing to open (VA-006)
- **On Search, Discover and an alert:** a rule between rows, the `hover` tint, the pointer cursor, and the title underlined on hover. Discover had the rule already.
- **Why the underline:** Search's rows sit on the page itself, where the `hover` tint can hardly be seen. The stronger `selected` tint would show, but `design-tokens.md` keeps it for selected rows, and the theme compiler holds the two apart. Discover's side rows used it for hover; they now use `hover` too.
- The audit also noted the title's 14 px body ink. That's §10's type and colour, so it stays.
- The tint and the rule are on the list's own row, under its focus ring, and take no height.

## Other versions (VA-007)
- **A version's title is its release name.** The rows under an open group all repeated the work's title, which is what they have in common. The work's title is still read out before each one.
- **They're the shared row,** indented, with the parent's facts in the parent's order. The group's own compact line, with its facts at the far right (GS-5), is gone.
- In a List row 480 px wide or less, the name takes two lines, since names often differ only at their end. Compact keeps one.

## Beside the drawer (VA-108)
- A grouped row lost its seeders and age. The row's actions show only on hover or focus, but held about 170 px all the time. Up to 480 px they already lay over the row's end instead (DR-a-10); they now do so up to 720 px, where the first facts start to drop. Under touch they always show, and lose their words from 600 px down.
- A grouped row drops its file count from 720 px down, and the badges that may give way from 600 px down, before its seeders or age.

## "N new results" after the drawer
- Closing the drawer lost the banner, on `main` too: its reset ran whenever the page's address object changed, as Back does, not only when the rows changed. It now goes when the search in the address changes or Show is pressed. The next page of the same rows keeps it, as before: what is new belongs above them. Opening and closing the drawer keeps the one live registration.
- The row can't end up under it: the page goes back to where it was when the drawer opened, and the banner's arrival moves the rows down by more than it covers. So the extra check on closing (`pinBars`' `clear`) is gone; a test covers the case, Table included.

## Large text and alerts
- **Cards grow with the reader's text size,** by the same measure as the rows (`rowHeightOf`). At 200% text they lay over each other.
- **"Suspect seeders" in an alert's row** shrinks to its icon in a row 480 px wide or less, as in Compact, where it could drop whole. Its words are still read out.
- A narrow row's facts no longer start 8 px in: a badge line with nothing to show leaves no gap.

## Speed
10,000 rows at 1366 px, scrolled for 6 s, the two builds alternated: 59.7 to 59.9 fps before (4 runs) and after (5 runs), and 10.8 to 10.9 MB of memory for both. The slowest 1% of frames took 24 to 28 ms before, and 22 to 25 ms after.

## Size (granted by the runner, `docs/owner-decisions.md` §2.26)
Measured with `size:ci`, `main` at `e422e083`.

| Budget | Limit before | This change |
|---|---|---|
| Search live banner | 2,628 B | 2,644 B |
| Alert route | 37,444 B | 37,448 B |
| Detail drawer | 28,879 B | 28,880 B |
| Search results (within its limit) | 48,270 B | 48,268 B |
| Discover route (within its limit) | 37,028 B | 37,003 B |
| Search collapse rows (within its limit) | 3,080 B | 2,759 B |

- **Type to find moved out of `VirtualList`** into its own module (`ui/lists/typeahead.ts`), as only the file tree uses it. That pays for nearly all of the above.
