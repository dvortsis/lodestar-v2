# The candidate's 24-hour run

**What it decides:** one crawl of 24 hours gives two gates their numbers, G-v1-crawler and G-v1-soak-linux. [The table](README.md) has each number and where it comes from.

**What runs:** the release candidate's published image, as shipped. Nothing sets a crawler setting. The run then has to show, by itself, the preset and the switches that the qualification run (G-cr-qual) had in effect when it passed.

**Who runs it:** testerbox's session, at testerbox's console, one step at a time, under a run entry from the runner. Nothing here starts without the entry. **The owner has nothing to do:** the VPN connection is up and stays up.

**The tools** are the qualification run's (`docs/soak/tools/cr_qual/`), and so are the [rules](../crawler-qual/README.md#rules): fixed names, counts and the hours' rates only in reports, all crawl traffic through the tunnel, a gap is a stop, nothing is retried, no check is loosened, times are UTC.

## Time and disk

| Part | Time |
|---|---|
| Steps 1 to 3, as soon as the candidate's image is public: checks, clone, image, dry run | about 30 min |
| Step 4: leak test, 60 min of warm-up, 24 h, leak test, verdict | about 26 h. If it's too slow, less: 2½ h at the soonest |
| Step 5: the smoke query | 10 min |
| Step 6: report and clean-up | 10 min |

**Disk:** 60 GiB free at the start. The run stops below 10 GiB.

**A candidate that is too slow ends early,** by itself, with a verdict of FAIL: when one of the 24 hours is under 70 a minute, or, once 6 hours are closed, when the hours left would have to average more than 1.25 times the best hour so far to bring the mean to 100. The verdict's first line says after which hour, and which of the two it was.

## Step 1: names, checks and the pause

Everything runs in a root shell (`sudo -i`). The run entry gives the first five values.

**Every later step starts with a line that loads these values again.** If that line fails, stop.

```sh
ENTRY=<G-v1-crawl-n>
IMAGE=<ghcr.io/dvortsis/lodestar-v2@sha256:… of the candidate>
COMMIT=<the candidate's commit, 40 hex digits>
TOOLS=<the commit of main whose scripts to use, 40 hex digits>
NOTICE=<the Legal Notice version to accept>
S=/opt/lodestar-recovery            # the stack that holds the VPN connection
R=/opt/lodestar-v1-crawl-report     # the evidence
QUALIFIED=/opt/lodestar-qual-report # the report of the qualification that passed
SRC=/opt/lodestar-v1-src            # the scripts
```

```sh
test ! -e "$R" && test ! -e "$SRC" && test ! -e "$S/data" && test ! -e "$S/witness" && echo fresh   # fresh
stat -c '%U %a' / /opt "$S"                                                        # root 755, twice; then root 750 (an earlier run closed it) or 755
stat -c '%U %a' "$S/secrets/wg0.conf"                                              # root 600. Never read, print or copy it
docker inspect -f '{{.State.Health.Status}}' gluetun                               # healthy
docker ps -a --format '{{.Names}}' | grep -x lodestar || echo "no lodestar container"
pgrep -x lodestar || echo none                                                     # none
jq -r '.verdict, .preset' "$QUALIFIED/verdict/verdict.json"                        # PASS, then the preset
command -v curl iptables python3 tcpdump jq git flock ip                           # eight paths
free=$(df -BG --output=avail /opt | tail -1 | tr -dc 0-9); test "$free" -ge 60 && echo "free ${free} GiB"
```

**Stop if** a line differs or is missing, and report it. Don't remove a folder or a container you find.

**One exception: if only the `gluetun` line differs, start it first.** After a restart of the machine it stays down by itself, although its key may still work. This waits up to 5 minutes:

```sh
docker start gluetun; for i in $(seq 30); do test "$(docker inspect -f '{{.State.Health.Status}}' gluetun)" = healthy && echo "up again" && break; sleep 10; done   # up again
```

**With no `up again`, stop** and report it. Leave the container as it is: never remove it, and never make it again yourself.

**Write the commands that pause testerbox and bring it back,** then pause it. The pause also stops a bench runner that waits without a job:

