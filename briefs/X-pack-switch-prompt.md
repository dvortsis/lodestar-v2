# X-pack-switch-prompt: more filter changes take effect at the change

Runner brief, 2026-12-18. Opus, core (filter, store, api). Slot 3, following #1555 (X-sec-S4-07-10-12-13) in the same session.

#1555 made your rule changes take effect on stored torrents at the change. This slice carries the same behaviour to the remaining filter changes. The detail and scope come from the runner by message.

- **Branch:** `slice/X-pack-switch-prompt`. **PR title:** `X-pack-switch-prompt: <title>`.
- **Owns** (confirm or narrow at step 0):
  - `crates/store/src/rules.rs` and `crates/store/src/list_pending.rs`;
  - the filter-change handlers in `crates/api/src/filters.rs`;
  - `crates/pipeline/src/writer.rs`, for the pending sweep only;
  - `Store::serves` in `crates/store/src/lib.rs`;
  - tests;
  - `docs/decisions/*-X-pack-switch-prompt.md`.
  Ask the runner before editing anything else.
- **Overlap:** #1559 (slot 1) touches `commit_one` and `upgrade_*` in `crates/store/src/lib.rs`, and `crates/store/src/unverified.rs`. Whichever merges second resolves any conflict.
- **Step 0:** send the runner your plan, the cost of each change at 10M and 50M, and a size estimate. Split if over ~1,500 lines.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, tests for every crate touched, no fixed sleeps. Track Q public-text rules apply.
- **Process:** follow `.claude/skills/steward/SKILL.md`. Send `ready-local` with the full hygiene packet before the first push. The runner merges.
