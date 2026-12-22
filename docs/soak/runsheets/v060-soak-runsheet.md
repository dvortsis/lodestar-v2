# The v0.6.0 release soak: 24 h on Docker, through the VPN

**What it proves:** the published release candidate runs for a day on the shipped defaults, on a data folder upgraded from v0.5.1, without restarts, errors or growing memory. It's the soak R-sec-cut asks for (`docs/owner-decisions.md` §2.98, §2.107 item 67).

**Where:** testerbox. The owner allowed this crawl there on 2026-12-22 ("Allow it"). It goes right after the import run and the short offline index measurement, ahead of the recovery and crawler runs. Nothing starts without the runner's run entry. lodestar-host could run the same steps, without the two marked **testerbox only**.

**Who:** the machine's session, one step at a time, in a root shell (`sudo -i`). The owner does one step: the VPN login (step 4).

## Pass lines, fixed before the start

| Line | Pass | Read from |
|---|---|---|
| Memory | the upper 95 % bound of the private-memory slope over hours 12 to 24 is at most **2.0 MiB/h**, v0.5.1's bar (`docs/decisions/2026-10-30-CR-0-acceptance.md`) | `report.json` |
| Peak memory | private memory never over 1 GiB for five samples in a row (the collector stops the run) | `run/result.json` |
| Coverage | the full 24 h, `gate evidence: yes` | `report.json` |
| Stability | 0 restarts, 0 identity changes, one network parent throughout, a clean stop with exit code 0 | `report.json`, `run/result.json` |
| Errors | 0 store write errors and 0 search errors | `report.json` |
| Crawling | new torrents stored in every hour of the 24 | `report.json` |
| VPN | both leak tests end `ok leak_test`; the guard is held and released | `leak1.log`, `leak2.log`, `soak.log` |

- **The crawl rate has no line.** The crawler's faster settings ship off, and 1.0's gate measures them. Report the rate.
- **A miss is a miss.** Report it and stop: no second try, and no line changed after the start.
- **A gap is a stop:** a restart, gluetun turning unhealthy, a lost collector. Runs are never stitched together.

## Rules
- **Reports hold counts, rates, sizes and times only:** no torrent name, hash, address, port, path or server name. Times are UTC.
- **Lodestar's traffic goes only through the tunnel,** with the fleet's reviewed stack (`infra/fleet/steps/vm/`), its leak test at both ends, and its host guard for the whole run.
- **Nobody but the owner sees the VPN login.** The session checks only `wg0.conf`'s owner, mode and size.
- **Shipped defaults:** no crawler setting, no config file.
- **Nothing else crawls or works hard on the machine** during the run: no benchmark job, import, rebuild or index measurement. Nothing else uses the same VPN exit.
- **Disk: at least 60 GiB free on `/opt`'s disk before the start** (step 1 checks it). The run itself should use a few GiB: the image, the clone, a day's new torrents and the evidence. The collector refuses to start under 50 GB free and stops the run under 10 GB. The import's kept store isn't touched.

## Step 1: names and checks

