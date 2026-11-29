# X-stop-clean-on-save-fail (runner brief, 2026-11-29; for a Duet-owned slot)

- **Slice:** X-stop-clean-on-save-fail. Opus, core (shutdown and start-up repair).
- **Branch:** `slice/X-stop-clean-on-save-fail` from current `main`.
- **PR title (exact):** `X-stop-clean-on-save-fail: A stop whose saves fail is recorded as unclean`
- **Drive the PR with** `.claude/skills/steward/SKILL.md`. **Ready signal:** a PR comment whose first line is `ready <full sha>`. Only the runner merges.

## What X-test-vm found (offline drills, 2026-11-29, reproduced on a current nightly)
- A stop on a full disk logs `app.hot_save_failed`, `pipeline.queue_save_failed`, `pipeline.store_write_failed` and `dht.restart_persist_failed`, then `app.stopped_cleanly` with clean=true and exit 0.
- `Handles::shutdown` (`crates/lodestar/src/services.rs`, near line 1082) logs `save_hot` and the other save errors and returns `Ok(())`, so `clean = stopped.is_ok() && served.is_ok()` (near line 935) stays true. The next start trusts the marker and skips the unclean-stop repair (near line 198).

## The fix
- Any failed save during shutdown makes the stop unclean: the marker records clean=false and the reason, so the next start runs the repair.
- Keep stopping: a failed save never hangs or aborts the stop.
- Decide at step 0 whether the exit code changes too. The runner's default: keep exit 0 for a stop the user asked for, and log `app.stopped_cleanly` with clean=false. Say if a service manager or the update supervisor reads the code.

## Tests
- A save that fails at shutdown, for example through an injected error or a read-only data folder in a temp dir, gives clean=false, and the next start runs the repair.
- A normal stop stays clean.
- No fixed sleeps: condition waits with deadlines of at least 10 s.

## Rules
- **Owns:** `crates/lodestar/src/services.rs` (shutdown and the clean marker only), its tests, and `docs/decisions/*-X-stop-clean-on-save-fail.md`. Ask before touching `crates/pipeline` or `crates/store`.
- **Step 0 first:** confirm the reading and your answer on the exit code. Then wait for the runner's go.
