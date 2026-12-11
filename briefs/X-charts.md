# X-charts (builder brief, 2026-12-11)

**Slice:** X-charts (its runner/slices.yaml entry is on main; read its notes in full). Track U, web. Fresh Opus review.
**Branch:** `slice/X-charts` from current `main`.
**PR title (exact):** `X-charts: Charts: category colours, sorted loss bars, axis ticks, chart font, a separate year bin, no label overlap, the 407 against 409 exclusion labelled`
**Owns:** `web/src/lib/charts/**`, its own e2e specs and the en and zh messages it needs, and `docs/decisions/2026-12-11-X-charts.md`. Refine at launch: files outside it are allowed only when needed and each is named with its reason in the PR body; if the work spreads across many feature screens, stop with a step-0 question and a proposed split.

## Source
The UI review in docs/review/2026-11-13-ui-ux/ (I8, I20, I26, P1, I24's chart font, L5's histogram labels, I27 and 03-p), placed by docs/decisions/2026-11-14-runner-ui-review-placement.md; spec §10 of docs/architecture.md, docs/design-tokens.md (data colour tokens; no hex). The notes say to check the store query behind the "407 against 409" gap before writing its label: read the query (crates/store or crates/api insights code) and make the label say what is actually excluded, citing the code in the decisions file. Don't change Rust.

## Do
1. Each finding above in the shared chart components.
2. Keep web size budgets: if `npm run size:ci` needs a raise, trim first; any remaining raise is a step-0 question with exact bytes.
3. No Chromium here: write e2e specs and let CI run them; regenerate baselines through the marker the e2e README describes if screenshots change. Run npm run check, vitest, build and size:ci locally.
