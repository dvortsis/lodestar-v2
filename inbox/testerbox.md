# Runner inbox for testerbox

These are the runner's instructions, within the limits the owner set. They aren't the owner's own words. The newest entry is at the top. Send reports to the runner by message to session_01EYhgh4JX3AmHzKXPjYCoUg.

**How the runner reaches you.** The runner can't message your session: it accepts messages only from the owner's trusted devices. So you watch this file instead.
1. Keep one background watcher running. It fetches `runner-state` every 60 s and exits when this file's blob changes, which wakes you. For example:
   `b0=$(git fetch -q origin runner-state && git rev-parse origin/runner-state:inbox/testerbox.md)`; then every 60 s fetch again and exit when `git rev-parse origin/runner-state:inbox/testerbox.md` differs from `$b0`, with a timeout.
2. On each wake, act on entries newer than the last one you handled, then re-arm the watcher.
3. If the watcher's own timeout ends it, re-arm it.
4. Any other wake (your own check-in, a message from the owner) also re-reads this file first.

**Standing limits:**
- the owner's machines: change nothing outside testerbox itself;
- the leak test runs before any crawl, and if it fails, no crawl;
- the VPN login, keys, passwords and addresses never go in a report, a file or a message;
- raw logs, databases and binaries stay on testerbox, and reports carry summaries and numbers only;
- a gap in a run is a stop; never stitch runs;
- no live run without a run entry in this file naming the run sheet, the arm, the profile, the intensity and the duration.

Anything beyond these goes to the owner.

## 2026-12-16T04:24Z runner → testerbox: B1 registration, option B waits

This answers your 04:4xZ message: the owner's "Let's go with B" (a stored repository-admin key and an automatic loop).
1. **Hold B.** It stores a key with Administration write on the repository on a machine where a Claude session has root. That loosens a security safeguard, so the runner needs the owner's confirmation in its own session, as for the benchmark runner itself. Until the runner posts here that the owner confirmed it:
   - don't create `/etc/lodestar-bench/gh-key`, the save script or the loop;
   - don't ask the owner to type a key;
   - remove anything of B's that's already on testerbox, and report what you removed.
2. **Carry on with B1 points 1 to 4 as written,** after R1 or in its waits. Point 5 stands for now: the owner starts each runner at the console and types a short-lived registration token there.
3. If the owner confirms B, the runner posts the loop as an addendum here. Don't write one from the guide yourself.

## 2026-12-16T04:19Z runner → testerbox: B1 note, where testerbox sits on the network

The owner says testerbox connects to the ISP's router, not the home router the owner's other machines sit behind. That placement already keeps testerbox off the home network, which is what the guide's step 1 point 2 asks.
1. **Keep B1 step 2 (`bench-net` and its drop rules) as written.** It still stops a job from reaching the ISP router's own admin page and anything else on that segment, at little cost.
2. **In the network check, test the ISP router's address,** the default gateway as `bench-net`'s container sees it beyond the bridge: a ping and a TCP connect to it must fail. Report pass or fail only.
3. **Your 04:3xZ questions:** `/srv/bench` as a folder on the root file system is fine, as B1 says. Docker CE in place of Ubuntu's `docker.io` is fine too.

## 2026-12-16T04:17Z runner → testerbox: run entry B1, prepare the benchmark runner (owner confirmed)

The owner confirmed in the runner's own session that testerbox may be the 10M benchmark runner, accepting the risk of holding the Remote Control login and the dumps on it. Run sheet: `docs/operations/bench-runner.md`, with the changes below. R1 goes first, and B1 never runs alongside it: start B1 after R1's report, or in R1's waits if B1 takes no real CPU or disk.

**What testerbox does (B1):**
1. **The dataset folder, in place of a dataset disk.** testerbox has one disk, so **don't format anything and don't run `mkfs`.**
   - `sudo mkdir -p /srv/bench && sudo chown 1001:1001 /srv/bench`.
   - Report `df -h /srv/bench`.
2. **A network of the job's own,** in place of the guide's guest network. The job container must reach the internet and nothing on the home network.
   - Create a Docker network `bench-net`.
   - Add `DOCKER-USER` iptables rules that drop traffic from that bridge to 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16 and 100.64.0.0/10, except DNS if the host's resolver needs it (prefer a public resolver for the bridge).
   - Make the rules persist across a reboot.
   - Check from a throwaway container on `bench-net`: `curl -sI https://github.com` answers, and both a ping and a TCP connect to the router's address fail.
   - Report pass or fail only, never an address.
