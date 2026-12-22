#!/usr/bin/env bash
# The upgrade a v0.5.1 Docker user makes, with the released v0.5.1 image, and the way back the
# release notes give: v0.5.1, this image, `lodestar rollback`, v0.5.1 again, on one volume.
#
#   packaging/smoke/upgrade-v051.sh IMAGE
#
# The library is crates/lodestar/tests/fixtures/v051, which the released v0.5.1 wrote. The
# containers crawl nothing and scrape nothing. Every wait is a condition with a deadline (flow.py).
set -euo pipefail
new=${1:?usage: upgrade-v051.sh IMAGE}
# ghcr.io/dvortsis/lodestar-v2:0.5.1, by digest.
old=ghcr.io/dvortsis/lodestar-v2@sha256:2ffce5cb9988b3173a46aeafb2a62e24cf66962da39d3286da0adbbd5d864c17
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
port=${PORT:-18095}
name=lodestar-upgrade-v051
volume=lodestar-upgrade-v051-$$
seed=$(mktemp -d)
cleanup() {
  docker rm -f "$name" "$name-seed" >/dev/null 2>&1 || true
  docker volume rm -f "$volume" >/dev/null 2>&1 || true
  rm -rf "$seed"
}
trap cleanup EXIT

cp -r "$root/crates/lodestar/tests/fixtures/v051/data/." "$seed/"
gunzip "$seed/lodestar.db.gz"
docker volume create "$volume" >/dev/null
# A stopped container is only a way into the volume; both images start as root and hand /data
# to their own user.
docker create --name "$name-seed" -v "$volume:/data" "$old" >/dev/null
docker cp "$seed/." "$name-seed:/data/"
docker rm "$name-seed" >/dev/null

serve() { # IMAGE: start it on the volume, sign in and find the library, stop it cleanly
  docker run -d --name "$name" -p "127.0.0.1:$port:8090" -v "$volume:/data" \
    -e LODESTAR_DHT_ENABLED=false -e LODESTAR_SCRAPE_ENABLED=false "$1" >/dev/null
  if ! python3 -I "$root/packaging/smoke/flow.py" v051 --url "http://127.0.0.1:$port"; then
    docker logs "$name" 2>&1 | tail -n 60
    return 1
  fi
  docker stop --time 60 "$name" >/dev/null
  code=$(docker inspect --format '{{.State.ExitCode}}' "$name")
  docker rm "$name" >/dev/null
  [ "$code" = 0 ] || { echo "::error::$1 exited with $code after docker stop"; return 1; }
}

echo "--- v0.5.1"
serve "$old"
echo "--- this release"
serve "$new"
echo "--- v0.5.1 refuses the upgraded library"
code=0
out=$(timeout 60 docker run --rm --name "$name" -v "$volume:/data" \
  -e LODESTAR_DHT_ENABLED=false -e LODESTAR_SCRAPE_ENABLED=false "$old" 2>&1) || code=$?
if [ "$code" != 1 ] || ! grep -q 'is newer than this build supports' <<<"$out"; then
  printf '%s\n' "$out"
  echo "::error::v0.5.1 didn't refuse the upgraded library (exit $code)"
  exit 1
fi
echo "--- the way back"
docker run --rm -v "$volume:/data" "$new" rollback lodestar.pre-v13.db --yes
serve "$old"
echo "--- and forward again"
serve "$new"
echo "upgrade from v0.5.1 ok"