The run entry gives `SHA` (the commit `v0.6.0-rc.1` points at) and `DIGEST` (the published image's digest).

```sh
SHA=<40 hex digits, from the run entry>
DIGEST=<sha256:…, from the run entry>
S=/opt/lodestar-v060            # the stack
R=/opt/lodestar-v060-report     # the evidence
LT=/opt/lodestar-v060-leaktest  # the leak test's own folder
test ! -e "$S" && test ! -e "$R" && test ! -e "$LT" && echo fresh                  # fresh
stat -c '%U %a' / /opt                                                             # root 755, twice
docker ps -a --format '{{.Names}}' | grep -Ex 'gluetun|lodestar|lodestar-docker-proxy' || echo "no stack containers"
pgrep -x lodestar || echo none                                                     # none
test -f /sys/fs/cgroup/cgroup.controllers && echo "cgroup v2"                      # cgroup v2
command -v curl iptables python3 tcpdump jq git                                    # six paths
v=$(docker compose version --short); printf '%s\n' 2.23.1 "$v" | sort -V -C && echo "compose $v"
free=$(df -BG --output=avail /opt | tail -1 | tr -dc 0-9); test "$free" -ge 60 && echo "free ${free} GiB"
swapon --show; free -m | sed -n 2,3p                                               # report both
```

**Stop if** a line differs or is missing. Don't remove a container you find.

**testerbox only:** pause the bench loop first, as in the recovery sheet's step 1 (`docs/operations/imports/pilots/recovery/README.md`):

```sh
install -m 600 /dev/null /etc/lodestar-bench/paused
docker ps -q --filter ancestor=lodestar-bench-runner                               # nothing, or wait for the job to end
```

## Step 2: the root-only clone and the image

```sh
umask 022
install -d -m 0755 -o root -g root "$S"; install -d -m 0700 -o root -g root "$R"
git clone --quiet https://github.com/dvortsis/lodestar-v2.git "$S/src"
git -C "$S/src" checkout --quiet --detach "$SHA"
test "$(git -C "$S/src" rev-parse HEAD)" = "$SHA" && echo "at the commit"          # at the commit
chown -R root:root "$S/src" && chmod -R go-w "$S/src"
# By digest, never by tag: a tag can move.
docker pull --quiet "ghcr.io/dvortsis/lodestar-v2@$DIGEST"
docker image inspect -f '{{.Id}}' "ghcr.io/dvortsis/lodestar-v2@$DIGEST" | tee "$R/image-id"          # sha256:<64 hex>
docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$(cat "$R/image-id")"   # the same as $SHA
```

## Step 3: the v0.5.1 folder and the stack's files

The folder is the one the released v0.5.1 wrote for the upgrade test: six made-up torrents, its own password and Legal Notice 3. Lodestar upgrades it on its first start.

```sh
install -d -m 0755 "$S/data"
cp -r "$S/src/crates/lodestar/tests/fixtures/v051/data/." "$S/data/"
gunzip "$S/data/lodestar.db.gz"
chown -R -h 65532:65532 "$S/data"
V=$S/src/infra/fleet/steps/vm
install -m 0644 "$V/compose.yaml" "$V/block-lib.sh" "$S/"; install -m 0755 "$V/leak-test.sh" "$S/"
install -d -m 0755 "$LT"; install -m 0644 "$S/compose.yaml" "$S/block-lib.sh" "$LT/"
for f in compose.yaml block-lib.sh leak-test.sh; do cmp -s "$S/$f" "$V/$f" && echo "same $f"; done    # three times
```

## Step 4: the dry run, then the owner's VPN login

**First, the script's own checks, about 10 minutes.** Nothing crawls and no VPN is needed: it runs the same image on a scratch copy of the folder, on a Docker network with no way out, with no nodes to contact and tracker scraping off. It then tries the collector and the analyzer for a few minutes.

```sh
systemd-run --unit=v060-check -p StandardOutput=truncate:"$R/check.log" -p StandardError=append:"$R/check.log" \
  bash "$S/src/docs/soak/runsheets/v060-soak.sh" --check "$S" "$R" "$(cat "$R/image-id")" "$SHA" "$S/src/docs/soak/tools"
systemctl is-active v060-check                                                     # poll until inactive or failed
grep -c '^ok ' "$R/check.log"; grep '^fail ' "$R/check.log" || echo "no fails"      # no fails
tail -n 1 "$R/check.log"                                                           # ok check
```

**Stop on any `fail` line,** and report its name. Raw error text goes to `$R/check-errors.log`, which stays on the machine: it can name paths and addresses. If the runner allows a second try, first remove the check's scratch folder (`rm -rf "$R/check"`), or it stops at `fail check_fresh`. The owner isn't asked to log in until this ends in `ok check`.

**Then message the runner that the login is ready, and wait.** The first leak test has to follow within 30 minutes of the login.

At the machine's console, the owner runs:

```sh
sudo /opt/lodestar-v060/src/infra/dev-vm/pia-login.sh --run-dir /opt/lodestar-v060
```

It asks for the PIA username and password and shows neither. `OK: WireGuard configuration written (root only). The login is deleted.` is a success. For anything else, the owner tells the session the exit code, never the login.

The session then checks only this:

```sh
stat -c '%U %a %s' "$S/secrets/wg0.conf"                                           # root 600 <over 0>
```

## Step 5: the first leak test

```sh
systemd-run --unit=v060-leak1 -p StandardOutput=truncate:"$R/leak1.log" -E LODESTAR_GLUETUN_RESTART=no \
  bash "$S/leak-test.sh" "$LT" "$S"
systemctl is-active v060-leak1                                                     # poll until inactive or failed
tail -n 1 "$R/leak1.log"                                                           # ok leak_test
docker inspect -f '{{.State.Health.Status}}' gluetun                               # healthy
```

**Stop if** the last line isn't `ok leak_test` or gluetun isn't healthy. Nothing crawls before this passes.

## Step 6: the soak

**testerbox only:** set the backstop now, not earlier, so a wait for the login can't use up its time. It brings the bench loop back if this run hangs. The soak needs about 24 h 35 min of its 30 h.

```sh
systemd-run --on-active=30h --unit=v060-backstop /bin/sh -c 'systemctl stop v060-soak.service; docker stop -t 60 lodestar; rm -f /etc/lodestar-bench/paused'
```

Then start the soak:

```sh
systemd-run --unit=v060-soak -p TimeoutStopSec=180 -p StandardOutput=truncate:"$R/soak.log" -p StandardError=append:"$R/soak.log" \
  bash "$S/src/docs/soak/runsheets/v060-soak.sh" "$S" "$R" "$(cat "$R/image-id")" "$SHA" "$S/src/docs/soak/tools"
cat "$R/soak.log"                                                                  # ok leak1_passed, ok guard_held, ok lodestar_started, ok lodestar_healthy
docker logs lodestar 2>&1 | grep -c 'search.swapped'                               # 1, within a few minutes: the upgraded index is in use
jq -r '.phase' "$R/run/status.json"                                                # the warm-up, then the baseline
```

- **The clock is the collector's:** 30 minutes of warm-up, then 24 h. About 24 h 35 min in all.
- **Look in every few hours:** `systemctl is-active v060-soak` reads `active`, and `run/status.json` moves on. Change nothing.
- **To stop early and keep the evidence:** `touch "$R/run/stop.request"`.

## Step 7: the end

```sh
systemctl is-active v060-soak                                                      # inactive (a clean end) or failed
cat "$R/soak.log"                                                                  # … ok collector, ok guard_released
systemd-run --unit=v060-leak2 -p StandardOutput=truncate:"$R/leak2.log" -E LODESTAR_GLUETUN_RESTART=no \
  bash "$S/leak-test.sh" "$LT" "$S"
systemctl is-active v060-leak2; tail -n 1 "$R/leak2.log"                           # poll, then ok leak_test
python3 -I "$S/src/docs/soak/tools/analyze_cr0.py" "$R/run" --format json --c-allocator mimalloc --output "$R/report.json"; echo "report $?"
python3 -I "$S/src/docs/soak/tools/analyze_cr0.py" "$R/run" --format markdown --c-allocator mimalloc --output "$R/report.md"
```

**Clean up** once the runner has the report. This deletes the test's own library and the VPN key:

```sh
LODESTAR_IMAGE=unused DOCKER_GID=unused docker compose -f "$S/compose.yaml" --project-directory "$S" --profile block down
rm -rf "${S:?}/data" "${S:?}/witness" "${S:?}/secrets" "${LT:?}"
```

**testerbox only:** `systemctl stop v060-backstop.timer; rm -f /etc/lodestar-bench/paused`, and check the loop is back within 6 minutes.

**Keep** `$R`. It stays on the machine.

## Report

```
v0.6.0 soak, <machine>
Commit / image digest:        <SHA> / <sha256:…>
VPN login (owner):            <UTC>
Leak tests, first / second:   ok|fail, <n> ok lines / ok|fail, <n> ok lines
Guard held / released:        ok|fail / ok|fail
Healthy after / index swapped: <s> / yes|no
Baseline:                     <UTC> to <UTC>, <h> h covered; gate evidence yes|no
Private-memory slope, 12-24 h: <n> MiB/h [<low>, <high>]; peak <MiB>; working set peak <MiB>; swap <MiB>
Restarts / identity changes:  <n> / <n>
Store write errors / search errors: <n> / <n>
Torrents stored:              <n>; lowest hour <n>
Stop:                         <reason>, exit code <n>
Issues listed by the analyzer: <list>
```
