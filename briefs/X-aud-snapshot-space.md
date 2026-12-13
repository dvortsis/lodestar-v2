# X-aud-snapshot-space (builder brief, 2026-12-13)

**Slice:** X-aud-snapshot-space (read its `runner/slices.yaml` entry on main and audit finding F-018 via `docs/decisions/2026-12-12-runner-records-r50.md`). Core (store, on-disk), Opus worker. Fresh Opus review.
**Branch:** `slice/X-aud-snapshot-space` from current `main`.
**PR title (exact):** `X-aud-snapshot-space: A pre-migration snapshot checks free space first, and old snapshots are capped`
**Owns:** as the slices.yaml entry, narrowed at step 0 to the snapshot code in `crates/store/src/**`, `crates/lodestar/src/update/engine.rs` (only to share its free-space check), `docs/decisions/2026-12-13-X-aud-snapshot-space.md`, and tests beside them. The slice already has its entry in `runner/slices.yaml`: don't add one. Stop and ask for anything else (for example a new log event or a user-guide line).

## Problem
Before a schema migration the store takes a snapshot of the data folder without checking free space, so a migration on a nearly full disk can fill it; and snapshots pile up with no cap.

## Do
1. Step 0: find where the pre-migration snapshot is taken and where the updater checks free space (reuse that check; don't write a second one). Find how snapshots are named and which one rollback to the current version needs (the updater's rollback and `docs/architecture.md` §8).
2. Before the snapshot: if free space on the volume is less than the snapshot's size plus a margin, refuse to open the store with a clear error that names the needed and the free space, rather than fill the disk. Choose the margin and record it.
3. Cap the number of snapshots kept (choose the number, record it in the decisions file as a runner-call to flag, §2.26); remove only the oldest beyond the cap, never the one the current version needs for rollback, and never anything that isn't a snapshot Lodestar made (match the exact naming).
4. Tests: refusal on too little space (injected free-space reading), the cap removing only the oldest of Lodestar's own snapshots, the rollback snapshot always kept, an unrelated folder never touched. Wait with deadlines, no fixed sleeps.
5. Rust set: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test` for the touched crates (`-p`), with CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_TARGET_DIR=/home/user/cargo-target. The disk is shared: don't build release.
6. Run `/security-review`-style care: this code deletes files. Say in the report exactly what the deletion matches.
