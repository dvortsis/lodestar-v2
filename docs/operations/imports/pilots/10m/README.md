# G-import-10M: the 10M import pilot on testerbox

This is the run sheet for the second owner stage of build-plan §0.6's import ladder ("Import scale": 1M, then **10M**), on the owner's own data.
- Another session runs it at testerbox's console, step by step.
- It reports back through the runner.
- The results go into this README in a second PR.

**This stage is the steady-state import into the current search index:** schema version 8, tokenizer 2 (`v8-t2`), the index after SB-6. The v5 → v6 blue/green rebuild is G-rebuild-10M's job, not this one's (build-plan §0.6).

It is the 1M stage (`../1m/README.md`) at ten times the size. The rules, the isolation and most of the driver are the 1M's, unchanged. What differs:
- **The binary is the 1M run's,** reused and checked (step 3).
- **The driver is `pilot10m.py`,** a thin layer that imports `../1m/pilot.py` and `overlap.py` (see "Files").
- **The measures add** an RSS split into anonymous and file-backed memory everywhere, idle RSS at 10 minutes, and the file-list mix.
- **The limits are 10 h for the run,** and the disk check is sized for 10M.
- **Input #2 is out of scope** (runner). There is no arm 2 and no inspect of it. Its read access is left to a later stage.

## Rules for this run

These are testerbox's standing limits, as at 1M (`../1m/README.md`, "Rules for this run", which gives the detail). Every step keeps them.

- **Reports: counts, times and sizes only.** Never a torrent name, info hash, file path, raw log, database or binary.
  - The driver puts only aggregates in its JSON, and scrubs it: anything shaped like an info hash, or equal to one of its query words, becomes `[withheld]`. `withheld` counts them and should be 0.
