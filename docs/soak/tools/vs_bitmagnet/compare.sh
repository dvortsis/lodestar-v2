#!/usr/bin/env bash
# The side-by-side comparison with bitmagnet on testerbox (docs/operations/v1-testerbox/bitmagnet.md),
# one step at a time. Run as root by systemd-run, from a root-only clone:
#
#   compare.sh STEP FOLDER
#
#   before the candidate   copy  serve  bitmagnet  compact  queries
#   with the candidate     lodestar  sizes  turns  known
#   at the end             clean-lodestar (before another image), clean-all
#
# FOLDER/config holds ORIGINAL (a zip of bitmagnet's PostgreSQL data folder, or the folder itself with
# its server stopped; only read), LI and BI (both images, by digest or id), COMMIT (the commit LI was
# built from), EXPECT (how many torrents and files the data holds) and, if need be, BESIDE (containers
# that may run beside the measurements) and UNCLEAN_OK=1 (the data is from a server that wasn't shut down). A listing of ORIGINAL
# from before the copy is compared after it, after `known` and before `clean-all`.
#
# Each step checks that the one before it ended well, and leaves FOLDER/done/STEP. Everything it
# makes has a name starting with cmp-, or lies in FOLDER. All containers run without a network.
#
# Output is fixed names and counts only (`ok|fail <name>`, `count <name> <n>`) and the client's own
# lines: no path, name, query or hash. FOLDER/results is what may leave the machine.
set -uo pipefail
umask 077
STEP=${1:?step} C=${2:?folder}
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SQL=$(cd "$HERE/../../../operations/imports/bitmagnet-restore" && pwd)
PG=postgres:16-alpine
FLOOR=${CMP_FLOOR_GIB:-25}      # the free space every step leaves, in GiB
LIBRARY=${CMP_LIBRARY_GIB:-25}  # what Lodestar's library and its import may take
SAMPLE=${CMP_SAMPLE:-051eb852}  # the query set reads names whose hash's MD5 is below this: about 2 %
CLIENT=(python3 -I "$HERE/cmp.py")
exec 2>>"$C/errors.log"         # raw errors can name paths: kept here, never printed