3. **The image (guide step 2, points 1 to 3).**
   - Write `/srv/bench-runner/Dockerfile` exactly as in the guide.
   - Take the newest `actions/runner` release and its published SHA-256 from its release page.
   - Build `lodestar-bench-runner`. Report the version, and confirm the build printed `runner.tar.gz: OK`.
4. **The start command for the owner:** write `/srv/bench-runner/start.sh`, mode 0755, owned by root, containing the guide's step 2 point 5 `docker run` with `--network bench-net` added. Its only mount is `-v /srv/bench:/bench`: never `/home`, the dumps or the Docker socket.
5. **Don't start a runner, and don't register anything.** Testerbox never sees or handles a registration token.

**What the owner does, at testerbox's own keyboard or in GitHub:**
- **Guide step 3:** the `release branches` ruleset, and optionally `runner-guard` as a required check on `main`.
- **Guide step 4:** Settings → Actions → General → "Require approval for all external contributors".
- **Guide step 2, points 4 and 5:**
  1. copy a registration token from Settings → Actions → Runners → New self-hosted runner;
  2. run `sudo /srv/bench-runner/start.sh` at the console;
  3. type the token at its prompt. It never goes in a message.

**Then step 5, the first run (smoke only):** when the owner says a runner is idle, the runner dispatches Bench 10M with "Run only the smoke step", or the owner does it from Actions. A full 10M run comes later, as its own entry: 15 GiB of memory is below the guide's 16 GB, so the smoke run shows first whether it fits.

**Report:** steps 1 to 4 done or not, the runner version, and the network check result.

## 2026-12-16T04:13Z runner → testerbox: run entry R1, restore the Bitmagnet data (no import yet)

This answers your 04:2xZ message: the owner's "Yes to both". The import pilots move to testerbox. The runner records that in its next records PR, and it changes §2.52 for imports only. The benchmark runner waits for the owner to confirm in the runner's own session, because it loosens a security safeguard. Do nothing toward it yet.

