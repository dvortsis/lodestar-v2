# X-ctl-geometry (builder brief, 2026-12-11)

**Slice:** X-ctl-geometry (its runner/slices.yaml entry is on main; read its notes in full). Track U, web. Fresh Opus review.
**Branch:** `slice/X-ctl-geometry` from current `main`.
**PR title (exact):** `X-ctl-geometry: Two control heights, type and line-height tokens, motion tokens, prose measure, 44 px targets; a control-height lint`
**Owns:** `web/src/lib/ui/controls/**`, `web/src/app.css`, `web/scripts/bans.mjs`, `web/scripts/bans.test.ts`, `web/src/dev-routes/ui/controls/+page.svelte`, plus its own e2e specs and the en and zh messages it needs. Refine owns at launch: if more files must change, keep it minimal and name each and why in the PR body; if the change would spread across many feature screens, stop and return a step-0 question with a proposed split instead.

## Source
The UI review in docs/review/2026-11-13-ui-ux/ (findings I19, I21, I22, I23, I24, P8, the third lint rule of 02 §4a, and DR-a-23), placed by docs/decisions/2026-11-14-runner-ui-review-placement.md; spec §10.2 and §10.11 of docs/architecture.md and docs/design-tokens.md. Tokens only, no hex, Tailwind spacing steps from the §10.2 ramp.

## Do
1. Two control heights (default and dense) as tokens, applied in the shared controls; type and line-height tokens; motion tokens, with form controls honouring reduced motion; a prose measure; tabular numbers where the finding asks; 44 px touch targets; a 16 px icon minimum (the weights are X-ui-guards' and already merged).
2. The lint in web/scripts/bans.mjs (with bans.test.ts cases) that refuses control heights outside the two tokens, as 02 §4a's third rule describes.
3. Keep web size budgets: if `npm run size:ci` needs a limit raise, that's a step-0 question.
4. No Chromium on this machine: write e2e specs, and let CI run them (e2e-ok). Run npm run check, vitest, build and size:ci locally.
