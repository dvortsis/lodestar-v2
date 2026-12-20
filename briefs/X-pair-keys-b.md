# X-pair-keys-b: snapshots keep only the pair records they need

Runner brief, 2026-12-20Z. Follows X-pair-keys (#1587), which stores the hybrid pair records in a keyed format (V26). This slice brings the snapshot files beside the store (hourly snapshots and `.pre-vN.db` migration snapshots, V19 to V25) in line, at the snapshot purge pass. The runner sends the scope by message.

## Rules
- Read `CLAUDE.md`, `runner/standards.md`, `.claude/skills/steward/SKILL.md` and `docs/decisions/2026-12-19-X-pair-keys.md`.
- Step 0 first: send the runner your plan and wait for approval.
- Neutral public text: commits, PR body, decisions file and test names describe the feature only. PR title: `X-pair-keys-b: Snapshots keep only the pair records they need`. Every push waits for the runner's hygiene review.
- Branch `slice/X-pair-keys-b` from main only after X-sec-S8-39 has merged (both change the snapshot purge pass); the runner says when.

## Owns (refine at step 0)
- `crates/store/src/snapshots.rs` (the snapshot purge pass), `crates/store/src/pairs.rs`, their tests, `docs/decisions/*-X-pair-keys-b.md`.

## Done when
- Every snapshot the purge pass covers holds the pair records the rules in the private scope allow, and no other, with `secure_delete` on; a rollback to each schema keeps the same hold reach as before this slice.
- `cargo fmt --check`, workspace clippy `-D warnings`, `cargo test -p lodestar-store` and the binary's rollback tests green. Fresh Opus review and a security pass.
