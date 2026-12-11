# X-first-run (builder brief, 2026-12-11)

**Slice:** X-first-run (its runner/slices.yaml entry is on main; read its notes in full). Track U, web. Fresh Opus review.
**Branch:** `slice/X-first-run` from current `main`.
**PR title (exact):** `X-first-run: First run: token help open by default, a safety-first network step, What happens next, an import guide link, the wizard step list`
**Owns:** `web/src/lib/features/wizard/**`, `web/src/lib/features/auth/SetupForm.svelte`, its own e2e specs and the en and zh messages it needs, and `docs/decisions/2026-12-11-X-first-run.md` if anything is decided.

## Source
The UI review in docs/review/2026-11-13-ui-ux/ (U2, U4, U6, U7, P9's wizard step list, P14), placed by docs/decisions/2026-11-14-runner-ui-review-placement.md. U4 is accepted per docs/owner-decisions.md §2.69 item 17.5: the network step leads with what others can see and why a VPN is the safe choice, with port forwarding behind "I know what this means". U7: a link to the import guide in docs/user/ (the in-app import waits on B-import-server-2, so only the link). The nine wizard steps stay. Spec §10 of docs/architecture.md; tokens only, no hex. User-facing text follows the .claude/skills/user-docs skill's voice (plain, define terms, recommend the safe choice).

## Do
1. Each finding above, in the wizard and setup form.
2. Keep web size budgets: if `npm run size:ci` needs a limit raise, stop and report the exact bytes and what you trimmed first (step-0 question).
3. No Chromium on this machine: write e2e specs and let CI run them. Run npm run check, vitest, build and size:ci locally. If e2e baselines change, use the repo's documented way to have CI regenerate them.
4. Don't change the Legal Notice or consent wording (X-consent-gate-* is separate).
