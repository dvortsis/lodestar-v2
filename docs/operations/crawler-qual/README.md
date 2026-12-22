# The crawler qualification run (G-cr-qual)

**What it decides:** whether round 1's faster crawl settings become 1.0's defaults (`docs/owner-decisions.md` §2.123 item 1). One 24 h crawl on testerbox, through the VPN, from an empty library.

**Who runs it:** testerbox's session, at testerbox's console, one step at a time, under a run entry from the runner. The owner does one step: the VPN login (step 4). Nothing here starts without the entry.

**The verdict comes from the tool,** not from a discussion: PASS, FAIL or NO VERDICT. Every rule was fixed before the run, in `docs/decisions/2026-12-22-X-cr-qual-sheet.md`.

| Line | Met when |
|---|---|
| New searchable torrents, 24 h mean | at least 100 a minute |
| New searchable torrents, every hour | at least 70 a minute |
| Discovery to searchable, in a backlog | half within 120 s |
| Discovery to searchable, without a backlog | 95 % within 600 s |
| Memory slope over hours 12 to 24 | upper 95 % bound at most 2.0 MiB/h |

**The files** are in `docs/soak/tools/cr_qual/`:
- `qual.sh`: the dry run and the run;
- `watch.py`: stops the run at the first gap;
- `verdict.py`: the verdict;
- `crawl_changes.py`: for the runner, after the run ("After a PASS", below).

## Rules
- **Reports hold only what the tools print:** `ok`, `fail` and `count` lines, `verdict.md` and `verdict.json`. Never an address, a server name, a path, a torrent name, a raw log, a database or a binary. `$R/errors.log` stays on testerbox.
- **Nobody but the owner sees the VPN login.** The session checks only `wg0.conf`'s owner, mode and size.
- **All crawl traffic goes through the tunnel,** with the fleet's reviewed stack, its leak test at both ends and its host guard for the whole crawl.
- **A gap is a stop,** and runs are never stitched. The script stops by itself. Nothing is retried, and no check is loosened to get past it.
- **Nothing else works hard on testerbox** during the run, and nothing else uses the same VPN exit.
- **Nothing outside testerbox changes.** The run reads one public service, which answers with the caller's own address, from the machine and from inside the tunnel. The collector keeps only salted hashes of the answers.
- **Times are UTC.**

## Time and disk

