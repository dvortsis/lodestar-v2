# RX-2: Regex in the query bar: token style, an error line, the time-budget banner, a Syntax example

Runner brief, 2026-12-04. Sonnet, helper (Svelte UI per §10). The runner reviews and tests the result before merge. M8-DR, M8-SEC-2, M8-DOC-1 and M8-DOC-3a wait for it.

- **Branch:** `slice/RX-2` from current main. **PR title:** `RX-2: Regex in the query bar: token style, an error line, the time-budget banner, a Syntax example`.
- **Owns:** `web/src/lib/features/search/query/regex*`, plus this slice's own e2e specs and its en and zh messages. Name any other file you need at step 0. Don't edit `runner/slices.yaml` or `runner/dashboard.yaml`.
- **Spec:** architecture §8 and §10.4; `docs/query-language.md` (regex); UI review 2026-11-13 02 §5.2 (`docs/review/2026-11-13-ui-ux/`); runner records r17 (`docs/decisions/2026-11-24-runner-records-r17.md`); `docs/design-tokens.md`, `docs/ui-glossary.md`.

## What it adds
- A regex token style in the query bar, using tokens only (no hex, no arbitrary values).
- An error line for an invalid regex, from the API's error.
- When RX-1's time budget stops a query: a "Stopped after 2 s" banner with a ≈ count. On facets, the API sends a separate `stopped` flag (never the same as `partial`), which the UI reads only from this slice on.
- A Syntax example for regex in the query help.

## Step 0
Read RX-1's API (`crates/api/src/search.rs`, `search_live.rs`, `facets.rs`; the `stopped` and `partial` flags) and the query bar's current code. Reply with the file list, the strings (en and zh), the size-limit effect on the Search route (it's near its 45 kB budget), the tests (vitest and e2e) and the size. Wait for the go.

## Rules
- Never runs at the same time as X-alert-noun, which owns the search messages.
- Before pushing: `npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci`, and `npx playwright test` for your e2e specs (`PW_CHROMIUM_PATH=/opt/pw-browsers/chromium`; never run `playwright install`). No fixed sleeps.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
