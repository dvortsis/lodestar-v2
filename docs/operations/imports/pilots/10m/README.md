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

## Results (R3, 2026-12-16)

**Where:** testerbox, as the sheet at main `565a6a53` ran it, with the 1M run's binary.
- **Machine:** 4 cores (Intel Core i5-7400), 15 GiB of RAM, Ubuntu 26.04, kernel 7.0.0-48, Docker CE, SQLite 3.46.1.
- **Disk:** a SATA SSD writing 436 MB/s with fsync and reading 540 MB/s cold. **Every figure below is on this disk, not NVMe,** with the query client on the same 4 cores. testerbox's figures are a series of their own (r61).
- **Binary:** reused from `c0e13a60` (`lodestar 0.5.0`). Step 3's checks gave base ok, binary same and paths unchanged, so nothing was rebuilt.
- **Search index:** schema 8, tokenizer 2 (`v8-t2`).

**What it was given:** Bitmagnet input B, the first 10,000,000 torrents by the importer's own `--limit`, through the socket.

**How the run went:**
- The bench loop paused at 10:35:05Z, and the driver ran from 10:35:33Z to 12:33:17Z (7,063.5 s).
- It exited 0 with no stop, `withheld` 0 and an empty `run.err`.
- The checker found the source unchanged before and after: 12,403,806 torrents and 28,617,823 files, samples the same.
- The loop was back at 12:35:05Z. Free space went from 746 to 729 GiB over the run.
- **Operator note:** step 4 was started under a background tool that stops commands after 2 h. About 30 s in, the operator detached it by killing only its `sudo` wrapper with SIGKILL. The driver and Lodestar weren't signalled, and ran on to exit 0 with the sheet's exact command and arguments. The exit code and the run's end (12:33:17Z) are as testerbox reported them; the report doesn't say how they were captured once the wrapper was gone. The run itself shows nothing amiss: exit 0, `withheld` 0, an empty `run.err` and no gap.

**Files:**
- `results/r3-run10m.json`: the driver's aggregates, verbatim as relayed (`withheld` 0).
- `results/r3-run.json`: the identity, the step times, the checker's counts and the operator's note. The image id and binary hash are abbreviated, as at 1M.

MB here is 10⁶ bytes, as at 1M.

### Against the budgets

| Budget (source) | Line | R3 at 10M | |
|---|---|---|---|
| Import speed, end to end (IMP-4b, §0.6) | ≥ 2,000/s | **3,129.1/s** (3,195.8 s) | meets |
| Size all in (owner §1.6) | ≈ 2,300 B/torrent | **893.7 B** | meets, at this source's file-list mix |
| SQLite file / torrent index / file index (arch. §3, RX-1) | ≤ 976 / 560 / 800 B | 391.8 / 382.4 / 95.5 B | meets |
| Canonical store + torrent index (arch. §3) | ≤ 1.5 KB | 774.2 B | meets |
| Steady RSS (owner §1.6) | < 1 GB at 10M | **413 MB** at 10 min idle (child; 425 MB with the supervisor) | meets |
| Keyword search p95 (owner §1.6: 10M / 300M files, NVMe) | < 30 ms | **34.9 ms with 1 client, 78.5 ms with 4** | over the line at both (SATA; bound unsettled, below) |
| Filter-only browse p95 | < 50 ms | 4.0 / 14.9 ms | meets |
| File-level query p95 | < 150 ms | 112.9 ms with 1 client, **288.3 ms with 4** | 1 client meets; over the line at 4 (leans to CPU, unsettled; below) |
| Insights share of the UI's period (G-m5a) | ≤ 1 % | 0.007 % | meets |
| Search p95 with Insights at 30× the UI's rate | ≤ +5 % | 220.5 → 202.5 ms (−8.2 %); the Insights phase ran later, on a warmer cache, so this may understate its cost (+0.0 % at 1M) | meets |
| Removal by job provenance (§0.6) | exact, no collateral | exact at store level and by search (50 of 50; 0 of 50) | meets |
| Relevance fixture (regression only) | NDCG@10 ≥ 0.9176 | not re-run; the binary and fixture are R2's (0.9186) | unchanged |

**The pass or fail call on the gate is the runner's,** after it decides the three search rows over their lines (below). Any miss goes to the owner. **Decided after R3b and R3c:** see "Results (R3b)" and "Results (R3c)", and "The runner's calls" in each.

**Not measured,** as at 1M: typeahead, facets, regex and new torrent → searchable (an offline import has no live ingest); Insights' ingest overhead; source copies (none was made); the rebuild (G-rebuild-10M).

### Import speed

| | R3 at 10M | R2 at 1M |
|---|---|---|
| Read / overshoot | 10,000,000 / 0 | 1,000,000 / 0 |
| Leg 1 (SIGINT at 577.296 s, 4,014,000 read; paused at 4,022,000) | 577.713 s | 96.384 s |
| Leg 2 (`resume --limit 5978000`) | 809.732 s | 88.445 s |
| Gap between legs | 0.0 s | 0.0 s |
| **Write** | **1,387.444 s, 7,207.5/s** | 184.829 s, 5,410.4/s |
| Launch to `/healthz` | 1.873 s | 0.412 s |
| **Drain** (launch to searchable = stored, lag 0) | **1,808.342 s, 5,524.3/s** | 174.203 s, 5,734.6/s |
| **End to end** | **3,195.786 s, 3,129.1/s** | 359.032 s, 2,785.3/s |

- **The write ran faster per record at 10M than at 1M,** and the drain held its 1M rate within 4 %. Neither slowed with size over this range.
- **End to end is 1.56× the line.**

### The data

| What the first 10M held | Count |
|---|---|
| Read | 10,000,000 |
| Stored (new) | 9,989,748 |
| Quarantined / unverified candidates / dropped by a rule | 7,564 / 2,667 / 21 |
| **No file list in Bitmagnet** (`no_info`, legs 1 + 2) | **8,218,888 (82.19 %)** |
| Stored marked partial (`FILES_PARTIAL`) | 8,302,796 |
| `over_threshold` | 85,824 |
| Other findings: `missing_name`, `size_mismatch`, `file_malformed`, `files_incomplete` | 2,667, 2,603, 4,419, 562 |
| Files dropped / invalid | 4,419 / 0 |
| Source bytes read | 2.38 GB |

- Stored + quarantined + candidates + dropped = 9,989,748 + 7,564 + 2,667 + 21 = 10,000,000.
- **82 % had no file list,** against 85 % of the first 1M. The size per torrent depends on this mix, so it is this source's figure, not a general one.

