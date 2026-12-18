# G-import-50M: the 50M import gate on the owner's data (testerbox)

Runner brief, 2026-12-18. Opus, gate. Slot 2. Two or more PRs: the run sheet first (with the restore of the third source, if step 0 splits it), then the results.

## Why
G-import-10M passed (`docs/decisions/2026-12-17-G-import-10M-r3c-results.md`) and G-rebuild-10M passed (`docs/decisions/2026-12-18-G-rebuild-10M-results.md`). G-import-50M is build-plan I5: its measured numbers go to the owner for approval before the full library is imported anywhere else (`docs/owner-decisions.md` §2.25; `ext:owner-50m-approval`). The approval names which SB-6 fields were populated (build-plan, "The 50M approval names the populated feature set").

## How testerbox is reached
Another Claude session runs at testerbox's own console. Only the owner's devices can message it. The runner posts each run as an entry in runner-state `inbox/testerbox.md`, naming your run sheet, and relays testerbox's report back to you. Testerbox's role and rules: `docs/owner-decisions.md` §2.114–§2.119.

## The corpus (testerbox's read-only inventory, 2026-12-18)
The owner allows all three dumps on testerbox for any test, alone or together.
- **Source A, a Bitmagnet backup of 2026-01-29.** One plain-text `pg_dump` SQL file inside a zip (23.5 GB zipped, about 104 GB unpacked). Dumped from PostgreSQL 14.20, `client_encoding` `SQL_ASCII`, data as `INSERT … VALUES` (1,000 rows a statement), and it opens with a `\restrict` line (psql must know that meta-command). Rows: `torrents` 45,627,931; `torrent_files` 281,633,601; `torrent_contents` 46,653,948; `torrents_torrent_sources` 67,447,213. No `torrent_pieces` rows. `created_at` runs from 2024-02-20 to 2026-01-29. It isn't restored yet.
- **Source B, a Bitmagnet PostgreSQL 16 data folder** (file dates 2025-10), served as `bitmagnet-restore` (`--network none`, socket volume, read-only role `bitmagnet_reader`). 12,403,806 torrents, 28,617,823 torrent_files. It's the input the 1M, 10M and rebuild pilots used.
- **Source C, a magnetico SQLite database** (file format 4, written by SQLite 3.31.1), unpacked to a read-only, root-only copy on the SSD (about 108 GB). 29,015,903 torrents and 1,075,886,411 files, plus an FTS index.
- **Overlap by info hash:** A ∩ C 27,843,041; A ∩ B 12,340,986; B ∩ C 11,617,287; all three 11,608,479. **Union 46,854,805**; A holds 97.38 % of it. Outside A: 1,164,054 in C only, 54,012 in B only, and 8,808 in B and C but not A.
- **Machine:** 4 cores (i5-7400), 15 GiB RAM, a SATA SSD (436 MB/s write, 540 MB/s read), Ubuntu 26.04, Docker CE, about 623 GiB free. SATA is accepted as a measuring condition (r61, §2.26): a fail on a disk-bound row comes to the runner as "fail on SATA".

## Rulings carried from 1M and 10M (keep them)
- **Never as root:** every `lodestar` command runs as `lodestar-pilot` through `setpriv`, inside the driver's own network and mount namespaces. A failed preflight check is a stop, and no permission is loosened to get past one.
- The per-file bench-key check, the bench loop pause with its resume timer, and offline only (no crawl, VPN or DHT).
- **Reports:** counts, times and sizes only. Never a torrent name, info hash, file path, raw log, database or binary.
- **The originals stay read-only.** A gap in a run is a stop; never stitch runs.
- Removal by job with #1509's calibrated `shown_sample`.

