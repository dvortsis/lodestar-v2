# The recovery-rate run on testerbox

**What this measures:** how fast the verify feeder upgrades imported torrents whose metadata isn't verified, on the 50M store, over one 24 h DHT run through a VPN.
- In the 1M pilot, about 86% of the owner's Bitmagnet torrents came in with a partial file list (`FILES_PARTIAL`), almost all with none. File search can't match them until the verify feeder (X-import-verify-refetch, `docs/metrics.md` "Verify feeder") fetches their info dicts.
- The owner wants the real recovery rate to decide whether name-only search is acceptable for most of the library, or whether CR-3 and IMP-07 move earlier.

**Who runs it:** testerbox's session, at testerbox's console, one step at a time, under a run entry from the runner in testerbox's inbox.
- **The run waits for that run entry.** Nothing here starts without it. The entry names two commits of `main`, one for the image and one for this sheet, and the Legal Notice version to accept.
- **The owner's decision (2026-12-19, and again on 2026-12-24):** testerbox may run this one DHT run, through a VPN the owner sets up on testerbox, with the leak test first. No other crawl runs there without a further owner decision.
- **It has two parts.** Steps 0 to 3 prepare the copy without a network and take most of a day. Steps 4 to 7 are the run, and start on the runner's word, right after or some days later.
- **The owner has nothing to do while the VPN connection is up,** and it stays up between runs (`docs/owner-decisions.md` §2.133). Only a lost connection needs the owner's login (step 4).

**Files in this folder:**
- `recovery.py`: the collector (counts, checks, watch, report);
- `prepare.sh`: the preparation without a network (step 3);
- `crawl-copy.sh`: the crawl's own copy of the prepared store (step 3);
- `run.sh`: the guarded part of the run (step 6);
- `test_recovery.py`: their tests.

## Rules for this run

testerbox's standing limits, as at 50M (`../50m/README.md`, "Rules for this run"), with the changes this run needs.

- **Reports: counts, rates, times and sizes only.**
  - Never a torrent name, info hash, file path, raw log, database or binary.
  - Never a host path, address, port, server name or a number of 12 digits or more.
  - `recovery.py report` checks its own output for each of these and prints `{"withheld": <n>}` in its place when it finds one. A clean report prints the aggregates.
- **The VPN login, its key and its endpoint never go in a report, a file or a message.** The testerbox session never reads, prints or copies `secrets/wg0.conf`. It checks only its owner, mode and size. `run.sh` reads the endpoint from it for the host guard, and prints nothing of it.
- **No step here takes the VPN connection away.** Never remove the VPN container, `wg0.conf` or the stack's folder: only the owner can make them again.
- **Lodestar's DHT traffic goes only through the tunnel.** Lodestar runs in gluetun's network namespace, with gluetun's firewall and post-rules, the fleet's reviewed stack (`infra/fleet/steps/vm/compose.yaml`).
  - These files are used as they are: `compose.yaml`, `leak-test.sh` and `block-lib.sh`.
  - **The leak test runs at both ends of the run.** If the first one fails, nothing starts.
  - **One crawler per public IP:** testerbox's DHT traffic leaves only by its own VPN exit.
  - **The bench runner's job network and its drop rules to private ranges (§2.118) aren't touched.** The stack has its own Compose bridge.
- **The host guard is held for the whole run** (runner, step 0): `block-lib.sh`'s two rules for the VPN endpoint, from just after the first leak test to just ahead of the second. `run.sh` holds them, and releases them on any exit, unless Docker can't say that Lodestar has stopped: then they stay ("After a stop").
- **`data50m` isn't touched.** Later measurements need it as it is.
  - The preparation works on a copy, and the crawl on a copy of that one. Both are deleted at the end.
  - Root reads `data50m` once, for the copy. Its size and file count are compared at the start and at the end.
- **The image is built on testerbox** from the entry's image commit with the repository's own Dockerfile (runner), and never pulled.
- **Default config and filter packs.** The crawl and the verify feeder run as shipped: no switch or setting is changed. Only the preparation's own container has the DHT and the scrape off. `run.sh` checks that the run's doesn't.
- **Automatic updates are paused while a part runs.** One could restart Docker, which ends the run. `hold.sh` stops their timers and `back.sh` starts them again (step 1): between the two parts, at the end, and after every stop.
- **The bench loop stays paused, before, during and after.** Nothing in this sheet resumes it: that takes an entry of its own.
- **No backup runs by itself.** This build makes one only when `lodestar backup` is run, so nothing copies the store during the 24 h.
- **A gap is a stop. Never stitch runs.** These are all gaps:
  - gluetun or Lodestar stopping, restarting or being replaced;
  - gluetun or Lodestar turning unhealthy, even for a moment between two checks;
  - the tunnel interface `wg0` missing from gluetun's namespace, or its counters going down;
  - a failed scrape;
  - a counter that goes down.

  **The watch checks every minute:** both containers' state, the Docker events since its last check (a health change, a stop, a death, a kill, a restart, a start), and `wg0`'s counters. **Every 10 minutes** it scrapes. **The report** checks that no counter went down between scrapes.
- **Times are UTC throughout:** `date -u +%FT%TZ`.

## Time limits

| Part | Limit | Expected |
|---|---|---|
| 1. The two clones and the image build | 3 h | 30 to 90 min (a release build on 4 cores) |
| 2. The store's copy | 1 h | about 5 min (93 GiB at 436 MB/s) |
| 3. The preparation, to healthy | 6 h | about 20 min: a full snapshot of `lodestar.db`, then the migration |
| 3. The preparation, to the re-judge's end | **24 h** from its start | about 8 h: 46.8 million torrents at the 1,590 a second entry 3 measured beside a drain |
| 3. The crawl's copy | 1 h | 5 to 10 min |
| **The wait for the runner's word** | none | both copies stay as they are |
| 4 and 5. The look at the VPN connection, then the first leak test | 30 min | about 10 min |
| 6. Lodestar healthy | 30 min | under a minute |
| 6. Lodestar crawling | 10 min from healthy | a few minutes |
| 6. Warm-up, from healthy | 30 min | the crawl ramping up |
| 6. The measured run | **24 h, hard** | scrapes every 10 min, 144 in all |
| 7. The second leak test, the end counts and the clean-up | 1 h | about 20 min |

