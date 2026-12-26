# X-va-large-text: every page holds at twice the text size

Points that reviewers and sessions had seen, taken off the design review's list (runner, 2026-12-26).

## Text at 200%

- **One test for every page and all 24 Settings screens:** at 320, 390, 1024, 1100, 1366 and 1920 px, no page scrolls sideways and no button cuts off its text. No box inside a page scrolls sideways either, except a table, code, a strip of tabs and what can take the focus.
  - **Settings is checked with touch as well,** where buttons have another least height.
  - **Each page has loaded its own content first.** `support/settings-screens.ts` answers for every Settings screen from the server's own field list, and reads the screens from their registry files, so a new one is covered without being added here.
  - **`enlargeText` now enlarges all text.** Text with no size of its own (the Settings menu, "Back to Settings") had stayed at 16 px, so tests at 200% could pass too easily.
- **The causes, each fixed once:**
  - A segmented control wraps its options.
  - In Settings, long buttons and `LODESTAR_…` names wrap. On a touch screen a button keeps its 44 px and grows with its text.
  - Insights' key figures go to one column when a figure wouldn't fit in half the width.
  - Logs' toolbar wraps when its row is full. The filter gives way first.
- **Nothing changes at 100%:** Logs and Insights were compared at nine widths.

## Settings, at every size

- **No screen in the menu is left half under its group's heading,** neither where the menu opens nor at its end. A hairline under the heading shows that something is beneath it.
- **The event search in Logging has a label,** "Search events", in place of a placeholder that went away on typing.
- **A locked field looks locked:** muted text on the page's own ground, with a hairline border. It isn't faded to 60% as a disabled control is, because its value is there to be read and copied.

## An alert's list that starts over loads its next pages again

A fix of its own, found while checking for Discover's request loop (X-discover-restart-note). When an alert's list started over because its cursor had expired, its next page never loaded if the new first page was as long as the old one, which is the usual case: the reader stayed at the first 50. There was no request loop: a first page that keeps failing is asked for once, and a test counts that.

## Size (granted by the runner, `docs/owner-decisions.md` §2.26)

| Budget                                 | Limit before | Measured | Limit now |
| -------------------------------------- | ------------ | -------- | --------- |
| Workers drawer and dialogs (on demand) | 45,898 B     | 45,903 B | 45,915 B  |
| Settings find (on demand)              | 10,227 B     | 10,498 B | 10,510 B  |
| Insights overview (own JS + CSS)       | 51,844 B     | 51,883 B | 51,895 B  |

The Settings screens' first views are 159 to 176 B larger; the 12 with a tight limit get measured + 12 B. The total first load doesn't change.
