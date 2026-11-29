# X-hidden-count-drawer-wrap decisions (#1221)

Slice `X-hidden-count-drawer-wrap`, from #1183's review (runner records r24): with the detail drawer open, a grouped count ("≈ 123.5M groups · ≈ 123.5M torrents") wrapped the results toolbar onto a second row by itself, at a toolbar box of 528 to 840 px (a window of about 1,368 to 1,760 px). The same line also wrapped a drawer-closed toolbar below about 54rem (the 900 px window's 688 px box, for one). The runner ruled step 0 on #1221 (§2.26) and flags these points to the owner (§2.19). #1183's note rule is unchanged: below 72rem of toolbar a grouped count shows no hidden note.

## Why it wrapped
The toolbar's own rules (a window wider than 40rem, so Select and Save stay inline): below 46rem Sort and View hide their visible labels, below 52rem Group versions moves into More. A grouped count is up to 269 px (#1183's table: zh approximate; en "≈ 123.5M" is 266), plus a 16 px gap. Against the controls, en (#1183's table; the labels-hidden row read from the 768 px search-rows baseline, and the labels-visible row adds the 86.3 px of labels):

| Controls | Width | Line with the count | Box |
| -------- | ----- | ------------------- | --- |
| labels visible, Group versions inline | 560.7 | 843 | from 52rem (832) |
| labels visible, More | 483.3 | 765.3 | 46-52rem |
| labels hidden, More | 397 | 679 | below 46rem (736) |

So 52-52.5rem, and every box below 46rem that is narrower than 679 px, wrapped.

## Decisions
- **A grouped count (`tb-grp`) gets its own control layout below 54rem of toolbar (runner, refines X-hidden-count-grouped).** The count and `.tb-controls` are siblings, so `.tb-grp ~ .tb-controls` selects it with no new markup, and every rule is a container query on the toolbar's own width, so the drawer opening or closing needs no extra case:
  - below 54rem (864 px: the 843 px line and 21 px of room), Group versions stays in More, not from 52rem;
  - below 49rem (784 px: the 765 px line and 19 px), Sort and View keep their names without visible labels, not from 46rem;
  - below 43rem (688 px: the 679 px line and 9 px), Select and Save join Group versions in More, through the existing phone buttons there, on the toolbar's width instead of the 40rem window query. No new strings or buttons.
- **A plain count keeps every threshold.** The layout follows the count's kind, as #1183's note rule does.
- **Rejected: truncating the count with an ellipsis** (it hides the torrents figure) and **a short "N groups" form** (it needs a new string or a `collapse/count.ts` change, outside this slice).
- **Nothing moves** when the note arrives, at any width, with the drawer open or closed, as #1183 decided.

## Measured
This session's container has no browser, so the widths above are #1183's and the baselines'. CI's Chromium checks every case below; a wrap fails with the box, count and controls widths in its message.

## Tests
`web/e2e/search-toolbar.routes.test.ts`:
- #1183's grouped worst cases (en and zh, approximate and exact, 9,999,999 hidden) gain drawer-open cases at windows of 1,368, 1,440, 1,536, 1,600, 1,680 and 1,760 px (boxes of about 528 to 840 px), and drawer-closed cases at 1,064 and 1,144 px (just above the 49rem and 54rem steps; 900 px is the 43rem step). Every case asserts one row (the toolbar as tall as Sort) before the note arrives, as well as no change when it does.
- A plain count at 1,024 px, and with the drawer open at 1,368 and 1,760 px: Select stays inline and Group versions is inline from 52rem, as before.
- A grouped count at 52-54rem of toolbar (1,760 px, drawer open): Group versions waits in More. Below 43rem (1,368 px, drawer open): Select is out of the row, Sort and View keep their names, More holds Select and Save, Select works from there and closes it, and axe passes.

Condition waits only, with deadlines of at least 10 s.

## Size
Measured with `npm run size:ci`: Results toolbar (lazy) 5,647 → 5,691 B (the container queries), so its limit moves 5.65 → 5.70 KB (runner §2.26 on #1221, at most +64 B). The Search page's first load is unchanged: `toolbar.css` loads with the toolbar, and no other entry moved.
