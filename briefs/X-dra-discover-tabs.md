# X-dra-discover-tabs (builder brief, 2026-12-11)

**Slice:** X-dra-discover-tabs (read its runner/slices.yaml entry on main). Track U polish, web. Fresh Opus review.
**Branch:** `slice/X-dra-discover-tabs` from current `main`.
**PR title (exact):** `X-dra-discover-tabs: Design review: DR-a-17 fix (polish, Discover tabs)`
**Owns:** `web/src/lib/features/discover/**`, `docs/decisions/2026-12-11-X-dra-discover-tabs.md`, its own e2e spec.

## Source
Finding DR-a-17 in docs/review/v1/early/findings.md (from #1330), the §10 UI plan in docs/architecture.md, docs/design-tokens.md, runner/standards.md. Tokens only; the control-height lint applies.

## Do
1. Fix DR-a-17 as the finding describes, keyboard and screen-reader behaviour included (tabs pattern per the existing primitives).
2. `npm run size:ci` must pass with no limit changed; if it can't, stop and report exact bytes (step 0).
3. No Chromium here: write an e2e spec that fails without the fix, regenerate baselines through the marker in web/e2e/README.md only if screenshots legitimately change, and let CI run them.