```sh
install -d -m 0700 -o root -g root "$R"
PRESET=$(jq -r .preset "$QUALIFIED/verdict/verdict.json")
declare -p ENTRY IMAGE COMMIT TOOLS NOTICE PRESET S R QUALIFIED SRC | sed 's/^declare -- //' > "$R/names"; cat "$R/names"   # ten values
systemctl list-timers apt-daily.timer apt-daily-upgrade.timer --no-pager --no-legend | grep -o 'apt-daily[a-z-]*\.timer' | sort -u > "$R/timers"
cat > "$R/back.sh" <<EOF
#!/bin/sh
systemctl stop cr-qual-backstop.timer 2>/dev/null
systemctl start \$(cat "$R/timers")
[ ! -e "$R/loop-paused" ] || rm -f /etc/lodestar-bench/paused "$R/loop-paused"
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
systemctl stop apt-daily.timer apt-daily-upgrade.timer
# The bench loop starts no runner while its pause exists. back.sh takes away only a pause made here.
if [ -d /etc/lodestar-bench ] && [ ! -e /etc/lodestar-bench/paused ]; then
  touch "$R/loop-paused" && install -m 600 /dev/null /etc/lodestar-bench/paused || exit 1
  sleep 10   # a runner that was just starting shows up by then
fi
# A runner without a job is stopped. One with a job is left alone.
ids=\$(docker ps -q --filter ancestor=lodestar-bench-runner) || exit 1
for id in \$ids; do
  top=\$(docker top "\$id") || exit 1
  case "\$top" in *Runner.Worker*) echo "a bench job runs"; exit 1;; esac
  docker stop "\$id" >/dev/null || exit 1
done
echo "on hold"
EOF
sh "$R/pause.sh" 4                                                                 # the last line: on hold
test -e /etc/lodestar-bench/paused && echo "loop paused"                           # loop paused
docker ps -q --filter ancestor=lodestar-bench-runner                               # nothing
systemctl is-active apt-daily.service apt-daily-upgrade.service                    # inactive, twice; or wait
```

**Without `on hold`, stop,** here and in step 4. Run `sh "$R/back.sh"` and report the line above it. `a bench job runs` means that the 10M benchmark has the machine: it's never stopped for this.

**A pause of the bench loop that was there before stays,** also after `back.sh`: that takes away only one that `pause.sh` made. On the candidate's days it's there from the start ([the order](README.md)).

## Step 2: the scripts, the image and the stack's files

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
umask 022
git clone --quiet https://github.com/dvortsis/lodestar-v2.git "$SRC"
git -C "$SRC" checkout --quiet --detach "$TOOLS"
test "$(git -C "$SRC" rev-parse HEAD)" = "$TOOLS" && echo "at the commit"          # at the commit
find "$SRC" \( ! -user root -o -perm /022 \) ! -type l | wc -l                     # 0
docker pull --quiet "$IMAGE"; echo "pull $?"                                       # pull 0
docker image inspect -f '{{.Id}}' "$IMAGE" | tee "$R/image-id"                     # sha256:<64 hex>
docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$IMAGE" | grep -x "$COMMIT"   # the candidate's commit
V=$SRC/infra/fleet/steps/vm
install -m 0644 "$V/compose.yaml" "$V/block-lib.sh" "$S/"; install -m 0755 "$V/leak-test.sh" "$S/"
```

- **By its digest, never by its tag.** A tag can be moved.
- The last line replaces the stack's three files with this commit's. The running VPN container isn't touched before step 4.

## Step 3: the dry run

About 5 minutes. It doesn't touch the VPN. It starts the image without any setting on a scratch folder, on a Docker network with no way out, and stops if the qualified settings aren't the ones in effect. It also checks on made-up hours that a slow run is ended early and a good one isn't.

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
Q="$SRC/docs/soak/tools/cr_qual/qual.sh"
systemd-run --collect --unit=cr-qual-check -p StandardOutput=truncate:"$R/check.log" \
  bash "$Q" --check "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$COMMIT" "$NOTICE" "$QUALIFIED"
systemctl is-active cr-qual-check                                                  # poll until inactive
cat "$R/check.log"                                                                 # the last line: ok check
```

