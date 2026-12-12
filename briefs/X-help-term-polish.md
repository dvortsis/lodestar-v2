# X-help-term-polish (builder brief, 2026-12-12)

**Slice:** X-help-term-polish, follow-ups from #1411 review (help popovers folded into /help). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-help-term-polish` from current `main`.
**PR title (exact):** `X-help-term-polish: Help names Torznab access as the app does and keeps related terms together`
**Owns:** the help term data and the /help term list component (find them in step 0: the `torznab_key` popover text and the list's ordering), their en/zh messages and tests, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
1. The `torznab_key` help popover says "Torznab scope"; the app calls it "Torznab access" (Settings → Outputs). Use the app's own label, checked in the settings en.json (and zh).
2. The /help term list puts popover terms first, which splits related pairs (for example "estimate" and "DHT estimate"). Order the list so related terms sit together, with a small explicit order list or a grouping rule, whichever is smaller and clearer.

## Do
1. Step 0: read #1411's decisions file; check docs/ui-glossary.md for the term names (it's the contract; don't change it, report any disagreement).
2. Make both fixes; vitest cases that fail on main; no fixed sleeps.
3. size:ci within limits. A raise needs the builder first: stop and report with measurements.
4. Web set: npm run check, npx vitest run, npm run build, npm run size:ci, and Playwright for any touched e2e spec.
