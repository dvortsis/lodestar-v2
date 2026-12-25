# X-va-page-frame-b: the torrent page in two columns

Package VP-3 of the visual audit (2026-12-22), part 3 of 3: VA-013, and the label part of DR-a-14 from the first review. The runner approved the plan on 2026-12-25.

## Two columns from 1024 px

- **The summary stands at the right,** at least 320 px wide. Everything else is the main column at the left, and starts at the top instead of under the summary.
- **The main column stops at 960 px,** so a file's size stays near its name. It was up to 1,100 px away.
- **The page fills the shared frame** (up to 1536 px), like Alerts and Insights. It stopped at 1280 px, with its header and summary at 720.
- **The summary stays first in the page's code,** so a screen reader reads it first (§10.5). Nothing in it takes focus, so Tab goes from the header into the contents.
- **One column below 1024 px, when zoomed to 200%, and in print,** with the summary on top.
- **Nothing is pinned.** A pinned summary could cover what has the focus, and in a short window it would be cut off.
- **The drawer looks as it did.**

## One label width

Every label-and-value list on the page gives its labels 144 px, or 40% on a narrow phone. With much larger text, the column is as wide as its longest word. The values started at up to four different places.

## Related

The line that says what differs wraps inside a long name. It was cut off, more so in the narrower column.

## Header

The actions and Help stand together at the row's end, as on the other pages.

The ways back above a title (to Search, Alerts, Help and Settings) share Settings' look: 16 px, underlined, in the link colour. They had three looks.

## Size (`docs/owner-decisions.md` §2.26)

| Budget        | Limit before | Measured | Limit now |
| ------------- | ------------ | -------- | --------- |
| Detail drawer | 29,048 B     | 29,056 B | 29,064 B  |

The torrent page's route is 55 B larger (16,298 B), inside its limit of 16,344 B.
