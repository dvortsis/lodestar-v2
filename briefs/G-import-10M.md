# G-import-10M: the 10M import pilot on the owner's data (testerbox)

Runner brief, 2026-12-16. Opus, gate. Slot 4. Two PRs from one branch: first the run sheet, then the results.

## Why
G-import-1M passed on testerbox (#1508 run sheet, #1509 results; runner records r61, `docs/decisions/2026-12-16-runner-records-r61.md`). Every dependency of this gate is merged: G-import-1M, X-search-files-4, X-search-files-5 and SB-6. `ext:import-host` holds on testerbox (`docs/owner-decisions.md` §2.116). This stage is the steady-state import into a v6 index at 10M. The v5 → v6 rebuild is G-rebuild-10M's job, not this one's.

## How testerbox is reached
Another Claude session runs at testerbox's own console. Only the owner's devices can message it. The runner posts each run as an entry in runner-state `inbox/testerbox.md`, naming your run sheet, and relays testerbox's report back to you.

## What testerbox has (from its reports)
- **System:** Ubuntu 26.04 with Docker CE; 4 cores; 15 GiB of RAM.
- **Disk:** a SATA SSD, writing at 436 MB/s and reading at 540 MB/s, with about 750 GiB free. A SATA SSD is accepted as a measuring condition (r61, §2.26): a pass on SATA counts, and a fail on a row bound by disk speed comes to the runner as "fail on SATA".
- **Input B:** a Bitmagnet PostgreSQL 16 restore (`bitmagnet-restore`, `--network none`, socket volume, read-only role). It holds 12,403,806 torrents and 28,617,823 torrent_files, with torrent_pieces 0. 10M fits inside it.
- **Kept from 1M:**
  - `bitmagnet-restore`;
  - the pilot binary and image;
  - the `lodestar-pilot` system user.
  - Rebuild from main at a recorded commit if main's import or search path changed since c0e13a60. Say which you chose, and why.
- **Bench runner loop:** pause it before any build or heavy run (`/etc/lodestar-bench/paused`, then stop an idle `lodestar-bench-job` container), and resume it after. As at 1M, add a timer that resumes it if the pilot's session can't.

## Rulings carried from 1M (r61; keep them)
- **Never as root:** Lodestar never runs as root on testerbox. Every `lodestar` command runs as `lodestar-pilot` through `setpriv`, inside the driver's own network and mount namespaces. A failed preflight check is a stop, and no permission is loosened to get past one.
- **Per-file key check:** the preflight checks that the pilot user can open nothing under the bench key's folder.
- **Offline only:** no crawl, VPN or DHT.
- **Reports:** counts, times and sizes only. Never a torrent name, info hash, file path, raw log, database or binary.
- **The originals stay read-only.** A gap in a run is a stop. Never stitch runs.
- **Removal by job:** use #1509's calibrated `shown_sample`, and report `not_shown_before`. This confirms the 1M diagnosis: the Adult default hides rows from a `hash:` search.

## Do
1. **PR 1: the run sheet,** `docs/operations/imports/pilots/10m/README.md` plus scripts in that folder.
   - Reuse `pilots/1m/pilot.py` and `overlap.py` by import or a thin wrapper rather than copying, where that stays readable; say which. Scripts are plain shell, or Python run with `python3 -I`, with tests the reviewer can run.
   - **Read first:**
     - the 1M README, all of it, especially "For the 10M stage";
     - `docs/build-plan.md` §0.6 and §1.6;
     - `docs/owner-decisions.md` §1.6, for the 10M targets;
     - `docs/architecture.md` §3, for about 2.3 KB per torrent, and the RX-1 split;
     - the G-import-1M decisions files.
   - **The sheet's steps:** as at 1M, at 10M:
     1. Pause the bench loop.
     2. Preflight.
     3. Build, or reuse the 1M binary (decide which).
     4. Run on a fresh data directory with the server stopped: `lodestar backup`, then `lodestar import` from input B, to 10M by the importer's own limit.
     5. Include one SIGINT pause and resume.
     6. Start the server offline and let the index drain.
     7. Measure.
     8. Clean up and resume the loop.
   - **Measure the full §0.6 and §1.6 list:**
     - write time plus index drain, end to end, against 2,000/s;
     - bytes per torrent, split as at 1M, with the torrent index's share against its 560 B budget, and the file-list mix (share with no file list);
     - backup size and time, and restore-to-searchable time;
     - RSS at idle (measured at least 10 min after the drain), during the drain and under a short query load, each split into anonymous and file-backed, against the 1 GB steady-state line;
     - search p50 and p95 at 1 and 4 clients, a cold file search included, against the 10M targets;
     - cold start;
     - removal by job provenance.
   - **What the sheet holds:** each step's command, its expected output, a stop rule, a numbers-only report template, and an enforced time limit. Size the limit from 1M's rates; 1M ran inside 8 h. Keep it to 12 h unless you show why not.
   - **Disk check:** a preflight check that free space covers the 10M data directory, its backup and the restore copy, with margin. Size it from 1M's figures ×10 plus headroom.
   - **Input #2:** out of scope at 10M (runner). List it as such, and leave its read access to a later stage.
2. **PR 2: the results,** after testerbox's report reaches you. Add `results/*.json` and a results section: tables, what meets §0.6 and §1.6 and what doesn't, what drives any miss, and the watch items for G-import-50M. Commit aggregates only. The pass or fail call is the runner's, and a miss goes to the owner.
3. **Findings:** a bug in the import or search path gets a minimal fix only with the runner's OK. Otherwise report it with a repro.

## Own
`docs/operations/imports/pilots/10m/**` and `docs/decisions/*-G-import-10M.md`. Any other file needs a runner grant: say so at step 0 if the 1M scripts need a change to be reused. The `runner/slices.yaml` entry exists; don't edit it or `runner/dashboard.yaml`.

## Process
- **Branch:** `slice/G-import-10M`.
- **PR titles:** `G-import-10M: run sheet for the 10M pilot on testerbox` for the first, and `G-import-10M: 10M pilot results` for the second.
- **Step 0:** before writing the sheet, send the runner an outline: steps, measures, time limit, disk check, the build-or-reuse decision, and how you reuse the 1M scripts.
- **Rules:** follow `.claude/skills/steward/SKILL.md`; the bar is `runner/standards.md`. Run the scripts' tests. A fresh Opus reviewer follows.
- **Messages:** send the runner `ready <PR> <full sha>`, by the Claude Code Remote MCP `send_message` tool to session_01EYhgh4JX3AmHzKXPjYCoUg.
- **Pushes:** one per round, and never merge.
- **Text:** UTC with Z only, and no addresses, host paths beyond those above, or model ids.
