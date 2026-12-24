#!/usr/bin/env bash
# Regenerates data/ from the released 0.6.0 binary (README.md says how it
# was made and checked). Linux, as root (for the network namespace).
#
#   make-fixture.sh <lodestar-0.6.0-x86_64-linux-musl.tar.gz>
#
# Everything below the re-exec runs in a new network namespace: loopback
# only, so 0.6.0 can't crawl or reach any outside host.
set -euo pipefail

TARBALL_SHA256=d044991cbbaa4c1c4ad4e87059c2d04a7265513fe4515e2be2e7ae7967d76a76
HERE=$(cd "$(dirname "$0")" && pwd)

if [ "${1:-}" != "--inside" ]; then
    tarball=$(realpath "$1")
    echo "$TARBALL_SHA256  $tarball" | sha256sum -c -
    exec unshare -n "$0" --inside "$tarball"
fi
tarball=$2

# A neutral, short-lived work folder that 0.6.0's own account (it drops
# root) can reach.
T=$(mktemp -d /tmp/lodestar-v060.XXXXXX)
chmod 711 "$T"
trap 'rm -rf "$T"' EXIT

# Loopback up: the server binds 127.0.0.1.
python3 -I - <<'PY'
import fcntl, socket, struct
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
flags = struct.unpack("16sH", fcntl.ioctl(s, 0x8913, struct.pack("16sH", b"lo", 0))[:18])[1]
fcntl.ioctl(s, 0x8914, struct.pack("16sH", b"lo", flags | 1))
PY

tar -xzf "$tarball" -C "$T"
B=$T/lodestar-0.6.0-x86_64-linux-musl/lodestar

# The library is the v0.5.1 fixture's, which 0.6.0 updates.
mkdir -m 755 "$T/data"
(cd "$HERE/../v051/data" && sha256sum --quiet -c ../SHA256SUMS && cp -r . "$T/data/")
gunzip "$T/data/lodestar.db.gz"
db_says() {
    python3 -I - "$T/data/lodestar.db" "$1" <<'PY'
import sqlite3, sys
c = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True, timeout=10)
print(c.execute(sys.argv[2]).fetchone()[0])
PY
}

export LODESTAR_DATA_DIR=$T/data LODESTAR_DHT_ENABLED=false LODESTAR_SCRAPE_ENABLED=false
export LODESTAR_HTTP_BIND=127.0.0.1:0 LODESTAR_LOG=info
"$B" serve >"$T/serve.log" 2>&1 &
pid=$!
deadline=$((SECONDS + 120))
until_log() {
    until grep -q "$1" "$T/serve.log"; do
        [ $SECONDS -lt $deadline ] || { cat "$T/serve.log"; exit 1; }
        sleep 1
    done
}
until_log app.serving
# What a user does after the update: sign in and accept the new notice.
port=$(grep -o 'app.serving.*127\.0\.0\.1:[0-9]*' "$T/serve.log" | grep -o '[0-9]*$' | tail -1)
python3 -I - "$port" <<'PY'
import json, sys, urllib.request
base = f"http://127.0.0.1:{sys.argv[1]}/api/v1"
def call(path, body, cookie=None):
    headers = {"Content-Type": "application/json"}
    if cookie:
        headers["Cookie"] = cookie
    req = urllib.request.Request(base + path, data=json.dumps(body).encode(), headers=headers)
    with urllib.request.urlopen(req, timeout=30) as r:
        assert r.status == 200, r.status
        return r.headers
cookie = call("/login", {"password": "v051 fixture password"})["Set-Cookie"].split(";")[0]
call("/legal/accept", {"version": 6}, cookie)
PY
# The update is over when the new index serves, v0.5.1's is gone and
# every torrent is judged.
until_log search.swapped
until_log core_rejudge_done
until [ ! -e "$T/data/index/v5-t1" ]; do
    [ $SECONDS -lt $deadline ] || { cat "$T/serve.log"; exit 1; }
    sleep 1
done
kill -TERM $pid
wait $pid
grep -q app.stopped_cleanly "$T/serve.log"
[ "$(db_says 'SELECT max(version) FROM schema_migrations')" = 26 ]
[ "$(db_says 'SELECT count(*) FROM torrents')" = 6 ]
[ "$(db_says 'PRAGMA integrity_check')" = ok ]

# What's committed: the store gzipped, and every other file but the logs
# (they name the work folder), the snapshot of v0.5.1's store, the empty
# WAL, the shared-memory index and the empty lock files, which 0.6.0 and
# the current build recreate.
[ ! -s "$T/data/lodestar.db-wal" ]
out=$HERE/data
rm -rf "$out"
mkdir -p "$out"
gzip -9 -n -c "$T/data/lodestar.db" >"$out/lodestar.db.gz"
(cd "$T/data" && find . -type f ! -path './logs/*' ! -name 'lodestar.*' -size +0 -print0 \
    | xargs -0 -I{} install -D -m 644 {} "$out/{}")
(cd "$out" && find . -type f | LC_ALL=C sort | xargs sha256sum) >"$HERE/SHA256SUMS"
