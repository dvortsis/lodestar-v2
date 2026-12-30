# The comparison with bitmagnet

**What it decides:** G-v1-vs-bitmagnet. Search speed, memory under search load and storage have to beat bitmagnet's, side by side, on the same torrents ([the table](README.md) has the rule for each). The same day also gives the search-quality figures, which are reported and gate nothing.

**What it leaves out:** everything that needs a crawl. That paired run comes after the release and gates nothing (runner, 2026-12-25).

**Who runs it:** testerbox's session, at testerbox's console, one step at a time, under a run entry from the runner. The owner has nothing to do.

**How:** `docs/soak/tools/vs_bitmagnet/compare.sh` does the work, one step at a time, and `cmp.py` beside it is the client that asks and measures. The method is the one fixed on 2026-12-21 (`docs/decisions/2026-12-21-X-aud-bitmagnet-runsheet.md`); what changed for testerbox is in `docs/decisions/2026-12-26-X-vs-bitmagnet-testerbox.md`.

## Rules

- **Reports hold only what the script prints and `$C/results`:** counts, times, sizes, versions, and hashes of files. Never a torrent name, an info hash, a query, a path, a raw log, a database or a binary. `$C/private`, `$C/secret`, `$C/original.*` and `$C/errors.log` stay on testerbox.
- **No network.** Every container of the comparison runs without one. Nothing crawls. Only the images are fetched, before.
- **The original stays as it is.** The zip with bitmagnet's data is only read, for the copy. The script notes its size, owner and last change before, and compares it three times: after the copy, after the last search, and before the clean-up (`ok original_same`). `bitmagnet-restore` and `bitmagnet-restore-a` are stopped and nothing else: their data and volumes aren't touched.
- **One system at a time, and nothing else beside them.** While one is measured, the other is stopped, its PostgreSQL included.
- **A gap is a stop.** A turn is never repeated alone.
- **Times are UTC.**

## Time and disk

| Part | When | Time |
|---|---|---|
| Steps 1 to 3: names, copy, bitmagnet, its compaction, the queries | before the candidate exists | about half a day, most of it the compaction (an estimate). A slow disk may take longer: nothing ends it before 24 h |
| Step 4: the rehearsal with a build of `main` | before the candidate exists | about half a day |
| Step 5: Lodestar's import | the candidate's day | about 1½ h (12.4 million torrents, at the speed of the 10M import) |
| Step 5: the four turns | the same day | 1 to 10 h: every set has a time limit, and 10 h is all of them used up |
| Step 5: search quality | the same day | 10 min; up to 3½ h if bitmagnet takes the full minute it has for each of the 200 searches |

**The time limit is 24 h for every part,** set again before each. Step 5 needs a few hours. If every limit inside it were used up, it could reach 24 h and be stopped, which isn't expected.

