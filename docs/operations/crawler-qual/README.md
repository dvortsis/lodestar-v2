# The crawler qualification run (G-cr-qual)

**What it decides:** whether round 1's faster crawl settings become 1.0's defaults (`docs/owner-decisions.md` §2.123 item 1). One crawl of 36 hours on testerbox, through the VPN, from an empty library.

**Who runs it:** testerbox's session, at testerbox's console, one step at a time, under a run entry from the runner. Nothing here starts without the entry. **The owner has nothing to do** while the VPN connection is up, and it stays up between runs (`docs/owner-decisions.md` §2.133). Only a lost connection needs the owner's login (step 4).

**The verdict comes from the tool,** not from a discussion: PASS, FAIL or NO VERDICT. Every rule was fixed before the run, in `docs/decisions/2026-12-22-X-cr-qual-sheet.md`.

| Line | Met when |
|---|---|
| New searchable torrents, 24 h mean | at least 100 a minute |
| New searchable torrents, every hour | at least 70 a minute |
| Discovery to searchable, in a backlog | half within 120 s |
| Discovery to searchable, without a backlog | 95 % within 600 s |
| Memory slope over hours 12 to 36 | upper 95 % bound at most 2.0 MiB/h |

**The rate and the latency are judged on hours 0 to 24,** and only memory needs the 12 hours after them. Twelve hours of memory can't tell a slope of 1.55 from 2.0. The crawl has to go on as before in those 12 hours: a pause or a changed setting is NO VERDICT, and with fewer than 70 torrents a minute stored over them, a memory slope under the limit doesn't count as met, which is NO VERDICT too. A slope over it stays a miss. The verdict also shows the slope over hours 12 to 24 and the growth for each 1,000 stored torrents, and judges neither (`docs/decisions/2026-12-27-X-cr-balanced-rate-36h.md`).

**A run whose rate can't pass any more ends early,** by itself, with a verdict of FAIL (`docs/decisions/2026-12-28-X-qual-fail-early.md`). The watch looks at each hour of the first 24 once it's closed. It ends the run when:
- an hour is under 70 a minute; or
- at least 6 hours are closed, and the hours left would have to average more than 1.25 times the best hour so far to bring the mean to 100. At the end of hour 24, a mean under 100 is enough.

The verdict's first line then says after which hour, and which of the two it was. What wasn't measured says "not measured". Hours 24 to 36 never end a run for their rate.

**The files** are in `docs/soak/tools/cr_qual/`:
- `qual.sh`: the dry run and the run;
- `watch.py`: stops the run at the first gap, or once its rate can't pass any more;
- `verdict.py`: the verdict;
- `crawl_changes.py`: for the runner, after the run ("After a PASS", below).

## Rules
- **Reports hold only what the tools print:** `ok`, `fail`, `saw`, `count` and `hour` lines, `verdict.md` and `verdict.json`. Never an address, a server name, a path, a torrent name, a raw log, a database or a binary. `$R/errors.log` stays on testerbox.
- **Nobody but the owner sees the VPN login.** The session checks only `wg0.conf`'s owner, mode and size.
- **No step here takes the VPN connection away.** Never remove the VPN container, `wg0.conf` or the stack's folder: only the owner can make them again.
- **All crawl traffic goes through the tunnel,** with the fleet's reviewed stack, its leak test at both ends and its host guard for the whole crawl.
- **A gap is a stop,** and runs are never stitched. The script stops by itself. Nothing is retried, and no check is loosened to get past it.
- **Nothing else works hard on testerbox** during the run, and nothing else uses the same VPN exit.
- **Nothing outside testerbox changes.** The run reads one public service, which answers with the caller's own address, from the machine and from inside the tunnel. The collector keeps only salted hashes of the answers.
- **Times are UTC.**

## Time and disk

**Steps 1 to 3 run ahead of the run,** and don't touch the VPN. The dry run is the script's first contact with the real image, so its result goes to the runner before anything crawls.

