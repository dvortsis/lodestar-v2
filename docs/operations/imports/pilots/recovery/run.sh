#!/usr/bin/env bash
# The recovery run's guarded part (README step 7). Run as root by
# systemd-run, after the leak test has left gluetun up and healthy:
#
#   run.sh STACK REPORT IMAGE_ID START UNTIL
#
# 1. The host guard (block-lib.sh, the fleet's reviewed functions), held
#    and checked. Whatever ends this script (the watch's end, a stop, a
#    signal from the backstop or the disk watch), the EXIT trap stops
#    Lodestar, releases the guard and checks both of its rules are gone.
# 2. Lodestar started in gluetun's network namespace, from the local image
#    (never pulled), with gluetun left as the leak test left it.
# 3. The watch (recovery.py watch): container checks every minute, a
#    scrape every 10 minutes from START, until UNTIL.
#
# Output is fixed names only (`ok|fail <name>`): no address, port or path.
set -uo pipefail
STACK=${1:?stack} REPORT=${2:?report} IMAGE_ID=${3:?image id} START=${4:?start} UNTIL=${5:?until}
[[ $IMAGE_ID =~ ^sha256:[0-9a-f]{64}$ && $START =~ ^[0-9]+$ && $UNTIL =~ ^[0-9]+$ ]] \
  || { echo "fail args_valid"; exit 2; }
HERE=$(cd "$(dirname "$0")" && pwd)
BLOCK=$REPORT/block  # block-lib.sh's folder; nothing called here uses it
# shellcheck source=/dev/null
. "$STACK/block-lib.sh"

held=""
started=""
release() {
  trap '' HUP INT TERM
  if [[ -n $started ]]; then
    if stop_lodestar; then echo "ok lodestar_stopped"; else echo "fail lodestar_stopped"; fi
  fi
  if [[ -n $held ]]; then
    host_guard_release
    if iptables -S INPUT 2>/dev/null | grep -q -e "--comment $HOST_TAG " \
      || iptables -t "$ICMP_TABLE" -S "$ICMP_CHAIN" 2>/dev/null | grep -q -e "--comment $HOST_TAG "; then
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
(
  export LODESTAR_IMAGE=$IMAGE_ID DOCKER_GID=unused LODESTAR_GLUETUN_RESTART=no
  timeout 240 docker compose -f "$STACK/compose.yaml" --project-directory "$STACK" \
    --profile block up -d --pull never --no-deps lodestar >/dev/null 2>&1
) || { echo "fail lodestar_started"; exit 1; }
[[ $(inspect '{{.Id}}') == "$g0" ]] || { echo "fail gluetun_kept"; exit 1; }
{ network_parent_ok && same_netns; } || { echo "fail network_parent"; exit 1; }
for ((i = 0; i < 150; i++)); do  # up to 25 min: a large store counts itself at start
  [[ $(curl -s -m 10 -o /dev/null -w '%{http_code}' http://127.0.0.1:8090/healthz 2>/dev/null) == 200 ]] && break
  sleep 10
done
((i < 150)) || { echo "fail lodestar_healthy"; exit 1; }
echo "ok lodestar_started"

# 3. The watch.
python3 -I "$HERE/recovery.py" watch --start "$START" --until "$UNTIL" --out "$REPORT" --stack "$STACK"
rc=$?
if ((rc == 0)); then echo "ok watch"; else echo "fail watch"; fi
exit "$rc"
