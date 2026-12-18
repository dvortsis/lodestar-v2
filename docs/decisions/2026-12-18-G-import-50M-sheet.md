# G-import-50M decisions: the run sheet

The run sheet for the 50M import gate (`docs/operations/imports/pilots/50m/README.md`). The runner made calls 1 to 6 at step 0 (2026-12-18), under `docs/owner-decisions.md` §2.19, and §2.26 for 4 and 5. Each is flagged to the owner, who can veto it.

## Calls (runner, step 0)
1. **The import order is C (magnetico), then A (the Bitmagnet backup), then B (the Bitmagnet data folder), and the full library (I6) uses the same order.**
   - **Why:** a stored torrent that a later job meets again is merged. It gains the source bit and the job's membership only; its file list isn't replaced, and nothing upgrades a partial one until CR-3 (`crates/store/src/import.rs`, `commit_torrent` and `merge`).
   - **The effect:** C's complete info-dict file lists, for all 29.0M of its torrents, are kept. With A first, the 27.8M torrents A and C share would keep A's lists instead.
2. **C is read through a read-only ACL on testerbox's unpacked copy:** `x` for `lodestar-pilot` on the folders down to it, and `r` on the file. Nothing else is granted, and clean-up removes the entries. The original zip is untouched.
   - **Preflight checks** that the copy isn't in WAL mode and has no `-wal` or `-journal` file, and that the pilot user can read it, but can't write it, write its folder or list its folder. Any failure is a stop.
3. **Two runner entries, each pausing the bench loop only while it runs:**
   - restoring A into a second PostgreSQL 16 container (`bitmagnet-restore-a`), limit 48 h;
   - the measured run, as one entry with three legs, limit 40 h, with a stop point before each leg's write and drain that keeps the finished legs in the report.
4. **Disk:** at least 380 GiB free at the measured run's start, and a stop below 75 GiB. When space runs short, the restore copy and its backup go first (the driver deletes them right after the restore is measured), then leg B.
5. **The §1.6 lines are applied unchanged,** labelled "10M/NVMe lines, measured at ~46.9M on SATA". No 50M targets are invented. RSS is read as anon plus shmem against the 1 GB line, with file-backed beside it (as the G-rebuild-10M results ruled).
6. **The rebuild at 50M is projected, not measured** (X-rebuild-scale), and the approval text says so. Serving during a rebuild stays with X-rebuild-cpu-share.

## Calls after the self-review (runner, 2026-12-18)
7. **The end-to-end rate held against the 2,000/s line is stored (new) torrents a second,** write plus drain, with records read a second beside it. At 10M the two were equal; here about 40.2M of the 87.0M records read are merges, which would inflate a read-based rate.
8. **Merged rows' `source` in the index was stale:** `merge` set the source bit without a `reindex_log` entry, and the indexer reads `torrents.sources` only when it indexes a row. The sandbox rehearsal showed it (0 of 50 merged rows found by the second source, 50 of 50 of the control). The runner had it fixed before entry 2, in its own slice (X-import-merge-reindex). The driver keeps `merged_source`, which shows the fix working on the real data.

## Also recorded
- **No Bitmagnet migrations are fetched.** If A's dump is data-only and testerbox has no v0.10.0 `migrations` folder, entry 1 stops at its dump check and testerbox reports back.
- **No 12-digit numbers in reports.** The driver moves any number of 12 digits or more to a `<key>_gib` twin in GiB; only byte counts get that large here.
- **The disk's low point is sampled every 5 s** through the run, besides the stop checks, which now also run after each drain and at the restore's peak. A sample under 75 GiB also stops the run (runner's review): it signals the driver's and the pilot user's processes, and the report names the step.
- **The image build is the only network use** besides `git fetch` (runner): it fetches its pinned base images and packages. Every `docker run` and `docker create` says `--pull never`.
- **Entry 2 runs only after X-import-merge-reindex is merged,** from a binary built on a main that contains it; step 3 checks, and the driver records its commit.
- **The `test_diag10m` failure seen once while writing the sheet** (`test_the_driver_stops_inside_the_runs_2_5_hours`) didn't recur in 350 runs, with and without CPU load, and no state leaks between those tests were found. It's reported, not changed.
- **The binary is main at the sheet's commit.** It includes #1519, which R3c's binary lacked; the runner said the next measured run includes it.
- **The rehearsal's limits:** it ran on synthetic sources in a cloud sandbox to check the procedure, not to measure it (README, "Rehearsal").