### Size

| Bytes per torrent (9,989,748 stored) | R3 at 10M | R2 at 1M | Budget |
|---|---|---|---|
| SQLite tables | 311.0 | 299.9 | |
| SQLite indexes | 34.7 | 34.4 | |
| Provenance | 45.9 | 44.6 | |
| **SQLite file** | **391.8** | 379.1 | ≤ 976 |
| **Torrent index** (live segments) | **382.4** | 407.8 | ≤ 560 |
| **File index** (live segments) | **95.5** | 84.9 | ≤ 800 |
| Hot columns | 24.0 | 24.0 | |
| **All in** (data folder) | **893.7** | 895.7 | ≈ 2,300 |

- **Size per torrent is flat from 1M to 10M** (893.7 against 895.7 B). The torrent index fell to 68 % of its budget, with 17 live segments and nothing stale.
- **The largest SQLite objects:** `torrents` 1.23 GB, `torrent_parsed` 1.23 GB, `torrent_files` 0.60 GB, the info-hash index 0.33 GB, `import_quality` 0.24 GB.

| Other sizes | R3 at 10M |
|---|---|
| Data folder after import (before the drain) / after the drain | 3.92 GB / 8.93 GB (index 4.77 GB, SQLite 3.92 GB, hot 0.24 GB) |
| Backup before the stage (empty store) | 1.80 MB, 0.043 s |
| **Backup after import** | **3.85 GB, 23.438 s** |
| **Restore to searchable** (copy 5.922 s, reindex, start 2.764 s, drain) | **1,798.881 s** |
| Have-filter | 24.97 MB (capacity 19,979,496; 9,989,485 entries) |
| **Source restore space** (`pg_database_size`, whole database) | **36.7 GB for 12,403,806 torrents**, as at 1M |
| Free space at start / end | 746 / 729 GiB |

### Filters and the review queue

| `filter_hits` by action | Count |
|---|---|
| Demote | 587,582 |
| Hide | 286,902 |
| Quarantine | 7,564 |
| Flag | 527 |
| Drop | 21 |
| **Total** | **882,596** |

- **Hidden rows are 286,902, or 2.87 % of stored** (2.35 % at 1M).
- **The review queue's first page is full** (1,000 quarantined, with more), and 23 decisions in 30 days.

### Start and memory

RSS is the `serve --child` process unless it says "total" (supervisor plus child). Each peak row gives each part's own peak, which can fall at different moments. "File" is file-backed (`RssFile`): pages mapped from the index segments and SQLite's map, which the kernel can drop and read again. "Anon" is anonymous memory, which it can't. Shared memory was 0 throughout.

| | Child | Anon | File | Total |
|---|---|---|---|---|
| Empty store, idle | 58 MB | 22 MB | 35 MB | 70 MB |
| **Drain peak** | 1,805 MB | 688 MB | 1,232 MB | **1,817 MB** |
| Idle 1 min after searchable | 474 MB | 425 MB | 49 MB | 486 MB |
| Idle 3 min | 443 MB | 394 MB | 49 MB | 454 MB |
| **Idle 10 min (steady state)** | **413 MB** | **365 MB** | **48 MB** | **425 MB** |
| After a cold start (page cache dropped) | 974 MB | 378 MB | 596 MB | 984 MB |
| **Load peak, 1 client** | 1,652 MB | 456 MB | 1,202 MB | 1,662 MB |
| **Load peak, 4 clients** | 1,838 MB | 507 MB | 1,336 MB | **1,848 MB** |
| Load peak, 4 clients + Insights | 1,868 MB | 538 MB | 1,348 MB | 1,878 MB |
| Restore drain peak | 1,563 MB | 681 MB | 1,120 MB | 1,574 MB |

- **Steady state meets the line:** 413 MB at 10 minutes, falling from 474 MB at 1 minute. Almost all of it is anonymous; the file-backed part is released once the server is idle.
- **Peaks pass 1 GB, and are mostly file-backed.** Under load the server maps 1.2 to 1.35 GB of the 8.7 GB of index and SQLite files. The anonymous peak is 688 MB, in the drain.
- **Cold start took 3.664 s** to `/healthz` (0.948 s at 1M), and the first cold file search 668.6 ms (98.0 ms at 1M), then 74.8 ms for the same search again.

### Search

| p95 (p50) | 1 client | 4 clients | Target (owner §1.6, 10M / 300M files, NVMe) | R2 at 1M, 1 / 4 clients |
|---|---|---|---|---|
| Keyword | **34.9 ms** (11.0) | **78.5 ms** (14.6) | < 30 ms | 5.2 / 13.5 ms |
| Common token | 28.3 ms (4.5) | 20.7 ms (9.9) | | 5.9 / 11.9 ms |
| Rare token | 58.1 ms (9.9) | 104.4 ms (13.3) | | 5.0 / 10.8 ms |
| Field / browse | 4.0 ms (3.7) | 14.9 ms (6.7) | < 50 ms | 3.6 / 11.3 ms |
| File clause | 112.9 ms (71.7) | **288.3 ms** (178.7) | < 150 ms | 15.5 / 33.2 ms |
| All | 87.0 ms, 31.1 q/s | 220.5 ms, 60.1 q/s | | 12.7 ms, 179.2 q/s / 25.0 ms, 358.6 q/s |

### What bounds the three rows over their lines

Under r61, a row over its line that is bound by disk speed goes to the runner as "fail on SATA". A row bound by CPU counts as it stands. **R3 alone settles none of the three:** the driver sampled no CPU, iowait or page-fault figures. What it did record leans one way for each row, as below.

**The load ran on a cache still warming after a drop:**
- The cold-start step drops the page cache (`page_cache_dropped`). The query load followed within minutes, after a read of 1M names from SQLite (which warms part of SQLite) and 50 warm-up queries.
- The server's file-backed memory kept rising through the load: 596 MB after the cold start, 1,202 MB in the 1-client phase, 1,336 MB with 4 clients, and 1,348 MB with Insights. That shows the server touching pages it hadn't mapped. They may have come from the disk or, as minor faults, from the page cache: R3 can't tell which.
- The index (4.77 GB) and SQLite file (3.92 GB) together fit in 15 GiB of RAM, so a warm server could serve every read from memory. At 1M they were a tenth the size.
- **The third, later phase was faster still,** with the same 4 clients plus Insights: rare p95 fell from 104.4 to 62.7 ms, all-query p95 from 220.5 to 202.5 ms, file p95 from 288.3 to 272.2 ms and file p50 from 178.7 to 167.9 ms, while file-backed memory rose to 1,348 MB. That leans to a cache still warming.