ok() { echo "ok $1"; }
die() { echo "fail $1"; exit 1; }
count() { echo "count $1 $2"; }
[[ $C == /* && -d $C && -r $C/config ]] || die folder
# shellcheck source=/dev/null
. "$C/config" || die config
[[ -n ${ORIGINAL:-} && -n ${LI:-} && -n ${BI:-} && -n ${COMMIT:-} ]] || die config
C=$(realpath -e -- "$C") && ORIGINAL=$(realpath -m -- "$ORIGINAL") || die folder
exec 9>"$C/lock"
flock -n 9 || die already_running

free_gib() { df -BG --output=avail -- "$C" | tail -n 1 | tr -dc 0-9; }
used_kib() { du -s --block-size=1K -- "$1" | cut -f1; }
room() {  # GiB this step may need beside the floor
  local free
  [[ ${1:-} =~ ^[0-9]+$ ]] || die room_size
  free=$(free_gib)
  count free_gib "${free:-0}"
  [[ $free =~ ^[0-9]+$ ]] && ((free >= $1 + FLOOR)) || die room
}
needs() {
  [[ -e $C/done/$1 ]] || die "after_$1"
  [[ ! -e $C/done/$STEP ]] || die already_done
}
finish() { date -u +%FT%TZ >"$C/done/$STEP"; ok "$STEP"; }
running() { [[ $(docker inspect --type container -f '{{.State.Running}}' "$1") == true ]]; }
pid() { docker inspect --type container -f '{{.State.Pid}}' "$1"; }
cgroup() { echo "/sys/fs/cgroup$(cut -d: -f3 "/proc/$1/cgroup")"; }
names() { docker ps -a --format '{{.Names}}' && docker volume ls --format '{{.Name}}'; }
none_left() { local all; all=$(names) && ! grep -q '^cmp-' <<<"$all"; }  # false too when Docker doesn't answer
# Everything in the original but its reading times: kind, mode, owner, size, last change, name.
listing() { (cd "$(dirname -- "$ORIGINAL")" && find "./$(basename -- "$ORIGINAL")" -printf '%y %m %U:%G %s %T@ %p\n' | LC_ALL=C sort) >"$1"; }
original_same() {
  listing "$C/original.now" && cmp -s "$C/original.list" "$C/original.now" || die original_same
  ok original_same
}
# Whether folder $1 is $2 or holds it, by device and inode: a bind mount gives a folder a second path.
holds() {
  local id all
  id=$(find "$2" -maxdepth 0 -printf '%D:%i') && all=$(find "$1" -printf '%D:%i\n') || die original_apart
  grep -qx "$id" <<<"$all"
}
# Nothing else runs while something is measured.
alone() {
  local all n
  all=$(docker ps --format '{{.Names}}') || die docker
  while read -r n; do
    [[ -z $n || $n == cmp-* || " ${BESIDE:-} " == *" $n "* ]] || die others_run
  done <<<"$all"
}
stop_all() {
  local n
  docker ps -q >/dev/null || die docker
  for n in cmp-lodestar cmp-bitmagnet cmp-postgres; do
    ! running "$n" || docker stop -t 120 "$n" >/dev/null || die "stop_${n#cmp-}"
  done
}
pg_up() {
  local until=$((SECONDS + 600))
  running cmp-postgres || docker start cmp-postgres >/dev/null || die postgres_started
  until docker exec -u postgres cmp-postgres pg_isready -q -d bitmagnet; do
    ((SECONDS < until)) || die postgres_ready
    sleep 1
  done
}
psql() { docker exec -i -u postgres cmp-postgres psql -X -At -v ON_ERROR_STOP=1 -d bitmagnet "$@"; }
inside() { local p; p=$(pid "$1"); shift; nsenter -t "$p" -n "${CLIENT[@]}" "$@"; }  # the client, in a container's network
lodestar_up() { docker start cmp-lodestar >/dev/null || die lodestar_started; }
bitmagnet_up() { pg_up; docker start cmp-bitmagnet >/dev/null || die bitmagnet_started; }

# What Lodestar imports from the three tables: rows, and a sum over a hash of every row. The piece
# hashes count by their length, which is all the importer reads.
fingerprint() {
  psql -F ' ' -c "SELECT 'torrents', count(*), sum(hashtextextended(concat_ws('|', info_hash::text, encode(convert_to(name, 'SQL_ASCII'), 'hex'), size, private, files_status, files_count, extract(epoch FROM created_at)), 0)) FROM torrents" \
    -c "SELECT 'files', count(*), sum(hashtextextended(concat_ws('|', info_hash::text, index, encode(convert_to(path, 'SQL_ASCII'), 'hex'), size), 0)) FROM torrent_files" \
    -c "SELECT 'pieces', count(*), sum(hashtextextended(concat_ws('|', info_hash::text, piece_length, octet_length(pieces)), 0)) FROM torrent_pieces"
}

case $STEP in
# ------------------------------------------------------------ before the candidate
copy)
  for i in done postgres lodestar private results secret original.list; do
    [[ ! -e $C/$i && ! -L $C/$i ]] || die fresh  # a link here could lead to the original
  done
  none_left || die names_free
  [[ -f $ORIGINAL || $(cat -- "$ORIGINAL/PG_VERSION") == 16 && ! -e $ORIGINAL/postmaster.pid ]] || die original_stopped
  # Neither may lie in the other, and no link may lead out of the original: the copy would hold the
  # link, and PostgreSQL would write to what it points at.
  ! holds "$ORIGINAL" "$C" && ! holds "$C" "$ORIGINAL" || die original_apart
  links=$(find "$ORIGINAL" -type l -printf x) && [[ -z $links ]] || die original_links
  for t in docker nsenter flock du cmp; do command -v "$t" >/dev/null || die "tool_$t"; done
  python3 -c 'import sys; sys.exit(sys.version_info < (3, 10))' || die python
  [[ $(stat -fc %T /sys/fs/cgroup) == cgroup2fs ]] || die cgroup_v2
  for i in "$LI" "$BI" "$PG"; do docker image inspect "$i" >/dev/null || die images; done
  if [[ -f $ORIGINAL ]]; then size=$("${CLIENT[@]}" unpack --zip "$ORIGINAL"); else size=$(used_kib "$ORIGINAL"); fi && [[ $size =~ ^[1-9][0-9]*$ ]] || die original_size
  gib=$((size / 1048576 + 1))
  count original_gib "$gib"
  room $((gib * 2 + LIBRARY))  # the copy, the compaction of its largest table, and Lodestar's library
  listing "$C/original.list" || die listed  # before anything is made
  install -d -m 0700 "$C/private" "$C/results" "$C/secret" "$C/secret/bitmagnet" "$C/done" "$C/postgres" &&
    install -d -m 0700 -o 65532 -g 65532 "$C/secret/reader" "$C/lodestar" || die folders
  if [[ -f $ORIGINAL ]]; then
    "${CLIENT[@]}" unpack --zip "$ORIGINAL" --out "$C/postgres" || die unpacked
  else
    cp -a -- "$ORIGINAL/." "$C/postgres/" || die copied
    list() { (cd "$1" && find . -type f -printf '%s %p\n' | sort -k2); }
    want=$(list "$ORIGINAL") && got=$(list "$C/postgres") && [[ $want == "$got" ]] || die copy_whole
    copied=$(used_kib "$C/postgres") && ((copied * 10 >= size * 9 && copied * 10 <= size * 11)) || die copy_size
  fi
  chmod -R u+w "$C/postgres" && chown -R 70:70 "$C/postgres" && chmod 700 "$C/postgres" || die copy_owned
  state=$(docker run --rm --network none -u postgres -v "$C/postgres:/d:ro" "$PG" pg_controldata /d | sed -n 's/^Database cluster state: *//p')
  [[ -n $state ]] || die copy_readable
  count shut_down_cleanly "$([[ $state == "shut down" ]] && echo 1 || echo 0)"
  [[ $state == "shut down" || ${UNCLEAN_OK:-} == 1 ]] || die shut_down
  original_same
  finish
  ;;
serve)
  needs copy
  [[ -d $C/postgres && ! -L $C/postgres ]] || die copy_folder
  docker volume create cmp-socket >/dev/null && docker volume create cmp-secrets >/dev/null || die volumes
  docker run --rm --network none -v cmp-secrets:/s -v cmp-socket:/p "$PG" sh -c \
    'umask 077; for n in reader_pw server_pw; do head -c 32 /dev/urandom | od -An -tx1 | tr -d " \n" >/s/$n; done
     chown -R 70:70 /s /p; chmod 755 /p' || die secrets
  # Without autovacuum: it moves the cluster's snapshot, also when it only tidies PostgreSQL's own
  # tables, and Lodestar's import then refuses the source as one that changes. bitmagnet isn't slower
  # for it: `compact` leaves statistics and page marks as good, and it only answers searches after that.
  docker create --name cmp-postgres --network none --shm-size 1g -v "$C/postgres:/var/lib/postgresql/data" \
    -v cmp-socket:/var/run/postgresql -v cmp-secrets:/run/secrets:ro -v "$SQL:/sql:ro" -v "$HERE:/cmp:ro" \
    "$PG" -c listen_addresses= -c autovacuum=off >/dev/null || die postgres_created
  # The copy keeps its own logins until this file is in place; nothing can reach it before.
  printf '%s\n' 'local bitmagnet bitmagnet_reader scram-sha-256' 'local bitmagnet bitmagnet_server scram-sha-256' \
    'local all postgres peer' >"$C/postgres/pg_hba.conf" && chown 70:70 "$C/postgres/pg_hba.conf" || die logins
  pg_up
  [[ $(docker exec -i -u postgres cmp-postgres psql -X -d bitmagnet -f - <"$SQL/reader-role.sql" | tail -n 1) == "bitmagnet_reader is ready" ]] || die reader_role
  [[ $(docker exec -i -u postgres cmp-postgres psql -X -d bitmagnet -f - <"$HERE/server-role.sql" | tail -n 1) == "bitmagnet_server is ready" ]] || die server_role
  psql -c 'ANALYZE' >/dev/null || die analyzed
  fingerprint >"$C/private/before" || die fingerprint
  awk '{print "count " $1 " " $2}' "$C/private/before" | tee "$C/results/source.txt"
  [[ $(awk '$1 != "pieces" {printf "%s%s", s, $2; s = " "}' "$C/private/before") == "${EXPECT:-}" ]] || die counts
  finish
  ;;
bitmagnet)
  needs serve
  docker run --rm --network none -v cmp-secrets:/s:ro -v "$C/secret/bitmagnet:/o" "$PG" sh -c \
    'umask 077; printf "postgres:\n  password: \"%s\"\ntmdb:\n  enabled: false\n" "$(cat /s/server_pw)" >/o/bitmagnet.yml' || die settings
  pg_up
  docker create --name cmp-bitmagnet --network none -e POSTGRES_HOST=/var/run/postgresql -e POSTGRES_NAME=bitmagnet \
    -e POSTGRES_USER=bitmagnet_server -e EXTRA_CONFIG_FILES=/run/cmp/bitmagnet.yml \
    -v cmp-socket:/var/run/postgresql:ro -v "$C/secret/bitmagnet:/run/cmp:ro" "$BI" worker run --keys=http_server >/dev/null || die bitmagnet_created
  count schema_before "$(psql -c 'SELECT max(version_id) FROM goose_db_version WHERE is_applied')"
  bitmagnet_up
  # Its own migrations run here, before anything is measured.
  inside cmp-bitmagnet ready --system bitmagnet --deadline "${CMP_READY:-14400}" | tee "$C/results/bitmagnet-ready.txt"
  [[ ${PIPESTATUS[0]} == 0 ]] || die bitmagnet_ready
  inside cmp-bitmagnet probe --system bitmagnet || die bitmagnet_probe
  count schema_after "$(psql -c 'SELECT max(version_id) FROM goose_db_version WHERE is_applied')"
  stop_all
  finish
  ;;
