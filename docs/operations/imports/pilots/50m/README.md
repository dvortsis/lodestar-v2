# G-import-50M: the 50M import gate on testerbox

This is the run sheet for build-plan §0.6's **50M gate** (I5) on the owner's own data. Its measured numbers go to the owner for approval before the full library is imported (`docs/owner-decisions.md` §2.25; `ext:owner-50m-approval`).
- Another session runs it at testerbox's console, one entry at a time.
- It reports back through the runner.
- The results go into this README in a later PR.

**It has two runner entries, each pausing the bench loop only while it runs** (runner, step 0):
1. **Entry 1: restore source A** into a second PostgreSQL beside `bitmagnet-restore`. It's preparation, not a measurement. Its limit is 48 h.
2. **Entry 2: the measured run.** It imports the three sources in three legs (C, then A, then B) into one store of about 46.9M torrents, then measures it. Its limit is 40 h.

**The search index is main's current one,** built from the sheet's commit (step 3 records its schema and tokenizer). The stage is the steady-state import, as at 10M. **The rebuild isn't measured at 50M:** it's projected (X-rebuild-scale), and the approval text says so (runner, step 0).

## The sources

testerbox's read-only inventory, 2026-12-18. The owner allows all three for any test, alone or together.

| | What | Torrents | Files |
|---|---|---|---|
| **C** | A magnetico SQLite database (file format 4, written by SQLite 3.31.1), unpacked to a read-only, root-only copy, about 108 GB | 29,015,903 | 1,075,886,411 |
| **A** | A Bitmagnet backup of 2026-01-29: one plain-SQL `pg_dump` in a zip (23.5 GB zipped, about 97 GiB unpacked), PostgreSQL 14.20, `SQL_ASCII`, 1,000 rows an `INSERT`, opening with `\restrict` | 45,627,931 | 281,633,601 |
| **B** | A Bitmagnet PostgreSQL 16 data folder, served as `bitmagnet-restore` (the 1M, 10M and rebuild input) | 12,403,806 | 28,617,823 |

**Overlap by info hash:** A ∩ C 27,843,041; A ∩ B 12,340,986; B ∩ C 11,617,287; all three 11,608,479. **The union is 46,854,805.**

### The order: C, then A, then B (runner, step 0)

**A stored torrent that a later job meets again is merged: it gains that source and the job's membership, and nothing else.** Its file list isn't replaced or upgraded (`crates/store/src/import.rs`, `commit_torrent` and `merge`; CR-3 adds partial upgrades after this gate). So the leg that first stores a torrent decides its file list.
- **C goes first** because its file lists are complete info-dict lists, with about 37 files a torrent: all 29,015,903 keep them.
- **A goes second.** It adds what C lacks, about 17.8M (A's 45.6M less the 27.8M it shares with C), and merges the rest.
- **B goes last.** About 54,012 are new (B outside A and C); the rest merge.
- **The full library (I6) uses the same order,** so this gate measures what that import will do (`docs/decisions/2026-12-18-G-import-50M-sheet.md`).

**Merging costs reads, not writes.** A merged record's file list is read and parsed from its source, then dropped; the store writes only the source bit and one membership row, and nothing is reindexed. Each leg's own figures (new, merged, rate) show that cost.

**Merged rows' sources (a product finding, fixed before entry 2).** Because nothing was reindexed, the index's `source` field kept only the first leg's source on a merged row: the indexer builds it from `torrents.sources` when it indexes the row (`crates/search/src/index.rs`, `torrent_doc`), and `merge` adds the bit without a `reindex_log` entry (`crates/store/src/import.rs`). Unfixed, about 27.8M of A's rows would have been found by `source:` for C's source only. The driver checks it (`merged_source`): for 50 rows leg A merged that a `hash:` search shows, a `hash:<h> source:<plugin>` search for each source the store gives the row; and, as a control, the same for 50 of leg A's own new rows (`control_new_rows`). **The sandbox rehearsal confirmed it on synthetic data:** 0 of 50 merged rows found by A's source (50 of 50 by C's), against 50 of 50 of the control. The runner had it fixed before entry 2 (X-import-merge-reindex); the check stays, to show the fix working on the real data.

**Which rate is held against the 2,000/s line:** at 10M every record read was stored, so the two were the same. Here about 87.0M records are read for about 46.9M stored, and about 40.2M of the reads are merges the store barely writes. **The sheet holds stored (new) torrents a second against the line,** and reports records read a second beside it (runner, `docs/decisions/2026-12-18-G-import-50M-sheet.md`).

## Rules for this run

testerbox's standing limits, as at 10M (`../10m/README.md`, "Rules for this run"). Every step of both entries keeps them.

- **Reports: counts, times and sizes only.** Never a torrent name, info hash, file path, raw log, database or binary.
  - The driver puts only aggregates in its JSON and scrubs it, as at 10M. `withheld` counts what it replaced and should be 0.
  - **No host paths, addresses or server names, and no 12-digit numbers** in anything reported (runner, step 0). The driver moves any number of 12 digits or more (only byte counts get that large) to a `<key>_gib` twin in GiB, so a `_gib` key always holds GiB; the report template asks for GiB, and the results PR writes every size in GiB.
- **No network.** No crawl, VPN or DHT. The driver and Lodestar run in a network namespace holding only `lo`. PostgreSQL is reached only through each restore's socket volume, bound read-only. The only network use is `git fetch` of this repository (R2, step 3) and entry 2's image build, which fetches its pinned base images and packages (runner). Nothing else is fetched: the data, Bitmagnet's migrations and every image a container runs from come from the machine, and each `docker run` and `docker create` says `--pull never`.
- **Lodestar never runs as root** (r61). Every `lodestar` command, and every read of its files, runs as `lodestar-pilot` through `setpriv`, as at 10M. Root never opens, copies or measures anything under `work/run`.
- **A failed preflight check is a stop.** No permission is loosened to get past one.
- **The originals stay read-only.** The zip of A is only read; `bitmagnet-restore` (B) keeps running unchanged; C's copy gets one change, a read-only ACL for `lodestar-pilot` (entry 2, step 0), removed at clean-up.
- **A gap is a stop. Never stitch runs.** Entry 2's legs are three jobs in one driver run, with the server stopped and started between them; each start is measured, and the gaps aren't counted. Anything else that interrupts the run ends it.
- **Times are UTC throughout:** `date -u +%FT%TZ`.

---

# Entry 1: restore source A

**What it does:** the restore runbook (`docs/operations/imports/bitmagnet-restore.md`, input A, steps 1 to 7), unchanged in substance, into a second container, **`bitmagnet-restore-a`**, with volumes of its own. It ends with A's read-only role and `bitmagnet_check` passing. It measures nothing for the gate; its times and sizes are reported for the record.

**Why a second container:** B stays exactly as the 10M runs left it, and the run needs both at once.

## Entry 1: time limits

**The whole entry, from the end of step R1 (when the clock starts) to the end of step R7: 48 hours hard. Expect about 30.**
- **Why 48 h:** the one measured restore of this dump took about 25 h (runbook, step 2), one PostgreSQL process on one core. The unpacking, the checks, `VACUUM (ANALYZE)` and the checker add a few hours. 48 h is about 1.6 times the projection, since the one figure came from another machine.
- **The backstop** (R1) stops the restore's container at 48 h and resumes the bench loop, even if this session never reaches R7.

| Step | Limit | Expected |
|---|---|---|
| R1. Pause the bench loop | 60 min | 1 min |
| R2. Check the dump in the zip (one pass) | 3 h | about 1 h (Python reads 97 GiB) |
| R3. Unpack it | 2 h | about 30 min |
| R4. Create the database and the schema | 30 min | minutes |
| ‑ the restore itself (`restore.sh`) | 40 h | about 25 h |
| R5. Settings back, `VACUUM (ANALYZE)`, sync, restart | 6 h | 1 to 3 h |
| R6. Lock-down and the reader role | 15 min | 1 min |
| R7. Checker, delete the unpacked dump, resume the loop | 2 h | 30 min (exact counts over 281M files) |

## Entry 1: disk

