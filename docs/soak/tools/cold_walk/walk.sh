#!/usr/bin/env bash
# The cold walk on testerbox (docs/operations/v1-testerbox/walk.md). Run as root by systemd-run,
# from a root-only clone at the pinned commit:
#
#   walk.sh           STACK REPORT ENTRY IMAGE TAG COMMIT NOTICE   prepares the walk, watches it, ends it
#   walk.sh --end     (the same)                                   only the end, if the walk was cut off
#   walk.sh --down    (the same)                                   only takes the walk down: the backstop's part
#   walk.sh --report  (the same)                                   prints the fresh session's report, or why not
#
# The walk: the first leak test and the host guard, by qual.sh's way. Then a Docker daemon of the
# walk's own, in gluetun's network namespace, with its own iptables rules, NAT and forwarding off:
# all that the fresh session starts there has gluetun's network or none. That daemon knows the real
# VPN container only by a stand-in called `gluetun`, which sleeps and shares its network. While the
# walk runs, `docker` on this machine is that daemon's: a wrapper in /usr/local/bin. This script
# never sees the wrapper. It stops the walk when the VPN container changes, when something new
# runs in testerbox's own Docker (it stops that container), or when a Lodestar runs without Docker
# (it kills nothing by name: `saw stop: lodestar_outside` means that somebody has to, at once).
#
# The end: the wrappers only say that the walk has ended, until the sheet's last step removes them, so a
# session that still works can't reach testerbox's own Docker by them. The daemon goes, with every container, image, network and volume of the
# walk, because they are all in the daemon's one volume. Then testerbox's own lists, the VPN
# container and the stack's files are compared with those from before, the guard is released, and the
# second leak test runs. The walk's folder stays until the sheet's last step.
#
# The fresh session runs as the user that REPORT/walker names (the sheet writes its number there). That
# user gets the walk's folder and the daemon's socket.
#
# It stops mistakes, not an attack: the walk's daemon is privileged, and the session can become root.
#
# Output is fixed names and counts only: no address, port, path or torrent name (--report prints
# the session's own report, once nothing in it looks like one).
# Exit: 0 when every line is ok, else 1.
set -uo pipefail
umask 077
mode=run
case ${1:-} in --end | --down | --report) mode=${1#--}; shift ;; esac
STACK=${1:?stack} REPORT=${2:?report} ENTRY=${3:?entry} IMAGE=${4:?image} TAG=${5:?tag} COMMIT=${6:?commit} NOTICE=${7:?notice version}
REPO=ghcr.io/dvortsis/lodestar-v2
[[ $ENTRY =~ ^X-coldstart-walk-[0-9]{1,3}$ && $IMAGE =~ ^$REPO@sha256:[0-9a-f]{64}$ && $TAG =~ ^[0-9a-z][0-9a-z.-]{0,30}$ &&
  $COMMIT =~ ^[0-9a-f]{40}$ && $NOTICE =~ ^[1-9][0-9]{0,2}$ ]] || { echo "fail args_valid"; exit 1; }
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$HERE/../../../.." && pwd)
PATH=/usr/sbin:/usr/bin:/sbin:/bin  # without /usr/local/bin: `docker` here is always testerbox's own
unset DOCKER_HOST DOCKER_CONTEXT
# These paths are written out wherever something is removed, never put together from variables.
W=/srv/lodestar-walk        # the fresh session's folder
RUN=/run/lodestar-walk      # the walk daemon's socket, and the browser's script
PAUSED=/etc/lodestar-bench/paused
LIMIT=${WALK_LIMIT:-7200}   # seconds from "walk_ready" to the stop
NAME=lodestar-walk
MIN_FREE_GIB=20
# Multi-arch index digests; a change is a reviewed PR.
DIND_IMAGE=docker@sha256:2e5afaf0dca61bfd7da2939d4d446772b9fdcd2f9da0d18a4613d4a454dfb30c
BROWSER_IMAGE=mcr.microsoft.com/playwright/mcp@sha256:e2b408bd18452f9fcdbdda0d00c8377c430aaa6525cdc647e06557e4ec240fd3
BLOCK=$REPORT/block  # block-lib.sh's folder; nothing called here uses it
# shellcheck source=/dev/null
. "$STACK/block-lib.sh" || { echo "fail block_lib"; exit 1; }
exec 2>>"$REPORT/errors.log"  # raw errors can name paths and addresses

bad=0
ok() { echo "ok $1"; }
flag() { bad=1; [[ $mode == report || ! -e $REPORT/started ]] || : >"$REPORT/failed"; }  # --end remembers it
fail() { echo "fail $1"; flag; }
die() { fail "$1"; exit 1; }
walk() { docker -H "unix://$RUN/docker.sock" "$@"; }  # the walk's daemon
until_true() {  # seconds command...
  local until=$((SECONDS + $1)); shift
  until "$@" >/dev/null; do ((SECONDS < until)) || return 1; sleep 1; done
}

# ---------------------------------------------------------------- what must not change
vpn_is() { timeout 30 docker inspect --type container -f '{{.Id}} {{.State.StartedAt}} {{.State.Running}}' gluetun; }
vpn_healthy() { [[ $(timeout 30 docker inspect --type container -f '{{.State.Health.Status}}' gluetun) == healthy ]]; }
own_new() { timeout 30 docker ps -q --no-trunc | grep -vxF -f "$REPORT/before/running" -f "$REPORT/daemon-id"; }
LISTS=(containers volumes networks images vpn vpn_rules stack)
read_list() {  # testerbox's own Docker, the VPN container, its firewall, the stack's files (never a content)
  case $1 in
    containers) docker ps -a --no-trunc --format '{{.ID}} {{.Names}}' | sort ;;
    volumes) docker volume ls -q | sort ;;
    networks) docker network ls --no-trunc --format '{{.ID}} {{.Name}}' | sort ;;
    images) docker image ls -a --no-trunc --format '{{.ID}} {{.Repository}}:{{.Tag}}' | grep -vF -f "$REPORT/pulled-ids" | sort ;;
    vpn) vpn_is ;;
    vpn_rules) docker exec gluetun sh -c 'iptables -S && ip6tables -S' | sort ;;  # its own VPN restart moves one
    stack) find "$STACK" -printf '%P %y %m %U %G %s %T@ %i\n' | sort ;;
  esac
}
snapshot() {  # folder; each list by itself, so one that can't be read never hides another
  local f rc=0
  mkdir -p "$1" || return 1
  for f in "${LISTS[@]}"; do read_list "$f" >"$1/$f" || { echo "not read" >>"$1/$f"; rc=1; }; done
  return "$rc"
}
compare() {
  local f
  snapshot "$REPORT/after"
  for f in "${LISTS[@]}"; do
    if cmp -s "$REPORT/before/$f" "$REPORT/after/$f"; then ok "same_$f"; else
      echo "count changed_$f $(comm -3 "$REPORT/before/$f" "$REPORT/after/$f" | wc -l)"
      fail "same_$f"
    fi
  done
  if until_true "${WALK_HEALTH_WAIT:-90}" vpn_healthy; then ok vpn_healthy; else fail vpn_healthy; fi
  : >"$REPORT/compared"
}

