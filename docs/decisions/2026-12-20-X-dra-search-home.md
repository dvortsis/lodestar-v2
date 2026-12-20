# X-dra-search-home decisions (#1608)

Design-review finding DR-a-12 (`docs/review/v1/early/findings.md`): the Search home's empty health line left a band of about 70 px between the intro and the example queries at 320 px. This is a refinement of the home's layout, decided by the runner and flagged to the owner, who can veto it (`docs/owner-decisions.md` §2.19).

## The health line's place on the Search home (runner, 2026-12-20)
- **It comes after the static text:** after the intro, the examples, the Start typing button and the Help link, and before Recent searches and Saved searches. The examples now follow the intro's "try one of these:" at the column's normal paragraph step, so an empty health line is no longer a band inside the intro (DR-a-12).
- **It keeps its reserved height** (two lines below 640 px, one above, `docs/decisions/2026-11-23-X-shell-home.md`), so a late or changing status still can't move Recent or Saved below it. The e2e guard in `web/e2e/shell-home.routes.test.ts` now measures the Recent list.
- **A reading of §10.3 and §10.4, not a change to them:** the two list the home's lines in different orders (health last in §10.3, first in §10.4), and neither fixes a layout order.
- **Trade-off:** below the `large` breakpoint the top bar's status pill shows only its icon; its words are for screen readers. So on a phone the health sentence is the only on-screen status in words, and at 320 px it can now sit below the fold. Accepted: the pill's icon still shows the state at once, and the sentence is one scroll away.
- **Accepted:** while the line is empty and there are recent searches, its reserved height still leaves a band above "Recent searches". That band is a break between sections, not a gap inside the intro. A later brief could cap the reserved height.

## Pre-existing gap (follow-up)
- **`vpn_down` has no home sentence:** the line stays empty for that state, as before this PR. Adding one needs new strings in every locale, so it is left to a follow-up slice.