| Part | Time |
|---|---|
| Ahead of the run, steps 1 to 3: checks, clone, image build, dry run | 1 to 2 h, then testerbox goes back to its other work |
| Step 4: the pause, and a look at the VPN connection | a few minutes, once no bench job runs |
| Step 5: leak test, 60 min of warm-up, 36 h, leak test, verdict | about 38 h. A run that is too slow ends early: 2½ h at the soonest, for a first hour under 70, and from about 7½ h for the mean |
| Step 6: the clean-up | 10 min |

**Disk:** 60 GiB free on `/opt`'s disk at the start. The run stops below 10 GiB.

## Step 1: names, checks and the pause

Everything runs in a root shell (`sudo -i`). The run entry gives the first four values.

**Every later step starts with a line that loads these values again,** so a new shell works. In a new shell, run it before any other command too. If that line fails, stop: nothing else in the step is safe to run.

```sh
ENTRY=<G-cr-qual-n>
PRESET=<balanced or aggressive>
SHA=<the pinned commit, 40 hex digits>
NOTICE=<the Legal Notice version to accept>
S=/opt/lodestar-recovery       # the stack that holds the VPN connection
R=/opt/lodestar-qual-report    # the evidence
SRC=/opt/lodestar-qual-src     # the clone
test ! -e "$R" && test ! -e "$SRC" && test ! -e "$S/data" && test ! -e "$S/witness" && echo fresh   # fresh
stat -c '%U %a' / /opt "$S"                                                        # root 755, twice; then root 750 or 755
stat -c '%U %a' "$S/secrets/wg0.conf"                                              # root 600. Never read, print or copy it
docker inspect -f '{{.State.Health.Status}}' gluetun                               # healthy
docker ps -a --format '{{.Names}}' | grep -x lodestar || echo "no lodestar container"
pgrep -x lodestar || echo none                                                     # none
test -f /sys/fs/cgroup/cgroup.controllers && echo "cgroup v2"                      # cgroup v2
command -v curl iptables python3 tcpdump jq git flock                              # seven paths
python3 -c 'import sys; print(sys.version_info >= (3, 12))'                        # True
v=$(docker compose version --short); printf '%s\n' 2.23.1 "$v" | sort -V -C && echo "compose $v"
timedatectl show -p NTPSynchronized --value                                        # yes
free=$(df -BG --output=avail /opt | tail -1 | tr -dc 0-9); test "$free" -ge 60 && echo "free ${free} GiB"
```

**Stop if** a line differs or is missing. Don't remove a container or a folder you find: the runner says what goes. **One exception:** if only the lines on `$S`, `wg0.conf` or `gluetun` differ, do what step 4 says about a connection that isn't up. If it's lost, tell the runner now, and go on with steps 1 to 3, which don't need it.

**Write the commands that pause testerbox and bring it back.** The pause stops the bench loop and the automatic updates (an update can restart Docker, which would end the run). It also sets a backstop, which brings testerbox back by itself if the session is lost.

```sh
install -d -m 0700 -o root -g root "$R"
declare -p ENTRY PRESET SHA NOTICE S R SRC | sed 's/^declare -- //' > "$R/names"; cat "$R/names"   # the seven values
systemctl list-timers apt-daily.timer apt-daily-upgrade.timer --no-pager --no-legend | grep -o 'apt-daily[a-z-]*\.timer' | sort -u > "$R/timers"
cat > "$R/back.sh" <<EOF
#!/bin/sh
systemctl stop cr-qual-backstop.timer 2>/dev/null
systemctl start \$(cat "$R/timers")
rm -f /etc/lodestar-bench/paused
EOF
cat > "$R/backstop.sh" <<EOF
#!/bin/sh
touch "$R/backstop-fired"
systemctl stop cr-qual.service
docker stop -t 60 lodestar
/bin/sh "$R/back.sh"
EOF
cat > "$R/pause.sh" <<EOF
#!/bin/sh
# pause.sh HOURS: until back.sh runs, or the backstop after HOURS
hours=\$1
systemctl stop cr-qual-backstop.timer 2>/dev/null
systemd-run --collect --on-active="\${hours}h" --unit=cr-qual-backstop /bin/sh "$R/backstop.sh" || exit 1
install -m 600 /dev/null /etc/lodestar-bench/paused
systemctl stop apt-daily.timer apt-daily-upgrade.timer
EOF
```

