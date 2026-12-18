# X-crfix-store-import: verified metadata upgrades imported rows; interrupted import jobs are marked at start

Runner brief, 2026-12-18. Opus, core (store, importer CLI). Slot 1. Fixes code-review findings IMP-01 and IMP-03 (`docs/security/v1/3-sources.md` lists both as open under their own ids). Neither is held, so you may describe both in public text.

## IMP-01: a verified info dict never upgrades a complete-but-unverified import
An import whose file rows add up to `total_size` is stored `reported_complete` + `unverified`, flagged `IMPORTED` but not `FILES_PARTIAL`. A later verified info dict for that hash (a `.torrent` upload, the watch folder, a torrent-cache file, a crawler fetch) reaches `commit_one` (crates/store/src/lib.rs), finds the row and calls `upgrade_partial`, which returns at once unless `FILES_PARTIAL` is set. So the verified name, files, piece data and v2 hash are dropped and the row stays `unverified` for good. At 10M–50M imported rows, most of the corpus can never become verified.
- **Fix:** when the commit is verified and the stored row's quality is not `verified`, apply the same upgrade `upgrade_partial` does, keeping sticky-private and every other merge rule from `docs/decisions/2026-10-30-IMP-1.md`.
- **Keep:** content-safety judging and the search reindex of the upgraded row on the same path as a partial upgrade. A verified upgrade must be judged as a new name and file list; a judgment of the imported text must not carry over.
- **Tests:** a store test for each delivery path that reaches `commit_one`, covering upload, watch folder and crawler fetch, or one store-level test plus one end-to-end test if they share the path. Also cover: sticky-private is kept; an already-verified row is left alone; a partial row still upgrades as it does today.
- **Out of scope:** whether the crawler should re-fetch metadata for imported-unverified hashes it already knows. If you find it doesn't, say so in step 0 and the runner decides on a follow-up.

## IMP-03: `Store::interrupt_import_jobs` has no caller
The restart rule in IMP-1's state model, and IMP-4's reliance on it, are not wired up. A job whose process died stays `control = running` / `phase = reading` with no driver; `resume` then skips `resume_import_job`, so its free-space check and revalidation are skipped too, and `Reason::Interrupted` is never written.
- **Fix:** call `interrupt_import_jobs` when the server opens the store, and in the CLI import verbs that write (`start`, `resume`, `pause`, `cancel`, `remove`) after they take the exclusive open, before they act. Then `resume` always goes through revalidation, and `status` reports the job as interrupted with its reason.
- **Check first:** whether any in-server import path (the online import, if it's on main) can hold a live driver while the server opens the store. Interrupting a job that has a live driver would be wrong. Report what you find in step 0.
- **Tests:** a killed job (left `running`) is interrupted at the next server start and at the next CLI verb; `resume` then revalidates (free-space check runs); `status` shows the interrupted reason.

## Slice
- **Branch:** `slice/X-crfix-store-import`. **PR title:** `X-crfix-store-import: <title>`.
- **Owns:**
  - `crates/store/src/lib.rs`: `commit_one`, `upgrade_partial` and their helpers only;
  - `crates/store/src/import.rs`;
  - `crates/lodestar/src/cli/import.rs`;
  - the single call site where the server opens the store (name it in step 0);
  - store and importer tests;
  - `docs/decisions/*-X-crfix-store-import.md`.
  Ask the runner before editing anything else.
- **Overlaps:** PR #1555 (slot 3) touches other functions in `crates/store/src/lib.rs`, and slot 2 (X-index-watermark-guard) touches `crates/store/src/reindex_prune.rs`. Whichever merges second resolves any conflict; bring `main` in only when needed.
- **Step 0:** send the runner:
  - your plan for both findings;
  - which delivery paths reach `commit_one` for an existing imported row;
  - the in-server import check above;
  - the cost of the extra quality read in `commit_one` on the crawler's hot path (it should be on a row already read; if not, say how much it costs);
  - a size estimate.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, tests for every crate touched, no fixed sleeps.
- **Process:** follow `.claude/skills/steward/SKILL.md`. Send `ready-local` before the first push, then `ready <PR> <full sha>`. The runner merges.