| Part | Time |
|---|---|
| Steps 1 to 3: checks, clone, image build, dry run | 1 to 2 h |
| Step 4: the owner's login | a few minutes. Step 5 starts within 30 minutes of it |
| Step 5: leak test, 60 min of warm-up, 24 h, leak test, verdict | about 26 h |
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
S=/opt/lodestar-qual           # the stack
R=/opt/lodestar-qual-report    # the evidence
test ! -e "$S" && test ! -e "$R" && echo fresh                                     # fresh
stat -c '%U %a' / /opt                                                             # root 755, twice
docker ps -a --format '{{.Names}}' | grep -Ex 'gluetun|lodestar|lodestar-docker-proxy' || echo "no stack containers"
pgrep -x lodestar || echo none                                                     # none
test -f /sys/fs/cgroup/cgroup.controllers && echo "cgroup v2"                      # cgroup v2
command -v curl iptables python3 tcpdump jq git                                    # six paths
python3 -c 'import sys; print(sys.version_info >= (3, 12))'                        # True
v=$(docker compose version --short); printf '%s\n' 2.23.1 "$v" | sort -V -C && echo "compose $v"
timedatectl show -p NTPSynchronized --value                                        # yes
free=$(df -BG --output=avail /opt | tail -1 | tr -dc 0-9); test "$free" -ge 60 && echo "free ${free} GiB"
```

**Stop if** a line differs or is missing. Don't remove a container you find.

**Pause the bench loop and the automatic updates.** An update can restart Docker, which would end the run.

```sh
install -m 600 /dev/null /etc/lodestar-bench/paused
docker ps -q --filter ancestor=lodestar-bench-runner                               # nothing, or wait for the job to end
install -d -m 0700 -o root -g root "$R"
declare -p ENTRY PRESET SHA NOTICE S R | sed 's/^declare -- //' > "$R/names"; cat "$R/names"   # the six values
systemctl list-timers apt-daily.timer apt-daily-upgrade.timer --no-pager --no-legend | grep -o 'apt-daily[a-z-]*\.timer' | sort -u > "$R/timers"
systemctl stop apt-daily.timer apt-daily-upgrade.timer
systemctl is-active apt-daily.service apt-daily-upgrade.service                    # inactive, twice; or wait
```

If a bench job still runs after 60 minutes, stop: do step 6's "Bring testerbox back" and report.

**Set the first backstop.** It brings testerbox back if the session is lost before step 5.

```sh
cat > "$R/backstop.sh" <<EOF
#!/bin/sh
touch "$R/backstop-fired"
systemctl stop cr-qual.service
docker stop -t 60 lodestar
rm -f /etc/lodestar-bench/paused
systemctl start \$(cat "$R/timers")
EOF
systemd-run --collect --on-active=8h --unit=cr-qual-backstop /bin/sh "$R/backstop.sh"
```

**If it fires before step 5** (`$R/backstop-fired` exists), testerbox is already back at work and this attempt is over. Tell the runner. To start again, do step 6's clean-up, remove `$S` and `$R` with `rm -rf /opt/lodestar-qual /opt/lodestar-qual-report`, and begin at step 1.

## Step 2: the root-only clone, the image and the stack's files

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
umask 022
install -d -m 0755 -o root -g root "$S"
git clone --quiet https://github.com/dvortsis/lodestar-v2.git "$S/src"
git -C "$S/src" checkout --quiet --detach "$SHA"
test "$(git -C "$S/src" rev-parse HEAD)" = "$SHA" && echo "at the commit"          # at the commit
find "$S/src" \( ! -user root -o -perm /022 \) ! -type l | wc -l                   # 0
cd "$S/src" && docker build -f packaging/docker/Dockerfile --build-arg REVISION="$SHA" -t lodestar-qual:pinned . > "$R/build.log" 2>&1; echo "build $?"; cd /
docker image inspect -f '{{.Id}}' lodestar-qual:pinned | tee "$R/image-id"         # sha256:<64 hex>
V=$S/src/infra/fleet/steps/vm
install -m 0644 "$V/compose.yaml" "$V/block-lib.sh" "$S/"; install -m 0755 "$V/leak-test.sh" "$S/"
```

## Step 3: the dry run

It takes about 10 minutes and needs no VPN. It runs the same image with the same settings on a scratch folder, on a Docker network with no way out, and takes the collector and the verdict through a short rehearsal. It removes what it made, except its logs.

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
Q="$S/src/docs/soak/tools/cr_qual/qual.sh"
systemd-run --collect --unit=cr-qual-check -p StandardOutput=truncate:"$R/check.log" \
  bash "$Q" --check "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$SHA" "$NOTICE"
systemctl is-active cr-qual-check                                                  # poll until inactive
cat "$R/check.log"                                                                 # the last line: ok check
```

**Stop on any `fail` line** and report its name. If the runner allows a second try, first run `rm -rf "${R:?}/check"`.

**Then message the runner that the login is ready, and wait.**

## Step 4: the owner's VPN login (once, the owner)

At testerbox's console:

```sh
sudo /opt/lodestar-qual/src/infra/dev-vm/pia-login.sh --run-dir /opt/lodestar-qual
```

It asks for the PIA username and password and shows neither. `OK: WireGuard configuration written (root only). The login is deleted.` is a success. For anything else, the owner tells the session the exit code, never the login.

The session checks only this:

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
stat -c '%U %a %s' "$S/secrets/wg0.conf"                                           # root 600 <over 0>
```

**The login isn't kept.** If the VPN provider drops the key during the run, the run stops with NO VERDICT, and another run needs another login.

## Step 5: the run

Set the second backstop, then start, within 30 minutes of the login:

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
Q="$S/src/docs/soak/tools/cr_qual/qual.sh"
systemctl stop cr-qual-backstop.timer
test ! -e "$R/backstop-fired" && echo "not fired"                                  # not fired
systemd-run --collect --on-active=30h --unit=cr-qual-backstop2 /bin/sh "$R/backstop.sh"
systemd-run --collect --unit=cr-qual -p TimeoutStopSec=600 -p ExecStopPost="-/bin/sh -c '$(command -v docker) stop -t 60 lodestar >/dev/null 2>&1'" -p StandardOutput=append:"$R/qual.log" \
  bash "$Q" "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$SHA" "$NOTICE"