# A Lodestar that runs on testerbox itself, in no container. One in testerbox's own Docker is own_new's.
on_the_host() {
  local pid
  for pid in $(pgrep -x lodestar); do
    [[ $(readlink "/proc/$pid/ns/pid") != "$(readlink /proc/self/ns/pid)" ]] || return 0
  done
  return 1
}

# ---------------------------------------------------------------- down and the end
down() {  # safe at any moment, and twice
  local rc=0 id f
  for f in docker walk-browser; do
    if grep -qs "^# $NAME$" "/usr/local/bin/$f"; then wrapper "$f" "echo 'The walk has ended.' >&2; exit 1" || rc=1; fi
  done
  if docker inspect --type container "$NAME" >/dev/null; then timeout 120 docker rm -fv "$NAME" >/dev/null || rc=1; fi
  # Only a clear "no such container" is an answer: a Docker that doesn't answer isn't a "no".
  [[ $(timeout 30 docker inspect --type container "$NAME" 2>&1 >/dev/null) == *[Nn]"o such container"* ]] || rc=1
  if [[ -e $REPORT/pulled ]]; then
    while read -r id; do
      # One that a container still uses stays. That's a finding, but the walk is down all the same.
      if docker image inspect "$id" >/dev/null; then docker rmi "$id" >/dev/null || fail image_removed; fi
    done <"$REPORT/pulled"
  fi
  rm -rf /run/lodestar-walk || rc=1
  if on_the_host; then fail nothing_outside; fi
  if ((rc)); then fail walk_down; else ok walk_down; fi
  return "$rc"
}
wrapper() {  # name, its last lines; put in place in one move, so the name never falls back to the real one
  printf '#!/bin/sh\n# %s\n%s\n' "$NAME" "$2" >"/usr/local/bin/.$1.new" && chmod 0755 "/usr/local/bin/.$1.new" &&
    mv -f "/usr/local/bin/.$1.new" "/usr/local/bin/$1"
}
same_image() {  # the session may have pulled a newer image under the same tag, which nobody checked
  local ran
  ran=$(timeout 30 docker -H "unix://$RUN/docker.sock" inspect --type container -f '{{.Image}}' lodestar) || return 0
  if [[ -s $REPORT/given && $ran == "$(<"$REPORT/given")" ]]; then ok same_lodestar; else fail same_lodestar; fi
}
release_guard() {  # as qual.sh: both chains are read first, so an iptables error is never "gone"
  local in mg
  host_guard_release
  if ! in=$(iptables -S INPUT) || ! mg=$(iptables -t "$ICMP_TABLE" -S "$ICMP_CHAIN") ||
    [[ $in == *"--comment $HOST_TAG "* || $mg == *"--comment $HOST_TAG "* ]]; then
    fail guard_released
  else
    ok guard_released
  fi
}
leak_test() {  # log
  LODESTAR_GLUETUN_RESTART=no timeout 1800 bash "$STACK/leak-test.sh" "$STACK/leaktest" "$STACK" >"$1"
  [[ $(tail -n 1 "$1") == "ok leak_test" ]]
}
the_end() {
  trap '' HUP INT TERM
  [[ -e $REPORT/stopped || $mode == run ]] || fail cut_off  # nobody watched it to its end
  same_image
  if ! down; then fail guard_kept; exit 1; fi  # the walk may still crawl, in the tunnel: the guard stays
  # Once, and before the leak test, which makes the VPN container again.
  if [[ -e $REPORT/compared ]]; then echo "saw compared_before"; elif [[ -e $REPORT/before/running ]]; then compare; fi
  release_guard
  if leak_test "$REPORT/leak2.log"; then ok leak2; else fail leak2; fi
  if ((bad)) || [[ -e $REPORT/failed ]]; then echo "fail walk"; exit 1; fi
  echo "ok walk"; exit 0
}

