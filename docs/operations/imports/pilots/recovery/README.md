# The recovery-rate run on testerbox

**What this measures:** how fast the verify feeder upgrades imported torrents whose metadata isn't verified, on the 50M store, over one 24 h DHT run through a VPN.
- In the 1M pilot, about 86% of the owner's Bitmagnet torrents came in with a partial file list (`FILES_PARTIAL`), almost all with none. File search can't match them until the verify feeder (X-import-verify-refetch, `docs/metrics.md` "Verify feeder") fetches their info dicts.
- The owner wants the real recovery rate to decide whether name-only search is acceptable for most of the library, or whether CR-3 and IMP-07 move earlier.

**Who runs it:** testerbox's session, at testerbox's console, one step at a time, under a run entry from the runner in testerbox's inbox.
- **The run waits for G-import-50M entry 2's report** and for that run entry. Nothing here starts without both.
- **The owner's decision (2026-12-19):** testerbox may run this one DHT run, through a VPN the owner sets up on testerbox, with the leak test first. No other crawl runs there without a further owner decision.
- The owner does one step themselves: the VPN login (step 4).

**Files in this folder:**
- `recovery.py`: the collector (count, watch, report);
- `run.sh`: the guarded part of the run (step 7);
- `test_recovery.py`: their tests.

## Rules for this run

testerbox's standing limits, as at 50M (`../50m/README.md`, "Rules for this run"), with the changes this run needs.

- **Reports: counts, rates, times and sizes only.**
  - Never a torrent name, info hash, file path, raw log, database or binary.
  - Never a host path, address, port, server name or a number of 12 digits or more.
  - `recovery.py report` checks its own output for each of these and prints `{"withheld": <n>}` in its place when it finds one. A clean report prints the aggregates.
- **The VPN login, its key and its endpoint never go in a report, a file or a message.** The testerbox session never reads, prints or copies `secrets/wg0.conf`. It checks only its owner, mode and size. `run.sh` reads the endpoint from it for the host guard, and prints nothing of it.
- **Lodestar's DHT traffic goes only through the tunnel.** Lodestar runs in gluetun's network namespace, with gluetun's firewall and post-rules, the fleet's reviewed stack (`infra/fleet/steps/vm/compose.yaml`).
  - These files are used as they are: `compose.yaml`, `leak-test.sh` and `block-lib.sh`.
  - **The leak test runs at both ends of the run.** If the first one fails, nothing starts.
  - **One crawler per public IP:** testerbox's DHT traffic leaves only by its own VPN exit.
  - **The bench runner's job network and its drop rules to private ranges (§2.118) aren't touched.** The stack has its own Compose bridge.
- **The host guard is held for the whole run** (runner, step 0): `block-lib.sh`'s two rules for the VPN endpoint, from just after the first leak test to just ahead of the second. `run.sh` holds them, and releases them on any exit.
- **`data50m` isn't touched.** G-rebuild-50M rebuilds it later.
  - The run uses a copy, deleted at the end.
  - Root reads `data50m` once, for the copy. Its size and file count are compared at the start and at the end.
- **The image is built on testerbox** from the pinned commit with the repository's own Dockerfile (runner, step 0), and never pulled. The verify feeder isn't in any release.
- **Default config and filter packs.** The crawl and the verify feeder run as shipped: no switch or setting is changed.
- **A gap is a stop. Never stitch runs.** These are all gaps:
  - gluetun or Lodestar stopping, restarting or being replaced;
  - gluetun turning unhealthy, even for a moment between two checks;
  - the tunnel interface `wg0` missing from gluetun's namespace, or its counters going down;
  - a failed scrape;
  - a counter that goes down.

  **The watch checks every minute:** both containers' state, the Docker events since its last check (a health change, a stop, a death, a kill, a restart, a start), and `wg0`'s counters. **Every 10 minutes** it scrapes. **The report** checks that no counter went down between scrapes.
- **Times are UTC throughout:** `date -u +%FT%TZ`.

## Time limits

