# X-dra-blockers decisions

Fixes for the early design review's blocking findings DR-a-01 and DR-a-03 (`docs/review/v1/early/findings.md`). Both were reproduced on `a0db6268` by `web/e2e/dra-blockers.routes.test.ts` before any fix.

- **Detail swarm table (DR-a-01):**
  - The scroller is a labelled, focusable region (`role="region"`, `tabindex="0"`, named by the table caption), as B3 did on Insights. axe `scrollable-region-focusable` is clean at 320 px.
  - Below 25rem each tracker row stacks into labelled facts, host first, so nothing needs a sideways scroll. The column headers stay in the DOM, hidden visually.
  - Host names break only after dots: `hostParts` splits the text and the template puts `<wbr>` between the parts. No `{@html}`; tests in `tracker.test.ts` and `Swarm.test.ts` cover hostile text.
- **Logs (DR-a-03):**
  - Below 40rem the 13 component chips and the secondary buttons (Local time/UTC, Wrap lines, Load earlier, Copy, Download) sit behind a "Filters" button (`aria-expanded`, named "Filters, N active" when chips are on). Level, filter text and Pause stay visible. From 40rem the toolbar is unchanged.
  - The page no longer gets a fixed height below 40rem; the list has a minimum of eight comfortable rows at every width, and the page scrolls instead.
  - "Filters" has no glossary entry for this control; the word matches the Search toolbar's. It names log filters only inside the Logs page, so it adds no new concept.
- **Refinement, not a reversal:** this refines §10.15 (logs on a phone) and §10.13 (swarm); no owner number or safety decision changes.
- **Touched outside the brief's `owns`:** `web/e2e/narrow-states.routes.test.ts` opens Filters before it reads the Wrap button, since Wrap now sits behind it at 390 px. The swarm strings stay in `detail`'s own messages (no new keys).