compact)
  needs bitmagnet
  pg_up
  # VACUUM FULL writes each table anew beside the old one, so the largest sets the room it needs.
  room "$(psql -c "SELECT 1 + max(pg_total_relation_size(oid)) / 1073741824 FROM pg_class WHERE relkind = 'r'")"
  # A plain one after it: only that marks the pages as seen by all, which bitmagnet's index reads need.
  psql -c 'VACUUM (FULL)' >/dev/null && psql -c 'VACUUM (ANALYZE)' >/dev/null && psql -c 'CHECKPOINT' >/dev/null || die compacted
  fingerprint >"$C/private/after" && cmp -s "$C/private/before" "$C/private/after" || die unchanged
  ok unchanged
  finish
  ;;
queries)
  needs compact
  pg_up
  # By a hash of the info hash, not by where rows lie: the same torrents give the same file.
  psql -c "SELECT name FROM torrents WHERE md5(info_hash) COLLATE \"C\" < '$SAMPLE'" |
    "${CLIENT[@]}" queries --seed 20261221 --out "$C/private/queries.json" | tee "$C/results/queries.txt"
  [[ ${PIPESTATUS[*]} == "0 0 0" ]] || die queries
  # Candidates for the search-quality part, in a fixed random order.
  psql -F $'\t' -c "SELECT encode(info_hash, 'hex'), regexp_replace(name, '[[:cntrl:]]', ' ', 'g') FROM torrents
    ORDER BY md5(info_hash || '\\x31322e30'::bytea) COLLATE \"C\" LIMIT 2000" >"$C/private/candidates.tsv" || die candidates
  count candidates "$(wc -l <"$C/private/candidates.tsv")"
  stop_all
  finish
  ;;
