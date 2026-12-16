# G-import-1M: the 1M import pilot on the owner's data (testerbox)

Runner brief, 2026-12-16. Opus, gate. Slot 3. Two PRs from one branch: first the run sheet, then the results.

## Why
The owner's import data now sits on testerbox, a dedicated test machine. Imports moved there from the earlier host, a runner record still to come. Input B, a Bitmagnet PostgreSQL 16 data folder, is restored and checked. R1 passed on main 2a82e38f under `docs/operations/imports/bitmagnet-restore.md`. Testerbox is waiting for R2, this pilot, and needs a run sheet it can follow step by step. Another Claude session runs it at testerbox's own console, and only the owner's devices can message it. So the runner posts the run entry for you, in a runner-state inbox file, and relays its report back to you.

## What testerbox has (from its reports; no names, addresses or paths beyond these)
- **System:** Ubuntu 26.04 with Docker CE.
- **Disk:** a SATA SSD, writing at 436 MB/s and reading at 540 MB/s; 754 GiB free.
- **Build:** a release build of main takes about 8 min, peaking at 2.6 GiB RSS.
- **Bitmagnet:** `bitmagnet-restore` runs postgres:16-alpine 16.16 on `--network none`. Its Unix socket is in a Docker volume, along with a secrets volume, and it has the read-only role `bitmagnet_reader`. The database declares **UTF8** (en_US.utf8).
- **Bitmagnet counts:** schema 0.10.0; 12,403,806 torrents; 28,617,823 torrent_files; torrent_pieces 0.
- **Other inputs:**
  - input #1, a PG14 plain-SQL dump of about 45.6 M torrents, not restored;
  - input #2, a SQLite 3 database of about 100 GiB, possibly Magnetico; read its schema with `lodestar import inspect` in a step of the sheet, read-only.
- **Bench runner:** an ephemeral GitHub runner loop for Bench 10M. Before any import, build or heavy run, testerbox creates `/etc/lodestar-bench/paused` and stops an idle runner container. It removes the file afterwards. The sheet says when.

## Testerbox's standing limits (the run sheet must keep them)
- **Reports:** counts, times and sizes only. Never a torrent name, info hash or file path, raw log, database or binary.
- **Network:** no crawl, VPN or DHT. The Lodestar container (or binary) runs offline: `--network none`, reaching PostgreSQL only through the socket volume.
- **Changes:** nothing outside testerbox. The originals stay read-only.
- **Gaps:** a gap in a run is a stop. Never stitch runs.

## Do
1. **PR 1: the run sheet,** `docs/operations/imports/pilots/1m/README.md` plus any small scripts in that folder. They're plain shell or Python run with `python3 -I`, and the reviewer reads them.
   - **Read first:**
     - `docs/build-plan.md` §0.6 and §1.6;
     - `docs/architecture.md` §3, for about 2.3 KB per torrent;
     - `docs/owner-decisions.md` §1.6;
     - `docs/decisions/2026-10-31-IMP-4b.md`, and the IMP-0..5 decisions files;
     - `docs/operations/imports/pilots/smoke/README.md`, for the ladder, measures and scripts to reuse;
     - the decisions files of X-import-rate-1m, X-import-pilot-fixes, X-import-drain-memory, X-import-verified-no and X-importer-schema-limit, for what the earlier 1M ladder on the test VM found;
     - `lodestar import --help` on main.
   - **The sheet's steps:**
     1. Pause the bench loop.
     2. Build main at a recorded commit: native release, or an image built locally. Say which and why.
     3. Run on a fresh data directory with the server stopped: `lodestar backup`, then `lodestar import` from input B through the socket. Stop at 1M, or take the first 1M by the importer's own limit. If no limit exists, say what you do instead.
     4. Start the server offline and let the index drain.
     5. Include one SIGINT pause and resume.
     6. Measure the full §0.6 list, as in the smoke README:
        - write time plus index drain, against 2,000/s;
        - bytes per torrent, split as the smoke README splits it, against about 2.3 KB;
        - backup size, backup time and restore time;
        - RSS at idle and under a short query load;
        - search p50 and p95, a cold file search included;
        - cold start;
        - removal by job provenance.
     7. Clean up, keeping `bitmagnet-restore` up, then resume the bench loop.
   - **What the sheet holds:** each step's exact command, its expected output, a stop rule, the report template (numbers only), and a time limit for the whole run. Keep it to 12 h unless you show why not.
   - **Input #2:** add an optional second arm for #2 at 1M if `import inspect` reads it as a supported source. Otherwise list it as out of scope.
2. **PR 2: the results,** after testerbox's report reaches you through the runner. Add `docs/operations/imports/pilots/1m/results/*.json` and a results section in the README: tables, what meets §0.6 and §1.6 and what doesn't, and what drives any miss. Commit aggregates only. The pass or fail call is the runner's, and a miss goes to the owner.
3. **Findings:** a bug in the import path gets a minimal fix only with the runner's OK. Otherwise report it with a repro.

## Own
`docs/operations/imports/pilots/1m/**` and `docs/decisions/*-G-import-1M.md`. Any other file needs a runner grant. The `runner/slices.yaml` entry exists; don't edit it or `runner/dashboard.yaml`.

## Process
- **Branch:** `slice/G-import-1M`.
- **PR titles:** `G-import-1M: run sheet for the 1M pilot on testerbox` for the first, and `G-import-1M: 1M pilot results` for the second.
- **Step 0:** send the runner your sheet outline (steps, measures, limit, the input-#2 decision) before writing it.
- **Rules:** follow `.claude/skills/steward/SKILL.md`; the bar is `runner/standards.md`. Run any script's tests. A fresh Opus reviewer follows.
- **Messages:** send the runner `ready <PR> <full sha>`, by the Claude Code Remote MCP `send_message` tool to session_01EYhgh4JX3AmHzKXPjYCoUg.
- **Pushes:** one per round, and never merge.
- **Text:** UTC with Z only, and no addresses, host paths beyond those above, or model ids.