**R0 needs at least 362 GiB free** (the runbook's step 2 total for input A), **and the restore stops below 50 GiB** (its reserve), checked every 5 minutes by a timer (R1).

| What | Size |
|---|---|
| The unpacked `backup.sql` (deleted at R7) | about 97 GiB |
| The restored cluster | about 177 GiB measured; the runbook plans 195 GiB |
| WAL and temporary files | 8 GB measured; 20 GiB planned |
| **Peak** | **about 290 GiB** (312 GiB planned) |
| **Left after R7** | **the cluster, about 185 GiB** |

testerbox has about 623 GiB free, so about 430 GiB remain after R7: over entry 2's 380 GiB floor.

## Entry 1: stop rules

Any of these ends the entry:
- a non-zero exit from any command below, or `restore.log` ending with a psql exit other than 0;
- a non-empty `stops` list from R2's check;
- `psql --version` under 16.10 in the pinned image, or an image with no digest;
- a step over its limit, or the backstop firing;
- free space under 362 GiB at R0, or under 50 GiB at any check (the timer stops the container itself);
- `bitmagnet_check` failing, or its `torrents` count other than 45,627,931;
- the zip's checksum changing between R0 and R7.

**On a stop:** don't retry, and don't change permissions. Stop the container (`docker stop -t 120 bitmagnet-restore-a`), go to R7's clean-up lines, and report the step and the message. The runbook says a crash mid-restore can leave the cluster damaged (`fsync` is off): a stopped restore is restarted from R4 in a new entry, never resumed.

## R0: preflight

Everything runs in a root shell (`sudo -i`) at testerbox's console.

1. **Set the variables.**
   - `BASE` is the 1M and 10M runs' folder. This entry adds `report-restore-a/` and `restore-a/` to it.
   - `REPO` is testerbox's clone; `A_ZIP` the zip of source A (the read-only original); `A_MIG` the folder holding Bitmagnet v0.10.0's `migrations`, if testerbox has one (leave it empty if not); `C_DB` source C's unpacked copy.

   ```sh
   BASE=<the 10M run's folder>
   REPO=<the repository clone>
   A_ZIP=<source A's zip>
   A_MIG=<Bitmagnet v0.10.0's migrations folder, or empty>
   C_DB=<source C's unpacked copy>
   RA="${BASE:?}/report-restore-a"; WA="${BASE:?}/restore-a"
   mkdir -m 0755 "$RA"                                             # new: an existing folder is a stop
   test ! -e "$WA" && echo "no work folder"                        # no work folder
   df -BG --output=avail "$BASE" | tail -1                         # at least 362G
   docker ps --filter name=bitmagnet-restore --format '{{.Names}} {{.Status}}'   # bitmagnet-restore Up …, and nothing else
   docker volume ls -q | grep -c '^bitmagnet-a-' || true           # 0
   stat -c '%A' "$A_ZIP"                                           # no w: -r--r--r-- or stricter
   sha256sum "$A_ZIP" | cut -c1-64 > "$RA/zip.sha256"
   ```

   - **Stop if** `report-restore-a` or `restore-a` exists, a `bitmagnet-restore-a` container or `bitmagnet-a-` volume exists, less than 362 GiB is free, or the zip is writable (don't change its mode: report it).

2. **Pin the image and check its psql,** which must know the dump's `\restrict` line (16.10 or later). The image is the one `bitmagnet-restore` runs (`postgres:16-alpine`); nothing is pulled.

   ```sh
   IMG=$(docker image inspect -f '{{index .RepoDigests 0}}' postgres:16-alpine) && echo "$IMG" | tee "$RA/image"   # postgres@sha256:…
   docker run --pull never --rm --network none "$IMG" psql --version | tee "$RA/psql-version"      # psql (PostgreSQL) 16.10 or later
   ```

   - **Stop if** the image has no digest, or psql is older than 16.10. Report it; the runner decides how a newer image gets there.

3. **Source C's journal mode,** for entry 2, read only. It changes nothing.

   ```sh
   od -An -tu1 -j18 -N2 "$C_DB" | tee "$RA/c-header"                 # 1 1 (rollback journal); 2 2 is WAL
   ls "$C_DB-wal" "$C_DB-journal" 2>/dev/null | wc -l                # 0
   ```

   - **Not a stop here.** `2 2`, or a `-wal` or `-journal` file, would stop entry 2's preflight (the adapter opens C read-only and refuses a source that isn't quiescent), so report it now: the runner then decides how C is prepared.

## R1: pause the bench loop, and the backstops

As at 10M:

```sh
install -m 600 /dev/null /etc/lodestar-bench/paused  # the loop starts no runner while it exists
for id in $(docker ps -q --filter ancestor=lodestar-bench-runner); do
  docker top "$id" | grep -q Runner.Worker && echo "BUSY $id" || docker stop "$id"
done
docker ps -q --filter ancestor=lodestar-bench-runner  # prints nothing
```

**`BUSY <id>` means a bench job is running.** Re-run the loop every few minutes, for up to 60 minutes in all. If it's still busy after that, it's a stop: remove the flag and report.

**Once nothing is left, start the 48 h clock, and set two timers:** the backstop, which stops the restore and resumes the loop at 48 h, and the disk watch, which stops the restore if free space falls under 50 GiB.

```sh
date -u +%FT%TZ > "$RA/paused"
install -m 700 /dev/null "$RA/backstop.sh"
cat > "$RA/backstop.sh" <<EOF
#!/bin/sh
docker stop -t 120 bitmagnet-restore-a
date -u +%FT%TZ > "$RA/backstop-fired"
rm -f /etc/lodestar-bench/paused
EOF
install -m 700 /dev/null "$RA/watch.sh"
cat > "$RA/watch.sh" <<EOF
#!/bin/sh
free=\$(df -BG --output=avail "$BASE" | tail -1 | tr -dc 0-9)
if [ "\$free" -lt 50 ]; then
  docker stop -t 120 bitmagnet-restore-a
  echo "\$(date -u +%FT%TZ) free \${free} GiB: stopped" >> "$RA/watch.log"
fi
EOF
systemctl reset-failed resta-stop.timer resta-watch.timer 2>/dev/null || true
systemd-run --on-active=48h --unit=resta-stop /bin/sh "$RA/backstop.sh"
systemd-run --on-active=5min --on-unit-active=5min --unit=resta-watch /bin/sh "$RA/watch.sh"
systemctl list-timers 'resta-*' --no-pager                  # two timers
```

## R2: check the dump in the zip

**One pass over the zip's `backup.sql`, without unpacking it,** with `dumpcheck.py` (Python's own zip reader, so no `unzip` and no network). It's the runbook's step 3 checks; it prints counts and labels only, never a row.

```sh
git -C "$REPO" fetch origin main
git -C "$REPO" worktree add --detach "$BASE/src-50m-restore" <the sheet's commit, from the runner's entry>
cd "$BASE/src-50m-restore/docs/operations/imports/pilots/50m"
python3 -I -m unittest discover -s . -p test_dumpcheck.py 2>&1 | tail -1   # OK
date -u +%FT%TZ > "$RA/check-start"
python3 -I dumpcheck.py check "$A_ZIP" "${A_MIG:-}" > "$RA/dump-check.json"; echo "exit $?"
date -u +%FT%TZ > "$RA/check-end"
python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d["format"], d["client_encoding"], "data-only" if d["data_only"] else "with schema", "on-conflict" if d["on_conflict_do_nothing"] else "NO on-conflict", "ENDED EARLY" if d["ended_early"] else "full pass"); print(d["inserts"]); print(d["commands"]); print("stops:", d["stops"]); print("actions:", d["actions"])' "$RA/dump-check.json"
```

- **Expected:** exit 0, `plain SQL SQL_ASCII … full pass`, the tables Bitmagnet fills (among them `torrents`, `torrent_files`, `torrent_contents` and `torrents_torrent_sources`), only `restrict` and `unrestrict` commands, `stops: []` and `actions: []`.
- **A dump that's data-only with no migrations on testerbox ends the pass after its first 64 MiB** (`ENDED EARLY`), so that answer comes in seconds, not after an hour; nothing after it can change it.
- **Data-only or with its schema** is the first thing to report (runner, step 0). **Data-only needs `A_MIG`:** without Bitmagnet v0.10.0's migrations on testerbox, `stops` names it, and the entry ends there with nothing fetched. testerbox reports back, and the runner decides.
- **Any other entry in `stops` is a stop:** report the list.
  - **A psql-command stop can be a false one:** a row whose text holds a line break followed by a backslash looks like a command to a line-by-line check, as it does to the runbook's `grep`. Report the counts; the runner decides whether to look closer.
- **`actions`** lists what R4 does, not a stop: `delete_migration_rows` means the dump has no `ON CONFLICT DO NOTHING` but fills tables the migrations also fill.
- The worktree is the sheet's commit, from the runner's entry. `git fetch` is entry 1's only network use; nothing about the dump or its migrations is fetched.

## R3: unpack it

```sh
mkdir -m 0755 "$WA" "$WA/dump" "$WA/logs" "$WA/pgdata"
df -BG --output=avail "$BASE" | tail -1                     # at least 362G still
date -u +%FT%TZ > "$RA/unpack-start"
python3 -I dumpcheck.py extract "$A_ZIP" "$WA/dump/backup.sql"; echo "exit $?"   # "size_matches": true; exit 0
date -u +%FT%TZ > "$RA/unpack-end"
```

## R4: start PostgreSQL and restore the dump

The runbook's step 4, with this container's own names. **`--network none` and an empty `listen_addresses`:** no network, no TCP port.

