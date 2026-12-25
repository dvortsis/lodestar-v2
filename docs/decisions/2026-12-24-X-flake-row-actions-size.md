# X-flake-row-actions-size decisions

Only browser tests change.

- **What failed:** "result row actions are 44 px tall at 390 px" (`web/e2e/ctl-geometry.routes.test.ts`), once, with no actions found. It listed them as soon as the row showed, but they're a chunk of their own that loads after the first results. With that chunk held back 0.4 s, it failed 5 of 5 times.
- **It now waits for the first action** (10 s), then measures each.
- **The other lists taken at once** (`.all()`, `evaluateAll`) in `web/e2e` were read through. Nearly all wait for what they list first, or for its page. Three on `/dev/ui/controls` didn't: opening a page only waits for its load event, not for the page to be drawn, so they could measure too few buttons. They wait for the last group of buttons now.