- **Two backstops stop what hangs.** They never resume the bench loop:
  - **step 1's, at 30 h:** the build, the copies and the preparation at their limits take 29 h;
  - **step 4's, at 29 h from its end:** the first leak test within 30 min (its own limit is 30 more), 30 min to healthy, 30 min of warm-up, the 24 h, and the second leak test. At every limit that's 26.5 h. A new start sets it again ("One more start").
- **The warm-up and the measured 24 h count from Lodestar's first healthy `/healthz`** (runner), and the watch's `--until` enforces the 24 h.

## Disk

**Step 2 needs `2 × size(data50m) + 125 GiB` free** (runner), **and either part stops below 75 GiB at any later check.** A disk watch checks every 5 minutes (step 1).

| Part | Size |
|---|---|
| The prepared copy of `data50m` | 93 GiB |
| The crawl's copy of it | 93 GiB |
| 24 h of growth: new crawled torrents, upgraded file lists, index merges and the write-ahead log | up to 50 GiB planned |
| The stop | 75 GiB |
| **Floor at step 2** | **about 311 GiB** |

- **The migration's snapshot fits in the same floor.** A store older than the build takes a full snapshot of `lodestar.db` (`VACUUM INTO lodestar.pre-v<N>.db`, 31 GiB) in its data folder on the first start, then migrates. `prepare.sh` deletes it once its checks have passed, ahead of the crawl's copy.
- **Step 0 asks for 25 GiB more,** about 336 GiB: the clones, the image and its build cache come out of the same disk. Step 2 measures after they're there, and prints what Docker holds.
- **What the preparation adds to its copy counts twice against the 50 GiB of growth,** because the crawl's copy holds it too. The preparation's own part is spent by then, so the check ahead of the crawl's copy is step 2's floor again, less the copy that's there by then.
- **testerbox had 344 GiB free on 2026-12-24.** Under a floor, report it: the runner decides. Nothing is deleted or pruned to make room.

## Stop rules

Any of these is a stop. Do what "After a stop" says, report it and wait for the runner. Nothing is retried but the one new start below, and no permission is loosened to get past a check.
- a preflight check that doesn't give the expected result (step 0);
- a clone not at its pinned commit, or any part of its path not root's and root-only (step 1);
- an image build that fails;
- a copy with another file count or size than `data50m` (step 2), or free space under the floor there, or under 75 GiB at any later check;
- `data50m`'s size, file count, owner or mode differing between the start and the end;
- `wg0.conf` not root's, not mode 600, or empty (step 4);
- a leak test that doesn't exit 0 with `ok leak_test` as its last line;
- any `fail` line from `prepare.sh`, `crawl-copy.sh` or `run.sh`. Among them: a Legal Notice of another version than the entry's, a re-judge that isn't done in 24 h, a backstop or a disk watch that isn't set, automatic updates that aren't paused, a verify feeder that moved during the preparation, a copy that isn't the prepared one, and a crawler that fetches nothing;
- the watch ending with a `stopped` reason, or the backstop or disk watch firing (checked ahead of steps 3 to 6, and by both scripts);
- a store schema newer than the build.

**A batch the re-judge fails or skips isn't a stop.** Lodestar tries it again or comes back to it, and the preparation ends only once every torrent is judged. Both counts go in the report.

### After a stop

1. **`fail lodestar_stopped` in `run.log`: this comes first, at once.** Docker couldn't say that Lodestar is down, so it may still crawl. `run.sh` has kept the host guard on and tried to stop gluetun, which is Lodestar's only network. Look, and stop it:

   ```sh
   docker kill lodestar; docker inspect -f '{{.State.Running}}' lodestar      # false
   ```

   Until that reads `false`, change nothing else, and tell the runner. Then release the guard:

   ```sh
   bash -c '. "$1/block-lib.sh"; host_guard_release' _ "$S"
   iptables -S INPUT | grep -c lodestar-leak-host; iptables -t mangle -S POSTROUTING | grep -c lodestar-leak-host   # 0 and 0
   ```

2. **Bring testerbox back** (from step 1 on; the backstop and the disk watch do it themselves). It stops this sheet's two timers and starts the automatic updates' timers again:

   ```sh
   sh "$RR/back.sh"
   systemctl list-timers 'apt-daily*' --no-pager              # the timers in $RR/timers
   systemctl list-timers 'recovery-*' --no-pager              # none
   ```

3. **Report,** with every line of the part's log that isn't `ok`. The copies, the logs and the containers stay as they are for the runner.

### One more start