```sh
docker volume create bitmagnet-a-socket; docker volume create bitmagnet-a-secrets
docker run --pull never --rm --network none -v bitmagnet-a-secrets:/secrets \
  -v "$REPO/docs/operations/imports/bitmagnet-restore:/restore/sql:ro" "$IMG" sh /restore/sql/make-secrets.sh
chown 70:70 "$WA/logs" "$WA/pgdata"
docker run --pull never -d --name bitmagnet-restore-a --network none --shm-size 1g \
  -e POSTGRES_PASSWORD_FILE=/run/secrets/admin_pw \
  -e POSTGRES_INITDB_ARGS="--encoding=SQL_ASCII --locale=C --auth-local=peer --auth-host=reject" \
  -v "$WA/pgdata:/var/lib/postgresql/data" \
  -v bitmagnet-a-socket:/var/run/postgresql \
  -v bitmagnet-a-secrets:/run/secrets:ro \
  -v "$WA/dump:/restore/dump:ro" \
  -v "${A_MIG:-$WA/dump}:/restore/migrations:ro" \
  -v "$WA/logs:/restore/logs" \
  -v "$REPO/docs/operations/imports/bitmagnet-restore:/restore/sql:ro" \
  "$IMG" -c listen_addresses=
t0=$(date +%s)
until docker logs bitmagnet-restore-a 2>&1 | sed -n '/init process complete/,$p' | grep -q 'ready to accept connections'; do
  [ $(( $(date +%s) - t0 )) -gt 1800 ] && { echo "STOP: not ready in 30 min"; break; }
  sleep 5
done                                                         # no output: ready (a STOP line ends the entry)
docker exec -u postgres bitmagnet-restore-a psql -X -v ON_ERROR_STOP=1 -c "CREATE DATABASE bitmagnet ENCODING 'SQL_ASCII' LC_COLLATE 'C' LC_CTYPE 'C' TEMPLATE template0"
docker exec -u postgres bitmagnet-restore-a psql -X -v ON_ERROR_STOP=1 -f /restore/sql/restore-settings.sql
```

- **The wait reads the log after `init process complete` only:** the image first starts a temporary server for its set-up, which also says `ready to accept connections`, then stops it.
- `make-secrets.sh` prints `wrote /secrets/admin_pw` and `wrote /secrets/reader_pw`.
- **`"${A_MIG:-$WA/dump}"`** mounts the dump's folder in the migrations' place when testerbox has no migrations folder, only so the command has a source; a data-only dump has already stopped at R2 in that case.

**Then the schema, by what R2 found:**
- **Data-only:** `docker exec -u postgres bitmagnet-restore-a sh /restore/sql/apply-migrations.sh` (prints `schema created`).
- **With its schema:** skip `apply-migrations.sh`.
- **Only if** R2's `actions` holds `delete_migration_rows` (no `ON CONFLICT DO NOTHING`, but rows for `torrent_sources` or `metadata_sources`): run the runbook's `DELETE FROM public.torrent_sources; DELETE FROM public.metadata_sources` here, as the runbook gives it.

**Start the restore:**

```sh
date -u +%FT%TZ > "$RA/restore-start"
docker exec -d -u postgres bitmagnet-restore-a sh /restore/sql/restore.sh
```

**Watch it** now and then, as the runbook does. It's done when `restore.log` ends with `restore finished …, psql exit 0`.

```sh
tail -1 "$WA/logs/restore.log"
docker exec -u postgres bitmagnet-restore-a psql -X -At -d bitmagnet -c "SELECT relname, n_live_tup FROM pg_stat_user_tables ORDER BY n_live_tup DESC LIMIT 4"
df -BG --output=avail "$BASE" | tail -1
cat "$RA/watch.log" 2>/dev/null                              # nothing: the disk watch hasn't fired
```

`restore.log` holds psql's messages and could name a row on an error: **report only its last line's exit code,** never the log.

## R5: settings back, statistics, sync and restart

The runbook's "When it finished":

```sh
date -u +%FT%TZ > "$RA/restore-end"
docker exec -u postgres bitmagnet-restore-a psql -X -v ON_ERROR_STOP=1 -f /restore/sql/normal-settings.sql
docker exec -u postgres bitmagnet-restore-a psql -X -d bitmagnet -c "VACUUM (ANALYZE)"
docker stop -t 120 bitmagnet-restore-a
docker run --pull never --rm --network none -u postgres -v "$WA/pgdata:/var/lib/postgresql/data" "$IMG" initdb --sync-only -D /var/lib/postgresql/data   # syncing data to disk ... ok
docker start bitmagnet-restore-a
date -u +%FT%TZ > "$RA/settled"
```

## R6: lock the logins down, and the reader role

The runbook's step 6, then the rebuild sheet's read-only checks of the result:

```sh
docker exec -u postgres bitmagnet-restore-a cp /restore/sql/pg_hba.conf /var/lib/postgresql/data/pg_hba.conf
docker exec -u postgres bitmagnet-restore-a psql -X -c "SELECT pg_reload_conf()"
docker exec -u postgres bitmagnet-restore-a psql -X -d bitmagnet -f /restore/sql/reader-role.sql   # bitmagnet_reader is ready
echo "SELECT rolname, left(rolpassword, 14) FROM pg_authid WHERE rolname = 'bitmagnet_reader';" \
  | docker exec -i -u postgres bitmagnet-restore-a psql -X -A -t -d bitmagnet
# bitmagnet_reader|SCRAM-SHA-256$
echo "SELECT type, database, user_name, auth_method FROM pg_hba_file_rules;" \
  | docker exec -i -u postgres bitmagnet-restore-a psql -X -A -t -d bitmagnet
# local|{bitmagnet}|{bitmagnet_reader}|scram-sha-256
# local|{all}|{postgres}|peer
docker exec -u postgres bitmagnet-restore-a psql -X -At -d bitmagnet -c 'SELECT pg_database_size(current_database())' \
  | awk '{printf "%.1f GiB\n", $1/1073741824}' | tee "$RA/pg-gib"
```

- **Expected:** exactly those lines. **Anything else is a stop.**

## R7: the checker, the clean-up and the loop

**In a new shell,** set `BASE`, `REPO`, `A_ZIP`, `RA` and `WA` again first (R0).

```sh
docker run --pull never --rm --network none \
  -v bitmagnet-a-socket:/var/run/postgresql:ro -v bitmagnet-a-secrets:/run/secrets:ro \
  -v "$REPO/target/restore-check/release:/opt/check:ro" \
  debian:bookworm-slim /opt/check/bitmagnet_check \
    --host /var/run/postgresql --dbname bitmagnet --user bitmagnet_reader \
    --password-file /run/secrets/reader_pw \
    --statement-timeout 7200 > "$RA/check.json"
echo "exit $?"                                                     # exit 0
python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print("ok" if d["ok"] else "FAILED", {t["name"]: t["rows_exact"] for t in d["tables"]})' "$RA/check.json"   # ok {...}
sha256sum "$A_ZIP" | cut -c1-64 | cmp -s - "$RA/zip.sha256" && echo "zip: same" || echo "zip: CHANGED"   # zip: same
rm -f "${WA:?}/dump/backup.sql"                                        # 97 GiB back; R3 can unpack it again
df -BG --output=avail "$BASE" | tail -1                            # about 430G
cd / && git -C "$REPO" worktree remove --force "$BASE/src-50m-restore"
systemctl stop resta-stop.timer resta-watch.timer
rm -f /etc/lodestar-bench/paused
date -u +%FT%TZ > "$RA/resumed"
docker ps -q --filter ancestor=lodestar-bench-runner              # one id, within 6 minutes
```

- **Expected:** exit 0; `torrents` 45,627,931, `torrent_files` 281,633,601 and `torrent_pieces` 0; `zip: same`.
- **The checker's encoding is the default (`SQL_ASCII`),** unlike B's `--encoding UTF8`: A's database is created `SQL_ASCII`, as the runbook does.
- **Keep** `bitmagnet-restore-a` running, its volumes, `$WA/pgdata` and `$RA`: entry 2 reads them. `check.json` stays on testerbox (it holds sample hashes): report whether it passed, and its counts.
- **If the checker refuses an index or a constraint by name** (`unsupported_schema`), that's the runbook's step 7 case: report the label; the runner decides the drop.

## Entry 1: report template

```text
G-import-50M entry 1 report (restore A), testerbox
Paused / resumed (UTC):               …Z / …Z
Image / psql:                          postgres@sha256:<first 12 hex> / <version>
Source C header / -wal or -journal:    <n n> / <0|n>
Dump check (R2):                       <plain SQL|…>, <encoding>, <data-only|with schema>, on-conflict <yes|no>; <s>
  tables (statements):                <table> <n>, …
  commands:                           restrict <n>, unrestrict <n>[, other <n>]
  stops:                              none | <the list>
Unpack (R3):                           <GiB>, <s>
Restore (R4):                          <start>Z to <end>Z, <h>; psql exit <n>
Settle (R5):                           <s>
Reader role / pg_hba (R6):             as expected | <what differs>
Restored database:                     <GiB>
Checker (R7):                          pass|fail; torrents <n>; torrent_files <n>; torrent_pieces <n>
Zip unchanged:                         same|CHANGED
Free space at R0 / peak low / end:     <GiB> / <GiB> / <GiB>
Stops or findings:                     <none | what, in counts and times only>
```