| Part | Limit | Expected |
|---|---|---|
| 1. The root-only clone and the image build | 3 h | 30 to 90 min (a release build on 4 cores) |
| 2. The store's copy and the start counts | 1 h | about 5 min (39 to 102 GiB at 436 MB/s, then the counts) |
| 4 and 5. The owner's login, then the first leak test | 30 min from the login | about 10 min |
| 7. Lodestar healthy | 6 h | minutes with no migration pending; up to a few hours for a full snapshot of `lodestar.db` and a migration |
| 7. Warm-up, from healthy | 30 min | the crawl ramping up |
| 7. The measured run | **24 h, hard** | scrapes every 10 min, 144 in all |
| 8. The second leak test, the end counts and the clean-up | 1 h | about 20 min |

- **Two backstops resume the bench loop if the run hangs:**
  - **step 1's, at 8 h:** the build, the copy, the owner's login and the first leak test have to fit in it;
  - **step 6's, at 32 h, which takes its place:** up to 6 h to healthy, the warm-up, the 24 h and 90 min for step 8.
- **The warm-up and the measured 24 h count from Lodestar's first healthy `/healthz`** (runner), and the watch's `--until` enforces the 24 h.

## Disk

**The copy needs at least `size(data50m) + 125 GiB` free at step 2** (runner, step 0), **and the run stops below 75 GiB at any later check.** A disk watch checks every 5 minutes (step 1).

**With a migration pending, the floor adds `size(lodestar.db)`** (runner, step 0). A store older than the build takes a full snapshot of `lodestar.db` (`VACUUM INTO pre-v<N>.db`) in its data folder on the first start, then migrates. Step 2 reads both versions. The snapshot is deleted with the copy at the end.

| Part | Size |
|---|---|
| The copy of `data50m` | 39 GiB at 10M's mix, 102 GiB at the budgets' ceiling (`../50m/README.md`, "Disk") |
| 24 h of growth: new crawled torrents, upgraded file lists, index merges and the write-ahead log | up to 50 GiB planned |
| The stop | 75 GiB |
| The pre-migration snapshot, only with a migration pending | `size(lodestar.db)` |
| **Floor at step 2** | **`size(data50m) + 125 GiB`: 164 to 227 GiB, plus `size(lodestar.db)` with a migration pending** |

**About 328 to 391 GiB is expected free after G-import-50M entry 2,** which keeps `data50m`: about 430 GiB after entry 1, less the kept store. Nothing is dropped for this run.

## Stop rules

Any of these is a stop. Report it and wait for the runner. Nothing is retried, and no permission is loosened to get past a check.
- a preflight check that doesn't give the expected result (step 0);
- the clone not at the pinned commit, or any part of its path not root's and root-only (step 1);
- an image build that fails;
- free space under the floor at step 2, or under 75 GiB at any later check;
- `data50m`'s size, file count, owner or mode differing between the start and the end;
- `wg0.conf` not root's, not mode 600, or empty (step 4);
- a leak test that doesn't exit 0 with `ok leak_test` as its last line;
- any `fail` line from `run.sh`;
- the watch ending with a `stopped` reason, or the backstop or disk watch firing (checked ahead of steps 5, 6 and 7, and by `run.sh`);
- Lodestar not healthy within 6 h;
- a store schema newer than the build.

## Step 0: preflight

Everything below runs in a root shell (`sudo -i`) at testerbox's console.

1. **Set the names, and check the ground:**

   ```sh
   REPO=<testerbox's clone>
   BASE=<the 50M sheet's BASE>
   SHA=<the pinned commit of main, from the run entry>      # 40 hex digits
   S=/opt/lodestar-recovery            # the stack: the run folder the owner's login writes to
   RR=/opt/lodestar-recovery-report    # the reports
   LT=/opt/lodestar-recovery-leaktest  # the leak test's own work folder
   P=docs/operations/imports/pilots/recovery
   test ! -e "$S" && test ! -e "$RR" && test ! -e "$LT" && echo "fresh"    # fresh
   stat -c '%U %a' / /opt                                         # root 755, twice
   stat -c '%U %a' "$BASE/data50m"                                # lodestar-pilot 700
   test -d "$BASE/report50m" && test ! -e "$BASE/work" && echo "entry 2 cleaned up"   # entry 2 cleaned up
   test "$(df --output=target "$BASE/data50m" | tail -1)" = "$(df --output=target /opt | tail -1)" && echo "one filesystem"
   docker ps -a --format '{{.Names}}' | grep -Ex 'gluetun|lodestar|lodestar-docker-proxy' || echo "no stack containers"
   pgrep -x lodestar || echo none                                 # none
   command -v curl iptables python3 jq tcpdump                   # six paths
   v=$(docker compose version --short); printf '%s\n' 2.23.1 "$v" | sort -V -C && echo "compose $v"   # compose 2.23.1 or later
   install -d -m 0700 -o root -g root "$RR"
   ```

   - **Stop if** any line differs, including when a `gluetun`, `lodestar` or `lodestar-docker-proxy` container exists, running or not. Report its name. Don't remove it.
   - `one filesystem` matters because the floor is measured on `/opt`. If it doesn't print, report it: the runner rules on the floor.