**Pause testerbox:**

```sh
sh "$R/pause.sh" 8
docker ps -q --filter ancestor=lodestar-bench-runner                               # nothing, or wait for the job to end
systemctl is-active apt-daily.service apt-daily-upgrade.service                    # inactive, twice; or wait
```

If a bench job still runs after 60 minutes, stop: run `sh "$R/back.sh"` and report.

**If the backstop fires before step 5** (`$R/backstop-fired` exists), testerbox is already back at work and this attempt is over. Tell the runner. To start again, do step 6's clean-up, remove the evidence and the clone with `rm -rf /opt/lodestar-qual-report /opt/lodestar-qual-src`, and begin at step 1.

## Step 2: the root-only clone, the image and the stack's files

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
umask 022
install -d -m 0755 -o root -g root "$S"
git clone --quiet https://github.com/dvortsis/lodestar-v2.git "$SRC"
git -C "$SRC" checkout --quiet --detach "$SHA"
test "$(git -C "$SRC" rev-parse HEAD)" = "$SHA" && echo "at the commit"          # at the commit
find "$SRC" \( ! -user root -o -perm /022 \) ! -type l | wc -l                   # 0
cd "$SRC" && docker build -f packaging/docker/Dockerfile --build-arg REVISION="$SHA" -t lodestar-qual:pinned . > "$R/build.log" 2>&1; echo "build $?"; cd /
docker image inspect -f '{{.Id}}' lodestar-qual:pinned | tee "$R/image-id"         # sha256:<64 hex>
V=$SRC/infra/fleet/steps/vm
install -m 0644 "$V/compose.yaml" "$V/block-lib.sh" "$S/"; install -m 0755 "$V/leak-test.sh" "$S/"
```

The last line replaces the stack's three files with this commit's. The running VPN container isn't touched before step 5.

## Step 3: the dry run, and its report

It takes about 10 minutes, and neither needs nor touches the VPN. It creates the run's own containers with Compose, without starting them, to show that Compose takes the image by its id. Then it runs the same image with the same settings on a scratch folder, on a Docker network with no way out, runs the watch's own checks on it straight after its start, and takes the collector and the verdict through a short rehearsal. Last, it checks on made-up hours that a slow run is ended early and a good one isn't. It removes what it made, except its logs.

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
Q="$SRC/docs/soak/tools/cr_qual/qual.sh"
systemd-run --collect --unit=cr-qual-check -p StandardOutput=truncate:"$R/check.log" \
  bash "$Q" --check "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$SHA" "$NOTICE"
systemctl is-active cr-qual-check                                                  # poll until inactive
cat "$R/check.log"                                                                 # the last line: ok check
```

**Stop on any `fail` line** and report its name, with any `saw` line above it: that one says what was wrong. If the runner allows a second try, first remove what the last one left. A dry run that was killed can leave containers and networks too:

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
rm -rf "${R:?}/check"; rm -f "${R:?}/checked"
docker ps -a --format '{{.Names}}' | grep -Ex 'cr-qual-check-[0-9]+|lodestar-check|gluetun-check' | xargs -r docker rm -f
docker network ls --format '{{.Name}}' | grep -E '^cr-qual-check-[0-9]+' | xargs -r docker network rm
```

**Bring testerbox back until the day of the run:**

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
sh "$R/back.sh"
ls /etc/lodestar-bench/paused                                                      # No such file or directory
```

**Then report, and wait.** Send the runner `check.log`'s lines, the image id, the build's exit code and any step that differed. The runner reads them, and says when step 4 starts. Leave `$S`, `$SRC`, `$R` and the image as they are: the run uses exactly what the dry run tested.

## Step 4: the pause again, and the VPN connection

