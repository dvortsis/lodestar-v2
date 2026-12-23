# Better than bitmagnet: the side-by-side run sheet (G-v1-vs-bitmagnet)

Developer and operator doc. Follow it top to bottom, one step at a time. The operator may be the owner, working alone.

It's written before the 1.0 release candidate (RC) exists and runs on the RC. Nothing here is a result: every figure the gate uses comes from running it.

**Rule 0 (owner-decisions §2.68).** If a restore step fails, or you can't confirm it worked, stop all further tests and tell the owner at once. §3 says what you pause on the host and how you restore it.

## 0. Before you start

- **The spec** is the plan `docs/plan/2026-11-26-fastest-1.0-proposal.md` §4.8, the owner's D13 B (`docs/owner-decisions.md` §2.85): search, storage, memory and latency must beat bitmagnet at 1.0, measured side by side. The gate is G-v1-vs-bitmagnet (`runner/slices.yaml`, `runner/dashboard.yaml`). If this sheet and the spec disagree, the spec wins; tell the runner.
- **The runner's run entry** names, for this run:
  - the host and the booking;
  - the Lodestar RC image tag and the source commit it was built from;
  - the bitmagnet release (§5.2);
  - where input B's originals are on that host;
  - the commit of this repository to check out.
- **This sheet changes no number.** The verdict is the runner's (§12).
- **The words "you" and "the owner"** mean the same person when the owner runs it.

### Rules for this run

These are testerbox's standing rules (`docs/operations/imports/pilots/1m/README.md`, "Rules for this run"), applied to this host.

- **Reports: counts, times, sizes and versions only.** Never a torrent name, an info hash, a query, a file path, a raw log, a database or a binary. The client writes only aggregates, fixed labels and sorted times with no query beside them (§4.3).
- **Never write down, send or commit** a host path, an address, a server or share name, a user name or a password. The sheet uses `<cmp>`, `<originals>` and similar for them.
- **Times are UTC:** `date -u +%FT%TZ`. Never a local time, a place or an offset.
- **No network beyond what this sheet names.** Before the turns: pulling the images this sheet and the restore runbook name, cloning bitmagnet's source at one tag (§5.2), and the checker's build (the runbook's step 7). During the turns: none. Both systems run with `--network none`, PostgreSQL included. Nothing crawls: Lodestar's DHT is off, and bitmagnet runs only its HTTP server.
- **The originals stay read-only.** Both systems use one copy of input B (§6).
- **One system at a time.** While one system is measured, the other is stopped, its PostgreSQL included.
- **A gap is a stop. Never stitch turns.** §14 says what to do.

### Words used

- **System:** Lodestar (one container), or bitmagnet (its server container plus its PostgreSQL container). Each system's memory and CPU are summed over its own containers.
- **Input B:** the owner's Bitmagnet PostgreSQL data directory, the input the import pilots used (`docs/operations/imports/bitmagnet-restore.md`, input B). **The copy** is the restored copy of it that both systems load.
- **Turn:** one system started fresh, warmed up and measured. The day has four turns in the order Lodestar, bitmagnet, bitmagnet, Lodestar.
- **Query set:** a fixed list of 3,500 searches made once from input B's own torrent names, in three parts: a warm-up of 500, a 1-client set of 1,000 and a 4-client set of 2,000. No query repeats anywhere in it. It's private (§9).
- **Resident memory:** the sum of every process's PSS (`/proc/<pid>/smaps_rollup`) in the system's cgroups: §4.8's "process RSS", with a page that processes share counted once (PostgreSQL's backends share its buffers). It includes the files a process maps, such as Lodestar's index, and PostgreSQL's shared buffers. It doesn't include page cache that no process maps, such as the pages PostgreSQL reads with `read()` rather than mapping. So the figure counts Lodestar's index pages but not PostgreSQL's page-cache reads: it leans against Lodestar (§1, "Memory").
- **Held memory:** a system's `anon` plus `shmem` (cgroup v2 `memory.stat`): what it can't hand back without swapping. Reported beside resident memory, with the page cache and the working set.
- **The client:** `cmp.py`, at the end of this sheet. Python's standard library only.

## 1. What this sheet measures

§4.8's rows other than the crawl, on the same torrents. "Same for both" is what makes each row a fair comparison.

| Measure | How | Same for both |
|---|---|---|
| **Search latency**, p50, p95 and p99 | The client's time from sending a search to reading the whole answer, for every query in the 1-client set, then the 4-client set | The same query file, client, page (50 results, relevance order, with the total count), loopback, fresh process, dropped page cache and warm-up |
| **Memory under search load** | Resident memory every second through the turn: its peak (gated) and mean. Held memory, the working set (`memory.current` minus `inactive_file`) and the page cache are reported beside it, not gated | Summed over each system's own processes and cgroups, read from the VM |
| **Storage on disk** | `du -sB1` of each system's whole data folder, stopped, after each system's own compaction, over the torrents it stores; bitmagnet's `pg_wal` reported beside it | Lodestar's `/data` volume; bitmagnet's whole PostgreSQL cluster |
| CPU per query (reported, not gated) | cgroup `cpu.stat` `usage_usec` across each phase, divided by the queries sent | As memory |
| Cold first search (reported, not gated) | The first query of each turn, before the warm-up | As latency |

**What differs, on purpose (§4.8: "defaults except where named"):**
- Each system answers through its own search API, the one its web page uses: Lodestar's `GET /api/v1/search`, bitmagnet's GraphQL `torrentContent.search`. Neither is asked for facets or aggregations.
- Each uses its own defaults for what a search shows, and its own matching. Lodestar's default leaves out Adult rows and rows a filter rule hid; bitmagnet's doesn't. So the client records, for each query class, the share of queries that found anything and the median total, and §12's comparability rule, set before the run, decides which classes the latency row uses.
- Lodestar's DHT and scrape are off (`LODESTAR_DHT_ENABLED=false`, `LODESTAR_SCRAPE_ENABLED=false`); bitmagnet runs `worker run --keys=http_server` with TMDB off. Neither crawls, so neither spends CPU on it.
- bitmagnet reads its PostgreSQL through a Unix socket, as Lodestar's importer does. Its PostgreSQL keeps input B's own settings, the ones bitmagnet ran with.

**Memory: which figure is gated, fixed before the run.** §4.8's memory row is "process RSS and CPU seconds per stored torrent" at the crawl rate, which the paired crawl window measures (below). Memory under search load, this sheet's row, goes beyond §4.8: it's an added row, and the runner flags it to the owner (`docs/owner-decisions.md` §2.19). The gated figure is the **resident peak** (summed PSS) in each turn, read as §12 says. It counts Lodestar's mapped index pages but not PostgreSQL's page-cache reads (§0, "Resident memory"): what it leaves out is on bitmagnet's side, so any lean counts against Lodestar. Held memory, the working set and the page cache are reported, not gated.

**Not in this sheet:** the rows that need a live crawl. They are the worst hour, discovery to searchable, and memory and CPU per stored torrent at the crawl rate. They need the paired crawl window on the RC (plan `docs/plan/2026-11-27-revised-path-to-100.md` §6.5, item 7), on its own VPN exits, which this sheet doesn't cover. Crawl-rate parity is the 1.1 target.

## 2. What runs, in order

| Step | What | When | Section |
|---|---|---|---|
| 1 | Host checks; the comparison folder and the client | before the RC | §3, §4 |
| 2 | Pin bitmagnet; restore input B's copy, check it | before the RC | §5, §6 |
| 3 | Load bitmagnet: its role, first start, compaction, check again | before the RC | §7 |
| 4 | The query set (once) | before the RC | §9 |
| 5 | Rehearsal on a build of `main` (recommended) | before the RC | §13 |
| 6 | Pin the RC; load Lodestar: claim, import, drain, compaction | RC day | §5.1, §8 |
| 7 | Disk and counts, both stopped | RC day | §10 |
| 8 | The four turns | RC day, straight after step 7 | §11 |
| 9 | Send the results; restore; teardown once the runner says | RC day | §12, §15 |

Steps 6 to 8 run within one booking, on the same day. Steps 2, 3 and 6 write a lot to disk, so they're inside the runner's booking too.

## 3. The host

- **The host is the gate's host of record, `lodestar-host`** (plan §4.8; `runner/slices.yaml`, G-v1-vs-bitmagnet). Another host needs the runner's word first: §4.8 names this one.
- **The booking:** the runner books it. This run overlaps no other run on the host (`runner/README.md`): no crawler run, soak, import or benchmark.
- **Host safety:** the stage-1 sheet's §4 (`host-stage1-ab-runsheet.md`) applies, for the booking. Pause the backup and the scheduled parity check as its §4.1 says, write down each one's setting and next run (UTC) before you pause it, and restore both at the booking's end, or at once on any stop. Its §4.2 start gates apply to the RC day: no parity check, sync, rebuild, recovery or mover run in progress or due.
- **Where each command runs.** `lodestar-host` is a VM on the Unraid server. Every command runs as root in `bash` **on the VM**, unless its block says **On the Unraid server** (its web terminal, as root). Only three things run there: the host-safety pauses above, the disk check below (once), and the cache drop before each turn (§11). The Unraid server has no `python3`: the client runs only on the VM.

