#!/usr/bin/env bash
# The crawler qualification run (docs/operations/crawler-qual/README.md). Run as root by
# systemd-run, from a root-only clone at the pinned commit:
#
#   qual.sh --check STACK REPORT ENTRY PRESET IMAGE_ID COMMIT NOTICE   the dry run; it doesn't touch the VPN
#   qual.sh         STACK REPORT ENTRY PRESET IMAGE_ID COMMIT NOTICE   the run, straight after it
#   qual.sh --end   STACK REPORT ENTRY PRESET IMAGE_ID COMMIT NOTICE   only the end, if the run was cut off
#
# An entry called G-v1-crawl-<n> is the 1.0 release candidate's run (docs/operations/v1-testerbox/
# crawl.md). It takes one more argument, the REPORT folder of the qualification that passed.
# Lodestar then gets no crawler setting at all, and must show that run's preset and switches by itself.
#
# --check starts the same image with the same settings on a scratch folder, on a Docker network
# with no way out, and takes the collector and the verdict through a rehearsal of a few minutes. It
# touches neither the VPN, the host guard nor the stack's data, and removes what it made.
#
# The run: the first leak test; the host guard; Lodestar in gluetun's network namespace, on a new
# folder, with every crawler setting explicit; first-run setup, accepting only the Legal Notice
# version the run entry names; then the collector (60 min of warm-up, 24 h, and 12 h more for the
# memory line; the candidate's stops at 24 h), the host's samples and the watch. The watch also ends
# the run once a closed hour shows that its rate can't pass any more. At the end, or the
# watch's first stop: Lodestar stopped, the guard released, the second leak test, the verdict.
# Nothing crawls unless the first leak test passed.
#
# Output is fixed names only (`ok|fail <name>`, `count <name> <n>`, `saw <stop>: ...`, what made
# the watch stop at a container or the dry run's verdict fail, and `hour <n>: ...`, the rate of each
# closed hour) and the verdict's own text: no address, port, path or torrent name.
#
# Exit: the verdict's (0 PASS, 3 FAIL, 4 NO VERDICT, 5 withheld); 1 when there's none.
set -uo pipefail
umask 077
mode=run
case ${1:-} in --check) mode=check; shift ;; --end) mode=end; shift ;; esac
STACK=${1:?stack} REPORT=${2:?report} ENTRY=${3:?entry} PRESET=${4:?preset} IMAGE_ID=${5:?image id} COMMIT=${6:?commit} NOTICE=${7:?notice version} QUALIFIED=${8:-}
[[ $ENTRY =~ ^G-(cr-qual|v1-crawl)-[0-9]{1,3}$ && $PRESET =~ ^(balanced|aggressive)$ && $IMAGE_ID =~ ^sha256:[0-9a-f]{64}$ &&
  $COMMIT =~ ^[0-9a-f]{40}$ && $NOTICE =~ ^[1-9][0-9]{0,2}$ ]] || { echo "fail args_valid"; exit 1; }
candidate=""
[[ $ENTRY != G-v1-* ]] || candidate=1
[[ -n $candidate && -d $QUALIFIED || -z $candidate && -z $QUALIFIED ]] || { echo "fail args_valid"; exit 1; }
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
TOOLS=$(dirname "$HERE")
ROOT=$(cd "$TOOLS/../../.." && pwd)
PAUSED=${QUAL_PAUSED:-/etc/lodestar-bench/paused}  # the tests pass their own
API_URL=http://127.0.0.1:8090
MIN_FREE_GIB=60
START_LIMIT=${QUAL_START_LIMIT:-150}  # from Lodestar's start to the collector's: the analyzer allows 180 s to the first reading
PY=(python3 -I)
# No setting from this shell reaches Lodestar.
while IFS= read -r name; do unset "$name"; done < <(compgen -e LODESTAR_)
BLOCK=$REPORT/block  # block-lib.sh's folder; nothing called here uses it
# shellcheck source=/dev/null
. "$STACK/block-lib.sh" || { echo "fail block_lib"; exit 1; }
# Raw errors can name paths and addresses: kept beside the log, never in it.
exec 2>>"$REPORT/errors.log"

