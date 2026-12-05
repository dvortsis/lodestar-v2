# X-dra-blockers: Design review: DR-a-01 and DR-a-03 fixes (blocking, detail swarm and logs)

Runner brief, 2026-12-05. Helper work (Svelte), reviewed by a fresh Opus reviewer before merge. From the early design review (M8-DR-a, #1330), `docs/review/v1/early/findings.md`. These two are its blocking findings outside the search toolbar; DR-a-02 goes with the search toolbar slice.

- **Branch:** `slice/X-dra-blockers` from current main. **PR title:** `X-dra-blockers: Design review: DR-a-01 and DR-a-03 fixes (blocking, detail swarm and logs)`.
- **Owns:** `web/src/lib/features/detail/swarm/**`, `web/src/lib/features/logs/**`, their message files (en and zh) inside those folders, the e2e specs you add under `web/e2e/`, `docs/decisions/*-X-dra-blockers.md`. Anything else (shared UI in `web/src/lib/ui/**`, `app.css`, `web/.size-limit.mjs`) is granted at step 0.
- **Spec:** `docs/review/v1/early/findings.md` DR-a-01 and DR-a-03 (and the README there for how to repeat the sweep); `docs/architecture.md` §10.13 (detail), §10.15 (logs), §10.2 spacing ramp; `docs/design-tokens.md`; `docs/ui-glossary.md`; `runner/standards.md`. UI rules in CLAUDE.md: tokens only, no hex, Tailwind steps on the §10.2 ramp. `ui-design-skills` (`responsive-layout`, `component-geometry`) only for what those leave open.
- **Communication:** message the runner (`send_message`, session_01EYhgh4JX3AmHzKXPjYCoUg) for step 0 and `ready <PR> <full sha>`.

## The findings
- **DR-a-01 (blocking, Detail swarm, 320 px, all themes):** the "Trackers that reported" table's horizontal scroller (`.ls-detail-scroll`) can't be reached by keyboard (axe `scrollable-region-focusable`, serious) on the single-file and pack pages. At this width tracker hosts break mid-word and the Checked column starts off screen. Suggested: `tabindex="0"`, `role="region"` and `aria-labelledby` its caption, as B3's fix did on Insights; below about 400 px stack each tracker as a row of facts, or break host names only at dots.
- **DR-a-03 (blocking, Logs, 320 × 800; 390: 122 px; 600: 192 px):** the log viewport is 2-4 px tall at 320 px. Level, filter, five buttons, 14 component chips and the debug banner fill the screen and the page doesn't scroll. Cause found by the review: `.logs { height: calc(100dvh - 8rem); min-height: 8 rows }` on the whole column with the log as `flex-1 min-h-0` (`LogsPage.svelte`). Suggested: below 640 px collapse the component chips and secondary buttons into a Filters sheet or menu, and let the page scroll or give the viewport a minimum of about eight lines.

## Step 0
Send the runner: the approach for each (with the widths you'll check: 320, 390, 600, 768, 1024, 1366), the files, an estimate of changed lines, the size-budget effect (`npm run size:ci`), and the tests: an e2e spec per finding that fails on main (axe on the swarm table at 320 px; the log viewport's height at 320 × 800 and 390), plus vitest where logic changes. Wait for the runner's go.

## Rules
- Every claim in the PR body or decisions file about behaviour cites a test or a file:line you checked on the head; reproduce each finding on current main before fixing it (runner, blocker B-7).
- No fixed sleeps in tests; condition waits with deadlines of at least 10 s. Playwright: use `PW_CHROMIUM_PATH=/opt/pw-browsers/chromium`, never `playwright install`; copy the config with a unique port if other runs share the machine.
- Before pushing: `npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci`, `npx playwright test` for the specs. Push once per round.
- Write branch names out when pushing (no `$(git branch --show-current)`).
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.