**On a `fail` line, stop.** Run `sh "$R/back.sh"` and report the line, with any `saw` line above it. `fail qualified` means that the qualification's report isn't there or didn't pass; `fail check_verdict` after `ok check_collector` most often means that the image's defaults aren't the qualified settings. A second try needs the runner's word. Before it, remove what the last one left, and set the pause again:

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
rm -rf "${R:?}/check"; rm -f "${R:?}/checked"
docker ps -a --format '{{.Names}}' | grep -Ex 'cr-qual-check-[0-9]+|lodestar-check|gluetun-check' | xargs -r docker rm -f
docker network ls --format '{{.Name}}' | grep -E '^cr-qual-check-[0-9]+' | xargs -r docker network rm
sh "$R/pause.sh" 4
```

## Step 4: the run

It starts straight after the dry run. **The first leak test takes the tunnel down for a few minutes and makes the VPN container again,** with the same key.

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
Q="$SRC/docs/soak/tools/cr_qual/qual.sh"
test ! -e "$R/backstop-fired" && test "$(tail -n 1 "$R/check.log")" = "ok check" && echo "still good"   # still good
sh "$R/pause.sh" 30 && \
systemd-run --collect --unit=cr-qual -p TimeoutStopSec=600 -p ExecStopPost="-/bin/sh -c '$(command -v docker) stop -t 60 lodestar >/dev/null 2>&1'" -p StandardOutput=append:"$R/qual.log" \
  bash "$Q" "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$COMMIT" "$NOTICE" "$QUALIFIED"
```

After about 15 minutes:

```sh
cat "$R/qual.log"      # ok preflight, ok leak1, ok guard_held, ok lodestar_healthy, ok setup_done, ok crawler_running, ok crawling
```

**`fail crawl_started` or `fail crawler_running`** means that a new Lodestar still waits for the answer to "Do you use a VPN?", or doesn't crawl for another reason. The script answers it, and then asks Lodestar whether it crawls. Report the line: nothing was measured.

**If `fail leak1` comes with `fail tunnel_started`, `fail tunnel_healthy` or `fail wireguard_handshake_never_completed` in `leak1.log`,** the connection didn't come back. No crawl starts. Tell the runner at once: only the owner can log in again.

**Everything you need is on this page. "Step 6" is always this sheet's.** The qualification's own sheet has other paths and other hours. Never run a block from it here.

- **`ExecStopPost`** stops Lodestar even if the script itself is killed.
- **Look in every few hours:** `systemctl is-active cr-qual` reads `active`. Change nothing.
- **Rates: read only the `hour` lines in `qual.log`.** One comes a few minutes after each closed hour of the first 24: `hour 7: 104.21 a minute, mean so far 101.87`. They're there to show progress. **Nobody decides anything from them by hand:** the watch ends the run by itself when its rate can't pass any more. If a line ends in `not judged:` and names, or says `not read`, the watch decides nothing from that hour and goes on. Send the runner that line, and change nothing.
- **To stop early:** `touch "$R/run/stop.request"`. The end still runs, and the result is NO VERDICT.
- **When it ends,** also early, `cat "$R/qual.log"`: `ok lodestar_stopped`, `ok guard_released`, `ok leak2`, then the verdict.

**If it stopped before anything was measured,** there's no `$R/run` folder: for example a failed check, `fail leak1` or `fail crawler_running`. There is no verdict, so don't run the end alone. Report `qual.log`'s lines, and `leak1.log`'s if there is one (it holds only fixed names and counts). Then go to step 6 below.

**After a restart of the machine,** nothing crawls: no container of the run starts by itself. But the backstop is gone too, so testerbox doesn't come back by itself. If `$R/run` exists, run the end alone. Then go to step 6 below.