Check the tools and the VM once (nothing here is heavy):

```bash
set -o pipefail
python3 -c 'import sys; assert sys.version_info >= (3, 10), sys.version'   # silent when fine
command -v docker nsenter jq git sha256sum du >/dev/null && echo tools ok
stat -fc %T /sys/fs/cgroup                    # cgroup2fs; anything else: stop and tell the runner
nproc; grep -m1 'model name' /proc/cpuinfo; grep MemTotal /proc/meminfo
docker ps --format '{{.Names}}'               # nothing that crawls, imports or benchmarks
```

Send the runner `nproc`, the CPU model and `MemTotal` with the results. They're no address or name.

**The VM's disks and the hypervisor's cache.** Dropping the page cache inside the VM (§11) leaves the Unraid server's own page cache warm, so a later turn could read warm data through it. So each turn also drops the Unraid server's cache (§11), and the run record says how the VM's disks are cached. **On the Unraid server,** once (before the rehearsal, and again on the RC day):

```bash
virsh list --name                         # the VM's name: use it as <vm> below; never write it down
virsh dumpxml <vm> | grep -o "<driver name='qemu'[^>]*>"     # one line per disk: its cache= mode
```

- Write each disk's `cache=` mode in the run record (`none`, `directsync`, `writeback`, `writethrough` or `unsafe`; no `cache=` means the default, `writeback`). With `none` or `directsync` the Unraid server doesn't cache that disk's reads; with any other it does, and the cache drop before each turn is what clears it. The drop runs before every turn either way.
- Write in the run record the filesystem of the Unraid pool that holds the VM's data disk (the Unraid UI, **Main**, the pool's file system). If it's `zfs`, the pool's ARC keeps a read cache that `drop_caches` doesn't clear: tell the runner before the RC day; the runner decides how the turns stay cold.

## 4. The comparison folder and the client

### 4.1 The folder

```bash
REPO=<this repository's clone, at the commit the runner names>
CMP=<a new folder on the host's data disk, the same disk as §6's work folder>
install -d -m 0700 "$CMP" "$CMP/private" "$CMP/results" "$CMP/secret"
install -d -m 0700 -o 65532 -g 65532 "$CMP/secret/reader" "$CMP/lodestar-data"   # Lodestar's user (the image's default PUID)
install -d -m 0700 "$CMP/secret/bitmagnet"
( umask 077; head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$CMP/secret/lodestar_pw" )
```

- `lodestar-data/` is Lodestar's `/data`: on the data disk beside bitmagnet's cluster, not in Docker's own storage.
- `private/` holds what never leaves the host: the query file, import and vacuum outputs, the checker's JSON.
- `results/` holds what you send the runner: aggregates only.
- `secret/` holds the passwords. They're files, never on a command line.
- **In every new shell,** set `REPO`, `CMP` (above), `W` and `DATA` (§6), `LI` (§5.1) and `BI` (§5.2) again, and `set -o pipefail`. Keep them only on this host.

### 4.2 The client

Take it from this sheet, as checked in, and check its SHA-256:

```bash
awk '/^```python cmp\.py$/{f=1;next} f&&/^```$/{exit} f' \
  "$REPO/docs/soak/runsheets/vs-bitmagnet-runsheet.md" > "$CMP/cmp.py"
sha256sum "$CMP/cmp.py"
```

The hash must be `c034877a4ec544a58c78f10834865d2b359349c5646d5d6a2054d97c8e6f2cbe`. If it isn't, stop and tell the runner. Write it in the run record. Lodestar 0.6.1 and later need this client; it works with older versions too.

### 4.3 What the client writes

- `queries`: the private query file (mode 600, never overwritten), and one line of counts and its SHA-256.
- `setup`, `ready`, `probe`: a word, or one line of counts, a version or one search's figures.
- `measure`: one JSON file per turn (never overwritten), holding each phase's count, errors by fixed label, latency percentiles, CPU and the partial answers; and for each query class, its percentiles, the share of answered queries with any hit (`share_with_hits`), the median total (`median_total`) and each query's time, sorted (`lat_ms`, numbers only, for `compare`); and the turn's memory, whose `sum_of_cgroup_peaks_since_start` adds each cgroup's own peak since its start (not the peak of the sum). No query, name or hash. If a cgroup can't be read mid-turn (the system stopped), it writes what it has with `stopped` and ends with a `STOP:` line.
- `compare`: reads the turns' files and applies §12's comparability rule; writes one JSON file and prints one line per set.

Run it on the VM, inside a system's network namespace, as the commands below do (`nsenter -t <pid> -n`). Both servers listen only on their own loopback, and the client reads the cgroup files from the VM. `queries` and `compare` need no namespace.

## 5. Pin both versions

### 5.1 Lodestar: the RC

The runner gives you the image tag and the source commit (RC day). Pull the image by its tag **once**, check which commit it was built from, and read its digest:

```bash
docker pull <image>:<tag>
docker inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' <image>:<tag>
docker inspect --format '{{index .RepoDigests 0}}' <image>:<tag>
```

The first `inspect` must print the source commit the runner gave you. If it doesn't, **stop**, and tell the runner what it printed. Otherwise:

```bash
LI=<the second line: <image>@sha256:<64 hex>>
```

From then on everything runs by `$LI`, never the tag. Write it in the run record.

### 5.2 bitmagnet: the release

**Which release:** the one the runner names in the run entry. Unless it says otherwise, it's **v0.10.1**, the release both crawl comparators pinned (`docs/decisions/2026-11-08-cr-ab-comp-1-accepted.md`), so both halves of the gate compare the same bitmagnet. The runner may name a newer stable release (no `-rc`, `-beta` or `-alpha`) for both halves instead. Never `latest`. To see what exists:

```bash
git ls-remote --tags --refs https://github.com/bitmagnet-io/bitmagnet | awk -F/ '{print $3}' | sort -V | tail -10
```

Then pull that tag once and record its digest. If the pull answers `manifest unknown`, try the tag without its leading `v`, and write down which spelling worked:

```bash
BT=<the tag the runner names>
docker pull "ghcr.io/bitmagnet-io/bitmagnet:$BT"
docker inspect --format '{{index .RepoDigests 0}}' "ghcr.io/bitmagnet-io/bitmagnet:$BT"
BI=<that line: ghcr.io/bitmagnet-io/bitmagnet@sha256:<64 hex>>
```

From then on bitmagnet runs by `$BI`, never the tag. Write the tag and the digest in the run record; if the runner has the comparators' digest on record, it must be the same. §7.3 also records the version the server itself reports.