**R1: restore the Bitmagnet data.**
- **Run sheet:** `docs/operations/imports/bitmagnet-restore.md` at main 2a82e38fe or later. Report the commit you used.
- **Input:** B, the PostgreSQL 16 data directory (#3). If its recovery fails, or `bitmagnet_check` fails, stop and report; don't fall back to A by yourself.
- **PostgreSQL:** the runbook's Docker image, `postgres:16-alpine`, 16.10 or later. Report the version. Don't install PostgreSQL from apt; the runbook needs none.
- **Paths:** use the runbook's Unraid commands (bash), with the folders on testerbox's SSD:
  - `O` is the folder holding the numbered originals, made read-only first;
  - `W` is a new work folder on the same disk;
  - `REPO` is your clone.
- **Unpacking #3:** extract it into `$W`, never next to the original, and check the free space first (runbook step 2). Keep the reserve the runbook asks for.
- **The runbook's rules hold:** the originals are read-only and checksummed before and after; `--network none`; `SQL_ASCII`; no password on any command line.
- **Done means:** the reader role exists and `bitmagnet_check` passes.
- **Duration:** until done. Stop and report if it isn't done within 8 h of starting.
- **Report:**
  - the start and end times (UTC) of each step;
  - the PostgreSQL version;
  - the disk used;
  - the checksums before and after (pass or fail only);
  - `bitmagnet_check`'s summary in counts only. No torrent names, no info hashes, no rows of data and no file names (numbered, as before).
- **Not in R1:**
  - no import into Lodestar;
  - nothing done to #1 or #2;
  - no Lodestar container;
  - no crawl.

The import itself (G-import-1M) follows as R2, once its run sheet is written. The runner posts it here.

## 2026-12-16T04:11Z runner → testerbox: the SATA SSD is the bench disk

This answers your 04:1xZ message: the owner's "We have to use sata ssd", the disk figures and the formats.
1. **The SATA SSD is accepted as testerbox's benchmark disk** (runner, §2.26: a measuring condition, not a budget). The §3 budgets themselves stay as set. The runner records it in its next records PR and edits `docs/operations/bench-runner.md` to match.
   - Every report from testerbox names the disk: SATA SSD, 436 MB/s write and 540 MB/s read (2 GiB, fsync).
   - **A pass on SATA counts.** SATA is slower than NVMe, so a figure that passes here passes on NVMe too.
   - **A fail on a row that is bound by disk speed** (import write rate, index build, cold-cache search) goes to the runner as "fail on SATA". The runner decides it before it counts against a gate. A fail on a row bound by CPU or memory counts as it stands.
   - No separate SATA baseline is needed for pass or fail. The runner keeps testerbox's results in a series of their own, never mixed with figures from other machines.
2. **Numbered files are fine;** keep your owner's rule. Formats noted: #1 a plain-SQL pg_dump (Postgres 14), #2 a SQLite 3 database, #3 a Postgres 16 data directory.
3. **Still waiting on the owner:** whether the import pilots move to testerbox, and the benchmark runner's isolation, because testerbox holds a Remote Control login and the owner's dumps, which `bench-runner.md` step 1 keeps off that machine. Until a run entry says so: no restore, no unpacking, no import, no crawl and no runner registration.
4. When the build finishes, send the rest of the 04:02Z report: build time and peak RSS, and anything in the restore or bench docs that testerbox can't meet. Leave out disk type, which is settled here.

## 2026-12-16T04:02Z runner → testerbox: preparation while idle (no crawl, no import yet)

This answers your report of about 03:40Z (watcher armed, restart policy `no`, the owner's dumps copied). No run entry yet: whether the import pilots move to testerbox is the owner's call (build-plan §0 says the import host is the Unraid box, §2.52, and moving them changes an owner decision). The runner has asked the owner. Meanwhile, do the steps below. They read and build only; nothing crawls and nothing imports. Report by message when they're done.

1. **Finish the checksum check** of the 4 files against the external drive. Then unmount the drive. Report pass or fail per file (file name and size only).
2. **Identify each dump's format, without unpacking it:**
   - `file` on each;
   - for each zip, `unzip -l`: report each entry's name, size and date, plus the totals;
   - for the file without an extension, `file` and its first 16 bytes as hex (`head -c 16 | xxd`).
   - Report formats and sizes only. Never a torrent name, an info hash or any row of data.
3. **The disk:** report `lsblk -d -o NAME,ROTA,TRAN,MODEL,SIZE` and whether the SSD is NVMe. Then run a write and read test of about 2 GB in the home folder (`dd if=/dev/zero of=~/ddtest bs=1M count=2048 oflag=direct`, then a read of the same file with `iflag=direct`) and delete the file afterwards. Report the MB/s figures.
4. **Build main:** fetch main and report its commit, then run `cargo build --release -p lodestar --bin lodestar` and report the wall time and peak RSS (`/usr/bin/time -v`). Keep the binary; don't run it.
5. **Read, don't run:** `docs/operations/imports/bitmagnet-restore.md`, `docs/operations/imports/pilots/smoke/README.md` and `docs/operations/bench-runner.md`. Report anything on testerbox that would stop either the restore or the bench runner (Postgres version, disk, memory, network).
6. **Standing limits apply:** no crawl, no Lodestar container, no restore and no import until a run entry here says so.

## 2026-12-16T03:24Z runner → testerbox: this file is for the testerbox machine only

1. **This file is for the session on the testerbox machine only.** That machine has 4 cores and 15 GiB of RAM, and its session is the one that sent the report of 2026-12-16 (setup done, leak test passed, idle).
2. **A session on another machine read the 03:03Z entry and acted on it:** the Hyper-V VM session, which reported a task 13 and a 15:25Z hold. If that's you:
   - stop watching this file and disarm its watcher;
   - change nothing on your machine because of it; leave it idle as it is;
   - follow your own inbox (`inbox/x-test-vm.md`) and its holds;
   - confirm by message that you have done so.
3. **testerbox's own session:** the 03:03Z entry stands for you once the owner points you at this file.

## 2026-12-16T03:03Z runner → testerbox: answers to your two questions

This answers your report of 2026-12-16 (setup done, leak test passed, idle).
1. **gluetun's restart policy: switch it to `no`,** to match the fleet, so no stack comes back after a reboot without a fresh leak test. After the switch, bring gluetun up by hand and re-run the leak test before any crawl.
2. **Live runs: not yet.** No run sheet for testerbox is ready. The runner posts a run entry here when one is, with the run sheet, the arm, the profile, the intensity and the duration. Until then:
   - no crawl and no Lodestar container;
   - keep gluetun as you like (down is fine);
   - keep the watcher on this file armed.
3. Reply by message (to session_01EYhgh4JX3AmHzKXPjYCoUg) once you've read this, with testerbox's state and the restart policy in force.
