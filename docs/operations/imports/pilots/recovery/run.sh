#!/usr/bin/env bash
# The recovery run's guarded part (README step 6). Run as root by
# systemd-run, after the leak test has left gluetun up and healthy:
#
#   run.sh STACK REPORT IMAGE_ID
#
# 0. Refuses if a backstop or the disk watch has fired or isn't set, the
#    bench loop isn't paused, automatic updates could restart Docker, or the
#    crawl's copy isn't the same as the one prepare.sh sealed, with its image.
# 1. The host guard (block-lib.sh, the fleet's reviewed functions), held
#    and checked. Whatever ends this script (the watch's end, a stop, a
#    signal from the backstop or the disk watch), the EXIT trap stops
#    Lodestar, releases the guard and checks both of its rules are gone. If
#    Docker can't say that Lodestar is down, the guard stays on, and gluetun
#    is stopped, which leaves Lodestar no network.
# 2. Lodestar started in gluetun's network namespace, from the local image
#    (never pulled), with gluetun left as the leak test left it. Up to
#    30 min for /healthz: the migration and the re-judge are done already.
# 3. Within 10 min of healthy, Lodestar must crawl (recovery.py crawling):
#    a crawler that's held, paused or switched off, or a re-judge, ends the
#    run here and not after a day.
# 4. The clock from healthy: a 30 min warm-up, then the watch
#    (recovery.py watch) for 24 h. REPORT/healthy, REPORT/start and
#    REPORT/until hold the times (epoch seconds).
#
# Output is fixed names only (`ok|fail <name>`, `count <name> <n>`): no
# address, port or path.
set -uo pipefail
STACK=${1:?stack} REPORT=${2:?report} IMAGE_ID=${3:?image id}
[[ $IMAGE_ID =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "fail args_valid"; exit 2; }
HERE=$(cd "$(dirname "$0")" && pwd)
PAUSED=${RECOVERY_PAUSED:-/etc/lodestar-bench/paused}  # the tests pass their own
HEALTHY_WITHIN=1800
CRAWLING_WITHIN=600
WARM_UP=1800
MEASURED=86400

# 0. Nothing has fired.
[[ ! -e $REPORT/backstop-fired && -e $PAUSED && ! -s $REPORT/disk.log ]] \
  || { echo "fail not_fired"; exit 2; }
for unit in apt-daily.timer apt-daily-upgrade.timer apt-daily.service apt-daily-upgrade.service; do
  case $(systemctl is-active "$unit" 2>/dev/null) in inactive|failed|unknown) ;; *) echo "fail updates_paused"; exit 2 ;; esac
done
for unit in recovery-stop.timer recovery-disk.timer; do  # the backstop and the disk watch
  [[ $(systemctl is-active "$unit" 2>/dev/null) == active ]] || { echo "fail backstop_set"; exit 2; }
done
# The crawl's copy is the prepared one, whole and unused, with its image.
[[ -s $REPORT/seal.json && ! -e $REPORT/healthy ]] \
  && python3 -I "$HERE/recovery.py" seal "$STACK/data" "$IMAGE_ID" 2>/dev/null | cmp -s - "$REPORT/seal.json" \
  || { echo "fail copy_sealed"; exit 2; }
echo "ok copy_sealed"

BLOCK=$REPORT/block  # block-lib.sh's folder; nothing called here uses it
# shellcheck source=/dev/null
. "$STACK/block-lib.sh"

# Lodestar is down only when Docker says so. One that doesn't answer isn't a
# "no" (docs/soak/tools/cr_qual/qual.sh).
lodestar_down() {
  local said until=$((SECONDS + 150)) tries=0
  while :; do
    if said=$(timeout 30 docker inspect --type container -f '{{.State.Running}}' lodestar 2>&1); then
      [[ $said == false ]] && return 0
    elif [[ ${said,,} == *"no such container"* ]]; then  # a missing socket says "no such file"
      return 0
    fi
    ((SECONDS < until && tries < 60)) || return 1
    if ((tries++ < 1)); then stop_lodestar; else timeout 30 docker kill lodestar >/dev/null 2>&1; sleep 2; fi
  done
}

