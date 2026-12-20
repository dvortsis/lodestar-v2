# X-core-gate-stuck-copy

Runner brief, 2026-12-20T00:58Z. Web only. Small slice.

## Goal
On the Insights overview, the core re-judge's exception ("filter_core_gate") ends with "No action needed." even when it is stuck. In that case the same card tells the user to use Copy diagnostics and report the problem. Make the screen agree with the digest (#1591, X-digest-core-gate-line), which drops "No action needed." when stuck.

## Owns
- `web/src/lib/features/insights/overview/Exceptions.svelte`
- the `insights_overview_exc_filter_core_gate_*` and `insights_overview_exc_core_gate_*` keys in `web/src/lib/features/insights/messages/en.json`, plus one new key
- that feature's unit tests and its Insights e2e spec
- `docs/decisions/2026-12-20-X-core-gate-stuck-copy.md`, with a heading naming the PR

Don't touch `crates/`.

## What to build
1. Take "No action needed." out of `_filter_core_gate_1` and `_2`, and add a key `insights_overview_exc_core_gate_no_action` ("No action needed."). Render it only when `e.core_gate?.stalled_since == null`. The visible text in the not-stuck case stays word-for-word what it is today.
2. Phase 2 with `progress` null shows the phase-1 sentence, as the digest does. Today it would print a percent from null.
3. Tests:
   - unit: phase 1, phase 2 with a percent, phase 2 with null progress, stuck (no "No action needed.", report line shown);
   - e2e: one stuck case over the mock fixtures, if the spec already has a core-gate fixture. If it doesn't, add a fixture state.
4. Run `npm run check`, `npx vitest run`, `npm run build` and `npm run size:ci`. If a size limit goes over, raise it under §2.26: measured + 64 B, rounded up to 64 B. List each raise in the PR.

## Process
Step 0: reply with your plan in a few lines; I'll approve it. Branch `slice/X-core-gate-stuck-copy` from main, PR titled `X-core-gate-stuck-copy: <title>`. Follow `.claude/skills/steward/SKILL.md` and send `ready <n> <sha>` when ci-ok is green.