# ------------------------------------------------------------ with the candidate
lodestar)
  needs queries
  [[ $(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$LI") == "$COMMIT" ]] || die image_commit
  room "$LIBRARY"
  alone
  [[ -z $(ls -A -- "$C/lodestar") ]] || die folder_empty
  [[ -e $C/secret/lodestar_pw ]] || head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' >"$C/secret/lodestar_pw"
  docker create --name cmp-lodestar --network none -e LODESTAR_DHT_ENABLED=false -e LODESTAR_SCRAPE_ENABLED=false \
    -v "$C/lodestar:/data" "$LI" >/dev/null || die lodestar_created
  lodestar_up
  until=$((SECONDS + 120))
  until token=$(docker logs cmp-lodestar 2>&1 | grep -o 'setup token [0-9A-F-]\{19\}' | tail -n 1 | cut -d' ' -f3) && [[ -n $token ]]; do
    ((SECONDS < until)) || die setup_token
    sleep 1
  done
  printf '%s' "$token" | inside cmp-lodestar setup --password-file "$C/secret/lodestar_pw" >/dev/null || die claimed
  stop_all
  docker run --rm --network none -v cmp-secrets:/s:ro -v "$C/secret/reader:/o" "$PG" sh -c \
    'cp /s/reader_pw /o/reader_pw && chown 65532:65532 /o/reader_pw && chmod 600 /o/reader_pw' || die reader_password
  pg_up
  began=$SECONDS
  docker run --rm --name cmp-import --network none -v "$C/lodestar:/data" -v cmp-socket:/pgsock:ro -v "$C/secret/reader:/run/cmp:ro" "$LI" \
    import start --source bitmagnet --host /pgsock --password-file /run/cmp/reader_pw --allow-plaintext-loopback --json \
    >"$C/private/import.json"
  rc=$?
  rm -f "$C/secret/reader/reader_pw"
  python3 -I - "$C/private/import.json" "$rc" <<'E' | tee "$C/results/lodestar-import.txt"
import json, sys
d = json.load(open(sys.argv[1]))
numbers = {k: v for k, v in (d.get("counters") or {}).items() if isinstance(v, int)}
print(json.dumps({"exit": int(sys.argv[2]), "ended": d.get("ended"), "refusal": bool(d.get("refusal")), "counters": numbers}, sort_keys=True))
E
  [[ $rc == 0 && $(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["ended"])' "$C/private/import.json") == done ]] || die imported
  count import_seconds $((SECONDS - began))
  stop_all
  began=$SECONDS
  lodestar_up
  inside cmp-lodestar ready --system lodestar --password-file "$C/secret/lodestar_pw" --deadline "${CMP_READY:-14400}" | tee "$C/results/lodestar-ready.txt"
  [[ ${PIPESTATUS[0]} == 0 ]] || die lodestar_ready
  inside cmp-lodestar probe --system lodestar --password-file "$C/secret/lodestar_pw" || die lodestar_probe
  count index_seconds $((SECONDS - began))
  stop_all
  docker run --rm --name cmp-vacuum --network none -v "$C/lodestar:/data" "$LI" vacuum >"$C/private/vacuum.txt" || die lodestar_compacted
  finish
  ;;
sizes)
  needs lodestar
  pg_up
  {
    echo "count bitmagnet_torrents $(psql -c 'SELECT count(*) FROM torrents')"
    echo "count bitmagnet_searchable $(psql -c 'SELECT count(DISTINCT info_hash) FROM torrent_contents')"
    stop_all
    echo "count lodestar_data_bytes $(du -sB1 -- "$C/lodestar" | cut -f1)"
    echo "count bitmagnet_cluster_bytes $(du -sB1 -- "$C/postgres" | cut -f1)"
    echo "count bitmagnet_pg_wal_bytes $(du -sB1 -- "$C/postgres/pg_wal" | cut -f1)"
  } >"$C/results/disk.txt"
  cat "$C/results/disk.txt"
  grep -qE '^count [a-z_]+ $' "$C/results/disk.txt" && die sizes
  finish
  ;;
turns)
  needs sizes
  # A turn is never repeated alone: whatever one of an earlier try left ends the step.
  ! compgen -G "$C/results/turn*" >/dev/null || die turns_fresh
  for turn in 1:lodestar 2:bitmagnet 3:bitmagnet 4:lodestar; do
    n=${turn%%:*} system=${turn#*:}
    alone
    stop_all
    sync
    echo 3 >"${CMP_DROP:-/proc/sys/vm/drop_caches}" || die cache_dropped
    echo "ok turn$n $(date -u +%FT%TZ)"
    if [[ $system == lodestar ]]; then
      lodestar_up
      args=(--password-file "$C/secret/lodestar_pw" --cgroup "$(cgroup "$(pid cmp-lodestar)")")
    else
      bitmagnet_up
      args=(--cgroup "$(cgroup "$(pid cmp-bitmagnet)")" --cgroup "$(cgroup "$(pid cmp-postgres)")")
    fi
    inside "cmp-$system" measure --system "$system" --turn "$n" --queries "$C/private/queries.json" "${args[@]}" \
      --out "$C/results/turn$n-$system.json" || die "turn$n"
  done
  stop_all
  "${CLIENT[@]}" compare "$C"/results/turn{1-lodestar,2-bitmagnet,3-bitmagnet,4-lodestar}.json --out "$C/results/compare.json" || die compared
  finish
  ;;
known)
  needs turns
  lodestar_up
  inside cmp-lodestar pick --password-file "$C/secret/lodestar_pw" --out "$C/private/known.json" <"$C/private/candidates.tsv" | tee "$C/results/known.txt"
  [[ ${PIPESTATUS[0]} == 0 ]] || die picked
  inside cmp-lodestar known --system lodestar --password-file "$C/secret/lodestar_pw" --known "$C/private/known.json" | tee -a "$C/results/known.txt"
  [[ ${PIPESTATUS[0]} == 0 ]] || die known_lodestar
  stop_all
  bitmagnet_up
  inside cmp-bitmagnet ready --system bitmagnet --deadline 600 >/dev/null || die bitmagnet_ready
  inside cmp-bitmagnet known --system bitmagnet --known "$C/private/known.json" | tee -a "$C/results/known.txt"
  [[ ${PIPESTATUS[0]} == 0 ]] || die known_bitmagnet
  stop_all
  original_same
  finish
  ;;
# ------------------------------------------------------------ the end
clean-lodestar)  # another image starts at the step `lodestar` again; what the last one gave is kept
  stop_all
  docker rm -f cmp-lodestar cmp-import cmp-vacuum >/dev/null
  rm -rf -- "${C:?}/lodestar" "${C:?}/private/known.json" "${C:?}/private/import.json" "${C:?}/private/vacuum.txt"
  install -d -m 0700 -o 65532 -g 65532 "$C/lodestar"
  old=$C/results-$(date -u +%Y%m%dT%H%M%SZ)
  install -d -m 0700 "$old"
  for f in lodestar-import.txt lodestar-ready.txt disk.txt turn1-lodestar.json turn2-bitmagnet.json turn3-bitmagnet.json \
    turn4-lodestar.json compare.json known.txt; do [[ ! -e $C/results/$f ]] || mv -- "$C/results/$f" "$old/"; done
  rm -f -- "$C"/done/{lodestar,sizes,turns,known}
  ok clean-lodestar
  ;;
clean-all)  # everything but the results and the logs
  stop_all
  # Before anything goes: if the original has changed, the copy may be needed.
  [[ ! -e $C/done && ! -e $C/postgres ]] || original_same
  docker rm -f cmp-lodestar cmp-bitmagnet cmp-postgres cmp-import cmp-vacuum >/dev/null
  docker volume rm cmp-socket cmp-secrets >/dev/null
  rm -rf -- "${C:?}/lodestar" "${C:?}/postgres" "${C:?}/private" "${C:?}/secret" "${C:?}/done"
  rmdir -- "$C/results" 2>/dev/null  # only an empty one, which would stop the next `copy`
  rm -f -- "$C/original.list" "$C/original.now"  # last: a clean-up that was cut short can run again
  none_left || die cleaned
  ok clean-all
  ;;
*) die step ;;
esac