## Step 1: pause the bench loop, and the timers

As at 50M (entry 1, R1's pause loop):

```sh
install -m 600 /dev/null /etc/lodestar-bench/paused  # the loop starts no runner while it exists
for id in $(docker ps -q --filter ancestor=lodestar-bench-runner); do
  docker top "$id" | grep -q Runner.Worker && echo "BUSY $id" || docker stop "$id"
done
docker ps -q --filter ancestor=lodestar-bench-runner  # prints nothing
```

**`BUSY <id>` means a bench job is running.** Re-run the loop every few minutes, for up to 60 minutes in all. If it's busy after that, it's a stop: remove the flag and report.

**Once nothing is left, set two timers.**
- **The backstop:** stops the run and resumes the loop at 8 h. Step 6 sets it again for the run itself.
- **The disk watch:** stops the run if free space falls under 75 GiB.

```sh
date -u +%FT%TZ > "$RR/paused"
install -m 700 /dev/null "$RR/backstop.sh"
cat > "$RR/backstop.sh" <<EOF
#!/bin/sh
systemctl stop recovery-run.service 2>/dev/null
docker stop -t 60 lodestar 2>/dev/null
date -u +%FT%TZ > "$RR/backstop-fired"
rm -f /etc/lodestar-bench/paused
EOF
install -m 700 /dev/null "$RR/disk.sh"
cat > "$RR/disk.sh" <<EOF
#!/bin/sh
free=\$(df -BG --output=avail /opt | tail -1 | tr -dc 0-9)
case "\$free" in ''|*[!0-9]*) free=0 ;; esac            # an unreadable df is a stop
if [ "\$free" -lt 75 ]; then
  systemctl stop recovery-run.service 2>/dev/null
  docker stop -t 60 lodestar 2>/dev/null
  echo "\$(date -u +%FT%TZ) free \${free} GiB: stopped" >> "$RR/disk.log"
fi
EOF
systemctl reset-failed recovery-stop.timer recovery-disk.timer 2>/dev/null || true
systemd-run --on-active=8h --unit=recovery-stop /bin/sh "$RR/backstop.sh"
systemd-run --on-active=5min --on-unit-active=5min --unit=recovery-disk /bin/sh "$RR/disk.sh"
systemctl list-timers 'recovery-*' --no-pager             # two timers
```

## Step 1, continued: the root-only clone and the image

`pia-login.sh` runs its WireGuard step as root from its own checkout, and `run.sh` and the stack's scripts run as root. So everything root runs comes from a clone only root can write, at the pinned commit.

```sh
git -C "$REPO" fetch --quiet origin main                     # the one network use outside the run: this repository
install -d -m 0755 -o root -g root "$S"
git clone --quiet --no-hardlinks "$REPO" "$S/src"
git -C "$S/src" checkout --quiet --detach "$SHA"
test "$(git -C "$S/src" rev-parse HEAD)" = "$SHA" && echo "at the pin"     # at the pin
chown -R root:root "$S/src" && chmod -R go-w "$S/src"
stat -c '%U %a' / /opt "$S" "$S/src"                         # root 755, four times
find "$S/src" \( ! -user root -o -perm /022 \) | wc -l       # 0
```

**The image,** from the repository's own Dockerfile. Its build fetches the pinned base images and packages the Dockerfile names (runner). Nothing else is fetched.

```sh
cd "$S/src"
docker build -f packaging/docker/Dockerfile --build-arg REVISION="$SHA" -t lodestar-recovery:pinned . \
  > "$RR/build.log" 2>&1; echo "build $?"                    # build 0
docker image inspect -f '{{.Id}}' lodestar-recovery:pinned | tee "$RR/image-id"   # sha256:<64 hex>
cd /
```

- `build.log` stays on testerbox. Report the exit code, the build's time and the image id.

## Step 2: the copy, and the start counts

The copy is made with no server running. `data50m` is only read.

```sh
python3 -I "$S/src/$P/recovery.py" versions "$BASE/data50m/lodestar.db" "$S/src/crates/store/src/schema.rs" | tee "$RR/versions.json"
grep -E 'pub const (SCHEMA|TOKENIZER)_VERSION' "$S/src/crates/search/src/schema.rs" > "$RR/index-version"
K=$(du -s --block-size=1G "$BASE/data50m" | cut -f1)
D=0; [ "$(jq -r .pending "$RR/versions.json")" = true ] && D=$(du -s --block-size=1G "$BASE/data50m/lodestar.db" | cut -f1)
F=$(df -BG --output=avail /opt | tail -1 | tr -dc 0-9)
echo "data50m ${K} GiB, snapshot ${D} GiB, free ${F} GiB, floor $((K + D + 125)) GiB"
test "$F" -ge $((K + D + 125)) && echo "over the floor"       # over the floor
du -sb "$BASE/data50m" | cut -f1 > "$RR/d50-bytes-start"; find "$BASE/data50m" | wc -l > "$RR/d50-files-start"
cp -a "$BASE/data50m" "$S/data"
du -sb "$BASE/data50m" | cut -f1 | cmp -s - "$RR/d50-bytes-start" && echo "same size"     # same size
find "$BASE/data50m" | wc -l | cmp -s - "$RR/d50-files-start" && echo "same files"       # same files
stat -c '%U %a' "$BASE/data50m"                               # lodestar-pilot 700
du -s --block-size=1G "$S/data" | cut -f1 | tee "$RR/copy-gib-start"
python3 -I "$S/src/$P/recovery.py" count "$S/data/lodestar.db" | tee "$RR/counts-start.json"
chown -R -h 65532:65532 "$S/data"                             # Lodestar's account in the image
find "$S/data" ! -user 65532 | wc -l                          # 0
```

- **The copy is handed to Lodestar's account (65532) as a whole.** Lodestar hands its data folder over only when the folder itself has another owner, and `run.sh` makes the folder its own. So the files inside have to be 65532's first.
- **`versions.json`** holds the store's schema version, read from `data50m` with SQLite's read-only, immutable mode (it leaves no file beside the store), and the build's newest, from the clone's `crates/store/src/schema.rs`. `pending: true` means the first start takes a snapshot and migrates. `index-version` is the search index's, as at 50M.
- **`counts-start.json`** holds four counts: stored torrents, partial file lists, imports not yet verified, and an upper bound on what the feeder can queue ("What the report holds", below). It's read with SQLite's read-only mode.

## Step 3: the stack's files

The fleet's reviewed files, copied as root from the clone, unchanged:

```sh
install -o root -g root -m 0644 "$S/src/infra/fleet/steps/vm/compose.yaml" "$S/src/infra/fleet/steps/vm/block-lib.sh" "$S/"
install -o root -g root -m 0755 "$S/src/infra/fleet/steps/vm/leak-test.sh" "$S/"
install -d -o root -g root -m 0755 "$LT"
install -o root -g root -m 0644 "$S/compose.yaml" "$S/block-lib.sh" "$LT/"
for f in compose.yaml block-lib.sh leak-test.sh; do cmp -s "$S/$f" "$S/src/infra/fleet/steps/vm/$f" && echo "same $f"; done   # same, three times
```

- **The leak test has its own work folder** (`$LT`), never the stack. It installs its work folder's `compose.yaml` into the stack, and the copy fails when both are one folder (`infra/dev-vm/linux-aws.md`).

## Step 4: the owner's VPN login (once, the owner)

**Message the runner that step 4 is ready, and wait.** The owner runs one command at testerbox, as soon as they can. The login has to come shortly ahead of the leak test: a key registered 17 min ahead of gluetun's first use got no handshake reply (`infra/dev-vm/linux-aws.md`).

**At testerbox's console:**

```sh
sudo /opt/lodestar-recovery/src/infra/dev-vm/pia-login.sh --run-dir /opt/lodestar-recovery
```

**Or from Windows PowerShell, over SSH** (replace `<you>` and `<testerbox>` with your login and testerbox's name or address):

```powershell
ssh -t <you>@<testerbox> "sudo /opt/lodestar-recovery/src/infra/dev-vm/pia-login.sh --run-dir /opt/lodestar-recovery"
```

- **It asks for your PIA username and password, and shows neither.** It picks a US WireGuard region and writes the WireGuard configuration to `/opt/lodestar-recovery/secrets/wg0.conf`, readable by root only.
- **The login isn't kept:** without `--keep`, it's deleted when the script ends. The run needs no new key, because a gluetun restart ends it anyway.
- **`--run-dir`** is checked by the script itself. It refuses unless `/opt/lodestar-recovery` and every folder above it are owned by root and writable by root only.
- **`OK: WireGuard configuration written (root only). The login is deleted.`** is a success. Anything else: tell testerbox's session the exit code, never the login.

**Then testerbox's session checks only the file's owner, mode and size:**

```sh
stat -c '%U %a %s' "$S/secrets/wg0.conf"                     # root 600 <a size over 0>
```

## Step 5: the first leak test

Within 30 minutes of the owner's login. First, nothing has fired (a stop if this doesn't print):

```sh
test ! -e "$RR/backstop-fired" && test -e /etc/lodestar-bench/paused && test ! -s "$RR/disk.log" && echo "nothing fired"   # nothing fired
```

It runs as a background unit (several minutes), as in `infra/dev-vm/linux-aws.md`:

```sh
systemctl reset-failed recovery-leak1 2>/dev/null || true
systemd-run --unit=recovery-leak1 -p StandardOutput=truncate:"$RR/leak1.log" -E LODESTAR_GLUETUN_RESTART=no \
  bash "$S/leak-test.sh" "$LT" "$S"
systemctl is-active recovery-leak1; tail -n 3 "$RR/leak1.log"   # poll until inactive or failed
tail -n 1 "$RR/leak1.log"                                    # ok leak_test
systemctl show -p ExecMainStatus --value recovery-leak1      # 0
docker inspect -f '{{.State.Health.Status}}' gluetun         # healthy
```

- **`LODESTAR_GLUETUN_RESTART=no`** (the fleet's setting for its arms): no gluetun comes back after a reboot without a fresh leak test. The test recreates gluetun with it, and step 7 starts Lodestar beside that same gluetun.
- **The log holds fixed names and counts only** (`ok|fail|skip <name>`, `count <name> <n>`). Report the number of `ok` lines, every `fail` and `skip` line, and the `count` lines.
- **Stop if** the last line isn't `ok leak_test`, the exit status isn't 0, or gluetun isn't healthy. Nothing starts.

## Step 6: the run's backstop

The backstop is set again for the run: 32 h, room for up to 6 h to healthy, the 30 min warm-up, the 24 h and 90 min for step 8. `run.sh` starts the clock itself once Lodestar is healthy.

```sh
test ! -e "$RR/backstop-fired" && test -e /etc/lodestar-bench/paused && test ! -s "$RR/disk.log" && echo "nothing fired"   # nothing fired
```

```sh
systemctl stop recovery-stop.timer; systemctl reset-failed recovery-stop.timer recovery-stop.service 2>/dev/null || true
systemd-run --on-active=32h --unit=recovery-stop /bin/sh "$RR/backstop.sh"
systemctl list-timers 'recovery-*' --no-pager             # two timers; recovery-stop left ≈ 32h
```

## Step 7: the run

`run.sh` (in this folder) runs as root under its own unit. It:
1. refuses if the backstop or the disk watch has fired, or the bench loop isn't paused;
2. holds the host guard and checks both its rules are there;
3. starts Lodestar in gluetun's network namespace from the local image (`--pull never --no-deps`), and checks gluetun's container is the one the leak test left;
4. waits up to 6 h for `/healthz`, checking Lodestar runs and gluetun is the same all the while, and prints the start-up time (`count startup_s`);
5. from healthy, writes `healthy`, `start` (30 min later) and `until` (24 h after that) to `$RR` as epoch seconds, and runs `recovery.py watch` to `until`.

Whatever ends it, its EXIT trap stops Lodestar, releases the guard and checks both rules are gone.

First, nothing has fired (`run.sh` checks it too):

```sh
test ! -e "$RR/backstop-fired" && test -e /etc/lodestar-bench/paused && test ! -s "$RR/disk.log" && echo "nothing fired"   # nothing fired
```

```sh
systemctl reset-failed recovery-run 2>/dev/null || true
systemd-run --unit=recovery-run -p TimeoutStopSec=180 -p StandardOutput=truncate:"$RR/run.log" -p StandardError=append:"$RR/run.log" \
  bash "$S/src/$P/run.sh" "$S" "$RR" "$(cat "$RR/image-id")"
sleep 60; cat "$RR/run.log"                                  # ok guard_held, ok lodestar_started; later ok lodestar_healthy
date -u -d "@$(cat "$RR/start")" +%FT%TZ; date -u -d "@$(cat "$RR/until")" +%FT%TZ   # once healthy: the window
```

**While it runs:**
- `systemctl is-active recovery-run` reads `active` from the start to `until`.
- `wc -l < "$RR/samples.jsonl"` grows by one every 10 minutes from `start`.
- `tail -n 2 "$RR/disk.log" 2>/dev/null` prints nothing.
- **What the watch stops on, checked every minute:**
  - gluetun or Lodestar stopped, restarted or replaced (id, start time, restart count, main process);
  - gluetun not `healthy`;
  - any listed Docker event for either container since the last check, so a health flap between two checks counts;
  - `wg0` missing from gluetun's namespace (`/proc/<gluetun's pid>/net/dev` on the host), or its received or sent bytes going down.

  And at each scrape: a failed scrape, or one with none of the series. Its reason goes in `watch.json`, written whole (a temporary file, then a rename). Lodestar is stopped and the guard released.
- **The scrapes** read `http://127.0.0.1:8090/metrics`, Compose's loopback-only UI port into gluetun's namespace. They add no route and no container. Each keeps only the series and label values `recovery.py` lists (`SERIES`), and drops every other line unread.

**When it ends,** at `until` or on a stop:

```sh
systemctl is-active recovery-run                             # inactive (a clean end) or failed (a stop)
cat "$RR/run.log"                                            # … ok watch, ok lodestar_stopped, ok guard_released
cat "$RR/watch.json"                                         # "stopped": null on a clean end
iptables -S INPUT | grep -c lodestar-leak-host; iptables -t mangle -S POSTROUTING | grep -c lodestar-leak-host   # 0 and 0
```

- **`fail guard_released`, or a count other than 0, is a finding:** report it, then run `bash -c '. "$1/block-lib.sh"; host_guard_release' _ "$S"` and check the counts again.

## Step 8: the second leak test, the end counts, and the clean-up

**The second leak test,** with the guard released and Lodestar stopped, as in step 5:

```sh
systemctl reset-failed recovery-leak2 2>/dev/null || true
systemd-run --unit=recovery-leak2 -p StandardOutput=truncate:"$RR/leak2.log" -E LODESTAR_GLUETUN_RESTART=no \
  bash "$S/leak-test.sh" "$LT" "$S"
systemctl is-active recovery-leak2; tail -n 1 "$RR/leak2.log"   # poll; then ok leak_test
```

- **A failed second test is a finding, not a stop of what follows:** the run's numbers stand, and the report says the second test failed and which names.

**The end counts and the report,** with no server running:

```sh
LODESTAR_IMAGE=unused DOCKER_GID=unused docker compose -f "$S/compose.yaml" --project-directory "$S" --profile block down
docker ps -a --format '{{.Names}}' | grep -Ex 'gluetun|lodestar|lodestar-docker-proxy' || echo "no stack containers"
python3 -I "$S/src/$P/recovery.py" count "$S/data/lodestar.db" | tee "$RR/counts-end.json"
du -s --block-size=1G "$S/data" | cut -f1 | tee "$RR/copy-gib-end"
python3 -I "$S/src/$P/recovery.py" report "$RR" > "$RR/recovery.json"; echo "report $?"   # report 0
```

- **`report 1` with `{"withheld": <n>}`** means the report found something it may not carry. Don't send it. Report `n`; the runner asks for the next step.

**`data50m` and the clean-up:**

```sh
du -sb "$BASE/data50m" | cut -f1 | cmp -s - "$RR/d50-bytes-start" && echo "same size"     # same size
find "$BASE/data50m" | wc -l | cmp -s - "$RR/d50-files-start" && echo "same files"       # same files
stat -c '%U %a' "$BASE/data50m"                               # lodestar-pilot 700
rm -rf "${S:?}/data" "${S:?}/witness" "${S:?}/secrets" "${LT:?}"
systemctl stop recovery-stop.timer recovery-disk.timer
rm -f /etc/lodestar-bench/paused
date -u +%FT%TZ > "$RR/resumed"
```

**Within 6 minutes,** check that the loop is back, as at 50M (`docker ps -q --filter ancestor=lodestar-bench-runner` prints one id).

**Keep** `$RR`, the clone `$S/src` and the image `lodestar-recovery:pinned`. A later entry names what to drop. The copy (with any `pre-v<N>.db` snapshot in it), its secrets and the leak test's folder are gone. `samples.jsonl` holds only the listed series' values and times.

## What the report holds

`recovery.py report` reads `samples.jsonl`, `watch.json` and the two count files, and prints one JSON object.
- **Rates are measured from the first scrape after the warm-up to the last.** Counters are differences over that window. A counter that goes down means a restart, and the report says `STOP` for it.
- **`scrapes` and `skipped_scrapes`:** 144 is a full window. A scrape that took longer than its slot skips the slots it overran, and `skipped_scrapes` counts them. A last line of `samples.jsonl` cut short by a stop is left out; any other unreadable line makes the report a `STOP`.
- **`counts_start`, `counts_end`, `counts_change`:**
  - `torrents`: stored torrents;
  - `files_partial`: rows with a partial file list;
  - `imported_unverified`: imports whose quality isn't verified (by the store's own read rule: a legacy import with a positive `info_size` reads as verified);
  - `wanted_upper`: the feeder's own predicate (`crates/store/src/wanted.rs` `WANTED`) less its three exclusions by hash (a private source's item, a tombstone, a quarantine row). That's an upper bound on what it can queue.