## Do
1. **Step 0, before writing:** send the runner an outline covering:
   - **Restoring A.** A second PostgreSQL 16 container beside `bitmagnet-restore`, from `docs/operations/imports/bitmagnet-restore/` (`restore.sh` handles plain SQL and SQL_ASCII). Check the `\restrict` support of the psql it uses, the time and disk it needs (B's 12.4M rows take 36.7 GB, so A may need 140 GB or more), its role and pg_hba lock, and whether it's part of the run or a separate entry first.
   - **The order and the merge.** The runner's starting point: A first, then C, then B, each by the importer's own path, with duplicates merged by the store.
     - Measure each leg on its own: new, merged, skipped, rate.
     - What does merging C's file lists into 27.8M existing torrents cost? C averages about 37 files a torrent.
   - **Disk.** Lodestar's data at about 47M (size it from 10M's bytes per torrent, file index included), its backup and a restore copy, beside A's restore and C's copy, with margin over the stop floor. If it doesn't fit, say what to drop (for example, C's unpacked copy after its leg, re-unpacked if needed).
   - **Time.** From 10M's rates, the write, drain and measure phases. Set an enforced limit and say why; splitting the run into legs with a checkpoint between them is fine, but never stitch numbers across a restart unless the sheet measures the restart.
   - **The measures**, as at 10M (§0.6, §1.6), at about 47M:
     - write time plus drain, end to end, against 2,000/s;
     - bytes per torrent, split, with the index's share against 560 B and the file-list mix;
     - backup size and time, and restore to searchable;
     - RSS (idle at least 10 min after the drain, during the drain, under query load; anon and file-backed) against the 1 GB line, read as anon plus shmem (the G-rebuild-10M ruling), with file-backed reported beside it;
     - search p50 and p95 at 1 and 4 clients, cold and warm, keyword, field and file, against the 50M targets in owner-decisions §1.6;
     - cold start;
     - removal by job.
   - **Fields:** which SB-6 fields are populated and which are empty, for the approval.
   - **Not in scope:** a rebuild at 50M (X-rebuild-scale projects it). Say if you think the approval needs one.
   - **Reuse:** how you reuse the 10M scripts (`pilots/10m/pilot10m.py`, `diag10m.py`) by import or a thin wrapper.
2. **PR 1: the run sheet,** `docs/operations/imports/pilots/50m/README.md` plus scripts with tests the reviewer can run. Each step gets its command, expected output, stop rule, a numbers-only report template and an enforced time limit. Read first:
   - the 10M README (all of it, with the R3, R3b and R3c results) and the rebuild-10m README's results;
   - build-plan §0.6, §1.6 and the SB-6 population contract;
   - owner-decisions §1.6 and §2.25;
   - architecture §3.
3. **PR 2: the results,** after testerbox's report reaches you. `results/*.json` and a results section: what meets §0.6 and §1.6 and what doesn't, what drives any miss, and the populated fields. The pass or fail call is the runner's; the numbers go to the owner.
4. **Findings:** a bug in the import or search path gets a minimal fix only with the runner's OK; otherwise report it with a repro.

## Own
`docs/operations/imports/pilots/50m/**`, `docs/decisions/*-G-import-50M*.md`, and, if step 0 shows it's needed, `docs/operations/imports/bitmagnet-restore/**` for restoring source A (say so at step 0). Any other file needs a runner grant. The runner adds the `runner/slices.yaml` and dashboard entries.

## Process
- **Branch:** `slice/G-import-50M`; later PRs use `slice/G-import-50M-<part>`.
- **PR titles:** `G-import-50M: <title>`.
- **Rules:** follow `.claude/skills/steward/SKILL.md`; the bar is `runner/standards.md`. Run the scripts' tests. A fresh Opus reviewer follows.
- **Messages:** send the runner `ready <PR> <full sha>` by the Claude Code Remote MCP `send_message` tool to session_01EYhgh4JX3AmHzKXPjYCoUg.
- **Pushes:** one per round, and never merge.
- **Text:** UTC with Z only; no addresses, host paths beyond those above, or model ids; no 12-digit numbers (write large byte counts in GB or GiB).
