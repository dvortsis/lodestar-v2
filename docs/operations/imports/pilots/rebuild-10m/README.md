# G-rebuild-10M: the blue/green search rebuild at 10M on testerbox

This is the run sheet for the second part of build-plan §0.6's 10M stage (I4b, "The 10M stage has two parts"): **a real blue/green rebuild of a released-format index at 10M**, on the owner's own data.
- Another session runs it at testerbox's console, step by step.
- It reports back through the runner.
- The results go into this README in a second PR: r4's are under "Results (r4, 2026-12-17)".

**What it measures is a v0.5.1 user's upgrade** (runner, step 0):
- **The old binary is v0.5.1** (tag `v0.5.1`, `12cd25ca`), the last release before SB-6. It writes search index **v5-t1** and store migration **12**.
- **The new binary is main** at a recorded commit: search index **v8-t2** and store migration **21** when this sheet was written. Step 3 records both numbers from the commit it builds.
- **"v5 → current".** The gate's text says v5 → v6, and the build plan says a released user rebuilds v5 → v7. Main has since moved to v8-t2 (`group_key`, schema v8). A user always rebuilds straight to the current version, so this run measures that, plus the store migrations on the first start.
- **An initial indexing pass on a fresh store is not blue/green evidence.** Here the old binary writes the old index, and the new binary rebuilds it in place on a copy while the old one serves.

It reuses G-import-10M's run (`../10m/README.md`): the same rules, isolation, user, source and seeds. What differs:
- **Two binaries,** both built at step 3.
- **The driver is `rebuild10m.py`,** a thin layer that imports `../10m/pilot10m.py` (and through it the 1M and smoke drivers) and `../10m/diag10m.py` (see "Files").
- **v0.5.1's importer** takes the PostgreSQL password only inside a URL on its command line. The reader's standing password must never go there, so the driver rotates the reader role's password for that one import and puts it back (below).
- **The limits are 9 h for the run** (10 h for run 1, 17 h for run 2; below), and the disk check is sized for two full data folders, a backup and a fresh index.

## Rules for this run

testerbox's standing limits, as at 10M (`../10m/README.md`, "Rules for this run"). Every step keeps them.

- **Reports: counts, times and sizes only.** Never a torrent name, info hash, file path, raw log, database or binary.
  - The driver puts only aggregates in its JSON and scrubs it as at 10M: anything shaped like an info hash, or equal to a query word, the rule's word or the leg password, becomes `[withheld]`. `withheld` counts them and should be 0.
- **No network.** No crawl, VPN or DHT. The driver and Lodestar run in a network namespace holding only `lo`; PostgreSQL is reached only through the `bitmagnet-socket` volume, bound read-only. Step 3's builds and `git fetch` are the only network use.
- **Lodestar never runs as root** (r61). Every `lodestar` command, and every read of its files, runs as `lodestar-pilot` through `setpriv`, as at 10M. Root never opens, copies or measures anything under `work/run`; root's disk sampling uses `statvfs` on the file system only.
- **A failed preflight check is a stop.** No permission is loosened to get past one.
- **The originals stay read-only.** `bitmagnet-restore` keeps running. The one change made to it is the reader role's password, for the old import only, put back exactly (below).
- **A gap is a stop. Never stitch runs.** The two planned interruptions (step 4, S6) are part of the one job. Anything else that interrupts the run ends it: go to step 6 and report.
- **Times are UTC throughout:** `date -u +%FT%TZ`.

### The reader's password (runner, step 0)

v0.5.1's `lodestar import-bitmagnet` takes `postgresql://user:password@host/db` on its command line, which other users on the machine can read in `/proc`. The restore's `pg_hba.conf` admits only `bitmagnet_reader` (and `postgres` by peer), so a separate role can't log in without changing it. So, for the old import only, the reader's password is rotated and put back (runner, step 0). `pg_hba.conf`, the role and its grants stay exactly as they are.
1. **First, the standing password must log in.** If it doesn't, the run stops with nothing changed.
2. **A leg password** comes from the operating system's random source (`secrets.token_hex`). It's held in memory only: never in a file, log or report.
3. **The driver sets it** as PostgreSQL's admin (`docker exec -i -u postgres bitmagnet-restore psql`), with the SQL on stdin and statement logging off for the session. It sends only the password's SCRAM verifier, computed in the driver, so the plain password never reaches the server or its logs. It reaches only v0.5.1's command line, for the length of one import.
4. **Straight after the import, on every exit path,** the standing password is put back by re-running the restore's own `reader-role.sql`, which sets it from the restore's secret file, inside the container. The driver does it in its `finally`, which every stop reaches: SIGINT, and SIGTERM (a stopped unit, a shutdown) and SIGHUP (a closed console), which it turns into a stop. Step 6 always does it again, and so does the backstop timer, in case the driver was killed outright. The driver never reads the standing password.
5. **Then both ways are checked,** inside the container, with no password on any command line: the standing password logs in (read from the secret file there), and the leg password is refused (sent on stdin).
6. **The report says** `reader: rotated true, restored true` ("reader password restored: yes"). **`restored` false is a stop.**

The 10M flow's password copy isn't made (the preflight gets an empty file), and the catch-up import reads no PostgreSQL. The checker (steps 2 and 5) reads the standing password as at 10M.

**The driver reaches Docker** through a bind of the Docker socket into a new root-only folder under `/root`, made in the driver's own mount namespace before `/run` is hidden. Preflight checks that the pilot user can't reach it.

**If testerbox's session must ask the owner** to approve the rotation, that's the owner's call there. A refusal isn't worked around: it's reported to the runner (runner, step 0).

## Time limits

