#!/usr/bin/env bash
# Regenerates data/ from the released v0.5.1 binary (README.md says how
# it was made and checked). Linux, as root (for the network namespace and
# to run PostgreSQL as its own account), with PostgreSQL 16 installed.
#
#   make-fixture.sh <lodestar-0.5.1-x86_64-linux-musl.tar.gz>
#
# Everything below the re-exec runs in a new network namespace: loopback
# only, so v0.5.1 can't crawl or reach any outside host.
set -euo pipefail

TARBALL_SHA256=f0271d1e3c5beaae52a5204b55ab3f5121f60da42f651fde91ae8b9d688284ba
PG=${PG:-/usr/lib/postgresql/16/bin}
HERE=$(cd "$(dirname "$0")" && pwd)

if [ "${1:-}" != "--inside" ]; then
    tarball=$(realpath "$1")
    echo "$TARBALL_SHA256  $tarball" | sha256sum -c -
    exec unshare -n "$0" --inside "$tarball"
fi
tarball=$2

# A neutral, short-lived work folder that v0.5.1's own account (it drops
# root) can reach.
T=$(mktemp -d /tmp/lodestar-v051.XXXXXX)
chmod 711 "$T"
cleanup() {
    su postgres -s /bin/sh -c "$PG/pg_ctl -D $T/pg/db -w stop" >/dev/null 2>&1 || true
    rm -rf "$T"
}
trap cleanup EXIT

# Loopback up: the server binds 127.0.0.1.
python3 -I - <<'PY'
import fcntl, socket, struct
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
flags = struct.unpack("16sH", fcntl.ioctl(s, 0x8913, struct.pack("16sH", b"lo", 0))[:18])[1]
fcntl.ioctl(s, 0x8914, struct.pack("16sH", b"lo", flags | 1))
PY

tar -xzf "$tarball" -C "$T"
B=$T/lodestar-0.5.1-x86_64-linux-musl/lodestar

# A throwaway PostgreSQL on a Unix socket only, holding bitmagnet 0.10's
# tables with synthetic torrents (no real names or hashes).
mkdir -p "$T/pg"
chown postgres "$T/pg"
cat >"$T/pg/data.sql" <<'SQL'
CREATE TYPE public."FilesStatus" AS ENUM ('no_info', 'single', 'multi', 'over_threshold');
CREATE TABLE public.torrents (
    info_hash bytea NOT NULL PRIMARY KEY, name text NOT NULL, size bigint NOT NULL,
    private boolean NOT NULL, created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    files_status public."FilesStatus" DEFAULT 'no_info'::public."FilesStatus" NOT NULL,
    extension text GENERATED ALWAYS AS (CASE WHEN (files_status = 'single'::public."FilesStatus")
        THEN "substring"(lower(name), '[^/.]\.([a-z0-9]+)$'::text) ELSE NULL::text END) STORED,
    files_count integer);
CREATE TABLE public.torrent_files (
    info_hash bytea NOT NULL REFERENCES public.torrents(info_hash) ON DELETE CASCADE,
    index integer NOT NULL, path text NOT NULL,
    extension text GENERATED ALWAYS AS ("substring"(lower(path), '[^/.]\.([a-z0-9]+)$'::text)) STORED,
    size bigint NOT NULL, created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    UNIQUE (info_hash, index), PRIMARY KEY (info_hash, path));
CREATE TABLE public.torrent_pieces (
    info_hash bytea NOT NULL PRIMARY KEY REFERENCES public.torrents(info_hash) ON DELETE CASCADE,
    piece_length bigint NOT NULL, pieces bytea NOT NULL, created_at timestamp with time zone NOT NULL);
INSERT INTO public.torrents (info_hash, name, size, private, created_at, updated_at, files_status, files_count) VALUES
  (decode(repeat('a1', 20), 'hex'), 'Fixture Quokka Documentary 1080p', 2147483648, false, '2026-11-01Z', '2026-11-01Z', 'multi', 2),
  (decode(repeat('a2', 20), 'hex'), 'Fixture Quokka Documentary 720p', 1073741824, false, '2026-11-01Z', '2026-11-01Z', 'multi', 2),
  (decode(repeat('a3', 20), 'hex'), 'Fixture Pangolin Soundtrack FLAC', 524288000, false, '2026-11-02Z', '2026-11-02Z', 'multi', 2),
  (decode(repeat('a4', 20), 'hex'), 'Fixture Pangolin Soundtrack MP3', 104857600, false, '2026-11-02Z', '2026-11-02Z', 'multi', 2),
  (decode(repeat('a5', 20), 'hex'), 'Fixture Axolotl Handbook.pdf', 10485760, false, '2026-11-03Z', '2026-11-03Z', 'single', 1),
  (decode(repeat('a6', 20), 'hex'), 'Fixture Narwhal Linux Image.iso', 3221225472, false, '2026-11-03Z', '2026-11-03Z', 'single', 1);
