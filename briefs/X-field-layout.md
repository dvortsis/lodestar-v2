# X-field-layout (builder brief, 2026-12-11)

**Slice:** X-field-layout (its runner/slices.yaml entry is on main; read its notes). Track U, web. Fresh Opus review.
**Branch:** `slice/X-field-layout` from current `main`.
**PR title (exact):** `X-field-layout: Settings field layout (P4) at no size cost`
**Owns:** `web/src/lib/features/settings/form/**`, `docs/decisions/2026-12-11-X-field-layout.md`, its own e2e specs.

## Source
UI review P4 (docs/review/2026-11-13-ui-ux/) and runner records r14 (docs/decisions/2026-11-23-runner-records-r14.md): P4 was dropped from X-settings-find because it cost about 100–120 B on every Settings first view, Alert and Welcome. **No size raise is allowed** for the global CSS, Alert or Welcome: the layout must pay for itself with removals. Spec §10 of docs/architecture.md, docs/design-tokens.md; tokens only; the control-height lint from #1398 now applies.

## Do
1. P4's field layout in the Settings form components.
2. `npm run size:ci` must pass with no limit changed. If it can't, stop and report the exact bytes and what you tried (step-0); don't raise anything.
3. No Chromium here: write e2e specs, regenerate baselines through the marker in web/e2e/README.md if screenshots change, and let CI run them.
