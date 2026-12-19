# X-core-gate-progress-ui: show the core re-judge's progress in Insights

When a filter change makes the core hold more, the store serves only the torrents the core re-judge has judged (the core gate). The API already reports this as an Insights exception of kind `filter_core_gate`, with `core_gate: {phase, after, max_id, stalled_since?, failed_attempts?}` (`crates/api/src/dto/insights.rs`, `CoreGateProgress`). The web UI shows it today only as a kind it doesn't know (generically). This slice renders it.

- **Branch:** `slice/X-core-gate-progress-ui` from the latest `main`. PR title `X-core-gate-progress-ui: Show the core re-judge's progress in Insights`.
- **Model:** web work per CLAUDE.md delegation policy; the session builds it and a fresh Opus reviewer reviews it.
- **What to show** (Insights overview exceptions, beside `filter_stand_ins_rejudged`):
  - Plain words: filtering is checking stored torrents again after a change to the rules; until it's done, search and browse show only the torrents already checked. No action needed.
  - Progress: phase 1 ("checking the likeliest first") or phase 2 ("checking every torrent", with a percentage from `after / max_id`, floored, never 100 % before it ends).
  - Stalled (`stalled_since` set): severity as sent, "stuck since <time>, <n> tries", and a pointer to Download diagnostics.
  - A "Learn more" link only if an existing help page fits; no new help page in this slice.
- **Rules:** words from `docs/ui-glossary.md` and the feature's `messages/en.json` (plus `zh.json`, following the file's existing pattern); tokens only, no hex; the §10 UI plan and `minimalist-visual-style`; numbers formatted with the existing helpers; screen-reader text for the progress.
- **Owns (the runner confirms at step 0):** `web/src/lib/features/insights/**` (the exception rendering, messages, tests), and `docs/decisions/<date>-X-core-gate-progress-ui.md`. No API or Rust change.
- **Gates:** `npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci` (no budget raise without a runner ruling), Playwright for any screen with an e2e spec; refresh `docs/user/images` shots only if a guide screen changes (it shouldn't).
- **Step 0:** reply with a plan: the component, the words (en), the tests, any budget effect, and the size. Write no code before the ruling.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.
