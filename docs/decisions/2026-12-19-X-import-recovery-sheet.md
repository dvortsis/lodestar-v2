# X-import-recovery-sheet decisions

The run sheet and collector for one 24 h recovery-rate run on testerbox: how fast the verify feeder upgrades imported torrents whose metadata isn't verified, on the 50M store, through a VPN. The owner allowed this one DHT run on 2026-12-19, in the runner session. Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns, by the runner's grants:
- `docs/operations/imports/pilots/recovery/**`: `README.md`, `recovery.py`, `run.sh` and `test_recovery.py`;
- this file.

Nothing in `infra/fleet/**`, `infra/dev-vm/**` or the product changes.

## The owner's step and the run folder (runner, 2026-12-19)
- **The run folder is `/opt/lodestar-recovery`, root:root 0755.** `/` and `/opt` are root:root 0755, so `pia-login.sh`'s `--run-dir` check holds: every folder from the run folder up is root-owned and writable by root only. The sheet checks it with `stat` ahead of the owner's step.
- **Everything root runs comes from a root-only clone at the pinned commit,** `/opt/lodestar-recovery/src`: `pia-login.sh` and its WireGuard step, `run.sh` and the stack's files. The sheet checks the commit, the owner and the mode of every path in it.
- **The owner runs one command, without `--keep`:**

  `sudo /opt/lodestar-recovery/src/infra/dev-vm/pia-login.sh --run-dir /opt/lodestar-recovery`

  The sheet gives it for the console and as one line for Windows PowerShell over `ssh -t`, with `<you>` and `<testerbox>` as placeholders. The login is deleted when the script ends. A gluetun restart ends the run, so the run needs no new key.
- **The testerbox session checks only `wg0.conf`'s owner, mode and size.**

## The store: a copy (runner, 2026-12-19)
- **The run uses a copy of `data50m`, deleted at the end.** The run writes to its store: the feeder's upgrades, 24 h of crawled torrents, and the server's own maintenance. Lodestar's image also takes its data folder over (PUID 65532). G-rebuild-50M needs `data50m` as G-import-50M left it.
- **`data50m`'s size in bytes and file count are compared at the start and the end,** with its owner and mode.
- **The floor at the copy is `size(data50m) + 125 GiB` free:** the copy, 50 GiB for 24 h of growth, and the 75 GiB stop. **The run stops below 75 GiB,** checked by a 5-minute disk watch.
- **The start and end counts are read from the copy with the server stopped,** through SQLite's read-only mode.
  - The four counts: stored torrents, partial file lists, imports not yet verified, and an upper bound on what the feeder can queue.
  - The last is the feeder's own predicate less its three exclusions by hash.
- **A pending migration (runner, review of #1586):** a store older than the build takes a full snapshot of `lodestar.db` (`VACUUM INTO pre-v<N>.db`) in its data folder on the first start, then migrates.
  - The sheet reads the store's schema version from `data50m` (read-only, immutable, so no file appears beside it) and the build's newest from the clone's `schema.rs`, and records the search index version as at 50M.
  - With a migration pending, the floor at the copy adds `size(lodestar.db)`.
  - The snapshot is deleted with the copy at the end.
- **The copy is handed to Lodestar's account as a whole** (`chown -R`). Lodestar walks its data folder only when the folder itself has another owner.

## The image (runner, 2026-12-19)
- **Built on testerbox from the pinned commit,** with `packaging/docker/Dockerfile`, and started by its image id with `--pull never`. The verify feeder isn't in any release. The report records the id.

## The network (runner, 2026-12-19)
- **The fleet's reviewed stack, unchanged:** `compose.yaml`, `leak-test.sh` and `block-lib.sh` are copied as root from the clone into the run folder, as `infra/dev-vm/linux-aws.md` does.
  - The leak test has its own work folder.
  - It runs at both ends of the run. The first must pass, or nothing starts.
- **`start-block.sh` isn't used.** It runs a screen block from a fresh data folder at a rules commit, with arms and segments, and refuses anything else. Lodestar is started with Compose (`--profile block up -d --pull never --no-deps lodestar`) beside the gluetun the leak test left. The sheet checks that gluetun's container id doesn't change, and that Lodestar shares its network namespace.
- **Environment variables only:** `LODESTAR_IMAGE` (the image id), `LODESTAR_GLUETUN_RESTART=no` (the fleet arms' setting), and `DOCKER_GID=unused`. `docker-proxy` never starts.
- **The host guard is held for the whole run.**
  - `run.sh` holds `block-lib.sh`'s two rules for the VPN endpoint with its own functions, from just after the first leak test to just ahead of the second.
  - Its EXIT trap stops Lodestar and releases them on any end, and checks both are gone. The report carries both checks.
- **Any gluetun or Lodestar stop, restart, replacement, or gluetun health change is a gap, and a gap is a stop.** The watch checks every minute:
  - both containers' state, with their main process;
  - every listed Docker event for either container since its last check, so a flap between two checks counts (runner, review of #1586);
  - `wg0`'s counters in gluetun's namespace, from `/proc/<pid>/net/dev` on the host. A missing `wg0` or a counter that goes down is a stop (runner, review of #1586).
- **The scrapes read `/metrics` on Compose's loopback-only UI port** into gluetun's namespace, every 10 minutes. They add no route and no container.
- **§2.118's drop rules on the bench runner's job network aren't touched;** the stack has its own Compose bridge.

## The run
- **The run starts only after G-import-50M entry 2's report,** under a new run entry from the runner (runner, 2026-12-19).
- **Lodestar runs from the pinned commit with the default config and filter packs.** It gets up to 6 h to its first healthy `/healthz`, for a snapshot and migration, and the start-up time is reported (runner, review of #1586).
- **The 30 min warm-up and the measured 24 h count from healthy,** enforced by the watch's `--until`. The bench loop is paused for the run, as in the 50M sheet.
- **Two backstops resume the bench loop if the run hangs:** 8 h for the build, the copy, the owner's login and the first leak test; then 32 h from step 6, room for 6 h to healthy, the 24.5 h and the clean-up.
- **Nothing starts after a backstop or the disk watch has fired** (runner, review of #1586). The sheet checks ahead of steps 5, 6 and 7, and `run.sh` checks too.

## The report
- **Aggregates only:** upgrades per hour and per day, losses per hour by reason, the queue by way, the share of the feeder's ended fetches that found no metadata, the walk's progress, the crawl's context, and the days to clear the rows left at the measured rate with how many of them would upgrade.
  - The no-metadata share is the estimate of the share likely never recoverable: the walk comes back to a lost row only on its next pass, 30 days later.
- **`recovery.py report` checks its own output** for hashes, IPv4 addresses, host:port pairs, paths and 12-digit numbers. It prints `{"withheld": <n>}` in place of a report that has one.
- **A scrape keeps only the listed series and label values,** and drops any other line unread.
