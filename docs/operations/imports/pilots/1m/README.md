# G-import-1M: the 1M import pilot on testerbox

The run sheet for build-plan §0.6's first owner stage ("Import scale": **1M**, then 10M), on the owner's own data. Another session runs it at testerbox's console, step by step. It reports back through the runner, and the results go into this README in a second PR.

The ladder, the measures and most of the driver come from the smoke stages (`../smoke/README.md`). Three things differ:
- **The data is real:** Bitmagnet input B, restored and checked under `../../bitmagnet-restore.md` (R1 passed on main 2a82e38f).
- **Lodestar runs unprivileged and offline:** its own system user, no capabilities, no network (runner's ruling, 2026-12-16).
- **The report carries aggregates only.**

## Rules for this run

These are testerbox's standing limits. Every step keeps them.

- **Reports:** counts, times and sizes only. Never a torrent name, info hash, file path, raw log, database or binary. The driver prints aggregates only, and replaces anything shaped like a hash or a query word with `[withheld]` (`"withheld"` counts them; it should be 0).
- **No network:** no crawl, VPN or DHT.
  - The driver and Lodestar run in a network namespace of their own, which holds only `lo`. The driver refuses to start anywhere else.
  - PostgreSQL is reached only through the `bitmagnet-socket` volume, bound read-only into the work folder.
  - The image build (step 2) fetches its build inputs, as testerbox's earlier builds of main did. Nothing else uses the network.
- **Lodestar never runs as root** (runner's ruling, 2026-12-16). It parses untrusted data, and testerbox holds a root-only key for the bench loop.
  - Every `lodestar` command runs as `lodestar-pilot` through `setpriv`: no supplementary groups, no capabilities, `no_new_privs`.
  - No `PUID`, `PGID` or `LODESTAR_ALLOW_ROOT`.
  - The driver stays root only to bring `lo` up, make two read-only bind mounts, copy the password, read `/proc` and drop the page cache.
- **Changes:** nothing outside testerbox.
  - The originals stay read-only.
  - `bitmagnet-restore` keeps running and isn't changed: its socket and the socket's permissions are left as they are.
- **A gap is a stop. Never stitch runs.** The one planned Ctrl-C pause (step 3) is part of the procedure: one job, resumed at once, with the gap reported and not counted. Anything else that interrupts the run (a crash, a reboot, a killed process, a limit) ends it. Go to step 6, and report.
- **UTC throughout:** run `date -u +%FT%TZ` wherever a step records a time.

## Time limits

**The whole run, from step 1 to the end of step 6: 8 hours hard. Expect about 2 to 3 hours for arm 1.**
- A 1M import at the 2,000/s line is about 8 minutes, and the smoke stages project the rest at minutes each.
- An overrun of hours means something is wrong while the bench loop stands paused, so the limit is below the brief's default of 12 h.

| Step | Limit | Expected (projected from smoke and X-import-rate-1m) |
|---|---|---|
| 1. Pause the bench loop | 60 min, including waiting for a running job | 1 min |
| 2. Build | 60 min | 10–20 min |
| 3. Arm 1, the driver as a whole | 6 h (`LIMITS["run"]`) | 1–1.5 h |
| ‑ `import inspect` | 60 min | seconds |
| ‑ write, each leg | 60 min | 2–10 min together |
| ‑ drain, restore, removal (each) | 60 min | 3–10 min |
| ‑ any other `lodestar` command | 30 min | seconds |
| ‑ `/healthz` after a start | 10 min | under 30 s |
| 4. Arm 2 (optional) | whatever is left of the 8 h, minus 30 min for step 6; at least 2.5 h left, or skip it | 1.5 h |
| 5. Checker again | 30 min | minutes |
| 6. Clean up and resume | 30 min | 5 min |

The driver enforces its own limits. On any of them it prints `STOP: …` and its partial JSON, and exits non-zero.

## Stop rules

Any of these ends the run:
- a non-zero exit from any command below;
- a `STOP:` line;
- a step over its limit;
- free space under 50 GiB at any check;
- the checker's counts or sample hashes changing between step 0 and step 5;
- an unplanned gap.

On a stop: don't retry, don't resume, don't change permissions. Go straight to step 6 (clean up, resume the bench loop). Then report the step, the `STOP:` line or exit code, and the partial JSON. A source refusal is reported by its label only (`[label]` at the end of the message); the message may name a path.

## Step 0: preflight

Everything below runs in a root shell (`sudo -i`) at testerbox's console.

1. **Set the variables.** `BASE` is a new folder on the SSD, with at least 100 GiB free; Lodestar's user must be able to pass through every folder above it. `REPO` is testerbox's clone, the one R1 used.

   ```sh
   BASE=<a new folder on the SSD>
   REPO=<the repository clone>
   mkdir -m 0755 "$BASE" "$BASE/bin" "$BASE/report"
   date -u +%FT%TZ > "$BASE/report/started"
   df -B1 --output=avail "$BASE" | tail -1      # ≥ 100 GiB (107374182400)
   nproc; grep -m1 'model name' /proc/cpuinfo; grep MemTotal /proc/meminfo
   ```

2. **Check that `bitmagnet-restore` is up and nothing else is running Lodestar.**

   ```sh
   docker ps --filter name=bitmagnet-restore --format '{{.Status}}'   # Up …
   pgrep -x lodestar || echo none                                     # none
   ```

3. **Run the checker before anything changes** (`../../bitmagnet-restore.md` step 7; the database declares UTF8):

   ```sh
   docker run --rm --network none \
     -v bitmagnet-socket:/var/run/postgresql:ro -v bitmagnet-secrets:/run/secrets:ro \
     -v "$REPO/target/restore-check/release:/opt/check:ro" \
     debian:bookworm-slim /opt/check/bitmagnet_check \
       --host /var/run/postgresql --dbname bitmagnet --user bitmagnet_reader \
       --password-file /run/secrets/reader_pw --encoding UTF8 \
       --statement-timeout 3600 > "$BASE/report/check-before.json"
   echo "exit $?"                                                     # exit 0
   ```

   - **Expected:** exit 0, and the `torrents` count 12,403,806 and the `torrent_files` count 28,617,823, as R1 found. It runs without `--data-dir`, so it skips the disk check: PostgreSQL only reads in this run.
   - **Keep `check-before.json` on testerbox.** It holds sample hashes of the stored bytes; report only its pass and counts.

4. **Create Lodestar's user,** or check the one from an earlier run:

   ```sh
   id lodestar-pilot 2>/dev/null || useradd --system --user-group --no-create-home \
     --home-dir /nonexistent --shell /usr/sbin/nologin lodestar-pilot
   id lodestar-pilot        # uid=…(lodestar-pilot) gid=…(lodestar-pilot) groups=…(lodestar-pilot)
   ```

   - **Expected:** exactly one group, its own.
   - **Stop if** it's in `sudo`, `docker` or any other group.
   - The driver checks this again, and stops on a login shell, a supplementary group, or uid or gid 0.

5. **Check the user can't read the bench loop's files.** The driver checks this again.

   ```sh
   find /etc/lodestar-bench -type f -exec setpriv --reuid=lodestar-pilot --regid=lodestar-pilot \
     --clear-groups head -c 1 {} \; >/dev/null 2>&1 && echo READABLE || echo ok
   ```

   - **Expected:** `ok`. `READABLE` is a stop; don't change the files' permissions.
   - The check covers the files, so listing the folder's names is allowed.

## Step 1: pause the bench loop

The runner's exact commands:

```sh
touch /etc/lodestar-bench/paused                     # the loop starts no runner while it exists
for id in $(docker ps -q --filter ancestor=lodestar-bench-runner); do
  docker top "$id" | grep -q Runner.Worker && echo "BUSY $id" || docker stop "$id"
done
docker ps -q --filter ancestor=lodestar-bench-runner  # prints nothing
```

- **`BUSY <id>`** means a bench job is running. Re-run the loop every few minutes, for up to 60 minutes in all. If it's still busy, it's a stop: remove the flag (step 6's "Resume the bench loop") and report.
- **Record the time:** `date -u +%FT%TZ > "$BASE/report/paused"`.

## Step 2: build main

**Build the release image locally, then run its binary natively.**
- **Why the image:** it's the build users get, a static musl binary with mimalloc. A native glibc `cargo build` holds about 400 MB more after a 1M drain (`docs/decisions/2026-11-27-X-import-drain-memory.md`), so its memory figures wouldn't be the product's.
- **Why natively:** the driver reads the server's memory from `/proc`, drops the page cache between runs, and runs the binary as its own user in a namespace with no network. The image is distroless, with no shell, so none of that works inside it.

```sh
cd "$REPO" && git fetch origin main && git checkout --detach origin/main
SHA=$(git rev-parse HEAD); echo "$SHA" > "$BASE/report/sha"
date -u +%FT%TZ > "$BASE/report/build-start"
docker build -f packaging/docker/Dockerfile --build-arg REVISION="$SHA" \
  -t "lodestar-pilot:${SHA%"${SHA#????????}"}" .                    # tag: the first 8 digits
date -u +%FT%TZ > "$BASE/report/build-end"
docker image inspect -f '{{.Id}}' "lodestar-pilot:${SHA%"${SHA#????????}"}" > "$BASE/report/image-id"
cid=$(docker create "lodestar-pilot:${SHA%"${SHA#????????}"}")
docker cp "$cid:/lodestar" "$BASE/bin/lodestar" && docker rm "$cid"
chown root:root "$BASE/bin/lodestar" && chmod 0755 "$BASE/bin/lodestar"
sha256sum "$BASE/bin/lodestar" | cut -c1-64 > "$BASE/report/binary-sha256"
file "$BASE/bin/lodestar"                         # ELF 64-bit … statically linked
```

- **Expected:** the build ends with the image tagged, and `file` says `statically linked`.
- **Stop if** the build fails, or takes more than 60 minutes.
- Use the same `SHA` for every later step. Don't fetch `main` again during the run.

## Step 3: arm 1, Bitmagnet input B at 1M

**Run the driver.** It's one command, and it prints only JSON on stdout.

```sh
cd "$REPO/docs/operations/imports/pilots/1m"
SOCK=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-socket)
SEC=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-secrets)
unshare --net --mount --propagation private \
  python3 -I pilot.py --bin "$BASE/bin/lodestar" --work "$BASE/work" --user lodestar-pilot \
    --kind bitmagnet --pg-socket "$SOCK" --pg-password-file "$SEC/reader_pw" \
  > "$BASE/report/arm1.json" 2> "$BASE/report/arm1.err"
echo "exit $?"
```

`--limit 1000000`, `--pause-at 400000` and `--load-secs 20` are the defaults. Don't change them.

### What the driver does

| # | Step | How |
|---|---|---|
| 1 | Preflight | It checks that it's root, in a network namespace holding only `lo` (then brings `lo` up), and in a mount namespace of its own. It checks the user as step 0 did, and that the work folder is new or empty. The folder becomes the user's, mode 700. The password is copied to `work/reader_pw` (mode 600, the user's). The socket folder is bound read-only at `work/pgsock`. |
| 2 | Init | It starts the server once on a fresh data folder, sets the admin password, accepts the Legal Notice, and stops. The default config and filter packs apply: no made-up rules or blocklist, whose words would have to come from real names. |
| 3 | `import inspect` | Exit 0 proves the user reaches PostgreSQL through the socket. A refusal is a stop, reported by its label. |
| 4 | Backup | `lodestar backup` of the empty store (the ladder's rule). |
| 5 | Write, with the SIGINT pause | `import start --source bitmagnet --limit 1000000`, then SIGINT once the job's live progress (`import status 1`, polled each second) passes 400,000 read. The job pauses at its last committed batch and the command exits 0, `ended: paused`. At once, `import resume 1 --limit <1,000,000 − read>`. **Write time is leg 1 plus leg 2;** the gap between them is reported as `gap_s`. |
| 6 | Drain | It starts the server, offline, and times from its launch until searchable equals stored and the index lag is 0. RSS is sampled every 0.25 s for the peak. |
| 7 | Idle | After 15 s it records RSS, the have-filter, the review queue, and 10 Insights rounds. It stops the server and measures the size of every part. |
| 8 | Cold start | It drops the page cache, starts, and times `/healthz` and a first file search. |
| 9 | Query load | 20 s each: 1 client, 4 clients, then 4 clients plus an Insights round every second. The query words come from the stored names and stay in memory. |
| 10 | Backup and restore | `lodestar backup`, then a restore into a new folder: copy, `reindex`, start, drain. |
| 11 | Removal by job | It cancels job 1, then imports job 2: `overlap.py`'s file, holding 500 of job 1's hashes and 500 made-up ones, with made-up names (mode 600, in the work folder). Then `import remove 1 --yes`, and checks by membership, the store and `hash:` searches. The search samples (50 each way) come from rows no filter rule hides, since search leaves hidden rows out; `remove.check.hidden` counts the rest. |

**The first 1M is the importer's own:** `--limit` reads the source in the importer's cursor order, by info hash. That's a spread across the whole source, not its oldest or newest rows.
- The driver checks the limit only between batches of up to 500 records, so a run can read up to 499 past it.
- The report gives the exact count read (`import.read`) and the overshoot.

**A `--limit` job ends paused, never `complete`** (`driver.rs`: a limit is a pause). So:
- "indexed" means searchable equals stored with no lag, not the job's phase;
- the end to end figure is write time plus launch to searchable;
- before the removal check the driver cancels job 1, which keeps its records, because `remove` refuses a job that can still read.

### Expected

- **Exit 0,** and `arm1.err` is empty.
- In `arm1.json`:
  - no `stopped` key, and `withheld` is 0;
  - `import.read` between 1,000,000 and 1,000,499, and `import.control` is `paused`;
  - `import.sigint.read_seen` ≥ 400,000;
  - `drain.stored` equals `drain.searchable`.
- **The removal check:**
  - `remove.check.job1_only_left_in_store` 0 and `job1_sample_found_by_search` 0;
  - `job2_missing_from_store` 0 and `job2_sample_found_by_search` 50;
  - `job1_membership_rows_left` 0;
  - `remove.check.hidden` is a count, not a failure: rows a default pack hides (`sizes.counts.hidden` overall).
  - `stored_after` equals `expected_after`.

**Anything else is a finding:** report it as it is. A non-zero exit or a `STOP:` line is a stop. `arm1.err` stays on testerbox: it may hold a traceback with a path. Report its last line only if it starts with `STOP:`.

**Bitmagnet's database declares UTF8**, not R1's usual `SQL_ASCII`. The importer reads names as bytes (`convert_to(…, 'SQL_ASCII')`), and PostgreSQL leaves bytes unconverted when the target is `SQL_ASCII`. So nothing changes for the import, and `import.counters.invalid` shows any names it couldn't decode.

## Step 4: arm 2, input #2 (optional)

**First, read its schema, read-only.** `FILE2` is the SQLite file's path. The driver binds its folder read-only into a new work folder, then runs only `import inspect`, as `lodestar-pilot`, with the same isolation.

```sh
FILE2=<the SQLite database>
ls -l "$FILE2" "$FILE2-wal" "$FILE2-journal" 2>/dev/null           # modes and sizes only
unshare --net --mount --propagation private \
  python3 -I pilot.py --bin "$BASE/bin/lodestar" --work "$BASE/work2" --user lodestar-pilot \
    --kind magnetico --source "$FILE2" --inspect-only \
  > "$BASE/report/arm2-inspect.json" 2> "$BASE/report/arm2-inspect.err"
echo "exit $?"
```

The adapter opens the file `SQLITE_OPEN_READ_ONLY`, and the bind is read-only too, so the original can't change.

**Read the result as follows:**
- **`inspect.exit` 0 and `inspect.source` `magnetico`:** a supported layout. Report `inspect.rows`, `inspect.rows_counted` and `inspect.enough_space`.
  - **If at least 2.5 h of the 8 h remain,** run arm 2 at 1M: the step 3 command with `--work "$BASE/work3" --kind magnetico --source "$FILE2"` in place of the Bitmagnet flags, writing `arm2.json` and `arm2.err`. The same expectations apply, except `import.counters` are Magnetico's.
  - **Otherwise,** skip it and say so.
- **`inspect.exit` 3 or 1** (the driver itself still exits 0 in `--inspect-only`): arm 2 is out of scope for this run. Report `inspect.label` only.
  - That covers a file that isn't Magnetico, a non-empty `-wal` or `-journal` (`source_not_quiescent`), and a file `lodestar-pilot` can't read.
  - **Make no copy, checkpoint or permission change** to get past it. That would be a new decision for the runner.

## Step 5: the checker again

Run step 0.3's command again, writing `check-after.json`.

- **Expected:** exit 0, the same counts, and every `sha256` in `samples` the same as in `check-before.json`:

  ```sh
  python3 -I -c 'import json,sys; s=lambda p: json.dumps(json.load(open(p)).get("samples"), sort_keys=True); print("same" if s(sys.argv[1]) == s(sys.argv[2]) else "CHANGED")' "$BASE/report/check-before.json" "$BASE/report/check-after.json"
  ```

- **`CHANGED` is a stop and a finding:** report it.

## Step 6: clean up and resume the bench loop

Run this after the last arm, and after any stop.

```sh
pkill -u lodestar-pilot || true                      # nothing should be left; the driver kills its own
rm -rf "${BASE:?}/work" "${BASE:?}/work2" "${BASE:?}/work3"   # data, backups, logs, password copy, overlap file
rm -f "${BASE:?}/report/arm1.err" "${BASE:?}/report/arm2.err" "${BASE:?}/report/arm2-inspect.err"
docker ps --filter name=bitmagnet-restore --format '{{.Status}}'   # still Up …
rm /etc/lodestar-bench/paused
date -u +%FT%TZ > "$BASE/report/resumed"
```

**Within 6 minutes,** check that the loop is back:

```sh
docker ps -q --filter ancestor=lodestar-bench-runner        # one id
journalctl -u lodestar-bench-loop --since -10min | grep -c "starting a runner"   # ≥ 1
```

**Keep these:**
- `$BASE/bin/lodestar`, the image and `lodestar-pilot`, for the 10M stage;
- `$BASE/report`: aggregates, times and the checker's JSON, which stays on testerbox.

The work folders are gone, and with them every name, hash and log.

## Report template

Send this to the runner, filled in: numbers only, every time in UTC. Attach `arm1.json`, plus `arm2.json` or `arm2-inspect.json`. They're aggregates, scrubbed by the driver; check that `withheld` is 0 before sending.

```text
G-import-1M report, testerbox
Started / paused / resumed (UTC):     …Z / …Z / …Z
Commit / image id / binary sha256:    <40 hex> / sha256:<64 hex> / <64 hex>
Build:                                <min> (start …Z, end …Z)
Machine:                              <nproc> cores, <CPU model>, <RAM GiB>; SATA SSD (436 MB/s write, 540 MB/s read); Ubuntu 26.04, Docker CE
Checker before / after:               pass / pass; torrents <n> / <n>; torrent_files <n> / <n>; samples same|CHANGED
Arm 1 (Bitmagnet B):                  exit <n>; withheld <n>; stopped: <none|STOP line>
  read / overshoot:                   <n> / <n>
  write: leg 1 / leg 2 / gap:         <s> / <s> / <s>
  drain (launch → searchable):        <s>; peak RSS <MB> (anon <MB>)
  end to end:                         <s>, <n>/s (line 2,000/s)
  all in:                             <B>/torrent (≈ 2,300)
  removal check:                      as expected | <which key differs>
Arm 2 (input #2):                     inspect exit <n>, label <label|none>, rows <n> (counted yes|no); run | skipped (why) | out of scope
Stops or findings:                    <none | what, in counts and times only>
```

**The disk is SATA, not NVMe.** That's the setting for every figure in this run: the §3 search targets are for NVMe and 4 cores, and smoke ran on a virtio disk. The results tables carry the disk next to every number.

## Rehearsal (not a measurement)

The driver was run end to end in a cloud sandbox before this sheet went to testerbox, on main 993b5087, to prove that the procedure works. The run was:
- as `lodestar-pilot` through `setpriv`;
- under `unshare --net --mount`;
- on synthetic sources from `../smoke/`: a 100k Bitmagnet database through its socket, and the same 100k as a Magnetico file;
- with `--limit 90000 --pause-at 30000`.

Both arms exited 0, with `withheld` 0. The SIGINT paused leg 1 at 38,500 records (Bitmagnet) and 61,000 (Magnetico, which reads faster, so more records went by within the one-second poll). The resume read the rest to exactly 90,000. The removal check passed: 0 of job 1's records left, and 50 of 50 of job 2's found. `--inspect-only` reported a file the user can't read as `source_unavailable`, and the source's SHA-256 was unchanged.

The sandbox's numbers aren't reported: its disk and data aren't testerbox's.

It also showed why the removal check samples only visible rows. Main's default packs hid 36,997 of the 90,000 Bitmagnet rows and 30,199 of the 90,000 Magnetico rows made from the smoke generator's synthetic names (`flags::HIDDEN`), and search leaves hidden rows out.

## Results

This section is filled in by the second PR (`G-import-1M: 1M pilot results`) from testerbox's report. It will hold:
- `results/*.json`, the aggregates;
- the tables, in smoke's layout;
- what meets §0.6 and `docs/owner-decisions.md` §1.6, and what doesn't, with what drives any miss.

The pass or fail call is the runner's, and a miss goes to the owner.

## Files

- `pilot.py`: the driver. It imports `../smoke/smoke.py`'s helpers (sizes, drain, query load, Insights, membership) and adds the unprivileged runner, the namespace checks, the two write legs, the RSS sampler and the scrub.
- `overlap.py`: the removal check's second source, built on `../smoke/gen_magnetico.py`'s vocabulary.
- `test_pilot.py`: tests for the scrub, the inspect summary, the refusal label, the namespace check, the hidden-row filter, `own()` and the overlap file. CI doesn't run them yet (`ci.yml` runs only `../smoke/`'s tests). Run them with `python3 -m unittest test_pilot` from this folder.