---

# Entry 2: the measured run

**Entry 2 runs only after X-import-merge-reindex is merged** (runner), and its binary is built from a main that contains it (step 3 checks). Before that fix, an import's merge left the index's `source:` terms on the first leg's source for about 27.8M rows. The driver records the commit it ran from (`commit`).

## Time limits

**The whole run, from the end of step 1 (when the clock starts) to the end of step 6: 40 hours hard. Expect 15 to 30.**
- **Why 40 h** (runner, step 0): the projection is wide because the slowest parts have never been measured at this size. C's 1.08 billion file rows, about 37 a torrent, are new: the 10M runs had 82 % with no file list. 40 h is about 1.4 times the high end of the table below (28 h for the driver), and about twice its middle; short enough that a run that goes wrong frees the bench loop within two days.
- **The legs have a stop point each:** before a leg's write and its drain, the driver checks the time left and the free-space floor. A stop there ends the run cleanly, and the JSON keeps every leg that finished (`legs_done`).
- **Steps 1 to 3 and 5 are watched** by the operator against the table. **The driver's steps are enforced:** step 1 writes the end of the 40 h, less 30 minutes for steps 5 and 6, to `$R/until`, and the driver takes it as `--until`, which cuts every step's limit to what's left. On any limit the driver prints `STOP: …` in its JSON (`stopped`) and exits non-zero.

