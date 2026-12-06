# X-hidden-count-drawer-wrap decisions (#1221)

Slice `X-hidden-count-drawer-wrap`, from #1183's review (runner records r24): with the detail drawer open, a grouped count ("≈ 123.5M groups · ≈ 123.5M torrents") wrapped the results toolbar onto a second row by itself, at a toolbar box of 528 to 840 px (a window of about 1,368 to 1,760 px). The same line also wrapped a drawer-closed toolbar below about 54rem (the 900 px window's 688 px box, for one). The runner ruled on #1221 (§2.26) and flags these points to the owner (§2.19). #1183's note rule is unchanged: below 72rem of toolbar a grouped count shows no hidden note.

## Why it wrapped

The toolbar's own rules (a window wider than 40rem, so Select and Save stay inline): below 46rem Sort and View hid their visible labels, below 52rem Group versions moved into More. A grouped count is up to 269 px (#1183's table: zh approximate; en "≈ 123.5M" is 266), plus a 16 px gap. Against the controls, en (#1183's table; the labels-hidden row read from the 768 px search-rows baseline, and the labels-visible row adds the 86.3 px of labels):

| Controls                              | Width | Line with the count | Box (old rules)   |
| ------------------------------------- | ----- | ------------------- | ----------------- |
| labels visible, Group versions inline | 560.7 | 843                 | from 52rem (832)  |
| labels visible, More                  | 483.3 | 765.3               | 46-52rem          |
| labels hidden, More                   | 397   | 679                 | below 46rem (736) |

So 52-52.5rem, and every box below 46rem that is narrower than 679 px, wrapped.

## Decisions

- **New steps, on the toolbar's width alone, for every count (runner, §2.26; changes S-search-3's toolbar steps and refines X-hidden-count-grouped).** Every rule is a container query on the toolbar's own width, so the drawer opening or closing needs no extra case:
  - from 54rem (864 px: the 843 px line and 21 px of room), Group versions sits among the controls; below it, in More. It was 52rem.
  - below 49rem (784 px: the 765 px line and 19 px), Sort and View keep their names without visible labels. It was 46rem.
  - below 43rem (688 px: the 679 px line and 9 px), Select and Save join Group versions in More, through the existing phone buttons there. That was the 40rem window rule alone, which still holds. No new strings or buttons.
- **Width only, not the count's kind (runner's option A, replacing its step-0 condition that a plain count keep its steps).** The first build keyed these steps to a grouped count's class (`.tb-grp ~ .tb-controls`). The self-review found two faults in that:
  - between 52 and 54rem Group versions was inline beside a plain count and in More beside a grouped one, so switching it by keyboard hid the copy that had focus and focus fell to the page;
  - on a cold load the count is empty while the first answer is out, so the controls laid out as for a plain count and moved sideways when a grouped count arrived (a layout shift in `#results`).

  Width alone fixes both, needs no state and costs fewer bytes. A plain count now uses the same steps, so it loses its Sort and View labels from 49rem instead of 46rem, keeps Group versions in More up to 54rem, and moves Select and Save into More below 43rem.

- **Two baselines regenerated (runner's grant):** `web/e2e/search-results-adaptive.routes.test.ts-snapshots/search-rows-768-linux.png` and `search-drawer-1440-linux.png`. Both boxes are below 43rem, so Select and Save are in More there. Only the toolbar differs; no other baseline changed.
- **The Group versions switch follows the URL after a press (runner granted `collapse/GroupToggle.svelte` and `collapse/components.test.ts`; a bug already on `main`).** The switch cancelled its click and waited for the new value from the URL. In a browser the click handler's microtasks run before the click finishes, and here the navigation and Svelte's update both complete inside them, so the new value reached the box first; the browser then undid the cancelled click and showed the old value again, which Svelte never corrected. The switch now puts its box back by hand instead of cancelling the click, so nothing is undone afterwards. The keyboard-focus case below found it.
- **Rejected: truncating the count with an ellipsis** (it hides the torrents figure), **a short "N groups" form** (it needs a new string or a `collapse/count.ts` change, outside this slice), and **steps keyed to the count's kind** (above).
- **Nothing moves** when the note arrives, at any width, with the drawer open or closed, as #1183 decided.

## Measured

This session's container has no browser, so the widths above are #1183's and the baselines'. CI's Chromium checks every case below; a wrap fails with the box, count and controls widths in its message.

## Tests

`web/e2e/search-toolbar.routes.test.ts`:

- #1183's grouped worst cases (en and zh, approximate and exact, 9,999,999 hidden) gain drawer-open cases at windows of 1,368, 1,440, 1,536, 1,600, 1,680 and 1,760 px (boxes of about 528 to 840 px), and drawer-closed cases at 1,064 and 1,144 px (just above the 49rem and 54rem steps; 900 px is the 43rem step). Every case asserts one row (the toolbar as tall as Sort) before the note arrives, as well as no change when it does.
- A plain count at 1,024 px, and with the drawer open at 1,368 and 1,760 px, has the same controls as a grouped one: Select among them from 43rem, Group versions from 54rem.
- At 52-54rem of toolbar (a box of about 848 px, drawer closed), Group versions switched off and on again by keyboard from More keeps focus and shows the URL's state, and More stays.
- Group versions pressed with the mouse among the controls (1,366 px) shows the state the URL has, off and on again. A jsdom case in `collapse/components.test.ts` sets the new value inside the press; it fails without the fix.
- A grouped first answer on a cold load moves neither the controls nor Sort, at boxes of 700, 760, 800 and 848 px.
- Below 43rem (1,368 px, drawer open): Select is out of the row, Sort and View keep their names, More holds Select and Save, Select works from there and closes it, and axe passes.
- Below 49rem (1,024 px), Sort and View keep their names without visible labels.

Condition waits only, with deadlines of at least 10 s.

## Size

Measured with `npm run size:ci`: Results toolbar (lazy) 5,647 → 5,658 B (the 43rem step; the switch fix takes 2 B off), so its limit moves 5.65 → 5.66 KB (runner §2.26 on #1221, at most +64 B). The Search page's first load is unchanged (87,284 B with and without the switch fix): `toolbar.css` and the switch load with the toolbar.
