#!/usr/bin/env bash
# The v0.6.0 release soak's guarded part (v060-soak-runsheet.md step 6). Run as root by
# systemd-run, after the leak test has left gluetun up and healthy:
#
#   v060-soak.sh STACK REPORT IMAGE_ID COMMIT TOOLS
#
# It holds the host guard (block-lib.sh, the fleet's reviewed functions), starts Lodestar in
# gluetun's network namespace from the image already on the machine, waits for /healthz, and runs
# the soak collector to its end: a 30 min warm-up, then 24 h. The collector records restarts, a
# changed network parent and failed reads, and stops Lodestar at the end. Whatever ends this
# script, the EXIT trap stops Lodestar, releases the guard and checks both of its rules are gone.
#
# Output is fixed names only (`ok|fail <name>`, `count <name> <n>`): no address, port or path.
set -uo pipefail
STACK=${1:?stack} REPORT=${2:?report} IMAGE_ID=${3:?image id} COMMIT=${4:?commit} TOOLS=${5:?tools}
[[ $IMAGE_ID =~ ^sha256:[0-9a-f]{64}$ && $COMMIT =~ ^[0-9a-f]{40}$ ]] || { echo "fail args_valid"; exit 2; }
# No crawler setting from this shell reaches Lodestar: the soak is of the shipped defaults.
while IFS= read -r name; do unset "$name"; done < <(compgen -e LODESTAR_)
BLOCK=$REPORT/block # block-lib.sh's folder; nothing called here uses it
# shellcheck source=/dev/null
. "$STACK/block-lib.sh"

held="" started=""
release() {
  local in mg
  trap '' HUP INT TERM
  if [[ -n $started ]] && running lodestar; then
    if stop_lodestar; then echo "ok lodestar_stopped"; else echo "fail lodestar_stopped"; fi
  fi
  [[ -n $held ]] || return
  host_guard_release
  # Read both chains first: an iptables error is a failure, never "gone".
  if ! in=$(iptables -S INPUT 2>/dev/null) || ! mg=$(iptables -t "$ICMP_TABLE" -S "$ICMP_CHAIN" 2>/dev/null) ||
    [[ $in == *"--comment $HOST_TAG "* || $mg == *"--comment $HOST_TAG "* ]]; then
    echo "fail guard_released"
  else
    echo "ok guard_released"
  fi
}
trap release EXIT
trap 'exit 143' HUP INT TERM

endpoint_read "$STACK/secrets/wg0.conf" || { echo "fail endpoint_valid"; exit 1; }
host_guard_rule
held=1
{ host_guard_hold && host_guard_held; } || { echo "fail guard_held"; exit 1; }
echo "ok guard_held"

health() { timeout 30 docker inspect --type container -f '{{.Id}} {{.State.Health.Status}}' gluetun 2>/dev/null; }
g0=$(health)
[[ $g0 == *" healthy" ]] || { echo "fail gluetun_healthy"; exit 1; }
data_dirs_ready || { echo "fail data_dirs"; exit 1; }
started=1
t0=$SECONDS
(
  export LODESTAR_IMAGE=$IMAGE_ID DOCKER_GID=unused LODESTAR_GLUETUN_RESTART=no
  timeout 240 docker compose -f "$STACK/compose.yaml" --project-directory "$STACK" \
    --profile block up -d --pull never --no-deps lodestar >/dev/null 2>&1
) || { echo "fail lodestar_started"; exit 1; }
[[ $(health) == "$g0" ]] || { echo "fail gluetun_kept"; exit 1; }
{ network_parent_ok && same_netns; } || { echo "fail network_parent"; exit 1; }
echo "ok lodestar_started"
until [[ $(curl -s -m 10 -o /dev/null -w '%{http_code}' http://127.0.0.1:8090/healthz 2>/dev/null) == 200 ]]; do
  running lodestar || { echo "fail lodestar_running"; exit 1; }
  ((SECONDS - t0 < 900)) || { echo "fail lodestar_healthy"; exit 1; }
  sleep 5
done
echo "ok lodestar_healthy"
echo "count startup_s $((SECONDS - t0))"

# The collector's own clock: 30 min of warm-up, then 24 h. --stop ends with a clean shutdown.
python3 -I "$TOOLS/linux/collect.py" --mode docker --container lodestar \
  --url http://127.0.0.1:8090 --root "$REPORT/run" --commit "$COMMIT" --intensity balanced \
  --leg main --require-gluetun --baseline-hours 24 --storage-path "$STACK" \
  --screen-thresholds "$TOOLS/../screen-thresholds.json" --stop >"$REPORT/collector.log" 2>&1
rc=$?
if ((rc == 0)); then echo "ok collector"; else echo "fail collector"; fi
exit "$rc"
