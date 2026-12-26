# X-va-large-text: every page holds at twice the text size

Points that reviewers and sessions had seen, taken off the design review's list (runner, 2026-12-26).

## Text at 200%

- **One test for every page and all 24 Settings screens:** at 320, 390, 1024, 1100, 1366 and 1920 px, no page scrolls sideways and no text is cut off at the top or bottom of its box. No box inside a page scrolls sideways either, except a table, code, a strip of tabs and what can take the focus.
  - **Settings is checked with touch as well,** where buttons have another least height.
  - **Each page has loaded its own content first.** The test waits for words that only the loaded page shows, named for each page, so a new page or screen has to name its own. `support/settings-screens.ts` answers for every Settings screen from the server's own field list.
  - **The full top bar is there,** with the live status, not only the bar painted before the app starts.
  - **All text is larger, and stays so.** Text with no size of its own (the Settings menu, "Back to Settings") had stayed at 16 px, and the theme code could put the sizes back. Each case ends by checking that the text is still at 200%.
  - **Text cut off at the top or bottom counts too,** in any box. Two are left out by name: a row's facts, which drop whole when they don't fit, and Search's box, below.
- **The causes, each fixed once:**
  - A segmented control wraps its options.
  - In Settings, long buttons and `LODESTAR_…` names wrap. On a touch screen a button keeps its 44 px and grows with its text.
  - Insights' key figures go to one column when a figure wouldn't fit in half the width.
  - Logs' toolbar wraps when its row is full. The filter gives way first.
  - The top bar keeps its menu button until its five links and the status fit beside each other: 48 em of its own text size, so 1,536 px at 200%. It applies only from 1024 px, where the links would show.
  - Two buttons beside an app key in Security go under its name when the row is narrow. At 320 px a name had broken inside a word at the usual text size.
- **Not fixed here:** Search's box has a fixed height (`--query-bar-height`, 48 px), so at 200% it cuts off the bottom of its text. The token and the bar belong to other slices.
- **Nothing changes at 100%:** Logs and Insights were compared at nine widths.

## Settings, at every size

- **No screen in the menu is left half under its group's heading,** neither where the menu opens nor at its end. A hairline under the heading shows that something is beneath it.
- **The event search in Logging has a label,** "Search events", in place of a placeholder that went away on typing.
- **A locked field looks locked:** muted text on the page's own ground, with a hairline border. It isn't faded to 60% as a disabled control is, because its value is there to be read and copied.

## An alert's list that starts over loads its next pages again

A fix of its own, found while checking for Discover's request loop (X-discover-restart-note). When an alert's list started over because its cursor had expired, its next page never loaded if the new first page was as long as the old one, which is the usual case: the reader stayed at the first 50. There was no request loop: a first page that keeps failing is asked for once, and a test counts that.

**It starts over once.** With that fix, a next page that was refused every time started the list over on and on. Discover could do the same when its first page was shorter than the window. Now it starts over by itself once. A page refused after that stops, and the reader gets Retry; a new list or a Retry allows it once more.

## Insights where the window crosses 1024 px

The controls are drawn anew there, and the browser's scroll anchoring keeps what is on screen in place. The top bar's new rule adds a layout in between, so with a control focused the page lands 6 px from where it does without. The test allows 8 px. Setting the scroll position back by hand moved the page's sections by 30 to 44 px, so it's left to the browser.

## Size (granted by the runner, `docs/owner-decisions.md` §2.26)

| Budget                                 | Limit before | Measured | Limit now |
| -------------------------------------- | ------------ | -------- | --------- |
| Workers drawer and dialogs (on demand) | 45,898 B     | 45,903 B | 45,915 B  |
| Settings find (on demand)              | 10,227 B     | 10,498 B | 10,510 B  |
| Insights overview (own JS + CSS)       | 51,844 B     | 51,883 B | 51,895 B  |
| Discover route (own JS + CSS)          | 37,367 B     | 37,367 B | 37,379 B  |
| Alert route (own JS + CSS)             | 38,284 B     | 38,302 B | 38,308 B  |

The Settings screens' first views are 159 to 176 B larger; the 12 with a tight limit get measured + 12 B. The total first load is 62 B larger, for the top bar: 80,540 B of 80,729 B.
