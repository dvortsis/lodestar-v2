# X-aud-disk-free (builder brief, 2026-12-12)

**Slice:** X-aud-disk-free (read its `runner/slices.yaml` entry on main and audit finding F-019 via `docs/decisions/2026-12-12-runner-records-r50.md`). Core, Opus worker. Fresh Opus review.
**Branch:** `slice/X-aud-disk-free` from current `main`.
**PR title (exact):** `X-aud-disk-free: Insights shows real free disk space, so "days until full" has a value`
**Owns:** as the slices.yaml entry (`crates/lodestar/src/ops.rs`, `crates/api/src/insights/stages.rs`, `crates/lodestar/src/system/info.rs`, `docs/decisions/2026-12-12-X-aud-disk-free.md`), plus the tests beside them. A small touch outside (a DTO doc comment, the metric's doc in `docs/metrics.md` if it claims None) is fine if you name it; stop and ask for more. The slice already has its entry in `runner/slices.yaml`: don't add one.

## Problem
`disk_free_bytes` is hard-coded `None` in `ops.rs` and `insights/stages.rs`, while `system/info.rs` already reads free space for the data folder. So Insights never shows "days until full". Wire the existing reading in; measure the volume that holds the data folder (the store's path), on Linux and Windows.

## Do
1. Step 0: find every place `disk_free_bytes` is produced or read (API DTO, openapi, web), and how `system/info.rs` reads free space (blocking call? cache?). Don't add a blocking filesystem call on a hot request path without caching or a blocking-task wrapper; follow what info.rs does.
2. Wire it in; when the read fails, keep `None` (and say so in a log at debug, not an error).
3. Tests: a unit test that the value is now `Some` for a real temp folder, and that a read failure gives `None`; any existing test asserting `None` updated with a reason.
4. Rust set: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test` for the touched crates (`-p`), with CARGO_TARGET_DIR=/home/user/cargo-target. Mind the disk (about 24 GB free; it's shared): don't build release.