# ---------------------------------------------------------------- the report
# Checked and printed is one copy, so a late write can't slip in. Of a line that may hold something
# private only the kind and the line's number are printed. Bytes, not characters: a broken one hides nothing.
look() {  # kind file grep-arguments...
  local kind=$1 f=$2 out n
  shift 2
  out=$(grep -an "$@" -- "$f")
  case $? in
    0) while IFS=: read -r n _; do fail "report_line $kind $n"; done <<<"$out" ;;
    1) ;;
    *) die report_read ;;
  esac
}
report() {
  local f=$REPORT/report.copy pw="" size
  export LC_ALL=C
  [[ -f $W/report.md && ! -L $W/report.md ]] && head -c 65537 -- "$W/report.md" >"$f" || die report_there
  size=$(wc -c <"$f")
  ((size > 0 && size <= 65536)) || die report_size
  [[ $(tr -d '\0' <"$f" | wc -c) == "$size" ]] || die report_text
  if [[ -e $W/password || -L $W/password ]]; then
    # Exactly one line, the password alone: anything else would be looked for as it stands, and not found.
    [[ -f $W/password && ! -L $W/password ]] || die password_file
    pw=$(cat -- "$W/password"); size=$(($(wc -c <"$W/password") - ${#pw}))
    [[ ${#pw} -ge 8 && $pw != *[[:space:][:cntrl:]]* && ! ${pw,,} =~ ^(admin)?(password|pass|pw)[:=] ]] && ((size == 0 || size == 1)) || die password_file
    look password "$f" -iF -e "$pw"
  else
    echo "saw no_password"
  fi
  look magnet "$f" -iE -e 'magnet:|xt=urn|btih'
  look hash "$f" -iE -e '[0-9a-f]{32,}|[a-z2-7]{32,}'
  look key "$f" -E -e '[A-Za-z0-9+/]{42,}'
  look token "$f" -iE -e '[0-9a-f]{4}(-[0-9a-f]{4}){3}'
  # Not addresses of anybody: this machine's own loopback, and the guide's examples.
  sed -E 's/\b(127\.0\.0\.1|0\.0\.0\.0|192\.168\.1\.20|172\.17\.0\.1)\b//g' "$f" >"$f.addresses" || die report_read
  look address "$f.addresses" -E -e '([0-9]{1,3}\.){3}[0-9]{1,3}|([0-9a-fA-F]{1,4}:){3,}[0-9a-fA-F]{0,4}|[0-9a-fA-F]::|::[0-9a-fA-F]'
  # A link's own path follows a letter, so it isn't one of these.
  look path "$f" -iE -e 'file:/|(^|[^[:alnum:]])~/|(^|[^[:alnum:]_/-])/+(bin|boot|dev|etc|home|lib|lib64|media|mnt|opt|proc|root|run|sbin|snap|srv|sys|tmp|usr|var)([^[:alnum:]_-]|$)'
  : >"$f.addresses"
  if ((bad)); then : >"$f"; echo "fail report"; exit 1; fi
  mv -f -- "$f" "$REPORT/report.md" && cat -- "$REPORT/report.md" && exit 0
  die report_read
}

case $mode in report) report ;; down) down; exit ;; esac
exec 9>"$REPORT/lock"
flock -w 5 9 || die already_running  # a killed one's last child holds it for a second
if [[ $mode == end ]]; then
  [[ -e $REPORT/started ]] || die walk_started
  the_end
fi

# ---------------------------------------------------------------- the walk
preflight() {
  local f timer free
  for f in compose.yaml block-lib.sh leak-test.sh; do
    cmp -s "$STACK/$f" "$ROOT/infra/fleet/steps/vm/$f" || die "same_${f%.*}"
  done
  [[ ! -e $W && ! -L $W && ! -e $RUN && ! -e $REPORT/started ]] || die walk_fresh
  [[ ! -e /usr/local/bin/docker && ! -e /usr/local/bin/walk-browser ]] || die wrappers_free
  walker=$(cat "$REPORT/walker") && [[ $walker =~ ^(0|[1-9][0-9]{0,8})$ ]] || die walker_known
  [[ -e $PAUSED ]] || die bench_paused
  for timer in apt-daily.timer apt-daily-upgrade.timer; do
    [[ $(systemctl is-active "$timer") != active ]] || die updates_paused
  done
  [[ ! -e $REPORT/backstop-fired && $(systemctl is-active cold-walk-backstop.timer) == active ]] || die backstop_set
  free=$(df -BG --output=avail -- "$STACK" | tail -n 1 | tr -dc 0-9)
  [[ $free =~ ^[0-9]+$ ]] && ((free >= MIN_FREE_GIB)) || die disk_free
  [[ $(stat -c '%U %a' "$STACK/secrets/wg0.conf") == "root 600" && -s $STACK/secrets/wg0.conf ]] || die vpn_file
  if pgrep -x lodestar >/dev/null || running lodestar; then die nothing_crawls; fi
  ok preflight
}
have() {  # image; pulled by digest into testerbox's own Docker, and noted, only when it isn't there
  docker image inspect "$1" >/dev/null && return
  echo "$1" >>"$REPORT/pulled" && timeout 1200 docker pull --quiet "$1" >/dev/null &&
    docker image inspect -f '{{.Id}}' "$1" >>"$REPORT/pulled-ids"
}
give() {  # image tag; hands it to the walk's daemon under that tag
  local id
  id=$(docker save "$(docker image inspect -f '{{.Id}}' "$1")" | walk load | sed -n 's/^Loaded image.*\(sha256:[0-9a-f]*\)$/\1/p' | tail -n 1)
  [[ $id =~ ^sha256:[0-9a-f]{64}$ ]] && walk tag "$id" "$2" && echo "$id" >"$REPORT/given"  # Lodestar's is the last
}
notice_served() {  # the version the image's own notice has, asked without any network
  walk run -d --name notice --network none -e LODESTAR_DHT_ENABLED=false -e LODESTAR_SCRAPE_ENABLED=false "$REPO:$TAG" >/dev/null || return 1
  walk run --rm --network container:notice --entrypoint node "$NAME-browser" -e '
    const until = Date.now() + 90000;
    const ask = () => fetch("http://127.0.0.1:8090/api/v1/legal/notice").then(r => r.json()).then(n => console.log(n.version))
      .catch(() => { if (Date.now() > until) process.exit(1); setTimeout(ask, 1000); });
    ask();'
  walk rm -fv notice >/dev/null
}
start_daemon() {
  install -d -m 0755 "$W" "$RUN" && install -m 0644 "$HERE/browser.js" "$RUN/browser.js" || die folders
  # No rules, NAT, forwarding or default network of its own: gluetun's firewall is the only one here.
  docker run -d --name "$NAME" --privileged --restart no --network container:gluetun -v "$W:$W" -v "$RUN:$RUN" \
    "$DIND_IMAGE" dockerd -H "unix://$RUN/docker.sock" --iptables=false --ip6tables=false --ip-forward=false \
    --ip-masq=false --bridge=none >"$REPORT/daemon-id" || die daemon_started
  until_true 60 walk version || die daemon_up
  chown "$walker" "$W" "$RUN/docker.sock" || die walker_allowed
  give "$(docker inspect --type container -f '{{.Image}}' gluetun)" "$NAME-vpn" &&
    give "$BROWSER_IMAGE" "$NAME-browser" && give "$IMAGE" "$REPO:$TAG" || die images_given
  # The stand-in. NET_ADMIN is what `iptables -S` needs, the check the guide asks for.
  walk run -d --name gluetun --network host --cap-add NET_ADMIN --entrypoint sleep "$NAME-vpn" infinity >/dev/null || die stand_in
  ok daemon
}

held="" pulling="" walker=""
# shellcheck disable=SC2329 # run by the trap
leave() {
  local rc=$?
  [[ -z $held ]] || the_end
  [[ -z $pulling ]] || down
  exit "$rc"
}
trap leave EXIT
trap 'fail cut_off; exit 143' HUP INT TERM
preflight
echo "$ENTRY" >"$REPORT/started" && : >"$REPORT/pulled-ids"
pulling=1
have "$DIND_IMAGE" && have "$BROWSER_IMAGE" && have "$IMAGE" || die images_pulled
[[ $(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$IMAGE") == "$COMMIT" ]] || die image_commit
ok images_pulled
install -d -m 0755 "$STACK/leaktest" && install -m 0644 "$STACK/compose.yaml" "$STACK/block-lib.sh" "$STACK/leaktest/" || die leaktest_folder
if leak_test "$REPORT/leak1.log"; then ok leak1; else die leak1; fi
endpoint_read "$STACK/secrets/wg0.conf" || die endpoint_valid
host_guard_rule
held=1  # from here on, every way out goes through the_end
host_guard_hold && host_guard_held || die guard_held
ok guard_held
until_true "${WALK_HEALTH_WAIT:-90}" vpn_healthy || die gluetun_healthy
snapshot "$REPORT/before" && docker ps -q --no-trunc | sort >"$REPORT/before/running" || die before_read
start_daemon
served=$(notice_served)
if [[ $served != "$NOTICE" ]]; then  # a changed notice is never accepted for the owner
  [[ ! $served =~ ^[0-9]{1,3}$ ]] || echo "count notice_version_served $served"
  die notice_version
fi
ok notice_version
wrapper docker "exec $(command -v docker) -H unix://$RUN/docker.sock \"\$@\"" && wrapper walk-browser \
  "s=\$(realpath -e -- \"\$1\") || exit 2
case \$s in $W/*) ;; *) echo 'The script has to be in $W.' >&2; exit 2 ;; esac
exec /usr/local/bin/docker run --rm --network container:gluetun --user 0 -e WALK_DIR=$W -v $W:$W -v $RUN/browser.js:/walk/browser.js:ro \\
  -w $W --entrypoint node $NAME-browser /walk/browser.js \"\$s\"" || die wrappers
ok walk_ready
ready=$SECONDS why=""
until [[ -n $why ]]; do
  sleep 1
  if [[ -e $REPORT/stop.request ]]; then why=asked
  elif ((SECONDS - ready >= LIMIT)); then why=time_limit
  elif on_the_host; then why=lodestar_outside; flag
  elif [[ $(vpn_is) != "$(<"$REPORT/before/vpn")" ]]; then why=vpn_changed; flag
  elif [[ -n $(own_new) ]]; then
    why=own_docker_used; flag
    own_new | while read -r id; do timeout 60 docker stop -t 5 "$id" >/dev/null; done
  elif ! running "$NAME"; then why=daemon_gone; flag; fi
done
: >"$REPORT/stopped"
echo "saw stop: $why, after $(((SECONDS - ready) / 60)) min"
