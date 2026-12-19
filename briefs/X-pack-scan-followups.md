# X-pack-scan-followups: two small follow-ups to the pack-switch scan

Runner brief, 2026-12-19. Slot 1. Opus. Store and tests only.

The pack-switch scan landed in #1566, #1569, #1573 and #1578. Reviews left two follow-ups.

1. **A generation that doesn't read as an integer** (`crates/store/src/pack_scan.rs`, `read` and `start_pack_scan`).
   - Today: `get_i64` reads any non-integer value as missing, `read` reports generation 0, and the next `start_pack_scan` that starts afresh takes `0 + 1 = 1`.
   - The risk: a walker still holding an earlier generation 1 (or 0) can then match the scan under way in `pack_scan_progress` or `finish_pack_scan`, and record progress for torrents it never read.
   - Goal: after an unreadable generation, the next scan takes a generation that no earlier walker can hold, and an old walker's progress and finish are refused.
   - **Step 0:** propose the mechanism in one message before you build. For example: a scan with an unreadable generation is restarted under a fresh generation in the same transaction, chosen so it can't equal any value the store handed out before. Say why your choice can't collide, and what a walker sees.
   - Tests: an unreadable generation (text, real, blob) restarts the scan from the first torrent; an old walker's `pack_scan_progress` returns false and records no progress; its `finish_pack_scan` returns false.
2. **Property tests with older rule versions.** The pack-scan tests drive an engine on current rule versions. Add property tests where the engine applies older versions of the strengthening rules (for example MW-2 at version 1 and FK-2 at version 1). Check that a switch and its scan put aside exactly what the engine at that version would hold, and that switching back releases it. Follow the existing proptest pattern in `crates/store/tests/` (for example `unverified_props.rs`). Keep case counts CI-friendly.

- **Branch:** `slice/X-pack-scan-followups`. **PR title:** `X-pack-scan-followups: pack-scan generation and older-version tests`.
- **Owns:**
  - `crates/store/src/pack_scan.rs`
  - a new `crates/store/tests/pack_scan_props.rs` (or the store's existing pack-scan test module)
  - `docs/decisions/2026-12-19-X-pack-scan-followups.md`
  Ask the runner before editing anything else. If the pipeline's walker (`crates/pipeline/src/change_scan/`) needs a change for item 1, ask first.
- **Before pushing:** the CLAUDE.md Rust checks; `cargo test -p lodestar-store -p lodestar-pipeline`.
- Follow `.claude/skills/steward/SKILL.md`. Send `ready <PR> <head sha>` after ci-ok.