**Keyword at 1 client (34.9 ms) leans to disk, a cache still warming:**
- **Its tail is long for its median:** median 11.0 ms, p95 34.9 ms, max 107.4 ms. That's consistent with some reads missing the cache.
- **Rare tokens had the highest p95 of the keyword-like classes**, 58.1 ms, 11.6 times their 1M figure. They match few postings, though not the least work: under 10 exact hits a query runs a second, stemmed pass (`STEM_FALLBACK_BELOW`, `crates/search/src/index.rs`), and each query looks its terms up in all 17 live segments. Each rare query also reaches pages no other query touched. The "keyword" row (mid-frequency tokens and common-plus-mid pairs) shares this pattern only partly, so this is indirect evidence for it.
- **Common tokens:** their median doubled from 1 to 4 clients (4.5 to 9.9 ms), which is contention, yet their p95 fell (28.3 to 20.7 ms). The 1-client tail came from something the later phase no longer had, which a warming cache explains. With 81 and 168 queries, each p95 rests on a few of them.

**File clause at 4 clients (288.3 ms) leans to CPU:**
- **The 1-client median (71.7 ms) is close to one file query's warm time** (74.8 ms, after a cold 668.6 ms). The class mixes two kinds of file query, so this is a pointer, not a measure of warm speed.
- **Its work grows with the corpus:** that median rose from 9.8 ms at 1M to 71.7 ms at 10M (7.3×).
- **One query can already use 4 search threads** (`SEARCH_THREADS`, `crates/search/src/index.rs`). With 4 clients on 4 cores, beside the client's own threads, the queries compete for CPU.
- **Median and tail rose together:** from 1 to 4 clients the median went up 2.5× and p95 2.55×, while total throughput rose only 1.93×. That's consistent with contention for the cores, though requests queuing on the disk would give similar ratios.
- **Its p95 eased only 5.6 % in the later, warmer phase** (288.3 to 272.2 ms), where rare-token p95 fell 40 %. That fits contention more than cache misses.
- **At 1 client it meets the line** (112.9 ms).

**Keyword at 4 clients (78.5 ms) is mixed:** its tail grew 2.25× from 1 client while its median grew 1.33×, so both a cold cache and contention fit.

**The owner's targets are for a synthetic 10M-torrent, 300M-file dataset on NVMe** (§1.6). R3's data had 82 % of torrents with no file list (95.5 B of file index a torrent). A file clause whose work grows with the corpus would have more to do at 300M files, which bears on that row's call.

**Throughput fell 5.8× at 1 client** from 1M (179.2 to 31.1 q/s), and 6.0× at 4 clients, for 10× the data.

**The proposal: a short diagnostic run (R3b),** for the runner to approve. R3's numbers stay the gate's record either way.
- **First, a code PR:** R3b needs driver changes, reviewed before it runs:
  - the load run cold as in R3, then again after one full warm-up pass of the same mix;
  - for each load phase:
    - the server's own CPU (`utime` and `stime`) and its major and minor page faults, from `/proc/<pid>/stat`;
    - CPU user, system and iowait for the machine, from `/proc/stat`;
    - the page cache's size;
  - a variant with the load generator at lower priority (`nice`), reported beside the unchanged run, not instead of it;
  - a flag that skips the steps R3b doesn't need (the backups, the restore, the removal and the idle wait), and a short run sheet.
- **On testerbox:** another pause of the bench loop, with preflight and the checker before and after.
  - R3's work folder was removed at clean-up, so R3b re-imports the same 10M: about 55 minutes (write 23 min, drain 30 min at R3's rates).
  - Then about 20 minutes of load phases.
  - **About 1.5 h in all with those steps skipped,** or about 2 h, as R3 took (7,063.5 s), without them.
- **What it would settle:**
  - If a warm cache brings keyword p95 under 30 ms with few major faults, that row is disk-bound, and "fail on SATA".
  - If file-clause p95 stays over 150 ms warm, with the server's CPU near the 4 cores' limit and little iowait, it is CPU-bound and counts as it stands.

### Removal by job