- **`measured`:**
  - `upgraded`, `upgraded_per_hour`, `upgraded_per_day`: from `verify_feed_upgraded_total`;
  - `lost` and `lost_per_hour`, by reason: from `verify_feed_lost_total{reason}` (`no_metadata`, `queue_full`);
  - `queued`, by way: from `verify_feed_queued_total{via}` (`sighting`, `sweep`);
  - `fetch_wanted_lost`: the fetch pool's side of the same losses;
  - `no_metadata_share`: lost for no metadata over all the feeder's ended fetches (upgraded plus no metadata). It's the measured share of rows a lookup didn't recover, and the estimate of the share likely never recoverable. A row the walk lost comes round again only on the next pass, 30 days later;
  - `in_flight` and `wanted_lookups`: mean and peak of the gauges;
  - `walk`: ids the walk read per hour (a new pass counts the old pass's tail to its highest id, then the new pass's start), new passes begun, and how far the last pass got;
  - `crawl`: new verified torrents from the network per hour, fetch attempts per hour, the share that succeeded, and the fetch queue's mean and peak;
  - `free_gib_low`: the lowest free space a scrape saw;
  - **`remaining`, `days_to_clear`, `remaining_upgrades_expected`:**
    - `remaining` is `wanted_upper` at the end;
    - `days_to_clear` is the days the feeder would take to end a fetch for each of those rows, at the measured rate of ended fetches per day;
    - `remaining_upgrades_expected` is how many of those rows the measured share would upgrade.