die() { echo "fail $1"; exit 1; }
# One at a time: --end would take the guard off under a second leak test that still runs. The
# leak test keeps the lock, so it holds even if this script is killed over it.
exec 9>"$REPORT/lock"
flock -n 9 || die already_running
settings=() expected=""
if [[ -n $candidate ]]; then
  expected=$("${PY[@]}" "$HERE/watch.py" qualified "$QUALIFIED") || die qualified
  [[ $(jq -r .preset <<<"$expected") == "$PRESET" ]] || die qualified_preset
else
  mapfile -t settings < <("${PY[@]}" "$HERE/watch.py" env "$PRESET")
  ((${#settings[@]} >= 13)) || die settings
fi
tools_commit=$(git -C "$ROOT" rev-parse HEAD) && [[ $tools_commit =~ ^[0-9a-f]{40}$ ]] || die tools_commit
changed=$(git -C "$ROOT" status --porcelain) && [[ -z $changed ]] || die tools_unchanged
SPEC_COMMIT=$tools_commit

free_gib() { df -BG --output=avail -- "$1" | tail -n 1 | tr -dc 0-9; }
healthz() { [[ $(curl -s -m 10 -o /dev/null -w '%{http_code}' "$1/healthz") == 200 ]]; }

preflight() {
  local f label device free timer
  for f in compose.yaml block-lib.sh leak-test.sh; do
    cmp -s "$STACK/$f" "$ROOT/infra/fleet/steps/vm/$f" || die "same_${f%.*}"
  done
  label=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$IMAGE_ID")
  [[ $label == "$COMMIT" ]] || die image_commit
  [[ -e $PAUSED ]] || die bench_paused
  [[ ! -e $REPORT/backstop-fired ]] || die backstop_not_fired
  # An update could restart Docker mid-run. The sheet stops these, and starts them again after.
  for timer in apt-daily.timer apt-daily-upgrade.timer; do
    [[ $(systemctl is-active "$timer") != active ]] || die updates_paused
  done
  [[ $(systemctl is-active cr-qual-backstop.timer) == active ]] || die backstop_set
  [[ $(timedatectl show -p NTPSynchronized --value) == yes ]] || die clock_synchronized
  free=$(free_gib "$STACK")
  [[ $free =~ ^[0-9]+$ ]] && ((free >= MIN_FREE_GIB)) || die disk_free
  uplink=$(ip -4 route get 1.1.1.1 | sed -n 's/.* dev \([^ ]*\) .*/\1/p' | head -n 1)
  [[ $uplink =~ ^[A-Za-z0-9_.][A-Za-z0-9_.-]{0,14}$ ]] || die uplink_found
  device=$(readlink -f -- "$(df --output=source -- "$STACK" | tail -n 1)")
  device=${device##*/}
  [[ $device =~ ^[a-z0-9_-]{1,32}$ ]] || die device_found
  DEVICE=$device
  echo "ok preflight"
}

# First-run setup as start-block.sh does it: the token from Lodestar's own log, the one notice
# version the run entry names, and a random password that stays in a root-only file.
first_setup() {  # container url password-file
  local token="" served pw answer until=$((SECONDS + 90))
  while [[ -z $token ]] && ((SECONDS < until)); do
    token=$(timeout 30 docker logs "$1" 2>&1 | grep -oE 'enter setup token [0-9A-F]{4}(-[0-9A-F]{4}){3}' | tail -n 1 | cut -d' ' -f4)
    [[ -n $token ]] || sleep 2
  done
  [[ $token =~ ^[0-9A-F]{4}(-[0-9A-F]{4}){3}$ ]] || { echo "fail setup_token"; return 1; }
  served=$(curl -s -m 20 "$2/api/v1/legal/notice" | grep -oE '"version":[0-9]{1,6}' | head -n 1 | cut -d: -f2)
  if [[ $served != "$NOTICE" ]]; then  # a changed notice is never accepted for the owner
    echo "count notice_version_served ${served:-0}"
    echo "fail notice_version"
    return 1
  fi
  pw=$(od -An -tx1 -N24 /dev/urandom | tr -dc '0-9a-f')
  [[ ${#pw} -eq 48 ]] && printf '%s\n' "$pw" >"$3" || { echo "fail password_made"; return 1; }
  answer=$(printf '{"token":"%s","password":"%s","notice_version":%s}' "$token" "$pw" "$NOTICE" |
    curl -s -m 20 -i -H 'Content-Type: application/json' --data-binary @- "$2/api/v1/setup" | tr -d '\r')
  [[ $(head -n 1 <<<"$answer") =~ ^HTTP/[0-9.]+\ 200 ]] || { echo "fail setup_done"; return 1; }
  echo "ok setup_done"
  start_crawl "$2" "$answer"
}

# Answers "Do you use a VPN?", which a new version's first crawl waits for: this machine's network is
# already the VPN's. A version up to 0.6.1 doesn't ask (404), and crawls. Whatever it answered,
# Lodestar itself must then say that it crawls, or the run would find out at its end. The
# session goes in on standard input, never as an argument.
start_crawl() {  # url setup-answer
  local cookie page session code until=$((SECONDS + ${QUAL_CRAWL_WAIT:-30}))
  cookie=$(grep -ioE '^set-cookie: [^;]+' <<<"$2" | head -n 1 | cut -d' ' -f2-)
  page=$(grep -oE '"page_value":"[^"]*"' <<<"$2" | head -n 1 | cut -d'"' -f4)
  session=$(printf 'header = "Cookie: %s"\nheader = "X-Lodestar-Page: %s"\n' "$cookie" "${page:-none}")
  code=$(curl -s -m 20 -o /dev/null -w '%{http_code}' -K - -H 'Content-Type: application/json' -d '{"vpn":false}' "$1/api/v1/crawler/start" <<<"$session")
  [[ $code == 200 || $code == 404 ]] || { echo "fail crawl_started"; return 1; }
  until [[ $(curl -s -m 20 -K - "$1/api/v1/crawler" <<<"$session" | jq -r .state) == running ]]; do
    ((SECONDS < until)) || { echo "fail crawler_running"; return 1; }
    sleep 1
  done
  echo "ok crawler_running"
}

write_qual() {  # path; written before Lodestar starts, once the folder was seen empty
  printf '{"schema":1,"kind":"cr_qual_run","entry_id":"%s","preset":"%s","commit":"%s","image_id":"%s","tools_commit":"%s","notice_version":%s,"fresh_folder":true,"written_utc":"%s"%s}\n' \
    "$ENTRY" "$PRESET" "$COMMIT" "$IMAGE_ID" "$tools_commit" "$NOTICE" "$(date -u +%FT%TZ)" "${expected:+,\"qualified\":$expected}" >"$1.part" && mv -- "$1.part" "$1"
}

collect_args() {  # root url password-file salt-file tail-hours
  local later arm=B
  [[ $PRESET == aggressive ]] && arm=A
  later=$(date -u -d '+3 days' +%FT%TZ)  # updates and backups are off until the sheet's last step
  COLLECT=("$TOOLS/linux/collect.py" --mode docker --url "$2" --root "$1" --commit "$COMMIT" --run-kind comb
    --spec-commit "$SPEC_COMMIT" --password-file "$3" --identity-salt-file "$4" --intensity "$PRESET"
    --round 2 --attempt cr-qual --day 1 --arm "$arm" --storage-path "$STACK"
    --checklist auto_update=excluded --next-run "auto_update=$later" --checklist backup=excluded --next-run "backup=$later")
  [[ -n $candidate ]] || COLLECT+=(--tail-hours "$5")
}

GOOD_START='.network.gluetun_network_parent == true and .clock.ntp_start.synchronized == true
  and (.clock.ntp_start.offset_seconds | type) == "number" and (.config.unknown_switch_env // []) == []
  and .config.config_file == "absent"'
# What the dry run tested, for the run to compare: another image, preset or entry needs its own.
CHECKED="$ENTRY $PRESET $IMAGE_ID $COMMIT $NOTICE $tools_commit${expected:+ $expected}"

# The run's own Compose step, up to creating the containers: under another project and other
# names, on empty folders, and never started. It shows that Compose takes a local image by its id.
compose_check() {  # name folder
  local c=(timeout 240 docker compose -p "$1" -f "$STACK/compose.yaml" --project-directory "$2" --profile block) rc=0
  mkdir -p "$2/secrets" && : >"$2/secrets/wg0.conf" || return 1
  (
    export "${settings[@]}" LODESTAR_IMAGE="$IMAGE_ID" DOCKER_GID=unused LODESTAR_GLUETUN_RESTART=no LODESTAR_ARM_SUFFIX=-check
    "${c[@]}" up --no-start gluetun && "${c[@]}" up --no-start --pull never --no-deps lodestar &&
      [[ $(docker inspect --type container -f '{{.Image}} {{.HostConfig.NetworkMode}}' lodestar-check) == \
        "$IMAGE_ID container:$(docker inspect --type container -f '{{.Id}}' gluetun-check)" ]]
  ) >/dev/null || rc=1
  LODESTAR_IMAGE=unused DOCKER_GID=unused LODESTAR_ARM_SUFFIX=-check "${c[@]}" down >/dev/null || rc=1
  return "$rc"
}

# ---------------------------------------------------------------- the dry run
# What the rehearsal's verdict.json must not say. Each name is one of these fixed ones, never the file's own
# text. "fine" when there's none, so an empty file can't pass.
CHECK_VERDICT='def among($names): if type == "array" then . as $seen | $names[] | select(. as $n | $seen | index($n) != null)
  else error("no list") end;
[(if (.invalid | index("rehearsal")) != null then empty else "not_a_rehearsal" end), (if .lines == null then "no_lines" else empty end),
  (.invalid | among(["other_version", "run_record_unusable", "wrong_image", "wrong_commit", "records_dont_match",
    "settings_not_confirmed", "settings_from_outside", "evidence_unreadable", "evidence_unforeseen"])),
  (.failed_checks | among(["declared_preset", "declared_switches", "safe_restart_on", "preset_stayed_declared",
    "switches_stayed_declared", "effective_switches_recorded", "configuration_identity_recorded", "declaration_entry_found",
    "witness_host_mounted_outside_data_dir", "host_checklist_complete", "ntp_synchronized", "required_series_present"]))
] | if . == [] then "fine" else join(" ") end'
OTHER_VERSION='.other_version | "slots \([.slots[] | floor | tostring] | join(" ")), expected \(.slots_expected | floor), intervals over the rate \(.intervals_over_rate | floor)"'
check_verdict() {  # verdict.py's exit code, its verdict.json; says what's wrong, so one stopped dry run is enough
  local wrong numbers
  wrong=$(jq -er "$CHECK_VERDICT" "$2") || wrong=report_unreadable
  [[ $1 == 4 ]] || wrong="exit_$1 $wrong"
  [[ $wrong != fine ]] || return 0
  echo "saw check_verdict: ${wrong% fine}"
  if [[ " $wrong " == *" other_version "* ]] && numbers=$(jq -er "$OTHER_VERSION" "$2"); then echo "saw other_version: $numbers"; fi
  return 1
}
if [[ $mode == check ]]; then
  scratch=$REPORT/check
  [[ ! -e $scratch && ! -e $REPORT/checked ]] || die check_fresh
  preflight
  for f in endpoint_read host_guard_rule host_guard_hold host_guard_held host_guard_release data_dirs_ready \
    stop_lodestar running network_parent_ok same_netns; do
    declare -F "$f" >/dev/null || die "function_$f"
  done
  iptables -S INPUT >/dev/null && iptables -t "$ICMP_TABLE" -S "$ICMP_CHAIN" >/dev/null || die iptables
  env LODESTAR_IMAGE="$IMAGE_ID" DOCKER_GID=unused docker compose -f "$STACK/compose.yaml" --project-directory "$STACK" \
    --profile block config --quiet || die compose
  # The stack usually holds the VPN connection already, and with it the run's port.
  [[ -n $candidate ]] || running gluetun || ! (exec 3<>/dev/tcp/127.0.0.1/8090) 2>/dev/null || die port_free
  name=cr-qual-check-$$
  # shellcheck disable=SC2329 # run by the trap
  clean() {
    docker rm -f "$name" lodestar-check gluetun-check >/dev/null
    docker network rm "$name" "$name-compose_default" >/dev/null
    rm -rf -- "${scratch:?}/data" "${scratch:?}/witness" "${scratch:?}/secrets" "${scratch:?}/compose"
  }
  trap clean EXIT
  trap 'exit 143' HUP INT TERM
  mkdir -p "$scratch/secrets" && install -d -o "$LODESTAR_UID" -g "$LODESTAR_UID" -m 0755 "$scratch/data" "$scratch/witness" || die check_folders
  od -An -tx1 -N32 /dev/urandom | tr -dc '0-9a-f' >"$scratch/secrets/salt"
  write_qual "$scratch/qual.json" || die check_folders
  compose_check "$name-compose" "$scratch/compose" || die check_compose
  echo "ok check_compose"
  envs=() began=$SECONDS
  for s in "${settings[@]}"; do envs+=(-e "$s"); done
  before=$(date +%s)
  docker network create --internal "$name" >/dev/null &&
    docker run -d --name "$name" --pull never --network "$name" "${envs[@]}" -e LODESTAR_SCRAPE_ENABLED=false \
      -v "$scratch/data:/data" -v "$scratch/witness:/var/lib/lodestar-witness" "$IMAGE_ID" >/dev/null || die check_started
  # At once: the run's watch can begin in the second in which Lodestar started, too.
  "${PY[@]}" "$HERE/watch.py" probe "$name" --data "$scratch/data" --since "$before" || die check_watch
  url=http://$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$name"):8090
  until healthz "$url"; do
    running "$name" && ((SECONDS - began < START_LIMIT)) || die check_healthy
    sleep 2
  done
  echo "ok check_healthy"
  first_setup "$name" "$url" "$scratch/secrets/password" || exit 1
  collect_args "$scratch/run" "$url" "$scratch/secrets/password" "$scratch/secrets/salt" 1
  timeout 900 "${PY[@]}" "${COLLECT[@]}" --container "$name" --rehearsal --warmup-minutes 1 --baseline-hours 1 \
    --hour-seconds 120 >"$scratch/collector.log" 2>&1 || die check_collector
  echo "ok check_collector"
  # The verdict must read it all, find every setting in effect, and refuse to judge a rehearsal.
  # With nobody to reach, the checks that each switch did something can't pass, so they're not asked.
  "${PY[@]}" "$HERE/verdict.py" "$scratch" --out "$scratch/verdict" >/dev/null
  check_verdict "$?" "$scratch/verdict/verdict.json" || die check_verdict
  echo "ok check_verdict"
  # The watch's look at a closed hour, on made-up hours in this rehearsal's own format.
  "${PY[@]}" "$HERE/watch.py" early "$scratch" || die check_early_stop
  docker stop -t 60 "$name" >/dev/null && [[ $(docker inspect -f '{{.State.ExitCode}}' "$name") == 0 ]] || die check_clean_stop
  echo "$CHECKED" >"$REPORT/checked"
  echo "ok check"
  exit 0
fi

# ---------------------------------------------------------------- the end
leak_test() {  # log
  LODESTAR_GLUETUN_RESTART=no timeout 1800 bash "$STACK/leak-test.sh" "$STACK/leaktest" "$STACK" >"$1"
  [[ $(tail -n 1 "$1") == "ok leak_test" ]]
}

release_guard() {
  local in mg
  host_guard_release
  # Read both chains first: an iptables error is a failure, never "gone".
  if ! in=$(iptables -S INPUT) || ! mg=$(iptables -t "$ICMP_TABLE" -S "$ICMP_CHAIN") ||
    [[ $in == *"--comment $HOST_TAG "* || $mg == *"--comment $HOST_TAG "* ]]; then
    echo "fail guard_released"
  else
    echo "ok guard_released"
  fi
}

# Lodestar is down only when Docker says so. One that doesn't answer isn't a "no".
lodestar_down() {
  local said until=$((SECONDS + ${QUAL_STOP_WAIT:-150})) tries=0
  while :; do
    if said=$(timeout 30 docker inspect --type container -f '{{.State.Running}}' lodestar 2>&1); then
      [[ $said == false ]] && return 0
    elif [[ ${said,,} == *"no such container"* ]]; then  # a missing socket says "no such file"
      return 0
    fi
    ((SECONDS < until)) || return 1
    if ((tries++ < 1)); then stop_lodestar; else timeout 30 docker kill lodestar >/dev/null; sleep 2; fi
  done
}

# A leak test that was cut off is run again, its log kept. One that ended, or that had already
# failed a check, stands.
leak_log_stands() { [[ -e $1 ]] && grep -qE '^fail |^ok leak_test$' "$1"; }
set_aside() { [[ ! -e $1 ]] || mv -- "$1" "$1.cut-$(date +%s)"; }

# How Lodestar's process ended, in Docker's own words, and which leak-test logs are this run's.
write_end() {
  local code="" oom="" at="" process="" logs="" f
  IFS='|' read -r code oom at process < <(docker inspect --type container \
    -f '{{.State.ExitCode}}|{{.State.OOMKilled}}|{{.State.FinishedAt}}|{{.Id}}:{{.State.StartedAt}}' lodestar)
  [[ $code =~ ^[0-9]{1,3}$ && $oom =~ ^(true|false)$ && $at =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]{8,18}Z$ &&
    $process =~ ^[0-9a-f]{64}:[0-9T:.Z-]{20,30}$ ]] ||
    { code=null oom=false at=$(date -u +%FT%TZ) process=""; echo "fail exit_code_read"; }
  process=${process:+\"$process\"}
  for f in leak1.log leak2.log leak2-retest.log; do
    [[ ! -e $REPORT/$f ]] || logs+=${logs:+,}\"$f\":\"$(sha256sum <"$REPORT/$f" | cut -d' ' -f1)\"
  done
  printf '{"schema":1,"entry_id":"%s","process_identity":%s,"stopped_utc":"%s","exit_code":%s,"oom_killed":%s,"leak_logs":{%s}}\n' \
    "$ENTRY" "${process:-null}" "$at" "$code" "$oom" "$logs" >"$REPORT/end.json.part" && mv -- "$REPORT/end.json.part" "$REPORT/end.json"
}

the_end() {  # the second leak test, straight after the stop, then the verdict
  local rc
  [[ ! -e $REPORT/verdict/verdict.md ]] || die end_fresh
  set_aside "$REPORT/verdict"
  leak_log_stands "$REPORT/leak2.log" || { set_aside "$REPORT/leak2.log"; leak_test "$REPORT/leak2.log"; }
  if [[ $(tail -n 1 "$REPORT/leak2.log") == "ok leak_test" ]]; then
    echo "ok leak2"
  else
    echo "fail leak2"
    # One retest, on the same file, only when the handshake never completed. verdict.py decides
    # whether it counts.
    if grep -qx "fail wireguard_handshake_never_completed" "$REPORT/leak2.log"; then
      leak_log_stands "$REPORT/leak2-retest.log" || { set_aside "$REPORT/leak2-retest.log"; leak_test "$REPORT/leak2-retest.log"; }
      if [[ $(tail -n 1 "$REPORT/leak2-retest.log") == "ok leak_test" ]]; then echo "ok leak2_retest"; else echo "fail leak2_retest"; fi
    fi
  fi
  write_end || echo "fail end_record"
  "${PY[@]}" "$HERE/verdict.py" "$REPORT" --out "$REPORT/verdict"
  rc=$?
  # A code counts only with a new verdict.json that says the same (the folder is always new).
  case $rc:$(jq -r .verdict "$REPORT/verdict/verdict.json") in
    0:PASS|3:FAIL|"4:NO VERDICT"|5:*) ;;
    *) echo "fail verdict"; rc=1 ;;
  esac
  exit "$rc"
}

if [[ $mode == end ]]; then
  QUAL_STOP_WAIT=0 lodestar_down || die lodestar_stopped  # asked once: --end stops nothing
  [[ -e $REPORT/qual.json ]] || die run_started
  release_guard  # a run that was killed, or couldn't tell that Lodestar was down, left it on
  the_end
fi

# ---------------------------------------------------------------- the run
held="" started="" collector="" sampler="" watch=""
ends() {  # pid seconds
  local until=$((SECONDS + $2))
  while kill -0 "$1"; do
    ((SECONDS < until)) || return 1
    sleep 1
  done
}
finish() {  # pid: asked, then made to, so a hung helper never holds up the end
  ends "$1" 0 || { kill "$1"; ends "$1" "${QUAL_TERM_WAIT:-30}"; } || kill -KILL "$1"
  wait "$1"
}
# shellcheck disable=SC2329 # run by the trap
cleanup() {
  trap '' HUP INT TERM
  [[ -z $watch ]] || kill "$watch"
  [[ -z $collector ]] || kill "$collector"
  [[ -z $sampler ]] || kill "$sampler"
  if [[ -n $started ]]; then
    if lodestar_down; then
      echo "ok lodestar_stopped"
    else  # it may still crawl, in the tunnel: the guard stays on, and gluetun goes if it can
      echo "fail lodestar_stopped"
      timeout 60 docker stop -t 10 gluetun >/dev/null
      [[ -z $held ]] || echo "fail guard_kept"
      return
    fi
  fi
  [[ -z $held ]] || release_guard
  [[ -z $collector ]] || finish "$collector"
  [[ -z $sampler ]] || finish "$sampler"
}
trap cleanup EXIT
trap 'exit 143' HUP INT TERM

[[ ! -e $STACK/data && ! -e $STACK/witness && ! -e $REPORT/run && ! -e $REPORT/qual.json && ! -e $REPORT/end.json &&
  ! -e $REPORT/leak1.log && ! -e $REPORT/leak2.log && ! -e $REPORT/leak2-retest.log ]] || die run_fresh
[[ -e $REPORT/checked && $(<"$REPORT/checked") == "$CHECKED" ]] || die check_passed
preflight
[[ $(stat -c '%U %a' "$STACK/secrets/wg0.conf") == "root 600" && -s $STACK/secrets/wg0.conf ]] || die vpn_file
! running lodestar || die nothing_crawls
install -d -m 0755 "$STACK/leaktest" && install -m 0644 "$STACK/compose.yaml" "$STACK/block-lib.sh" "$STACK/leaktest/" || die leaktest_folder
if leak_test "$REPORT/leak1.log"; then echo "ok leak1"; else die leak1; fi

endpoint_read "$STACK/secrets/wg0.conf" || die endpoint_valid
host_guard_rule
held=1
host_guard_hold && host_guard_held || die guard_held
echo "ok guard_held"
g0=$(docker inspect --type container -f '{{.Id}} {{.State.Health.Status}}' gluetun)
[[ $g0 == *" healthy" ]] || die gluetun_healthy

data_dirs_ready || die data_dirs
[[ -z $(ls -A -- "$STACK/data") && -z $(ls -A -- "$STACK/witness") ]] || die folder_empty
write_qual "$REPORT/qual.json" || die run_record
od -An -tx1 -N32 /dev/urandom | tr -dc '0-9a-f' >"$STACK/secrets/salt" || die salt
started=1 up_at=$SECONDS
(
  export "${settings[@]}" LODESTAR_IMAGE="$IMAGE_ID" DOCKER_GID=unused LODESTAR_GLUETUN_RESTART=no
  timeout 240 docker compose -f "$STACK/compose.yaml" --project-directory "$STACK" \
    --profile block up -d --pull never --no-deps lodestar >/dev/null
) || die lodestar_started
[[ $(docker inspect --type container -f '{{.Id}} {{.State.Health.Status}}' gluetun) == "$g0" ]] || die gluetun_kept
network_parent_ok && same_netns || die network_parent
until healthz "$API_URL"; do
  running lodestar && ((SECONDS - up_at < START_LIMIT)) || die lodestar_healthy
  sleep 2
done
echo "ok lodestar_healthy"
first_setup lodestar "$API_URL" "$STACK/secrets/password" || exit 1

((SECONDS - up_at < START_LIMIT)) || die started_in_time
collect_args "$REPORT/run" "$API_URL" "$STACK/secrets/password" "$STACK/secrets/salt" 12
"${PY[@]}" "${COLLECT[@]}" --container lodestar >"$REPORT/collector.log" 2>&1 9>&- &
collector=$!
"${PY[@]}" "$TOOLS/linux/host_samples.py" run --out "$REPORT/host.jsonl" --device "$DEVICE" --uplink "$uplink" 9>&- &
sampler=$!
"${PY[@]}" "$HERE/watch.py" run --entry "$ENTRY" --run "$REPORT/run" --out "$REPORT" --data "$STACK/data" --collector-pid "$collector" 9>&- &
watch=$!
# What would void the run at the end is looked for now, after the first reading, not a day later.
until [[ -s $REPORT/run/samples.jsonl ]]; do
  kill -0 "$collector" && ((SECONDS - up_at < 240)) || die first_reading
  sleep 1
done
jq -e "$GOOD_START" "$REPORT/run/run.json" >/dev/null || die good_start
echo "ok crawling"
wait "$watch"; watch=""
stop=$(jq -r '.stop // "none"' "$REPORT/watch.json")

collector_ends() { ends "$collector" "$1"; }
case $stop in
  none) ;;
  # Lodestar's own failure: the collector sees it too, and records how it ended.
  lodestar_*) collector_ends 240 ;;
  # A symptom, a rate that can't pass any more, or a stop on purpose: the collector ends before anything is taken down.
  scrape_*|collector_lost|watch_error|backstop|stopped_by_hand|rate_*) : >"$REPORT/run/stop.request"; collector_ends "${QUAL_COLLECTOR_WAIT:-120}" ;;
  # The VPN or the machine: the crawl stops first.
  *) stop_lodestar ;;
esac
[[ $stop == none ]] || : >"$REPORT/run/stop.request"
collector_ends "${QUAL_COLLECTOR_WAIT:-120}"
lodestar_down || exit 1  # before a hung collector is dealt with; the trap tries once more, and says so
finish "$collector"; collector=""
echo "ok lodestar_stopped"; started=""
kill "$sampler"; finish "$sampler"; sampler=""
release_guard; held=""
the_end
