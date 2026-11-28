# X-wk12-rail-full (runner brief, 2026-11-28; runner slot)

- **Slice:** X-wk12-rail-full. Opus, core: the store's on-disk invariant and the privacy gates.
- **Branch:** `slice/X-wk12-rail-full` from current `main`. WK-12 (#1190) merged at 8d1394a4.
- **PR title (exact):** `X-wk12-rail-full: Every remote row names its worker, on every write and promotion path`
- **Drive the PR with** `.claude/skills/steward/SKILL.md`. Only the runner merges.

## Goal
Finish the rail WK-12 started. After V17, no path writes a `REMOTE_UNVERIFIED` row without the remote worker that wrote it. That's what lets purge-by-worker reach every such row, and lets one pass of `Store::purge_unattributed_remote_step` stay complete. WK-13's purge UI waits for this slice.

## Read first
- `docs/decisions/2026-11-28-WK-12.md`, the sections "The rail under both purges", "Rail: partial until X-wk12-rail-full" and "For WK-13". They list the tests that fail under the full refusal.
- `crates/store/src/workers.rs` (`check_attributed`, `record`), `crates/store/src/lib.rs` (`Store::write`, the `TODO(X-wk12-rail-full)`), and `crates/store/src/unverified.rs` (`promote`, `promote_from`, `promote_unchecked`).
- Architecture §18.5 and the WK-9 privacy-gate decisions, for what the bit means: every gate treats the row as private until WK-13 re-verifies it, so it fails closed.

## What to build
1. **Refuse a remote row without its worker on every path:**
   - `Store::write`, whether or not `prepared_by` is empty: an empty `prepared_by` with any `REMOTE_UNVERIFIED` prepared row is refused;
   - import rows (`WriteBatch::torrents`, `Store::insert`): an import never carries `REMOTE_UNVERIFIED`, so refuse it there outright;
   - `Store::promote`.

   Every refusal happens before anything is written (`Error::Invalid`), as `check_attributed` does now. Remove each `TODO(X-wk12-rail-full)`.
2. **Move the tests that write such rows without a worker.** The list is in the WK-12 decisions file. Re-run the full refusal yourself to get the true list, including the `lodestar` crate, which WK-12 didn't run.
   - Where a test needs a remote row through the writer path, give it `prepared_by` with a real worker id (≥ 1).
   - Where a test needs a remote-flagged row only to exercise a privacy gate (export, Torznab, alerts feed, plugins and the like), set the bit with SQL after an ordinary write. Use a shared test helper per crate rather than copies, and name it plainly, for example `mark_remote_unverified`.
   - **Every privacy-gate assertion stays exactly as strong.** A test that checked a remote row is hidden must still check that.
3. **Tests for the rail itself,** in `crates/store/tests/workers.rs`: each path above is refused with nothing written, and the attributed path still works.

## Step 0
Before building, send the runner (send_message to `session_01EYhgh4JX3AmHzKXPjYCoUg`):
- the true list of failing tests under the full refusal, by crate and file;
- the helper you'll use per crate;
- an estimate of the changed lines.

If it's over about 1,500 lines, propose a split. One way: (a) the helpers and test moves, with the rail still partial; (b) the refusal.

## Owns
- `crates/store/src/{lib.rs,unverified.rs,workers.rs}`, for the rail only;
- `crates/store/tests/workers.rs`;
- the test files in the failing list, each only for moving its remote rows to `prepared_by` or the helper, plus each crate's shared test helper;
- `docs/decisions/*-X-wk12-rail-full.md`.

Ask the runner before touching any production code beyond the rail.

## Checks
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test` for every crate you touch, plus `lodestar-store` and the `lodestar` crate.
- No fixed sleeps, and never skip a test.
- Night rule: no CPU load tests 06:00Z–15:00Z.
- A fresh self-review before the PR, plus `/security-review`: this is a privacy invariant.