## Report template

Numbers only, as the 50M sheet's rules say: no path, address, name, hash or 12-digit number, and sizes in GiB. Attach `recovery.json` once it printed with `report 0`.

```
Recovery-rate run, testerbox
Commit:                                <SHA>
Image:                                 <image id>, build <exit code>, <min>
Bench loop paused / resumed:           <UTC> / <UTC>
data50m:                               <GiB>; size, files, owner and mode the same at start and end: yes|no
Copy:                                  <GiB> at start / <GiB> at end; copy <s>
Free space at step 2 / low / end:      <GiB> / <GiB> / <GiB>   (floor <GiB>)
VPN login (owner):                     <UTC>; wg0.conf root 600, size over 0: yes|no
Leak test, first:                      <exit>, <n> ok, fail lines: <names or none>, skip lines: <names or none>
Guard held / released / rules after:   ok|fail / ok|fail / <INPUT count> <mangle count>
Store / build schema; snapshot:        <n> / <n>; pending yes|no (<GiB> snapshot)
Index version:                         <SCHEMA_VERSION> / <TOKENIZER_VERSION>
Lodestar started / healthy:            <UTC> / <UTC>, start-up <s>
Measured window:                       <UTC> to <UTC>, <h>; scrapes <n>; skipped <n>; dropped lines <n>
Stopped:                               none | <reason from watch.json, or backstop, or disk>
Counts start:                          torrents <n>, partial <n>, imports unverified <n>, wanted ≤ <n>
Counts end:                            torrents <n>, partial <n>, imports unverified <n>, wanted ≤ <n>
Upgraded:                              <n>; <n>/h; <n>/day
Lost, no metadata / queue full:        <n> (<n>/h) / <n> (<n>/h)
Queued, sighting / sweep:              <n> / <n>
No-metadata share:                     <0.0000>
In flight / wanted lookups (mean, max): <n>, <n> / <n>, <n>
Walk:                                  <ids/h>; new passes <n>; last pass <share> done
Crawl:                                 new verified <n>/h; fetch attempts <n>/h; success share <0.0000>
Remaining / days to clear / expected upgrades: <n> / <days> / <n>
Leak test, second:                     <exit>, <n> ok, fail lines: <names or none>
```