```

After about 15 minutes:

```sh
cat "$R/qual.log"      # ok preflight, ok leak1, ok guard_held, ok lodestar_healthy, ok setup_done, ok crawling
```

- **`ExecStopPost`** stops Lodestar even if the script itself is killed.
- **Look in every few hours:** `systemctl is-active cr-qual` reads `active`. Change nothing, and don't read rates.
- **To stop early:** `touch "$R/run/stop.request"`. The end still runs, and the result is NO VERDICT.
- **When it ends,** `cat "$R/qual.log"`: `ok lodestar_stopped`, `ok guard_released`, `ok leak2`, then the verdict.

**If it ended without a verdict** (it was cut off, or the backstop fired), check that nothing crawls, then run the end alone. It does the second leak test and the verdict:

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
Q="$S/src/docs/soak/tools/cr_qual/qual.sh"
docker inspect -f '{{.State.Running}}' lodestar                                    # false; if true: docker stop -t 60 lodestar
systemd-run --collect --unit=cr-qual-end -p StandardOutput=truncate:"$R/end.log" \
  bash "$Q" --end "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$SHA" "$NOTICE"
```

- **`fail guard_released` is a finding.** Report it, then run `bash -c 'BLOCK=/nonexistent; . "$1/block-lib.sh"; host_guard_release' _ "$S"`, and check that `iptables -S INPUT | grep -c lodestar-leak-host` and `iptables -t mangle -S POSTROUTING | grep -c lodestar-leak-host` both print 0.
- **`fail lodestar_stopped` means it may still be crawling,** inside the tunnel, with the guard left on. Tell the runner at once. Try `docker stop -t 60 lodestar`, then `docker kill lodestar`. Once the check above reads `false`, run the end alone: it also takes the guard off. Don't start step 6 before that.
- **`{"withheld": <n>}` in place of a verdict:** the report held something it may not carry. Send only the number.
- **A cause that isn't clear** (the verdict says so) is the runner's to diagnose. The runner then gives the command that records it: `verdict.py "$R" --out "$R/verdict-diagnosed" --diagnosed lodestar` or `outside`.

## Step 6: report and clean up

**Send the runner** `qual.log`'s lines (`end.log`'s too, if there is one), `verdict.md`, `verdict.json`, the image id, the UTC time of the login, and any step that differed.

**Bring testerbox back** straight away. First, nothing may be crawling:

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
docker inspect -f '{{.State.Running}}' lodestar                                    # false. Stop here on anything else, an error included
iptables -S INPUT | grep -c lodestar-leak-host; iptables -t mangle -S POSTROUTING | grep -c lodestar-leak-host   # 0 and 0
systemctl stop cr-qual-backstop.timer cr-qual-backstop2.timer 2>/dev/null
systemctl start $(cat "$R/timers")
rm -f /etc/lodestar-bench/paused
```

**Once the runner has the report,** remove the run's own library, its passwords and the VPN key:

```sh
. /opt/lodestar-qual-report/names && echo loaded                                  # loaded
LODESTAR_IMAGE=unused DOCKER_GID=unused docker compose -f "$S/compose.yaml" --project-directory "$S" --profile block down
rm -rf "${S:?}/data" "${S:?}/witness" "${S:?}/secrets" "${S:?}/leaktest"
```

**Keep** `$R`, the clone and the image. A later entry names what to drop.

## After a PASS (the runner)

CR-COMB may only change defaults on the qualified commit. Before the cut, list what else changed on the crawl path:

```sh
python3 docs/soak/tools/cr_qual/crawl_changes.py <qualified commit> <cut commit>
```

For each change listed, the runner writes down why it can't move the rate, the latency or the memory, or orders a fresh run. Changes to defaults, scheduling, admission, the peer protocols, or index and store writes on the crawl path always mean a fresh run.