**On the day, once the runner says so:**

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
test ! -e "$R/backstop-fired" && test "$(tail -n 1 "$R/check.log")" = "ok check" && echo "still good"   # still good
sh "$R/pause.sh" 8
docker ps -q --filter ancestor=lodestar-bench-runner                               # nothing, or wait for the job to end
systemctl is-active apt-daily.service apt-daily-upgrade.service                    # inactive, twice; or wait
docker ps -a --format '{{.Names}}' | grep -x lodestar || echo "no lodestar container"
stat -c '%U %a %s' "$S/secrets/wg0.conf"                                           # root 600 <over 0>
docker inspect -f '{{.State.Health.Status}}' gluetun                               # healthy
```

**If the last two lines are as shown, the connection is up.** Nobody asks the owner for anything: go straight to step 5.

**If `gluetun` isn't healthy but the file is there, start it first.** After a restart of the machine it stays down by itself, although its key may still work. This waits up to 5 minutes:

```sh
docker start gluetun; for i in $(seq 30); do test "$(docker inspect -f '{{.State.Health.Status}}' gluetun)" = healthy && echo "up again" && break; sleep 10; done   # up again
```

**Only if the connection is lost** (no file, or no `up again`), message the runner that a login is needed, and wait. The owner then runs this at testerbox's console:

```sh
sudo /opt/lodestar-qual-src/infra/dev-vm/pia-login.sh --run-dir /opt/lodestar-recovery
```

It asks for the PIA username and password and shows neither. `OK: WireGuard configuration written (root only). The login is deleted.` is a success. For anything else, the owner tells the session the exit code, never the login.

The session checks only this. `gluetun` takes up the new key in step 5's leak test:

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
stat -c '%U %a %s' "$S/secrets/wg0.conf"                                           # root 600 <over 0>
```

**The login isn't kept, but the connection is.** If the VPN provider drops the key during the run, the run stops with NO VERDICT, and only then does another run need another login.

## Step 5: the run

Set the backstop again, for 42 hours, then start. **The first leak test takes the tunnel down for a few minutes and makes the VPN container again,** with the same key:

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
Q="$SRC/docs/soak/tools/cr_qual/qual.sh"
test ! -e "$R/backstop-fired" && echo "not fired"                                  # not fired
sh "$R/pause.sh" 42
systemd-run --collect --unit=cr-qual -p TimeoutStopSec=600 -p ExecStopPost="-/bin/sh -c '$(command -v docker) stop -t 60 lodestar >/dev/null 2>&1'" -p StandardOutput=append:"$R/qual.log" \
  bash "$Q" "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$SHA" "$NOTICE"
```

After about 15 minutes:

```sh
cat "$R/qual.log"      # ok preflight, ok leak1, ok guard_held, ok lodestar_healthy, ok setup_done, ok crawler_running, ok crawling
```

- **`ExecStopPost`** stops Lodestar even if the script itself is killed.
- **Look in every few hours:** `systemctl is-active cr-qual` reads `active`. Change nothing.
- **Rates: read only the `hour` lines in `qual.log`.** One comes a few minutes after each closed hour of the first 24: `hour 7: 104.21 a minute, mean so far 101.87`. They're there to show progress. **Nobody decides anything from them by hand:** the watch ends the run by itself when its rate can't pass any more. If a line ends in `not judged:` and names, or says `not read`, the watch decides nothing from that hour and goes on. Send the runner that line, and change nothing.
- **To stop early:** `touch "$R/run/stop.request"`. The end still runs, and the result is NO VERDICT, also in the last 12 hours.
- **When it ends,** also early, `cat "$R/qual.log"`: `ok lodestar_stopped`, `ok guard_released`, `ok leak2`, then the verdict.

- **Read the verdict's own words, not the exit code:** the first line of `verdict.md` and `next` in `verdict.json`. A PASS can still wait for the runner: `next` is then `runner_confirms`, for example when Lodestar had to be killed at the end.

**If `fail leak1` comes with `fail tunnel_started`, `fail tunnel_healthy` or `fail wireguard_handshake_never_completed` in `leak1.log`,** the connection didn't come back. No crawl starts. Tell the runner at once: only the owner can log in again.

**If it stopped before anything was measured,** there's no `$R/run` folder: for example a failed check, `fail leak1` or `fail lodestar_started`. There is no verdict, so don't run the end alone. Report `qual.log`'s lines, and `leak1.log`'s if there is one (it holds only fixed names and counts). Then go to step 6.

**After a restart of the machine,** nothing crawls: no container of the run starts by itself. But the backstop is gone too, so testerbox doesn't come back by itself. If `$R/run` exists, run the end alone, below. Then go to step 6.

**If it ended without a verdict and `$R/run` exists** (it was cut off, or the backstop fired), check that nothing crawls, then run the end alone. It does the second leak test and the verdict:

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
Q="$SRC/docs/soak/tools/cr_qual/qual.sh"
docker inspect --type container -f '{{.State.Running}}' lodestar                   # false; if true: docker stop -t 60 lodestar
systemd-run --collect --unit=cr-qual-end -p StandardOutput=truncate:"$R/end.log" \
  bash "$Q" --end "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$SHA" "$NOTICE"
```