## Files

- **`recovery.py`:** the collector.
  - `count` reads the four counts with SQLite's read-only mode.
  - `versions` reads the store's schema version and the build's newest.
  - `watch` checks the containers, their Docker events and `wg0`'s counters every minute, and scrapes every 10 minutes from `--start` to `--until`. A change, an event, a failed scrape or a signal (TERM, HUP, INT) ends it as a stop, and `watch.json` records why.
  - `report` derives the aggregates and checks its own output for hashes, addresses, host:port pairs, paths and 12-digit numbers.

  It uses Python's standard library only. Run it with `python3 -I`.
- **`run.sh`:** step 7. It's built from `block-lib.sh`'s reviewed functions (`endpoint_read`, `host_guard_rule`, `host_guard_hold`, `host_guard_held`, `host_guard_release`, `data_dirs_ready`, `stop_lodestar`, `network_parent_ok`, `same_netns`) and Compose. Its output is fixed names only.
- **`test_recovery.py`:** its tests. They cover:
  - the scrape parser: only the listed series and label values, a dropped line for any other label or value, `NaN`, the prefix, and a timestamp;
  - the watch: a scrape every 10 minutes from the warm-up's end, the scrapes a late one skips, each change a stop (gluetun or Lodestar replaced, a restart, a new main process, unhealthy, not running), an event between two checks with each window starting where the last ended, `wg0` missing or its counters going down, a failed scrape, a scrape with none of the series, and a signal, with `watch.json` written whole;
  - the Docker calls: the events asked for both containers and the listed kinds, unreadable events, and the pid read by inspect;
  - the versions: a migration pending, none pending, a store newer than the build, and this repository's own `schema.rs`;
  - the counts over a fixture store (partial, verified by quality, a legacy import, no quality row, a private row, a crawled one), and a missing store;
  - the derived numbers over 24 h of fixture scrapes, the walk across a new pass with the old pass's tail, a counter that goes down, too few scrapes, and no rate;
  - a cut last line of `samples.jsonl` skipped, and any other unreadable line a stop;
  - that a full report is clean, that each banned kind is found, and that an unclean report is withheld;
  - `run.sh`'s syntax, and its order: the fired check ahead of the guard, the trap ahead of the guard, the guard ahead of Lodestar, the clock from healthy, Lodestar stopped ahead of the guard's release, and an iptables error never read as released.

  Run them with `python3 -I test_recovery.py` in this folder.
