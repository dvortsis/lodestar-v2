# G-import-1M: the 1M import pilot on testerbox

This is the run sheet for the first owner stage of build-plan §0.6's import ladder ("Import scale": **1M**, then 10M), on the owner's own data.
- Another session runs it at testerbox's console, step by step.
- It reports back through the runner.
- The results go into this README in a second PR.

The ladder, the measures and most of the driver come from the smoke stages (`../smoke/README.md`). Three things differ:
- **The data is real:** Bitmagnet input B, restored and checked under `../../bitmagnet-restore.md` (R1 passed on main 2a82e38f).
- **Lodestar runs unprivileged and offline** (runner's ruling, 2026-12-16).
- **The report carries aggregates only.**

## Rules for this run

These are testerbox's standing limits. Every step keeps them.

- **Reports: counts, times and sizes only.** Never a torrent name, info hash, file path, raw log, database or binary.
  - The driver puts only aggregates in its JSON.
  - It replaces anything shaped like an info hash, or equal to one of its query words, with `[withheld]`. `withheld` counts the replacements and should be 0.
- **No network.** No crawl, VPN or DHT.
  - The driver and Lodestar run in a network namespace of their own that holds only `lo`. The driver refuses to start anywhere else.
  - PostgreSQL is reached only through the `bitmagnet-socket` volume, bound read-only into the work folder.
  - Only the image build (step 3) uses the network, to fetch its build inputs, as testerbox's earlier builds of main did.
- **Lodestar never runs as root** (runner's ruling, 2026-12-16). It parses untrusted data, and testerbox holds a root-only key for the bench loop.
  - Every `lodestar` command runs as `lodestar-pilot` through `setpriv`: no supplementary groups, no capabilities, and `no_new_privs`.
  - Every one also runs with no stdin, in a session of its own, so it has no controlling terminal and can't reach the operator's console.
  - There's no `PUID`, `PGID` or `LODESTAR_ALLOW_ROOT`.
  - **Host sockets are hidden.** The network namespace doesn't cover Unix sockets on the host, such as resolved's, D-Bus's or Docker's under `/run`. So the driver mounts an empty `tmpfs` over `/run` in its own mount namespace, and preflight checks, as the user, that those sockets are gone. PostgreSQL's socket is bound in from its own volume folder, which is outside `/run`.
- **Root never handles anything that `lodestar-pilot` can change.** The driver itself runs as root, so the work folder is split:
  - **`work/logs` and `work/tmp` are root's** (mode 700): the driver's logs and the overlap file's build. Each log is opened new, and never through a link.
  - **`work/run` is `lodestar-pilot`'s** (mode 700): the data folder, the backups and the restore.
  - **Before handing `work/run` over,** root makes the folder and binds the source into it read-only. It writes the password copy (mode 600), then gives the user that folder and that file, without walking the tree.
  - **After that,** root opens, copies, changes the owner of, and measures nothing inside it. Every store read, every size and the restore copy run as `lodestar-pilot`, and root only reads their JSON.
  - **Root still moves the overlap file in, and later unlinks it and the password copy.** It sets the file's owner while the file is still in its own `tmp/`, then renames it. Neither a rename nor an unlink follows a link.
  - **Otherwise root only** brings `lo` up, mounts the `tmpfs` over `/run`, reads `/proc`, drops the page cache and checks free space. At the end it kills every process `lodestar-pilot` still has.
- **Change nothing outside testerbox.**
  - The originals stay read-only.
  - `bitmagnet-restore` keeps running unchanged: its socket and the socket's permissions are left as they are.
- **A gap is a stop. Never stitch runs.**
  - The one planned Ctrl-C pause (step 4) is part of the procedure: one job, resumed at once, with the gap reported and not counted.
  - Anything else that interrupts the run ends it: a crash, a reboot, a killed process or a limit. Go to step 7, and report.
- **Times are UTC throughout:** use `date -u +%FT%TZ` wherever a step records one.

## Time limits

**The whole run, from step 1 to the end of step 7: 8 hours hard. Expect about 2 to 3 hours for arm 1.**
- A 1M import at the 2,000/s line takes about 8 minutes, and the smoke stages project each of the other measures at minutes.
- An overrun of hours means something is wrong, while the bench loop stands paused, so the limit is below the brief's default of 12 h.
- Step 1 writes the end of the 8 h, less 30 minutes for steps 6 and 7, to `report/until`. Both arms pass it to the driver as `--until`, which cuts every step's limit to what's left.

| Step | Limit | Expected (projected from smoke and X-import-rate-1m) |
|---|---|---|
| 1. Pause the bench loop | 60 min, including waiting for a running job | 1 min |
| 2. Checker and database size | 30 min | minutes |
| 3. Build | 60 min | 10–20 min |
| 4. Arm 1, the driver as a whole | 6 h, and `--until` | 1–1.5 h |
| ‑ `import inspect` | 60 min | seconds |
| ‑ write, each leg | 60 min | 2–10 min together |
| ‑ drain, restore, removal, each | 60 min | 3–10 min |
| ‑ any other `lodestar` command or read | 30 min | seconds |
| ‑ `/healthz` after a start | 10 min | under 30 s |
| 5. Arm 2 (optional) | `--until`; skip it unless at least 2.5 h of the 8 h remain | 1.5 h |
| 6. Checker again | 30 min (reserved) | minutes |
| 7. Clean up and resume | (reserved in the same 30 min) | 5 min |

The driver enforces its own limits. On any of them it prints `STOP: …` in its JSON (`stopped`) and exits non-zero.

## Stop rules

Any of these ends the run:
- a non-zero exit from any command below;
- a `stopped` key in the driver's JSON;
- a step over its limit;
- free space under 50 GiB at any check (the driver checks it at preflight and before the write, each backup and the restore copy);
- the checker's counts or sample hashes changing between step 2 and step 6;
- an unplanned gap.

**On a stop,** don't retry, don't resume and don't change permissions. Go straight to step 7: clean up and resume the bench loop. Then report:
- the step;
- the `stopped` line from the JSON, or the exit code;
- the partial JSON.

**A source refusal is reported by its label only** (`[label]` at the end of the message). The message may name a path.

## Step 0: preflight

Everything below runs in a root shell (`sudo -i`) at testerbox's console. Nothing in this step is heavy.

1. **Set the variables.**
   - `BASE` is a new folder on the SSD, with at least 100 GiB free. `lodestar-pilot` must be able to pass through every folder above it.
   - `REPO` is testerbox's clone, the one R1 used. The sheet never changes its checkout: the build uses a separate worktree (step 3), because `bitmagnet-restore` has a folder of the clone mounted.

   ```sh
   BASE=<a new folder on the SSD>
   REPO=<the repository clone>
   mkdir -m 0755 "$BASE" "$BASE/bin" "$BASE/report"
   df -h --output=avail "$BASE" | tail -1       # at least 100G
   nproc; grep -m1 'model name' /proc/cpuinfo; grep MemTotal /proc/meminfo
   docker ps --filter name=bitmagnet-restore --format '{{.Status}}'   # Up …
   pgrep -x lodestar || echo none                                     # none
   ```

2. **Create Lodestar's user,** or check the one from an earlier run:

   ```sh
   id lodestar-pilot 2>/dev/null || useradd --system --user-group --no-create-home \
     --home-dir /nonexistent --shell /usr/sbin/nologin lodestar-pilot
   id lodestar-pilot        # uid=…(lodestar-pilot) gid=…(lodestar-pilot) groups=…(lodestar-pilot)
   ```

   - **Expected:** exactly one group, its own.
   - **Stop if** it's in `sudo`, `docker` or any other group.
   - The driver checks the user again: it stops on a login shell, a supplementary group, or uid or gid 0.

3. **Check that the user can read none of the bench loop's files.** The command prints each file the user *can* read.

   ```sh
   find /etc/lodestar-bench -type f -exec setpriv --reuid=lodestar-pilot --regid=lodestar-pilot \
     --clear-groups head -c 0 {} \; -print 2>/dev/null
   ```

   - **Expected:** no output.
   - **Any line is a stop.** Don't change the files' permissions.
   - `head -c 0` opens each file without reading it. Listing the folder's names is allowed: the key is a file. The driver checks the files again.

## Step 1: pause the bench loop

These are the runner's exact commands:

```sh
install -m 600 /dev/null /etc/lodestar-bench/paused  # the loop starts no runner while it exists; root-only, like the folder's other files
for id in $(docker ps -q --filter ancestor=lodestar-bench-runner); do
  docker top "$id" | grep -q Runner.Worker && echo "BUSY $id" || docker stop "$id"
done
docker ps -q --filter ancestor=lodestar-bench-runner  # prints nothing
```

**`BUSY <id>` means a bench job is running.**
- Re-run the loop every few minutes, for up to 60 minutes in all.
- If it's still busy after that, it's a stop: remove the flag (step 7) and report.

**Once nothing is left, start the 8 h clock, and set a backstop** that resumes the bench loop after 8 h 30 min even if this session never reaches step 7:

```sh
date -u +%FT%TZ > "$BASE/report/paused"
echo $(( $(date +%s) + 8*3600 - 1800 )) > "$BASE/report/until"   # 30 min kept for steps 6 and 7
systemd-run --on-active=8h30m --unit=pilot-resume rm -f /etc/lodestar-bench/paused
systemctl list-timers pilot-resume.timer --no-pager            # one timer, left ≈ 8h 30min
```

## Step 2: the checker and the database's size

**Run the checker before the import** (`../../bitmagnet-restore.md` step 7). The database declares UTF8, so pass `--encoding UTF8`. It's read-only, and runs only now that the bench loop is paused: exact counts over 12.4M torrents take minutes.

```sh
docker run --rm --network none \
  -v bitmagnet-socket:/var/run/postgresql:ro -v bitmagnet-secrets:/run/secrets:ro \
  -v "$REPO/target/restore-check/release:/opt/check:ro" \
  debian:bookworm-slim /opt/check/bitmagnet_check \
    --host /var/run/postgresql --dbname bitmagnet --user bitmagnet_reader \
    --password-file /run/secrets/reader_pw --encoding UTF8 \
    --statement-timeout 3600 > "$BASE/report/check-before.json"
echo "exit $?"                                                     # exit 0
docker exec -u postgres bitmagnet-restore psql -X -At -d bitmagnet \
  -c 'SELECT pg_database_size(current_database())' > "$BASE/report/pg-bytes"
```

- **Expected:** exit 0, with 12,403,806 `torrents` and 28,617,823 `torrent_files`, as R1 found.
- **No disk check:** the checker runs without `--data-dir`, so it skips it. PostgreSQL only reads in this run.
- **`pg-bytes`** is the source's restore space, the "PostgreSQL restore space" §0.6 asks for. It's a size, so it can be reported.
- **Keep `check-before.json` on testerbox.** It holds sample hashes of the stored bytes. Report only whether it passed, and its counts.

## Step 3: build main

**Build the release image locally, then run its binary natively.**
- **Why the image:** it's the build users get, a static musl binary with mimalloc. A native glibc `cargo build` holds about 400 MB more after a 1M drain (`docs/decisions/2026-11-27-X-import-drain-memory.md`), so its memory figures wouldn't be the product's.
- **Why natively:** the driver reads the server's memory from `/proc`, drops the page cache between runs, and runs the binary as its own user in a namespace with no network. The image is distroless, with no shell, so none of that works inside it.

The build runs from a separate worktree of `REPO` at a recorded commit. Both arms then run `pilot.py` from that same worktree.

```sh
git -C "$REPO" fetch origin main
git -C "$REPO" worktree add --detach "$BASE/src" origin/main
SHA=$(git -C "$BASE/src" rev-parse HEAD); echo "$SHA" > "$BASE/report/sha"
TAG="lodestar-pilot:$(echo "$SHA" | cut -c1-8)"
date -u +%FT%TZ > "$BASE/report/build-start"
docker build -f "$BASE/src/packaging/docker/Dockerfile" --build-arg REVISION="$SHA" -t "$TAG" "$BASE/src"
date -u +%FT%TZ > "$BASE/report/build-end"
docker image inspect -f '{{.Id}}' "$TAG" > "$BASE/report/image-id"
cid=$(docker create "$TAG") && docker cp "$cid:/lodestar" "$BASE/bin/lodestar" && docker rm "$cid"
chown root:root "$BASE/bin/lodestar" && chmod 0755 "$BASE/bin/lodestar"
sha256sum "$BASE/bin/lodestar" | cut -c1-64 > "$BASE/report/binary-sha256"
"$BASE/bin/lodestar" --version
(cd "$BASE/src/docs/operations/imports/pilots/1m" && python3 -m unittest test_pilot 2>&1 | tail -3)
```

- **Expected:** the image is tagged, `--version` prints a version, and the driver's tests end `OK`. CI doesn't run them, so this is where they run before the driver does.
- **Stop if** the build fails, or takes more than 60 minutes.
- **Relevance isn't re-run here.** §0.6's relevance check is the synthetic `relevance --gate` fixture, which builds its own corpus and doesn't depend on this data. CI runs it on every pull request and push to main whose changes can affect it (`ci.yml`, job `relevance`). The results PR cites that job's result for `SHA`.

## Step 4: arm 1, Bitmagnet input B at 1M

**Run the driver.** It's one command, and it prints only JSON on stdout.

```sh
cd "$BASE/src/docs/operations/imports/pilots/1m"
SOCK=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-socket)
SEC=$(docker volume inspect -f '{{.Mountpoint}}' bitmagnet-secrets)
unshare --net --mount --propagation private \
  python3 -I pilot.py --bin "$BASE/bin/lodestar" --work "$BASE/work" --user lodestar-pilot \
    --until "$(cat "$BASE/report/until")" \
    --kind bitmagnet --pg-socket "$SOCK" --pg-password-file "$SEC/reader_pw" \
  > "$BASE/report/arm1.json" 2> "$BASE/report/arm1.err"
echo "exit $?"
```

The defaults are `--limit 1000000`, `--pause-at 400000` and `--load-secs 20`. Don't change them.

### What the driver does

| # | Step | How |
|---|---|---|
| 1 | Preflight | **Checks:** it runs as root; its network namespace holds only `lo`, which it brings up; and it has a mount namespace of its own. The user passes step 0's checks, and can run the binary and the driver. It mounts an empty `tmpfs` over `/run`, then checks as the user that resolved's, D-Bus's and Docker's sockets are gone. Free space must be at least 50 GiB. **Then it lays out `work/`** as "Rules for this run" describes: root's `logs/` and `tmp/`, and the user's `run/` holding the read-only socket bind and the password copy. `work/` must not exist yet. |
| 2 | Init | It starts the server once on a fresh data folder, sets the admin password, accepts the Legal Notice, and stops. The default config and filter packs apply: no made-up rules or blocklist, whose words would have to come from real names. |
| 3 | `import inspect` | Exit 0 proves the user reaches PostgreSQL through the socket. A refusal is a stop, reported by its label. |
| 4 | Backup | `lodestar backup` of the empty store (the ladder's rule). |
| 5 | Write, with the SIGINT pause | **Leg 1:** `import start --source bitmagnet --limit 1000000`. Once the job's live progress (`import status 1`, polled each second) passes 400,000 read, it sends SIGINT. The job pauses at its last committed batch, and the command exits 0 with `ended: paused`. **Leg 2, at once:** `import resume 1 --limit <1,000,000 − read>`. **Write time is leg 1 plus leg 2;** the gap between them is reported as `gap_s`. The password copy is deleted straight after. |
| 6 | Drain | It starts the server offline and times from launch until searchable equals stored and the index lag is 0. RSS is sampled every 0.25 s: `drain.rss_peak` to searchable, and `rss_peak_to_40s_after` for the 40 s after it, as X-import-drain-memory measured. |
| 7 | Idle | After 15 s it records RSS, the have-filter, the review queue (counts only) and 10 Insights rounds. It stops the server and measures every part's size. |
| 8 | Cold start | It drops the page cache, starts, and times `/healthz` and a first file search. |
| 9 | Query load | 20 s each: 1 client, then 4 clients, then 4 clients plus an Insights round every second. The query words come from the stored names and stay in memory. |
| 10 | Backup and restore | `lodestar backup`, then a restore into a new folder: copy (as the user, regular files only), `reindex`, start, drain. |
| 11 | Removal by job | It cancels job 1, then imports job 2: `overlap.py`'s file, with 500 of job 1's hashes and 500 made-up ones, all under made-up names. The file is built in `tmp/`, mode 600, then moved into `run/`. Then `import remove 1 --yes`, and the driver checks the result by membership, in the store and with `hash:` searches. The search samples (50 of job 1's own, 25 shared, 25 new) are calibrated against the running server before the removal: only rows a `hash:` search shows then are sampled. The default search leaves out rows a rule hides and, while "Show adult content" is off, Adult rows. `remove.check.not_shown_before` counts the rows skipped, and `hidden` counts the `HIDDEN` ones. (Changed after R2; see Results.) |

**The first 1M is the importer's own `--limit`.**
- It reads the source in the importer's cursor order, by info hash. That's a spread across the whole source, not its oldest or newest rows.
- The driver checks the limit only between batches of up to 500 records, so a run can read up to 499 past it.
- The report gives the exact count read (`import.read`) and the overshoot.

**A `--limit` job ends paused, never `complete`** (in `driver.rs`, a limit is a pause). So:
- "indexed" means searchable equals stored with no lag, not the job's phase;
- the end-to-end figure is the write time plus launch to searchable;
- before the removal check the driver cancels job 1, which keeps its records, because `remove` refuses a job that can still read.

### Expected

- **Exit 0,** and an empty `arm1.err`.
- **In `arm1.json`:**
  - no `stopped` key, and `withheld` 0;
  - `import.read` between 1,000,000 and 1,000,499, and `import.control` `paused`;
  - `import.sigint.read_seen` of at least 400,000;
  - `drain.stored` equal to `drain.searchable`.
- **The removal check** (`remove.check`):
  - `job1_only_left_in_store` 0 and `job1_sample_found_by_search` 0;
  - `job2_missing_from_store` 0;
  - `job1_sample` 50 and `job2_sample` 50: a short sample is a stop (the driver checks it);
  - `job2_sample_found_by_search` equal to `job2_sample`;
  - `job1_membership_rows_left` 0;
  - `stored_after` equal to `expected_after`;
  - `hidden` and `not_shown_before` are counts, not failures: rows the default search leaves out (`sizes.counts.hidden` overall).

**Anything else is a finding:** report it as it is. A non-zero exit or a `stopped` key is a stop. `arm1.err` stays on testerbox, because it may hold a traceback with a path. The `STOP:` line is in the JSON as `stopped`.

**Bitmagnet's database declares UTF8**, not R1's usual `SQL_ASCII`, and that changes nothing for the import:
- the importer reads names as bytes (`convert_to(…, 'SQL_ASCII')`);
- PostgreSQL leaves bytes unconverted when the target is `SQL_ASCII`;
- `import.counters.invalid` shows any names it couldn't decode.

## Step 5: arm 2, input #2 (optional)

**First, read its schema, read-only.** `FILE2` is the SQLite file's path. The driver binds the file's folder read-only into a new work folder. It runs only `import inspect`, as `lodestar-pilot`, with the same isolation, and prints only the adapter, the row count, the space check's verdict and the label.

```sh
FILE2=<the SQLite database>
ls -l "$FILE2" "$FILE2-wal" "$FILE2-journal" 2>/dev/null           # modes and sizes only
unshare --net --mount --propagation private \
  python3 -I pilot.py --bin "$BASE/bin/lodestar" --work "$BASE/work2" --user lodestar-pilot \
    --until "$(cat "$BASE/report/until")" --kind magnetico --source "$FILE2" --inspect-only \
  > "$BASE/report/arm2-inspect.json" 2> "$BASE/report/arm2-inspect.err"
echo "exit $?"
```

The adapter opens the file `SQLITE_OPEN_READ_ONLY`, and the bind is read-only too, so the original can't change.

**Read `arm2-inspect.json` as follows.** The driver exits 0 either way.

- **`inspect.exit` 0 and `inspect.source` `magnetico`:** a supported layout. Report `inspect.rows` and `inspect.rows_counted`.
  - **If at least 2.5 h of the 8 h remain,** run arm 2 at 1M: step 4's command, with these changes:
    - `--work "$BASE/work3" --kind magnetico --source "$FILE2"` in place of the Bitmagnet flags;
    - output to `arm2.json` and `arm2.err`.

    The same expectations apply, except that `import.counters` are Magnetico's.
  - **Otherwise,** skip it and say so.
- **`inspect.exit` 3 or 1:** arm 2 is out of scope for this run. Report `inspect.label` only.
  - That covers a file that isn't Magnetico, one with a non-empty `-wal` or `-journal` (`source_not_quiescent`), and one `lodestar-pilot` can't read.
  - **Make no copy, checkpoint or permission change** to get past it. That would be a new decision for the runner.

## Step 6: the checker again

Run step 2's checker command again, writing `check-after.json`. Then compare the samples:

```sh
python3 -I -c 'import json,sys; s=lambda p: json.dumps(json.load(open(p)).get("samples"), sort_keys=True); print("same" if s(sys.argv[1]) == s(sys.argv[2]) else "CHANGED")' "$BASE/report/check-before.json" "$BASE/report/check-after.json"
```

- **Expected:** exit 0, the same counts, and `same`.
- **`CHANGED` is a finding:** report it.

## Step 7: clean up and resume the bench loop

Run this after the last arm, and after any stop.

```sh
pkill -KILL -u lodestar-pilot || true                # the driver kills its own; this is the backstop
for i in $(seq 30); do pgrep -u lodestar-pilot >/dev/null || break; sleep 1; done
pgrep -u lodestar-pilot && echo "STOP: lodestar-pilot still runs" || echo none   # none
```

**`none` is required before anything else is cleaned up.** If the check prints `STOP: lodestar-pilot still runs`, a process survived `SIGKILL`:
- stop there and report it;
- leave the flag and the backstop timer in place, so the bench loop resumes only at the timer, or when the runner says.

After `none`:

```sh
find /tmp /var/tmp /dev/shm -xdev -user lodestar-pilot -delete   # same file system only, that user's files only
rm -rf "${BASE:?}/work" "${BASE:?}/work2" "${BASE:?}/work3"   # data, backups, logs, password copy, overlap file
rm -f "${BASE:?}/report/"*.err
git -C "$REPO" worktree remove --force "${BASE:?}/src"
docker ps --filter name=bitmagnet-restore --format '{{.Status}}'   # still Up …
systemctl stop pilot-resume.timer                    # the backstop isn't needed now
rm -f /etc/lodestar-bench/paused
date -u +%FT%TZ > "$BASE/report/resumed"
```

**Within 6 minutes,** check that the loop is back:

```sh
docker ps -q --filter ancestor=lodestar-bench-runner        # one id
journalctl -u lodestar-bench-loop --since -10min | grep -c "starting a runner"   # ≥ 1
```

**Keep these:**
- `$BASE/bin/lodestar`, the image and `lodestar-pilot`, for the 10M stage;
- `$BASE/report`: the aggregates, the times and the checker's JSON. The checker's JSON stays on testerbox.

The work folders are gone, and with them every name, hash and log.

## Report template

**Send this to the runner, filled in:** numbers only, every time in UTC.

**Attach:** `arm1.json`, plus `arm2.json` or `arm2-inspect.json`. They're aggregates, scrubbed by the driver. Check that `withheld` is 0 before sending; if it isn't, say so and don't send that file.

```text
G-import-1M report, testerbox
Started / paused / resumed (UTC):     …Z / …Z / …Z
Commit / image id / binary sha256:    <40 hex> / sha256:<64 hex> / <64 hex>
Build:                                <min> (start …Z, end …Z)
Machine:                              <nproc> cores, <CPU model>, <RAM GiB>; SATA SSD (436 MB/s write, 540 MB/s read); Ubuntu 26.04, Docker CE
Checker before / after:               pass / pass; torrents <n> / <n>; torrent_files <n> / <n>; samples same|CHANGED
Source restore space (pg-bytes):      <bytes>
Arm 1 (Bitmagnet B):                  exit <n>; withheld <n>; stopped: <none|the stopped line>
  read / overshoot:                   <n> / <n>
  write: leg 1 / leg 2 / gap:         <s> / <s> / <s>
  drain (launch → searchable):        <s>; peak RSS <MB> (anon <MB>); to 40 s after <MB>
  end to end:                         <s>, <n>/s (line 2,000/s)
  all in:                             <B>/torrent (≈ 2,300)
  removal check:                      as expected | <which key differs>
Arm 2 (input #2):                     inspect exit <n>, label <label|none>, rows <n> (counted yes|no); run | skipped (why) | out of scope
Stops or findings:                    <none | what, in counts and times only>
```

**The disk is a SATA SSD, not NVMe.** That frames every figure in this run:
- the §3 search targets assume NVMe and 4 cores;
- smoke ran on a virtio disk.

The results tables carry the disk next to every number.

## Rehearsal (not a measurement)

The driver was run end to end in a cloud sandbox, on main 993b5087, before this sheet went to testerbox. It was a check that the procedure works:
- as `lodestar-pilot` through `setpriv`;
- under `unshare --net --mount`;
- on synthetic sources from `../smoke/`: a 100k Bitmagnet database through its socket, and the same 100k as a Magnetico file;
- with `--limit 90000 --pause-at 30000`.

**What it showed:**
- **Both arms exited 0, with `withheld` 0.**
- **The pause and resume worked.** The SIGINT paused leg 1 at 48,000 records with Bitmagnet and at 72,500 with Magnetico, against a 30,000 trigger. Records keep arriving while `import status` waits on the importer's lock and the batch finishes, more so with Magnetico, which reads faster. At 1M, a 400,000 trigger leaves ample room before the limit, and leg 1 stopping short of it is checked. The resume read the rest to exactly 90,000.
- **The removal check passed:** none of job 1's records were left, and 50 of 50 of job 2's were found.
- **`--inspect-only` reported a file the user can't read as `source_unavailable`,** and the source's SHA-256 didn't change.
- **Why the removal check samples only rows search shows:** main's default packs hid rows made from the smoke generator's synthetic names (`flags::HIDDEN`), 36,997 of 90,000 with Bitmagnet and 30,199 of 90,000 with Magnetico. Search leaves hidden rows out. R2 then showed that Adult rows are left out too (see Results), so the sample is now calibrated against the live server.

The sandbox's numbers aren't reported, because its disk and data aren't testerbox's.

## Results (R2, 2026-12-16)

**Where:** testerbox, as the sheet at main `c0e13a60` ran it.
- **Machine:** 4 cores (Intel Core i5-7400), 15 GiB of RAM, Ubuntu 26.04.1, kernel 7.0.0-48, Docker CE, SQLite 3.46.1.
- **Disk:** a SATA SSD writing 436 MB/s with fsync and reading 540 MB/s cold. **Every figure below is on this disk, not NVMe,** with the client on the same 4 cores.
- **Build:** the image built in 11 min 7 s (`lodestar 0.5.0`).

**What it was given:** Bitmagnet input B, the first 1,000,000 torrents by the importer's own `--limit`, through the socket.

**How the run went:** the run started (bench loop paused) at 06:44:50Z, arm 1 ran from 06:56:31Z to 07:09:32Z, and clean-up began at 07:10:21Z. There were no stops, and the checker found the source unchanged before and after.

**Files:**
- `results/r2-arm1.json`: the driver's aggregates, verbatim (`withheld` 0) except free space, which is given in whole GiB (`edited` says so);
- `results/r2-arm2-inspect.json`: input #2's inspect;
- `results/r2-run.json`: the identity, the step times and the checker's counts.

MB here is 10⁶ bytes, as in smoke.

### Against the budgets

| Budget (source) | Line | R2 at 1M | |
|---|---|---|---|
| Import speed, end to end (IMP-4b, §0.6) | ≥ 2,000/s | **2,785.3/s** (359.0 s) | meets |
| Size all in (owner §1.6) | ≈ 2,300 B/torrent | **895.7 B** | meets, but see "The data" |
| SQLite file / torrent index / file index (arch. §3, the RX-1 re-split) | ≤ 976 / 560 / 800 B | 379.1 / 407.8 / 84.9 B | meets |
| Canonical store + torrent index (arch. §3) | ≤ 1.5 KB (976 + 560 B) | 786.9 B | meets |
| Keyword search p95 (owner §1.6: 10M, NVMe) | < 30 ms | 5.2 ms with 1 client, 13.5 ms with 4 | under the line at 1M on SATA |
| Filter-only browse p95 | < 50 ms | 3.6 / 11.3 ms | under the line at 1M on SATA |
| File-level query p95 | < 150 ms | 15.5 / 33.2 ms; first cold file search 98.0 ms | under the line at 1M on SATA |
| Steady RSS (owner §1.6) | < 1 GB at 10M | 620 MB idle after the drain (608 MB child, 141 MB anonymous) | not a 10M figure: a watch item |
| Insights share of the UI's period (G-m5a) | ≤ 1 % | 0.008 % | meets |
| Search p95 with Insights at 30× the UI's rate | ≤ +5 % | 25.0 → 25.0 ms (+0.0 %) | meets |
| Removal by job provenance (§0.6) | exact, no collateral | exact by every store-level check; the search sample missed (46 of 50) | a harness gap, diagnosed below; the call is the runner's |
| Relevance fixture (regression only) | NDCG@10 ≥ 0.9176 | 0.9186 (see "Relevance") | passes |

**Not measured:**
- typeahead, facets, regex, and new torrent → searchable. Smoke didn't measure them either, and an offline import has no live ingest.
- **Source copies:** none was made. The importer reads PostgreSQL through its socket, so the source's only footprint is its restore space (below).
- **No blue/green rebuild:** that's G-rebuild-10M's job.
- **Insights' ingest overhead** (owner §1.6, at most 2 %): an offline import has no live ingest.

### Import speed

| | R2 |
|---|---|
| Read / overshoot | 1,000,000 / 0 |
| Leg 1 (SIGINT at 96.219 s, 403,000 read; paused at 409,000) | 96.384 s |
| Leg 2 (`resume --limit 591000`) | 88.445 s |
| Gap between legs | 0.0 s |
| **Write** | **184.829 s, 5,410.4/s** |
| Launch to `/healthz` | 0.412 s |
| **Drain** (launch to searchable = stored, lag 0) | **174.203 s, 5,734.6/s** |
| **End to end** | **359.032 s, 2,785.3/s** |

- **The write is about where smoke projected it:** 5,700/s from 100k. It's below the sandbox's 7,863/s after X-import-rate-1m, on a slower disk.
- **The drain is also below the sandbox's speed,** at about three quarters of its 7,597/s (X-import-rate-1m), on the same 4 cores and the slower disk.
- **Each phase alone runs at more than twice the line,** so the end-to-end margin (1.39×) comes from adding the two.
- **The test VM's earlier 990/s** (X-import-rate-1m) predates that slice's fixes.

### The data

| What the first 1M held | Count |
|---|---|
| Read | 1,000,000 |
| Stored (new) | 998,980 |
| Quarantined / unverified candidates / refused at the floor | 771 / 246 / 3 |
| **No file list in Bitmagnet** (`no_info`, one per torrent; leg 1 + leg 2) | **851,101 (85.1 %)** |
| Stored marked partial (`FILES_PARTIAL`), the 851,101 with no file list included | 857,983 |
| `over_threshold` (Bitmagnet kept no full list) | 7,177 |
| Other findings: `missing_name`, `size_mismatch`, `file_malformed`, `files_incomplete` | 246, 221, 156, 51 |
| Files dropped | 156 |
| Invalid | 0 |

- **85 % of these torrents have no file list,** because Bitmagnet stored `files_status` `no_info` for them.
- **That's why the size is low.** `torrent_files` is 52 MB (52 B a torrent) and the file index 84.9 B a torrent, against smoke's 262 B and 211 B at 10.5 files a torrent.
- **So the 895.7 B all-in figure is this source's, not a general one.** A source with full file lists, like Magnetico's or smoke's, costs more: smoke measured 1,141 B at 100k. It is still well under 2,300 B.
- Stored + quarantined + candidates + refused = 998,980 + 771 + 246 + 3 = 1,000,000.

### Size

| Bytes per torrent (998,980 stored) | R2 | Smoke 100k | Budget |
|---|---|---|---|
| SQLite tables | 299.9 | 543 | |
| SQLite indexes | 34.4 | 36 | |
| Provenance | 44.6 | 44 | |
| **SQLite file** | **379.1** | 623 | ≤ 976 |
| **Torrent index** (live segments) | **407.8** | 306¹ | ≤ 560 |
| **File index** (live segments) | **84.9** | 211¹ | ≤ 800 |
| Hot columns | 24.0 | 0 | |
| **All in** (data folder) | **895.7** | 1,141 | ≈ 2,300 |

¹ Smoke's index figures are its old on-disk measure (smoke README, footnote 1). R2's live and on-disk figures are equal: no stale segments and no other versions.

- **The torrent index is the largest part,** at 407.8 B against its 560 B budget (arch. §3, the RX-1 re-split): 73 % of it, while the file index uses 11 % of its budget. Real names are longer and more varied than smoke's, so this is the part to watch at 10M.
- **Hot columns now hold data** (24 B a torrent, 24.0 MB), where smoke had none: Bitmagnet carries swarm counts.

| Other sizes | R2 |
|---|---|
| Data folder after import (before the drain) / after the drain | 380.5 MB / 896.6 MB |
| Backup before the stage (empty store) | 1.80 MB, 0.044 s |
| **Backup after import** | **373.6 MB, 2.289 s** |
| **Restore to searchable** (copy 0.107 s, reindex, start, drain) | **172.793 s**; peak RSS 528 MB (total 539 MB, anonymous 258 MB) |
| Have-filter | 2.50 MB (capacity 1,997,960; 998,947 entries) |
| **Source restore space** (`pg_database_size`, whole database) | **36.7 GB for 12,403,806 torrents (2,961 B a torrent)** |

### Filters and the review queue

The default config and packs applied, with no rules of the run's own.

| `filter_hits` by action | Count |
|---|---|
| Demote | 57,913 |
| Hide | 23,500 |
| Quarantine | 771 |
| Flag | 50 |
| Drop | 3 |
| **Total** | **82,237** |

- **Hidden rows are 23,500, or 2.35 % of stored.** The smoke generator's synthetic names got a third to two fifths hidden in the rehearsals (30,199 and 36,997 of 90,000), so real names trip the default packs far less.
- **The review queue holds 771,** all on one page.

### Start, memory and search

RSS is the `serve --child` process unless it says "total" (supervisor plus child), as in smoke.

| | R2 |
|---|---|
| Cold start to `/healthz` (page cache dropped) | 0.948 s |
| First cold file search, then the same again | 98.0 ms (50 hits), 16.3 ms |
| RSS, empty store, idle | 58 MB |
| **RSS peak during the drain** (to searchable, and to 40 s after) | **702 MB total, 690 MB child, 236 MB anonymous** (the same peak both ways) |
| RSS 15 s idle after the drain | 608 MB (total 620 MB, anonymous 141 MB) |
| RSS after a cold restart | 353 MB (anonymous 82 MB) |
| **Peak RSS under query load, total** | **866 MB with 1 client, 888 MB with 4**, 643 MB with Insights |

| Search, p95 (p50) | 1 client | 4 clients | Target (owner §1.6, 10M, NVMe) |
|---|---|---|---|
| Keyword | 5.2 ms (3.6) | 13.5 ms (7.8) | < 30 ms |
| Common token | 5.9 ms (3.6) | 11.9 ms (6.8) | |
| Rare token | 5.0 ms (1.6) | 10.8 ms (5.7) | |
| Field / browse | 3.6 ms (3.3) | 11.3 ms (6.3) | < 50 ms |
| File clause | 15.5 ms (9.8) | 33.2 ms (18.5) | < 150 ms |
| All | 12.7 ms, 179.2 q/s | 25.0 ms, 358.6 q/s | |

- **The memory to watch is file-backed.** About 467 MB of the 608 MB idle child is file pages: SQLite's map, capped at 256 MiB, and the index segments. The segments are the part that grows with the index.
- **Idle stays higher than the sandbox's:** 608 MB 15 s after the drain, against 339 MB 40 s after `complete` at 1M in X-import-drain-memory. Measure idle RSS longer after the drain at 10M.
- **The drain peak matches the sandbox's 1M** (688 MB in X-import-drain-memory). Its anonymous part (236 MB) is flat with size there.
- **Query load is the higher peak,** 888 MB total at 1M. The owner's line is steady-state RSS under 1 GB at 10M, not a peak, but this is the 10M stage's first check.
- **Four clients share the 4 cores with the server,** so those latencies measure contention, as in smoke.

### Insights overhead

| | R2 | Budget |
|---|---|---|
| One round (overview + Fetch page), idle | 2.3 ms mean, 8.7 ms max | < 50 ms per query |
| Share of the UI's 30 s period | 0.008 % | ≤ 1 % |
| A round under four-client load | 14.8 ms | |
| Four-client p95 with a round every second (30× the UI) | 25.0 → 25.0 ms (keyword 13.5 → 13.4, file 33.2 → 33.3) | +≤ 5 % |

### Removal by job

| | R2 |
|---|---|
| Job 2 (`overlap.py`: 500 of job 1's hashes, 500 new) | 1,000 read: 500 new, 500 merged, in 0.275 s |
| `import remove 1` | 74.936 s: 998,480 deleted (≈ 13,300/s), 500 kept (shared), 246 candidates deleted |
| Stored = searchable after, against expected | 1,000 = 1,000 = 1,000, reindexed in 41.0 s |
| Job 1's own records left in the store / membership rows left | 0 / 0 |
| Job 2's records missing from the store / its membership and quality rows | 0 / 1,000 and 1,000 |
| Job 1's sample found by `hash:` after (expected 0) | 0 of 50 |
| **Job 2's sample found by `hash:` after (expected 50)** | **46 of 50: diagnosed as the harness (runner accepted); confirm at the next stage with `not_shown_before`** |

**The 46 of 50 is diagnosed as the harness's (runner accepted), and the fix is in this PR** (`docs/decisions/2026-12-16-G-import-1M-r2.md`).
- **What happened:**
  - The sample left out rows flagged `HIDDEN`.
  - But default search also leaves out Adult rows while "Show adult content" is off (§20.9). `hash:` is no exception (`crates/api/src/search.rs`, "Adult is left out whatever the query asks").
  - Job 2's 25 shared rows keep job 1's real records, so some are Adult-class. The made-up names never were, in three rehearsals.
- **A repro on main:** an Adult studio name, stored and searchable with flags `IMPORTED` only, returns nothing for its own `hash:`.
- **Removal itself was exact,** by every store-level check, which covers every row.
- **The fix:** the driver now samples only rows a `hash:` search shows before the removal, so any default visibility rule is excluded by observation. It reports what it skipped (`not_shown_before`).
- **The same gap weakened job 1's "0 of 50":** an Adult row there proved nothing either way. The store-level 0 covers it.

### Input #2 (arm 2)

`import inspect` exited 3 with `source_unavailable` (0.007 s), so arm 2 was out of scope, as the sheet says.
- **Likely cause:** `lodestar-pilot` can't read the original file. That's a guess from the label: the message wasn't reported, by design.
- **For 10M:** decide how a non-root user reads it before that stage. For example, the runner could approve a read-only copy that the user may read. The sheet doesn't change permissions on an original.

### Relevance

`relevance --gate` passes at the pilot's code (main `c0e13a60` plus this PR's harness change, which touches no Rust): **NDCG@10 0.9186**, MRR 0.9247 and recall@50 0.9278, against the floor of 0.9176. That equals `bench/relevance/baseline.txt` and smoke's figure.
- **Where it ran:** in the cloud sandbox. Main's CI runs for `c0e13a60` were cancelled by later merges.
- **It's a regression check only.** The fixture builds its own synthetic corpus, so it says nothing about ranking on this data (§0.6).

### For the 10M stage

- **Memory:** query load peaked at 888 MB total at 1M. Measure idle, drain and load RSS at 10M against the 1 GB budget, and split them into anonymous and file-backed.
- **The torrent index:** 407.8 B a torrent, 73 % of its 560 B budget, with real names. It's the part of the size most likely to grow.
- **The file-list mix:** 85 % of this slice had no file list. The size figure depends on it, so report the mix at every stage.
- **Input #2:** settle how the pilot user may read it.
- **The removal check:** the calibrated sample is in place.

**The pass or fail call on §0.6 and §1.6 is the runner's,** and any miss goes to the owner.

## Files

- **`pilot.py`:** the driver.
  - It uses `../smoke/smoke.py`'s helpers: sizes, drain, query load, Insights and membership.
  - It adds the unprivileged runner and the reads `lodestar-pilot` runs (`--as-user`), the namespace checks, the two write legs, the RSS sampler and the scrub.
- **`results/`:** R2's aggregates (`r2-arm1.json`, `r2-arm2-inspect.json`) and run record (`r2-run.json`).
- **`overlap.py`:** the removal check's second source, built on `../smoke/gen_magnetico.py`'s vocabulary.
- **`test_pilot.py`:** the tests. They cover:
  - the scrub and the summaries;
  - the user check;
  - the write legs, with a fake process: the pause, the resume's limit, the overshoot, and each stop;
  - the stop path's clean-up;
  - the removal check's calibrated sample (`ShownSample`);
  - how processes start: the `setpriv` prefix, no stdin, a session of their own;
  - the `--until` deadline, the free-space stop and the process scan clean-up uses;
  - an `--as-user` read through a real child process;
  - the reads `lodestar-pilot` runs;
  - the files root creates;
  - the namespace check;
  - the overlap file.

  Run them from this folder with `python3 -m unittest test_pilot`. CI doesn't run them yet: `ci.yml` runs only `../smoke/`'s tests.
