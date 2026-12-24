#!/usr/bin/env bash
# The recovery run's preparation (README step 3). Run as root by
# systemd-run, days or hours ahead of the VPN login:
#
#   prepare.sh STACK REPORT IMAGE_ID IMAGE_COMMIT IMAGE_SOURCE NOTICE
#
# The copy of data50m comes from an older build. The first start of a newer
# one migrates it and judges every stored torrent again, which takes hours at
# this size. This does both without any network, so the 24 h measure only the
# crawl:
#
# 1. The copy's own sign-in (auth.json) goes, so first-run setup starts fresh.
# 2. The image starts on the copy, on a Docker network with no way out, with
#    the DHT and the scrape off. Off matters: the verify feeder saves its
#    place in the store, so with a DHT that reaches nobody it would try the
#    first imports in vain, and the crawl would then start behind them.
# 3. First-run setup, accepting only the Legal Notice version named in the run
#    entry, with a random password. The file is root's, and goes at the end.
# 4. The wait for the re-judge and the index (recovery.py settle).
# 5. A clean stop, and the checks: the store migrated and judged by this
#    build, the feeder where it was. A clean stop can leave a write-ahead log, so
#    that is written into the store first.
# 6. The migration's snapshot removed, the start counts read, and the copy
#    sealed (recovery.py seal). It stays as it is: the crawl gets a copy of it
#    (crawl-copy.sh), and run.sh starts nothing that isn't the same.
#
# IMAGE_SOURCE is the clone at IMAGE_COMMIT, for the build's versions.
#
# Output is fixed names only (`ok|fail <name>`, `count <name> <n>`): no
# address, port or path.
set -uo pipefail
umask 077
STACK=${1:?stack} REPORT=${2:?report} IMAGE_ID=${3:?image id} IMAGE_COMMIT=${4:?image commit} IMAGE_SOURCE=${5:?image source} NOTICE=${6:?notice version}
[[ $IMAGE_ID =~ ^sha256:[0-9a-f]{64}$ && $IMAGE_COMMIT =~ ^[0-9a-f]{40}$ && $NOTICE =~ ^[1-9][0-9]{0,2}$ ]] || { echo "fail args_valid"; exit 2; }
HERE=$(cd "$(dirname "$0")" && pwd)
PAUSED=${RECOVERY_PAUSED:-/etc/lodestar-bench/paused}  # the tests pass their own
HEALTHY_WITHIN=$((6 * 3600))
SETTLED_WITHIN=$((24 * 3600))
NAME=recovery-prepare
DATA=$STACK/prepared
DB=$DATA/lodestar.db
WORK=$STACK/prepare
SCHEMA_RS=$IMAGE_SOURCE/crates/store/src/schema.rs
CORE_RS=$IMAGE_SOURCE/crates/filter/src/core.rs
PY=(python3 -I "$HERE/recovery.py")
# Raw errors can name paths and addresses: kept beside the log, never in it.
exec 2>>"$REPORT/prepare-errors.log"

die() { echo "fail $1"; exit 1; }
# An update could restart Docker, which would end this. The sheet stops these.
updates_paused() {
  local unit
  for unit in apt-daily.timer apt-daily-upgrade.timer apt-daily.service apt-daily-upgrade.service; do
    case $(systemctl is-active "$unit") in inactive|failed|unknown) ;; *) return 1 ;; esac
  done
}

[[ ! -e $REPORT/backstop-fired && -e $PAUSED && ! -s $REPORT/disk.log ]] || die not_fired
updates_paused || die updates_paused
for unit in recovery-stop.timer recovery-disk.timer; do  # the backstop and the disk watch
  [[ $(systemctl is-active "$unit") == active ]] || die backstop_set
done
[[ ! -e $REPORT/seal.json && ! -e $REPORT/state-before.json && ! -e $WORK ]] || die prepare_fresh
label=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$IMAGE_ID")
[[ $label == "$IMAGE_COMMIT" ]] || die image_commit
[[ $(git -C "$IMAGE_SOURCE" rev-parse HEAD) == "$IMAGE_COMMIT" ]] || die source_commit

BLOCK=$REPORT/block  # block-lib.sh's folder; nothing called here uses it
# shellcheck source=/dev/null
. "$STACK/block-lib.sh" || die block_lib
# Lodestar starts as root without the right to pass file modes, so root's own
# open of the folder needs others' read (block-lib.sh, data_dirs_ready).
chmod o-rwx -- "$STACK" && [[ -d $DATA && ! -L $DATA ]] && chown -h "$LODESTAR_UID:$LODESTAR_UID" -- "$DATA" && chmod 0755 -- "$DATA" || die data_dirs

made=""
# shellcheck disable=SC2329 # run by the trap
clean() {
  trap '' HUP INT TERM
  if [[ -n $made ]]; then
    timeout 700 docker stop -t 600 "$NAME" >/dev/null
    docker logs "$NAME" >"$REPORT/prepare-server.log" 2>&1  # raw: it stays on this machine
    docker rm -f "$NAME" >/dev/null
    docker network rm "$NAME" >/dev/null
    rm -rf -- "${WORK:?}"
  fi
}
trap clean EXIT
trap 'exit 143' HUP INT TERM

"${PY[@]}" state "$DB" >"$REPORT/state-before.json" || die state_before
rejudge=$(jq -r --argjson core "$(grep -oE '^pub const CORE_VERSION: i64 = [0-9]+' "$CORE_RS" | grep -oE '[0-9]+$')" \
  'if .core == $core and (.rejudging | not) then "no" else "yes" end' "$REPORT/state-before.json")
