# X-crfix-settings-logging: Code review: LOGSET-01 (blocking) and LOGSET-02 fixes (settings and logging)

Runner brief, 2026-12-04. Opus. Slot 4. Two findings from the 2026-11-13 full code review, re-checked on main on 2026-12-04 (runner records r32, #1259). Neither is held, so the detail is below.

- **Branch:** `slice/X-crfix-settings-logging` from current main. **PR title:** `X-crfix-settings-logging: Code review: LOGSET-01 (blocking) and LOGSET-02 fixes (settings and logging)`.
- **Owns:** `crates/lodestar/src/settings/**`, `crates/lodestar/src/logging/**`, `crates/store/src/settings.rs`, `docs/decisions/*-X-crfix-settings-logging.md`. Don't edit `runner/slices.yaml` or `runner/dashboard.yaml` (#1259 carries the entry). Another slice is working in `crates/store/src/lib.rs` and `schema.rs`: stay out of those.
- **Spec:** architecture §15 and the settings and logging contracts (`docs/architecture.md` "the logs folder never goes over a total cap"), `runner/standards.md`.

## LOGSET-01 (blocking): saved settings with a cross-field check are dropped at every start
- **Where:** `crates/lodestar/src/settings/mod.rs` (`Entry::new` validates saved rows one at a time against `effective_map(&saved)`, only the rows read so far), `crates/store/src/settings.rs` (`ORDER BY key`), `crates/lodestar/src/settings/logging.rs` (`data`/`data_until`, `file_size_mib`/`file_total_mib`).
- **What:** a save checks the whole patch on the section it makes (`plan`). The load at start validates each saved row alone, in key order, against base plus the rows read so far. A field whose check depends on a field that sorts after it is judged against that field's default and skipped as `invalid` (`settings.saved_ignored`). The row stays in the database, so this happens at every start.
- **Example:** data "Hashes, until I turn it off" (`{"data":"hashes","data_until":-1}`) is accepted and applied live, then loads as Private after any restart. `file_size_mib = 512, file_total_mib = 1024` loads as 16 / 1024.
- **Fix:** at load, first collect every row that passes its type and range check into one map, then run each field's `check` on the complete section (as `plan` does), and drop only the fields that still fail. Add a reload test for every section with a cross-field check: save the pair, load a second `Registry` over the same store, compare. Look for other cross-field checks beyond logging and cover them the same way.

## LOGSET-02 (important): the logs folder can exceed its total cap by up to one file's size
- **Where:** `crates/lodestar/src/logging/file.rs` (`prune`, the write-time check, when `prune` runs).
- **What:** `prune` trims rotated files until `current + rotated <= total`, but runs only when the current file is nearly empty. The current file then grows to `file_size_mib` with no further pruning. With total 16 and size 16, the folder can hold 23–30 MiB against a 16 MiB cap.
- **Fix:** in `prune`, reserve the current file's limit: trim while `rotated + max(current, cfg.size) > cfg.total`, so `total == size` keeps no rotated file. Test the folder size at its worst point, not only when `prune` runs.

## Step 0
Reply with your plan (the load change, which sections have cross-field checks, the tests, the size) and wait for the go.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. No fixed sleeps. Message the runner `ready <PR> <full sha>`; the runner merges.
