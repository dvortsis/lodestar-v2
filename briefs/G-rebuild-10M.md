# G-rebuild-10M: the blue/green search rebuild at 10M (testerbox)

Runner brief, 2026-12-17. Opus, gate. Slot 4. Two PRs from one branch: first the run sheet, then the results.

## Why
G-import-10M passed on testerbox (#1521, `docs/decisions/2026-12-17-G-import-10M-r3c-results.md`). This gate is the other half of the 10M stage (`docs/build-plan.md` §0.6, I4b and the line "The 10M stage has two parts"): a real blue/green rebuild of a released-format index at 10M. It's the last dependency of G-import-50M besides the host, so it runs now (runner, 2026-12-17). Every dependency is merged: G-import-1M, SB-6, and `ext:import-host` on testerbox (`docs/owner-decisions.md` §2.116).

## The scope, and a point to settle at step 0
- The gate's text says v5 → v6. Main's search is at `SCHEMA_VERSION` 7, and a released user rebuilds once, v5 → v7 (`docs/build-plan.md`, "Search schema"). **The runner's starting view:** measure what a user will run, v5 → current (v7), from a corpus and index built by a pinned pre-SB-6 binary. Confirm or argue otherwise at step 0, with the commit you'd pin and why (the last release tag before SB-6 is the obvious candidate).
- An initial v6/v7 indexing pass on a fresh store is not blue/green evidence. The old index must be written by the old binary, and the new binary must rebuild it in place, blue/green, on a copy.

## How testerbox is reached
Another Claude session runs at testerbox's own console. Only the owner's devices can message it. The runner posts each run as an entry in runner-state `inbox/testerbox.md`, naming your run sheet, and relays testerbox's report back to you.

## What testerbox has (from its reports)
- **System:** Ubuntu 26.04 with Docker CE; 4 cores; 15 GiB of RAM.
- **Disk:** a SATA SSD (436 MB/s write, 540 MB/s read), about 736 GiB free. A SATA SSD is accepted as a measuring condition (r61, §2.26): a pass on SATA counts; a fail on a row bound by disk speed comes to the runner as "fail on SATA".
- **Input B:** the Bitmagnet PostgreSQL 16 restore (`bitmagnet-restore`, `--network none`, socket volume, read-only role): 12,403,806 torrents and 28,617,823 torrent_files. 10M fits inside it.
- **Kept from 10M:** `bitmagnet-restore`, the `lodestar-pilot` user, and the pilot images. The 10M run's data directory may or may not still exist; don't rely on it (it's v7, not v5, anyway).
- **Bench runner loop:** pause it before any build or heavy run (`/etc/lodestar-bench/paused`, then stop an idle `lodestar-bench-job` container), resume it after, and add a timer that resumes it if the pilot's session can't, as at 1M and 10M.

## Rulings carried from 1M and 10M (keep them)
- **Never as root:** every `lodestar` command runs as `lodestar-pilot` through `setpriv`, inside the driver's own network and mount namespaces. A failed preflight check is a stop; no permission is loosened to get past one.
- **Per-file key check:** the pilot user can open nothing under the bench key's folder.
- **Offline only:** no crawl, VPN or DHT.
- **Reports:** counts, times and sizes only. Never a torrent name, info hash, file path, raw log, database or binary.
- **The originals stay read-only.** A gap in a run is a stop. Never stitch runs.

## Do
1. **PR 1: the run sheet,** `docs/operations/imports/pilots/rebuild-10m/README.md` plus scripts in that folder.
   - Reuse the 10M and 1M scripts (`pilots/10m/`, `pilots/1m/pilot.py`, `classify`) by import or a thin wrapper where that stays readable; say which. Plain shell, or Python run with `python3 -I`, with tests the reviewer can run.
   - **Read first:** the 10M README in full, especially "For the 50M stage"; `docs/build-plan.md` §0.6 and I4b; `crates/search/src/rebuild.rs` and the rebuild's status and progress reporting; the SB-6 population contract (build-plan, SB-6 "Population contract (r3)"); `docs/architecture.md` §3.
   - **The sheet's steps:**
     1. Pause the bench loop. Preflight (as at 10M, plus the disk check below).
     2. Build the pinned old binary and main's binary at a recorded commit.
     3. With the old binary: a fresh data directory, `lodestar import` from input B to 10M, start offline, drain the index to v5. `lodestar backup`. Checkpoint (copy) the v5 data directory; this checkpoint is what the interrupted-resume leg restarts from if needed.
     4. With main's binary, on a copy: start offline and let the blue/green rebuild run. During it, a steady query load (1 and 4 clients, as at 10M) against the serving old index.
     5. One interrupted resume: stop the server mid-rebuild (SIGINT, then SIGKILL in a second leg if the sheet can afford it, and say which), restart, and show the rebuild resumes rather than restarts, with the work done before the stop kept.
     6. Catch-up: imports that land during the rebuild (a small second import job, say 100k from the remainder of input B) reach the new index after the swap.
     7. Measure, then clean up and resume the loop.
   - **Measure:**
     - rebuild time end to end, and its rate in docs/s;
     - serving during the rebuild: search p50 and p95 at 1 and 4 clients against the 10M targets, and any errors or `updating_repair` states the UI would show;
     - the swap: time to swap, and that search answers across it;
     - catch-up time and count for records written during the rebuild;
     - the disk high-water mark (old index + new index + store), against `docs/build-plan.md`'s "about 2× index disk";
     - RSS during the rebuild and after, split into anonymous and file-backed, against the 1 GB steady-state line;
     - the interrupted resume: work kept, time lost;
     - a post-swap check that the new index answers the same as a fresh v7 index for a fixed query set (counts, and the relevance fixture as a regression check only).
   - **What the sheet holds:** each step's command, its expected output, a stop rule, a numbers-only report template, and an enforced time limit sized from 10M's rates. Keep it to 12 h unless you show why not.
   - **Disk check:** free space covers the v5 data directory, its checkpoint, the copy being rebuilt, the high-water mark and a backup, with margin. Size it from 10M's figures.
2. **PR 2: the results,** after testerbox's report reaches you. Add `results/*.json` and a results section: tables, what meets §0.6 and what doesn't, what drives any miss, and the watch items for G-import-50M. Commit aggregates only. The pass or fail call is the runner's, and a miss goes to the owner.
3. **Findings:** a bug in the rebuild, import or search path gets a minimal fix only with the runner's OK. Otherwise report it with a repro.

## Own
`docs/operations/imports/pilots/rebuild-10m/**` and `docs/decisions/*-G-rebuild-10M.md`. Any other file needs a runner grant: say so at step 0 if the 10M or 1M scripts need a change to be reused. The `runner/slices.yaml` entry exists; don't edit it or `runner/dashboard.yaml`.

## Process
- **Branch:** `slice/G-rebuild-10M`.
- **PR titles:** `G-rebuild-10M: run sheet for the 10M rebuild on testerbox` for the first, and `G-rebuild-10M: 10M rebuild results` for the second.
- **Step 0:** before writing the sheet, send the runner an outline: the pinned commit and the v5 → v7 question, steps, measures, time limit, disk check, and how you reuse the 10M scripts.
- **Rules:** follow `.claude/skills/steward/SKILL.md`; the bar is `runner/standards.md`. Run the scripts' tests. A fresh Opus reviewer follows.
- **Messages:** send the runner `ready <PR> <full sha>`, by the Claude Code Remote MCP `send_message` tool to session_01EYhgh4JX3AmHzKXPjYCoUg.
- **Pushes:** one per round, and never merge.
- **Text:** UTC with Z only, and no addresses, host paths beyond those above, or model ids.
