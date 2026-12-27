# The candidate's 24-hour run

**What it decides:** one crawl of 24 hours gives two gates their numbers, G-v1-crawler and G-v1-soak-linux. [The table](README.md) has each number and where it comes from.

**What runs:** the release candidate's published image, as shipped. Nothing sets a crawler setting. The run then has to show, by itself, the preset and the switches that the qualification run (G-cr-qual) had in effect when it passed.

**Who runs it:** testerbox's session, at testerbox's console, one step at a time, under a run entry from the runner. Nothing here starts without the entry. **The owner has nothing to do:** the VPN connection is up and stays up.

**The tools** are the qualification run's (`docs/soak/tools/cr_qual/`), and so are the [rules](../crawler-qual/README.md#rules): fixed names and counts only in reports, all crawl traffic through the tunnel, a gap is a stop, nothing is retried, no check is loosened, times are UTC.

## Time and disk

| Part | Time |
|---|---|
| Steps 1 to 3, as soon as the candidate's image is public: checks, clone, image, dry run | about 30 min |
| Step 4: leak test, 60 min of warm-up, 24 h, leak test, verdict | about 26 h |
| Step 5: the smoke query | 10 min |
| Step 6: report and clean-up | 10 min |

**Disk:** 60 GiB free at the start. The run stops below 10 GiB.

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

**Write the commands that pause testerbox and bring it back,** then pause it. They're the qualification run's:

```sh
install -d -m 0700 -o root -g root "$R"
PRESET=$(jq -r .preset "$QUALIFIED/verdict/verdict.json")
declare -p ENTRY IMAGE COMMIT TOOLS NOTICE PRESET S R QUALIFIED SRC | sed 's/^declare -- //' > "$R/names"; cat "$R/names"   # ten values
systemctl list-timers apt-daily.timer apt-daily-upgrade.timer --no-pager --no-legend | grep -o 'apt-daily[a-z-]*\.timer' | sort -u > "$R/timers"
cat > "$R/back.sh" <<EOF
#!/bin/sh
systemctl stop cr-qual-backstop.timer 2>/dev/null
systemctl start \$(cat "$R/timers")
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
EOF
sh "$R/pause.sh" 4
test -e /etc/lodestar-bench/paused && echo "loop paused"                           # loop paused
docker ps -q --filter ancestor=lodestar-bench-runner                               # nothing, or wait for the job to end
systemctl is-active apt-daily.service apt-daily-upgrade.service                    # inactive, twice; or wait
```

**The bench loop stays paused** until the benchmark's turn ([the order](README.md)). Nothing in this sheet pauses or resumes it.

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

About 5 minutes. It doesn't touch the VPN. It starts the image without any setting on a scratch folder, on a Docker network with no way out, and stops if the qualified settings aren't the ones in effect.

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
Q="$SRC/docs/soak/tools/cr_qual/qual.sh"
systemd-run --collect --unit=cr-qual-check -p StandardOutput=truncate:"$R/check.log" \
  bash "$Q" --check "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$COMMIT" "$NOTICE" "$QUALIFIED"
systemctl is-active cr-qual-check                                                  # poll until inactive
cat "$R/check.log"                                                                 # the last line: ok check
```

**On a `fail` line, stop.** Run `sh "$R/back.sh"` and report the line. `fail qualified` means that the qualification's report isn't there or didn't pass; `fail check_verdict` after `ok check_collector` most often means that the image's defaults aren't the qualified settings. A second try needs the runner's word, and then the qualification sheet's clean-up of [the dry run](../crawler-qual/README.md#step-3-the-dry-run-and-its-report).

## Step 4: the run

It starts straight after the dry run. **The first leak test takes the tunnel down for a few minutes and makes the VPN container again,** with the same key.

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
Q="$SRC/docs/soak/tools/cr_qual/qual.sh"
test ! -e "$R/backstop-fired" && test "$(tail -n 1 "$R/check.log")" = "ok check" && echo "still good"   # still good
sh "$R/pause.sh" 30
systemd-run --collect --unit=cr-qual -p TimeoutStopSec=600 -p ExecStopPost="-/bin/sh -c '$(command -v docker) stop -t 60 lodestar >/dev/null 2>&1'" -p StandardOutput=append:"$R/qual.log" \
  bash "$Q" "$S" "$R" "$ENTRY" "$PRESET" "$(cat "$R/image-id")" "$COMMIT" "$NOTICE" "$QUALIFIED"
```

After about 15 minutes:

```sh
cat "$R/qual.log"      # ok preflight, ok leak1, ok guard_held, ok lodestar_healthy, ok setup_done, ok crawler_running, ok crawling
```

**`fail crawl_started` or `fail crawler_running`** means that a new Lodestar still waits for the answer to "Do you use a VPN?", or doesn't crawl for another reason. The script answers it, and then asks Lodestar whether it crawls. Report the line: nothing was measured.

**If `fail leak1` comes with `fail tunnel_started`, `fail tunnel_healthy` or `fail wireguard_handshake_never_completed` in `leak1.log`,** the connection didn't come back. No crawl starts. Tell the runner at once: only the owner can log in again.

While it runs, when it ends and when it's cut off, do what [the qualification sheet's step 5](../crawler-qual/README.md#step-5-the-run) says, with two differences:
- the names are this sheet's (`$R`, `$SRC`, `$COMMIT`);
- `--end` takes the same last argument, `"$QUALIFIED"`.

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

**Bring testerbox back:**

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
docker inspect --type container -f '{{.State.Running}}' lodestar                   # false. Stop here on anything else
iptables -S INPUT | grep -c lodestar-leak-host; iptables -t mangle -S POSTROUTING | grep -c lodestar-leak-host   # 0 and 0
docker inspect -f '{{.State.Health.Status}}' gluetun                               # healthy: it stays
sh "$R/back.sh"
```

**Once the runner has the report,** remove Lodestar's container, the run's library and its passwords. The VPN container and its key stay:

```sh
. /opt/lodestar-v1-crawl-report/names && echo loaded                              # loaded
docker rm lodestar
rm -rf "${S:?}/data" "${S:?}/witness" "${S:?}/leaktest"; rm -f "${S:?}/secrets/password" "${S:?}/secrets/salt"
```

**Keep** `$R`, `$SRC` and the image: the comparison uses the image next.