**The prepared copy is never started,** so a run that ends before it crawls costs minutes, not a day. testerbox's session may do this **once, without asking.** The block pauses testerbox again, because "After a stop" ended the pause, and then checks all of this itself:
- the new start isn't used yet;
- it's less than 2 h 30 since step 4, by the age of `$RR/ready`;
- neither the backstop nor the disk watch has fired;
- every `fail` line in `run.log` is one of these seven, and there is one: `endpoint_valid`, `gluetun_present`, `gluetun_healthy`, `data_dirs` (Lodestar was never started), `lodestar_running`, `lodestar_healthy`, `lodestar_crawling` (it ran in the tunnel and didn't get to crawl);
- nothing is left behind: Lodestar was never started, or it stopped, and a guard that was held is released.

**Every other end is a stop.** `network_parent` and `gluetun_kept` always end the run, because Lodestar may have run outside the tunnel. So does `lodestar_started`, which comes before that's checked.

```sh
sh "$RR/hold.sh" 29
systemctl list-timers 'recovery-*' --no-pager                # two timers; recovery-stop left ≈ 29h
n="$RR/first-start"; log="$RR/run.log"; said() { grep -q "$1" "$log"; }
may_start() {
  [ ! -e "$RR/backstop-fired" ] && [ ! -s "$RR/disk.log" ] && [ -e "$RR/ready" ] && [ $(($(date +%s) - $(stat -c %Y "$RR/ready"))) -lt 9000 ] &&
    said '^fail ' && ! grep '^fail ' "$log" | grep -Evqx 'fail (endpoint_valid|gluetun_present|gluetun_healthy|data_dirs|lodestar_running|lodestar_healthy|lodestar_crawling)' &&
    { said '^ok lodestar_stopped$' || ! said 'lodestar_'; } && { ! said '^ok guard_held$' || said '^ok guard_released$'; }
}
if [ -e "$n" ]; then echo "used already: stop"; sh "$RR/back.sh"
elif ! may_start; then echo "no new start: stop"; sh "$RR/back.sh"
elif systemctl is-active apt-daily.timer apt-daily-upgrade.timer apt-daily.service apt-daily-upgrade.service | grep -Evqx 'inactive|failed|unknown'; then
  echo "wait for the updates to end, then run this block again"
else
  install -d -m 0700 "$n" && echo "the one new start" &&     # the one new start
    for f in run.log leak1.log crawling.json; do [ ! -e "$RR/$f" ] || mv -- "$RR/$f" "$n/"; done
  docker rm lodestar 2>/dev/null                             # lodestar, or nothing if it was never made
  bash "$S/src/$P/crawl-copy.sh" "$S" "$RR" "$(cat "$RR/image-id")"    # ok crawl_copy
fi
```

- **`used already: stop`, `no new start: stop` or a `fail` line** is a stop. The first two have ended the pause already.

Then step 5 from its start, whose 30 minutes don't count here, and step 6. **The leak test has to pass again.** If it doesn't, or the new start ends too, it's a stop: another one takes the runner's word. The report names both starts.

### Starting over

**Only on the runner's word,** and after "After a stop". It removes the two copies and what belongs to them, keeps the old results beside the new ones, and goes on at step 1's stack files. The clones and the image stay, as long as the run entry's two commits do. The VPN container and its key stay.

```sh
systemctl is-active recovery-prepare recovery-run recovery-leak1 recovery-leak2 | grep -c '^active'      # 0
docker rm lodestar recovery-prepare; docker network rm recovery-prepare       # an error for each that's gone already is fine
docker ps -a --format '{{.Names}}' | grep -Ex 'lodestar|lodestar-docker-proxy|recovery-prepare' || echo "no containers of the run"   # stop if it lists one
rm -rf -- "${S:?}/prepared" "${S:?}/data" "${S:?}/witness" "${S:?}/prepare" "${LT:?}"
old="$RR/old-$(date -u +%Y%m%dT%H%M%SZ)"; install -d -m 0700 "$old"
for f in "$RR"/*; do case "${f##*/}" in old-*|image-id|build.log|timers|*.sh) ;; *) mv -- "$f" "$old/" ;; esac; done
systemctl reset-failed 'recovery-*' 2>/dev/null; ls "$RR"    # image-id, build.log, timers, the five .sh files, and old-…
sh "$RR/hold.sh" 30
```

## Step 0: preflight

Everything below runs in a root shell (`sudo -i`) at testerbox's console.

1. **Set the names, and check the ground.** Set them again in every new shell; the checks run once, now:

   ```sh
   REPO=<testerbox's clone>
   BASE=<the 50M sheet's BASE>
   IMAGE_SHA=<the image's commit of main, from the run entry>    # 40 hex digits
   SHEET_SHA=<the sheet's commit of main, from the run entry>    # 40 hex digits
   NOTICE=<the Legal Notice version, from the run entry>
   S=/opt/lodestar-recovery            # the stack: it holds the VPN connection, and stays
   RR=/opt/lodestar-recovery-report    # the reports
   LT=/opt/lodestar-recovery-leaktest  # the leak test's own work folder
   P=docs/operations/imports/pilots/recovery
   ```

   ```sh
   test -z "$(ls -d "$S/src" "$S/image-src" "$S/prepared" "$S/data" "$S/witness" "$S/prepare" "$RR" "$LT" 2>/dev/null)" && echo "fresh"    # fresh
   stat -c '%U %a' "$S/secrets/wg0.conf"                          # root 600. Never read, print or copy it
   docker inspect -f '{{.State.Health.Status}}' gluetun           # healthy
   stat -c '%U %a' / /opt                                         # root 755, twice
   stat -c '%U %a' "$BASE/data50m"                                # lodestar-pilot 700
   test "$(df --output=target "$BASE/data50m" | tail -1)" = "$(df --output=target /opt | tail -1)" && echo "one filesystem"
   test -e /etc/lodestar-bench/paused && test -z "$(docker ps -q --filter ancestor=lodestar-bench-runner)" && echo "loop paused"   # loop paused
   docker ps -a --format '{{.Names}}' | grep -Ex 'lodestar|lodestar-docker-proxy|recovery-prepare' || echo "no containers of the run"
   pgrep -x lodestar || echo none                                 # none
   K=$(du -s --block-size=1G "$BASE/data50m" | cut -f1); F=$(df -BG --output=avail /opt | tail -1 | tr -dc 0-9)
   echo "free ${F} GiB, needed $((2 * K + 150)) GiB"; test "$F" -ge $((2 * K + 150)) && echo "room to build"   # room to build
   command -v curl iptables python3 jq tcpdump git awk            # seven paths
   v=$(docker compose version --short); printf '%s\n' 2.23.1 "$v" | sort -V -C && echo "compose $v"   # compose 2.23.1 or later
   install -d -m 0700 -o root -g root "$RR"
   ```

   - **Stop if** any line differs, including when one of those containers exists, running or not. Report its name. Don't remove it: the run entry says what an earlier run left and what goes.
   - **The two lines on `wg0.conf` and `gluetun` are the one exception.** If they differ, do what step 4 says about a connection that isn't up. If it's lost, tell the runner now, and go on: steps 1 to 3 don't need it.
   - `one filesystem` matters because the floor is measured on `/opt`. If it doesn't print, report it: the runner rules on the floor.
   - **The bench loop is paused already,** and this sheet doesn't pause or resume it.

## Step 1: the pause, the two clones and the image

**Write the commands that pause testerbox and bring it back.**
- **`hold.sh HOURS`** sets the backstop, which stops whichever part runs after that many hours, and the disk watch, which stops it if free space falls under 75 GiB. It also stops the automatic updates' timers.
- **`back.sh`** takes all three away again. It starts only the update timers that ran before.

```sh
systemctl list-timers apt-daily.timer apt-daily-upgrade.timer --no-pager --no-legend | grep -o 'apt-daily[a-z-]*\.timer' | sort -u > "$RR/timers"; cat "$RR/timers"
cat > "$RR/back.sh" <<EOF
#!/bin/sh
systemctl stop recovery-stop.timer recovery-disk.timer 2>/dev/null
[ ! -s "$RR/timers" ] || systemctl start \$(cat "$RR/timers")
EOF
cat > "$RR/stop.sh" <<EOF
#!/bin/sh
# Stops whichever part runs, then brings testerbox back.
systemctl stop recovery-prepare.service recovery-run.service 2>/dev/null
docker stop -t 60 lodestar recovery-prepare 2>/dev/null
/bin/sh "$RR/back.sh"
EOF
cat > "$RR/backstop.sh" <<EOF
#!/bin/sh
date -u +%FT%TZ > "$RR/backstop-fired"
/bin/sh "$RR/stop.sh"
EOF
cat > "$RR/disk.sh" <<EOF
#!/bin/sh
free=\$(df -BG --output=avail /opt | tail -1 | tr -dc 0-9)
case "\$free" in ''|*[!0-9]*) free=0 ;; esac            # an unreadable df is a stop
[ "\$free" -lt 75 ] || exit 0
echo "\$(date -u +%FT%TZ) free \${free} GiB: stopped" >> "$RR/disk.log"
/bin/sh "$RR/stop.sh"
EOF
cat > "$RR/hold.sh" <<EOF
#!/bin/sh
# hold.sh HOURS: until back.sh runs, or the backstop after HOURS
hours=\${1:?hours}
systemctl stop recovery-stop.timer recovery-disk.timer 2>/dev/null
systemctl reset-failed recovery-stop.service recovery-disk.service 2>/dev/null
systemd-run --collect --on-active="\${hours}h" --unit=recovery-stop /bin/sh "$RR/backstop.sh" || exit 1
systemd-run --collect --on-active=5min --on-unit-active=5min --unit=recovery-disk /bin/sh "$RR/disk.sh" || exit 1
systemctl stop apt-daily.timer apt-daily-upgrade.timer
EOF
```

**Pause testerbox:**

```sh
sh "$RR/hold.sh" 30
systemctl list-timers 'recovery-*' --no-pager             # two timers; recovery-stop left ≈ 30h
systemctl is-active apt-daily.timer apt-daily-upgrade.timer apt-daily.service apt-daily-upgrade.service   # inactive, four times; or wait for a service to end
```

**From here on, a stop ends with `sh "$RR/back.sh"`** ("After a stop").

**Two clones, only root can write to them.** `pia-login.sh` runs its WireGuard step as root from its own checkout, and the scripts here and the stack's run as root. So everything root runs comes from `$S/src`, at the sheet's commit. `$S/image-src` is the image's commit: it's built from, and read for its versions, and nothing in it is run.

```sh
git -C "$REPO" fetch --quiet origin main                     # the one network use outside the run: this repository
install -d -m 0755 -o root -g root "$S"
clone() { git clone --quiet --no-hardlinks "$REPO" "$1" && git -C "$1" checkout --quiet --detach "$2" &&
  test "$(git -C "$1" rev-parse HEAD)" = "$2" && chown -R root:root "$1" && chmod -R go-w "$1" && echo "at the pin"; }
clone "$S/src" "$SHEET_SHA"                                  # at the pin
clone "$S/image-src" "$IMAGE_SHA"                            # at the pin
stat -c '%U %a' / /opt "$S" "$S/src" "$S/image-src"          # root 755, five times
find "$S/src" "$S/image-src" \( ! -user root -o -perm /022 \) ! -type l | wc -l    # 0
```

**The image,** from the repository's own Dockerfile. Its build fetches the pinned base images and packages the Dockerfile names (runner). Nothing else is fetched.

```sh
cd "$S/image-src"
docker build -f packaging/docker/Dockerfile --build-arg REVISION="$IMAGE_SHA" -t lodestar-recovery:pinned . \
  > "$RR/build.log" 2>&1; echo "build $?"                    # build 0
docker image inspect -f '{{.Id}}' lodestar-recovery:pinned | tee "$RR/image-id"   # sha256:<64 hex>
cd /
```

- `build.log` stays on testerbox. Report the exit code, the build's time and the image id.

**The stack's files,** the fleet's reviewed ones, copied as root from the sheet's clone, unchanged:

```sh
install -o root -g root -m 0644 "$S/src/infra/fleet/steps/vm/compose.yaml" "$S/src/infra/fleet/steps/vm/block-lib.sh" "$S/"
install -o root -g root -m 0755 "$S/src/infra/fleet/steps/vm/leak-test.sh" "$S/"
install -d -o root -g root -m 0755 "$LT"
install -o root -g root -m 0644 "$S/compose.yaml" "$S/block-lib.sh" "$LT/"
for f in compose.yaml block-lib.sh leak-test.sh; do cmp -s "$S/$f" "$S/src/infra/fleet/steps/vm/$f" && echo "same $f"; done   # same, three times
```

- **The leak test has its own work folder** (`$LT`), never the stack. It installs its work folder's `compose.yaml` into the stack, and the copy fails when both are one folder (`infra/dev-vm/linux-aws.md`).

## Step 2: the copy

The copy is made with no server running. `data50m` is only read.

```sh
grep -hE 'pub const (SCHEMA|TOKENIZER)_VERSION' "$S/image-src/crates/search/src/schema.rs" | tee "$RR/index-version"   # the version the run entry names
K=$(du -s --block-size=1G "$BASE/data50m" | cut -f1); D=$(du -s --block-size=1G "$BASE/data50m/lodestar.db" | cut -f1)
F=$(df -BG --output=avail /opt | tail -1 | tr -dc 0-9)
echo "data50m ${K} GiB, snapshot ${D} GiB, free ${F} GiB, floor $((2 * K + 125)) GiB"
docker system df                                              # sizes only: report them
echo $((2 * K + 125)) > "$RR/floor-gib"; test "$F" -ge "$(cat "$RR/floor-gib")" && echo "over the floor"       # over the floor
size() { find "$1" -type f -printf '%s\n' | awk '{ n++; b += $1 } END { printf "%d files, %.0f bytes\n", n, b }'; }
size "$BASE/data50m" > "$RR/d50-start"
cp -a "$BASE/data50m" "$S/prepared"; echo "copy $?"           # copy 0
size "$S/prepared" | cmp - "$RR/d50-start" && echo "a whole copy"        # a whole copy
size "$BASE/data50m" | cmp - "$RR/d50-start" && echo "data50m the same"  # data50m the same
stat -c '%U %a' "$BASE/data50m"                               # lodestar-pilot 700
chown -R -h 65532:65532 "$S/prepared"                         # Lodestar's account in the image
find "$S/prepared" ! -user 65532 | wc -l                      # 0
python3 -I "$S/src/$P/recovery.py" fold "$S/prepared/lodestar.db"   # {"folded": true} or false
python3 -I "$S/src/$P/recovery.py" versions "$S/prepared/lodestar.db" "$S/image-src/crates/store/src/schema.rs" | tee "$RR/versions.json"
```

- **A copy that isn't whole is a stop:** `copy 0` and `a whole copy` have to print, ahead of the `chown`. `d50-start` stays on testerbox.
- **The copy is handed to Lodestar's account (65532) as a whole.** Lodestar hands its data folder over only when the folder itself has another owner, and `prepare.sh` makes the folder its own. So the files inside have to be 65532's first.
- **`fold`** writes the store's write-ahead log into it, on the copy only. A server that stops cleanly can still leave one, and the later checks read the store without it.
- **`versions.json`** holds the store's schema version, read from the copy, and the build's newest, from the image's `crates/store/src/schema.rs`. `pending: true` means the first start takes a snapshot and migrates.
- **`index-version` has to be the one the entry names.** A newer one would rebuild the search index during the run.

## Step 3: the preparation, without a network

**Why:** the image's filter core is newer than the one `data50m` was judged by, so the first start judges every stored torrent again, for hours. During the 24 h, that would be measured instead of the crawl. So it happens here, ahead of the run.

First, nothing has fired (a stop if this doesn't print):

```sh
fired() { test ! -e "$RR/backstop-fired" && test -e /etc/lodestar-bench/paused && test ! -s "$RR/disk.log" && echo "nothing fired"; }
fired                                                        # nothing fired
```

```sh
systemd-run --unit=recovery-prepare -p TimeoutStopSec=720 -p StandardOutput=truncate:"$RR/prepare.log" -p StandardError=append:"$RR/prepare.log" \
  bash "$S/src/$P/prepare.sh" "$S" "$RR" "$(cat "$RR/image-id")" "$IMAGE_SHA" "$S/image-src" "$NOTICE"
sleep 60; cat "$RR/prepare.log"                              # ok prepare_healthy after the snapshot; then ok setup_done
```

**After `ok setup_done` the log is silent for hours,** while the re-judge runs. Look every 30 minutes, and every 5 until `ok setup_done`:

```sh
systemctl is-active recovery-prepare                         # active
cat "$RR/disk.log" 2>/dev/null; df -h /opt | tail -1         # no line from disk.log
```

`prepare.sh` (in this folder):
1. reads the copy's schema, its core version and the verify feeder's place;
2. deletes the copy's `auth.json`. The import driver's password stands in this repository, and the copy goes online later. `data50m`'s own file isn't read or touched;
3. starts the image on the copy, on a Docker network with no way out, **with the DHT and the scrape off**. With the DHT on and nobody to reach, the verify feeder would try the first imports in vain and save its place behind them, and the crawl would start there;
4. waits for healthy, then does the first-run setup: the Legal Notice version the entry names and no other, and a random password in a root-only file that's deleted at the end;
5. waits until the re-judge has judged every torrent and the index holds them all, for 24 h at most. It counts the batches that failed or were skipped, and rides out an answer that doesn't come;
6. stops Lodestar cleanly, checks its log says that every save worked, writes any write-ahead log it left into the store, and checks that the store is at the image's schema and core version, that no re-judge is left, and that the verify feeder hasn't moved;
7. deletes the migration's snapshot, reads the start counts, and seals the copy: one digest over every file's path, kind and mode, size, time and owner, and the image.

**When it has ended** (`systemctl is-active recovery-prepare` reads `inactive`):

```sh
cat "$RR/prepare.log"                                        # … ok settled, ok prepared, ok sealed
cat "$RR/state-before.json" "$RR/state-after.json" "$RR/counts-start.json"
docker ps -a --format '{{.Names}}' | grep -x recovery-prepare || echo "preparation gone"   # preparation gone
ls "$S/prepared" | grep -c 'pre-v'                           # 0
```

- **`ok sealed` is the only success.** Anything else is a stop. The preparation isn't run again on the same copy ("Starting over").
- **`"feed": {}` in both state files is as expected.** The verify feeder has never run on `data50m`, so it has no saved place. What matters is that both are the same.
- **`prepare-errors.log`, `prepare-server.log` and `crawl-copy-errors.log` can hold paths and addresses.** They stay on testerbox and never go in a report.
- **`counts-start.json`** holds four counts: stored torrents, partial file lists, imports not yet verified, and an upper bound on what the feeder can queue ("What the report holds", below). They're read after the re-judge, which can hold torrents back.

**Then the crawl's own copy, and testerbox back to normal for the wait:**

```sh
F=$(df -BG --output=avail /opt | tail -1 | tr -dc 0-9); K=$(du -s --block-size=1G "$S/prepared" | cut -f1)
test $((F + K + 2)) -ge "$(cat "$RR/floor-gib")" && echo "over the floor"   # over the floor (2 GiB for rounding)
bash "$S/src/$P/crawl-copy.sh" "$S" "$RR" "$(cat "$RR/image-id")"    # ok crawl_copy
df -BG --output=avail /opt | tail -1                         # the free space, for the report
du -s --block-size=1G "$S/data" | cut -f1 | tee "$RR/copy-gib-start"
sh "$RR/back.sh"
```

- **The crawl runs on `$S/data`, and `$S/prepared` is never started.** A start changes a copy, so a new start gets a new one ("One more start").
- **From here on nothing touches either copy,** for as long as the wait takes: no start, no count, no change of a file or its owner. `run.sh` starts nothing on a copy that isn't exactly the sealed one, with the image that prepared it. A reboot meanwhile does no harm.

**Report the preparation** (the template's first part), and message the runner that step 4 is ready.

## Step 4: the pause, and the VPN connection

**Wait for the runner's word.** Set the names of step 0 again if the shell is new. **Then pause testerbox:** an update that's running can take a while.

```sh
sh "$RR/hold.sh" 30
systemctl list-timers 'recovery-*' --no-pager             # two timers; recovery-stop left ≈ 30h
systemctl is-active apt-daily.timer apt-daily-upgrade.timer apt-daily.service apt-daily-upgrade.service   # inactive, four times; or wait for a service to end
```

**Once all four are `inactive`, look at the VPN connection:**

```sh
stat -c '%U %a %s' "$S/secrets/wg0.conf"                     # root 600 <a size over 0>
docker inspect -f '{{.State.Health.Status}}' gluetun         # healthy
```

**If both lines are as shown, the connection is up.** Nobody asks the owner for anything: go to "The end of step 4".

**If `gluetun` isn't healthy but the file is there, start it first.** After a restart of the machine it stays down by itself, although its key may still work. This waits up to 5 minutes:

```sh
docker start gluetun; for i in $(seq 30); do test "$(docker inspect -f '{{.State.Health.Status}}' gluetun)" = healthy && echo "up again" && break; sleep 10; done   # up again
```

**Only if the connection is lost** (no file, or no `up again`), report "a login is needed". If none comes within 2 hours, run `sh "$RR/back.sh"` and report that.

The owner then runs one command at testerbox, as soon as they can. The login has to come shortly ahead of the leak test: a key registered 17 min ahead of gluetun's first use got no handshake reply (`infra/dev-vm/linux-aws.md`).

**At testerbox's console:**

```sh
sudo /opt/lodestar-recovery/src/infra/dev-vm/pia-login.sh --run-dir /opt/lodestar-recovery
```

**Or from Windows PowerShell, over SSH** (replace `<you>` and `<testerbox>` with your login and testerbox's name or address):

```powershell
ssh -t <you>@<testerbox> "sudo /opt/lodestar-recovery/src/infra/dev-vm/pia-login.sh --run-dir /opt/lodestar-recovery"
```

- **It asks for your PIA username and password, and shows neither.** It picks a US WireGuard region and writes the WireGuard configuration to `/opt/lodestar-recovery/secrets/wg0.conf`, readable by root only.
- **The login isn't kept, but the connection is:** without `--keep`, the login is deleted when the script ends. The key stays, for this run and later ones.
- **`--run-dir`** is checked by the script itself. It refuses unless `/opt/lodestar-recovery` and every folder above it are owned by root and writable by root only.
- **`OK: WireGuard configuration written (root only). The login is deleted.`** is a success. Anything else: tell testerbox's session the exit code, never the login.

**Then testerbox's session checks only the file's owner, mode and size:**

```sh
stat -c '%U %a %s' "$S/secrets/wg0.conf"                     # root 600 <a size over 0>
```

### The end of step 4

**With the connection up, set the backstop again, straight away,** so that it counts from here, and note the time:

```sh
touch "$RR/ready"
sh "$RR/hold.sh" 29
systemctl list-timers 'recovery-*' --no-pager             # two timers; recovery-stop left ≈ 29h
```

## Step 5: the first leak test

Within 30 minutes of step 4's end. The test takes the tunnel down for a few minutes and makes the VPN container again, with the same key. First, nothing has fired (a stop if this doesn't print):

```sh
test ! -e "$RR/backstop-fired" && test -e /etc/lodestar-bench/paused && test ! -s "$RR/disk.log" && echo "nothing fired"   # nothing fired
```

It runs as a background unit (several minutes), as in `infra/dev-vm/linux-aws.md`:

```sh
systemctl reset-failed recovery-leak1 2>/dev/null || true
systemd-run --unit=recovery-leak1 -p StandardOutput=truncate:"$RR/leak1.log" -E LODESTAR_GLUETUN_RESTART=no \
  timeout 1800 bash "$S/leak-test.sh" "$LT" "$S"
systemctl is-active recovery-leak1; tail -n 3 "$RR/leak1.log"   # poll until inactive or failed
tail -n 1 "$RR/leak1.log"                                    # ok leak_test
systemctl show -p ExecMainStatus --value recovery-leak1      # 0
docker inspect -f '{{.State.Health.Status}}' gluetun         # healthy
```

- **`LODESTAR_GLUETUN_RESTART=no`** (the fleet's setting for its arms): no gluetun comes back after a reboot without a fresh leak test. The test recreates gluetun with it, and step 6 starts Lodestar beside that same gluetun.
- **The log holds fixed names and counts only** (`ok|fail|skip <name>`, `count <name> <n>`). Report the number of `ok` lines, every `fail` and `skip` line, and the `count` lines.
- **Stop if** the last line isn't `ok leak_test`, the exit status isn't 0, or gluetun isn't healthy. Nothing starts. With `fail tunnel_started`, `fail tunnel_healthy` or `fail wireguard_handshake_never_completed`, the connection didn't come back: only the owner can log in again.

## Step 6: the run

`run.sh` (in this folder) runs as root under its own unit. It:
1. refuses if the backstop or the disk watch has fired or isn't set, the bench loop or the automatic updates aren't paused, or the copy isn't the sealed one with its image;
2. holds the host guard and checks both its rules are there;
3. starts Lodestar in gluetun's network namespace from the local image (`--pull never --no-deps`), and checks gluetun's container is the one the leak test left;
4. waits up to 30 min for `/healthz`, checking Lodestar runs and gluetun is the same all the while, and prints the start-up time (`count startup_s`);
5. **within 10 min of healthy, checks that it crawls:** the DHT and the scrape aren't switched off, the DHT has nodes, the verify feeder walks, fetch attempts rise between two looks, Docker calls the container healthy, and no re-judge has started. A look that fails is taken again. If it doesn't crawl by then, the run ends here;
6. from healthy, writes `healthy`, `start` (30 min later) and `until` (24 h after that) to `$RR` as epoch seconds, and runs `recovery.py watch` to `until`.

Whatever ends it, its EXIT trap stops Lodestar, releases the guard and checks both rules are gone. If Docker can't say that Lodestar is down, the guard stays on and gluetun is stopped ("After a stop").

**A copy serves one start.** Once `ok lodestar_started` stands in the log, `$S/data` has changed, and `run.sh` refuses it from then on. "One more start" says when a new copy may be started without asking.

First, nothing has fired (`run.sh` checks it too):

```sh
test ! -e "$RR/backstop-fired" && test -e /etc/lodestar-bench/paused && test ! -s "$RR/disk.log" && echo "nothing fired"   # nothing fired
```

```sh
systemctl reset-failed recovery-run 2>/dev/null || true
systemd-run --unit=recovery-run -p TimeoutStopSec=420 -p StandardOutput=truncate:"$RR/run.log" -p StandardError=append:"$RR/run.log" \
  bash "$S/src/$P/run.sh" "$S" "$RR" "$(cat "$RR/image-id")"
sleep 60; cat "$RR/run.log"                                  # ok copy_sealed, ok guard_held, ok lodestar_started; later ok lodestar_healthy, ok lodestar_crawling
date -u -d "@$(cat "$RR/start")" +%FT%TZ; date -u -d "@$(cat "$RR/until")" +%FT%TZ   # once healthy: the window
```

**While it runs,** look every 5 minutes until `ok lodestar_crawling`, then every hour:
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

- **`fail lodestar_stopped`:** "After a stop", at once.
- **`fail guard_released`, or a count other than 0, is a finding:** report it, then run `bash -c '. "$1/block-lib.sh"; host_guard_release' _ "$S"` and check the counts again.

## Step 7: the second leak test, the end counts, and the clean-up

**Only once `run.log` has `ok lodestar_stopped`.** Without it, nothing here runs ("After a stop").

**The second leak test,** with the guard released and Lodestar stopped, as in step 5:

```sh
systemctl reset-failed recovery-leak2 2>/dev/null || true
systemd-run --unit=recovery-leak2 -p StandardOutput=truncate:"$RR/leak2.log" -E LODESTAR_GLUETUN_RESTART=no \
  timeout 1800 bash "$S/leak-test.sh" "$LT" "$S"
systemctl is-active recovery-leak2; tail -n 1 "$RR/leak2.log"   # poll; then ok leak_test
```

- **A failed second test is a finding, not a stop of what follows:** the run's numbers stand, and the report says the second test failed and which names.

**The end counts and the report,** with no server running:

```sh
docker rm lodestar
docker ps -a --format '{{.Names}}' | grep -Ex 'lodestar|lodestar-docker-proxy' || echo "no containers of the run"
docker inspect -f '{{.State.Health.Status}}' gluetun          # healthy: it stays. Anything else: tell the runner, and leave it as it is
python3 -I "$S/src/$P/recovery.py" count --end "$S/data/lodestar.db" | tee "$RR/counts-end.json"
du -s --block-size=1G "$S/data" | cut -f1 | tee "$RR/copy-gib-end"
python3 -I "$S/src/$P/recovery.py" report "$RR" > "$RR/recovery.json"; echo "report $?"   # report 0
```

- **`report 1` with `{"withheld": <n>}`** means the report found something it may not carry. Don't send it. Report `n`; the runner asks for the next step.

**`data50m` and the clean-up:**

```sh
size() { find "$1" -type f -printf '%s\n' | awk '{ n++; b += $1 } END { printf "%d files, %.0f bytes\n", n, b }'; }
size "$BASE/data50m" | cmp - "$RR/d50-start" && echo "data50m the same"  # data50m the same
stat -c '%U %a' "$BASE/data50m"                               # lodestar-pilot 700
rm -rf -- "${S:?}/prepared" "${S:?}/data" "${S:?}/witness" "${S:?}/prepare" "${LT:?}"
sh "$RR/back.sh"
systemctl list-timers 'apt-daily*' --no-pager                 # the timers in $RR/timers
test -e /etc/lodestar-bench/paused && echo "loop still paused"   # loop still paused
date -u +%FT%TZ > "$RR/ended"
```

**Keep** `$RR`, the clones `$S/src` and `$S/image-src`, and the image `lodestar-recovery:pinned`. A later entry names what to drop. The VPN container and its key stay too. The copies and the leak test's folder are gone. `samples.jsonl` holds only the listed series' values and times.

## What the report holds

`recovery.py report` reads `samples.jsonl`, `watch.json` and the two count files, and prints one JSON object.
- **Rates are measured from the first scrape after the warm-up to the last.** Counters are differences over that window. A counter that goes down means a restart, and the report says `STOP` for it.
- **`scrapes` and `skipped_scrapes`:** 144 is a full window. A scrape that took longer than its slot skips the slots it overran, and `skipped_scrapes` counts them. A last line of `samples.jsonl` cut short by a stop is left out; any other unreadable line makes the report a `STOP`.
- **`counts_start`, `counts_end`, `counts_change`:** the start counts come from the preparation, so `counts_change` includes the start-up and the 30 minutes of warm-up. The measured rates don't.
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
-- the preparation --
Image commit / sheet commit:           <IMAGE_SHA> / <SHEET_SHA>
Image:                                 <image id>, build <exit code>, <min>
data50m:                               <GiB>; size, files, owner and mode the same at start and end: yes|no
Store / build schema; snapshot:        <n> / <n>; pending yes|no (<GiB> snapshot)
Index version:                         <SCHEMA_VERSION> / <TOKENIZER_VERSION>
Core version, before / after:          <n> / <n>
Preparation:                           start-up <s>, in all <s>; re-judge batches failed <n>, skipped <n>; every line of prepare.log that isn't ok: <names or none>
Verify feeder's place, before / after: the same: yes|no
Free space at step 2 / after ok crawl_copy: <GiB> / <GiB>   (floor <GiB>)
Counts start:                          torrents <n>, partial <n>, imports unverified <n>, wanted ≤ <n>
-- the run --
Bench loop paused throughout:          yes|no
New start used:                        no | yes: <why the first ended>
Updates paused / started again:        yes|no / yes|no
Copy:                                  <GiB> at start / <GiB> at end
Free space, low / end:                 <GiB> / <GiB>
VPN connection:                        up | started again | login by the owner at <UTC>; wg0.conf root 600, size over 0: yes|no
Leak test, first:                      <exit>, <n> ok, fail lines: <names or none>, skip lines: <names or none>
Guard held / released / rules after:   ok|fail / ok|fail / <INPUT count> <mangle count>
Lodestar started / healthy:            <UTC> / <UTC>, start-up <s>
Crawling within 10 min of healthy:     yes|no
Measured window:                       <UTC> to <UTC>, <h>; scrapes <n>; skipped <n>; dropped lines <n>
Stopped:                               none | <reason from watch.json, or backstop, or disk>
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
  - `count` reads the four counts, `state` the schema and core versions and the verify feeder's place, both with the server stopped and SQLite's read-only, immutable mode. A plain read-only open would leave root's own files beside the store, which Lodestar's account can't open. `fold` writes a copy's write-ahead log into its store first, because one that's left is a stop for both; after the run, `count --end` reads that log too.
  - `versions` reads the store's schema version and the build's newest.
  - `settle`, `prepared` and `seal` are step 3's wait, checks and seal; `crawling` is step 6's check. From Lodestar's log they take only how often a re-judge event stands in it.
  - `watch` checks the containers, their Docker events and `wg0`'s counters every minute, and scrapes every 10 minutes from `--start` to `--until`. A change, an event, a failed scrape or a signal (TERM, HUP, INT) ends it as a stop, and `watch.json` records why.
  - `report` derives the aggregates and checks its own output for hashes, addresses, host:port pairs, paths and 12-digit numbers.

  It uses Python's standard library only. Run it with `python3 -I`.
- **`prepare.sh`:** step 3. The first-run setup is `docs/soak/tools/cr_qual/qual.sh`'s.
- **`crawl-copy.sh`:** step 3's end, and a new start's. It checks that nothing runs and that the prepared copy is the sealed one, replaces `$S/data` with a copy of it, and checks the seal again.
- **`run.sh`:** step 6. Its check that Lodestar is down is `qual.sh`'s. It's built from `block-lib.sh`'s reviewed functions (`endpoint_read`, `host_guard_rule`, `host_guard_hold`, `host_guard_held`, `host_guard_release`, `data_dirs_ready`, `stop_lodestar`, `network_parent_ok`, `same_netns`) and Compose. Its output is fixed names only.
- **`test_recovery.py`:** its tests. They cover:
  - the scrape parser: only the listed series and label values, a dropped line for any other label or value, `NaN`, the prefix, and a timestamp;
  - the watch: a scrape every 10 minutes from the warm-up's end, the scrapes a late one skips, each change a stop (gluetun or Lodestar replaced, a restart, a new main process, unhealthy, not running), an event between two checks with each window starting where the last ended, `wg0` missing or its counters going down, a failed scrape, a scrape with none of the series, and a signal, with `watch.json` written whole;
  - the Docker calls: the events asked for both containers and the listed kinds, unreadable events, and the pid read by inspect;
  - the versions: a migration pending, none pending, a store newer than the build, and this repository's own `schema.rs`;
  - the preparation's checks: a write-ahead log written into the store, the state before and after, a feeder that moved, a re-judge that isn't due or never ends, one that fails and recovers, a server that doesn't answer for a while, the seal against each kind of change, and that no command leaves a file beside the store;
  - the crawl's check: held, paused, switched off, not healthy yet, or beside a re-judge, and one look that fails;
  - the counts over a fixture store (partial, verified by quality, a legacy import, no quality row, a private row, a crawled one), and a missing store;
  - the derived numbers over 24 h of fixture scrapes, the walk across a new pass with the old pass's tail, a counter that goes down, too few scrapes, and no rate;
  - a cut last line of `samples.jsonl` skipped, and any other unreadable line a stop;
  - that a full report is clean, that each banned kind is found, and that an unclean report is withheld;
  - **the three scripts as they run,** with stand-ins for Docker, `curl`, `iptables` and `systemctl`: a whole run of each, every check failing in turn, a signal halfway, the clean-up, the guard kept while Lodestar may still run, and a Lodestar that only a kill ends;
  - **the README's own commands, as written:** the pause, the way back, the backstop, the disk watch and the one new start;
  - `prepare.sh`'s syntax and order: the state read ahead of the start, no network but the internal one, the DHT and the scrape off, the checks ahead of the snapshot's removal, and the seal last;
  - `run.sh`'s syntax, and its order: the fired check and the seal ahead of the guard, the crawl's check ahead of the clock, the trap ahead of the guard, the guard ahead of Lodestar, the clock from healthy, Lodestar stopped ahead of the guard's release, and an iptables error never read as released.

  Run them with `python3 -I test_recovery.py` in this folder (about a minute). CI doesn't run them.