**The whole run, from the end of step 1 (when the clock starts) to the end of step 6: 9 hours hard. Expect about 4 hours.**
- **Why 9 h** (runner, after run 2, §2.26): run 2 showed v0.5.1's drain isn't slow. It indexed at 5,185 to 5,630/s and reached its end at about 1,800 s, as main's does. What stopped runs 1 and 2 was the drain's end condition, not its speed ("Run 2", below). So `drain_old` is 2 h, about four times that, and the run is run 2's 17 h less the 28,800 s that came off `drain_old`. The rest of the projection, about 3 h, is unchanged.
- **A drain ends when the index holds every torrent the store holds now:** lag 0, and searchable equal to the store's live count. The live count is read with `SELECT count(*)` as the pilot user, read-only, once the lag is 0: every 30 s, or 5 s after the last read when searchable has moved since it.
  - **The drain's time is the stats read that matched,** not the count's own time, so it doesn't include the count. Its resolution is about 5 s: the 0.25 s stats poll, plus the wait for the next live read once searchable has moved.
  - **One live read that fails stops the run,** as any read as the pilot user does past its limit (`as_user`).
  - **The reads warm the page cache** with the `torrents` table's pages, as the 10M run's names sample did. They start only once the lag is 0, after the index work they could compete with.
  - **Why not stats' stored count:** `/api/v1/stats` gives `stored_torrents` as the count at the server's start plus what its writer stored since. A torrent deleted after the start stays in that count, while the index drops its document.
  - **v0.5.1 deletes some after its start:** its enrichment pass relabels a torrent adult, files it through the filters again, and deletes one a filter then holds back. Its hashes go to quarantine or tombstones (`crates/store/src/lib.rs`, `set_enrichments_at`, at `12cd25ca`). Main counts the same way, so all three drains use this rule.
  - **`old_unindexed`** records the gap and its breakdown: stats' stored count, searchable, the live count before the start and at the end, the torrents deleted since the start, and the quarantine and tombstone rows added meanwhile. **`reconciled`** must be true: stats counted from the same start, the gap equals the torrents deleted, and every deleted torrent was held back. False is a stop, as a v0.5.1 finding, not a sheet failure.
  - **`new_unindexed`** records the same for the swapped index, like for like: from the live counts read with the server stopped just before the session that swapped (and before its clock starts, so no reported time includes the read), to the post-swap drain's end. `new_unindexed.old_live_end` is the old side's live count at its end, for comparison. Its `reconciled` false is a finding, reported, not a stop (main's own deletions after its start aren't this gate's question). `fresh_unindexed` records the fresh index's, with no start.
  - **A stop keeps the figures:** each drain's gap goes into the report whether the drain ends or stops, so a plateau's numbers are there to read.
  - **The live reads are safe for the data:** read-only, never checkpointing, and a WAL reader doesn't block the writer. One side effect: a `count(*)` over 10M rows holds a snapshot for its length, so v0.5.1's WAL scrub after a held-back deletion (a truncating checkpoint with a 100 ms wait) can find itself busy and postpone to a later scrub. The reads start only once the lag is 0, at most every 30 s.
  - **A plateau is a stop:** lag 0 for 900 s with neither searchable nor the live count moving, and the two still apart. That's a finding, and it ends the run then rather than at the limit. The live count is part of the test because v0.5.1's lag ignores `reindex_log`: the store can still be deleting, and the index replaying, at lag 0. A lag that keeps leaving 0 restarts the window, so such a run ends at its limit instead.
- **The drain's progress is recorded** every 5 minutes (stored, searchable, lag and the rate since the last sample) in `old_drain_progress`, and likewise for the drains after the swap (`after_swap_drain_progress`) and of the fresh index (`fresh_drain_progress`); each series' failed samples are counted in its `…_errors`. A stop then says how far a drain got and how fast it was going.
  - **`t_s` counts from that server's launch,** as the drain's own deadline does. After the swap, that's the launch of the session that swapped, so its first `t_s` is mostly the rebuild's time, not the drain's: the drain's own time is `catchup.searchable_after_swap_s`.
  - **Each progress request may take 10 s at most,** so a hung server can't stretch a drain's limit.
- **Steps 1 to 3 and 5 are watched** by the operator against the table. **The driver's steps are enforced:** step 1 writes the end of the 9 h, less 30 minutes for steps 5 and 6, to `$R/until`. The driver takes it as `--until`, which cuts every step's limit to what's left. On any limit the driver prints `STOP: …` in its JSON (`stopped`) and exits non-zero.

| Step | Limit | Expected (R3's 10M figures) |
|---|---|---|
| 1. Pause the bench loop | 60 min, including waiting for a running job | 1 min |
| 2. Checker | 30 min | seconds |
| 3. Build both binaries, tests | 60 min | 13 min (6.5 min each at R3b and R3c) |
| 4. The driver as a whole | 8.5 h, and `--until` | about 3 h 30 min |
| ‑ v0.5.1's import (one leg) | 4 h | 23 to 46 min (R3's write 1,387 s; at half its rate, 46 min) |
| ‑ v0.5.1's drain to v5 | 2 h | 30 min (run 2 reached its end at 1,807.6 s) |
| ‑ backup, checkpoint copy, working copy | 30 min each | under 1 min, about 1 min, about 1 min (9 GB at 436 MB/s write) |
| ‑ first start on the copy (store migration) to `/healthz` | 60 min | minutes (unmeasured) |
| ‑ the rebuild, first launch to the swap, both interruptions included | 4 h | 40 to 60 min (R3's drain, plus the load's share of the cores) |
| ‑ each stop after its signal | 10 min | seconds |
| ‑ catch-up import (100,000 records) | 30 min | under 1 min (R3's write rate) |
| ‑ drain after the swap | 60 min | seconds to minutes |
| ‑ idle to 10 min after the swap | (fixed), within `--until` | 10 min |
| ‑ fresh index of the same store (copy, `reindex`, drain) | 3 h | 32 min |
| ‑ the comparison (300 queries on each index) | 30 min | 1 min |
| ‑ any other command or read | 45 min | seconds to minutes |
| 5. Checker again | 30 min (reserved) | minutes |
| 6. Clean up and resume | (reserved in the same 30 min) | 5 min |

## Disk

**Preflight needs at least 200 GiB free, and the run stops below 100 GiB at any later check** (runner, step 0).

| What (R3's 10M figures) | Bytes |
|---|---|
| The v5 data folder after the drain (R3's folder: 8.93 GB) | 9 GB |
| The backup of it (R3: 3.85 GB) | 4 GB |
| The checkpoint copy (kept for a re-run from v5) | 9 GB |
| The working copy, before the rebuild | 9 GB |
| Its pre-migration store snapshot (about the SQLite file: R3 3.92 GB) | 4 GB |
| Its new index beside the old one (R3's index: 4.77 GB) | 5 GB |
| Index merge transients during the build (R3: about 5 GB) | 5 GB |
| The catch-up records (100,000, about 900 B each) | 0.1 GB |
| The fresh copy of the swapped folder, and its reindex transients | 9 + 5 GB |
| **Peak, rounded up** | **about 60 GB** |

- **200 GiB is about 3.5 times the peak,** room for a v5 index or a migration that's bigger than projected. testerbox has about 736 GiB free.
- **The 100 GiB stop** is checked at preflight, before the write, the drain, the backup, the checkpoint, the working copy, the rebuild, the catch-up and the fresh copy, and every second through the rebuild (`statvfs`).
- **"About 2× index disk"** (build-plan, risks) is the rebuild's own: old index plus new index plus the store. The results compare the working copy's high-water mark against it.

## Stop rules

Any of these ends the run:
- a non-zero exit from any command below;
- a `stopped` key in the driver's JSON;
- `reader.restored` false (the standing password doesn't log in, or the leg's isn't refused);
- a step over its limit;
- the server exiting on its own anywhere in the run (`STOP: the server exited`, or whatever stop it led to, with `server_exit` its status either way: 137 is the supervisor reporting its child killed by SIGKILL, as the kernel's OOM killer does, and -9 the supervisor itself killed);
- free space under 200 GiB at preflight, or under 100 GiB at any later check;
- the checker's counts or sample hashes changing between steps 2 and 5, or step 5's checker refused at login;
- an unplanned gap.

**On a stop,** don't retry, don't resume and don't change permissions. Go straight to step 6, then report the step, the `stopped` line or the exit code, and the partial JSON. A source refusal is reported by its label only.

## Step 0: preflight

Everything below runs in a root shell (`sudo -i`) at testerbox's console. Nothing in this step is heavy.

1. **Set the variables.**
   - `BASE` is the 1M and 10M runs' folder. Each run adds `report-rb10m-<run>/`, `src-rb10m-<run>/`, `src-v051-<run>/`, `bin/lodestar-v051-<run>`, `bin/lodestar-rb10m-<run>` and `work/`, under a run label of its own (`RUN`; the runner's testerbox entry names it, `r2` for the rerun). It changes nothing a run before it left, and never reuses that run's binaries.
   - `REPO` is testerbox's clone. The sheet never changes its checkout: everything runs from worktrees (step 3).
   - `R` is this run's report folder.

   ```sh
   BASE=<the 10M run's folder>
   REPO=<the repository clone>
   RUN=<the run label in the runner's entry, e.g. r4>
   : "${RUN:?set RUN first}"                       # a failure here is a stop: set RUN (step 0) and start the block again
   R="${BASE:?}/report-rb10m-${RUN:?}"
   mkdir -m 0755 "$R"                                             # new: an existing folder is a stop
   test ! -e "$BASE/work" && echo "no work folder"                # no work folder
   test ! -e "$BASE/bin/lodestar-v051-$RUN" && test ! -e "$BASE/bin/lodestar-rb10m-$RUN" && echo "no binaries"
   df -BG --output=avail "$BASE" | tail -1                        # at least 200G
   nproc; grep -m1 'model name' /proc/cpuinfo; grep MemTotal /proc/meminfo
   docker ps --filter name=bitmagnet-restore --format '{{.Status}}'   # Up …
   pgrep -x lodestar || echo none                                     # none
   ls -l /var/run/docker.sock                                         # a socket
   ```

   - **Stop if** this run's `report-rb10m-$RUN` or `work` exists, either binary exists, or less than 200 GiB is free. The driver checks the free space again.

2. **Check Lodestar's user,** kept from 10M:

   ```sh
   id lodestar-pilot        # uid=…(lodestar-pilot) gid=…(lodestar-pilot) groups=…(lodestar-pilot)
   getent passwd lodestar-pilot | cut -d: -f7                         # /usr/sbin/nologin
   ```

   - **Expected:** exactly one group, its own, and no login shell. **Stop if** it's in `sudo`, `docker` or any other group.

3. **Check that the user can read none of the bench loop's files:**

   ```sh
   find /etc/lodestar-bench -type f -exec setpriv --reuid=lodestar-pilot --regid=lodestar-pilot \
     --clear-groups head -c 0 {} \; -print 2>/dev/null
   ```

   - **Expected:** no output. **Any line is a stop.**

4. **Check the restore's admin and the reader's password form,** reading only:

   ```sh
   echo "SELECT rolname, left(rolpassword, 14) FROM pg_authid WHERE rolname = 'bitmagnet_reader';" \
     | docker exec -i -u postgres bitmagnet-restore psql -X -A -t -d bitmagnet
   # bitmagnet_reader|SCRAM-SHA-256$
   echo "SELECT type, database, user_name, auth_method FROM pg_hba_file_rules;" \
     | docker exec -i -u postgres bitmagnet-restore psql -X -A -t -d bitmagnet
   # local|{bitmagnet}|{bitmagnet_reader}|scram-sha-256
   # local|{all}|{postgres}|peer
   ```

   - **Expected:** exactly those lines. **Stop if** the password isn't a SCRAM verifier, or `pg_hba` differs: report the lines.

5. **The driver's own preflight** (step 4, S1) repeats the user, bench-key and socket checks, and adds two: the pilot user can't reach the bound Docker socket, and the reader's standing password logs in before anything is changed. Either failing is a stop.

## Step 1: pause the bench loop

As at 10M:

```sh
install -m 600 /dev/null /etc/lodestar-bench/paused  # the loop starts no runner while it exists
for id in $(docker ps -q --filter ancestor=lodestar-bench-runner); do
  docker top "$id" | grep -q Runner.Worker && echo "BUSY $id" || docker stop "$id"
done
docker ps -q --filter ancestor=lodestar-bench-runner  # prints nothing
```

**`BUSY <id>` means a bench job is running.** Re-run the loop every few minutes, for up to 60 minutes in all. If it's still busy after that, it's a stop: remove the flag (step 6) and report.

**Once nothing is left, start the 9 h clock, and set the backstop.** At 9 h it stops the driver (which puts the reader's password back on the way out), kills what's left, puts the reader's standing password back from its secret file as the restore's runbook does (`reader-role.sql`, idempotent), and resumes the loop:

```sh
date -u +%FT%TZ > "$R/paused"
echo $(( $(date +%s) + 9*3600 - 1800 )) > "$R/until"        # 30 min kept for steps 5 and 6
systemctl reset-failed rb10m-stop.timer rb10m-stop.service 2>/dev/null || true
install -m 700 /dev/null "$R/backstop.sh"
cat > "$R/backstop.sh" <<EOF
#!/bin/sh
pkill -INT -f "rebuild10m[.]py"; sleep 90; pkill -KILL -f "rebuild10m[.]py"; pkill -KILL -u lodestar-pilot
docker exec -i -u postgres -e READER_PW_FILE=/run/secrets/reader_pw bitmagnet-restore \
  psql -X -q -v DBNAME=bitmagnet -d bitmagnet < "$REPO/docs/operations/imports/bitmagnet-restore/reader-role.sql"
rm -f /etc/lodestar-bench/paused
EOF
systemd-run --on-active=9h --unit=rb10m-stop /bin/sh "$R/backstop.sh"
systemctl list-timers rb10m-stop.timer --no-pager            # one timer, left ≈ 9h
```

- **`rebuild10m[.]py`** matches the driver's command line but not the backstop's own, so `pkill` can't stop the backstop.
- **`reader-role.sql`** sets the reader's password from the restore's own secret file, inside the container, as the restore's runbook does. Run from the clone's checkout (`$REPO`), which the sheet never changes.

## Step 2: the checker

As at 10M (`../10m/README.md` step 2), into this run's folder:

```sh
docker run --rm --network none \
  -v bitmagnet-socket:/var/run/postgresql:ro -v bitmagnet-secrets:/run/secrets:ro \
  -v "$REPO/target/restore-check/release:/opt/check:ro" \
  debian:bookworm-slim /opt/check/bitmagnet_check \
    --host /var/run/postgresql --dbname bitmagnet --user bitmagnet_reader \
    --password-file /run/secrets/reader_pw --encoding UTF8 \
    --statement-timeout 3600 > "$R/check-before.json"
echo "exit $?"                                                     # exit 0
```

- **Expected:** exit 0, with 12,403,806 `torrents` and 28,617,823 `torrent_files`.
- **Keep `check-before.json` on testerbox.** Report only whether it passed, and its counts.

## Step 3: build both binaries

**Two worktrees, two builds,** each through its own commit's Dockerfile, as at 10M's rebuild. The builds and `git fetch` are this stage's only network use. **Stop if** either build fails, the two together take more than 60 minutes, or main hasn't X-rebuild-swap-mem (#1537, the fix for run 3's stop: `STOP: main hasn't the swap fix`).

```sh
: "${RUN:?set RUN first}"                       # a failure here is a stop: set RUN (step 0) and start the block again
git -C "$REPO" fetch origin main tag v0.5.1
git -C "$REPO" worktree add --detach "$BASE/src-rb10m-${RUN:?}" origin/main
git -C "$REPO" worktree add --detach "$BASE/src-v051-$RUN" v0.5.1
SHA=$(git -C "$BASE/src-rb10m-$RUN" rev-parse HEAD); echo "$SHA" > "$R/sha"
OLD=$(git -C "$BASE/src-v051-$RUN" rev-parse HEAD); echo "$OLD" > "$R/old-sha"
case "$OLD" in 12cd25ca*) echo "old: v0.5.1";; *) echo "old: DIFFERENT";; esac   # old: v0.5.1
test -f "$BASE/src-rb10m-$RUN/docs/decisions/2026-12-17-X-rebuild-swap-mem.md" \
  && echo "swap fix: in" || echo "STOP: main hasn't the swap fix"                  # swap fix: in
date -u +%FT%TZ > "$R/build-start"
for b in "v051 $BASE/src-v051-$RUN $OLD" "rb10m $BASE/src-rb10m-$RUN $SHA"; do
  set -- $b
  docker build --no-cache -f "$2/packaging/docker/Dockerfile" --build-arg REVISION="$3" \
    -t "lodestar-pilot:$1-$(echo "$3" | cut -c1-8)" "$2" || { echo "BUILD FAILED: $1"; break; }
  docker create --name "rb10m-copy-$1-$RUN" "lodestar-pilot:$1-$(echo "$3" | cut -c1-8)" >/dev/null \
    && docker cp "rb10m-copy-$1-$RUN:/lodestar" "$BASE/bin/lodestar-$1-$RUN"
  chown root:root "$BASE/bin/lodestar-$1-$RUN" && chmod 0755 "$BASE/bin/lodestar-$1-$RUN"
  sha256sum "$BASE/bin/lodestar-$1-$RUN" | cut -c1-64 > "$R/binary-sha256-$1"
done
date -u +%FT%TZ > "$R/build-end"
docker rm "rb10m-copy-v051-$RUN"                  # each helper container on its own line, by name
docker rm "rb10m-copy-rb10m-$RUN"
"$BASE/bin/lodestar-v051-$RUN" --version; "$BASE/bin/lodestar-rb10m-$RUN" --version   # lodestar 0.5.1; lodestar 0.5.0
for w in src-v051-$RUN src-rb10m-$RUN; do
  grep -E 'pub const (SCHEMA|TOKENIZER)_VERSION' "$BASE/$w/crates/search/src/schema.rs"
  awk '/MIGRATIONS: &\[/,/^\];/' "$BASE/$w/crates/store/src/schema.rs" | grep -oE '^\s*\(\s*[0-9]+' | tail -1
done > "$R/index-version"
cat "$R/index-version"                     # 5, 1, (12 for v0.5.1; then 8, 2, (21 or later for main
cd "$BASE/src-rb10m-$RUN/docs/operations/imports/pilots/rebuild-10m" && python3 -I -m unittest discover -s . 2>&1 | tail -3
cd ../10m && python3 -I -m unittest discover -s . 2>&1 | tail -3
cd ../1m && python3 -I -m unittest discover -s . 2>&1 | tail -3
```

- **Expected:** `old: v0.5.1`, `swap fix: in`, both builds done, both hashes recorded, the versions printed, and the three test runs ending `OK`. CI doesn't run these tests, so this is where they run before the driver does.
- **Main reads `lodestar 0.5.0`, lower than v0.5.1's `0.5.1`.** That's expected: each release branch sets its own version, and main's workspace still says 0.5.0 (build-plan's code facts). Nothing on this path treats it as a downgrade:
  - the supervisor compares its own version only with a self-installed update's records (`bin/active`, `bin/pending`, `bin/halted.json`), which an offline v0.5.1 never writes (`crates/lodestar/src/update/supervisor.rs`, `plan()` and `honour_halt()`);
  - the store and the index go by their own numbers (migration 12 → 21, `v5-t1` → `v8-t2`). The store does record the importing version, in `sources.version` (0.5.1, then 0.5.0 after the catch-up import), but nothing compares it with the running one.

  The rehearsal ran the same pair and main's code ran: it migrated the store and rebuilt the index.
- **v0.5.1's uncached build isn't byte-reproducible:** runs 1 and 2 got different SHA-256 from the same tag. Each run records its own hashes; they're not compared or gated.
- **Both builds are uncached** (`--no-cache`): run 1 built the same tag in the same context, and a cached build would reuse its layers and make the build time incomparable.
- **`old: DIFFERENT` is a stop.** The pin is the runner's (step 0): the run never switches to another commit on its own.
- **The versions are the run's record.** The sheet expects v5-t1 and store 12 from v0.5.1, and v8-t2 with store 21 or later from main; the report gives whatever was recorded.

## Step 4: the driver

**One command; it prints only JSON on stdout.** Run it in the foreground, or as a `systemd-run` unit with no runtime limit, the sheet's command verbatim, as R3b and R3c did. Nothing may stop it on a timer of its own.

**As a `systemd-run` unit, give it these two properties** (r4, after r3):
- **`-p OOMPolicy=continue`**: when the kernel's OOM killer takes the server, systemd's default (`OOMPolicy=stop`) stops the whole unit, driver and all. With `continue`, the driver sees the server's exit itself and stops cleanly, with its partial report and the server's exit status (`server_exit`).
- **`-p TimeoutStopSec=600`**: a stopped unit gives the driver time to put the reader's password back and write its report before systemd kills what's left.

**In the foreground,** run this block as root:

```sh
: "${RUN:?set RUN first}"                       # a failure here is a stop: set RUN (step 0) and start the block again
cd "$BASE/src-rb10m-${RUN:?}/docs/operations/imports/pilots/rebuild-10m"
SOCK=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-socket)
date -u +%FT%TZ > "$R/run-start"
install -m 600 /dev/null "$R/run.err"                     # root's only: a traceback may name a path
unshare --net --mount --propagation private \
  python3 -I rebuild10m.py --old-bin "$BASE/bin/lodestar-v051-$RUN" --new-bin "$BASE/bin/lodestar-rb10m-$RUN" \
    --work "$BASE/work" --user lodestar-pilot --until "$(cat "$R/until")" \
    --pg-socket "$SOCK" --pg-admin docker:bitmagnet-restore \
  > "$R/run.json" 2>> "$R/run.err"
rc=$?; echo "$rc" > "$R/run.exit"; echo "exit $rc"; date -u +%FT%TZ > "$R/run-end"
```

**As a unit,** write the same block into a root-only bash script with the three values it needs (quoted by bash's `%q`, so any path works), check that systemd-oomd won't stop the unit on its own, then start it:

```sh
: "${RUN:?set RUN first}" "${BASE:?}" "${R:?}"
install -m 700 /dev/null "$R/driver.sh"
{ bash -c 'printf "BASE=%q\nRUN=%q\nR=%q\n" "$@"' _ "$BASE" "$RUN" "$R"; cat <<'EOF'
cd "$BASE/src-rb10m-${RUN:?}/docs/operations/imports/pilots/rebuild-10m" || exit 2
SOCK=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-socket)
date -u +%FT%TZ > "$R/run-start"
install -m 600 /dev/null "$R/run.err"
unshare --net --mount --propagation private \
  python3 -I rebuild10m.py --old-bin "$BASE/bin/lodestar-v051-$RUN" --new-bin "$BASE/bin/lodestar-rb10m-$RUN" \
    --work "$BASE/work" --user lodestar-pilot --until "$(cat "$R/until")" \
    --pg-socket "$SOCK" --pg-admin docker:bitmagnet-restore \
  > "$R/run.json" 2>> "$R/run.err"
rc=$?; echo "$rc" > "$R/run.exit"; date -u +%FT%TZ > "$R/run-end"; exit "$rc"
EOF
} > "$R/driver.sh"
systemctl is-active systemd-oomd 2>/dev/null; systemctl show -p ManagedOOMSwap -p ManagedOOMMemoryPressure -- -.slice system.slice
systemctl reset-failed rb10m-driver 2>/dev/null || true
systemd-run --unit=rb10m-driver -p OOMPolicy=continue -p TimeoutStopSec=600 /bin/bash "$R/driver.sh"
systemctl show rb10m-driver -p OOMPolicy -p TimeoutStopUSec   # OOMPolicy=continue, TimeoutStopUSec=10min
```

- **systemd-oomd:** if it's `active` and either slice shows `kill`, it may stop the unit under memory pressure, which `OOMPolicy` doesn't cover. That's a stop before the run: report it, and don't change its settings.
- **Wait for the unit** with `systemctl is-active rb10m-driver` (`inactive` or `failed` once it's done). If `run.err` is empty, read the unit's stderr with `journalctl -u rb10m-driver --no-pager`. The driver's exit code is in `$R/run.exit`; no file means the script itself was killed.

The defaults are `--limit 10000000`, `--catchup 100000`, `--rule-at 0.10`, `--sigint-at 0.35`, `--sigkill-at 0.70`, `--duty 20,20,60`, `--idle-at 60,180,600` and `--names-sample 1000000`, with the floors at 200 and 100 GiB. Don't change them.

### What the driver does

| # | Step | How |
|---|---|---|
| S1 | Preflight | The 1M preflight, unchanged (`../1m/README.md`): root, an empty network namespace, its own mount namespace, the user check, the bench key's files, the `tmpfs` over `/run` and the hidden sockets, the user running the old binary and the driver, `work/`'s layout with the read-only socket bind. **Before it:** 200 GiB free under `work`'s parent, and the Docker socket bound into a new root-only folder. **After it:** the user can run this driver and the new binary, and can't see the bound Docker socket. No password copy is made. |
| S4a | The old store | v0.5.1 on a fresh `run/v5`: start once, set the admin password, accept the Legal Notice, record the RSS split, stop. Default config and filter packs. |
| S4b | v0.5.1's import | The reader's password rotated (above). `lodestar import-bitmagnet <url> --limit 10000000`, one leg, with the server stopped. The password is put back and checked at once. Its counts come from v0.5.1's summary line. |
| S4c | The v5 drain | The live counts read first, with the server stopped. Start offline, drain until searchable equals the store's live count with lag 0 (above), with the RSS split sampled. Stop. The index folder must be `v5-t1` alone, or it's a stop. |
| S4d | Backup and checkpoint | v0.5.1's `lodestar backup`. Then the checkpoint: `run/v5` copied, as the user, to `run/checkpoint` (folders and regular files only; a link is a stop). The checkpoint is what a re-run of the rebuild would start from; this run doesn't use it again. |
| S4e | The query mix | From a seeded sample of 1,000,000 names of the v5 store, read by SQL as the user: the 10M mix (seeds 20261217 and 20261216), in memory only. The rule's word: the whole-name word nearest 1 % of the sample (smoke's `rule_tokens`). A fixed comparison set of 300 queries from the mix (seed 20261218). |
| S5 | Main on a copy | `run/v5` copied to `run/data`. Before each start of main on it (this one, and each restart after a signal), the store's counts are read with the server stopped, before that start's clock begins. Main starts on it: store migrations with their snapshot, then `/healthz` (`migrate.launch_to_healthz_s`), then the rebuild. From then on, while the server is up: `/api/status` polled every 0.25 s (`search.rebuild`: phase, done, total, replayed, errors, unavailable); the duty-cycled load (20 s at 1 client, 20 s at 4 clients, 60 s quiet, repeated) against the serving index, every failure counted, connection errors included; a probe (one browse query every 0.25 s); the RSS split every 0.25 s; free space every second; the copy's parts by index folder every 15 s, as the user. |
| S5r | The rule change | At 10 % of the build: a `flag` rule on the rule's word, added through `/api/v1/filters/apply`. Its effect on records already built must reach the new index through `reindex_log` (`replayed`). |
| S6a | SIGINT leg | At 35 %: the load stops, then SIGINT to the server's session (supervisor and child), as Ctrl-C would. Then, **with the server stopped, the catch-up import:** `import start --source magnetico` of a file of 100,000 made-up records (`overlap.py`, made-up hashes and names, built in root's `tmp/`, handed to the user), timed. Then main starts again. |
| S6b | SIGKILL leg | At 70 %: SIGKILL to the session. Main starts again. |
| S6 (both) | Resume evidence | Each leg records `done` just before the signal and at the first status after the restart. A rebuild that resumes keeps most of its work; one that restarts reports a `done` near 0. `time_lost_s` is the work lost at the rate just before the signal. |
| S7 | The swap | The rebuild's status goes away once the swap ends. The probe's longest gap between answers is taken from 5 s before the first `finishing` or `swapping` status to 5 s after the status went. The probe is read after those 5 s have passed, while it still runs. Then the drain until searchable equals the store's live count (`catchup.searchable_after_swap_s`), 50 of the catch-up's made-up hashes searched with `hash:`, the parts after the swap (is `v5-t1` still there?), and the high-water figure the server logs at the swap (`search.swapped`). A rebuild that reports `failed` at any point is a stop, with its progress recorded (`rebuild_failed`). |
| S7i | Idle | Nothing runs but the server until 10 minutes after the swap; the RSS split at 1, 3 and 10 minutes. Stop. |
| S8 | Fresh index, same store | `run/data` copied to `run/fresh`, `lodestar reindex`, start, drain. The 300 comparison queries on the fresh index, then on the swapped one: each query's `total`, whether it's approximate, and its first 10 hits, compared in memory; only the counts of matches are reported. The totals are the check; the first pages (same order, same set) are reported beside them, since ranking can differ between two indexes of the same documents (deleted documents from replays still count in term statistics until merged). **The rule's check:** both indexes were built with the rule in force, so `flagged:yes`, and `flagged:yes` with the rule's word, must give the same totals on each (`rule.check`). Then the rule is removed through the API (a weakening change: the admin password goes with it, as the UI sends it). The fresh index's reindex and drain share one 3 h limit, and the comparison stops at its 30 min limit. |

**Catch-up is offline only** (runner, step 0): an import needs the server stopped, so the only way to write records during the rebuild offline is while it's stopped mid-way. That limits what it shows:
- **The catch-up records are built by the resumed build, not caught up at the swap.** A restarted build takes a new snapshot of the store (`rebuild.rs`, `total: store.count()`), which includes them. So this run shows that records written during a rebuild reach the new index, through the resume.
- **The swap's own catch-up (`swap_catch_up`) and the live indexer during a rebuild aren't exercised:** they handle records a running server stores while it rebuilds, which only a live crawler writes. Live-ingest catch-up is out of scope (runner).

### Expected

- **Exit 0,** and an empty `run.err`.
- **In `run.json`:**
  - no `stopped` key, and `withheld` 0;
  - `reader` `{"rotated": true, "restored": true}`;
  - `old_import.read` between 10,000,000 and 10,000,499 (v0.5.1's batches);
  - `old_unindexed.reconciled` true; `old_unindexed.unindexed` is a count to report (2,880 in run 2), not a failure;
  - `old_drain_progress`: a sample every 5 minutes through the drain, its last at the end, and `old_drain_progress_errors.samples_failed` 0;
  - `old_parts.index` naming `v5-t1` only;
  - `rebuild_start.index` naming `v5-t1` and the new version's `.building` folder (`v8-t2.building` at this sheet's commit), and `index_after_swap.index` the new version;
  - `legs`: two entries, neither `missed`, each with `done_at_restart` of at least 90 % of `done_before` for SIGINT and more than 0 for SIGKILL (a rebuild that restarted from 0 is a finding);
  - `rule.check`: `flagged_swapped` equal to `flagged_fresh`, and `flagged_with_word_swapped` equal to `flagged_with_word_fresh` and above 0; `rule.reverted` true. `rule.dropped` (the HTTP code) means the server refused the rule: the run carries on without the rule's check, and that's a finding;
  - `replayed` counts are reported, not checked. `replayed` restarts at 0 with each start, so `rule.replayed_rule_to_sigint` is the first session's count from the rule to the SIGINT, and `rule.replayed_at_swap_since_last_start` the last session's. Both include every entry replayed then, the catch-up's and the store's own among them;
  - `catchup.counters` showing 100,000 new; `catchup.sample_found_by_search` 50 of 50; `new_unindexed.reconciled` true (false is a finding to report, not a stop);
  - `rebuild.failed_polls` 0;
  - `compare.same_total_exact_both` equal to `compare.exact_both`: the queries whose totals are exact on both indexes (runner, after r4). A query with an approximate total on either side is counted in `approx_either` and can't be compared exactly; `same_total` counts all queries and is reported. `same_first_page` and `same_first_page_set` are reported, not checked; a query either index stopped early is left out and counted in `stopped_either`;
  - `index_other` 0 in every `parts` (a folder in `index/` that isn't a version is counted, never named);
  - `rss_idle.at_s` of at least 600.

**Anything else is a finding:** report it as it is. `run.err` stays on testerbox, because it may hold a traceback with a path.

## Step 5: the checker again, and the reader's password

Step 2's checker command again, writing `$R/check-after.json`. Then:

```sh
python3 -I -c 'import json,sys; s=lambda p: json.dumps(json.load(open(p)).get("samples"), sort_keys=True); print("same" if s(sys.argv[1]) == s(sys.argv[2]) else "CHANGED")' "$R/check-before.json" "$R/check-after.json"
```

- **Expected:** exit 0, the same counts, and `same`. **`CHANGED` is a finding.**
- **The checker logs in with the reader's standing password,** so exit 0 also shows the password was put back.
- **If the checker is refused at login** (the driver was killed before it could put the password back, say), put it back as the restore's runbook does, then run the checker again, and report both:

  ```sh
  docker exec -i -u postgres -e READER_PW_FILE=/run/secrets/reader_pw bitmagnet-restore \
    psql -X -q -v DBNAME=bitmagnet -d bitmagnet \
    < "$REPO/docs/operations/imports/bitmagnet-restore/reader-role.sql"   # bitmagnet_reader is ready
  ```

## Step 6: clean up and resume the bench loop

Run this at the end, and after any stop. **First, the driver must have exited:**

```sh
cd /                                                  # out of the worktrees before they're removed
pgrep -f "rebuild10m[.]py" || echo none               # none
```

**A pid means the driver still runs.** Stop it with `pkill -INT -f "rebuild10m[.]py"`, which makes it put the reader's password back, clean up and print its partial JSON. If it's already stopping, it ignores this and goes on with its clean-up. Wait up to two minutes and check again; if it still runs, `pkill -KILL -f "rebuild10m[.]py"`. Don't go on until the check prints `none`. Then:

```sh
pkill -KILL -u lodestar-pilot || true                # the driver kills its own; this is the backstop
for i in $(seq 30); do pgrep -u lodestar-pilot >/dev/null || break; sleep 1; done
pgrep -u lodestar-pilot && echo "STOP: lodestar-pilot still runs" || echo none   # none
```

**`none` is required before anything else is cleaned up.** If a process survived `SIGKILL`, stop there and report it, and leave the flag and the backstop timer in place.

After `none`:

```sh
: "${RUN:?set RUN first}"                       # a failure here is a stop: set RUN (step 0) and start the block again
find /tmp /var/tmp /dev/shm -xdev -user lodestar-pilot -delete   # same file system only, that user's files only
rm -rf "${BASE:?}/work"                              # every data folder, backup, copy, log and catch-up file
find /root -maxdepth 1 -name 'rebuild10m-*' -type d -exec rm -rf {} +   # the bound socket's folder (unmounted with the namespace)
rm -f "${R:?}/run.err"
git -C "$REPO" worktree remove --force "${BASE:?}/src-rb10m-${RUN:?}"
git -C "$REPO" worktree remove --force "${BASE:?}/src-v051-$RUN"
docker ps --filter name=bitmagnet-restore --format '{{.Status}}'   # still Up …
```

**Always put the reader's standing password back, and check it, before the backstop is stopped,** whatever the driver reported. `reader-role.sql` is idempotent:

```sh
docker exec -i -u postgres -e READER_PW_FILE=/run/secrets/reader_pw bitmagnet-restore \
  psql -X -q -v DBNAME=bitmagnet -d bitmagnet \
  < "$REPO/docs/operations/imports/bitmagnet-restore/reader-role.sql"          # bitmagnet_reader is ready
docker exec -u postgres bitmagnet-restore sh -c 'PGPASSWORD="$(cat /run/secrets/reader_pw)" \
  psql -X -A -t -q -h /var/run/postgresql -U bitmagnet_reader -d bitmagnet -c "SELECT 1"' \
  | tee "$R/reader-standing"                                                    # 1
head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n' | docker exec -i -u postgres bitmagnet-restore \
  sh -c 'PGPASSWORD="$(head -n 1)" psql -X -A -t -q -h /var/run/postgresql -U bitmagnet_reader \
  -d bitmagnet -c "SELECT 1"' 2>&1 | grep -c "password authentication failed" \
  | tee "$R/reader-other-refused"                                               # 1
```

- **Expected:** `bitmagnet_reader is ready`, then `1` and `1`: the standing password logs in, and a password other than it is refused. The leg password lived only in the driver's memory, so it can't be tried here; `reader-role.sql` has just replaced the role's verifier, so it's refused like any other.
- **Anything else is a stop:** leave the flag and the backstop timer in place, and report both files' contents.

Then:

```sh
systemctl stop rb10m-stop.timer                      # the backstop isn't needed now
rm -f /etc/lodestar-bench/paused
date -u +%FT%TZ > "$R/resumed"
```

**Within 6 minutes,** check that the loop is back:

```sh
docker ps -q --filter ancestor=lodestar-bench-runner        # one id
journalctl -u lodestar-bench-loop --since -10min | grep -c "starting a runner"   # ≥ 1
```

**Keep** both binaries, `lodestar-pilot` and `$R`, for G-import-50M. The work folder is gone, and with it every name, hash and log.

## Report template

**Send this to the runner, filled in:** numbers only, every time in UTC. **Attach** `run.json`, after checking that `withheld` is 0; if it isn't, say so and don't send it.

```text
G-rebuild-10M report, testerbox
Started / paused / resumed (UTC):     …Z / …Z / …Z
Run (UTC):                            …Z to …Z
Sheet commit / old commit:            <40 hex> / <40 hex>
Binaries sha256 (old / new):          <64 hex> / <64 hex> (recorded per run, not compared)
Index and store (old / new):          v<n>-t<n>, store <n> / v<n>-t<n>, store <n>
Build time (both, uncached):          <s>
Machine:                              <nproc> cores, <CPU model>, <RAM GiB>; SATA SSD (436 MB/s write, 540 MB/s read); Ubuntu 26.04, Docker CE
Checker before / after:               pass / pass; torrents <n> / <n>; torrent_files <n> / <n>; samples same|CHANGED
Driver tests (rebuild / 10M / 1M):    <n> OK / <n> OK / <n> OK
Run:                                  exit <n>; withheld <n>; stopped: <none|the stopped line>
  reader password rotated / restored: yes / yes|no
  old import read / new / write:      <n> / <n> / <s>
  old drain to v5 / rate after start / end to end: <s> / <n>/s / <n>/s (measured, not a line)
  old drain progress, last sample:    <s>: stored <n>, searchable <n>, lag <s>
  old unindexed / reconciled:          <n> (deleted since start <n>; quarantine +<n>, tombstones +<n>) / yes|no
  new unindexed / reconciled:          <n> (deleted since start <n>; quarantine +<n>, tombstones +<n>) / yes|no (finding only)
  migrate (launch → /healthz):        <s>
  rebuild wall / stopped / active:    <s> / <s> / <s>; <n> docs/s active
  serving p95 1 / 4 clients, keyword: <ms> / <ms> (< 30 ms)
  serving p95 1 / 4 clients, field:   <ms> / <ms> (< 50 ms)
  serving p95 1 / 4 clients, file:    <ms> / <ms> (< 150 ms)
  serving errors / failed polls:      <n> / <n>
  unavailable during the rebuild:     <field groups>
  SIGINT: done before / at restart / time lost: <n> / <n> / <s>
  SIGKILL: done before / at restart / time lost: <n> / <n> / <s>
  rule: replayed rule → SIGINT / at swap since last start / reverted: <n> / <n> / yes|no (dropped: <code>)
  rule check, flagged swapped / fresh: <n> / <n>; with the word <n> / <n>
  reader after step 6, standing / other refused: 1 / 1
  swap: swapping → gone / probe longest gap / failures: <s> / <s> / <n>
  catch-up: new / write / searchable after swap / found: <n> / <s> / <s> / <n> of 50
  disk: growth high-water / copy's high-water / logged: <bytes> / <bytes> / <bytes>
  old index after the swap:           deleted | kept (<bytes>)
  RSS peak during the rebuild (total, anon, file): <MB>, <MB>, <MB>
  RSS idle 10 min after swap (child, anon, file): <MB>, <MB>, <MB> (line 1 GB)
  fresh index: reindex to searchable / same totals: <s> / <n> of <n>
Stops or findings:                    <none | what, in counts and times only>
```

**The disk is a SATA SSD, not NVMe** (r61). A pass on SATA counts. A fail on a row bound by disk speed (the rebuild's rate, cold search during it) goes to the runner as "fail on SATA".

## What the results will measure

The second PR adds `results/*.json` and a results section here, against build-plan §0.6 (I4b), owner-decisions §1.6 and architecture §3:

| Measure | Line | Where in `run.json` |
|---|---|---|
| Rebuild time end to end, and its rate | reported; "hours at 50M" is the risk to size (build-plan, risks) | `rebuild.wall_s`, `.active_s`, `.per_s_active`, `swap.phases_seen_s` |
| v0.5.1's own drain to v5 | reported, not a gate (runner, after run 1) | `old_drain.searchable_s`, `.per_s`, `old_drain_progress` |
| Store migration on first start | reported | `migrate.launch_to_healthz_s` |
| Serving during the rebuild: p50 and p95, 1 and 4 clients | < 30 / 50 / 150 ms (keyword / browse / file; owner §1.6, NVMe) | `serving.clients_1`, `.clients_4`, with `serving.cpu` |
| Errors and the "Index rebuilding" banner (`updating_repair`'s rebuild case) | no errors; a banner throughout; no `failed` | `serving.*.errors`, `rebuild.banner_polls`, `.failed_polls`, `.unavailable` |
| The swap: time, and search answering across it | reported; no failures | `swap.swapping_to_gone_s`, `swap.probe` |
| Catch-up: records written while the rebuild is stopped reach the new index (through the resumed build) | all of them | `catchup` |
| A filter change during the rebuild reaches the new index | the same flagged totals as a fresh index | `rule.check`, with `swap.last_progress.replayed` |
| Disk high-water: old index + new index + store | about 2× index disk (build-plan, risks) | `disk`, `disk_logged_high_water`, `index_after_swap` |
| RSS during and after, anonymous and file-backed | < 1 GB steady state (owner §1.6) | `rss_rebuild` (the peak over all sessions, each in `sessions`), `rss_idle` |
| Interrupted resume: work kept, time lost | resumes, not restarts | `legs` |
| The new index answers as a fresh one | same totals for the fixed set | `compare`, `fresh` |
| Relevance | regression only, NDCG@10 ≥ 0.9176 | not re-run: CI's required relevance check at the sheet's commit |

**Not measured here:** live-ingest catch-up (offline only), a rebuild under a running crawler, and SB-6's population backfills for producer fields (none has shipped a producer that needs one at this commit; build-plan, SB-6 "Population contract").

**The pass or fail call is the runner's,** and any miss goes to the owner.

## Results (r4, 2026-12-17)

**Where:** testerbox, `RUN=r4`, as the sheet at main `be13fe8f` ran it (X-rebuild-swap-mem and sheet r4 in), with v0.5.1 built uncached from its tag (`12cd25ca`). Both builds took 1,018 s, and step 3 printed `swap fix: in`. Old: `lodestar 0.5.1`, index v5-t1, store 12. New: `lodestar 0.5.0`, index v8-t2, store 21.

**How the run went:**
- **It completed.** The driver ran from 18:57:49Z to 21:34:53Z (9,423.8 s) and exited 0, with no stop, `withheld` 0 and an empty `run.err`.
- **Step 4 ran as the unit step 4 gives** (`rb10m-driver`, `OOMPolicy=continue`, `TimeoutStopUSec=10min`). systemd-oomd was inactive.
- **The checker passed before and after,** with the same samples. The reader's password was rotated and restored; after step 6 the standing password logged in and the other was refused.
- **Clean-up:** the bench loop was back at 21:45:56Z, the work folder (with its logs) and both worktrees removed. Free space went from 730 to 689 GiB during the run.

**Files:**
- `results/r4-rebuild10m.json`: the driver's `run.json`, verbatim in content as relayed. Two parts weren't relayed: `serving.cpu` (per-window detail, kept on testerbox and summarised below) and `rss_rebuild.sessions` (its three peaks are `legs[0].rss`, `legs[1].rss` and `rss_rebuild.peak`). The two free-space byte counts are in GiB (`free_at_start_gib`, `min_free_gib`), because the repository's records carry no 12-digit numbers.
- `results/r4-run.json`: the identity, the step times, the checker, the server's memory from `/proc` and the operator's notes.

### Against the lines

| Measure | Line | r4 | Call |
|---|---|---|---|
| Rebuild, end to end | reported | 4,458.4 s wall (74 min), 4,387.9 s active, 42.6 s stopped; 2,277.8 torrents/s active | reported |
| Hours at 50M (risk, not a line) | reported | about 6.1 h at the active rate | reported |
| v0.5.1's drain to v5 | reported | 1,793.6 s; 5,588.5/s after start, 4,196.8/s end to end | reported |
| Store migration on first start | reported | 27.9 s, launch to `/healthz` | reported |
| Serving p95 during the rebuild, keyword | < 30 ms | 21.4 ms at 1 client; **181.6 ms at 4** | miss at 4 clients (runner) |
| Serving p95 during the rebuild, field (browse) | < 50 ms | 10.9 / 35.3 ms | within |
| Serving p95 during the rebuild, file | < 150 ms | **356.1 / 566.8 ms** | miss (runner) |
| Errors, banner, `failed` | none; a banner throughout | 0 errors, 0 failed polls; the banner in 17,268 of 17,291 polls (the other 23 had no rebuild object, such as those after the swap; `rebuild10m.py`) | pass |
| The swap | reported; no failures | 50.2 s from finishing to gone; the probe's longest gap 0.339 s, 0 failures | pass |
| Catch-up (100,000 records written while the rebuild was stopped) | all of them | 100,000 new; searchable 3.9 s after the swap; 50 of 50 found | pass |
| A filter change during the rebuild | the same flagged totals as a fresh index | 117,715 flagged, swapped and fresh, with and without the word; reverted | pass |
| Disk high-water | about 2× index disk | 13.35 GB growth (old 3.98 GB + building 9.34 GB at its peak): 1.44× both finished indexes together, 2.5× the new one alone; the copy's folder 20.65 GB at its peak | reported |
| RSS during the rebuild | reported | peak 7,762 MB total: 2,938 MB anon, 5,613 MB file-backed (driver); 7,248 MiB from `/proc` | no OOM (run 3: 14,412 MiB) |
| RSS 10 min after the swap | < 1 GB steady state | 243 MB anon (+0 shmem); 3,027 MB file-backed beside it | pass on anon (runner) |
| Interrupted resume | resumes, not restarts | SIGINT: 0 s lost (3,499,000 → 3,501,460); SIGKILL: 8.5 s lost (6,996,460 → 6,958,825) | pass |
| The new index answers as a fresh one | the same totals | 242 of 242 queries exact on both sides; 58 approximate on one side | pass (runner) |
| Relevance | regression only, NDCG@10 ≥ 0.9176 | not re-run: CI's required relevance check at the sheet's commit | not re-run |
| Both unindexed blocks | reconciled | old 2,880, new 1,273, each all quarantined since the start | pass |

**MB is 10⁶ bytes; MiB is 2²⁰.**

### Serving during the rebuild

| p95 (ms) | keyword | field | file | common | rare | all |
|---|---|---|---|---|---|---|
| 1 client | 21.4 | 10.9 | 356.1 | 21.0 | 18.1 | 173.5 |
| 4 clients | 181.6 | 35.3 | 566.8 | 45.7 | 173.3 | 357.2 |

- **It's CPU-bound, not disk-bound.** The 45 one-client windows average 93 % of the machine busy, iowait 0.7 %, with the server using 3.63 cores. The 44 four-client windows: 98 %, 0.1 % and 3.84 cores. The rebuild built alongside throughout.
- **At 10M with no rebuild** (G-import-10M, R3c), keyword at 4 clients was 25.4 ms and the file clause 40.6 ms, cold, on this machine.
- **Unavailable during the rebuild,** as the old index lacks them: 13 fields and facets (`rebuild.unavailable`).

### Memory

| Server RSS (MB) | Total | Anon | File-backed |
|---|---|---|---|
| Rebuild peak (driver's samples) | 7,762 | 2,938 | 5,613 |
| 60 s after the swap | 2,409 | 503 | 1,906 |
| 180 s after the swap | 2,396 | 490 | 1,907 |
| 600 s after the swap | 3,275 | 245 | 3,030 |
| The fresh index's peak | 1,750 | 612 | 1,243 |

Supervisor plus child (`total_*`); the line's 243 MB is the child's anon.
- **From `/proc` every 5 s (MiB):** the build phase peaked at 7,248 RSS with 748 swap. The swap phase (11 samples) peaked at 5,544 with 152 swap, and after the swap 5,152 with 150. Run 3 was killed at 14,412 MiB with 3,800 MiB of swap.
- **File-backed memory grew after the swap with nothing running but the server,** from 1.90 GB at 60 s to 3.03 GB at 600 s, while the child's anon fell from 500 to 243 MB. The follow-up slice looks at why.

### Disk

| | Bytes |
|---|---|
| Old index v5-t1 | 3,984,561,344 |
| New index v8-t2.building, at its peak | 9,339,090,257 |
| New index v8-t2, after the swap | 5,288,498,651 |
| All indexes at their peak | 13,329,242,699 |
| Growth high-water (driver) / logged by the server | 13,351,628,800 / 13,271,389,932 |
| The copy's folder at its peak (store, WAL, snapshots, indexes) | 20,653,590,581 |

- **The old index was kept at the swap** (in `index_after_swap`), by design: it's deleted once no lease holds it, or within 61 minutes. Deletion after the swap wasn't measured, because the work folder was removed at clean-up.
- **The building index peaked at 1.8× its finished size** (likely its merges), so the high-water is the old index plus that.

### Findings
1. **`compare.same_total` was 242 of 300.** The other 58 are `approx_either`: one side's total was approximate, so it can't be compared exactly. `same_total_exact_both` is 242 of 242.
2. **Serving p95 misses its lines during the rebuild** for keyword at 4 clients and the file clause at 1 and 4. Field is within its line.
3. **RSS 10 minutes after the swap is 3,270 MB in the child,** almost all file-backed: anon is 243 MB.
4. **The old index was on disk at the swap** (above).
5. **Everything else on the Expected list held.**

### The runner's calls

The runner's, under owner-decisions §2.26, flagged to the owner under §2.19 (`docs/decisions/2026-12-18-G-rebuild-10M-results.md`):
- **G-rebuild-10M passes** on correctness and resilience.
- **The comparison counts exact-both queries only.** The Expected line above now says so.
- **The serving misses are recorded as misses.** For 1.0 the lines are steady-state targets that a rebuild (banner shown, temporary) may exceed. A follow-up slice, `X-rebuild-cpu-share`, gives serving a guaranteed share of the CPU during a rebuild and re-measures at the 50M gate.
- **The 1 GB idle line is read on anon plus shmem** (243 MB, a pass), with file-backed memory reported beside it. `X-rebuild-cpu-share` also looks at the file-backed growth after the swap and checks that the old index is deleted on an idle server.

## Run 3 (2026-12-17, stopped)

**Where:** testerbox, `RUN=r3`, as the sheet at main `dce3acb2` ran it, with v0.5.1 built uncached from its tag.

**It stopped in S5, in the rebuild:** the kernel's OOM killer killed main's server about 1 h 41 min into the driver, about 2,036 s into the rebuild's fourth server session. The server's RSS was 14,412 MiB, almost all anonymous, with 3,800 MiB of swap in use and full; the machine has 15,383 MiB.
- **Before it:** v0.5.1 imported 10,000,000 (9,997,333 new) in 520 s and drained cleanly in about 30 min; the backup counted 9,994,453 stored (r2's 2,880 again). Main's sessions migrated the store, started the rebuild, took the catch-up import (100,000 new), and resumed the rebuild after both signals. The re-judge finished: judged 10,303,324, held 4,684.
- **The driver's stderr read `STOP: signal 15`, and `run.json` was empty.** testerbox ran the driver as a `systemd-run` unit. With systemd's default `OOMPolicy=stop`, the OOM kill stopped the unit and sent the driver SIGTERM. The driver's report was lost to the unit's stop: a second signal, or its stop timeout, cut its clean-up short.

**What r3 found** (the runner's investigation, `docs/decisions/2026-12-17-X-rebuild-swap-mem.md`): the swap's catch-up replayed millions of `reindex_log` entries with one commit at the end, and tantivy kept every delete in memory until then: about 2.9 KB an entry, about 18 GB at 10M. X-rebuild-swap-mem bounds it.

**What r4 changes in this sheet:**
- **A server that exits on its own is a stop at once,** with its exit status (`server_exit`), rather than a wait to the rebuild's limit.
- **From the first stop on, the driver ignores SIGTERM, SIGHUP and SIGINT,** puts the reader's password back, and writes its partial report.
- **Step 4's unit gets `-p OOMPolicy=continue -p TimeoutStopSec=600`** (above).
- **Session 03's missing stop line** in r3's log is the driver's own SIGKILL leg at 70 %, by design. The rebuild resumed at each start; `search.rebuild_started` is logged at every start, resumed or not.

## Run 2 (2026-12-17, stopped)

**Where:** testerbox, `RUN=r2`, as the sheet at main `18c1c26e` ran it, with v0.5.1 built uncached from its tag (`12cd25ca`). Builds took 1,042 s. The checker passed before and after. Driver tests: 44, 68 and 31, OK.

**It stopped at S4c,** v0.5.1's drain to v5, by SIGINT on the runner's word. The drain had reached its real end long before:
- **v0.5.1's import:** 10,000,000 read, 9,997,333 new, 2,667 skipped, 0 already stored, in 582.159 s (17,177/s).
- **The drain:** 5,185 to 5,630/s. It reached 9,994,453 searchable of 9,997,333 stored by 1,807.6 s, with lag 0, and stayed there for 47 samples to 13,599 s. The server worked until about 09:45Z, then went idle (about 0 CPU, 0 I/O).
- **The reader's password** was rotated and put back, and the clean-up passed.

**What the 2,880 are.** v0.5.1 indexes every stored torrent: its indexer loads each one by id and leaves out only an id no longer in the store (`crates/search/src/index.rs`, `catch_up_new` and `load`, at `12cd25ca`).
- **`stored_torrents` is the store's count at the server's start plus what its writer stored since** (`crates/pipeline/src/lib.rs`, `torrents()`). Nothing takes a deleted torrent off it.
- **After the start, v0.5.1's enrichment pass deletes torrents a filter holds back:** it relabels one adult, files it through the filters again, and deletes it if it's held back, quarantining or tombstoning its hashes. It logs each deletion, so the index drops the document (`crates/store/src/lib.rs`, `set_enrichments_at`).
- **So the 2,880 are almost certainly torrents deleted after the start.** The index was complete for what the store held; the stop condition compared it with a count that included them. Main's import quarantined 7,564 and dropped 21 at write time (G-import-10M R3); v0.5.1's import stores everything and filters later. This is the likely gap, but the run didn't measure it: r3's `old_unindexed` does.
- **Run 1 almost certainly hit the same plateau.**

**The runner's ruling:** run 2 isn't judged. The drain now ends at the store's live count, with the gap reconciled and recorded (above, "Time limits"); `drain_old` is 2 h and the run 9 h; the rerun is `RUN=r3`.

## Run 1 (2026-12-17, stopped)

**Where:** testerbox, as the sheet at main `02801613` ran it, with v0.5.1 built from its tag. Same machine and SATA SSD as G-import-10M.

**It stopped at S4c,** v0.5.1's drain to v5: searchable hadn't reached stored with lag 0 within `drain_old`'s 10,800 s. Exit 1, `withheld` 0.
- **v0.5.1's import was fine:** 10,000,000 read, 9,997,333 new, 2,667 skipped, in 588.374 s (16,996/s).
- **The drain was slow, not stuck,** as far as one look could tell: about 6,470 s in, v0.5.1's `serve --child` averaged 75.3 % of one core (of four), with 645 MB RSS. The driver recorded no progress count before the drain ended, so how far it got is unknown.
- **The checker passed** before and after; the driver's tests passed (39, 68 and 31). Clean-up finished, and the reader's password was rotated and put back.
- **Two stopped helper containers were left from step 3:** a `docker rm` inside a script was refused by the console session's safety check. Step 3 now names them and removes each on its own line.

**The runner's ruling** (§2.26): the limit was set from main's drain speed, and v0.5.1's indexer is far slower at 10M. That isn't a finding against the rebuild path. `drain_old` rises to 10 h and the run to 17 h; the driver samples each drain's progress; v0.5.1's drain time and rate are reported as measured, not as a line. The rerun is `RUN=r2`, from fresh folders and binaries built without Docker's layer cache (`--no-cache`), so none of run 1's layers are reused and the build time is comparable.

## Rehearsal (not a measurement)

The driver was run end to end in a cloud sandbox before the sheet went to testerbox, to check that the procedure works:
- **Binaries:** v0.5.1 built from the tag (`lodestar 0.5.1`), and main at `8d8199c0` (`lodestar 0.5.0`), both with `cargo build --release`, not the Dockerfile.
- **Source:** smoke's synthetic Bitmagnet source (`../smoke/gen_magnetico.py`, 100,000 torrents) through its throwaway PostgreSQL 16 (`../smoke/pg_bitmagnet.sh`), which sets up the same reader role and `pg_hba.conf` rule as the restore. `--pg-admin local:<its folder>` stood in for the container.
- **Arguments:** `--limit 90000 --catchup 5000 --names-sample 20000 --duty 2,2,2 --idle-at 5,10,20`, floors of 20 and 10 GiB. As `lodestar-pilot` through `setpriv`, under `unshare --net --mount`.

**What it showed** (the third run, after the fixes below):
- **Exit 0, `withheld` 0, an empty `run.err`,** and no `lodestar-pilot` process left. 143 s in all.
- **The reader's password:** rotated, v0.5.1 imported 90,000 with the leg password, then `reader-role.sql` put the standing one back: it logged in and the leg's was refused (`restored` true).
- **v0.5.1 wrote `v5-t1`** and its drain reached searchable = stored. Main's first start ran the store migrations and left the pre-migration snapshot beside the store (`lodestar.pre-v13.db`, about the size of the store), then started the rebuild into `v8-t2.building`.
- **`/api/status` showed the rebuild throughout,** with 13 field groups unavailable on the serving v5 index (`file.size_bucket`, `group_key`, `name_trigram`, `verified` and others), `building`, `finishing` and `swapping` in turn, and no `failed`. Search answered throughout with no errors at 1 and 4 clients.
- **The rule's change reached the new index:** `flagged:yes` gave the same total on the swapped index and on a fresh index of the same store (6,796 both), as did `flagged:yes` with the rule's word. The rule was removed after.
- **Both legs resumed rather than restarted:** SIGINT at 32,000 came back at 33,000 (the first status after the restart, a moment later). SIGKILL at 63,000 came back at 33,000: the work built since the last commit (30,000, about 10 s here) was lost and the rest kept. How much a SIGKILL loses at 10M depends on how often the build commits; the run measures it.
- **The catch-up:** 5,000 new records written while stopped; the resumed build indexed them, and after the swap stored = searchable = 95,000, with 50 of 50 sampled hashes found.
- **The swap:** `finishing` and `swapping` were seen for about 17.7 s in all. The probe answered throughout: no failures, and its longest gap between answers was 0.29 s.
- **After the swap, `v5-t1` was gone:** only `v8-t2` was left. See "Finding: the old index after the swap".
- **The comparison:** all 300 totals the same as a fresh index of the same store, all exact; the first 10 hits were the same set for 195 and in the same order for 153 (ranking, not checked).

**Fixed after the first two runs** (the second after the self-review):
- the 1M preflight's binary argument, and a query iterator that could run dry;
- the pre-migration snapshot's name (`lodestar.pre-v<n>.db`, not a folder), and the rebuild's versions read from the index folders, since `/api/status` doesn't give them;
- the resume evidence, which read the stopped server's last status rather than the restarted one's;
- the swap's probe, which was read before its window ended and so always showed a gap of about 5 s at the end (the second run's "4.9 s" was that);
- a failed read in the disk sampler, which ended its thread silently;
- v0.5.1's stop message, which would have named the URL; a `failed` rebuild, now a stop at once; the namespace check before the Docker socket's bind; the rule's check, now against a fresh index.

**After the runner's review** (SIGTERM and SIGHUP turned into a stop, a refused rule change recorded rather than fatal, the rule's replay window named, the RSS peak over all sessions, the floor after the swap, and the comparison leaving out queries stopped early), a fourth run exited 0 the same way in 147 s, with the reader restored, `index_other` 0, 104 entries replayed from the rule to the SIGINT, the rule's check 6,796 on both indexes, the probe's longest gap 0.29 s, and 300 of 300 totals equal. One earlier attempt stopped at preflight with "the reader's standing password didn't log in; nothing changed", because the sandbox's PostgreSQL had stopped: the check worked as written, and nothing was rotated.

**For r3** (the drain's end at the store's live count, the reconciliation, 9 h), a run exited 0 the same way in 164 s: `old_unindexed` and `new_unindexed` both reconciled with 0 deleted (the synthetic source has nothing a filter holds back, so this checks the procedure, not the 2,880), and 300 of 300 totals equal. The completion rule, the plateau stop and the reconciliation are covered by the tests with run 2's numbers.

**For r4** (a dead server a stop, signals ignored from the first stop, with main at X-rebuild-swap-mem's head): a full run exited 0 the same way. A second run had its server's child killed with SIGKILL mid-rebuild, as the OOM killer would. The supervisor exited 137, and within seconds the driver stopped with `STOP: the server exited (status 137, …)`, wrote its partial report (`server_exit` 137, `withheld` 0), put the reader's password back, and left no pilot-user process.

The sandbox's numbers aren't reported, because its disk, data and binaries aren't testerbox's.

### Finding: the old index after the swap

**Architecture §12.2's rollback, step 5** (`architecture.md:1653`), says "the new version keeps the previous version's index directory until probation passes, so the previous version finds its own index intact."

**`crates/search/src/rebuild.rs` deletes it at the swap:** once the retired index is released, `clean()` (`rebuild.rs:872`, and `:894` on a start with no rebuild; documented at `:1653`) deletes "older complete indexes", with no check for probation. The rehearsal shows it: after the swap, only `v8-t2` was left. A rollback in probation would then rebuild `v5-t1` from the store in the background, which §8 allows as the fallback ("if that index is ever missing").

**Repro:** start main on a copy of a v0.5.1 data folder, let the rebuild swap, then list `index/`.

**For the disk figures** (runner, step 0): the old folder is there until the swap in either case, so the high-water mark is the same with it kept or deleted. Only the steady state after the swap differs: the results give it as main leaves it (`index_after_swap`), and with the old folder kept, that plus `v5-t1`'s size (`old_parts.index`). Reported to the runner, not fixed here.

## Files

- **`rebuild10m.py`:** the driver. It imports `../10m/pilot10m.py` (and through it `../1m/pilot.py`, `../1m/overlap.py` and `../smoke/smoke.py`) and `../10m/diag10m.py`, and reuses their safety and measuring parts unchanged: the preflight, the setpriv runner and its reads, the drain, the RSS split and its sampler, the names sample, the query mix, the per-phase CPU figures, the scrub and the clean-up. It sets this run's limits and floors on those modules. It adds the reader's rotation, the tree copy, the status monitor, the duty-cycled load and probe, the disk sampling, the two interrupted legs with the catch-up, the rule change, and the comparison. Its `--as-user` reads run through this file.
- **`test_rebuild10m.py`:** its tests (78): the SCRAM verifier's derivation, the source URL, the reader's rotation against a fake psql (only a verifier sent, no password on any command line, statement logging off, `reader-role.sql` re-run and both logins checked, a standing password that fails stopping with nothing changed, a failed restore reported and retried, and `run()` restoring on a stop, on SIGTERM and on SIGHUP, and still writing its report when a second SIGTERM arrives during the restore), a server that exits being a stop with its status, the rebuild's checks putting that stop before the disk floor and `failed`, any other stop while a server is dead still reporting its status, the partial report flushed, commands started after a stop still interruptible, the driver's own stops (the disk floor, a limit) ignoring the signals after them (the floor then step 6's `pkill -INT` reporting the floor), SIGINT doing the same, a sampler thread's stop leaving the handlers alone, a signal after the report adding no second one, the SIGKILL leg's server cleared before its child wait, the idle points stopping at a dead server, the status wait after a restart stopping at a dead server, a refused rule change recorded and the run going on, the RSS peak over sessions, the admin command, v0.5.1's summary line, the tree copy (links refused), the parts by index folder (other names counted, never named), the status monitor (phases, replay, unavailable groups, the swap, and a restart dropping the stopped server's progress), v0.5.1's stop message without the URL, the load's figures (windows, every failure counted, the duty cycle), the swap's gaps, the comparison (queries stopped early left out), the logged high-water, the disk sampler, its floor and its failed samples kept after a stop, the comparison's deadline, each drain's progress series (a rate per sample, a 10 s limit per request, a last sample on a stop, failed samples counted, and a SIGTERM during the last sample still stopping the run), the drain's end at the store's live count (run 2's plateau ending there, the live count read only with the lag 0 and at most every 30 s, a plateau short of it a stop, a live count still falling not one, a flickering lag ending at the limit, the last figures kept on a stop, the end at the matching stats read, an earlier live read once searchable moves, the limit), the live read on a WAL store beside an uncommitted write (committed counts, and no write through the read-only connection), the gap's reconciliation (a null stats count recorded, a gap that doesn't reconcile stopping the old side), the live counts read-only, the arguments and the limits. Run them from this folder with `python3 -I -m unittest discover -s .` (the 10M and 1M drivers' the same way from theirs). CI doesn't run them.
- **`results/`:** r4's record: `r4-rebuild10m.json` (the driver's report as relayed) and `r4-run.json` (the identity, step times, checker, the server's memory from `/proc` and the operator's notes). See "Results (r4, 2026-12-17)".
