# X-dra-companions-nav (builder brief, 2026-12-11)

**Slice:** X-dra-companions-nav (read its runner/slices.yaml entry on main). Track U polish, web. Fresh Opus review.
**Branch:** `slice/X-dra-companions-nav` from current `main`.
**PR title (exact):** `X-dra-companions-nav: Design review: DR-a-22 fix (polish, Companions in the Settings navigation)`
**Owns:** `web/src/lib/features/settings/shell/screens.ts`, `web/src/lib/features/settings/shell/SettingsShell.svelte`, `docs/decisions/2026-12-11-X-dra-companions-nav.md`, its own e2e spec. Refine at step 0 (for example the overview's "Not available here" list lives elsewhere): a small touch is fine if you name it; stop and ask for more.

## Source
DR-a-22 in docs/review/v1/early/findings.md (row 51; and I18 at row 80): Companions stays in the Settings navigation while its API answers 503 and the screen only says companions are switched off. §10.10.2: screens that can't act are hidden. Fix: hide the entry, or show it under the overview's "Not available here" with the reason — pick the one §10.10.2 and the existing overview already support, and say why. Mind #1404/#1408 (settings form) and X-settings-find (the find index must not offer a hidden screen, or must explain it).

## Do
1. Fix DR-a-22; navigation, Settings find and direct links to /settings/companions behave consistently (a direct link still shows the screen's explanation, not a 404).
2. `npm run size:ci` with no limit changed; else stop with exact bytes.
3. No Chromium here: write an e2e spec that fails on main; baselines through the marker only if they legitimately change.