[[ $rejudge =~ ^(yes|no)$ ]] || die state_before

# 1. The copy's sign-in goes. Only the copy's: data50m's is never touched.
rm -f -- "$DATA/auth.json" && [[ ! -e $DATA/auth.json ]] || die sign_in_removed

# 2. The image on the copy, with no way out. No witness folder is mounted:
#    this start leaves the crawl nothing to resume. No name is looked up
#    either: some Docker versions pass lookups on from an internal network.
made=1
install -d -m 0700 "$WORK" || die work_folder
docker network create --internal "$NAME" >/dev/null || die network_made
[[ $(docker network inspect -f '{{.Internal}}' "$NAME") == true ]] || die network_internal
began=$(date +%s)
docker run -d --name "$NAME" --pull never --network "$NAME" --dns 127.0.0.1 --restart no --stop-timeout 600 \
  --cap-drop ALL --cap-add CHOWN --cap-add SETGID --cap-add SETUID --security-opt no-new-privileges:true \
  -e TZ=Etc/UTC -e LODESTAR_DHT_ENABLED=false -e LODESTAR_SCRAPE_ENABLED=false \
  -v "$DATA:/data" "$IMAGE_ID" >/dev/null || die prepare_started
url=http://$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$NAME"):8090
until [[ $(curl -s -m 10 -o /dev/null -w '%{http_code}' "$url/healthz") == 200 ]]; do
  running "$NAME" || die prepare_running
  (($(date +%s) - began < HEALTHY_WITHIN)) || die prepare_healthy
  sleep 5
done
echo "ok prepare_healthy"
echo "count prepare_startup_s $(($(date +%s) - began))"

# 3. First-run setup, as docs/soak/tools/cr_qual/qual.sh does it.
token="" tries=0
while [[ -z $token ]] && ((tries++ < 45)); do
  token=$(timeout 60 docker logs "$NAME" 2>&1 | grep -oE 'enter setup token [0-9A-F]{4}(-[0-9A-F]{4}){3}' | tail -n 1 | cut -d' ' -f4)
  [[ -n $token ]] || sleep 2
done
[[ $token =~ ^[0-9A-F]{4}(-[0-9A-F]{4}){3}$ ]] || die setup_token
served=$(curl -s -m 20 "$url/api/v1/legal/notice" | jq -r .version)
if [[ $served != "$NOTICE" ]]; then  # a changed notice is never accepted for the owner
  [[ $served =~ ^[0-9]{1,6}$ ]] && echo "count notice_version_served $served"
  die notice_version
fi
od -An -tx1 -N24 /dev/urandom | tr -dc '0-9a-f' >"$WORK/password" && [[ $(stat -c '%u %a %s' "$WORK/password") == "$EUID 600 48" ]] || die password_made
code=$(printf '{"token":"%s","password":"%s","notice_version":%s}' "$token" "$(<"$WORK/password")" "$NOTICE" |
  curl -s -m 20 -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' --data-binary @- "$url/api/v1/setup")
[[ $code == 200 ]] || die setup_done
echo "ok setup_done"

# 4. The re-judge and the index.
"${PY[@]}" settle --url "$url" --container "$NAME" --password-file "$WORK/password" --since "$began" \
  --until "$((began + SETTLED_WITHIN))" --rejudge "$rejudge" >"$REPORT/settle.json" ||
  { echo "fail settled"; jq -r '.stopped // empty' "$REPORT/settle.json"; exit 1; }
echo "ok settled"
echo "count rejudge_failed $(jq -r .rejudge_failed "$REPORT/settle.json")"
echo "count rejudge_stalled $(jq -r .rejudge_stalled "$REPORT/settle.json")"
echo "count prepare_s $(($(date +%s) - began))"

# 5. A clean stop, and the checks.
timeout 700 docker stop -t 600 "$NAME" >/dev/null && [[ $(docker inspect -f '{{.State.ExitCode}}' "$NAME") == 0 ]] || die prepare_stopped
# Lodestar also exits 0 when a save failed on the way down. This line says none did.
timeout 60 docker logs --since "$began" "$NAME" 2>&1 | grep -F 'app.stopped_cleanly:' >/dev/null || die prepare_stopped
"${PY[@]}" fold "$DB" >"$REPORT/fold.json" || die log_folded
"${PY[@]}" state "$DB" >"$REPORT/state-after.json" || die state_after
"${PY[@]}" prepared "$REPORT/state-before.json" "$REPORT/state-after.json" --schema "$SCHEMA_RS" --core "$CORE_RS" >"$REPORT/prepared.json" ||
  { echo "fail prepared"; jq -r '.stopped // empty' "$REPORT/prepared.json"; exit 1; }
echo "ok prepared"

# 6. The snapshot, the start counts, the seal. Nothing touches the copy after.
find "$DATA" -maxdepth 1 -type f -name 'lodestar.pre-v*.db' -delete || die snapshot_removed
"${PY[@]}" count "$DB" >"$REPORT/counts-start.json" || die counts_start
[[ -z $(find "$DATA" ! -uid "$LODESTAR_UID" -print -quit) ]] || die data_owner
"${PY[@]}" seal "$DATA" "$IMAGE_ID" >"$REPORT/seal.json" || { rm -f -- "$REPORT/seal.json"; die sealed; }
echo "ok sealed"