- **No network.** No crawl, VPN or DHT. The driver and Lodestar run in a network namespace holding only `lo`, and the driver refuses to start anywhere else. PostgreSQL is reached only through the `bitmagnet-socket` volume, bound read-only. This stage builds nothing unless step 3's checks fail.
- **Lodestar never runs as root** (runner's ruling, r61).
  - Every `lodestar` command, and every read of its files, runs as `lodestar-pilot` through `setpriv`: no supplementary groups, no capabilities, `no_new_privs`, no stdin and a session of its own.
  - There's no `PUID`, `PGID` or `LODESTAR_ALLOW_ROOT`.
  - Host sockets under `/run` are hidden by a `tmpfs` in the driver's mount namespace, and preflight checks that the user can't see them.
- **A failed preflight check is a stop.** No permission is loosened to get past one.
- **Root never handles anything `lodestar-pilot` can change.** `work/logs` and `work/tmp` are root's; `work/run` is the user's. After handing `work/run` over, root opens, copies, chowns and measures nothing in it: the user runs every read, the removal snapshot included, and root parses their JSON.
- **Change nothing outside testerbox.** The originals stay read-only, and `bitmagnet-restore` keeps running unchanged.
- **A gap is a stop. Never stitch runs.** The one planned SIGINT pause (step 4) is one job, resumed at once, with the gap reported and not counted. Anything else that interrupts the run ends it: go to step 6, and report.
- **Times are UTC throughout:** `date -u +%FT%TZ`.

## Time limits

**The whole run, from the end of step 1 (when the clock starts) to the end of step 6: 10 hours hard. Expect about 3 hours.**
- **Why 10 h:** the 1M run's arm took 780 s (13 min), and its slowest phases were the write (185 s), the drain (174 s), the restore (173 s) and the removal (75 s). Ten times that is 2.2 h, and about 3 h with the checker and the 10-minute idle wait. 10 h is about three times the projection, as 1M's 8 h was over its 2 to 3 h. It's shorter than 12 h so a run that goes wrong frees the bench loop sooner.
- **Steps 1 to 3 and 5 are watched** by the operator against the table. **The driver's steps are enforced:** step 1 writes the end of the 10 h, less 30 minutes for steps 5 and 6, to `$R/until`. The driver takes it as `--until`, which cuts every step's limit to what's left. On any limit the driver prints `STOP: …` in its JSON (`stopped`) and exits non-zero.

| Step | Limit | Expected (1M's figure × 10) |
|---|---|---|
| 1. Pause the bench loop | 60 min, including waiting for a running job | 1 min |
| 2. Checker and database size | 30 min | minutes (13 s at 1M) |
| 3. Reuse checks (or build) | 60 min | 1 min (a build took 11 min) |
| 4. The driver as a whole | 9 h, and `--until` | 2.2 h |
| ‑ `import inspect` | 60 min | seconds |
| ‑ write, each leg | 2.5 h | 31 min together |
| ‑ drain | 2.5 h | 29 min |
| ‑ idle | (fixed), within `--until` | 10 min |
| ‑ restore to searchable (copy, reindex and drain together) | 2.5 h | 29 min |
| ‑ removal, and its reindex | 1.5 h each | 13 min |
| ‑ each backup | 30 min | 25 s |
| ‑ any other `lodestar` command or read | 45 min | seconds to minutes |
| ‑ `/healthz` after a start | 10 min | under 30 s |
| 5. Checker again | 30 min (reserved) | minutes |
| 6. Clean up and resume | (reserved in the same 30 min) | 5 min |

## Disk

**Preflight needs at least 150 GiB free, and the run stops below 75 GiB at any later check.**

| What (1M's figure × 10) | Bytes |
|---|---|
| The data folder after the drain (896.6 MB at 1M) | 9.0 GB |
| The backup after import (373.6 MB) | 3.7 GB |
| The restore copy, reindexed (as the data folder) | 9.0 GB |
| Transients: index merges (the torrent and file indexes together, 4.9 GB; the torrent index alone is 4.1 GB), the write-ahead log while 10M rows are removed (up to the SQLite file, 3.8 GB), the removal snapshot (about 0.4 GB) | about 9 GB |
| **Peak, rounded up** | **about 40 GB** |

- **150 GiB is about 3.5 times the peak,** room for a size that grows faster than linearly. testerbox has about 750 GiB free.
- **The 75 GiB stop** is checked at preflight, before the write, the drain, each backup, the restore copy and the removal.
- PostgreSQL only reads: no source copy is made.

## Stop rules

Any of these ends the run:
- a non-zero exit from any command below;
- a `stopped` key in the driver's JSON;
- a step over its limit;
- free space under 150 GiB at preflight, or under 75 GiB at any later check;
- the checker's counts or sample hashes changing between steps 2 and 5;
- an unplanned gap.

**On a stop,** don't retry, don't resume and don't change permissions. Go straight to step 6, then report the step, the `stopped` line or the exit code, and the partial JSON. A source refusal is reported by its label only.

## Step 0: preflight

Everything below runs in a root shell (`sudo -i`) at testerbox's console. Nothing in this step is heavy.

1. **Set the variables.**
   - `BASE` is the 1M run's folder, which holds `bin/lodestar` and `report/` (the 1M sheet's step 7 kept them). This run adds `report10m/`, `src10m/` and `work/` to it, and `bin/lodestar10m` only if step 3 rebuilds.
   - `REPO` is testerbox's clone. The sheet never changes its checkout: the driver runs from a separate worktree (step 3).
   - `R` is this run's report folder.

   ```sh
   BASE=<the 1M run's folder>
   REPO=<the repository clone>
   R="${BASE:?}/report10m"
   mkdir -m 0755 "$R"                                            # new: an existing folder is a stop
   ls -l "$BASE/bin/lodestar" "$BASE/report/binary-sha256" "$BASE/report/sha"   # all three exist; if not, step 3 rebuilds
   test ! -e "$BASE/work" && echo "no work folder"               # no work folder
   df -BG --output=avail "$BASE" | tail -1                       # at least 150G
   nproc; grep -m1 'model name' /proc/cpuinfo; grep MemTotal /proc/meminfo
   docker ps --filter name=bitmagnet-restore --format '{{.Status}}'   # Up …
   pgrep -x lodestar || echo none                                     # none
   ```

   - **Stop if** `report10m` or `work` exists, or less than 150 GiB is free. The driver checks the free space again.
   - **A missing binary, hash or commit record isn't a stop:** step 3 then rebuilds, and the report says why.

2. **Check Lodestar's user,** kept from 1M:

   ```sh
   id lodestar-pilot        # uid=…(lodestar-pilot) gid=…(lodestar-pilot) groups=…(lodestar-pilot)
   getent passwd lodestar-pilot | cut -d: -f7                         # /usr/sbin/nologin
   ```

   - **Expected:** exactly one group, its own, and no login shell.
   - **Stop if** it's in `sudo`, `docker` or any other group. The driver checks again.

3. **Check that the user can read none of the bench loop's files.** The command prints each file the user *can* read.

   ```sh
   find /etc/lodestar-bench -type f -exec setpriv --reuid=lodestar-pilot --regid=lodestar-pilot \
     --clear-groups head -c 0 {} \; -print 2>/dev/null
   ```

   - **Expected:** no output. **Any line is a stop.** Don't change the files' permissions.
   - `head -c 0` opens each file without reading it. The driver checks the files again.

## Step 1: pause the bench loop

As at 1M:

```sh
install -m 600 /dev/null /etc/lodestar-bench/paused  # the loop starts no runner while it exists
for id in $(docker ps -q --filter ancestor=lodestar-bench-runner); do
  docker top "$id" | grep -q Runner.Worker && echo "BUSY $id" || docker stop "$id"
done
docker ps -q --filter ancestor=lodestar-bench-runner  # prints nothing
```

**`BUSY <id>` means a bench job is running.** Re-run the loop every few minutes, for up to 60 minutes in all. If it's still busy after that, it's a stop: remove the flag (step 6) and report.

**Once nothing is left, start the 10 h clock, and set a backstop** that resumes the bench loop after 10 h 30 min even if this session never reaches step 6:

```sh
date -u +%FT%TZ > "$R/paused"
echo $(( $(date +%s) + 10*3600 - 1800 )) > "$R/until"        # 30 min kept for steps 5 and 6
systemd-run --on-active=10h30m --unit=pilot10m-resume rm -f /etc/lodestar-bench/paused
systemctl list-timers pilot10m-resume.timer --no-pager      # one timer, left ≈ 10h 30min
```

## Step 2: the checker and the database's size

As at 1M (`../1m/README.md` step 2), into this run's folder:

```sh
docker run --rm --network none \
  -v bitmagnet-socket:/var/run/postgresql:ro -v bitmagnet-secrets:/run/secrets:ro \
  -v "$REPO/target/restore-check/release:/opt/check:ro" \
  debian:bookworm-slim /opt/check/bitmagnet_check \
    --host /var/run/postgresql --dbname bitmagnet --user bitmagnet_reader \
    --password-file /run/secrets/reader_pw --encoding UTF8 \
    --statement-timeout 3600 > "$R/check-before.json"
echo "exit $?"                                                     # exit 0
docker exec -u postgres bitmagnet-restore psql -X -At -d bitmagnet \
  -c 'SELECT pg_database_size(current_database())' > "$R/pg-bytes"
```

- **Expected:** exit 0, with 12,403,806 `torrents` and 28,617,823 `torrent_files`, as R1 and R2 found.
- **Keep `check-before.json` on testerbox.** It holds sample hashes. Report only whether it passed, and its counts.

## Step 3: reuse the 1M binary

**This stage reuses the binary the 1M run built** (`$BASE/bin/lodestar`, from main `c0e13a60`), rather than building main again (runner, step 0).
- **Why:** since `c0e13a60`, main has changed only four files under `crates/`, all worker mode (#1506), which neither an offline import nor a server with no workers runs. The same binary makes 1M → 10M a series that differs only in scale, and it saves the build's 11 minutes while the bench loop waits.
- **Three checks guard it.** If any fails, step 3b rebuilds from main instead, and the report says which check failed:
  - **base:** the 1M run's recorded commit (`$BASE/report/sha`) exists and is `c0e13a60`;
  - **binary:** the binary's SHA-256 equals the one the 1M run recorded;
  - **paths:** `git diff` from that commit to this sheet's, over `crates`, `Cargo.lock`, `Cargo.toml` and `packaging/docker`, lists only #1506's four worker-mode files.
- **Whichever binary step 3 settles on,** its path goes to `$R/binary-path`, and step 4 runs that one. A rebuild never overwrites the 1M binary or its records, which are kept for G-import-50M.

**3a. The worktree and the checks.** The driver runs from a new worktree of main, at a recorded commit. `git fetch` is the only command in this stage that uses the network, apart from a rebuild's.

```sh
git -C "$REPO" fetch origin main
git -C "$REPO" worktree add --detach "$BASE/src10m" origin/main
SHA=$(git -C "$BASE/src10m" rev-parse HEAD); echo "$SHA" > "$R/sha"
REUSE=yes
C0=$(cat "$BASE/report/sha" 2>/dev/null)
case "$C0" in c0e13a60?*) echo "base: ok";; *) echo "base: DIFFERENT"; REUSE="no: base";; esac
if [ "$REUSE" = yes ]; then
  sha256sum "$BASE/bin/lodestar" | cut -c1-64 > "$R/binary-sha256"
  cmp -s "$R/binary-sha256" "$BASE/report/binary-sha256" && echo "binary: same" \
    || { echo "binary: DIFFERENT"; REUSE="no: binary"; }
fi
if [ "$REUSE" = yes ]; then
  if ! git -C "$BASE/src10m" diff --name-only "$C0" "$SHA" -- crates Cargo.lock Cargo.toml packaging/docker \
      > "$R/changed-paths"; then
    echo "paths: diff FAILED"; REUSE="no: paths"
  elif grep -vxF -e crates/cluster/src/client.rs -e crates/cluster/src/lib.rs \
      -e crates/lodestar/src/worker/runtime.rs -e crates/pipeline/src/worker.rs "$R/changed-paths"; then
    echo "paths: CHANGED"; REUSE="no: paths"
  else
    echo "paths: unchanged"
  fi
fi
echo "reuse: $REUSE"                                                          # reuse: yes
```

- **Expected:** `base: ok`, `binary: same`, `paths: unchanged`, then `reuse: yes`.
- **`reuse: no: <check>`** names the check that failed (`base` also covers a missing or empty record). Go to 3b's rebuild.

**3b, when `reuse: yes`: record the 1M binary.**

```sh
echo "$BASE/bin/lodestar" > "$R/binary-path"
echo "reused $C0" > "$R/binary-commit"
git -C "$BASE/src10m" show "$C0:crates/search/src/schema.rs" \
  | grep -E 'pub const (SCHEMA|TOKENIZER)_VERSION' > "$R/index-version"
```

**3b, when `reuse: no: …`: rebuild from main,** as the 1M sheet's step 3 built it, into this run's own files. **Stop if** the build fails or takes more than 60 minutes.

```sh
TAG="lodestar-pilot:$(echo "$SHA" | cut -c1-8)"
date -u +%FT%TZ > "$R/build-start"
docker build -f "$BASE/src10m/packaging/docker/Dockerfile" --build-arg REVISION="$SHA" -t "$TAG" "$BASE/src10m"
date -u +%FT%TZ > "$R/build-end"
docker image inspect -f '{{.Id}}' "$TAG" > "$R/image-id"
cid=$(docker create "$TAG") && docker cp "$cid:/lodestar" "$BASE/bin/lodestar10m" && docker rm "$cid"
chown root:root "$BASE/bin/lodestar10m" && chmod 0755 "$BASE/bin/lodestar10m"
sha256sum "$BASE/bin/lodestar10m" | cut -c1-64 > "$R/binary-sha256"   # replaces any check's copy
echo "$BASE/bin/lodestar10m" > "$R/binary-path"
echo "rebuilt $SHA ($REUSE)" > "$R/binary-commit"
grep -E 'pub const (SCHEMA|TOKENIZER)_VERSION' "$BASE/src10m/crates/search/src/schema.rs" > "$R/index-version"
```

**3c. Either way: the version, the index and the tests.**

```sh
"$(cat "$R/binary-path")" --version                  # lodestar 0.5.0, if reused
cat "$R/binary-commit" "$R/index-version"            # reused c0e13a60…; SCHEMA_VERSION … 8; TOKENIZER_VERSION … 2
cd "$BASE/src10m/docs/operations/imports/pilots/10m" && python3 -m unittest test_pilot10m 2>&1 | tail -3
cd ../1m && python3 -m unittest test_pilot 2>&1 | tail -3
```

- **Expected:** a version, the commit and index version recorded, and both test runs ending `OK`. CI doesn't run these tests, so this is where they run before the driver does.
- **The index version is the search index the binary builds:** schema 8, tokenizer 2 (`v8-t2`) at `c0e13a60`. A rebuild may move it; the report gives whichever was recorded.

## Step 4: Bitmagnet input B at 10M

**Run the driver.** It's one command, and it prints only JSON on stdout.

```sh
cd "$BASE/src10m/docs/operations/imports/pilots/10m"
SOCK=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-socket)
SEC=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-secrets)
date -u +%FT%TZ > "$R/run-start"
unshare --net --mount --propagation private \
  python3 -I pilot10m.py --bin "$(cat "$R/binary-path")" --work "$BASE/work" --user lodestar-pilot \
    --until "$(cat "$R/until")" --pg-socket "$SOCK" --pg-password-file "$SEC/reader_pw" \
  > "$R/run.json" 2> "$R/run.err"
echo "exit $?"; date -u +%FT%TZ > "$R/run-end"
```

The defaults are `--limit 10000000`, `--pause-at 4000000`, `--load-secs 20`, `--idle-at 60,180,600` and `--names-sample 1000000`, with the floors at 150 and 75 GiB. Don't change them.

### What the driver does

Steps 1 to 5, 8, 10 and the removal's mechanics are the 1M driver's (`../1m/README.md`, "What the driver does"); the table says what differs.

| # | Step | How |
|---|---|---|
| 1 | Preflight | The 1M preflight, unchanged: root, an empty network namespace, a mount namespace of its own, the user check, the bench key's files, the `tmpfs` over `/run` and the hidden sockets, the user running the binary and the driver, then `work/`'s layout with the read-only socket bind and the password copy. **Before it,** the driver checks 150 GiB free under `work`'s parent; **after it,** that the user can run `pilot10m.py` too. |
| 2 | Init | Starts the server once on a fresh data folder, sets the admin password, accepts the Legal Notice, records the RSS split, and stops. Default config and filter packs. |
| 3 | `import inspect` | Exit 0 proves the user reaches PostgreSQL. A refusal is a stop, reported by its label. |
| 4 | Backup | `lodestar backup` of the empty store. |
| 5 | Write, with the SIGINT pause | **Leg 1:** `import start --source bitmagnet --limit 10000000`; past 4,000,000 read, SIGINT. **Leg 2, at once:** `import resume 1 --limit <10,000,000 − read>`. Write time is the two legs; the gap is reported. The password copy is deleted straight after. |
| 6 | Drain | Starts the server offline and times launch to searchable = stored with index lag 0. **The RSS split** (below) is sampled every 0.25 s to searchable (`drain.rss`) and to 40 s after (`drain.rss_to_40s_after`). |
| 7 | Idle | **Nothing else runs until 10 minutes after searchable.** The RSS split is taken at 1, 3 and 10 minutes (`rss_idle_points`); the 10-minute one is `rss_idle`, the steady-state figure. Then the have-filter, the review queue (counts only) and 10 Insights rounds. It stops the server and measures every part's size, and the file-list mix. |
| 8 | Cold start | Drops the page cache, starts, and times `/healthz` and a first file search, then the same search again. |
| 9 | Query load | 20 s each: 1 client, then 4, then 4 plus an Insights round every second, with the RSS split sampled through each (`load*.rss`). **The query words come from a seeded sample of 1,000,000 stored names** (seed 20261217), read by SQL as the user. The mix is built as at 1M (seed 20261216), and stays in memory. |
| 10 | Backup and restore | `lodestar backup`, then a restore into a new folder: copy as the user, `reindex`, start, drain, with the RSS split sampled. |
| 11 | Removal by job | Below. |

**The RSS split** (`rss_split`) reads `/proc/<pid>/status` of the `serve` supervisor and its `serve --child`:
- `child`, `child_anon`, `child_file` and `child_shmem`: the server's RSS, and its anonymous, file-backed and shared parts (`VmRSS`, `RssAnon`, `RssFile`, `RssShmem`);
- `child_hwm`: the child's own peak (`VmHWM`);
- `total`, `total_anon` and `total_file`: supervisor plus child.

A sampled phase reports each figure's own peak (`peak`) and the whole split at the moment the total peaked (`at_total_peak`), because the parts peak at different times.

**Removal by job** keeps the 1M check, with its set arithmetic moved into SQLite at 10M:
- **Job 2 is built as at 1M:** it cancels job 1, then `overlap.py` writes 500 of job 1's hashes (drawn by the user, seed 11) and 500 made-up ones, all under made-up names, in root's `tmp/`, mode 600, then moved into `run/`. It's imported as job 2, and the server drains it.
- **The snapshot:** before the removal, the user writes `run/removal-snapshot.sqlite3`. It holds job 1's own hashes, the shared ones, job 2's new ones and all of job 2's, each in a table, with how many of each a rule hides. Root never opens it.
- **The search sample is #1509's,** calibrated against the running server before the removal: from up to 5,000 seeded candidates per group, 50 of job 1's own, 25 shared and 25 new that a `hash:` search shows then. `not_shown_before` counts the candidates skipped, which confirms G-import-1M's diagnosis that the Adult default hides rows from a `hash:` search. A short sample is a stop.
- **Then** `import remove 1 --yes`, a start and a drain.
- **The store-level check** joins the snapshot to the store, for every row: job 1's own records left, job 2's records missing, and the membership and quality rows.
- **The search-level check:** each sampled hash is searched again.

**The first 10M is the importer's own `--limit`,** in its cursor order by info hash: a spread over the source. It can read up to 499 past the limit; the report gives the exact count. **A `--limit` job ends paused,** so "indexed" means searchable equals stored with no lag, and end to end is the write legs plus launch to searchable.

### Expected

- **Exit 0,** and an empty `run.err`.
- **In `run.json`:**
  - no `stopped` key, and `withheld` 0;
  - `import.read` between 10,000,000 and 10,000,499, and `import.control` `paused`;
  - `import.sigint.read_seen` of at least 4,000,000, and leg 1 paused short of the limit;
  - `drain.stored` equal to `drain.searchable`;
  - `rss_idle.at_s` of at least 600;
  - `seeds.names_read` of 1,000,000, or a little under it (ids with gaps).
- **The removal check** (`remove.check`):
  - `job1_only_left_in_store` 0 and `job1_sample_found_by_search` 0;
  - `job2_missing_from_store` 0;
  - `job1_sample` 50 and `job2_sample` 50;
  - `job2_sample_found_by_search` equal to `job2_sample`;
  - `job1_membership_rows_left` 0;
  - `stored_after` equal to `expected_after`;
  - `hidden` and `not_shown_before` are counts, not failures.

**Anything else is a finding:** report it as it is. `run.err` stays on testerbox, because it may hold a traceback with a path.

## Step 5: the checker again

Step 2's checker command again, writing `$R/check-after.json`. Then:

```sh
python3 -I -c 'import json,sys; s=lambda p: json.dumps(json.load(open(p)).get("samples"), sort_keys=True); print("same" if s(sys.argv[1]) == s(sys.argv[2]) else "CHANGED")' "$R/check-before.json" "$R/check-after.json"
```

- **Expected:** exit 0, the same counts, and `same`. **`CHANGED` is a finding.**

## Step 6: clean up and resume the bench loop

Run this at the end, and after any stop. **First, the driver must have exited:**

```sh
cd /                                                  # out of the worktree before it's removed
pgrep -f pilot10m.py || echo none                     # none
```

**A pid means the driver still runs** (a stop at the console, say). Stop it with `pkill -INT -f pilot10m.py`, which makes it clean up and print its partial JSON, wait up to a minute, and check again; if it still runs, `pkill -KILL -f pilot10m.py`. Don't go on until the check prints `none`. Then:

```sh
pkill -KILL -u lodestar-pilot || true                # the driver kills its own; this is the backstop
for i in $(seq 30); do pgrep -u lodestar-pilot >/dev/null || break; sleep 1; done
pgrep -u lodestar-pilot && echo "STOP: lodestar-pilot still runs" || echo none   # none
```

**`none` is required before anything else is cleaned up.** If a process survived `SIGKILL`, stop there and report it, and leave the flag and the backstop timer in place.

After `none`:

```sh
find /tmp /var/tmp /dev/shm -xdev -user lodestar-pilot -delete   # same file system only, that user's files only
rm -rf "${BASE:?}/work"                              # data, backups, restore, logs, snapshot, overlap file
rm -f "${R:?}/run.err"
git -C "$REPO" worktree remove --force "${BASE:?}/src10m"
docker ps --filter name=bitmagnet-restore --format '{{.Status}}'   # still Up …
systemctl stop pilot10m-resume.timer                 # the backstop isn't needed now
rm -f /etc/lodestar-bench/paused
date -u +%FT%TZ > "$R/resumed"
```

**Within 6 minutes,** check that the loop is back:

```sh
docker ps -q --filter ancestor=lodestar-bench-runner        # one id
journalctl -u lodestar-bench-loop --since -10min | grep -c "starting a runner"   # ≥ 1
```

**Keep** `$BASE/bin/lodestar`, `lodestar-pilot` and `$R`, for G-import-50M. The checker's JSON stays on testerbox. The work folder is gone, and with it every name, hash and log.

## Report template

**Send this to the runner, filled in:** numbers only, every time in UTC. **Attach** `run.json`, after checking that `withheld` is 0; if it isn't, say so and don't send it.

```text
G-import-10M report, testerbox
Started / paused / resumed (UTC):     …Z / …Z / …Z
Run (UTC):                            …Z to …Z
Sheet commit / binary:                <40 hex> / reused c0e13a60 | rebuilt <sha> (no: <check>)
Search index:                         schema <n>, tokenizer <n>
Binary sha256 / same as 1M:           <64 hex> / yes|no
Machine:                              <nproc> cores, <CPU model>, <RAM GiB>; SATA SSD (436 MB/s write, 540 MB/s read); Ubuntu 26.04, Docker CE
Checker before / after:               pass / pass; torrents <n> / <n>; torrent_files <n> / <n>; samples same|CHANGED
Source restore space (pg-bytes):      <bytes>
Driver tests (10M / 1M):              <n> OK / <n> OK
Run:                                  exit <n>; withheld <n>; stopped: <none|the stopped line>
  read / overshoot:                   <n> / <n>
  write: leg 1 / leg 2 / gap:         <s> / <s> / <s>
  drain (launch → searchable):        <s>
  cold start / first cold file search: <s> / <ms>
  backup after import:                <bytes>, <s>
  restore to searchable:              <s>
  end to end:                         <s>, <n>/s (line 2,000/s)
  no file list (no_info):             <n> of <read> (<pct> %)
  all in / torrent index:             <B>/torrent (≈ 2,300) / <B> (≤ 560)
  RSS idle at 1 / 3 min (child):      <MB> / <MB>
  RSS idle at 10 min (child, anon, file, shmem): <MB>, <MB>, <MB>, <MB> (line 1 GB)
  RSS peak drain / load 4 clients (total): <MB> / <MB>
  p95 1 / 4 clients, keyword:         <ms> / <ms> (< 30 ms)
  p95 1 / 4 clients, field / browse:  <ms> / <ms> (< 50 ms)
  p95 1 / 4 clients, file clause:     <ms> / <ms> (< 150 ms)
  query seeds / names read:           names 20261217, queries 20261216 / <n>
  removal check:                      as expected | <which key differs>
  not shown before (job 1 / shared / new): <n> / <n> / <n>
Input #2:                             out of scope at 10M
Stops or findings:                    <none | what, in counts and times only>
```

**The disk is a SATA SSD, not NVMe** (accepted as a measuring condition, r61). A pass on SATA counts. A fail on a row bound by disk speed (the write rate, the index build, cold-cache search) goes to the runner as "fail on SATA". The results carry the disk next to every number, and testerbox's figures stay a series of their own.

## What the results will measure

The second PR adds `results/*.json` and a results section here, against build-plan §0.6 and owner-decisions §1.6:

| Measure | Line | Where in `run.json` |
|---|---|---|
| Write time plus index drain, end to end | ≥ 2,000/s (IMP-4b) | `import.end_to_end_per_s`, with `write_s` and `drain.searchable_s` |
| Bytes per torrent, all in | ≈ 2,300 B (owner §1.6) | `bytes_per_record.all_in` |
| SQLite file / torrent index / file index | ≤ 976 / 560 / 800 B (arch. §3, RX-1) | `bytes_per_record.sqlite_file`, `.torrent_index`, `.file_index` |
| The file-list mix | reported | `file_list_mix` |
| Backup size and time | reported | `backup_post` |
| Restore to searchable | reported | `restore.total_to_searchable_s` |
| RSS at idle (10 min), in the drain and under load, split | < 1 GB steady state (owner §1.6) | `rss_idle`, `drain.rss`, `load*.rss` |
| Search p50 and p95, 1 and 4 clients | < 30 / 50 / 150 ms (keyword / browse / file; 10M, NVMe) | `load_1client`, `load` |
| First cold file search | reported | `cold.first_file_search_ms` |
| Cold start | reported | `cold.start_s` |
| Insights overhead | ≤ 1 % of the period; search p95 +≤ 5 % | `insights_round_ms`, `load_insights_1s` |
| Have-filter, `filter_hits`, review queue | reported | `have_filter`, `sizes.counts`, `review_queue` |
| Removal by job provenance | exact, no collateral | `remove.check` |
| PostgreSQL restore space | reported | `pg-bytes` |

**Not measured here,** as at 1M: typeahead, facets, regex and new torrent → searchable (an offline import has no live ingest), Insights' ingest overhead, source copies (none is made), and the rebuild (G-rebuild-10M). Relevance isn't re-run on this data: the `relevance --gate` fixture builds its own corpus, and the results cite its run at the pilot's commit.

**The pass or fail call on §0.6 and §1.6 is the runner's,** and any miss goes to the owner.

## Rehearsal (not a measurement)

The driver was run end to end in a cloud sandbox, on main `e315499d` with this sheet's driver, before the sheet went to testerbox. It was a check that the procedure works:
- as `lodestar-pilot` through `setpriv`, under `unshare --net --mount`;
- on smoke's synthetic 100k Bitmagnet source through its socket (`../smoke/pg_bitmagnet.sh`);
- with `--limit 90000 --pause-at 30000 --names-sample 20000` and floors of 20 and 10 GiB, so the names were sampled rather than all read; the idle points kept their defaults.

**What it showed:**
- **Exit 0, `withheld` 0, an empty `run.err`,** and no `lodestar-pilot` process left. The run took 12 min 9 s, 10 of them the idle wait.
- **The pause and resume worked:** the SIGINT went at 45,500 read against a 30,000 trigger, leg 1 paused at 51,500, and the resume (`--limit 38500`) read the rest to exactly 90,000.
- **The idle points came at 60, 180 and 600 s,** each with the split.
- **The names sample read 20,000 names,** and the query load ran at 1 and 4 clients with the split sampled.
- **The removal check passed** at both levels: none of job 1's own records left in the store and 0 of 50 found by search, none of job 2's missing and 50 of 50 found, with `not_shown_before` 30, 19 and 22.
- **After the self-review's fixes** (the restore's single limit, the idle wait's deadline, the snapshot's one read transaction), and again after the runner's review (the sampler's cached child pid), runs with `--idle-at 40,41,42` exited 0 with `withheld` 0 and the same removal result. Step 3's checks were run against this clone too: `reuse: yes` with the recorded commit and binary, and `reuse: no: binary` and `reuse: no: base` with a changed binary and a missing record.
- **The file-list mix read 0 %:** the synthetic source has a file list for every torrent, unlike input B.

The sandbox's numbers aren't reported, because its disk and data aren't testerbox's.

## Files

- **`pilot10m.py`:** the driver. It imports `../1m/pilot.py` (and through it `../smoke/smoke.py`) and `../1m/overlap.py`, and reuses their safety and measuring parts unchanged. It sets the 10M limits and floors on the 1M module, and adds its own step sequence, the RSS split, the idle points, the names sample, the removal snapshot and its checks, and the file-list mix. Its `--as-user` reads run through this file.
- **`test_pilot10m.py`:** the tests. They cover:
  - the 10M limits and floors as the 1M functions see them, and `--until` still capping each step;
  - `main()`'s wiring up to the 1M preflight: `--until` already past, the 150 GiB preflight as root, and `--min-free-gib` reaching the 1M module's check;
  - the steps the 75 GiB stop is checked before (`FLOOR_STEPS`), in `main`'s order;
  - the RSS split from `/proc`, and its sampler finding the server's child once and again when it goes;
  - the idle points' timing, and the run's deadline stopping the wait;
  - the file-list mix;
  - the reads the pilot user runs: the names sample, the job sample, the removal snapshot (mode 600, refusing an existing file or a link), the candidates and the check by join;
  - an `--as-user` read through a real child process;
  - the arguments.

  Run them from this folder with `python3 -m unittest test_pilot10m`, and the 1M driver's from `../1m` with `python3 -m unittest test_pilot`. CI doesn't run either yet.
- **`results/`:** the second PR's aggregates.
