# X-shell-pill-width: reserve the status pill's width so the shell-to-app handoff doesn't shift

Runner brief, 2026-12-06. Sonnet, Track U (web). From blocker B-9 (runner-state `reviews/blockers-register.md`).

**Why.** On main the boot-shell layout-shift guard (`web/e2e/boot-shell.routes.test.ts`, limit 0.001) measures about 0.00093 locally, and one CI run reached 0.0010049, so any web PR can fail it at random. #1337's review traced almost all of the shift to the top bar's right-hand group moving left when the status pill's stand-in (about 225 px in en) is replaced by the live pill (about 297 px). In en a constant ~0.000135 also comes from the nav links resizing.

- **Branch:** `slice/X-shell-pill-width` from current main. **PR title:** `X-shell-pill-width: Reserve the status pill's width at the shell-to-app handoff`.
- **Owns:** `web/src/lib/shell/StatusPill.svelte`, `web/src/lib/shell/TopBar.svelte` and their tests, the boot shell's stand-in markup and CSS (find where it lives at step 0), `web/e2e/boot-shell.routes.test.ts`, `docs/decisions/*-X-shell-pill-width.md`. Anything else at step 0.
- **Goal.** Cut the handoff CLS to at most half the guard (≤ 0.0005) in en and zh, measured on CI-like runs, without lowering the guard. Options: a token-based `min-width` on the stand-in and the live pill (a `ch`- or token-based value, never a hard-coded hex or arbitrary px class outside the §10.2 ramp), or a stand-in that renders at the live pill's usual width. The nav-link resize is in scope if it's cheap.
- **Budgets.** First load must not grow by more than the bytes the fix needs, and Lighthouse total-byte-weight has only ~21 B headroom on main (blocker B-10): report size:ci and the Lighthouse number before and after. If the fix can't fit, say so at step 0 rather than raising a limit.
- **Optional.** If the reserved width makes it safe, the runner's original placeholder wording ("Status" / "状态") can come back; measure it and propose, don't just change it.
- **Spec:** `docs/design-tokens.md` §5, `docs/architecture.md` §10 (shell, status pill), `runner/standards.md`.

## Step 0
Send the runner: where the shift comes from now (per element, en and zh), the fix you propose, the expected CLS and byte cost, the files, and the tests (the CLS test must assert the new margin, and a unit test must fail without the reserved width). Wait for the go.

## Rules
- Condition-based waits with deadlines of at least 10 s, no fixed sleeps. Run the CLS test several times and report each value.
- Before `ready`: `git diff --stat origin/main...HEAD` lists only owns and grants; every claim in the PR body is checked against code and measurements (steward §1 step 5).
- Push once per round. Follow `.claude/skills/steward/SKILL.md`. The runner merges.
