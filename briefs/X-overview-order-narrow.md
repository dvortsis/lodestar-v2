# X-overview-order-narrow (builder brief, 2026-12-11)

**Slice:** X-overview-order-narrow, a new follow-up from #1404's review. Web. Fresh Opus review.
**Branch:** `slice/X-overview-order-narrow` from current `main`.
**PR title (exact):** `X-overview-order-narrow: Below 1024 px, Settings opens with search, Needs attention and Start here`
**Owns:** `web/src/lib/features/settings/overview/**`, `web/src/lib/features/settings/shell/SettingsShell.svelte`, `docs/decisions/2026-12-11-X-overview-order-narrow.md`, its own e2e spec, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Source
§10.10 of docs/architecture.md (~l.676): below 1024 px, `/settings` shows search, Needs attention and Start here before the screen list. UI review I12 (docs/review/2026-11-13-ui-ux/). docs/decisions/2026-11-22-X-settings-find.md:21 pointed this at X-field-layout; this slice supersedes that pointer (say so). Read #1404's and #1408's decisions files.

## Do
1. The order below 1024 px as specified, DOM order matching visual order (no CSS reordering that breaks reading/tab order), keyboard and screen-reader checked.
2. `npm run size:ci` with no limit changed. Settings first views are tight: if it can't fit, stop at step 0 with exact bytes per entry and the cheapest variant you measured.
3. No Chromium here: an e2e spec that fails on main; baselines through the marker only if they legitimately change.
