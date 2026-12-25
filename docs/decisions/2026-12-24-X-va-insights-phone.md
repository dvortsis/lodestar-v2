# X-va-insights-phone: Insights on narrow screens, and its line charts

The visual audit's package VP-5 (2026-12-22): VA-017 to VA-021, VA-023, VA-053 and VA-054. The one status row (VO-09) isn't here: §10.9 names both rows, so it waits for the owner as `X-va-insights-phone-b`.

## What stays on screen below 1024 px (VA-017; the runner's call, 2026-12-24)
- **The time range and one Pause button, on one row.** The whole bar used to stay, up to 48% of a phone's window, and a tap meant for a chart changed the crawl to "Aggressive".
- **Pause stays because §10.9 wants it always visible.** It's 44 px, apart from the range, and shows its words from 640 px; below that an icon, with the same name for screen readers.
- **Compare, the intensity, the updated time and the time zone scroll away** with the page. From 1024 px the bar is as it was.
- **It fits down to 320 px** in English and Chinese, with a mouse or by touch. Under 384 px the range buttons share the room Pause leaves, in the small type step.
- **At 200% text on a phone** the range takes a second line, so Pause stays on screen. Compare's words, the intensity and the values beside a label wrap too: nothing goes past the page's edge. On `main` it ran up to 97 px over with the text doubled, and up to 223 px with the browser's default font size doubled (Chinese, 320 px).
- **A Pause that fails says so in the row that stays.** With the message further up the page, whoever pressed it down here wouldn't see it.
- **"Custom" in the row brings its form into view,** as the form scrolls away with the rest. A tap goes into the form. The arrow keys may only be passing "Custom", so they keep their place in the row. Tapping "Custom" again does the same, however far down the page.
- What the keyboard focuses behind the row, or behind the whole bar on a wide screen, moves clear of it, the bar's own scrolled-away controls too. The page does that itself, as Search does: with a scroll margin alone, Chromium 156 left it there. It never moves the page for a press, for what's already clear, or for what's taller than the room. It isn't shared with Search's `pinBars`: that measured larger on both pages and on Search (+10 B and +91 B). Pause and Compare keep focus when the window crosses 1024 px and they change places, and the page stays where it was.
- **A stage tile's jump stays at its section** while that section loads. The trend comes first in the DOM and last on a phone; the browser held on to it, and carried the reader about 650 px past the funnel.

## Line charts
- **The previous period is the shaded band §10.9.2 asks for,** with a thin dashed edge, because the band alone is faint. **The exception (agreed with the runner):** where a chart compares several series, bands would lie over each other: each has a thin dashed line in its own colour instead (VA-019). In forced colours a canvas keeps its own, so the band shows there too, and the legend now keeps the matching keys.
- **The hour or day still running isn't part of the line (VA-054).** The line ends at the last whole one, and the open one is a ring marked "so far". The summary, the table and the legend's value say it too. One whole hour or day with none beside it is a dot, as it has no line to be on. A snapshot chart (searchable torrents) is a reading, whole at any time, so nothing changes there.
- **A chart up to 720 px wide has short dates,** on two lines when the time or year is needed, and its unit over the plot. At 390 px the plot was half the chart; now it's over 70%, with four dates instead of one (VA-018).
- A change in yield says "points", as it's a difference between two percentages.

## Tiles, cards and stage pages
- **Stage tiles** are two to a row under 480 px, with small sub-labels (VA-023). The small sub-labels and the 12 px gap are on wide screens too, to match the tiles below them.
- **Cards in a stack are 12 px apart, and a pair is equally high** (VA-053). The second reverses I26, which left each at its own height.
- **Stage pages** use the overview's range bar and number size, and a chart no longer repeats its section's title (VA-020). They have no crawler controls, as before.
- **"More measurements" is at most 480 px wide,** and what the server can't give yet is one line of names (VA-021).

## Left for later
- With the browser's default font size at 200%, the numbers on a chart's axes grow while the chart keeps its 240 px, so the plot gets small. The axis text followed that setting before this change too.

## Size (granted by the runner, `docs/owner-decisions.md` §2.26)
Measured with `size:ci`, with Vite 8.4.5.

| Budget | Limit before | This change | |
|---|---|---|---|
| Insights overview | 51,136 B | 51,712 B | +576 B |
| Insights stage pages | 31,884 B | 32,806 B | +922 B |
| Insights stage charts, on demand | 24,200 B | 25,528 B | +1,328 B |

**The line chart's setup now loads with the chart library,** after the page shows. It was part of both pages' first load, so most of the third rise is code that moved.