**Its newest migration** (for §7.2's schema check):

```bash
git clone --depth 1 --branch "$BT" https://github.com/bitmagnet-io/bitmagnet "$CMP/private/bm-src"
ls "$CMP/private/bm-src/migrations" | sort | tail -1     # the number at the front is the release's schema version
```

## 6. The shared data: input B's copy

Follow the restore runbook, `docs/operations/imports/bitmagnet-restore.md`, for **input B** (the data directory), with its Unraid (bash) commands, run on the VM. The copy this makes is this run's own: §7.1 changes who owns its tables, and nothing here touches input B's originals or testerbox's standing copy (`bitmagnet-restore` there, and its volumes):

1. **First check that its names are free here:** `docker ps -a --format '{{.Names}}' | grep -x bitmagnet-restore` and `docker volume ls --format '{{.Name}}' | grep -E '^bitmagnet-(socket|secrets)$'` both print nothing. If either prints a name, stop and tell the runner: something else uses them.
2. Runbook steps 0 to 3: set `O` to input B's originals (`<originals>`, from the run entry), `W` to a new work folder on the data disk outside `$CMP`, and `REPO` as above. Create the socket and secrets volumes and the passwords. **Size the disk:** before the copy, free space must be at least twice the size of `postgres-data`, plus 150 GiB. That's the runbook's own total (the copy and 60 GiB), plus room for §7.4's compaction and for Lodestar (§8).
3. Runbook step 5 (start PostgreSQL on the copy), step 6 (the importer's read-only role) and step 7 (the checker). Keep `check.json` in `$W/logs` as the runbook says; it's never sent.

Send the runner from the checker only: whether it passed, and the `rows_exact` of `torrents`, `torrent_files` and `torrent_pieces`:

```bash
jq -c '{ok, tables: [.tables[] | {name, rows_exact}]}' "$W/logs/check.json" | tee "$CMP/results/check-before.txt"
```

## 7. Load bitmagnet

### 7.1 Its database role and its logins

bitmagnet runs its own schema migrations at start, so it needs its tables' owner's rights, as it had with input B. **Those tables are usually owned by the bootstrap superuser, `postgres`,** and a role that inherits a superuser's rights isn't bounded: it gets what that role's grants and ownerships allow, such as the large-object and server-file functions, reloading the configuration and owning the database. `SET FALSE` only stops it switching to that role; it still inherits. So in this run's copy, and only there, the tables change owner first:

- **`bitmagnet_owner`**, a new role that can't log in and isn't a superuser, takes over every object in the `public` schema that no extension owns: tables (with their indexes and sequences), views, functions and types. It gets the schema's `USAGE` and `CREATE`, so migrations can add to it, and `EXECUTE` on the schema's functions, because the importer's role script revoked that from everyone.
- **`bitmagnet_server`**, the role bitmagnet logs in as, is a member of `bitmagnet_owner` only, inheriting its rights (`INHERIT TRUE`) without being able to switch to it (`SET FALSE`). It isn't a member of any superuser, of any `pg_` role, or of the database's owner, and the script stops if it would be.
- Grants others hold keep working: PostgreSQL moves a grant from the old owner to the new one, so the importer's read-only role still reads its three tables, and the checker still runs (§7.4).

Its password is a third file in the secrets volume, which only PostgreSQL's user can read:

```bash
docker run --rm --network none -v bitmagnet-secrets:/secrets postgres:16-alpine sh -c \
  'umask 077; [ -e /secrets/server_pw ] || head -c 32 /dev/urandom | od -An -tx1 | tr -d " \n" > /secrets/server_pw
   chown 70:70 /secrets/server_pw; chmod 600 /secrets/server_pw; wc -c < /secrets/server_pw'   # 64
docker exec -i -u postgres bitmagnet-restore psql -X -d bitmagnet <<'SQL'
\set ON_ERROR_STOP on
SET log_min_error_statement = panic;
SET log_statement = 'none';
\set pw `cat /run/secrets/server_pw`
SELECT NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'bitmagnet_owner') AS owner_new \gset
\if :owner_new
  CREATE ROLE bitmagnet_owner NOLOGIN;
\endif
ALTER ROLE bitmagnet_owner NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS NOLOGIN;
BEGIN;
DO $$
DECLARE o record;
BEGIN
  FOR o IN
    SELECT format('ALTER %s %s OWNER TO bitmagnet_owner',
             CASE c.relkind WHEN 'v' THEN 'VIEW' WHEN 'm' THEN 'MATERIALIZED VIEW'
               WHEN 'S' THEN 'SEQUENCE' WHEN 'f' THEN 'FOREIGN TABLE' ELSE 'TABLE' END,
             c.oid::regclass) AS stmt
      FROM pg_class c
     WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
       AND c.relowner <> 'bitmagnet_owner'::regrole
       AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid
             AND (d.deptype = 'e' OR (c.relkind = 'S' AND d.deptype IN ('a', 'i'))))  -- a column's sequence moves with its table
    UNION ALL
    SELECT format('ALTER %s %s OWNER TO bitmagnet_owner',
             CASE p.prokind WHEN 'a' THEN 'AGGREGATE' WHEN 'p' THEN 'PROCEDURE' ELSE 'FUNCTION' END,
             p.oid::regprocedure)
      FROM pg_proc p
     WHERE p.pronamespace = 'public'::regnamespace AND p.proowner <> 'bitmagnet_owner'::regrole
       AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e')
    UNION ALL
    SELECT format('ALTER %s %s OWNER TO bitmagnet_owner',
             CASE t.typtype WHEN 'd' THEN 'DOMAIN' ELSE 'TYPE' END, t.oid::regtype)
      FROM pg_type t
     WHERE t.typnamespace = 'public'::regnamespace AND t.typowner <> 'bitmagnet_owner'::regrole
       AND t.typtype IN ('e', 'd', 'r', 'c')
       AND (t.typrelid = 0 OR (SELECT relkind FROM pg_class WHERE oid = t.typrelid) = 'c')  -- a table's row type moves with it
       AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_type'::regclass AND d.objid = t.oid AND d.deptype = 'e')
  LOOP
    EXECUTE o.stmt;
  END LOOP;
END $$;
GRANT USAGE, CREATE ON SCHEMA public TO bitmagnet_owner;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO bitmagnet_owner;
COMMIT;
SELECT NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'bitmagnet_server') AS role_new \gset
\if :role_new
  CREATE ROLE bitmagnet_server LOGIN;
\endif
ALTER ROLE bitmagnet_server NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS
  INHERIT LOGIN PASSWORD :'pw';
\unset pw
SELECT format('REVOKE %I FROM bitmagnet_server', r.rolname)
  FROM pg_auth_members m JOIN pg_roles r ON r.oid = m.roleid
  WHERE m.member = 'bitmagnet_server'::regrole AND r.rolname <> 'bitmagnet_owner' \gexec
GRANT bitmagnet_owner TO bitmagnet_server WITH INHERIT TRUE, SET FALSE;
GRANT CONNECT, TEMPORARY ON DATABASE bitmagnet TO bitmagnet_server;
SELECT coalesce(string_agg(r.rolname, ',' ORDER BY r.rolname), '') = 'bitmagnet_owner' AS member_ok
  FROM pg_roles r
  WHERE r.rolname <> 'bitmagnet_server' AND pg_has_role('bitmagnet_server', r.oid, 'MEMBER') \gset
SELECT (SELECT count(*) FROM pg_class c
         WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
           AND c.relowner <> 'bitmagnet_owner'::regrole
           AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'e'))
     + (SELECT count(*) FROM pg_proc p
         WHERE p.pronamespace = 'public'::regnamespace AND p.proowner <> 'bitmagnet_owner'::regrole
           AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e'))
     = 0 AS moved_ok \gset
\if :member_ok
\else
  \echo 'STOP: bitmagnet_server is a member of a role other than bitmagnet_owner'
  \quit
\endif
\if :moved_ok
\else
  \echo 'STOP: something in the public schema is still owned by another role'
  \quit
\endif
\echo 'bitmagnet_server is ready'
SQL
```

It ends with `bitmagnet_server is ready`. A `STOP:` line or any error: stop and tell the runner the line; don't grant anything more. Then let it log in over the socket, beside the importer's role, and nothing else:

```bash
docker exec -i -u postgres bitmagnet-restore sh -c 'cat > "$PGDATA/pg_hba.conf"' <<'EOF'
# Lodestar vs-bitmagnet run sheet: Unix-socket logins only.
local   bitmagnet   bitmagnet_reader   scram-sha-256
local   bitmagnet   bitmagnet_server   scram-sha-256
local   all         postgres           peer
EOF
docker exec -u postgres bitmagnet-restore psql -X -c "SELECT pg_reload_conf()"
```

The server's own settings file: TMDB off and the password, readable only by root (bitmagnet's container runs as root):

```bash
docker run --rm --network none -v bitmagnet-secrets:/s:ro -v "$CMP/secret/bitmagnet:/o" postgres:16-alpine sh -c \
  'umask 077; printf "postgres:\n  password: \"%s\"\ntmdb:\n  enabled: false\n" "$(cat /s/server_pw)" > /o/bitmagnet.yml'
```

### 7.2 The schema check

```bash
docker exec -u postgres bitmagnet-restore psql -X -At -d bitmagnet \
  -c "SELECT max(version_id) FROM goose_db_version WHERE is_applied"
```

Compare it with the release's number from §5.2:
- **The same:** bitmagnet migrates nothing.
- **The release's is higher:** bitmagnet migrates the copy at its first start (§7.3), before anything is measured. Write both numbers in the run record.
- **The release's is lower:** stop and tell the runner. bitmagnet can't run on a newer schema than its own.

### 7.3 First start

```bash
docker create --name cmp-bitmagnet --network none \
  -e POSTGRES_HOST=/var/run/postgresql -e POSTGRES_NAME=bitmagnet -e POSTGRES_USER=bitmagnet_server \
  -e EXTRA_CONFIG_FILES=/run/cmp/bitmagnet.yml \
  -v bitmagnet-socket:/var/run/postgresql:ro -v "$CMP/secret/bitmagnet:/run/cmp:ro" \
  "$BI" worker run --keys=http_server
docker start cmp-bitmagnet
B=$(docker inspect -f '{{.State.Pid}}' cmp-bitmagnet)
nsenter -t "$B" -n python3 -I "$CMP/cmp.py" ready --system bitmagnet --deadline 14400 | tee "$CMP/results/bitmagnet-ready.txt"
```

- It prints the version the server reports and how long it took to answer. A migration (§7.2) can take hours on a copy this size: the deadline is 4 h. If it stops at the deadline, read `docker logs cmp-bitmagnet` here (never send it) and tell the runner what the last lines say, without names or paths.
- If the container has exited (`docker ps -a`), read its log the same way: usually the login (§7.1) or the settings file. If a migration failed on a permission (it needs more than its tables' owner may do, such as a new extension), stop and tell the runner. Never give `bitmagnet_server` or `bitmagnet_owner` more rights to get past it.

Then one search for a fixed word (`linux`, not from the data), to check that the API answers in the shape the client expects:

```bash
nsenter -t "$B" -n python3 -I "$CMP/cmp.py" probe --system bitmagnet     # bitmagnet answers: …
docker stop -t 120 cmp-bitmagnet
```

`STOP: the probe failed: graphql_error` (or `bad_shape`) means the release's GraphQL differs from what the client sends: stop and tell the runner the label.

### 7.4 Compaction, then the checker again

Both systems are measured after their own compaction, so neither carries space a fresh database wouldn't (§1). For bitmagnet that's PostgreSQL's `VACUUM (FULL, ANALYZE)`, which rewrites each table and its indexes. It needs free space for the largest one:

```bash
docker exec -u postgres bitmagnet-restore psql -X -At -d bitmagnet \
  -c "SELECT pg_size_pretty(max(pg_total_relation_size(oid))) FROM pg_class WHERE relkind = 'r'"
df -h "$W"                       # at least that, plus the runbook's 50 GiB reserve
docker exec -u postgres bitmagnet-restore psql -X -v ON_ERROR_STOP=1 -d bitmagnet -c "VACUUM (FULL, ANALYZE)"
docker exec -u postgres bitmagnet-restore psql -X -v ON_ERROR_STOP=1 -c "CHECKPOINT"
```

It can take hours. Then run the runbook's step 7 checker again, with the same command but `> "$W/logs/check-after.json"`, and compare:

```bash
f='[.ok, [.tables[] | select(.name | test("^torrent(s|_files|_pieces)$")) | {name, rows_exact}], .samples]'
diff <(jq -S "$f" "$W/logs/check.json") <(jq -S "$f" "$W/logs/check-after.json") && echo "the copy is unchanged"
```

It must print `the copy is unchanged`. Anything else: stop and tell the runner. The importer's three tables then hold what they held before bitmagnet first ran, so both systems load the same torrents.

**The copy stays as it is until teardown.** Leave `bitmagnet-restore` running for the query set (§9) and Lodestar's import (§8), or stop it with `docker stop -t 120 bitmagnet-restore` until then.

## 8. Load Lodestar (RC day)

The server must be stopped for the import; the container is created once and reused by every turn.

```bash
docker create --name cmp-lodestar --network none \
  -e LODESTAR_DHT_ENABLED=false -e LODESTAR_SCRAPE_ENABLED=false \
  -v "$CMP/lodestar-data:/data" "$LI"
```

1. **Claim it.** Start it, give the client the setup token from its log (the pipe keeps the token off your screen), and stop it:

   ```bash
   docker start cmp-lodestar
   L=$(docker inspect -f '{{.State.Pid}}' cmp-lodestar)
   timeout 120 sh -c 'until docker logs cmp-lodestar 2>&1 | grep -q "setup token"; do sleep 1; done'
   docker logs cmp-lodestar 2>&1 | grep -o 'setup token [0-9A-F-]\{19\}' | tail -1 | cut -d' ' -f3 \
     | nsenter -t "$L" -n python3 -I "$CMP/cmp.py" setup --password-file "$CMP/secret/lodestar_pw"   # claimed
   docker stop -t 120 cmp-lodestar
   ```

2. **The importer's password, for Lodestar's user only:**

   ```bash
   docker run --rm --network none -v bitmagnet-secrets:/s:ro -v "$CMP/secret/reader:/o" postgres:16-alpine sh -c \
     'cp /s/reader_pw /o/reader_pw && chown 65532:65532 /o/reader_pw && chmod 600 /o/reader_pw'
   ```

3. **Inspect, then import all of it.** Start bitmagnet's PostgreSQL first if it's stopped (`docker start` on a running container changes nothing):

   ```bash
   docker start bitmagnet-restore
   timeout 600 sh -c 'until docker exec -u postgres bitmagnet-restore pg_isready -q -d bitmagnet; do sleep 2; done' && echo "postgres up"
   IMP="docker run --rm --network none -v $CMP/lodestar-data:/data -v bitmagnet-socket:/pgsock:ro -v $CMP/secret/reader:/run/cmp:ro $LI import"
   SRC="--source bitmagnet --host /pgsock --password-file /run/cmp/reader_pw --allow-plaintext-loopback"
   $IMP inspect $SRC --json > "$CMP/private/inspect.json"; echo "inspect exit $?"     # 0
   date -u +%FT%TZ
   $IMP start $SRC --json > "$CMP/private/import.json"; echo "import exit $?"         # 0
   date -u +%FT%TZ
   jq -c '{ended, refusal, counters}' "$CMP/private/import.json" | tee "$CMP/results/lodestar-import.txt"
   rm "$CMP/secret/reader/reader_pw"
   ```

   No `--limit`: Lodestar imports every torrent in the copy. Write both times in the run record. `ended` must be `"done"`. A non-zero exit or any other `ended`: stop and tell the runner, with the exit, `ended` and `refusal` only.

4. **Drain to searchable.** The first start indexes what the import stored. The client waits until searchable equals stored and the index lag is 0 (deadline 4 h):

   ```bash
   docker start cmp-lodestar
   L=$(docker inspect -f '{{.State.Pid}}' cmp-lodestar)
   nsenter -t "$L" -n python3 -I "$CMP/cmp.py" ready --system lodestar --password-file "$CMP/secret/lodestar_pw" \
     --deadline 14400 | tee "$CMP/results/lodestar-ready.txt"
   docker stop -t 120 cmp-lodestar
   ```

5. **Compaction:** Lodestar's own, with the server stopped. It prints the store's size before and after:

   ```bash
   docker run --rm --network none -v "$CMP/lodestar-data:/data" "$LI" vacuum > "$CMP/private/vacuum.txt"; echo "vacuum exit $?"
   ```

## 9. The query set (once)

Made once, from about 2 % of input B's torrent names, with a fixed seed. The sample is chosen by a hash of each torrent's info hash (its MD5 below a fixed bound), not by where rows sit on disk, so the same torrents give the same sample and the same file after any restore or compaction; the client counts words regardless of row order. Every turn, and the rehearsal's, uses the same file. The names go straight from PostgreSQL into the client and are never written down; the file the client writes holds only the queries.

```bash
docker start bitmagnet-restore
timeout 600 sh -c 'until docker exec -u postgres bitmagnet-restore pg_isready -q -d bitmagnet; do sleep 2; done' && echo "postgres up"
docker exec -u postgres bitmagnet-restore psql -X -At -v ON_ERROR_STOP=1 -d bitmagnet \
  -c "SELECT name FROM torrents WHERE md5(info_hash) COLLATE \"C\" < '051eb852'" \
  | python3 -I "$CMP/cmp.py" queries --seed 20261221 --out "$CMP/private/queries.json" \
  | tee "$CMP/results/queries.txt"
```

- The line lists how many names were read, each part's queries by class, and the file's SHA-256. Write the SHA-256 in the run record. Each turn's JSON repeats it. Made again from the same copy, it gives the same SHA-256.
- **The words:** ASCII letters and digits only, at least 3 characters with at least one letter. Common English words and anything that looks like a hash are left out. Counted once per name.
- **The classes:**
  - `mid`, one word that 4 to 100 sampled names share;
  - `rare`, one word in at most 3;
  - `two_words`, one of the 40 most frequent words with a `mid` word;
  - `common_pair`, two of the 200 most frequent;
  - `common`, one of the 40 most frequent on its own. Each of them is asked once in the whole file, so no turn repeats a query.
- **It stops** (`STOP: too few distinct words`) if the sample is too small to draw from. Tell the runner.
- **The file never leaves the host** (mode 600, in `private/`). It's deleted at teardown.

## 10. Disk and counts (RC day, before the turns)

Both systems compacted (§7.4, §8 step 5), Lodestar and bitmagnet's server stopped. First the counts, with bitmagnet's PostgreSQL (`bitmagnet-restore`) running:

```bash
docker start bitmagnet-restore
timeout 600 sh -c 'until docker exec -u postgres bitmagnet-restore pg_isready -q -d bitmagnet; do sleep 2; done' && echo "postgres up"
docker exec -u postgres bitmagnet-restore psql -X -At -v ON_ERROR_STOP=1 -d bitmagnet \
  -c "SELECT 'bitmagnet_torrents ' || count(*) FROM torrents" \
  -c "SELECT 'bitmagnet_searchable ' || count(DISTINCT info_hash) FROM torrent_contents" \
  -c "SELECT 'bitmagnet_database_bytes ' || pg_database_size('bitmagnet')" | tee "$CMP/results/disk.txt"
docker stop -t 120 bitmagnet-restore
```

Then the sizes, with everything stopped (`docker ps` lists neither system):

```bash
echo "lodestar_data_bytes $(du -sB1 "$CMP/lodestar-data" | cut -f1)" | tee -a "$CMP/results/disk.txt"
echo "bitmagnet_cluster_bytes $(du -sB1 "$DATA" | cut -f1)" | tee -a "$CMP/results/disk.txt"
echo "bitmagnet_pg_wal_bytes $(du -sB1 "$DATA/pg_wal" | cut -f1)" | tee -a "$CMP/results/disk.txt"
```

- `$DATA` is the runbook's cluster folder (its step 1). Both folders are on the same disk (§4.1), so the two sizes count space the same way.
- **Bytes per torrent** (the runner works them out), each system's whole folder over the torrents it **stores**: Lodestar's `lodestar_data_bytes` over `stored` from `lodestar-ready.txt`; bitmagnet's `bitmagnet_cluster_bytes` over `bitmagnet_torrents`. `pg_wal` is inside the cluster's figure and also reported on its own (`bitmagnet_pg_wal_bytes`), so the runner sees how much of it is write-ahead log. `searchable` and `bitmagnet_searchable` (the torrents bitmagnet's classifier has processed) are reported beside them.

## 11. The four turns (RC day)

Straight after §10, in this order: **1 Lodestar, 2 bitmagnet, 3 bitmagnet, 4 Lodestar.** Do nothing else on the VM or the Unraid server meanwhile. Each turn starts its system from cold: a fresh process, after every container of both systems is stopped and both page caches are dropped, the VM's and then the Unraid server's (§3).

**Every turn starts the same way.** On the VM, stop everything and drop its cache:

```bash
docker stop -t 120 cmp-lodestar cmp-bitmagnet bitmagnet-restore
sync; echo 3 > /proc/sys/vm/drop_caches
```

Then **on the Unraid server**, after the VM's `sync`, so nothing the VM wrote is still on its way:

```bash
sync; echo 3 > /proc/sys/vm/drop_caches; date -u +%FT%TZ
```

Write that time in the run record as the turn's Unraid cache drop. Then, on the VM, the turn's own block.

**A Lodestar turn** (`N` is 1 or 4), on the VM:

```bash
N=<1 or 4>
date -u +%FT%TZ
docker start cmp-lodestar
L=$(docker inspect -f '{{.State.Pid}}' cmp-lodestar)
CG=/sys/fs/cgroup$(cut -d: -f3 /proc/$L/cgroup)
nsenter -t "$L" -n python3 -I "$CMP/cmp.py" measure --system lodestar --turn "$N" \
  --queries "$CMP/private/queries.json" --cgroup "$CG" --password-file "$CMP/secret/lodestar_pw" \
  --out "$CMP/results/turn$N-lodestar.json"
date -u +%FT%TZ
docker stop -t 120 cmp-lodestar
```

**A bitmagnet turn** (`N` is 2 or 3), on the VM. PostgreSQL first; bitmagnet only once it accepts connections:

```bash
N=<2 or 3>
date -u +%FT%TZ
docker start bitmagnet-restore
timeout 600 sh -c 'until docker exec -u postgres bitmagnet-restore pg_isready -q -d bitmagnet; do sleep 2; done' && echo "postgres up"
docker start cmp-bitmagnet
B=$(docker inspect -f '{{.State.Pid}}' cmp-bitmagnet); P=$(docker inspect -f '{{.State.Pid}}' bitmagnet-restore)
nsenter -t "$B" -n python3 -I "$CMP/cmp.py" measure --system bitmagnet --turn "$N" \
  --queries "$CMP/private/queries.json" \
  --cgroup "/sys/fs/cgroup$(cut -d: -f3 /proc/$B/cgroup)" --cgroup "/sys/fs/cgroup$(cut -d: -f3 /proc/$P/cgroup)" \
  --out "$CMP/results/turn$N-bitmagnet.json"
date -u +%FT%TZ
docker stop -t 120 cmp-bitmagnet bitmagnet-restore
```

**What a turn does** (the client, `measure`):
1. waits until the system answers (Lodestar: searchable equals stored, lag 0; 30 min at most), and logs in to Lodestar;
2. starts sampling memory and CPU every second;
3. sends the warm-up's first query alone and keeps its time as the cold first search. (Before it, Lodestar has answered the client's login and stats reads, and bitmagnet one version query, so the two cold figures are reported, not compared);
4. sends the rest of the warm-up, one at a time (not counted);
5. sends the 1-client set, one at a time;
6. sends the 4-client set from 4 clients at once;
7. writes the turn's JSON and prints one line: both p95s, the errors and the resident peak.

If a cgroup vanishes mid-turn (a container stopped), the sampler can't read it: the client writes what it has, marked `stopped`, and ends with `STOP: a cgroup could no longer be read`. That's a stop (§14).

- **Limits:** 30 min for the warm-up and 60 min for each measured set; each request has 60 s. A set that runs out of time is written with `complete: false`, and the queries it didn't send count as errors (`not_sent`). That isn't a stop: a system too slow to finish loses on latency, it doesn't void the day.
- **Partial answers** are counted too (`answers_partial`): Lodestar's `total_approx` or `stopped`, bitmagnet's `totalCountIsEstimate`. They're shown beside latency for the runner.
- **An error** (a refused, timed-out or malformed answer) is counted by label and ranks above every time in the percentiles, so it can only make its system look worse. A percentile that lands on one reads `"error"`.
- **Write each turn's start and end times** in the run record.

After turn 4, on the VM, apply §12's rule to the four files:

```bash
python3 -I "$CMP/cmp.py" compare "$CMP"/results/turn1-lodestar.json "$CMP"/results/turn2-bitmagnet.json \
  "$CMP"/results/turn3-bitmagnet.json "$CMP"/results/turn4-lodestar.json --out "$CMP/results/compare.json"
```

## 12. What to send the runner, and how it reads it

**Send:** the run record (§16), and everything in `$CMP/results/`:
- `check-before.txt`;
- `bitmagnet-ready.txt`, `lodestar-ready.txt`, `lodestar-import.txt`;
- `queries.txt`;
- `disk.txt`;
- `turn1-lodestar.json`, `turn2-bitmagnet.json`, `turn3-bitmagnet.json`, `turn4-lodestar.json`;
- `compare.json`.

They hold counts, times, sizes, versions and hashes of files, and nothing from the data. Keep `private/` and `secret/` on the host. **Don't read a verdict into the numbers.** The verdict is the runner's, in the gate's own PR (`docs/gates/v1/vs-bitmagnet/`).

**How the runner reads it.** The rule is fixed here, before the run; `compare` applies it, and the runner checks it in the gate's PR. A change to it is made in a PR before the RC day, never after the RC's numbers exist.
- **Valid:** all four turns ran in order on one day with no stop, both page caches were dropped before each (§11), and the query SHA-256 is the same in all four. A set that isn't `complete` still counts, with its `not_sent` as errors.
- **Comparable classes** (`compare`'s `classes`): for each measured set and query class, each system's `share_with_hits` is pooled over its two turns. **A class counts toward latency only if the two systems' shares are within 10 percentage points** (`max_share_gap` 0.10). A class one system answered nothing for (all errors) still counts, so errors can only count against that system. Each class's `median_total` for each turn is shown beside it. If fewer than 3 of the 5 classes count in a set (`enough_classes: false`), that set's latency row isn't decided by this sheet: the runner takes it to the owner.
- **Latency:** for the 1-client set and the 4-client set alike, p95 over the comparable classes' queries: Lodestar's p95 in its worse turn (1 or 4) against bitmagnet's p95 in its better turn (2 or 3) (`p95_ms`). p50 and p99 are read the same way and reported, and each turn's p95 over all classes is reported beside them.
- **Memory:** the resident peak (summed PSS, §1): Lodestar's higher turn against bitmagnet's (server plus PostgreSQL) lower turn (`memory_peak_pss`). Held memory is read the same way and reported, not gated (`memory_peak_held`).
- **Storage:** bytes per stored torrent, as §10 says.
- Holding Lodestar's worse turn against bitmagnet's better one means drift on the day can only work against Lodestar.

## 13. Rehearsal (before the RC; recommended)

A rehearsal runs §8 and two turns on a build of `main` the runner names (by digest, as §5.1). It checks every command, the API shapes, the timings and **whether the two systems match alike** (§12's comparable classes) before the RC day. **Nothing from it is a result:** its latency and memory are never sent as evidence, and its Lodestar volume is deleted afterwards.

1. §8 with the rehearsal image as `$LI`. Import all of it, as on the RC day: the class check needs both systems to hold the same torrents. Expect `ended` to be `"done"`.
2. One Lodestar turn and one bitmagnet turn (§11, both cache drops included), with `--out "$CMP/private/rehearsal-<system>.json"`.
3. Compare them:

   ```bash
   python3 -I "$CMP/cmp.py" compare "$CMP/private/rehearsal-lodestar.json" "$CMP/private/rehearsal-bitmagnet.json" \
     --out "$CMP/private/rehearsal-compare.json"
   jq -c '.sets | map_values({comparable_classes, enough_classes, classes: (.classes | map_values({gap, comparable, l: .lodestar, b: .bitmagnet}))})' \
     "$CMP/private/rehearsal-compare.json" | tee "$CMP/results/rehearsal-classes.txt"
   ```

4. Send the runner whether each step worked, at which step and with which message label anything stopped, and `rehearsal-classes.txt`: each class's shares with hits, median totals and whether it's comparable. If a class isn't comparable, or a set has too few, the runner decides before the RC day, in a PR, whether the rule or the classes change.
5. Clear Lodestar's side for the RC: `docker rm cmp-lodestar && rm -rf "${CMP:?}/lodestar-data"`, then make the folder again as §4.1 does. bitmagnet's side, the copy and the query file stay.

## 14. Stop rules and failures

Any of these is a stop: a non-zero exit, a `STOP:` line from the client, a checker that fails or changes (§7.4), a step past its deadline, or free space under the runbook's 50 GiB reserve on the data disk (`df -h "$W" "$CMP"`). **On a stop,** don't retry and don't change a permission. Stop both systems (`docker stop -t 120 cmp-lodestar cmp-bitmagnet bitmagnet-restore`), restore the host (§3), and tell the runner the step, the exit code or the `STOP:` line, and the time.

| What happened | What you do |
|---|---|
| A turn stopped (a non-zero exit or a `STOP:` line; a set that's `complete: false` isn't one) | The day's turns are void. Tell the runner. A repeat runs all four turns again, on another day, in the same order, with `-r2` added to each `--out` name. Never repeat one turn alone |
| A parity check, mover run, backup or any other heavy job ran during a turn | As above: the turns are void. Note what ran and when |
| The host rebooted or lost power | Stop. Restore (§3). The turns are void. If it was during §7.4's compaction, the copy may be damaged: tell the runner before anything else |
| The client's hash differs (§4.2) | Stop before any step that uses it |
| bitmagnet won't start or won't answer (§7.3) | Stop. Tell the runner the last log lines' meaning, never the lines |
| A turn started without both cache drops (§11), or the Unraid drop's time isn't recorded | The day's turns are void, as for a stopped turn |
| `compare` prints `STOP:` | Tell the runner the line; send the four turn files as they are |

## 15. Teardown

Only once the runner confirms it has everything (§12):

1. The copy and its volumes, by the runbook's step 8 (it also checks the originals are unchanged).
2. Both systems' containers and Lodestar's volume:

   ```bash
   docker rm cmp-bitmagnet cmp-lodestar
   ```

3. The comparison folder, with Lodestar's data, the query file and the passwords: `rm -rf "${CMP:?}"`.
4. The images may stay. Restore the host (§3) if you haven't.

## 16. Run record

| Item | Value |
|---|---|
| VM's `nproc`, CPU model, `MemTotal` | |
| VM disks' `cache=` modes; the data disk's Unraid pool file system (§3) | |
| Pause time, restore due, restore done (UTC) | |
| This repository's commit; `cmp.py` SHA-256 | |
| Lodestar: image tag, source commit, digest (`$LI`) | |
| bitmagnet: release tag, digest (`$BI`), version it reports | |
| Schema version: the copy's, the release's (§7.2) | |
| Checker before and after: passed, unchanged (UTC) | |
| Compaction: bitmagnet's start and end, Lodestar's (UTC) | |
| Import start and end (UTC) | |
| Query file SHA-256 | |
| Turns 1 to 4: Unraid cache drop, start and end (UTC) | |
| Stops, notes, anything that ran on the host | |
| Results sent (UTC) | |

## The client: `cmp.py`

§4.2 takes it from here. Change it only in a PR that also updates the SHA-256 in §4.2.

```python cmp.py
"""The client for the side-by-side comparison with bitmagnet
(docs/soak/runsheets/vs-bitmagnet-runsheet.md). Standard library only.

  queries  names on stdin -> the private query file; prints counts and its SHA-256
  setup    claims a fresh Lodestar: the setup token on stdin, the password from a file
  ready    waits until the system answers searches; prints its counts
  probe    one search for a fixed word, to check the answer's shape
  measure  one turn: a cold query, the warm-up, 1 client, then 4 clients
  compare  reads the turns' files: the comparability rule and the verdict's figures

Run `setup`, `ready` and `measure` inside the system's network namespace
(nsenter -n): both servers listen only on their own loopback. Output holds
numbers and fixed labels only, never a query, a name or a hash.
"""
import argparse
import hashlib
import http.client
import json
import math
import os
import random
import re
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor

URL = {"lodestar": "http://127.0.0.1:8090", "bitmagnet": "http://127.0.0.1:3333"}
PAGE = 50          # results per page, both systems
TIMEOUT = 60       # seconds per request
SETS = {"warm": 500, "m1": 1000, "m4": 2000}
PHASES = (("warm", 1, 1800), ("m1", 1, 3600), ("m4", 4, 3600))  # set, clients, deadline s
STOP = set("the and for with from this that are was not you all www com net org http https "
           "html part disc complete edition version".split())
GQL = ("query($q: String!) { torrentContent { search(input: {queryString: $q, limit: %d, "
       "totalCount: true, orderBy: [{field: relevance, descending: true}]}) { totalCount "
       "totalCountIsEstimate "
       "items { infoHash title seeders leechers publishedAt torrent { name size filesCount } } "
       "} } }" % PAGE)
CLASSES = ("mid", "two_words", "rare", "common_pair", "common")
COMMON = 40       # the most frequent words, each also asked alone once
PAIRS = 200       # pairs of words are drawn from this many of the most frequent
MEM = ("anon", "shmem", "file", "file_mapped", "inactive_file")
GAP = 0.10        # a class counts only if both systems' shares with hits are within 10 points
MIN_CLASSES = 3   # fewer comparable classes in a set: that set's latency row goes to the owner
REFUSED = ("http_401", "http_403")
now = time.perf_counter
# Straight to loopback, whatever proxy the shell's environment names.
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class Failed(Exception):
    """A request that didn't give a usable answer; `kind` is a fixed label."""

    def __init__(self, kind):
        super().__init__(kind)
        self.kind = kind


def fetch(req):
    """Sends a request and reads the whole body; returns (seconds, body)."""
    t = now()
    try:
        with OPENER.open(req, timeout=TIMEOUT) as r:
            body = r.read()
    except urllib.error.HTTPError as e:
        raise Failed("http_%d" % e.code) from None
    except urllib.error.URLError as e:
        raise Failed("timeout" if isinstance(e.reason, TimeoutError) else "unreachable") from None
    except TimeoutError:
        raise Failed("timeout") from None
    except OSError:
        raise Failed("connection") from None
    except http.client.HTTPException:
        raise Failed("bad_http") from None
    return now() - t, body


def parse(body):
    try:
        return json.loads(body)
    except ValueError:
        raise Failed("bad_json") from None


class Lodestar:
    def __init__(self):
        self.cookie = None
        # From 0.6.1, signing in also answers with a value to send in a header. An older
        # server gives none, and ignores the header.
        self.page = "none"

    def req(self, path, body=None):
        h = {"Origin": URL["lodestar"], "Accept": "application/json",
             "X-Lodestar-Page": self.page}
        data = None
        if body is not None:
            h["Content-Type"] = "application/json"
            data = json.dumps(body).encode()
        if self.cookie:
            h["Cookie"] = self.cookie
        return urllib.request.Request(URL["lodestar"] + path, data=data, headers=h)

    def get(self, path):
        return parse(fetch(self.req(path))[1])

    def post_session(self, path, body):
        try:
            with OPENER.open(self.req(path, body), timeout=TIMEOUT) as r:
                cookie = r.headers.get("Set-Cookie")
                page = parse(r.read()).get("page_value")
        except urllib.error.HTTPError as e:
            raise Failed("http_%d" % e.code) from None
        if not cookie:
            raise SystemExit("STOP: %s answered without a session" % path)
        self.cookie = cookie.split(";")[0]
        self.page = page or "none"

    def setup(self, token, password):
        end = now() + 120
        while True:
            try:
                fetch(self.req("/healthz"))
                break
            except Failed:
                if now() > end:
                    raise SystemExit("STOP: no /healthz within 120 s") from None
                time.sleep(1)  # pacing between polls
        version = self.get("/api/v1/legal/notice")["version"]
        self.post_session("/api/v1/setup", {"token": token, "password": password,
                                            "notice_version": version})

    def login(self, password):
        version = self.get("/api/v1/legal/notice")["version"]
        self.post_session("/api/v1/login", {"password": password})
        if self.get("/api/v1/auth").get("notice_required"):
            fetch(self.req("/api/v1/legal/accept", {"version": version}))

    def search(self, q):
        path = "/api/v1/search?" + urllib.parse.urlencode({"q": q, "limit": PAGE,
                                                           "sort": "relevance"})
        dt, body = fetch(self.req(path))
        d = parse(body)
        try:
            return dt, len(d["hits"]), d["total"], bool(d["total_approx"] or d.get("stopped"))
        except (KeyError, TypeError):
            raise Failed("bad_shape") from None

    def ready(self, deadline, password):
        end = now() + deadline
        while True:
            try:
                fetch(self.req("/healthz"))
                if self.cookie is None:
                    self.login(password)
                s = self.get("/api/v1/stats")
                if s["stored_torrents"] == s["searchable_torrents"] and s["index_lag_s"] == 0:
                    return {"stored": s["stored_torrents"], "searchable": s["searchable_torrents"]}
            except Failed as e:
                if e.kind in REFUSED:
                    # Waiting can't fix a refused login or read: the password or the claim is wrong.
                    raise SystemExit("STOP: lodestar refused the client (%s)" % e.kind) from None
            except (OSError, KeyError):
                pass
            if now() > end:
                raise SystemExit("STOP: not ready within %d s" % deadline)
            time.sleep(1)  # pacing between polls


class Bitmagnet:
    def gql(self, query, variables):
        data = json.dumps({"query": query, "variables": variables}).encode()
        req = urllib.request.Request(URL["bitmagnet"] + "/graphql", data=data,
                                     headers={"Content-Type": "application/json",
                                              "Accept": "application/json"})
        dt, body = fetch(req)
        d = parse(body)
        if not isinstance(d, dict) or d.get("errors") or not isinstance(d.get("data"), dict):
            raise Failed("graphql_error")
        return dt, d["data"]

    def search(self, q):
        dt, d = self.gql(GQL, {"q": q})
        try:
            s = d["torrentContent"]["search"]
            return dt, len(s["items"]), s["totalCount"], bool(s["totalCountIsEstimate"])
        except (KeyError, TypeError):
            raise Failed("bad_shape") from None

    def ready(self, deadline, _password=None):
        end = now() + deadline
        while True:
            try:
                return {"version": self.gql("{ version }", {})[1]["version"]}
            except (Failed, KeyError, TypeError):
                pass
            if now() > end:
                raise SystemExit("STOP: not ready within %d s" % deadline)
            time.sleep(1)  # pacing between polls


SYSTEMS = {"lodestar": Lodestar, "bitmagnet": Bitmagnet}


def tokens(name):
    out = set()
    for t in re.findall(r"[a-z0-9]+", name.lower()):
        if len(t) < 3 or t in STOP or t.isdigit() or not re.search(r"[a-z]", t):
            continue
        if len(t) >= 16 and re.fullmatch(r"[0-9a-f]+", t):
            continue  # hash-like
        out.add(t)
    return out


def make_queries(lines, seed):
    df = {}
    names = 0
    for raw in lines:
        names += 1
        for t in tokens(raw.decode("utf-8", "replace")):
            df[t] = df.get(t, 0) + 1
    by = sorted(df.items(), key=lambda kv: (-kv[1], kv[0]))
    common = [t for t, _ in by[:COMMON]]
    frequent = [t for t, _ in by[:PAIRS]]
    mid = sorted(t for t, c in by if 4 <= c <= 100)
    rare = sorted(t for t, c in by if c <= 3)
    if len(frequent) < PAIRS or len(mid) < 1000 or len(rare) < 1000:
        raise SystemExit("STOP: too few distinct words (%d frequent, %d mid, %d rare)"
                         % (len(frequent), len(mid), len(rare)))
    rng = random.Random(seed)
    make = (("mid", lambda: rng.choice(mid)),
            ("two_words", lambda: "%s %s" % (rng.choice(common), rng.choice(mid))),
            ("rare", lambda: rng.choice(rare)),
            ("common_pair", lambda: " ".join(sorted(rng.sample(frequent, 2)))))
    singles = common[:]
    rng.shuffle(singles)
    total = sum(SETS.values())
    seen, sets = set(), {}
    for name, n in SETS.items():
        # Each common word alone goes into one set only, so no turn repeats a query.
        share = round(COMMON * n / total)
        out = [["common", singles.pop()] for _ in range(min(share, len(singles)))]
        seen.update(q for _, q in out)
        tries = 0
        while len(out) < n:
            tries += 1
            if tries > 100 * n:
                raise SystemExit("STOP: couldn't draw %d distinct queries for %s" % (n, name))
            cls, draw = make[len(out) % len(make)]
            q = draw()
            if q not in seen:
                seen.add(q)
                out.append([cls, q])
        rng.shuffle(out)
        sets[name] = out
    return names, sets


def cmd_queries(a):
    names, sets = make_queries(sys.stdin.buffer.read().splitlines(), a.seed)
    blob = json.dumps({"schema": 1, "seed": a.seed, "sets": sets}, sort_keys=True).encode()
    fd = os.open(a.out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as f:
        f.write(blob)
    counts = {k: {c: sum(1 for x in v if x[0] == c) for c in CLASSES}
              for k, v in sets.items()}
    print(json.dumps({"names_read": names, "sets": counts,
                      "sha256": hashlib.sha256(blob).hexdigest()}, sort_keys=True))


def read_secret(path):
    with open(path) as f:
        s = f.read().strip()
    if not s:
        raise SystemExit("STOP: %s is empty" % path)
    return s


def cmd_setup(a):
    token = sys.stdin.read().strip()
    if not re.fullmatch(r"[0-9A-F-]{19}", token):
        raise SystemExit("STOP: no setup token on stdin")
    try:
        Lodestar().setup(token, read_secret(a.password_file))
    except Failed as e:
        raise SystemExit("STOP: the claim failed: %s" % e.kind) from None
    print("claimed")


def cmd_ready(a):
    t = now()
    pw = read_secret(a.password_file) if a.password_file else None
    if a.system == "lodestar" and pw is None:
        raise SystemExit("STOP: lodestar needs --password-file")
    out = SYSTEMS[a.system]().ready(a.deadline, pw)
    out.update(system=a.system, ready_s=round(now() - t, 1))
    print(json.dumps(out, sort_keys=True))


PROBE = "linux"  # a fixed word, not from the data


def cmd_probe(a):
    pw = read_secret(a.password_file) if a.password_file else None
    if a.system == "lodestar" and pw is None:
        raise SystemExit("STOP: lodestar needs --password-file")
    system = SYSTEMS[a.system]()
    system.ready(600, pw)
    try:
        dt, n, total, _ = system.search(PROBE)
    except Failed as e:
        raise SystemExit("STOP: the probe failed: %s" % e.kind)
    print("%s answers: %d hits on the page, total %s, %.0f ms" % (a.system, n, total, dt * 1000))


class Sampler(threading.Thread):
    """Sums memory.stat, memory.current and cpu.stat over the system's cgroups, every second."""

    def __init__(self, paths):
        super().__init__(daemon=True)
        self.paths, self.halt = paths, threading.Event()
        self.peak, self.total, self.n = {}, {}, 0
        self.error = None  # set when a cgroup can't be read: the system stopped mid-turn

    def read(self):
        m = dict.fromkeys(MEM + ("current", "pss"), 0)
        cpu = 0
        for p in self.paths:
            with open(os.path.join(p, "cgroup.procs")) as f:
                pids = f.read().split()
            for pid in pids:
                try:
                    with open("/proc/%s/smaps_rollup" % pid) as f:
                        for line in f:
                            if line.startswith("Pss:"):
                                m["pss"] += int(line.split()[1]) * 1024
                                break
                except (FileNotFoundError, ProcessLookupError):
                    pass  # the process ended between the two reads
            with open(os.path.join(p, "memory.stat")) as f:
                for line in f:
                    k, v = line.split()
                    if k in m:
                        m[k] += int(v)
            with open(os.path.join(p, "memory.current")) as f:
                m["current"] += int(f.read())
            with open(os.path.join(p, "cpu.stat")) as f:
                for line in f:
                    if line.startswith("usage_usec "):
                        cpu += int(line.split()[1])
        m["held"] = m["anon"] + m["shmem"]
        m["working_set"] = m["current"] - m["inactive_file"]
        return m, cpu / 1e6

    def cpu(self):
        try:
            return self.read()[1]
        except OSError:
            self.error = "cgroup_gone"
            return None

    def run(self):
        while not self.halt.is_set():
            try:
                m, _ = self.read()
            except OSError:
                self.error = "cgroup_gone"
                return
            self.n += 1
            for k, v in m.items():
                self.peak[k] = max(self.peak.get(k, 0), v)
                self.total[k] = self.total.get(k, 0) + v
            self.halt.wait(1.0)  # the sampling interval

    def result(self):
        keys = sorted(self.peak)
        out = {"samples": self.n, "peak": {k: self.peak[k] for k in keys},
               "mean": {k: round(self.total[k] / self.n) for k in keys} if self.n else {}}
        since = 0
        for p in self.paths:
            try:
                with open(os.path.join(p, "memory.peak")) as f:
                    since += int(f.read())
            except OSError:
                since = None
                break
        out["sum_of_cgroup_peaks_since_start"] = since
        return out


def pct(sorted_lat, p):
    v = sorted_lat[max(0, math.ceil(p / 100 * len(sorted_lat)) - 1)]
    return "error" if v == math.inf else round(v * 1000, 1)


def summary(lat):
    s = sorted(lat)
    ok = [x for x in s if x != math.inf]
    if not s:
        return {"n": 0}
    return {"n": len(s), "p50_ms": pct(s, 50), "p95_ms": pct(s, 95), "p99_ms": pct(s, 99),
            "max_ms": pct(s, 100),
            "mean_ok_ms": round(sum(ok) / len(ok) * 1000, 1) if ok else None}


def class_stats(c):
    out = summary(c["lat"])
    t = sorted(c["totals"])
    out.update(answered=c["answered"], with_hits=c["with_hits"],
               share_with_hits=round(c["with_hits"] / c["answered"], 4) if c["answered"] else None,
               median_total=t[len(t) // 2] if t else None,
               # Each query's time, sorted, for `compare`: numbers only, null for an error.
               lat_ms=[None if x == math.inf else round(x * 1000, 2) for x in sorted(c["lat"])])
    return out


def run_phase(system, qs, clients, deadline, sampler):
    lock = threading.Lock()
    it = iter(qs)
    end = now() + deadline
    lat, errors, partial = [], {}, [0]
    by_cls = {c: {"lat": [], "answered": 0, "with_hits": 0, "totals": []} for c in CLASSES}

    def worker():
        while True:
            with lock:
                if now() > end:
                    return
                item = next(it, None)
            if item is None:
                return
            cls, q = item
            try:
                dt, n, total, part = system.search(q)
            except Failed as e:
                with lock:
                    errors[e.kind] = errors.get(e.kind, 0) + 1
                    lat.append(math.inf)
                    by_cls[cls]["lat"].append(math.inf)
                continue
            with lock:
                c = by_cls[cls]
                lat.append(dt)
                c["lat"].append(dt)
                c["answered"] += 1
                c["with_hits"] += n > 0
                c["totals"].append(total)
                partial[0] += part

    cpu0 = sampler.cpu()
    t0 = now()
    with ThreadPoolExecutor(clients) as ex:
        for f in [ex.submit(worker) for _ in range(clients)]:
            f.result()
    wall = now() - t0
    cpu1 = sampler.cpu()
    sent = len(lat)
    for cls, _ in it:
        # Out of time: what wasn't sent counts as errors, so a slow system
        # loses the comparison instead of voiding the day.
        lat.append(math.inf)
        by_cls[cls]["lat"].append(math.inf)
    if len(lat) > sent:
        errors["not_sent"] = len(lat) - sent
    answered = sum(c["answered"] for c in by_cls.values())
    with_hits = sum(c["with_hits"] for c in by_cls.values())
    totals = sorted(t for c in by_cls.values() for t in c["totals"])
    cpu = cpu1 - cpu0 if cpu0 is not None and cpu1 is not None else None
    out = summary(lat)
    out.update(planned=len(qs), sent=sent, clients=clients, complete=sent == len(qs),
               errors=errors, wall_s=round(wall, 1),
               per_s=round(sent / wall, 1) if wall else None,
               cpu_s=round(cpu, 1) if cpu is not None else None,
               cpu_ms_per_query=round(cpu / sent * 1000, 2) if sent and cpu is not None else None,
               answers_partial=partial[0], answered=answered,
               share_with_hits=round(with_hits / answered, 4) if answered else None,
               median_total=totals[len(totals) // 2] if totals else None,
               by_class={c: class_stats(v) for c, v in by_cls.items() if v["lat"]})
    return out


def cmd_measure(a):
    with open(a.queries, "rb") as f:
        blob = f.read()
    sets = json.loads(blob)["sets"]
    pw = read_secret(a.password_file) if a.password_file else None
    if os.path.lexists(a.out):
        raise SystemExit("STOP: %s exists; a turn's file is never overwritten" % a.out)
    system = SYSTEMS[a.system]()
    ready = system.ready(1800, pw)  # logs Lodestar in
    sampler = Sampler(a.cgroup)
    sampler.read()  # fails here, before any query, if a path is wrong
    sampler.start()
    out = {"schema": 1, "system": a.system, "turn": a.turn, "page": PAGE,
           "queries_sha256": hashlib.sha256(blob).hexdigest(), "ready": ready, "phases": {}}
    _, q = sets["warm"][0]
    try:
        dt, _, _, _ = system.search(q)
        out["cold_first_ms"] = round(dt * 1000, 1)
    except Failed as e:
        out["cold_first_ms"] = e.kind
    for name, clients, deadline in PHASES:
        qs = sets[name][1:] if name == "warm" else sets[name]
        out["phases"][name] = run_phase(system, qs, clients, deadline, sampler)
        if sampler.error:
            out["stopped"] = "%s in %s" % (sampler.error, name)
            break
    sampler.halt.set()
    sampler.join()
    if sampler.error and "stopped" not in out:
        out["stopped"] = "%s at the end" % sampler.error
    out["memory"] = sampler.result()
    blob = (json.dumps(out, indent=1, sort_keys=True) + "\n").encode()
    fd = os.open(a.out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    with os.fdopen(fd, "wb") as f:
        f.write(blob)
    if "stopped" in out:
        raise SystemExit("STOP: a cgroup could no longer be read (%s); the turn is void"
                         % out["stopped"])
    m1, m4 = out["phases"]["m1"], out["phases"]["m4"]
    print("%s turn %s: 1 client p95 %s ms, 4 clients p95 %s ms, errors %d, resident peak %d MiB"
          % (a.system, a.turn, m1.get("p95_ms"), m4.get("p95_ms"),
             sum(m1["errors"].values()) + sum(m4["errors"].values()),
             out["memory"]["peak"]["pss"] // 2**20))


def worst(values):
    return max(values, key=lambda v: math.inf if v in (None, "error") else v)


def best(values):
    return min(values, key=lambda v: math.inf if v in (None, "error") else v)


def cmd_compare(a):
    turns = []
    for path in a.turns:
        with open(path) as f:
            turns.append(json.load(f))
    if len({t["queries_sha256"] for t in turns}) != 1:
        raise SystemExit("STOP: the turns used different query files")
    if any("stopped" in t for t in turns):
        raise SystemExit("STOP: a turn stopped; the day is void")
    by_sys = {s: [t for t in turns if t["system"] == s] for s in SYSTEMS}
    if not all(by_sys.values()):
        raise SystemExit("STOP: compare needs at least one turn of each system")
    label = {id(t): "turn%s-%s" % (t["turn"], t["system"]) for t in turns}
    out = {"schema": 1, "max_share_gap": GAP, "min_classes": MIN_CLASSES,
           "turns": sorted(label.values()), "sets": {}}
    for name in ("m1", "m4"):
        classes, keep = {}, []
        for c in CLASSES:
            row = {}
            for s, ts in by_sys.items():
                bc = [t["phases"][name]["by_class"].get(c, {}) for t in ts]
                ans = sum(x.get("answered", 0) for x in bc)
                hit = sum(x.get("with_hits", 0) for x in bc)
                row[s] = {"share_with_hits": round(hit / ans, 4) if ans else None,
                          "median_total": [x.get("median_total") for x in bc]}
            sh = [row[s]["share_with_hits"] for s in SYSTEMS]
            row["gap"] = round(abs(sh[0] - sh[1]), 4) if None not in sh else None
            # A class leaves the latency row only when both systems answered it and
            # their shares with hits differ by more than GAP. Errors never remove one.
            row["comparable"] = row["gap"] is None or row["gap"] <= GAP
            classes[c] = row
            if row["comparable"]:
                keep.append(c)
        per_turn = {}
        for t in turns:
            lat = [math.inf if v is None else v / 1000
                   for c in keep for v in t["phases"][name]["by_class"].get(c, {}).get("lat_ms", [])]
            per_turn[label[id(t)]] = summary(lat)
        row = {"classes": classes, "comparable_classes": keep,
               "enough_classes": len(keep) >= MIN_CLASSES, "per_turn": per_turn}
        for p in ("p50_ms", "p95_ms", "p99_ms"):
            row[p] = {"lodestar_worse": worst([per_turn[label[id(t)]].get(p) for t in by_sys["lodestar"]]),
                      "bitmagnet_better": best([per_turn[label[id(t)]].get(p) for t in by_sys["bitmagnet"]])}
        out["sets"][name] = row
    for k in ("pss", "held"):
        out["memory_peak_" + k] = {
            "lodestar_higher": max(t["memory"]["peak"][k] for t in by_sys["lodestar"]),
            "bitmagnet_lower": min(t["memory"]["peak"][k] for t in by_sys["bitmagnet"])}
    blob = (json.dumps(out, indent=1, sort_keys=True) + "\n").encode()
    fd = os.open(a.out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    with os.fdopen(fd, "wb") as f:
        f.write(blob)
    for name, row in out["sets"].items():
        print("%s: %d of %d classes comparable%s; p95 lodestar worse %s ms, bitmagnet better %s ms"
              % (name, len(row["comparable_classes"]), len(CLASSES),
                 "" if row["enough_classes"] else " (too few: the owner decides)",
                 row["p95_ms"]["lodestar_worse"], row["p95_ms"]["bitmagnet_better"]))


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("queries")
    p.add_argument("--seed", type=int, required=True)
    p.add_argument("--out", required=True)
    p = sub.add_parser("setup")
    p.add_argument("--password-file", required=True)
    p = sub.add_parser("ready")
    p.add_argument("--system", choices=SYSTEMS, required=True)
    p.add_argument("--password-file")
    p.add_argument("--deadline", type=int, default=600)
    p = sub.add_parser("probe")
    p.add_argument("--system", choices=SYSTEMS, required=True)
    p.add_argument("--password-file")
    p = sub.add_parser("measure")
    p.add_argument("--system", choices=SYSTEMS, required=True)
    p.add_argument("--turn", required=True, choices=["1", "2", "3", "4"])
    p.add_argument("--queries", required=True)
    p.add_argument("--cgroup", action="append", required=True)
    p.add_argument("--password-file")
    p.add_argument("--out", required=True)
    p = sub.add_parser("compare")
    p.add_argument("turns", nargs="+")
    p.add_argument("--out", required=True)
    a = ap.parse_args(argv)
    if a.cmd in ("measure",) and a.system == "lodestar" and not a.password_file:
        ap.error("lodestar needs --password-file")
    {"queries": cmd_queries, "setup": cmd_setup, "ready": cmd_ready, "probe": cmd_probe,
     "measure": cmd_measure, "compare": cmd_compare}[a.cmd](a)


if __name__ == "__main__":
    main()
```