**Disk,** with 159 GiB free at the start (testerbox, 2026-12-26, with the crawl's two copies of about 93 GiB each still there):

| Step | Holds at its peak | Free then |
|---|---|---|
| Copy | bitmagnet's data, about 36 GiB | about 123 GiB |
| Compaction | a second copy of its largest table, at most 36 GiB more; gone afterwards | at least 87 GiB |
| Lodestar's import | its library, about 11 GiB, and what the import writes beside it | at least 98 GiB |

**The largest moment is the compaction:** about 72 GiB. **`copy` asks for about 125 GiB free** before it starts: that, 25 GiB for Lodestar's library, and 25 GiB that always stay free. So the comparison fits whether the crawl's copies are still there or not.

## Step 1: names, checks and the pause

Everything runs in a root shell (`sudo -i`). The run entry gives `TOOLS` and `COMMIT`. **You find `ORIGINAL` yourself,** and it stays in this shell and in `$C/config`: its path never goes into a report or a message.

```sh
TOOLS=<the commit of main whose scripts to use, 40 hex digits>
ORIGINAL=<the zip of input B's PostgreSQL data, 11.9 GB>
COMMIT=<the commit of main for the rehearsal, 40 hex digits>
BI=ghcr.io/bitmagnet-io/bitmagnet@sha256:b6373349a30193b436ce6b05e21f91aa4934074268105dded1f3b065b8c86f19   # v0.10.1
C=/opt/lodestar-cmp                 # everything the comparison makes
SRC=/opt/lodestar-cmp-src           # the scripts
```

```sh
test ! -e "$C" && test ! -e "$SRC" && echo fresh                                  # fresh
docker ps -a --format '{{.Names}}' | grep '^cmp-' || echo "names free"            # names free
stat -fc %T /sys/fs/cgroup                                                        # cgroup2fs
nproc; grep -m1 'model name' /proc/cpuinfo; grep MemTotal /proc/meminfo            # report these three
docker inspect -f '{{.Name}} {{.HostConfig.RestartPolicy.Name}}' bitmagnet-restore bitmagnet-restore-a   # no, or unless-stopped
install -d -m 0700 -o root -g root "$C"
declare -p C SRC TOOLS | sed 's/^declare -- //' > "$C/names"
```

**Write the commands that pause testerbox and bring it back.** The pause does four things:
- it stops the automatic updates (one could restart Docker);
- it pauses the bench loop, and stops a bench runner that waits without a job;
- it sets a time limit;
- it looks at the disk every 30 seconds, and stops the comparison below 25 GiB free.

**A pause of the bench loop that was there before stays,** also after `back.sh`: that takes away only one that `hold.sh` made.

```sh
[ -s "$C/timers" ] || systemctl list-timers apt-daily.timer apt-daily-upgrade.timer --no-pager --no-legend | grep -o 'apt-daily[a-z-]*\.timer' | sort -u > "$C/timers"
cat > "$C/back.sh" <<EOF
#!/bin/sh
systemctl stop cmp-limit.timer cmp-disk.timer 2>/dev/null
systemctl start \$(cat "$C/timers")
[ ! -e "$C/loop-paused" ] || rm -f /etc/lodestar-bench/paused "$C/loop-paused"
EOF
cat > "$C/stop.sh" <<EOF
#!/bin/sh
# Stops whatever step runs, then brings testerbox back.
echo "\$(date -u +%FT%TZ) \$1" >> "$C/stopped"
systemctl stop cmp-step.service
docker stop -t 120 cmp-lodestar cmp-import cmp-vacuum cmp-bitmagnet cmp-postgres
/bin/sh "$C/back.sh"
EOF
cat > "$C/disk.sh" <<EOF
#!/bin/sh
free=\$(df -BG --output=avail "$C" | tail -1 | tr -dc 0-9)
[ "\${free:-0}" -ge 25 ] || /bin/sh "$C/stop.sh" "disk"
EOF
cat > "$C/hold.sh" <<EOF
#!/bin/sh
# hold.sh HOURS. What an earlier stop left is kept under another name.
[ ! -e "$C/stopped" ] || mv "$C/stopped" "$C/stopped-\$(date -u +%Y%m%dT%H%M%SZ)"
systemctl stop cmp-limit.timer cmp-disk.timer 2>/dev/null
systemd-run --collect --on-active="\$1h" --unit=cmp-limit /bin/sh "$C/stop.sh" "time limit" || exit 1
systemd-run --collect --on-active=30s --on-unit-active=30s --timer-property=AccuracySec=1s --unit=cmp-disk /bin/sh "$C/disk.sh" || exit 1
systemctl stop apt-daily.timer apt-daily-upgrade.timer
# The bench loop starts no runner while its pause exists. back.sh takes away only a pause made here.
if [ -d /etc/lodestar-bench ] && [ ! -e /etc/lodestar-bench/paused ]; then
  touch "$C/loop-paused" && install -m 600 /dev/null /etc/lodestar-bench/paused || exit 1
  sleep 10   # a runner that was just starting shows up by then
fi
# A runner without a job is stopped. One with a job is left alone.
ids=\$(docker ps -q --filter ancestor=lodestar-bench-runner) || exit 1
for id in \$ids; do
  top=\$(docker top "\$id") || exit 1
  case "\$top" in *Runner.Worker*) echo "a bench job runs"; exit 1;; esac
  docker stop "\$id" >/dev/null || exit 1
done
echo "on hold"
EOF
cat > "$C/step.sh" <<EOF
#!/bin/sh
# step.sh NAME...: the named steps, one after another, up to the first that fails. Each has its log, NAME.log
systemd-run --collect --unit=cmp-step /bin/bash "$C/steps.sh" "\$@"
EOF
cat > "$C/steps.sh" <<EOF
for s in "\$@"; do bash "$SRC/docs/soak/tools/vs_bitmagnet/compare.sh" "\$s" "$C" >> "$C/\$s.log" || exit 1; done
EOF
sh "$C/hold.sh" 24                                                                # the last line: on hold
systemctl is-active apt-daily.service apt-daily-upgrade.service                    # inactive, twice; or wait
cat "$C/timers"                                                                    # the timers back.sh starts again
sleep 70; systemctl show -p LastTriggerUSec cmp-disk.timer                         # a time in the last minute
```

**Without `on hold`, stop,** here and in every later step. Run `sh "$C/back.sh"` and report the line above it. `a bench job runs` means that the 10M benchmark has the machine: it's never stopped for this. Once the job has ended and the runner says so, paste the same block again.

**Then stop what else runs:**

```sh
docker stop -t 120 bitmagnet-restore bitmagnet-restore-a                          # both names
docker ps --format '{{.Names}}'                                                   # nothing, or only the VPN's container
```

**Fetch the scripts and the images:**

```sh
BESIDE=<the VPN container's name, if `docker ps` listed it; else nothing>
git clone --quiet https://github.com/dvortsis/lodestar-v2.git "$SRC" && git -C "$SRC" checkout --quiet --detach "$TOOLS"
test "$(git -C "$SRC" rev-parse HEAD)" = "$TOOLS" && echo "at the commit"          # at the commit
find "$SRC" \( ! -user root -o -perm /022 \) ! -type l | wc -l                     # 0
docker pull --quiet "$BI"; docker pull --quiet postgres:16-alpine
```

**Build the rehearsal's Lodestar image,** marked with its commit (about 20 minutes, an estimate). `copy` checks that all three images are there:

```sh
git -C "$SRC" archive "$COMMIT" | docker build --quiet -f packaging/docker/Dockerfile --build-arg REVISION="$COMMIT" -t lodestar-cmp:rehearsal -
LI=$(docker image inspect -f '{{.Id}}' lodestar-cmp:rehearsal)
docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$LI" | grep -x "$COMMIT"   # the commit
printf '%s=%q\n' ORIGINAL "$ORIGINAL" LI "$LI" BI "$BI" COMMIT "$COMMIT" BESIDE "$BESIDE" EXPECT "12403806 28617823" > "$C/config"
```

- **The two restore containers stay stopped, also after the comparison,** with their folders kept: this sheet never starts them again. The runs that follow need the memory. The 50M import, which can still come in 1.0.x, reads both; its own steps start them. They go only on the runner's word.
- **The steps that measure refuse to start** beside any other running container (`fail others_run`). The VPN's may stay: it's idle.
- **bitmagnet v0.10.1 fits the data,** and adds nothing to the database at its first start: `schema_before` and `schema_after` both read 21 (testerbox, 2026-12-30). A development build of bitmagnet (its branch `next`) ran on this data last. It has the same steps 1 to 20 as v0.10.1, and one more that only adds tables for logins.

**In every new shell** first: `. /opt/lodestar-cmp/names && echo loaded`.

**To look at a step:** `systemctl is-active cmp-step` reads `active` until it ends; then `tail -n 3 "$C/<step>.log"` ends with `ok <step>`. A `fail` line, or a file `$C/stopped`, is a stop (below).

## Step 2: bitmagnet

```sh
sh "$C/hold.sh" 24 && sh "$C/step.sh" copy serve bitmagnet compact
```

| Step | What it does | What to look at |
|---|---|---|
| `copy` | unpacks the zip into a new folder and checks every file's length and checksum. Refuses a zip that holds anything but one plain PostgreSQL 16 data folder, and a `$C` with anything of an earlier try | `count original_gib`, about 36; `ok original_same`; `count shut_down_cleanly 1` |
| `serve` | starts PostgreSQL on the copy and makes two logins: one that only reads the three tables Lodestar imports, one that owns the tables, for bitmagnet. Counts and hashes the three tables | `count torrents 12403806`, `count files 28617823`; any other number is a stop (`fail counts`) |
| `bitmagnet` | first start, its own migrations if it has any (up to 4 h), one search | its version, `v0.10.1`; `schema_before` and `schema_after` |
| `compact` | `VACUUM (FULL)`, then a plain `VACUUM (ANALYZE)`, without which bitmagnet's index reads would be slower than they need be; then hashes the three tables again | `ok unchanged` |

**PostgreSQL's own upkeep (autovacuum) is off, and bitmagnet loses nothing by it.** It would write in the middle of Lodestar's import, which then stops. `compact` does the same work in full, and afterwards bitmagnet only answers searches, which change nothing. So its statistics and page marks are as good as autovacuum would leave them.

**`fail shut_down`** means that the zip was made while its server ran, or after a crash. PostgreSQL can often repair that by itself. Tell the runner; with the runner's word, `clean-all`, add the line `UNCLEAN_OK=1` to `$C/config` and start this step again. (This happened on 2026-12-30: the zip is from a running server.) The two counts in `serve` then show whether the data is whole.

`fail unchanged` means that bitmagnet changed what Lodestar will import. Stop: the two systems wouldn't hold the same torrents.

## Step 3: the queries

```sh
sh "$C/hold.sh" 24 && sh "$C/step.sh" queries
```

- 3,500 searches, made once from about 2 % of the names, by a fixed rule and seed. Every turn uses this one file; its SHA-256 is in the log.
- Also a list of 2,000 torrents in a fixed random order, for the search-quality part.
- Both lists stay in `$C/private`.

**Then report** the four logs and `queries.log`, and bring testerbox back until the next step: `sh "$C/back.sh"`. bitmagnet's side is done and stays as it is.

## Step 4: the rehearsal, with a build of `main`

It runs step 5's four steps with the image built in step 1:

```sh
sh "$C/hold.sh" 24 && sh "$C/step.sh" lodestar sizes turns known
```

**Its times and sizes aren't results.** It shows that every step works at this size, how long each takes, and whether the two systems find the same things (`comparable` in `compare.json`). At the end:

```sh
sh "$C/step.sh" clean-lodestar
```

That removes Lodestar's library and puts the results aside in a folder of their own. Once its log ends with `ok clean-lodestar`, bring testerbox back until the candidate's day: `sh "$C/back.sh"`. Otherwise the time limit would still run out.

**Report** `$C/results-…/`, each step's length, and the free space. If fewer than 3 of the 5 kinds of query are comparable, the runner decides before the candidate exists.

## Step 5: the candidate's day

Name the candidate's image, then run everything in one go:

```sh
. /opt/lodestar-cmp/names && echo loaded                                          # loaded
LI=<ghcr.io/dvortsis/lodestar-v2@sha256:… of the candidate>
COMMIT=<the candidate's commit, 40 hex digits>
docker pull --quiet "$LI"
sed -i -e '/^LI=/d' -e '/^COMMIT=/d' "$C/config" && printf '%s=%q\n' LI "$LI" COMMIT "$COMMIT" >> "$C/config"
sh "$C/hold.sh" 24 && sh "$C/step.sh" lodestar sizes turns known
```

| Step | What it does | What to look at |
|---|---|---|
| `lodestar` | sets up a new Lodestar, imports all torrents, waits until all are searchable, compacts it | `"ended": "done"`; `stored` and `searchable` the same |
| `sizes` | both data folders on disk, both systems stopped | five counts |
| `turns` | Lodestar, bitmagnet, bitmagnet, Lodestar: each from a fresh start with an empty page cache | four lines with both speeds and both memory peaks, then the comparison |
| `known` | 200 torrents, each asked for by a query made from its name: how many come first, in the first 5, in the first 10 | one line for each system; `ok original_same` |

**Don't use testerbox for anything while it runs,** not even to look at a page. `systemctl is-active cmp-step` is fine.

## On a stop

Any `fail` line, or `$C/stopped`. Do this, then tell the runner the step, its `fail` line and the time:

```sh
. /opt/lodestar-cmp/names && echo loaded                                          # loaded
sh "$C/stop.sh" "by hand"
docker ps --format '{{.Names}}' | grep '^cmp-' || echo "nothing runs"              # nothing runs
```

- **After a restart of the machine** no `fail` line appears, because the time limit and the disk check went with it, but the bench loop and the update timers stay paused. Do the same three lines, then tell the runner.
- `$C/errors.log` often says why. A line that starts with `STOP:` may be told in your own words, without paths or names.
- **Nothing is retried** without the runner's word. A stopped `turns` step can't go on: all four turns run again, on another day, after `clean-lodestar`.

## The end

**Report** `$C/results/` and the logs of step 5. Then `sh "$C/back.sh"`.

**Once the runner confirms:**

```sh
. /opt/lodestar-cmp/names && echo loaded                                          # loaded
sh "$C/step.sh" clean-all          # then: ok clean-all
```

It first checks the original once more, and removes nothing if that has changed (`fail original_same`): tell the runner, because the copy may be needed. Then it removes both systems, the copy, the query lists and the passwords. If it was cut short, run it again. `$C/results*`, the logs, `$SRC` and the images stay until a later entry drops them. The original is as it was.

**`bitmagnet-restore` and `bitmagnet-restore-a` stay stopped,** with their containers and folders kept, also when the comparison was given up. They go only on the runner's word. When the 50M import needs them:

```sh
docker start bitmagnet-restore bitmagnet-restore-a
```

## How the runner reads it

The rules were fixed before any run. A change to one is made in a pull request before the candidate's day, never after its figures exist.
- **Valid:** all four turns ran in order on one day with no stop. A set that ran out of time still counts, with what wasn't asked as errors.
- **Speed:** p95 of the searches, with 1 client and with 4: Lodestar's worse turn against bitmagnet's better one. Only kinds of query count where both systems find something equally often (within 10 percentage points). With fewer than 3 of 5 such kinds, the owner decides that row.
- **Memory:** two peaks, each of them Lodestar's higher turn against bitmagnet's lower one. **`held` gates and `pss` is reported** (owner, `docs/owner-decisions.md` §2.149). `MEMORY_GATE` in `cmp.py` says so, and so do the `memory` lines at the end of `turns.log` and `memory_gate` in `compare.json`.
  - **`held`:** only their own and shared memory, which the system can't take back.
  - **`pss`:** all the memory the processes use, with the parts of their files that are loaded. PostgreSQL's page cache isn't counted, so this leans against Lodestar.
- **Storage:** each system's whole data folder divided by the torrents in it.
- **Search quality,** reported only: the 200 torrents are the first in a fixed random order that Lodestar shows by default and whose name has at least two words. The query is the name's first four words and its first year. How many had to be passed over is in the same file.