**If it ended without a verdict and `$R/run` exists** (it was cut off, or the backstop fired), check that nothing crawls, then run the end alone. It does the second leak test and the verdict:

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
Q="$SRC/docs/soak/tools/cr_qual/qual.sh"
docker inspect --type container -f '{{.State.Running}}' lodestar                   # false; if true: docker stop -t 60 lodestar
systemd-run --collect --unit=cr-qual-end -p StandardOutput=truncate:"$R/end.log" \
  bash "$Q" --end "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$COMMIT" "$NOTICE" "$QUALIFIED"
```

- **`fail already_running`:** the last one is still ending. Wait until `systemctl is-active cr-qual` no longer reads `active` or `deactivating` (up to about 10 minutes), then run the end again. Never delete the lock file.
- **`fail guard_released` is a finding.** Report it, then run `bash -c 'BLOCK=/nonexistent; . "$1/block-lib.sh"; host_guard_release' _ "$S"`, and check that `iptables -S INPUT | grep -c lodestar-leak-host` and `iptables -t mangle -S POSTROUTING | grep -c lodestar-leak-host` both print 0.
- **`fail lodestar_stopped` means it may still be crawling,** inside the tunnel, with the guard left on. Tell the runner at once. Try `docker stop -t 60 lodestar`, then `docker kill lodestar`. Once the check above reads `false`, run the end alone: it also takes the guard off. Don't start step 6 before that.
- **`{"withheld": <n>}` in place of a verdict:** the report held something it may not carry. Send only the number.
- **A cause that isn't clear** (the verdict says so) is the runner's to diagnose. The runner then gives the command that records it.

**The verdict's first line and `next` count,** not the exit code. `gates_met` is the pass for both gates.

## Step 5: the smoke query

Only after a verdict of PASS or FAIL, with Lodestar stopped. The same image runs on the library the crawl left, without a network, and answers architecture §17's query. The crawl itself has shown the other half of that check: nodes, and a count that grows.

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
docker inspect --type container -f '{{.State.Running}}' lodestar                   # false
docker run -d --name v1-smoke --pull never --network none -e LODESTAR_DHT_ENABLED=false -e LODESTAR_SCRAPE_ENABLED=false \
  -v "$S/data:/data" "$(cat "$R/image-id")" > /dev/null; echo "start $?"            # start 0
nsenter -t "$(docker inspect -f '{{.State.Pid}}' v1-smoke)" -n \
  python3 -I "$SRC/docs/soak/tools/cr_qual/smoke_query.py" --password-file "$S/secrets/password" | tee "$R/smoke.log"
docker stop -t 60 v1-smoke > /dev/null; docker inspect -f '{{.State.ExitCode}}' v1-smoke; docker rm v1-smoke > /dev/null   # 0
```

The last line of `smoke.log` should be `ok files_named`. `count hits 0` proves nothing either way: report it, and the runner decides.

## Step 6: report and clean up

**Send the runner** `qual.log`'s lines, `smoke.log`, `verdict.md`, `verdict.json`, the image id, the free space now, and any step that differed.

**Bring testerbox back** straight away, however the run ended. First, nothing may be crawling. `Error response from daemon: No such container: lodestar` is fine: the run ended before it made one. `failed to connect to the docker API` isn't: Docker didn't answer, so nothing is known.

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
docker inspect --type container -f '{{.State.Running}}' lodestar                   # false, or "No such container: lodestar" if none was made. Stop here on anything else
iptables -S INPUT | grep -c lodestar-leak-host; iptables -t mangle -S POSTROUTING | grep -c lodestar-leak-host   # 0 and 0. If not, take the guard off as in step 4, then check again
sh "$R/back.sh"
docker inspect -f '{{.State.Health.Status}}' gluetun                               # healthy: it stays. Anything else: tell the runner, and leave it as it is
```

**Once the runner has the report,** remove Lodestar's container, the run's library and its passwords. The VPN container and its key stay:

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
docker rm lodestar                                                                 # or "No such container: lodestar"
rm -rf "${S:?}/data" "${S:?}/witness" "${S:?}/leaktest"; rm -f "${S:?}/secrets/password" "${S:?}/secrets/salt"
```

**Keep** `$R`, `$SRC` and the image: the comparison uses the image next.