- **`fail already_running`:** the last one is still ending. Wait until `systemctl is-active cr-qual` no longer reads `active` or `deactivating` (up to about 10 minutes), then run the end again. Never delete the lock file.
- **`fail guard_released` is a finding.** Report it, then run `bash -c 'BLOCK=/nonexistent; . "$1/block-lib.sh"; host_guard_release' _ "$S"`, and check that `iptables -S INPUT | grep -c lodestar-leak-host` and `iptables -t mangle -S POSTROUTING | grep -c lodestar-leak-host` both print 0.
- **`fail lodestar_stopped` means it may still be crawling,** inside the tunnel, with the guard left on. Tell the runner at once. Try `docker stop -t 60 lodestar`, then `docker kill lodestar`. Once the check above reads `false`, run the end alone: it also takes the guard off. Don't start step 6 before that.
- **`{"withheld": <n>}` in place of a verdict:** the report held something it may not carry. Send only the number.
- **A cause that isn't clear** (the verdict says so) is the runner's to diagnose. The runner then gives the command that records it: `verdict.py "$R" --out "$R/verdict-diagnosed" --diagnosed lodestar` or `outside`.

## Step 6: report and clean up

**Send the runner** `qual.log`'s lines (`end.log`'s too, if there is one), `verdict.md`, `verdict.json`, the image id, the UTC time of a login if there was one, and any step that differed.

**Bring testerbox back** straight away. First, nothing may be crawling. `Error response from daemon: No such container: lodestar` is fine: the run ended before it made one. `failed to connect to the docker API` isn't: Docker didn't answer, so nothing is known.

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
docker inspect --type container -f '{{.State.Running}}' lodestar                   # false, or "No such container: lodestar" if none was made. Stop here on anything else
iptables -S INPUT | grep -c lodestar-leak-host; iptables -t mangle -S POSTROUTING | grep -c lodestar-leak-host   # 0 and 0. If not, take the guard off as in step 5, then check again
sh "$R/back.sh"
docker inspect -f '{{.State.Health.Status}}' gluetun                               # healthy: it stays. Anything else: tell the runner, and leave it as it is
```

**Once the runner has the report,** remove Lodestar's container, the run's own library and its passwords. The VPN container and its key stay:

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
docker rm lodestar                                                                 # or "No such container: lodestar"
rm -rf "${S:?}/data" "${S:?}/witness" "${S:?}/leaktest"; rm -f "${S:?}/secrets/password" "${S:?}/secrets/salt"
```

**Keep** `$R`, the clone and the image. A later entry names what to drop.

## After a PASS (the runner)

CR-COMB may only change defaults on the qualified commit. Before the cut, list what else changed on the crawl path:

```sh
python3 docs/soak/tools/cr_qual/crawl_changes.py <qualified commit> <cut commit>
```

For each change listed, the runner writes down why it can't move the rate, the latency or the memory, or orders a fresh run. Changes to defaults, scheduling, admission, the peer protocols, or index and store writes on the crawl path always mean a fresh run.
