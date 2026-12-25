#!/usr/bin/env bash
# The update a Docker user of each released version makes, with that version's own image, and the
# way back the guide gives: the released version, this image, `lodestar rollback`, the released
# version again, and forward again, all on one data folder.
#
#   packaging/smoke/upgrade.sh IMAGE
#
# Each library is crates/lodestar/tests/fixtures/<name>, which that released version wrote
# (make-library.sh there makes one for the next release). The
# containers crawl nothing and scrape nothing. Every wait is a condition with a deadline (flow.py).
set -euo pipefail
new=${1:?usage: upgrade.sh IMAGE}
repo=ghcr.io/dvortsis/lodestar-v2
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
# The released versions an update must keep working from, each one entry: also upgrade.ps1's.
rows=$(python3 -I -c 'import json, sys
for r in json.load(open(sys.argv[1])): print(r["version"], r["image"], r["library"])' "$root/packaging/smoke/released.json")
[ -n "$rows" ] || { echo "::error::released.json lists no version"; exit 1; }
port=${PORT:-18095}
name=lodestar-upgrade
data=""
as_root() { if [ "$(id -u)" = 0 ]; then "$@"; else sudo -n "$@"; fi; }
cleanup() {
  docker rm -f "$name" >/dev/null 2>&1 || true
  if [ -n "$data" ]; then as_root rm -rf "$data"; fi
}
trap cleanup EXIT

serve() { # IMAGE: start it on the folder, sign in and find the library, stop it cleanly
  docker run -d --name "$name" -p "127.0.0.1:$port:8090" -v "$data:/data" \
    -e LODESTAR_DHT_ENABLED=false -e LODESTAR_SCRAPE_ENABLED=false "$1" >/dev/null
  if ! python3 -I "$root/packaging/smoke/flow.py" library --library "$library" --url "http://127.0.0.1:$port"; then
    docker logs "$name" 2>&1 | tail -n 60
    return 1
  fi
  docker stop --time 60 "$name" >/dev/null
  code=$(docker inspect --format '{{.State.ExitCode}}' "$name")
  docker rm "$name" >/dev/null
  [ "$code" = 0 ] || { echo "::error::$1 exited with $code after docker stop"; return 1; }
}
saved() { as_root find "$data" -maxdepth 1 -name 'lodestar.pre-v*.db' -printf '%f\n'; }

while read -r version digest library <&3; do
  old=$repo@$digest
  data=$(mktemp -d)
  cp -r "$root/crates/lodestar/tests/fixtures/$library/data/." "$data/"
  (cd "$data" && sha256sum --check --quiet "$root/crates/lodestar/tests/fixtures/$library/SHA256SUMS")
  if [ -f "$data/seal.key.fixture" ]; then mv "$data/seal.key.fixture" "$data/seal.key"; fi
  gunzip "$data/lodestar.db.gz"
  # As that version left it: every file belongs to the image's own user. Lodestar takes over a
  # folder someone else owns, but not files inside a folder that is already its own.
  as_root chown -R 65532:65532 "$data"

  echo "--- v$version"
  # Its digest pins it, so another try is safe.
  for try in 1 2 3 4; do
    if docker image inspect "$old" >/dev/null 2>&1 || docker pull --quiet "$old"; then break; fi
    [ "$try" -lt 4 ] || { echo "::error::v$version's image couldn't be downloaded"; exit 1; }
    sleep $((try * 10))
  done
  serve "$old"
  [ -z "$(saved)" ] || { echo "::error::the $library library already holds a saved copy"; exit 1; }
  echo "--- this release, over v$version"
  serve "$new"
  copy=$(saved)
  if [ -z "$copy" ]; then
    echo "--- the library's format is still v$version's: no way back is needed"
  else
    [ "$(wc -l <<<"$copy")" = 1 ] || { echo "::error::one update saved more than one copy"; exit 1; }
    echo "--- v$version refuses the updated library"
    code=0
    out=$(timeout 60 docker run --rm --name "$name" -v "$data:/data" \
      -e LODESTAR_DHT_ENABLED=false -e LODESTAR_SCRAPE_ENABLED=false "$old" 2>&1) || code=$?
    if [ "$code" != 1 ] || ! grep -q 'is newer than this build supports' <<<"$out"; then
      printf '%s\n' "$out"
      echo "::error::v$version didn't refuse the updated library (exit $code)"
      exit 1
    fi
    echo "--- the way back, with $copy"
    docker run --rm -v "$data:/data" "$new" rollback "$copy" --yes
  fi
  serve "$old"
  echo "--- and forward again"
  serve "$new"
  as_root rm -rf "$data"
  data=""
  echo "update from v$version ok"
done 3<<<"$rows"