| | R3 at 10M |
|---|---|
| Job 2 (`overlap.py`: 500 of job 1's hashes, 500 new) | 1,000 read: 500 new, 500 merged, in 0.768 s |
| `import remove 1` | 756.329 s: 9,989,248 deleted (13,208/s), 500 kept (shared), 2,667 candidates deleted |
| Stored = searchable after, against expected | 1,000 = 1,000 = 1,000, reindexed in 537.06 s |
| Job 1's own records left in the store / membership rows left | 0 / 0 |
| Job 2's records missing from the store / its membership and quality rows | 0 / 1,000 and 1,000 |
| Job 1's sample found by `hash:` after (expected 0) | 0 of 50 |
| **Job 2's sample found by `hash:` after (expected 50)** | **50 of 50** |
| Rows a rule hides, job 1's own / shared / new | 286,892 / 10 / 180 |
| Candidates search didn't show before the removal (`not_shown_before`), job 1's own / shared / new | 3 / 7 / 22 |

- **Removal is exact at both levels.**
- **G-import-1M's diagnosis is confirmed:** with the sample calibrated against what search shows, 50 of 50 were found. The 1M miss (46 of 50) was the harness, and the 32 rows the default search left out are counted in `not_shown_before`.

### Insights

| | R3 | Budget |
|---|---|---|
| One round (overview + Fetch page), idle | 2.0 ms mean, 5.8 ms max | < 50 ms per query |
| Share of the UI's 30 s period | 0.007 % | ≤ 1 % |
| A round under four-client load | 16.1 ms | |
| Four-client p95 with a round every second (30× the UI) | 220.5 → 202.5 ms (keyword 78.5 → 77.9, file 288.3 → 272.2); it ran after the 4-client phase, on a warmer cache, so this may understate Insights' cost (+0.0 % at 1M) | +≤ 5 % |

### For the 50M stage

- **Memory peaks:** 1.85 GB total under 4-client load (1.88 GB with Insights) and 1.82 GB in the drain, mostly file-backed (1.34 and 1.24 GB). Steady state is 413 MB. At 50M, measure whether the anonymous part (688 MB at its drain peak) stays well under 1 GB.
- **The file-list mix:** 82 % had no file list here. The size per torrent depends on it, so report it at every stage.
- **Search throughput scaling:** 31 against 179 q/s at 1 client, from 1M to 10M. R3b, if approved, says how much of that is a cold cache.
- **The three search rows over their lines:** the runner's call, after R3b or from the evidence above.
- **Cold start:** 3.7 s to `/healthz` and 669 ms for the first cold file search, both rising with size.

## R3b: the diagnostics run

**Why:** R3 put three search rows over their lines: keyword p95 at 1 and 4 clients, and file-clause p95 at 4 clients. It recorded no CPU, iowait or page faults, so it couldn't say whether each was bound by disk or by CPU ("What bounds the three rows over their lines"). R3b runs the same import and the same query load again, cold and then warm, and samples what R3 didn't.
- **R3 stays the gate's record** (runner). R3b's figures go in as diagnostics only: they classify the three rows and replace nothing.
- **Under r61,** a row bound by disk speed goes to the runner as "fail on SATA", and a row bound by CPU counts as it stands.

**The driver is `diag10m.py`,** a thin layer over `pilot10m.py`: the same preflight, isolation, unprivileged runner, write legs, drain, cold start and query mix (the same seeds). It skips the backups, the restore, the removal and the idle wait (runner). After the drain it runs:

| Phase | What | Report key |
|---|---|---|
| Cold start | Stop, drop the page cache, start, the file search twice, then the 1M-name sample that builds the query mix, as R3 did | `cold` |
| Cold | R3's three phases, 20 s each: 1 client, 4 clients, 4 clients with Insights. **Each on a restarted server after a page-cache drop** | `cold_phases` |
| Warm-up | One full pass of the query mix (2,100 queries), one client, on the last cold phase's server | `warmup` |
| Warm | The same three phases again, **each on a restarted server, the page cache kept** | `warm_phases` |
| Warm, client at nice 10 | The 4-client phase once more, with the query client at nice 10, on a restarted server. It runs after the unchanged phases, never in their place (runner), and only if 13 minutes of the run are left. Otherwise it's recorded as skipped | `warm_nice_phases` |

**Before every measured phase** (runner, B1 and I1):
- **The server restarts,** so the phase starts with empty in-process caches. That covers:
  - the result cache (every first page that isn't a `file:` search, up to 512 for 600 s; `crates/search/src/cache.rs`);
  - the file clauses' id sets (`FileSetCache`, `crates/search/src/files.rs`: 4,096 entries, no expiry; all 300 `file:(ext:flac size:>50MB)` queries share one clause);
  - the index readers.

  Cold phases drop the page cache before the restart; warm ones don't.
- **A refused cold-start search** is recorded (`cold.first_file_search_error`, `second_same_error`: status and code), and the run goes on.
- **Then the prelude:** login and the mix's first 50 queries, as R3 had. An HTTP error in one of those queries doesn't end the run (one in the login does): it's recorded and the next query runs. The phase's `prelude` holds `queries`, `errors` (each with `index`, the query's place in the mix, `status` and `code`; never the query). `code` is the server's `error.code` from its own error shape, `other` for any other error body or an answer that isn't JSON, `no_answer` for a timeout or reset from a server still running (`status` null), or null when the body names no error. The phase's `prelude` also holds `by_code` (counts by code, or `http_<status>` when there's none) and `failed`. With more than 10 % of the queries in error, `failed` is true, the phase isn't measured (its entry holds only `failed: "prelude"`, `prelude` and `restart`), its rows read "unsettled", and the run goes on. After every phase has run and the report is written, such a run has `result` `"failed"` and `failed_phases`, and **exits non-zero**. A 401 or 403 (a broken login), a server that has exited, the time running out or a stop signal stops the run at once; `prelude_at_stop` holds what was recorded.
- **Then a quiet check:** the server's own CPU over 5 s windows, until it's under 0.05 cores, waiting up to 10 minutes. That catches index merges left after the drain, and a restart's own clean-up. A phase that wasn't quiet in time is recorded as such and still runs, but the rule gives its rows "unsettled".

**What each phase samples,** from `/proc` only, every second (`--interval`, never under 1 s; runner):
- **The server's own CPU, page faults and storage reads:** `utime`, `stime`, `minflt` and `majflt` from `/proc/<pid>/stat`, and `read_bytes` from `/proc/<pid>/io`, of `serve --child`. Its CPU is reported in cores (CPU seconds per second), and its major faults and bytes read per query.
- **The client's CPU:** the driver's own, from `/proc/self/stat`. The query client is the driver's threads.
- **The machine:** busy and iowait shares of all CPU time, from `/proc/stat`, over the phase and the highest one-second iowait.
- **The one-interval maxima** (iowait and server cores) leave out the last step when `stop()` cuts it under half an interval.
- **The page cache:** `Cached` at the phase's start and end, and `MemAvailable`, from `/proc/meminfo`.
- **Latency and RSS,** as R3: p50 and p95 per class, and the RSS split.

No tool is installed on testerbox for this (runner).

**What the restarts leave:**
- **The same queries open every phase.** Each phase replays the mix from its start, so its first queries are the 50 the prelude just ran, and they find the caches the prelude filled. In a cold phase, the prelude's 50 queries also warm part of the page cache before the phase begins. Both are residuals, the same in every phase.
- **Fault, read and CPU figures are the phase's,** all query classes together. A `keyword_4` verdict can therefore be driven by the file queries' reads in the same 4-client phase.

### The rule

Written down before the run (runner), and coded in `classify`. For each of the three rows, from the unchanged phases (1 client for `keyword_1`, 4 clients for `keyword_4` and `file_4`). **Both the cold and the warm phase must have passed their quiet check,** or the row is unsettled.

| Verdict | When |
|---|---|
| **Disk** ("fail on SATA", the runner's call) | Cold p95 at or over the line, as in R3 (30 ms keyword, 150 ms file clause), then warm p95 under it. Also: few major faults while warm (at most 0.1 a query), and the cold phase visibly reading from disk, with at least 1 major fault a query and at least 10 times the warm phase's. |
| **CPU, 4 clients** (counts as it stands) | Warm p95 still at or over the line, few major faults while warm (at most 0.1 a query), little iowait (≤ 5 % of CPU time), and the machine saturated (busy ≥ 90 % of CPU time) with the server its main user (at least 60 % of that busy time). |
| **CPU, 1 client** (counts as it stands) | Warm p95 still at or over the line, few major faults while warm, little iowait, and the server using at least 0.9 cores itself. One client can't saturate 4 cores (runner, I3). |
| **Unsettled** | Anything else, including a phase with no successful query in the row's class. The row stays an owner question. |

- **Both tests apply to all three rows** (runner approved). The runner's lines named the disk test for keyword and the CPU test for the file clause.
- **Why the cold phase must show major faults:** a faster phase isn't proof of the page cache, since in-process caches warm too. The restarts empty them, and the rule also asks for the cold phase's disk reads to be seen, not inferred. The bytes read per query are in the evidence beside the faults.
- **"CPU near the 4 cores' limit" is read as machine saturation, with the server its main user** (runner approved). The query client shares the cores and takes up to about one, so the server alone can't reach four. The evidence carries the server's and the client's cores beside the shares.
- **The disk verdict needs the cold phase over the line,** as R3 was: warming can only explain a row that was slow cold. The sandbox rehearsal, where nothing was over a line, showed the need.
- **The cold phases are reported beside** the warm ones, with their faults and reads, so the runner can see what warming changed.
- **The nice variant is evidence, not a verdict:** if the 4-client rows improve with the client at lower priority, the client's share of the cores was part of their latency. The classification is settled before it runs.

### Time limits and disk

**The whole run: 2.5 hours hard,** from the end of step 1 to the end of step 6 (runner). Expect about 1 h 15 min.

| Step | Limit | Expected (R3's figure) |
|---|---|---|
| 1. Pause the bench loop | 60 min, including waiting for a running job | 1 min |
| 2. Checker | 15 min | seconds |
| 3. Reuse checks | 15 min | seconds |
| 4. The driver as a whole | 2 h 15 min, and `--until` | about 1 h 5 min |
| ‑ write, each leg | 1 h | 23 min together |
| ‑ drain | 1 h | 30 min |
| ‑ each measured phase: restart, prelude, quiet check, 20 s of load | quiet check 10 min at most | about 1 min each, 7 in all |
| ‑ the warm-up pass | (inside `--until`) | 1 to 2 min |
| ‑ any other command or read | 30 min | seconds to minutes |
| 5. Checker again | 15 min (reserved) | seconds |
| 6. Clean up and resume | (reserved in the same 15 min) | 5 min |

- **`--until`** is step 1's time plus 2.5 h, less 15 minutes for steps 5 and 6.
- **The worst case still fits.** At R3's write and drain (53 min), even if each of the six phases the rule reads waited the full 10 minutes to be quiet (plus a minute's restart and its 20 s), the driver would need 2 h 6 min (7,560 s) of its 2 h 15 min. The nice variant runs only if its own worst case still fits (13 minutes left). `test_diag10m.Limits` checks both.
- **The backstop** stops the job and leaves the bench loop resumable (runner): at 2 h 30 min it signals the driver to stop and clean up, kills what's left of it and the pilot user's processes, and removes the pause flag.
- **Disk:** the same floors as R3 (150 GiB at preflight, 75 GiB before the write and the drain). R3b keeps only the data folder, about 9 GB, with no backup or restore copy.

### Steps

Run R3's steps with these changes. Everything else, the rules, the stop rules and the clean-up included, is R3's.

**Step 0.** `R="${BASE:?}/report10m-r3b"`, a new folder. `report10m` stays as R3 left it.

**Step 1.** The pause is R3's. The clock and the backstop differ:

```sh
date -u +%FT%TZ > "$R/paused"
echo $(( $(date +%s) + 9000 - 900 )) > "$R/until"          # 2.5 h, 15 min kept for steps 5 and 6
systemctl reset-failed pilot10m-r3b-stop.timer pilot10m-r3b-stop.service 2>/dev/null || true
systemd-run --on-active=2h30m --unit=pilot10m-r3b-stop sh -c \
  'pkill -INT -f "diag10m[.]py"; sleep 60; pkill -KILL -f "diag10m[.]py"; pkill -KILL -u lodestar-pilot; rm -f /etc/lodestar-bench/paused'
systemctl list-timers pilot10m-r3b-stop.timer --no-pager    # one timer, left ≈ 2h 30min
```

- **`diag10m[.]py`** matches the driver's command line but not the backstop's own, so `pkill` can't stop the backstop before it removes the flag.

**Step 2.** R3's checker, into `$R/check-before.json`.

**Step 3.** R3's step 3, into `$R`, from a new worktree `$BASE/src-r3b`: the same three checks, and reuse, or rebuild, as they say. Run `test_diag10m` too:

```sh
cd "$BASE/src-r3b/docs/operations/imports/pilots/10m" && python3 -m unittest test_diag10m test_pilot10m 2>&1 | tail -3
```

**Step 4.** The driver:

```sh
cd "$BASE/src-r3b/docs/operations/imports/pilots/10m"
SOCK=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-socket)
SEC=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-secrets)
date -u +%FT%TZ > "$R/run-start"
unshare --net --mount --propagation private \
  python3 -I diag10m.py --bin "$(cat "$R/binary-path")" --work "$BASE/work" --user lodestar-pilot \
    --until "$(cat "$R/until")" --pg-socket "$SOCK" --pg-password-file "$SEC/reader_pw" \
  > "$R/run.json" 2> "$R/run.err"
echo "exit $?"; date -u +%FT%TZ > "$R/run-end"
```

The defaults are R3's (`--limit 10000000`, `--pause-at 4000000`, `--load-secs 20`, `--names-sample 1000000`) and `--interval 1`. Don't change them. **Run it in the foreground,** with nothing that stops commands on its own after a time.

**Expected:** exit 0, an empty `run.err`, and in `run.json`:
- no `stopped` key, and `withheld` 0;
- `import.read` 10,000,000, and `drain.stored` equal to `drain.searchable`;
- each measured phase with `quiet.quiet` true, and `prelude.errors` empty (anything there is a finding);
- `cold.first_file_search_error` and `cold.second_same_error` null, and `warmup.errors` 0 (anything else is a finding: neither ends the run or changes its exit code);
- no `errors_<status>` key in any load phase: a phase's p95 covers only its successful queries, so with one there, its p95 can't be read as the row's figure;
- **no phase has `failed`,** and there's no `result` or `failed_phases` key;
- a `classification` with a verdict for each of `keyword_1`, `keyword_4` and `file_4`.

**Step 5.** R3's checker again, into `$R/check-after.json`, and the comparison.

**Step 6.** R3's clean-up, with three substitutions: `diag10m[.]py` in place of `pilot10m.py` in the driver check and both `pkill -f` lines, so they see this driver; `src-r3b` in place of `src10m`; and the `pilot10m-r3b-stop` timer in place of `pilot10m-resume`. Keep `$R`.

### Report template

```text
G-import-10M R3b report, testerbox
Started / paused / resumed (UTC):     …Z / …Z / …Z
Run (UTC):                            …Z to …Z
Sheet commit / binary:                <40 hex> / reused c0e13a60 | rebuilt <sha> (no: <check>)
Checker before / after:               pass / pass; torrents <n> / <n>; samples same|CHANGED
Prelude errors, by code:              <none|phase: code n>; phases failed: <none|the names>
Run:                                  exit <n>; withheld <n>; stopped: <none|the stopped line>
  read / write / drain:               <n> / <s> / <s>
  classification:                     keyword_1 <disk|cpu|unsettled>; keyword_4 <…>; file_4 <…>
  keyword p95 1 client, cold / warm:  <ms> / <ms>; major faults a query <n> / <n>
  keyword p95 4 clients, cold / warm: <ms> / <ms>; major faults a query <n> / <n>
  file p95 4 clients, cold / warm:    <ms> / <ms>; busy / server share / iowait <x> / <x> / <x>
  bytes read a query, keyword_4 cold / warm: <n> / <n>
  quiet checks:                       all quiet | <which phases not, and their last cores>
  warm, client at nice 10, 4 clients: keyword p95 <ms>, file p95 <ms> | skipped (time)
  page cache, cold start / end:       <GB> / <GB>
Stops or findings:                    <none | what, in counts and times only>
```

**Attach** `run.json` after checking that `withheld` is 0.

### Rehearsal (not a measurement)

`diag10m.py` was run end to end in the cloud sandbox, on main `04538300`, before the sheet went to testerbox. It used the 10M sheet's rehearsal set-up: smoke's synthetic 100k Bitmagnet source, `--limit 90000 --pause-at 30000 --names-sample 20000`, and floors of 20 and 10 GiB.
- **Exit 0, `withheld` 0, an empty `run.err`,** and no `lodestar-pilot` process left. It took 3 min 31 s.
- **Every phase ran and was sampled,** 22 samples a 20 s phase at the 1 s interval. That covers the warm-up pass (2,100 queries, no errors) and the two nice phases.
- **The sandbox's rows were all far under their lines,** cold and warm, so they test the procedure and not the rule. The first run gave them "disk", which led to the rule's cold conditions (above).
- **After the self-review's fixes,** a second run exited 0 the same way, in 3 min 29 s, with all three rows "unsettled", as the rule now gives for rows that were never over their lines.
- **After the runner's review** (a restart and a quiet check before every phase, storage reads, the nice variant at 4 clients), a third run exited 0 the same way, in 4 min 24 s.
  - Every phase restarted its server: the cold ones after a drop.
  - Every quiet check passed within 10 s.
  - The cold phases read 612 to 1,328 bytes a query from storage, and the warm ones none.

## Results (R3b, 2026-12-16)

**R3 stays the gate's record.** R3b's figures are diagnostics: they classify R3's three search rows over their lines, by the rule written down before the run ("The rule", above).

**Where:** testerbox, as the R3b sheet at main `3a1e538b` ran it. Same machine and SATA SSD as R3.
- **The binary was rebuilt at `3a1e538b`,** not R3's `c0e13a60`. Step 3's base and binary checks passed, but the paths check listed 20 files beyond #1506's four, all companion code: `crates/api` companions, DTO errors and `error.rs`; `crates/companions`; and `crates/lodestar`'s companion wiring. Nothing under search, store or import changed.
- **The rebuild** (6 min 28 s) went to `bin/lodestar10m`, so the 1M binary and its records are untouched. It is `lodestar 0.5.0`, with search schema 8 and tokenizer 2.

**How the run went:**
- The bench loop paused at 13:36:56Z, and the driver ran from 13:43:59Z to 14:51:53Z (4,074.4 s).
- It exited 0 with no stop, `withheld` 0 and an empty `run.err`. Every quiet check passed.
- The checker found the source unchanged before and after, with the same samples as R3.
- The loop was back at 14:53:56Z.
- **Step 4 departed from the sheet's "run it in the foreground":** it ran as a `systemd-run` unit (`r3b-driver`), the sheet's command verbatim in a root script, so that no tool's time limit applied. The reported exit 0 and the run's end are as testerbox gave them; the report doesn't say how they were captured, or what limits the unit set. The run itself shows nothing amiss: `withheld` 0, an empty `run.err` and every phase sampled. The runner accepts the departure as a fact: a systemd unit with no time limit meets the sheet's intent.

**Files:**
- `results/r3b-run10m.json`: the driver's aggregates, verbatim in content as relayed (`withheld` 0), printed in the driver's own format (indent 1, sorted keys), as R3's was.
- `results/r3b-run.json`: the identity, the step times, the checker and the operator's note. The hashes are abbreviated, as for R3.

### A second import sample

| | R3b | R3 |
|---|---|---|
| Read / overshoot | 10,000,000 / 0 | 10,000,000 / 0 |
| Write (legs 577.692 + 803.852 s; R3 577.713 + 809.732 s) | 1,381.544 s, 7,238.3/s | 1,387.444 s, 7,207.5/s |
| Drain | 1,799.870 s | 1,808.342 s |
| **End to end** | **3,143.3/s** | 3,129.1/s |
| Stored / no file list (`no_info`) | 9,989,748 / 8,218,888 | the same |

The binary differs from R3's only in companion code and #1506's worker-mode files. The API's shared error type changed only on error responses; nothing under search, store or import changed; and `Cargo.lock` is unchanged. So this is a second sample of R3's import, within 0.5 % of it. R3's figures remain the record.

### The classification

| Row (line) | Cold p95 | Warm p95 | Warm major faults a query (cold) | Warm machine busy / server share / iowait | Warm server cores | **Verdict** |
|---|---|---|---|---|---|---|
| Keyword, 1 client (30 ms) | 30.8 ms | **8.8 ms** | 0.0 (8.315) | 0.687 / 0.965 / 0.0 | 2.65 | **disk** |
| Keyword, 4 clients (30 ms) | 84.2 ms | **57.7 ms** | 0.0 (6.021) | 0.938 / 0.975 / 0.0 | 3.64 | **cpu** |
| File clause, 4 clients (150 ms) | 214.2 ms | **230.9 ms** | 0.0 (6.021) | 0.938 / 0.975 / 0.0 | 3.64 | **cpu** |

Re-running `classify` on the relayed phases gives the same verdicts.

- **Keyword at 1 client is disk-bound.** Cold, after a page-cache drop, it read about 945 KB a query from storage with 8.3 major faults a query. Its p95 was 30.8 ms, just over the line (R3 34.9 ms). Warm, it read nothing, and p95 fell to 8.8 ms.
- **Keyword and the file clause at 4 clients are CPU-bound.** Warm, with no storage reads, no major faults and no iowait, they stay over their lines. The machine was 94 % busy, 97.5 % of that the server itself (3.64 cores), and the client 0.09 cores. That CPU evidence is the whole phase's, shared with the file queries running alongside keyword's, which is why the next slice covers fairness between concurrent queries.
- **Lowering the client's priority didn't help** (59.6 and 237.4 ms for keyword and the file clause with the client at nice 10, against 57.7 and 230.9). The client's share of the cores isn't what holds them up.
- **Warming made the file clause no faster:** 214.2 ms cold against 230.9 warm. The disk isn't what holds it: warm, with no reads, it was no faster.

### Other figures

| | Cold | Warm |
|---|---|---|
| Throughput, 1 client / 4 clients | 36.5 / 66.6 q/s | 50.1 / 69.0 q/s |
| File clause p50, 1 client / 4 clients | 55.7 / 144.3 ms | **52.7 / 148.3 ms** |
| Rare token p95, 1 client / 4 clients | 36.0 / 95.1 ms | 7.0 / 46.5 ms |
| Page cache, start / end of the 4-client phase | 5.63 / 6.55 GB | 6.65 / 6.65 GB |
| Search p95 with Insights every second (4 clients), against without | 174.4 → 176.6 ms (+1.3 %) | 179.4 → 180.8 ms (+0.8 %) |

- **The file clause's 4-client median is 2.8 times its 1-client one** (148.3 against 52.7 ms warm). Four file queries compete for the cores, and one file query can take all four search threads (`SEARCH_THREADS`) while keyword queries wait.
- **Insights:** R3's "meets" stands (runner). R3b's restarted phases support it: all-query p95 was +0.8 % warm and +1.3 % cold with an Insights round every second, one 20 s sample each. But the file clause's own p95 rose 5.6 % warm (230.9 → 243.9 ms). R3's caveat stays open, and the re-measure after the search slice checks it again (runner).
- **The cold start was 3.505 s**, and the first cold file search 599.2 ms (84.7 ms again). The warm-up pass ran 2,100 queries with no errors in 41.4 s. Each quiet check waited 85 to 95 s, ending at 0.000 to 0.044 cores. Free space went from 745 to 737 GiB.

### The runner's calls

The runner's, under owner-decisions §2.26 and r61's SATA rule (`docs/decisions/2026-12-16-G-import-10M-r3b-results.md`):
- **Keyword p95 at 1 client** is disk-bound: "fail on SATA", and **it doesn't count against the gate.** Warm it's 8.8 ms; the miss is a cold page cache on a SATA disk.
- **Keyword p95 at 4 clients (57.7 ms warm) and file-clause p95 at 4 clients (230.9 ms warm)** are CPU-bound, and **count as they stand.**
- **So G-import-10M is not passed on search.** Its import, size, memory, cold-start, restore and removal rows pass as R3 recorded them.
- **Next:** a search CPU slice, launched by the runner. It looks at the file clause's CPU cost, and at fairness between concurrent queries on 4 cores. Then a re-measure on testerbox with this driver's warm phases. The gate stays open until then.

### For the 50M stage

R3's watch items stand ("For the 50M stage", above), with one added:
- **The file clause's contention:** its 4-client median is 2.8 times its 1-client median (148.3 against 52.7 ms warm). That's contention, and it grows with the share of torrents that have file lists.

## Results (R3c, 2026-12-17)

**R3c re-measures R3's three search rows** after the search slices R3b led to (#1518, X-search-load-10m; #1519, its follow-up). It runs R3b's section unchanged at main `32266327` (#1518's merge), with its own folders, binary and timer (runner's inbox entry, 2026-12-17T00:55Z). R3 stays the gate's record for every other row.

**Where:** testerbox, the same machine and SATA SSD as R3 and R3b.
- **The binary was rebuilt at `32266327`** into `bin/lodestar10m-r3c`. Step 3's base and binary checks passed, and the paths check listed 48 files beyond #1506's four, 13 of them under `crates/search`. The rebuild took 6 min 29 s. It is `lodestar 0.5.0`, with search schema 8 and tokenizer 2.
- **#1519 isn't in this binary.** Step 3 had started when the runner's later entry offered its merge (`102d70e8`), and that entry let a started run carry on. #1519 changes how the search cache evicts segments past 64 and how nested passes over one query share their joins. The runner accepts R3c's figures for the code with it (below).

**How the run went:**
- The bench loop paused at 00:46:51Z, and the driver ran from 00:53:50Z to 02:01:10Z (4,040.3 s).
- It exited 0 with no stop, `withheld` 0 and an empty `run.err`. Every quiet check passed, waiting 85 to 95 s and ending at 0.002 to 0.046 cores.
- The checker found the source unchanged before and after, with the same samples as R3.
- The loop was back at 02:01:59Z. Free space went from 744 to 736 GiB.
- **Step 4 ran as a `systemd-run` unit** (`r3c-driver`), the sheet's command verbatim in a root script that writes the exit code and the run's end after it, with no runtime limit. That's how the R3c entry allowed it.

**Files:**
- `results/r3c-run10m.json`: the driver's aggregates, verbatim in content as relayed (`withheld` 0), printed as R3b's was. Re-running `classify` on its phases gives the same result.
- `results/r3c-run.json`: the identity, the step times, the checker and the operator's notes.

### The three rows

| Row (line) | R3 | R3b cold / warm | **R3c cold / warm** | R3c verdict |
|---|---|---|---|---|
| Keyword, 1 client (30 ms) | 34.9 ms | 30.8 / 8.8 ms | **24.3 / 8.7 ms** | under the line |
| Keyword, 4 clients (30 ms) | 78.5 ms | 84.2 / 57.7 ms | **25.4 / 20.9 ms** | under the line |
| File clause, 4 clients (150 ms) | 288.3 ms | 214.2 / 230.9 ms | **40.6 / 39.6 ms** | under the line |

- **Every row is under its line, cold and warm.** `classify` gives "unsettled" for each, as the rule does for a row that was never over its line in the phases it reads. Its disk and CPU verdicts only explain a miss, and there is none.
- **Cold here means a restarted server after a page-cache drop:** every in-process cache is empty, and the page cache too. Cold, the 4-client phase read about 229 KB a query from storage with 2.1 major faults a query; warm, it read nothing.
- **The machine wasn't saturated:** 76 % busy at 4 clients warm, 92 % of it the server (2.77 cores) and 0.26 cores the client, with no iowait. R3b was 94 % busy with the server at 3.64 cores.
- **With the client at nice 10,** keyword and the file clause at 4 clients were 21.2 and 39.6 ms, the same as without.

### Other figures

| | R3c cold | R3c warm | R3b warm |
|---|---|---|---|
| Throughput, 1 client / 4 clients | 80.5 / 227.2 q/s | **119.0 / 243.2 q/s** | 50.1 / 69.0 q/s |
| File clause p50, 1 client / 4 clients | 17.5 / 26.1 ms | 13.1 / 25.4 ms | 52.7 / 148.3 ms |
| File clause p95, 1 client | 31.5 ms | 19.7 ms | |
| Rare token p95, 1 client / 4 clients | 37.5 / 25.4 ms | 7.1 / 17.7 ms | 7.0 / 46.5 ms |
| Field / browse p95, 1 client / 4 clients | 6.7 / 14.8 ms | 3.9 / 14.2 ms | |
| All queries p95, 4 clients | 35.6 ms | 33.6 ms | |
| Page cache, start / end of the 4-client phase | 5.74 / 6.78 GB | 6.79 / 6.79 GB | 6.65 / 6.65 GB |

- **Insights:** with an Insights round every second at 4 clients, all-query p95 went from 33.6 to 34.0 ms warm (+1.2 %) and from 35.6 to 35.8 ms cold (+0.6 %). The file clause's own p95 went from 39.6 to 39.4 ms warm and from 40.6 to 41.6 ms cold (+2.5 %). Each is within the +5 % line, so R3's Insights caveat is closed (runner). Of the other classes, only rare tokens' p95 rose more than 5 %, cold (25.4 → 26.9 ms, +5.9 %; warm +1.1 %), in one 20 s sample. The line is on all-query p95.
- **The cold start was 3.503 s,** and the first cold file search 712.1 ms (18.2 ms again).
- **The warm-up pass** ran 2,100 queries with no errors in 16.7 s (R3b 41.4 s).
- **The import** was a third sample of R3's: write 1,380.005 s (7,246.3/s), drain 1,800.086 s, end to end 3,144.6/s, 9,989,748 stored and searchable. R3's figures remain the record.

### Memory under load

RSS as in R3's "Start and memory" (MB is 10⁶ bytes). Each peak gives each part's own peak. Anon and File here are supervisor plus child (`total_anon`, `total_file`); R3's table there gives the child's.

| Load peak | Anon | File | Total |
|---|---|---|---|
| 1 client, cold | 423 MB | 1,512 MB | 1,931 MB |
| 4 clients, cold | 473 MB | 1,658 MB | 2,117 MB |
| 4 clients with Insights, cold | 478 MB | 1,660 MB | 2,128 MB |
| 4 clients, warm | 446 MB | 1,675 MB | 2,116 MB |
| R3, 4 clients | 511 MB | 1,342 MB | 1,848 MB |

- **The peak under load is higher than R3's, and the rise is file-backed:** pages of the index the server maps and the kernel can drop. Anonymous memory is about R3's.
- **The 1 GB line is the steady state, idle** (owner §1.6). R3c's profile has no idle wait, so R3's 413 MB at 10 minutes stands. #1518's cross-search cache adds at most 8 MB to it.

### The runner's calls

The runner's, under owner-decisions §2.26 (`docs/decisions/2026-12-17-G-import-10M-r3c-results.md`):
- **The three search rows meet their lines** at 10M on SATA, cold and warm.
- **G-import-10M passes.** Import, size, memory, cold start, restore and removal pass as R3 recorded them, and search as R3c measured it.
- **#1519 isn't re-measured.** It changes only how one cache entry evicts segments past 64, and how passes nested within one query share their joins. The runner accepts R3c's figures for the code with it; the next measured run on testerbox includes it.
- **Relevance:** R3c's binary is #1518's merge, which passed CI's required relevance check (§8), so the regression row holds.

### For the 50M stage

R3's and R3b's watch items stand, with two changes:
- **The file clause's contention** is much smaller: its 4-client median is 1.9 times its 1-client one warm (25.4 against 13.1 ms), from 2.8 times in R3b.
- **File-backed memory under load** grows with the index: 1.67 GB at 10M. The kernel can drop it, but the 50M stage reports it beside the steady state.

## Files

- **`pilot10m.py`:** the driver. It imports `../1m/pilot.py` (and through it `../smoke/smoke.py`) and `../1m/overlap.py`, and reuses their safety and measuring parts unchanged. It sets the 10M limits and floors on the 1M module, and adds its own step sequence, the RSS split, the idle points, the names sample, the removal snapshot and its checks, and the file-list mix. Its `--as-user` reads run through this file.
- **`diag10m.py`:** R3b's driver ("R3b: the diagnostics run"). It imports `pilot10m.py` and adds the cold, warm-up, warm and nice phases, the `/proc` sampling and the decision rule (`classify`).
- **`test_diag10m.py`:** its tests: the `/proc` readers (a process name with spaces and parentheses included), a phase's cost in cores, shares and faults, the sampler (its 1 s floor, a sample each interval with a fake clock, and the short tail left out), the nice variant (inherited by the client's threads, and the driver's own put back after a stop), each verdict of the rule at its edges with the cold-read condition, the prelude (a 503 counted and passed over, the 10 % line, codes and the scrub, a failed phase), the stops at the run's end (in a prelude, a server's stop, the quiet wait and the warm-up), a refused cold search, `main()`'s sequence with every heavy step faked (nothing skipped runs, and the phases come cold, warm-up, warm, then nice), the arguments and the limits. Run them with `python3 -m unittest test_diag10m`.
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
- **`results/`:** R3's aggregates (`r3-run10m.json`, verbatim) and run record (`r3-run.json`), R3b's (`r3b-run10m.json`, `r3b-run.json`) and R3c's (`r3c-run10m.json`, `r3c-run.json`).
