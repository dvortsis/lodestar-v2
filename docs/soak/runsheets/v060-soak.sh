#!/usr/bin/env bash
# The v0.6.0 release soak's guarded part (v060-soak-runsheet.md step 6). Run as root by
# systemd-run, after the leak test has left gluetun up and healthy:
#
#   v060-soak.sh STACK REPORT IMAGE_ID COMMIT TOOLS
#   v060-soak.sh --check STACK REPORT IMAGE_ID COMMIT TOOLS
#
# --check is the dry run (step 4), before the VPN login: it checks everything below that needs no
# tunnel, then runs the same image on a scratch copy of the folder, with nobody to crawl and
# tracker scraping off, and the collector and analyzer on it for a few minutes. It touches neither the
# guard nor the stack's own data.
#
# It holds the host guard (block-lib.sh, the fleet's reviewed functions), starts Lodestar in
# gluetun's network namespace from the image already on the machine, waits for /healthz, and runs
# the soak collector to its end: a 30 min warm-up, then 24 h. The collector records restarts, a
# changed network parent and failed reads, and stops Lodestar at the end. Whatever ends this
# script, the EXIT trap stops Lodestar, releases the guard and checks both of its rules are gone.
#
# Output is fixed names only (`ok|fail <name>`, `count <name> <n>`): no address, port or path.
set -uo pipefail
check=""
[[ ${1:-} == --check ]] && { check=1; shift; }
STACK=${1:?stack} REPORT=${2:?report} IMAGE_ID=${3:?image id} COMMIT=${4:?commit} TOOLS=${5:?tools}
[[ $IMAGE_ID =~ ^sha256:[0-9a-f]{64}$ && $COMMIT =~ ^[0-9a-f]{40}$ ]] || { echo "fail args_valid"; exit 2; }
# No crawler setting from this shell reaches Lodestar: the soak is of the shipped defaults.
while IFS= read -r name; do unset "$name"; done < <(compgen -e LODESTAR_)
BLOCK=$REPORT/block # block-lib.sh's folder; nothing called here uses it
# shellcheck source=/dev/null
. "$STACK/block-lib.sh"

if [[ -n $check ]]; then
  bad=0
  # Raw errors can name paths and addresses: kept beside the log, never in it.
  exec 2>"$REPORT/check-errors.log"
  # Its own container and network, so it never touches one it didn't create.
  name=lodestar-check-$$
  ok() { if "${@:2}" >/dev/null 2>&1; then echo "ok $1"; else echo "fail $1"; bad=1; fi; }
  scratch=$REPORT/check
  # shellcheck disable=SC2329 # run by the trap
  clean() {
    docker rm -f "$name" >/dev/null 2>&1
    docker network rm "$name" >/dev/null 2>&1
    rm -rf "$scratch/data"
  }
  [[ ! -e $scratch ]] || { echo "fail check_fresh"; exit 2; }
  trap clean EXIT
  trap 'exit 143' HUP INT TERM
  for f in endpoint_read host_guard_rule host_guard_hold host_guard_held host_guard_release \
    data_dirs_ready stop_lodestar running network_parent_ok same_netns; do
    ok "function_$f" declare -F "$f"
  done
  ok guard_names test -n "${HOST_TAG:-}" -a -n "${ICMP_TABLE:-}" -a -n "${ICMP_CHAIN:-}" -a -n "${LODESTAR_UID:-}"
  ok iptables_input iptables -S INPUT
  ok iptables_icmp iptables -t "${ICMP_TABLE:-none}" -S "${ICMP_CHAIN:-none}"
  ok compose env LODESTAR_IMAGE="$IMAGE_ID" DOCKER_GID=unused docker compose -f "$STACK/compose.yaml" \
    --project-directory "$STACK" --profile block config --quiet
  label=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$IMAGE_ID" 2>/dev/null)
  ok image_commit test "$label" = "$COMMIT"
  ok stack_data test -s "$STACK/data/lodestar.db"
  ok port_free bash -c '! (exec 3<>/dev/tcp/127.0.0.1/8090) 2>/dev/null'
  # The same image on a copy of the folder. The collector needs the DHT's metrics, so the DHT is
  # on, but bound to the container's loopback with nobody to ask; and an internal network has no
  # way out of the machine.
  mkdir -p "$scratch" && cp -a "$STACK/data" "$scratch/data" &&
    printf '[dht]\nbind = ["127.0.0.1:0"]\nbootstrap = []\n' >"$scratch/data/config.toml" &&
    chown 65532:65532 "$scratch/data/config.toml" &&
    docker network create --internal "$name" >/dev/null &&
    docker run -d --name "$name" --pull never --network "$name" \
      -e LODESTAR_SCRAPE_ENABLED=false \
      -v "$scratch/data:/data" "$IMAGE_ID" >/dev/null
  address=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$name" 2>/dev/null)
  until [[ $(curl -s -m 5 -o /dev/null -w '%{http_code}' "http://$address:8090/healthz" 2>/dev/null) == 200 ]]; do
    if ! running "$name" || ((SECONDS > 180)); then echo "fail check_healthy"; exit 1; fi
    sleep 2
  done
  echo "ok check_healthy"
  # Four minutes of the collector itself, marked as a rehearsal, then the analyzer on it. With
  # nobody to sample the clock must stay shut, and the result must say what it waits for.
  (sleep 240; touch "$scratch/run/stop.request") &
  timeout 540 python3 -I "$TOOLS/linux/collect.py" --mode docker --container "$name" \
    --url "http://$address:8090" --root "$scratch/run" --commit "$COMMIT" --intensity balanced --leg main \
    --rehearsal --warmup-minutes 1 --baseline-hours 0.05 --storage-path "$STACK" \
    --screen-thresholds "$TOOLS/../screen-thresholds.json" --stop >"$scratch/collector.log" 2>&1
  ok check_collector python3 -I -c 'import json, sys
r = json.load(open(sys.argv[1] + "/result.json"))
rows = [json.loads(x) for x in open(sys.argv[1] + "/samples.jsonl")]
sys.exit(not (r["reason"] == "operator_stop" and r["waiting_for"] == "first_sample"
              and len(rows) >= 3 and all(x["metrics_ok"] for x in rows)))' "$scratch/run"
  ok check_clean_stop test "$(docker inspect -f '{{.State.ExitCode}}' "$name" 2>/dev/null)" = 0
  ok check_analyzer python3 -I "$TOOLS/analyze_cr0.py" "$scratch/run" --format json --c-allocator mimalloc \
    --output "$scratch/report.json"
  if ((bad)); then echo "fail check"; else echo "ok check"; fi
  exit "$bad"
fi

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

# The first leak test (step 5) must have passed: nothing crawls before that.
[[ $(tail -n 1 "$REPORT/leak1.log" 2>/dev/null) == "ok leak_test" ]] || { echo "fail leak1_passed"; exit 1; }
echo "ok leak1_passed"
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