| Step | Limit | Expected (from 10M's figures, and the smoke stages' for C) |
|---|---|---|
| 1. Pause the bench loop | 60 min | 1 min |
| 2. Checkers on A and B; C's checksum | 2 h | 30 to 60 min (exact counts over 281M files; hashing 108 GB at 540 MB/s is 4 min) |
| 3. Build, tests | 60 min | about 7 min (R3c's rebuild took 6 min 29 s) |
| 4. The driver as a whole | 39 h 30 min, and `--until` | 14 to 28 h |
| ‑ `import inspect`, each source | 2 h | seconds to minutes |
| ‑ leg C: write / drain | 12 h / 12 h | 2 to 5 h / 3 to 8 h (29.0M; smoke's synthetic magnetico wrote 5,708/s at 10 files a torrent) |
| ‑ leg A: write / drain | 12 h / 12 h | 2 to 6 h (45.6M read, 281M file rows) / about 1 h (17.8M new at 10M's 5,524/s) |
| ‑ leg B: write / drain | 12 h / 12 h | about 30 min (R3 wrote 10M in 23 min) / minutes (about 54k new) |
| ‑ idle | (fixed), within `--until` | 10 min |
| ‑ load phases (cold, warm-up, warm, nice) | within `--until` | 20 min to 1.5 h (each quiet check waits up to 10 min) |
| ‑ each backup | 2 h | minutes (R3: 3.85 GB in 23 s) |
| ‑ restore to searchable (copy, reindex and drain together) | 12 h | about the legs' drains together, 4 to 9 h |
| ‑ removal of B's job, and its reindex | 4 h each | under 1 h |
| ‑ any other `lodestar` command or read | 45 min | seconds to minutes |
| ‑ `/healthz` after a start | 15 min | seconds |
| 5. Checkers again; C's checksum | 2 h (reserved, with step 6) | 30 to 60 min |
| 6. Clean up and resume | (in the same reserve) | 5 min |

**The reserve for steps 5 and 6 is 30 minutes inside the 40 h,** as at 10M; a checker over its limit there is reported, not a stop of the measured run (the driver has ended).

## Disk

**Preflight needs at least 380 GiB free, and the run stops below 75 GiB at any later check** (runner, step 0). The figures are about 46.9M torrents at two mixes: 10M's 893.7 B a torrent all in, and the ceiling of the size budgets (976 + 560 + 800 B, arch. §3), since C's file lists will raise the file index.

| What | At 10M's mix | At the budgets' ceiling |
|---|---|---|
| The data folder after the legs | 39 GiB | 102 GiB |
| The backup (R3: 0.43 of the folder) | 17 GiB | 44 GiB |
| The restore copy, reindexed (deleted with the backup straight after it's measured) | 39 GiB | 102 GiB |
| Index merges and the removal's write-ahead log | 21 GiB | 55 GiB |
| **Peak, rounded up** | **about 116 GiB** | **about 303 GiB** |

- **About 430 GiB is free after entry 1,** with C's copy (108 GB), A's cluster (about 185 GiB) and B's in place. Nothing is dropped.
- **The low point:** from about 430 GiB after entry 1, about 127 GiB at the budgets' ceiling. **A run that starts at the 380 GiB floor would reach about 77 GiB,** just over the stop. If the floor trips, the driver stops cleanly at that check.
- **The driver records the low point** (`free_low`): every check's figure, and a sample every 5 seconds through the run by a thread of root's (`statvfs` on the file system only), so the peaks inside a drain's merges or with the restore copy beside the backup are seen too. The fallback order (runner): the restore copy and backup go first, as the driver already does; then a re-run without leg B (the smallest gain).
- **The 75 GiB stop** is checked before the backup, before each leg's write and drain and after its drain, before the second backup and the restore, at the restore's peak (the copy reindexed beside the backup, before both are deleted), and before the removal. **Inside long steps the disk watch enforces it too** (runner's review): a 5-second sample under 75 GiB sends SIGTERM to every process the driver started and every process the pilot user runs, again every 5 seconds until the driver ends, the step in progress fails, no server, command or load phase starts after that, and the report's `stopped` is `STOP: free space under 75 GiB during <step>`.
- PostgreSQL only reads, and C is read in place: no source copy is made.

## Stop rules

Any of these ends the run:
- a non-zero exit from any command below;
- a `stopped` key in the driver's JSON;
- a step over its limit;
- free space under 380 GiB at preflight, or under 75 GiB at any later check;
- source C not passing step 0's checks or the driver's (WAL mode, a `-wal` or `-journal` file, the pilot user able to write it or its folder, or to list its folder);
- the checkers' counts or sample hashes changing between steps 2 and 5, for A or B, or C's checksum changing;
- an unplanned gap.

**On a stop,** don't retry, don't resume and don't change permissions. Go straight to step 6, then report the step, the `stopped` line or the exit code, and the partial JSON (`legs_done` says which legs finished). A source refusal is reported by its label only.

## Step 0: preflight

Everything below runs in a root shell (`sudo -i`) at testerbox's console.

1. **Set the variables.** `BASE`, `REPO` and `C_DB` as in entry 1; `R` is this run's report folder.

   ```sh
   BASE=<the 10M run's folder>
   REPO=<the repository clone>
   C_DB=<source C's unpacked copy>
   R="${BASE:?}/report50m"
   mkdir -m 0755 "$R"                                             # new: an existing folder is a stop
   test ! -e "$BASE/work" && echo "no work folder"                # no work folder
   test ! -e "$BASE/bin/lodestar50m" && echo "no binary"          # no binary
   df -BG --output=avail "$BASE" | tail -1                        # at least 380G
   nproc; grep -m1 'model name' /proc/cpuinfo; grep MemTotal /proc/meminfo
   docker ps --filter name=bitmagnet-restore --format '{{.Names}} {{.Status}}'   # bitmagnet-restore Up …, bitmagnet-restore-a Up …
   pgrep -x lodestar || echo none                                  # none
   command -v setfacl getfacl                                      # both
   ```

   - **Stop if** `report50m`, `work` or the binary exists, less than 380 GiB is free, either restore isn't up, or `setfacl` is missing (report it; nothing is installed).

2. **Check Lodestar's user and the bench loop's files,** as at 10M (`../10m/README.md`, step 0, items 2 and 3): one group, its own; no login shell; no bench file it can read. **Any difference is a stop.**

3. **Give `lodestar-pilot` read access to C's copy, and nothing more** (runner, step 0). An ACL: `x` (traverse) on each folder from `/` down to the copy's, and `r` on the copy. Nothing else on that tree changes, and step 6 removes exactly these entries.

   ```sh
   test -f "$C_DB" && test ! -L "$C_DB" && echo "a file"            # a file
   od -An -tu1 -j18 -N2 "$C_DB"                                     # 1 1
   ls "$C_DB-wal" "$C_DB-journal" 2>/dev/null | wc -l               # 0
   case "$C_DB" in /*) echo "absolute";; *) echo "STOP: C_DB must be an absolute path";; esac   # absolute
   case "$C_DB" in *[!A-Za-z0-9._/-]*) echo "STOP: unusual path";; *) echo "plain path";; esac   # plain path
   acl_snap() { d=""; for part in $(dirname "$C_DB" | tr '/' ' '); do d="$d/$part"; getfacl -p "$d"; done; getfacl -p "$C_DB"; }
   install -m 600 /dev/null "$R/acl-before"; acl_snap > "$R/acl-before"
   install -m 600 /dev/null "$R/c-acl-dirs"
   d=""
   for part in $(dirname "$C_DB" | tr '/' ' '); do       # from the top down: a folder gets x only if the user can't traverse it
     d="$d/$part"
     setpriv --reuid=lodestar-pilot --regid=lodestar-pilot --clear-groups test -x "$d" \
       || { setfacl -m u:lodestar-pilot:x "$d" && echo "$d" >> "$R/c-acl-dirs"; }
   done
   setfacl -m u:lodestar-pilot:r "$C_DB"
   getfacl -p "$C_DB" | grep -c '^user:lodestar-pilot:r--$'         # 1
   P="setpriv --reuid=lodestar-pilot --regid=lodestar-pilot --clear-groups"
   $P head -c 15 "$C_DB"; echo                                      # SQLite format 3
   $P test -w "$C_DB" && echo "STOP: writable" || echo "not writable"            # not writable
   $P test -w "$(dirname "$C_DB")" && echo "STOP: folder writable" || echo "folder not writable"   # folder not writable
   $P ls "$(dirname "$C_DB")" >/dev/null 2>&1 && echo "STOP: folder listable" || echo "folder not listable"   # folder not listable
   wc -l < "$R/c-acl-dirs"                                          # the folders given x (0 or more)
   ```

   - **Run the lines only after `absolute` and `plain path`:** the loop splits the path on `/` alone, which is safe only for a path of letters, digits, `.`, `_`, `-` and `/`. A `STOP:` line there ends the step before anything is changed; report it.
   - **`acl-before`** is every touched folder's and the copy's ACL before the change, for step 6 to compare. It holds host paths: keep it on testerbox (mode 600).
   - **Only folders the user couldn't traverse get an entry:** the loop walks from `/` down, so each folder is tested with every folder above it already passable. `c-acl-dirs` lists them (mode 600), so step 6 removes exactly those. Its contents are host paths: **keep it on testerbox,** and report only its line count.
   - **Any `STOP:` line, or anything else unexpected, is a stop:** remove the entries at once (step 6's ACL lines) and report.
   - **The driver checks again** before it starts (header, no `-wal` or `-journal`, read yes, write no, folder write no, folder list no).

## Step 1: pause the bench loop

As in entry 1 (R1's pause loop). **Once nothing is left, start the 40 h clock, and set the backstop,** which stops the driver and resumes the loop at 40 h:

```sh
date -u +%FT%TZ > "$R/paused"
echo $(( $(date +%s) + 40*3600 - 1800 )) > "$R/until"      # 30 min kept for steps 5 and 6
install -m 700 /dev/null "$R/backstop.sh"
cat > "$R/backstop.sh" <<EOF
#!/bin/sh
pkill -INT -f "pilot50m[.]py"; sleep 90; pkill -KILL -f "pilot50m[.]py"; pkill -KILL -u lodestar-pilot
rm -f /etc/lodestar-bench/paused
EOF
systemctl reset-failed p50m-stop.timer p50m-stop.service 2>/dev/null || true
systemd-run --on-active=40h --unit=p50m-stop /bin/sh "$R/backstop.sh"
systemctl list-timers p50m-stop.timer --no-pager           # one timer, left ≈ 40h
```

**`pilot50m[.]py`** matches the driver's command line but not the backstop's own.

## Step 2: the checkers, and C's checksum

**A and B,** each through its own volumes, as at 10M (B with `--encoding UTF8`, as the 10M runs found it; A with the default `SQL_ASCII`):

```sh
for s in "a bitmagnet-a SQL_ASCII" "b bitmagnet UTF8"; do
  set -- $s
  docker run --pull never --rm --network none \
    -v "$2-socket:/var/run/postgresql:ro" -v "$2-secrets:/run/secrets:ro" \
    -v "$REPO/target/restore-check/release:/opt/check:ro" \
    debian:bookworm-slim /opt/check/bitmagnet_check \
      --host /var/run/postgresql --dbname bitmagnet --user bitmagnet_reader \
      --password-file /run/secrets/reader_pw --encoding "$3" \
      --statement-timeout 7200 > "$R/check-$1-before.json"
  echo "$1 exit $?"                                          # a exit 0; b exit 0
done
sha256sum "$C_DB" | cut -c1-64 > "$R/c.sha256"
stat -c '%s %Y' "$C_DB" > "$R/c.stat"
```

- **Expected:** exit 0 for both; A 45,627,931 `torrents` and 281,633,601 `torrent_files`; B 12,403,806 and 28,617,823.
- **Each one's result and counts:**

  ```sh
  for s in a b; do python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print("ok" if d["ok"] else "FAILED", {t["name"]: t["rows_exact"] for t in d["tables"]})' "$R/check-$s-before.json"; done   # ok {...}, twice
  ```

- **Keep the JSON and `c.sha256` on testerbox.** Report only whether each passed, and its counts.

## Step 3: build the binary, and the tests

**Main at the sheet's commit, built through its own Dockerfile,** as the 10M rebuild did. It carries every search change since R3c (#1519 among them, which the runner said the next measured run includes). It never overwrites an earlier run's binary.

```sh
git -C "$REPO" fetch origin main
git -C "$REPO" worktree add --detach "$BASE/src50m" <the sheet's commit, from the runner's entry>
SHA=$(git -C "$BASE/src50m" rev-parse HEAD); echo "$SHA" > "$R/sha"
test -f "$BASE/src50m/docs/decisions/2026-12-18-X-import-merge-reindex.md" \
  && echo "merge fix: in" || echo "STOP: main hasn't X-import-merge-reindex"   # merge fix: in
TAG="lodestar-pilot:50m-$(echo "$SHA" | cut -c1-8)"
date -u +%FT%TZ > "$R/build-start"
docker build -f "$BASE/src50m/packaging/docker/Dockerfile" --build-arg REVISION="$SHA" -t "$TAG" "$BASE/src50m"
date -u +%FT%TZ > "$R/build-end"
docker create --pull never --name p50m-copy "$TAG" >/dev/null && docker cp p50m-copy:/lodestar "$BASE/bin/lodestar50m"
docker rm p50m-copy
chown root:root "$BASE/bin/lodestar50m" && chmod 0755 "$BASE/bin/lodestar50m"
sha256sum "$BASE/bin/lodestar50m" | cut -c1-64 > "$R/binary-sha256"
setpriv --reuid=lodestar-pilot --regid=lodestar-pilot --clear-groups --no-new-privs "$BASE/bin/lodestar50m" --version   # never as root
grep -E 'pub const (SCHEMA|TOKENIZER)_VERSION' "$BASE/src50m/crates/search/src/schema.rs" > "$R/index-version"
cat "$R/index-version"
cd "$BASE/src50m/docs/operations/imports/pilots/50m" && python3 -I -m unittest discover -s . 2>&1 | tail -3
cd ../10m && python3 -I -m unittest discover -s . 2>&1 | tail -3
cd ../1m && python3 -I -m unittest discover -s . 2>&1 | tail -3
```

- **Expected:** the build done, a version, the index version recorded, and the three test runs ending `OK` (one test of the 50M set is skipped as root: it needs file modes root bypasses). CI doesn't run these tests, so this is where they run before the driver does.
- **Stop if** `merge fix: in` isn't printed (end the step before building), the build fails or takes more than 60 minutes, or a test run fails.

## Step 4: the driver

**One command; it prints only JSON on stdout.** Run it in the foreground of a console that stays open (a `tmux` or `screen` session survives a closed one). Nothing may stop it on a timer of its own but step 1's backstop.

```sh
cd "$BASE/src50m/docs/operations/imports/pilots/50m"
SA=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-a-socket)
PA=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-a-secrets)
SB=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-socket)
PB=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-secrets)
date -u +%FT%TZ > "$R/run-start"
unshare --net --mount --propagation private \
  python3 -I pilot50m.py --bin "$BASE/bin/lodestar50m" --work "$BASE/work" --user lodestar-pilot \
    --until "$(cat "$R/until")" --c-source "$C_DB" \
    --a-socket "$SA" --a-password-file "$PA/reader_pw" \
    --b-socket "$SB" --b-password-file "$PB/reader_pw" \
  > "$R/run.json" 2> "$R/run.err"
echo "exit $?"; date -u +%FT%TZ > "$R/run-end"
```

The defaults are `--legs C,A,B`, `--load-secs 20`, `--idle-at 60,180,600`, `--names-sample 1000000` and `--interval 1`, with the floors at 380 and 75 GiB. Don't change them.

### What the driver does

`pilot50m.py` imports the 10M drivers and reuses their parts unchanged (see "Files"). The table says what each step does and where it comes from.

| # | Step | How |
|---|---|---|
| 1 | Preflight | **Before it,** 380 GiB free under `work`'s parent. Then the 1M preflight's checks, unchanged: root, an empty network namespace, a mount namespace of its own, the user check, the bench key's files, the `tmpfs` over `/run` and the hidden sockets, the user running the binary and the driver. **For C:** a regular file, not WAL (header bytes 18 and 19), no `-wal` or `-journal`, and, as the user, read yes, write no, its folder's write no and list no; then its folder is bound read-only into `work/run`. **For A and B:** each socket folder bound read-only, each password copied (mode 600, the user's), as at 10M. |
| 2 | Init | Starts the server once on a fresh data folder, sets the admin password, records the RSS split, and stops. Default config and filter packs. |
| 3 | `import inspect`, each source | Exit 0 proves the user reaches all three before anything is written. A refusal is a stop, reported by its label. |
| 4 | Backup | `lodestar backup` of the empty store. |
| 5 | **The legs, C then A then B** | Each leg: the time and floor check; `import start <source> --json` with the server stopped, to the source's end (`ended: done`); the leg's password copy deleted at once; `import status`; then the server started offline and timed from launch to searchable = stored with index lag 0, the RSS split sampled to 40 s after. The server stops between legs and stays up after the last. Each leg's block (`legs.C`, `legs.A`, `legs.B`) has its job, counters (read, new, merged, quarantined, …), findings, write time and rate, drain time and the rate of the rows it added, end to end, and free space after. `import` adds them up. |
| 6 | Idle | **Nothing else runs until 10 minutes after the last leg is searchable.** The RSS split at 1, 3 and 10 minutes; the 10-minute one is `rss_idle`, the steady state. Then `fields` (below), the merged-rows source check (above, "Merged rows' sources"), the have-filter, the review queue (counts) and 10 Insights rounds. It stops the server and measures every part's size, and the file-list mix. |
| 7 | Cold start | As at 10M: drops the page cache, starts, times `/healthz` and searches once straight after login, while the start-up count runs (`immediate_code`, `_ms`, `_error`): **this is the figure comparable with 10M's `first_file_search_ms`.** Then it waits until `/api/v1/stats` reads search-ready the way the drain does (the start-up count has landed, searchable = stored, index lag 0), the start and the wait together within the `/healthz` limit, and records the wait (`ready`, `ready_wait_s`). Then the first file search and the same search again, after the start-up count, so not comparable with 10M's (report `ready_wait_s` beside them), each with its status and time (`first_file_search_code` and `_ms`, `second_same_code` and `_ms`). Each search, when refused, has the API's error label (`search_timeout`, `search_busy`, or `other`, which a 200 whose body isn't a JSON object also gets). **A refused search, a 503 included, is a finding, not a stop:** the run carries on to step 8. A server that has gone (its process exited, or the disk watch tripped) is still a stop. |
| 8 | Query load | The 10M mix (a seeded sample of 1,000,000 stored names, seed 20261217; queries seed 20261216), then R3b's and R3c's phases (`diag10m.run_phases`): 1 client, 4, and 4 with Insights every second, **cold** (each on a restarted server after a page-cache drop), one full warm-up pass, the same three **warm**, then 4 clients with the client at nice 10. Each phase waits for a quiet server first and is sampled from `/proc` (server CPU, faults, storage reads, iowait, page cache) with the RSS split; `classify` gives each 10M line's row a verdict. |
| 9 | Backup and restore | `lodestar backup`, then a restore into a new folder: copy as the user, `reindex`, start, drain, with the RSS split sampled. **Then the restore copy and that backup are deleted, as the user,** before the removal. |
| 10 | Removal by job | Below. |

**The drain series** (`drain-samples.jsonl` in `work`, beside `logs`, not in the report): every `--interval` seconds through each leg's drain and the restore's, and once at its end, one JSON line with `drain` (`C`, `A`, `B` or `restore`), `utc`, `t_s` (since the server's launch), `cpu_s` (user and system CPU seconds of the server's process tree, from `/proc/<pid>/stat`), and `stored`, `searchable`, `lag_s` and `per_s` from `/api/v1/stats` (no table is counted). A slowdown shows as fewer rows made searchable per CPU-second. `cpu_s` is null, or the progress fields are missing, when they couldn't be read. It holds numbers, times and the drain's name only. Step 6 copies it to `$R` before it removes `work`. In the report, each `drain.samples` (and `restore.samples`) gives the file's name, the lines written and the reads that failed (`errors`).

**The prelude** before each load phase records HTTP errors and goes on (`../10m/README.md`, R3b): each phase's `prelude`, and `failed: "prelude"` for a phase with more than 10 % in error. Once the disk watch has tripped, the run stops instead, before the next query.

**The RSS split** is 10M's (`../10m/README.md`, "What the driver does"), with the shared memory added for the 1 GB line (the G-rebuild-10M ruling): `sup_shmem`, `total_shmem`, and **`line`, the supervisor's and child's anonymous plus shared memory.** `total_file`, the file-backed part, is reported beside it.

**The fields** (`fields`): the server's own report (`GET /api/v1/search/state`), with field names and numbers only:
- `unpopulated`: every field the serving index can't fully answer for yet, with its state (`backfilling` and its progress, for instance);
- `unavailable`: fields the serving index lacks;
- whether a rebuild or a catch-up is under way.

Every field SB-6 tracks has a producer at this commit (`crates/search/src/population.rs`, `GENERATIONS`: `verified`, `source`, `network`, `payload_sig`, `group_key`, `group_minhash`, `name_trigram`, `title_identity`, `file_bucket`, `file_ext_bucket`, `file.size_bucket`, `file.category` and `file.pieces_root`). A fresh index fills them as it indexes, so after the drains `unpopulated` and `unavailable` should be empty. **The results name the populated set from this read, not from the code** (build-plan §0.6, "The 50M approval names the populated feature set"). A field can be populated and still empty on many torrents (`file.pieces_root` only exists for v2 torrents): the results say so where the data shows it.

**The file-list mix** (`file_list_mix`), read from the store as the user: torrents by file count (0, 1, 2–9, 10–99, 100–999, 1000+), those marked `FILES_PARTIAL` apart, with a stored file list or not, files in all, and the file count's p50 and p95 over every torrent and over those with more than one file; plus each Bitmagnet leg's `no_info` finding.

**Removal by job** takes back **B's job, the last leg**: about 54,012 torrents it alone brought, and about 12.35M it shares with A or C, which must stay.
- **The snapshot:** before the removal, the user writes `run/removal-snapshot.sqlite3`, holding the job's own hashes (`only`: no other job holds them) and its shared ones (`shared`), with how many of each a rule hides, every other job's membership count, and the store's count. Root never opens it.
- **The search sample is #1509's,** calibrated against the running server before the removal: from up to 5,000 seeded candidates each, 50 of `only` and 50 of `shared` that a `hash:` search shows then. `not_shown_before` counts the candidates skipped. A short sample is a stop.
- **Then** `import remove <B's job> --yes`, a start and a drain.
- **The store-level check,** by join, for every row: `only` left in the store, `shared` missing from it, the job's membership rows left, every other job's membership count before and after, and the store's count against `stored_before − only`.
- **The search-level check:** each sampled hash is searched again.

- **The bytes per torrent count `reindex_log` on a line of its own** (`bytes_per_record.reindex_log`, with `reindex_log.entries`). The live indexer prunes it below its own watermark after the drains, in 10,000-entry batches at idle (X-reindex-log-prune), so after the 10-minute idle some of leg A's merge entries may still be there. Read the figure with that in mind: it shrinks with time, and it's reported, not held to a line.

**Each leg reads its whole source** (`import start` without `--limit`), so a leg ends `done` and "indexed" means searchable equals stored with no lag. There's no planned SIGINT pause at 50M: resume was proven at 1M and 10M, and the runner's ruling keeps one job per leg.

### Expected

- **Exit 0,** and an empty `run.err`.
- **In `run.json`:**
  - no `stopped` key, `withheld` 0, and `legs_done` `["C", "A", "B"]`;
  - `commit` equal to `$R/sha`;
  - `source_c.write_version` and `read_version` 1, and `source_c.access` read only;
  - each `inspect.<leg>.exit` 0;
  - each leg's `ended` `done`; `legs.C.counters.read` 29,015,903, `legs.A` 45,627,931 and `legs.B` 12,403,806, less any the adapters count as invalid;
  - new plus merged plus quarantined, filtered, candidates and invalid equal to read, in each leg;
  - each leg's `drain.stored` equal to its `drain.searchable`;
  - each `drain.samples.errors` 0 or near it, and each measured phase's `prelude.errors` empty (anything else is a finding);
  - `cold.immediate_error`, `cold.first_file_search_error` and `cold.second_same_error` null, and `warmup.errors` 0 (anything else is a finding: none of them ends the run or changes its exit code);
  - no `errors_<status>` key in any load phase: a phase's p95 covers only its successful queries, so with one there, its p95 can't be read as the row's figure;
  - no phase has `failed`, and there's no `result` or `failed_phases` key (a run with a failed phase finishes and then exits non-zero);
  - `legs.B.drain.stored` about 46.85M, less what the filters held back (R3 held back about 0.1 %);
  - `rss_idle.at_s` of at least 600;
  - `fields.unpopulated` and `fields.unavailable` empty;
  - `merged_source.shown` 50 and `errors` 0, with `control_new_rows` found 50 of 50 for A's source; on merged rows, both sources found 50 of 50 with X-import-merge-reindex's fix in the binary; anything less is a finding, reported as it is;
  - `seeds.names_read` of 1,000,000, or a little under it.
- **The removal check** (`remove.check`):
  - `only_left_in_store` 0 and `only_sample_found_by_search` 0;
  - `shared_missing_from_store` 0, and `shared_sample_found_by_search` equal to `shared_sample` (50);
  - `membership_rows_left` 0, and `other_jobs_unchanged` true;
  - `stored_after` equal to `expected_after`;
  - `hidden` and `not_shown_before` are counts, not failures.

**Anything else is a finding:** report it as it is. `run.err` stays on testerbox, because it may hold a traceback with a path.

## Step 5: the checkers again, and C's checksum

Step 2's checker loop again, writing `$R/check-a-after.json` and `$R/check-b-after.json`. Then:

```sh
for s in a b; do
  python3 -I -c 'import json,sys; s=lambda p: json.dumps(json.load(open(p)).get("samples"), sort_keys=True); print(sys.argv[3], "same" if s(sys.argv[1]) == s(sys.argv[2]) else "CHANGED")' \
    "$R/check-$s-before.json" "$R/check-$s-after.json" "$s"
  python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print("ok" if d["ok"] else "FAILED", {t["name"]: t["rows_exact"] for t in d["tables"]})' "$R/check-$s-after.json"
done
sha256sum "$C_DB" | cut -c1-64 | cmp -s - "$R/c.sha256" && echo "c: same" || echo "c: CHANGED"
stat -c '%s %Y' "$C_DB" | cmp -s - "$R/c.stat" && echo "c stat: same" || echo "c stat: CHANGED"
```

- **Expected:** exit 0 for both checkers, the same counts, then `a same`, `b same`, `c: same` and `c stat: same`. **`CHANGED` is a finding.**

## Step 6: clean up and resume the bench loop

Run this at the end, and after any stop. **First, the driver must have exited,** as at 10M:

```sh
cd /
pgrep -f "pilot50m[.]py" || echo none                       # none
```

**A pid means the driver still runs.** Stop it with `pkill -INT -f "pilot50m[.]py"`, which makes it clean up and print its partial JSON; wait up to a minute and check again; if it still runs, `pkill -KILL -f "pilot50m[.]py"`. Then:

```sh
pkill -KILL -u lodestar-pilot || true
for i in $(seq 30); do pgrep -u lodestar-pilot >/dev/null || break; sleep 1; done
pgrep -u lodestar-pilot && echo "STOP: lodestar-pilot still runs" || echo none   # none
```

**`none` is required before anything else.** If a process survived `SIGKILL`, stop there and report it, and leave the flag and the backstop timer in place. After `none`:

**In a new shell,** set `BASE`, `REPO`, `C_DB` and `R` again first (step 0), and define `acl_snap` again (step 0, item 3).

```sh
setfacl -x u:lodestar-pilot "$C_DB"
while read -r d; do setfacl -x u:lodestar-pilot "$d"; done < "$R/c-acl-dirs"
getfacl -p "$C_DB" | grep -c lodestar-pilot                    # 0
while read -r d; do getfacl -p "$d" | grep -c lodestar-pilot; done < "$R/c-acl-dirs"   # 0 for each folder
install -m 600 /dev/null "$R/acl-after"; acl_snap > "$R/acl-after"
if cmp -s "$R/acl-before" "$R/acl-after"; then echo "acl: same"
elif cmp -s <(grep -v '^mask::' "$R/acl-before") <(grep -v '^mask::' "$R/acl-after"); then echo "acl: same but a mask line"
else echo "acl: DIFFERENT"; fi                                # acl: same
find /tmp /var/tmp /dev/shm -xdev -user lodestar-pilot -delete
cp "$BASE/work/drain-samples.jsonl" "$R/" || echo "no drain samples"   # numbers only; keep it
rm -rf "${BASE:?}/work"                                      # data, backups, restore, logs, snapshot
rm -f "${R:?}/run.err"
git -C "$REPO" worktree remove --force "${BASE:?}/src50m"
docker ps --filter name=bitmagnet-restore --format '{{.Names}} {{.Status}}'   # both still Up
systemctl stop p50m-stop.timer
rm -f /etc/lodestar-bench/paused
date -u +%FT%TZ > "$R/resumed"
```

- **`acl: same but a mask line`** is fine: `setfacl -m` adds a `mask::` entry that `-x` can leave behind. The comparison keeps getfacl's `#effective:` notes, so a mask that changed anyone's effective permissions still shows as `DIFFERENT`. **`acl: DIFFERENT` is a finding:** report it, and how many lines differ (`diff "$R/acl-before" "$R/acl-after" | grep -c '^[<>]'`), never the lines.

**Within 6 minutes,** check that the loop is back, as at 10M (`docker ps -q --filter ancestor=lodestar-bench-runner` prints one id).

**Keep** `$BASE/bin/lodestar50m`, `lodestar-pilot`, `$R`, `$RA` and both restores. The work folder is gone, and with it every name, hash and log. `c-acl-dirs` and the checkers' JSON stay on testerbox.

## Report template

**Send this to the runner, filled in:** numbers only, every time in UTC, sizes in GiB (or MB for memory, as at 10M). **Attach** `drain-samples.jsonl` (numbers, times and drain names only), and `run.json`, after checking that `withheld` is 0; if it isn't, say so and don't send it.

```text
G-import-50M report, testerbox
Started / paused / resumed (UTC):     …Z / …Z / …Z
Run (UTC):                            …Z to …Z
Sheet commit / binary sha256:         <40 hex> / <64 hex>
Search index:                         schema <n>, tokenizer <n>
Machine:                              <nproc> cores, <CPU model>, <RAM GiB>; SATA SSD (436 MB/s write, 540 MB/s read); Ubuntu 26.04, Docker CE
Checkers before / after:              A pass / pass, torrents <n>; B pass / pass, torrents <n>; samples same|CHANGED; C same|CHANGED
C's access:                           ACL on the file + <n> folders; after clean-up: acl same|same but a mask line|DIFFERENT (<n> lines)
Driver tests (50M / 10M / 1M):        <n> OK / <n> OK / <n> OK
Drain samples (lines / failed reads): <n> / <n>
Prelude errors, by code:              <none|phase: code n>; phases failed: <none|the names>
Run:                                  exit <n>; withheld <n>; stopped: <none|the line>; legs done <C,A,B>
  leg C (magnetico): read / new / merged / write s / drain s / end to end per s:   <n> / <n> / <n> / <s> / <s> / <n>
  leg A (Bitmagnet): read / new / merged / write s / drain s / end to end per s:   <n> / <n> / <n> / <s> / <s> / <n>
  leg B (Bitmagnet): read / new / merged / write s / drain s / end to end per s:   <n> / <n> / <n> / <s> / <s> / <n>
  all legs, end to end:               <s>; stored <n>/s (line 2,000/s); read <n>/s
  merged rows' sources found by search: <source> <found> of <rows>, …
  stored after the legs:              <n>
  file-list mix:                      with a list <n>; partial <n> (<pct> %); files p50 / p95 <n> / <n>
  all in / torrent index / file index: <B>/torrent (≈ 2,300) / <B> (≤ 560) / <B> (≤ 800)
  reindex log (X-reindex-log-prune):  <B>/torrent; <n> entries left
  data folder / backup / backup s:    <GiB> / <GiB> / <s>
  restore to searchable:              <s>
  cold start / file search at once (as 10M): <s> / <status> <ms>
  ready wait / then first, second search: <s> / <status> <ms>, <status> <ms>
  RSS idle at 10 min: line (anon + shmem) / file-backed: <MB> / <MB> (line 1 GB)
  RSS peak drain / load 4 clients, line / file-backed: <MB> / <MB>, <MB> / <MB>
  p95 cold / warm, 1 client, keyword: <ms> / <ms> (< 30 ms)
  p95 cold / warm, 4 clients, keyword: <ms> / <ms> (< 30 ms)
  p95 cold / warm, 1 / 4 clients, field: <ms> / <ms>, <ms> / <ms> (< 50 ms)
  p95 cold / warm, 1 / 4 clients, file: <ms> / <ms>, <ms> / <ms> (< 150 ms)
  fields unpopulated / unavailable:   <none | names>
  removal check:                      as expected | <which key differs>
  free space at start / low point / end: <GiB> / <GiB> at <step> / <GiB>
Stops or findings:                    <none | what, in counts and times only>
```

**The disk is a SATA SSD, not NVMe** (r61). A pass on SATA counts. A fail on a row bound by disk speed goes to the runner as "fail on SATA", as at 10M.

## What the results will measure

The results PR adds `results/*.json` and a results section here. **The §1.6 lines are the owner's 10M lines, applied unchanged: "10M/NVMe lines, measured at ~46.9M on SATA"** (runner, step 0). There are no 50M targets, and none is invented; the owner gets the numbers (§2.25).

| Measure | Line | Where in `run.json` |
|---|---|---|
| Write plus drain, end to end, all three legs: **stored (new) torrents a second** | ≥ 2,000/s (IMP-4b) | `import.new_end_to_end_per_s`, with `import.end_to_end_per_s` (records read) beside it; each leg's `legs.*.new_end_to_end_per_s` and `.end_to_end_per_s` |
| Merged rows' sources in the index | both sources found on merged rows (X-import-merge-reindex) | `merged_source` |
| Each leg: new, merged, skipped (quarantined, filtered, invalid, candidates), rate | reported | `legs.*.counters`, `.write_per_s`, `.drain_per_s` |
| Bytes per torrent, all in | ≈ 2,300 B (owner §1.6) | `bytes_per_record.all_in` |
| SQLite file / torrent index / file index | ≤ 976 / 560 / 800 B (arch. §3, RX-1) | `bytes_per_record.sqlite_file`, `.torrent_index`, `.file_index` |
| The file-list mix | reported | `file_list_mix` |
| Backup size and time; restore to searchable | reported | `backup_post`; `restore.total_to_searchable_s` |
| RSS idle (10 min after the drain), in the drains, under load | < 1 GB steady state, read on anon + shmem (owner §1.6; the G-rebuild-10M ruling), file-backed beside it | `rss_idle.line`, `.total_file`; `legs.*.drain.rss`; `cold_phases.*.rss`, `warm_phases.*.rss` |
| Search p50 and p95, 1 and 4 clients, cold and warm: keyword, field, file | < 30 / 50 / 150 ms (10M/NVMe lines) | `cold_phases`, `warm_phases`, `classification` |
| Cold start; the file search straight after login (comparable with 10M's first cold file search); the wait for search-ready; the first file search after it and the same again (after the start-up count, beside the wait) | reported | `cold.start_s`; `cold.immediate_code`, `_ms`, `_error`; `cold.ready`, `.ready_wait_s`; `cold.first_file_search_code`, `_ms`, `_error`; `cold.second_same_code`, `_ms`, `_error` |
| Insights overhead | ≤ 1 % of the period; search p95 +≤ 5 % | `insights_round_ms`; the `load_insights_1s` phases |
| Removal by job provenance | exact, no collateral | `remove.check` |
| The populated fields | named for the approval | `fields` |
| Have-filter, `filter_hits`, review queue | reported | `have_filter`, `sizes.counts`, `review_queue` |
| Disk low point (high-water) | reported | `free_low` (checks and the 5 s samples), `legs.*.free_gib_after` |
| PostgreSQL restore space (A) | reported | entry 1's `pg-gib` |

**Not measured here:** the rebuild at 50M (projected by X-rebuild-scale; G-rebuild-10M's figures are about 6.1 h at its active rate, and serving during a rebuild is X-rebuild-cpu-share's to re-measure), typeahead, facets, regex and new torrent → searchable (an offline import has no live ingest), Insights' ingest overhead, and online import (B-import-server-2). Relevance isn't re-run on this data: the results cite CI's relevance check at the sheet's commit.

**The pass or fail call is the runner's,** and the numbers go to the owner.

## Rehearsal (not a measurement)

Entry 2's driver and entry 1's dump check were run in a cloud sandbox on 2026-12-18, at main `e8289c6d` with this sheet's scripts, before the sheet went to testerbox. It checked that the procedure works, not how fast:
- as `lodestar-pilot` through `setpriv`, under `unshare --net --mount`, with a release build of the same commit;
- on smoke's synthetic sources (`../smoke/gen_magnetico.py`): C 30,000 torrents in a magnetico file; A 45,000 and B 6,000, each in its own PostgreSQL 16 through its own socket (`../smoke/pg_bitmagnet.sh`). A shares 20,000 with C, and B shares 5,000 with A and brings 1,000 of its own;
- C's copy in a root-only folder (0700) with step 0's ACL lines as written: two folders given `x`, the file `r`;
- with `--idle-at 40,41,42 --names-sample 20000` and floors of 20 and 10 GiB; everything else at its defaults.

**What it showed:**
- **Exit 0, `withheld` 0, an empty `run.err`, `legs_done` C, A and B,** and no `lodestar-pilot` process left. The run took 6 min 21 s. After the self-review's fixes it ran again, the same way, in 6 min 32 s, with the same results and the additions below.
- **C's checks passed as root and as the user:** header `1 1`, read yes, write no, its folder's write and list no.
- **The legs merged as designed:** C 30,000 new; A 25,000 new and 20,000 merged; B 1,000 new and 5,000 merged. Each leg ended `done`, and its drain counted only its own new rows. Both password copies were gone after their legs.
- **`fields` came back empty** (`unpopulated` and `unavailable`), and the file-list mix read every torrent with a stored list, as the synthetic sources have.
- **The removal of B's job was exact at both levels:** 1,000 deleted, none left, none of the 5,000 shared missing, the other jobs' memberships unchanged (30,000 and 45,000), 0 of 50 and 50 of 50 found by search, `not_shown_before` 35 and 24.
- **The restore copy and its backup were deleted** after the restore (`restore.deleted_bytes`). The second run's low point of free space was recorded at the restore's peak, as expected.
- **Merged rows' sources (second run):** `source:` for A's source found 0 of 50 merged rows and 50 of 50 of A's own new rows; C's source found 50 of 50 merged rows. That's the finding above, reported to the runner.
- **Step 0's ACL loop, top down (second run),** gave `x` to the two root-only folders and nothing else; step 6's lines left no entry on the file or either folder; the binary's `--version` ran as the pilot user.
- **Step 6's ACL lines** removed every entry the step 0 lines made (`getfacl` counted 0 on the file and both folders).
- **The dump check** read a real `pg_dump` (PostgreSQL 16.15, data-only, `--inserts --rows-per-insert 1000 --on-conflict-do-nothing`, opening with `\restrict`) from a zip: plain SQL, `SQL_ASCII`, data-only, `ON CONFLICT DO NOTHING` found on a row line, `restrict` and `unrestrict` only, no stops; `extract` wrote the same bytes.

The sandbox's numbers aren't reported: its disk and data aren't testerbox's.

## Files

- **`pilot50m.py`:** the driver. It imports `../10m/pilot10m.py` (and through it `../1m/pilot.py` and `../smoke/smoke.py`) and `../10m/diag10m.py`, and reuses their safety and measuring parts unchanged. It sets the 50M limits, floors and RSS split on those modules, and adds its own preflight for three sources, the legs, the fields, the file-list mix, the removal by any other job, the deletion of the restore copy and the GiB rule for 12-digit numbers. Its `--as-user` reads run through this file.
- **`test_pilot50m.py`:** its tests. They cover the limits, floors and their record; the split's shared memory and line, also through the 10M sampler; C's checks (rollback, WAL, `-wal`, `-journal`, a link, not SQLite) and the access rule; a leg with a fake server (order of calls, the password deleted, rates, the last leg left running, a leg not `done`, the time check first); the leg loop (a stop in a later leg keeps the finished legs, in the partial report too; the stored count carried from leg to leg); the three-source preflight (every bind and password copy before the handover, C's user check before its bind, mode 600 copies, a stop on C's check before any bind); the disk watch's samples between checks, its stop under the floor (signalled at every tick, with the step named) and that stop reported over whatever failed after it, what it signals, and that no server starts after it (or after `--until` or a SIGINT) in a prelude or the warm-up; the driver's commit; the merged-rows sample and its search counts; the totals (stored and read a second), fields and percentiles; the GiB rule, through `run`; the file-list mix, the snapshot, candidates and the check after an exact removal and after collateral; the deletion not following links; `--as-user` reads through a real child; the arguments; the drain sampler (the process tree's CPU from a fake `/proc`, one line a sample, a failed read, a drain that stops); and `main` stopping before anything when the time is past, when not root, and at the 380 GiB floor. Run them with `python3 -m unittest test_pilot50m`.
- **`dumpcheck.py`:** entry 1's check of A's dump straight from its zip, and its unpacking. **`test_dumpcheck.py`:** each verdict, the `actions` key, the early end of a data-only dump with no migrations, a compression it can't read (Deflate64), and the extract. Run with `python3 -m unittest test_dumpcheck`.
- **`results/`:** the results PR adds the run's aggregates and record.