held=""
started=""
release() {
  local in mg
  trap '' HUP INT TERM
  if [[ -n $started ]]; then
    if lodestar_down; then
      echo "ok lodestar_stopped"
    else  # it may still crawl, in the tunnel: the guard stays on, and gluetun goes if it can
      echo "fail lodestar_stopped"
      timeout 60 docker stop -t 10 gluetun >/dev/null 2>&1
      echo "fail guard_kept"
      return
    fi
  fi
  if [[ -n $held ]]; then
    host_guard_release
    # Read both chains first: an iptables error is a failure, never "gone".
    if ! in=$(iptables -S INPUT 2>/dev/null) || ! mg=$(iptables -t "$ICMP_TABLE" -S "$ICMP_CHAIN" 2>/dev/null); then
      echo "fail guard_released"
    elif [[ $in == *"--comment $HOST_TAG "* || $mg == *"--comment $HOST_TAG "* ]]; then
      echo "fail guard_released"
    else
      echo "ok guard_released"
    fi
  fi
}
trap release EXIT
trap 'exit 143' HUP INT TERM

# 1. The guard, for the endpoint in the root-only wg0.conf (read, never printed).
endpoint_read "$STACK/secrets/wg0.conf" || { echo "fail endpoint_valid"; exit 1; }
host_guard_rule
held=1
{ host_guard_hold && host_guard_held; } || { echo "fail guard_held"; exit 1; }
echo "ok guard_held"

# 2. Lodestar, in the namespace of the gluetun the leak test left running.
inspect() { timeout 30 docker inspect --type container -f "$1" gluetun 2>/dev/null; }
g0=$(inspect '{{.Id}}') && [[ -n $g0 ]] || { echo "fail gluetun_present"; exit 1; }
[[ $(inspect '{{if .State.Health}}{{.State.Health.Status}}{{end}}') == healthy ]] \
  || { echo "fail gluetun_healthy"; exit 1; }
data_dirs_ready || { echo "fail data_dirs"; exit 1; }
started=1
t0=$(date +%s)
(
  # No setting of this shell reaches Lodestar: Compose passes some through.
  while IFS= read -r name; do unset "$name"; done < <(compgen -e LODESTAR_)
  export LODESTAR_IMAGE=$IMAGE_ID DOCKER_GID=unused LODESTAR_GLUETUN_RESTART=no
  timeout 240 docker compose -f "$STACK/compose.yaml" --project-directory "$STACK" \
    --profile block up -d --pull never --no-deps lodestar >/dev/null 2>&1
) || { echo "fail lodestar_started"; exit 1; }
[[ $(inspect '{{.Id}}') == "$g0" ]] || { echo "fail gluetun_kept"; exit 1; }
{ network_parent_ok && same_netns; } || { echo "fail network_parent"; exit 1; }
echo "ok lodestar_started"
healthy=""
while (($(date +%s) - t0 < HEALTHY_WITHIN)); do
  running lodestar || { echo "fail lodestar_running"; exit 1; }
  [[ $(inspect '{{.Id}}') == "$g0" ]] || { echo "fail gluetun_kept"; exit 1; }
  if [[ $(curl -s -m 10 -o /dev/null -w '%{http_code}' http://127.0.0.1:8090/healthz 2>/dev/null) == 200 ]]; then
    healthy=$(date +%s); break
  fi
  sleep 30
done
[[ -n $healthy ]] || { echo "fail lodestar_healthy"; exit 1; }
echo "ok lodestar_healthy"
echo "count startup_s $((healthy - t0))"

# 3. It crawls.
python3 -I "$HERE/recovery.py" crawling --container lodestar --since "$t0" --until "$((healthy + CRAWLING_WITHIN))" >"$REPORT/crawling.json" 2>/dev/null \
  || { echo "fail lodestar_crawling"; jq -r '.stopped // empty' "$REPORT/crawling.json"; exit 1; }
echo "ok lodestar_crawling"

# 4. The clock, from healthy.
start=$((healthy + WARM_UP)) until=$((healthy + WARM_UP + MEASURED))
echo "$healthy" >"$REPORT/healthy"
echo "$start" >"$REPORT/start"
echo "$until" >"$REPORT/until"
python3 -I "$HERE/recovery.py" watch --start "$start" --until "$until" --out "$REPORT" --stack "$STACK"
rc=$?
if ((rc == 0)); then echo "ok watch"; else echo "fail watch"; fi
exit "$rc"
