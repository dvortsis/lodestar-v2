# X-va-results-list: the results list shows every row, and no row is cut

**Model:** Opus. **Kind:** web. **Branch:** `slice/X-va-results-list` from `main`. **PR title:** `X-va-results-list: The results list shows every row, and no row is cut`. Blocks the 1.0 cut.

**Source:** the visual audit of 2026-12-22, commit `fcc7086a` on the branch `claude/fervent-sagan-ewldp0` (`docs/reviews/2026-12-22-comprehensive-audit/VISUAL_AUDIT.md`, section 2, and `VISUAL_FINDINGS.csv`). Read it from there; it isn't on `main` yet.

## What to fix
1. **VA-001 (blocking):** the results list is a short scroll box inside a page that also scrolls, and "End of the results" stands under it, so 50 results look like 11. One scroll region, and the end line comes after the last row (§10.4).
2. **VA-002 (blocking):** at 320 and 390 px, a grouped result's facts line is cut to a sliver, and in Compact its title too. No fact is cut (§10.15 and `docs/decisions/2026-12-06-X-dra-results-rows.md`).
3. **VA-003 (blocking):** the "Suspect seeders" badge wraps and cuts the facts line. One line, no wrap.
4. **VA-062 (polish, same cause as 1):** Discover and an alert's list.
5. **VA-006, VA-007, VA-016 and VA-108:** the other findings of the audit's package VP-1 (row separation and hover, version rows, Compact titles). They come after 1 to 4, in a second pull request if the first would pass about 1,500 lines. If a fix changes something §10 or an earlier owner choice settled, ask the runner.

Leave every other finding to its own slice.

## Limits
- The owner's choices and §10 come first; `ui-design-skills` fills the gaps. No new look.
- Rows stay virtualised: memory and speed with a long list mustn't get worse. Measure 10,000 rows before and after.
- Keep working: keyboard movement, focus, selection, the drawer, Back returning to the same place, live updates, screen readers, 200% text.
- Search's first load has almost no room left, and another open slice uses some of it. Aim for no growth; if it needs some, stop and ask the runner with figures.
- Owns: `web/src/lib/features/search/{results,cards,table,collapse}/**`, the list part of `discover/**` and `alerts/**`, their tests and e2e specs, its decisions file. Ask before touching anything else. Don't touch `web/src/lib/api/**` or `features/auth/**`: other sessions work there.

## Step 0, before code
Reproduce all four on `main` with the fixture server and measure them (list height, rows shown, row box against content). Send the runner one message: the cause of each, the approach for the scroll region and why it keeps Back and the drawer working, the files, the size estimate. Wait for the answer.

## Done when
- An e2e test fails first for each finding, at 320, 390 and 1366 px, light and dark; one measures that no row's content is taller than its box over the whole fixture set, grouped rows and every badge included.
- `npm run check`, vitest, build, `size:ci` and Playwright pass. No fixed sleeps.
- A few before and after screenshots go to the runner by message or in the PR; no bulk screenshots in the repository.
- A fresh reviewer finds nothing blocking. Push once per round. Follow `.claude/skills/steward/SKILL.md`; the runner merges.