INSERT INTO public.torrent_files (info_hash, index, path, size, created_at, updated_at) VALUES
  (decode(repeat('a1', 20), 'hex'), 0, 'Fixture Quokka Documentary 1080p/quokka.1080p.mkv', 2147000000, '2026-11-01Z', '2026-11-01Z'),
  (decode(repeat('a1', 20), 'hex'), 1, 'Fixture Quokka Documentary 1080p/quokka.srt', 483648, '2026-11-01Z', '2026-11-01Z'),
  (decode(repeat('a2', 20), 'hex'), 0, 'Fixture Quokka Documentary 720p/quokka.720p.mkv', 1073000000, '2026-11-01Z', '2026-11-01Z'),
  (decode(repeat('a2', 20), 'hex'), 1, 'Fixture Quokka Documentary 720p/quokka.srt', 741824, '2026-11-01Z', '2026-11-01Z'),
  (decode(repeat('a3', 20), 'hex'), 0, 'Fixture Pangolin Soundtrack FLAC/01 Pangolin Overture.flac', 300000000, '2026-11-02Z', '2026-11-02Z'),
  (decode(repeat('a3', 20), 'hex'), 1, 'Fixture Pangolin Soundtrack FLAC/02 Pangolin Finale.flac', 224288000, '2026-11-02Z', '2026-11-02Z'),
  (decode(repeat('a4', 20), 'hex'), 0, 'Fixture Pangolin Soundtrack MP3/01 Pangolin Overture.mp3', 60000000, '2026-11-02Z', '2026-11-02Z'),
  (decode(repeat('a4', 20), 'hex'), 1, 'Fixture Pangolin Soundtrack MP3/02 Pangolin Finale.mp3', 44857600, '2026-11-02Z', '2026-11-02Z'),
  (decode(repeat('a5', 20), 'hex'), 0, 'Fixture Axolotl Handbook.pdf', 10485760, '2026-11-03Z', '2026-11-03Z'),
  (decode(repeat('a6', 20), 'hex'), 0, 'Fixture Narwhal Linux Image.iso', 3221225472, '2026-11-03Z', '2026-11-03Z');
SQL
chown postgres "$T/pg/data.sql"
su postgres -s /bin/sh -c "$PG/initdb -D $T/pg/db -A trust -U postgres >/dev/null \
    && $PG/pg_ctl -D $T/pg/db -o \"-c listen_addresses='' -k $T/pg\" -l $T/pg/log -w start >/dev/null \
    && $PG/createdb -h $T/pg bm && $PG/psql -q -h $T/pg -d bm -f $T/pg/data.sql"
chmod 711 "$T/pg"

# v0.5.1: the import, then one start that does the setup and builds its
# search index, then a clean stop.
mkdir -m 755 "$T/data"
export LODESTAR_DATA_DIR=$T/data LODESTAR_DHT_ENABLED=false LODESTAR_HTTP_BIND=127.0.0.1:0
"$B" import-bitmagnet "postgres://postgres@${T//\//%2F}%2Fpg/bm"
"$B" serve >"$T/serve.log" 2>&1 &
pid=$!
deadline=$((SECONDS + 120))
until grep -q 'app.serving' "$T/serve.log"; do
    [ $SECONDS -lt $deadline ] || { cat "$T/serve.log"; exit 1; }
    sleep 1
done
# The setup a v0.5.1 user does in the browser: the logged token, a
# password (the test logs in with it) and v0.5.1's notice, version 3.
port=$(grep -o 'app.serving.*127\.0\.0\.1:[0-9]*' "$T/serve.log" | grep -o '[0-9]*$' | tail -1)
token=$(grep -o 'setup token [0-9A-F-]*' "$T/serve.log" | tail -1 | cut -d' ' -f3)
python3 -I - "$port" "$token" <<'PY'
import json, sys, urllib.request
port, token = sys.argv[1], sys.argv[2]
body = json.dumps({"token": token, "password": "v051 fixture password", "notice_version": 3}).encode()
req = urllib.request.Request(f"http://127.0.0.1:{port}/api/v1/setup", data=body,
                             headers={"Content-Type": "application/json"})
with urllib.request.urlopen(req, timeout=30) as r:
    assert r.status == 200, r.status
PY
until "$B" stats 2>/dev/null | grep -q '(ready)'; do
    [ $SECONDS -lt $deadline ] || { cat "$T/serve.log"; exit 1; }
    sleep 1
done
kill -TERM $pid
wait $pid
grep -q 'stopped cleanly' "$T/serve.log"
"$B" stats

# What's committed: the store gzipped, and every other file but the logs
# (they name the work folder), the empty WAL, the shared-memory index and
# the empty lock files, which v0.5.1 and the current build recreate.
out=$HERE/data
rm -rf "$out"
mkdir -p "$out"
gzip -9 -n -c "$T/data/lodestar.db" >"$out/lodestar.db.gz"
(cd "$T/data" && find . -type f ! -path './logs/*' ! -name 'lodestar.db*' -size +0 -print0 \
    | xargs -0 -I{} install -D -m 644 {} "$out/{}")
(cd "$out" && find . -type f | LC_ALL=C sort | xargs sha256sum) >"$HERE/SHA256SUMS"
