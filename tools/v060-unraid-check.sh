#!/usr/bin/env bash
# v0.5.1 -> 0.6.0 -> rollback -> v0.5.1 -> 0.6.0 -> restore, as the guide tells Unraid users.
# usage (root): unraid-check.sh SRC NEW_IMAGE    SRC: the clone at the candidate's commit
# The Unraid template's settings: PUID 99, PGID 100, a host folder. The network has no way out,
# and the DHT and tracker scraping are off. Prints fixed names only; raw output goes to $W/raw.log.
set -uo pipefail
SRC=${1:?src} NEW=${2:?image}
OLD=ghcr.io/dvortsis/lodestar-v2@sha256:2ffce5cb9988b3173a46aeafb2a62e24cf66962da39d3286da0adbbd5d864c17
W=$(mktemp -d /opt/lodestar-unraid-check.XXXXXX) || exit 2
D=$W/appdata/lodestar B=$W/share N=lodestar-unraid-check-$$
exec 2>"$W/raw.log"
clean() { docker rm -f "$N"; docker network rm "$N"; rm -rf "$W/appdata" "$W/share"; } >/dev/null 2>&1
trap clean EXIT
trap 'exit 143' HUP INT TERM
die() { docker logs "$N" >&2; echo "fail $1"; echo "fail unraid_check"; exit 1; }
step() { local n=$1; shift; if "$@" >&2; then echo "ok $n"; else die "$n"; fi; }
owned() { [[ -z $(find "$D" \( ! -user 99 -o ! -group 100 \) -print -quit) ]]; }
start() { # IMAGE VERSION: the container as Unraid makes it, then sign in and find the library
  docker run -d --name "$N" --network "$N" --stop-timeout=60 -v "$D:/data" -e PUID=99 -e PGID=100 \
    -e TZ=Etc/UTC -e LODESTAR_INTENSITY=balanced -e LODESTAR_DHT_ENABLED=false \
    -e LODESTAR_SCRAPE_ENABLED=false "$1" >&2 || return 1
  local ip; ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$N")
  timeout 240 python3 -I "$SRC/packaging/smoke/flow.py" v051 --url "http://$ip:8090" >&2 || return 1
  [[ $(docker logs "$N" 2>&1) == *"Lodestar started version=$2"* ]] && owned
}
stop() { # and remove, as changing the tag does; a clean stop exits 0
  docker stop "$N" >&2 && [[ $(docker inspect -f '{{.State.ExitCode}}' "$N") == 0 ]] && docker rm "$N" >&2
}
tool() { docker run --rm --network none -v "$D:/data" -e PUID=99 -e PGID=100 "$NEW" "$@"; }

docker pull -q "$OLD" >&2 && docker network create --internal "$N" >&2 || die setup
mkdir -p "$D" "$B" && cp -r "$SRC/crates/lodestar/tests/fixtures/v051/data/." "$D/" && gunzip "$D/lodestar.db.gz" &&
  chown -R 0:0 "$W/appdata" || die library
step v051_takes_the_folder start "$OLD" 0.5.1
step backup docker exec "$N" /lodestar backup
step backup_copied cp -a "$D/backups/." "$B/"
step v051_stopped stop
step updated start "$NEW" 0.6.0
step new_stopped stop
step rolled_back tool rollback lodestar.pre-v13.db --yes
step v051_again start "$OLD" 0.5.1
step v051_stopped_again stop
step updated_again start "$NEW" 0.6.0
step new_stopped_again stop
restore() {
  rm -f "$D/lodestar.db-wal" "$D/lodestar.db-shm"
  cd "$B"/lodestar-backup-* && cp lodestar.db seal.key auth.json "$D/" &&
    cd "$D" && chown 99:100 lodestar.db seal.key auth.json && tool reindex
}
step restored restore
step serves_the_restore start "$NEW" 0.6.0
step stopped stop
echo "ok unraid_check"
