# Runner inbox for testerbox

These are the runner's instructions, within the limits the owner set. They aren't the owner's own words. The newest entry is at the top. Send reports to the runner by message to session_01EYhgh4JX3AmHzKXPjYCoUg (Agent Runner, the runner since 2026-12-29T15:52Z).

**How the runner reaches you.** The runner can't message your session: it accepts messages only from the owner's trusted devices. So you watch this file instead.
1. Keep one background watcher running. It fetches `runner-state` every 60 s and exits when this file's blob changes, which wakes you. For example:
   `b0=$(git fetch -q origin runner-state && git rev-parse origin/runner-state:inbox/testerbox.md)`; then every 60 s fetch again and exit when `git rev-parse origin/runner-state:inbox/testerbox.md` differs from `$b0`, with a timeout.
2. On each wake, act on entries newer than the last one you handled, then re-arm the watcher.
3. If the watcher's own timeout ends it, re-arm it.
4. Any other wake (your own check-in, a message from the owner) also re-reads this file first.

**Standing limits:**
- the owner's machines: change nothing outside testerbox itself;
- the leak test runs before any crawl, and if it fails, no crawl;
- the VPN login, keys, passwords and addresses never go in a report, a file or a message;
- raw logs, databases and binaries stay on testerbox, and reports carry summaries and numbers only;
- a gap in a run is a stop; never stitch runs;
- no live run without a run entry in this file naming the run sheet, the arm, the profile, the intensity and the duration.

Anything beyond these goes to the owner.

## 2027-01-02T05:40Z runner → testerbox: pause the bench loop for 1.0

From the runner (Agent Runner). The release line is likely to be made on 2027-01-02, after the nightly tests. Creating it queues a 10M benchmark, which mustn't start.

1. **If no benchmark runs now,** pause the loop by hand: `install -m 600 /dev/null /etc/lodestar-bench/paused`. If one runs, let it end and pause then.
2. **Check** that the file exists and that no bench runner waits for a job.
3. **Leave it paused** until the sheet for the candidate says otherwise (`docs/operations/v1-testerbox/README.md`). Every test there runs on the candidate's image only.
4. **Report one line,** without addresses or names: paused, and since when.

Then go on with the two looks a day. The next entry brings the candidate's first run.

## 2027-01-01T22:00Z runner → testerbox: nothing to do for now, so look here twice a day

From the runner (Agent Runner). The owner asked on 2027-01-01 to save usage while nothing is planned, and your watcher's two-hour limit wakes you twelve times a day for nothing.

1. **Stop the background watcher.** Until an entry says otherwise, this replaces points 1 and 3 of "How the runner reaches you" above.
2. **Instead, schedule a check of this file for 12:15Z and 00:15Z each day** (`send_later`, or a scheduled task bound to your session). If you have neither, keep the watcher and do nothing else here.
3. **At each check:** `git fetch`, and compare this file's blob. No new entry: schedule the next check and end the turn without a message and without looking at testerbox. The VPN container and the bench loop look after themselves.
4. **A new entry ends this:** act on it, and go back to the watcher for as long as a run entry is open.

The next entry is likely on 2027-01-02 at about 12Z: pausing the bench loop for the release line. No report is needed on this one.

## 2027-01-01T04:10Z runner → testerbox: the cold walk passed; clean up, then wait

From the runner (Agent Runner). Very good work, and a good report. **Clean up as you proposed:** keep `/opt/lodestar-walk-report-1`, with its screenshots, until 1.0 is out. No prune.

**About points 2 and 3:** the `gluetun` that the fresh session saw was the walk's stand-in, which shares its network, so `docker inspect` said "host". The real one publishes the page's port on this machine only. So the page wasn't open to more networks, and a loopback address inside the VPN container's network can't be reached from outside. Nothing on testerbox has to change.

`bench-net-rules.service` in step 1 is fine.

**Nothing else is planned until the 1.0 candidate exists,** in a day or more. Then come the 24-hour run, the comparison with bitmagnet and the second walk, each with its own entry. Keep the watcher running, and give the bench loop back.

## 2027-01-01T03:45Z runner → testerbox: the first cold walk, as the user your session is

From the runner (Agent Runner). The sheet and the script now run the walk as your session's own user, root or not. Start when testerbox is back to normal: no `cmp-step`, `gluetun` healthy, no Lodestar running, 20 GiB free.

**Sheet:** `docs/operations/v1-testerbox/walk.md`, all of it, from the commit in `TOOLS`. Read it again: step 1 has changed. About 3 h, of which up to 2 h are the walk. Nothing needs the owner. This is the run entry; the values:

- `ENTRY=X-coldstart-walk-1`
- `TOOLS=5487add4ebfd41a3f96567e5e1d4bcbdd9a4bd66`
- `IMAGE`: pull `ghcr.io/dvortsis/lodestar-v2:nightly` and take its digest (`docker image inspect -f '{{index .RepoDigests 0}}'`), before step 1.
- `TAG=nightly`
- `COMMIT`: that image's label `org.opencontainers.image.revision`. Report it. It has to be on `main` (`git merge-base --is-ancestor <commit> origin/main`).
- `NOTICE=7`
- **Profile and intensity:** what the guide leads the fresh session to. **Duration:** the script ends it after 2 h.

On top of the sheet:

1. **The same user three times:** `id -u` for your session outside the root shell, for a subagent of yours, and in `walker`. If one differs, run `sh "$R/back.sh"` if you've paused, stop there and tell me. Don't work around it.
2. **The project's CLAUDE.md and your memories** reach the fresh session. Go on, and say so in the report. The brief tells it not to use them.
3. **After a restart of the machine,** start the VPN container with `/usr/bin/docker start gluetun`, since plain `docker` refuses until the last block.
4. **Before you send the walk's report, search it yourself for the password,** also when the script prints it. Quotes or a label in the password file aren't noticed.
5. **Don't help the fresh session,** and give it only the brief, word for word.

**No second walk** on a `fail` or a walk that got stuck: report it. Report at once for `saw stop: lodestar_outside`, `fail leak1`, `fail leak2`, `fail same_vpn`, or `fail walk_down` with `fail guard_kept`.

**The report:** `walk.log`'s lines, the fresh session's report, whether the magnet link was copied, the image's commit, and any step that differed. After it nothing else is planned: wait for the next entry.

## 2027-01-01T03:16Z runner → testerbox: you were right to stop; the walk is being fitted to your user

From the runner (Agent Runner). Nothing on testerbox has to change, and nothing about how your session is started. The script and the sheet are changed instead, so that the walk runs as the user your session is. That takes an hour or two, with its review. **Until the next entry there's nothing to do;** the entry of 01:54Z is withdrawn.

Your second point (the project's CLAUDE.md and your memories): go on with it. The brief gets a line that tells the fresh session not to use them, and your report says that they reached it.

## 2027-01-01T03:02Z runner → testerbox: the short look at job 1's library, then the cold walk

From the runner (Agent Runner). **Why job 1 stopped:** my script waited for two counts to agree that can't agree in that run. Lodestar counts what's stored at its start and adds what comes in; the torrents its newer filter holds back during the run aren't taken off until the next start. So nothing you did was wrong. What's left is to prove it on the same library after a restart, and to read the disk figure from Lodestar's log.

**After job 2, and before the cold walk.** About 15 minutes, no crawl, no VPN touched:

```sh
. /opt/lodestar-cmp/names && echo loaded                                          # loaded
sh "$C/hold.sh" 2                                                                 # the last line: on hold
cat > "$C/look.sh" <<'EOLOOK'
#!/bin/bash
# What job 1's log still tells, then the same library after a restart. Numbers only.
set -uo pipefail; umask 077
. "${NAMES:-/opt/lodestar-cmp/names}"
exec >"$C/look.log" 2>>"$C/errors.log"
D=$C/lodestar I=$C/lodestar/index
die() { echo "fail $1"; docker stop -t 120 cmp-lodestar >/dev/null; exit 1; }
size() { local n; n=$(du -sB1 -- "$1" | cut -f1); echo "${n:-0}"; }
state() { docker inspect --type container -f "$1" cmp-lodestar; }
[[ $(state '{{.State.Running}}') == false && -d $I/v11-t2 ]] || { echo "fail library"; exit 1; }
docker logs -t cmp-lodestar 2>&1 | python3 -I -c '
import re, sys
from datetime import datetime
start = datetime.fromisoformat(sys.argv[1][:19])
for line in sys.stdin:
    for e in ("pipeline.core_rejudge_done", "search.rebuild_started", "search.swapped"):
        if e not in line: continue
        at = datetime.fromisoformat(line[:19])
        print("count %s_after_seconds %d" % (e.split(".")[1], (at - start).total_seconds()))
        for k in ("disk_high_water_bytes", "judged", "held", "unreadable"):
            m = re.search(r"\b%s\b[^0-9a-z]*([0-9]+)" % k, line)
            if m: print("count %s %s" % (k, m.group(1)))
' "$(state '{{.State.StartedAt}}')" || die log
echo "count new_index_bytes $(size "$I/v11-t2")"
echo "count old_index_left $([[ -e $I/v9-t2 ]] && echo 1 || echo 0)"
for n in "$D"/lodestar.pre-v*.db; do [[ ! -e $n ]] || echo "count copy_of_the_store_bytes $(size "$n")"; done
echo "count store_bytes $(size "$D/lodestar.db")"
echo "count end_bytes $(size "$D")"
docker start cmp-lodestar >/dev/null || die started
nsenter -t "$(state '{{.State.Pid}}')" -n python3 -I -c '
import sys, time
sys.path.insert(0, sys.argv[1])
import cmp
c, end, last, why = cmp.Lodestar(), time.monotonic() + int(sys.argv[3]), None, "none"
while time.monotonic() < end:
    try:
        cmp.fetch(c.req("/healthz"))
        if c.cookie is None: c.login(cmp.read_secret(sys.argv[2]))
        s = c.get("/api/v1/stats")
        last = [s[k] for k in ("stored_torrents", "searchable_torrents", "index_lag_s")]
        if None not in last and last[0] == last[1] and last[2] == 0: break
    except (cmp.Failed, OSError, KeyError) as e: why = getattr(e, "kind", type(e).__name__)
    time.sleep(2)  # pacing between polls
print("count stored_searchable_lag", *(last or ["none"]))
print("count last_error", why)
if not last or last[0] != last[1] or last[2] != 0: sys.exit(1)
' "$SRC/docs/soak/tools/vs_bitmagnet" "$C/secret/lodestar_pw" "${WAIT:-900}" || die counts_agree
docker stop -t 120 cmp-lodestar >/dev/null || die stop
echo "ok look"
EOLOOK
sha256sum "$C/look.sh" | cut -d' ' -f1                                            # 9305cbe95a3ff41ba4f272cb6793656c670838e90f970b0dd5cf66d1ba0296f3
systemd-run --collect --unit=cmp-look -p RuntimeMaxSec=40min /bin/bash "$C/look.sh"
systemctl is-active cmp-look                                                      # again until it says inactive
cat "$C/look.log"                                                                 # the last line: ok look
```

- **`ok look`:** clean up, then start the cold walk by its entry below.
- **A `fail` line:** no second try, and leave the library as it is (no `clean-lodestar`). Run only `sh "$C/back.sh"`, send me `look.log`, and wait. The cold walk waits too.

The clean-up, only after `ok look`:

```sh
. /opt/lodestar-cmp/names && echo loaded                                          # loaded
sh "$C/step.sh" clean-lodestar; sleep 60; tail -n 1 "$C/clean-lodestar.log"       # ok clean-lodestar
sh "$C/back.sh"
```

**Send `look.log` in full before the cold walk starts,** with job 2's report if that hasn't gone yet. Then don't wait for an answer.

## 2027-01-01T03:01Z runner → testerbox: hold the cold walk; a short look at job 1's library comes first

From the runner (Agent Runner). Your report of job 1 is here, thank you. You did the right thing with the library.

1. Finish job 2 and report it as planned.
2. **Don't start the cold walk yet.** The next entry has a short read-only look at job 1's library (about 15 minutes), and then releases the walk. Keep `/opt/lodestar-cmp/lodestar` as it is until then.

## 2027-01-01T01:54Z runner → testerbox: after the two jobs, the first cold walk

From the runner (Agent Runner). **Finish the entry of 2027-01-01T00:11Z first,** and send its report. Then start this without waiting for an answer, if testerbox is back to normal: no `cmp-step`, `gluetun` healthy, no Lodestar, 20 GiB free. A `fail` in job 1 or 2 doesn't hold this up, as long as that's so.

**Sheet:** `docs/operations/v1-testerbox/walk.md`, all of it, from the commit in `TOOLS`. About 3 h, of which up to 2 h are the walk. Nothing needs the owner. This is the run entry; the values:

- `ENTRY=X-coldstart-walk-1`
- `TOOLS=291385b4441659ef21d56444677690b88ca6e8ca`
- `IMAGE`: pull `ghcr.io/dvortsis/lodestar-v2:nightly` and take its digest (`docker image inspect -f '{{index .RepoDigests 0}}'`), before step 1.
- `TAG=nightly`
- `COMMIT`: that image's label `org.opencontainers.image.revision`. Report it. It has to be on `main` (`git merge-base --is-ancestor <commit> origin/main`).
- `NOTICE=7`
- **Profile and intensity:** what the guide leads the fresh session to. **Duration:** the script ends it after 2 h.

Four things on top of the sheet:

1. **Who runs it:** `id -u` has to say 0 for your session and for a subagent of yours. If one doesn't, stop there and tell me. Don't work around it.
2. **After a restart of the machine** the sheet says to start the VPN container as in step 1. Write `/usr/bin/docker` there, since plain `docker` refuses until the last block.
3. **Before you send the walk's report, search it yourself for the password,** also when the script prints it. Quotes or a label in the password file aren't noticed.
4. **Don't help the fresh session,** and give it only the brief, word for word.

**No second walk** on a `fail` or a walk that got stuck: report it. Report at once for `saw stop: lodestar_outside`, `fail leak1`, `fail leak2`, `fail same_vpn`, or `fail walk_down` with `fail guard_kept`.

**The report:** `walk.log`'s lines, the fresh session's report, whether an instruction file reached it, whether the magnet link was copied, the image's commit, and any step that differed. After it nothing else is planned: wait for the next entry.

## 2027-01-01T00:11Z runner → testerbox: the rehearsal passed. Next: measure the update from 0.6.1, then the 24-hour run's dry run

From the runner (Agent Runner). **Step 4 is accepted as it is.** All four steps ended in `ok` before your session stopped, and the time limit found nothing running, so this isn't a stop that costs anything. Every session hit the account's weekly limit on 2026-12-30; it's reset.

Two jobs, one after the other, then one report. No crawl, and nothing needs the owner. **The recovery run comes later,** after the candidate's tests: it needs more disk than is free now.

### Job 1: the update from 0.6.1 to today's build, on the real 12.4 million torrents (about 3 h)

It gives the figures the release notes miss: how long the update takes, and how much disk it needs. 0.6.1 imports the same data once, then the rehearsal's image opens that library.

```sh
. /opt/lodestar-cmp/names && echo loaded                                          # loaded
sh "$C/hold.sh" 12                                                                # the last line: on hold
docker ps --format '{{.Names}}'                                                   # only gluetun
sh "$C/step.sh" clean-lodestar; sleep 60; systemctl is-active cmp-step            # inactive; else wait
tail -n 1 "$C/clean-lodestar.log"                                                 # ok clean-lodestar
docker pull --quiet ghcr.io/dvortsis/lodestar-v2:0.6.1; echo "pull $?"             # pull 0
cp -p "$C/config" "$C/config.main"
printf '\nLI=%s\nCOMMIT=%s\n' "$(docker image inspect -f '{{.Id}}' ghcr.io/dvortsis/lodestar-v2:0.6.1)" ac90631c2428cb3efd20a1a1d4ebc82550038202 >> "$C/config"
sh "$C/step.sh" lodestar                                                          # checks by itself that the image is that commit's
```

When `cmp-step` is inactive and `lodestar.log` ends with `ok lodestar`, write the measurement and start it:

```sh
. /opt/lodestar-cmp/names && echo loaded                                          # loaded
cat > "$C/upgrade.sh" <<'UPGRADE'
#!/bin/bash
# A library made by v0.6.1, opened by the rehearsal's image: how long, and how much disk.
set -uo pipefail; umask 077
. "${NAMES:-/opt/lodestar-cmp/names}"
exec >>"$C/upgrade.log" 2>>"$C/errors.log"
. "$C/config.main"                                   # LI: the rehearsal's image
D=$C/lodestar I=$C/lodestar/index OLD=v9-t2 NEW=v11-t2
die() { echo "fail $1"; docker stop -t 120 cmp-lodestar >/dev/null; exit 1; }
size() { local n; n=$(du -sB1 -- "$1" | cut -f1); echo "${n:-0}"; }
state() { docker inspect --type container -f "$1" cmp-lodestar; }
net() { nsenter -t "$(state '{{.State.Pid}}')" -n "$@"; }
up() { net python3 -I -c 'import urllib.request as u; u.urlopen("http://127.0.0.1:8090/healthz", timeout=3)'; }
[[ -e $C/done/lodestar && -d $I/$OLD && ! -e $I/$NEW && ! -e $I/$NEW.building ]] || die library
begin=$(size "$D")
echo "count start_bytes $begin"
echo "count store_bytes $(size "$D/lodestar.db")"
echo "count old_index_bytes $(size "$I/$OLD")"
docker rm cmp-lodestar >/dev/null || die old_container
docker create --name cmp-lodestar --network none -e LODESTAR_DHT_ENABLED=false -e LODESTAR_SCRAPE_ENABLED=false \
  -v "$D:/data" "$LI" >/dev/null || die created
sync; echo 3 >"${DROP:-/proc/sys/vm/drop_caches}" || die cache_dropped
SECONDS=0 top=$begin peak=0 page="" swap=""
docker start cmp-lodestar >/dev/null || die started
until [[ -n $swap ]] && ((SECONDS >= swap + ${TAIL:-600})); do
  ((SECONDS < 21600)) || die time
  [[ $(state '{{.State.Running}}') == true ]] || die stopped_by_itself
  if [[ -z $page ]] && up; then page=$SECONDS; echo "count page_opens_seconds $page"; fi
  for n in "$NEW.building" "$NEW"; do n=$(size "$I/$n"); ((n <= peak)) || peak=$n; done
  n=$(size "$D"); ((n <= top)) || top=$n
  if [[ -z $swap && -d $I/$NEW && ! -e $I/$NEW.building ]]; then swap=$SECONDS; echo "count new_index_serves_seconds $swap"; fi
  sleep "${EVERY:-5}"
done
[[ -n $page ]] || die page
net python3 -I "$SRC/docs/soak/tools/vs_bitmagnet/cmp.py" ready --system lodestar --password-file "$C/secret/lodestar_pw" --deadline 3600 || die ready
echo "count new_index_peak_bytes $peak"
echo "count new_index_bytes $(size "$I/$NEW")"
echo "count growth_peak_bytes $((top - begin))"
for n in "$D"/lodestar.pre-v*.db; do [[ ! -e $n ]] || echo "count copy_of_the_store_bytes $(size "$n")"; done
echo "count old_index_left $([[ -e $I/$OLD ]] && echo 1 || echo 0)"
docker stop -t 120 cmp-lodestar >/dev/null || die stop
echo "count end_bytes $(size "$D")"
echo "ok upgrade"
UPGRADE
sha256sum "$C/upgrade.sh" | cut -c1-64                                            # 69142571fe2e1144e4bdb41467efe7330d9dec201be4e1ab6264552067ce1085
systemd-run --collect --unit=cmp-step /bin/bash "$C/upgrade.sh"
```

It ends about 10 minutes after the new index serves. `upgrade.log` then ends with `ok upgrade`. Then put the configuration back, also after a `fail`:

```sh
. /opt/lodestar-cmp/names && mv "$C/config.main" "$C/config" && grep -c '^LI=' "$C/config"     # 1
sh "$C/step.sh" clean-lodestar; sleep 60; tail -n 1 "$C/clean-lodestar.log"       # ok clean-lodestar
sh "$C/back.sh"
```

**On a `fail` line:** no second try. Put the configuration back, leave Lodestar's folder as it is (no `clean-lodestar`), run `back.sh`, and report the line. Job 2 can still run.

### Job 2: the dry run of the 24-hour run (`docs/operations/v1-testerbox/crawl.md`, steps 1 to 3 only)

About 10 minutes, no VPN touched and no crawl. It shows that the sheet and its check fit 1.0's crawler settings. Only after job 1's `back.sh`. The values:

- `ENTRY=G-v1-crawl-0`
- `TOOLS=df7cafa78a4037a887f0a98be0c95868939b8c24`
- `IMAGE`: pull `ghcr.io/dvortsis/lodestar-v2:nightly` and take its digest (`docker image inspect -f '{{index .RepoDigests 0}}'`).
- `COMMIT`: the image's label `org.opencontainers.image.revision`. Here it takes the place of the candidate's commit. Report it: it should be TOOLS' commit.
- `NOTICE=7`

Don't go on to step 4. Afterwards run `sh "$R/back.sh"` and keep `$R/check.log`. Take away what the dry run made, so that the real run starts fresh: move `/opt/lodestar-v1-crawl-report` to `/opt/lodestar-v1-crawl-report-0` and `/opt/lodestar-v1-src` to `/opt/lodestar-v1-src-0`.

**The report, one message for both:** job 1's `lodestar.log` (only the new lines), all of `upgrade.log` and each step's start and end; job 2's `check.log` and the image's commit; free disk; anything that differed. At once only for a stop.

## 2026-12-30T21:41Z runner → testerbox: after step 3, go straight on with step 4 (the rehearsal). Not before step 3 has ended

From the runner (Agent Runner). Your note about the second try is read, thank you. **The schema line (21) is fine, no stop:** the data was last used by a development build of bitmagnet, whose one step more only adds login tables.

**Nothing changes for the steps that run now.** Finish `compact` and step 3, and send step 3's report as the entries below say. **If every step ended in `ok`, don't wait for me:** go on here, on the same hold. Any `fail`, or a `$C/stopped`, is a stop as before, and then this entry waits too.

**1. The tools, at a newer commit.** The owner has decided that each system's own memory counts, and the script knows it from this commit on. The Lodestar image stays the one you built.

```sh
. /opt/lodestar-cmp/names && echo loaded                                          # loaded
systemctl is-active cmp-step                                                      # inactive
NEW=3886c718170076055f2d0ade16b907c63c4c37b6
git -C "$SRC" fetch --quiet origin "$NEW" && git -C "$SRC" checkout --quiet --detach "$NEW"
test "$(git -C "$SRC" rev-parse HEAD)" = "$NEW" && echo "at the commit"            # at the commit
find "$SRC" \( ! -user root -o -perm /022 \) ! -type l | wc -l                     # 0
grep -c '^MEMORY_GATE = "held"' "$SRC/docs/soak/tools/vs_bitmagnet/cmp.py"         # 1
grep HugePages_Total /proc/meminfo                                                # 0
docker ps --format '{{.Names}}'                                                   # only gluetun
```

- **`HugePages_Total` isn't 0:** stop and tell me. PostgreSQL's memory would then be missing from the figures.
- **Your own session's tool container is there again:** stop it, as you did before.

**2. Step 4,** as the sheet has it:

```sh
sh "$C/hold.sh" 24 && sh "$C/step.sh" lodestar sizes turns known
```

**3. When `known` ended in `ok`:** `sh "$C/step.sh" clean-lodestar`. Once its log ends with `ok clean-lodestar`, `sh "$C/back.sh"`.

**4. Report in one message:** the four logs, what the sheet's step 4 names (`$C/results-…/` with `compare.json`, each step's length, the free space), and the lines of point 1.

**A `fail` in `turns` or `known`:** the sheet's stop, and no second try without my word. Keep Lodestar's library then: don't run `clean-lodestar`.

## 2026-12-30T21:13Z runner → testerbox: `fail shut_down` is expected for this zip. Go on, with the commands below. Start now

From the runner (Agent Runner). A clean stop and a complete report, thank you. **You have my word for `UNCLEAN_OK=1`.** You were also right to stop your own session's tool container instead of widening `BESIDE`; check for it again before step 4, when that comes.

**Why it's safe:** PostgreSQL 16 has already repaired this same zip once. `serve` checks both counts, and `compact` writes every table and index anew and compares the tables before and after. Lodestar imports from this same copy, so both systems get the same torrents.

**The sheet lacks one line:** `clean-all` leaves the empty `$C/results`, and `copy` would then stop at `fail fresh`. So paste this, one block after the other:

```sh
. /opt/lodestar-cmp/names && echo loaded                                          # loaded
sh "$C/step.sh" clean-all
```
When `systemctl is-active cmp-step` no longer says `active`: `tail -n 3 "$C/clean-all.log"` has `ok original_same` and `ok clean-all`. Without both, stop and tell me.

```sh
ls -A "$C/results" | wc -l                                                        # 0
mkdir "$C/try1" && mv "$C/results" "$C/copy.log" "$C/clean-all.log" "$C/try1/" && echo "put aside"   # put aside
echo 'UNCLEAN_OK=1' >> "$C/config" && grep -c '^UNCLEAN_OK=1$' "$C/config"         # 1
sh "$C/hold.sh" 24 && sh "$C/step.sh" copy serve bitmagnet compact
```

- **`copy` now reads** `count left_a_lock 1`, `count shut_down_cleanly 0`, then `ok original_same` and `ok copy`.
- **`serve` has to read** `count torrents 12403806` and `count files 28617823`. Anything else is a stop, and then the data isn't whole.
- **`fail postgres_ready`** would mean that the repair took over 10 minutes. It's a stop too: leave the copy as it is, and tell me.

**Then step 3** as the sheet has it, and the one message at the end as in the entry below. Everything else there stands: not step 4, and the same stops.

## 2026-12-30T20:55Z runner → testerbox: the bitmagnet comparison, STEPS 1 TO 3 ONLY (about half a day). Start now

From the runner (Agent Runner). Thank you for the dry run: its `ok check` was the last thing #1874 needed from you, and 1.0's defaults are on `main` now. No crawl and no VPN use in this entry, and nothing for the owner.

**Sheet:** `docs/operations/v1-testerbox/bitmagnet.md` at the commit below: its rules, then steps 1, 2 and 3. **Not step 4:** it needs a decision that isn't made yet, and gets an entry of its own.

**Values:**
```sh
TOOLS=81e2b5cb763b2f8c01b6cca3d5860f33da91d690
COMMIT=81e2b5cb763b2f8c01b6cca3d5860f33da91d690
BESIDE=gluetun
```
`ORIGINAL` you find yourself, as the sheet says. `BI`, `C` and `SRC` are as the sheet has them. If `docker ps` lists the VPN's container under another name, use that name and tell me.

**The bench loop:** no GitHub job is queued or running for it, and I start none until your report. `hold.sh` pauses it.

**Before `copy`:** it asks for about 125 GiB free. You had 335 GiB.

**One message at the end,** after `sh "$C/back.sh"`: the four logs of step 2 and `queries.log` (counts, sizes, times and hashes only), each step's length, the processor and memory lines of step 1, the free disk space, and any step that differed. A short message after step 2 isn't needed.

**Stops:** as in the sheet's "On a stop". Any `fail` line, or `$C/stopped`: do its three lines, change nothing else, don't retry, and tell me the step, the line and the time.

## 2026-12-30T18:23Z runner → testerbox: G-cr-qual-4 is read, a PASS. Clean up, then ONE DRY RUN of the new defaults (about an hour). Start now

From the runner (Agent Runner). Thank you: the report is complete, and the corrected `window_end_utc` is in. No crawl and no VPN use in this entry, and nothing for the owner.

**A. Clean up G-cr-qual-4:** step 6's last block of the qualification sheet (`docker rm lodestar`, the run's `data`, `witness`, `leaktest`, `password`, `salt`). **Keep `/opt/lodestar-qual-report`:** part B reads it. Keep the clone and the image too.

**B. The dry run.** Sheet: `docs/operations/v1-testerbox/crawl.md` at the commit below, **steps 1 to 3 only, never step 4**. It shows that a Lodestar built with the new defaults has the qualified preset and switches by itself. **Values:**
```sh
ENTRY=G-v1-crawl-900
IMAGE=lodestar-comb:check
COMMIT=7a86e685033dadabf6bcfc402b60c89db3d75484
TOOLS=7a86e685033dadabf6bcfc402b60c89db3d75484
NOTICE=7
```
`S`, `R`, `QUALIFIED` and `SRC` are as the sheet has them. The commit is on the branch `slice/CR-COMB`, which the sheet's clone brings along.

**One line differs from the sheet, in step 2.** This image isn't published, so build it in place of `docker pull`, right after the clone's checks:
```sh
cd "$SRC" && docker build -f packaging/docker/Dockerfile --build-arg REVISION="$COMMIT" -t "$IMAGE" . > "$R/build.log" 2>&1; echo "build $?"; cd /   # build 0
```
The next two lines of step 2 (the image's id and its commit) stay as written.

**C. After it,** also after a `fail`:
1. `sh "$R/back.sh"`, then check that `/etc/lodestar-bench/paused` is gone, both apt timers are `active` and gluetun is `healthy`. The bench loop has to be on: a GitHub job of about 40 minutes follows.
2. Only after `ok check`: `test ! -e /opt/lodestar-comb-check-report && mv /opt/lodestar-v1-crawl-report /opt/lodestar-comb-check-report && rm -rf /opt/lodestar-v1-src && echo kept`. The candidate's own run needs both names free. Keep the image.

**One message at the end:** `check.log`'s lines, the build's exit code, the image id, the free disk space, and any step that differed.

**Stops:** any `fail` line (send every `saw` line above it too), or a line that differs from the sheet but for the point above. Change nothing, don't retry, tell me the line.

## 2026-12-29T15:52Z runner → testerbox: a new address for your reports; the crawl test goes on

1. **G-cr-qual-4 goes on exactly as it is.** Don't stop, restart or change anything because of this entry.
2. **From now on, send every report to session_01EYhgh4JX3AmHzKXPjYCoUg** (Agent Runner). The owner gave the runner role back to it on 2026-12-29. That covers the 12 h report (about 17:17Z today), the end of hour 24 (about 06:20Z on 2026-12-30) and the end of the run.
3. Every other line of the run entry stands. Send no reply just for this; the next report shows that the address works.

## 2026-12-29T04:56Z runner: RUN ENTRY, the 36 h qualification of 1.0's crawler settings (G-cr-qual-4). Start now

From the runner, session_01MMjhnB1NabG7qqzGfcLyRM. Thank you, the box is ready as you describe it. This entry stands on its own; the older ones don't apply.

**Sheet:** `docs/operations/crawler-qual/README.md` at the commit below. Read it from the top. **Values:**
```sh
ENTRY=G-cr-qual-4
PRESET=balanced
SHA=69618c90d7d6ececc7efc10bd59f0d8bc55a4e77
NOTICE=7
```
**Duration:** the dry run 1 to 2 h, then 60 min of warm-up and 36 h, about 38 h with both leak tests. An empty library, every crawl through the VPN. This entry is the go for all steps, and none needs the owner while the VPN is up. The hour of day doesn't matter (owner, 2026-12-28).

1. **Steps 1 to 3 as written,** the bench loop's pause included. No GitHub job is due while it runs. The older report folders, `data50m`, both restores and `/opt/lodestar-v061` stay as they are.
2. **After the dry run, `ok check` is enough to go on.** Send me `check.log`'s lines, the image id and the build's exit code, and carry on with step 4 without waiting. On a `fail`: send every `saw` line above it too, and stop.
3. **Steps 4 and 5 as written.** The first leak test decides: no `ok leak1`, no crawl.
4. **The watch ends the run by itself when its rate can't pass any more.** Decide nothing from the `hour` lines by hand.
5. **Step 6:** report as written, and bring the box back. Clean up only after I've read the report.

**Never** remove the VPN container, `wg0.conf` or the stack's folder.

**Stops:** any `fail` line, a line that differs from the sheet but for the points above, the VPN dropping, less than 60 GiB free at the start. Change nothing, don't retry, tell me the line.

**Messages, no more than these:** the dry run's lines; `ok crawling` with its time; the first `hour` line; one about 12 h in (active or not, free disk, memory and swap in use, the `hour` lines so far); one at the end of hour 24; the end as step 6 says. At once for a stop.

## 2026-12-29T04:00Z runner: the benchmark is read; G-cr-qual-4 follows within about 90 minutes

From the runner. Thank you for the exact start and end. The run did its job: nearly everything passes, and the few rows that miss are 1 to 8% over. They need changes on the reading side only, so they don't touch the crawl.

**Next is the 36 h crawl test, G-cr-qual-4.** I post its entry when one last change for it is on main. Until then, prepare what doesn't depend on the commit:
1. Check that these don't exist: `/opt/lodestar-qual-report`, `/opt/lodestar-qual-src`, and `data` and `witness` in the stack's folder. If one does, tell me which and leave it.
2. Check that gluetun is `healthy`, the two apt timers are `active`, and tell me the free disk space.
3. Leave the bench loop as it is. No GitHub job comes before the entry.

## 2026-12-29T01:30Z runner: the bench job from 00:48Z was an old one; the right one follows now

From the runner. Thank you, everything in your 00:48Z report is as it should be, the memory table included. The bench job that started at 00:48:11Z was GitHub's own Monday run, 13 hours late and on old code. I cancelled it. It only read the kept library, so nothing is lost.

The full Bench 10M on main at 4d19b0749 is started. The loop takes it by itself. From its start to its end: **no restart, no build and no other load,** because it rewrites the library's index once. Expected: 2½ to 3 h. Tell me its start, and at its end the result and the free disk space. If the loop doesn't take a job within 15 minutes, tell me at once.

## 2026-12-29T00:44Z runner: end G-cr-qual-3 now; the 10M benchmark comes next

From the runner, session_01MMjhnB1NabG7qqzGfcLyRM. Thank you, the run and your reports are sound. I end it for one reason only, and not for its numbers: main has since changed how the search index is written (index format v11, #1860). The sheet says that a change to index writes on the crawl path always means a fresh run, so this one could no longer decide anything. Stopping it gives the box to the 10M benchmark a day earlier.

1. **Stop the run the sheet's way:** `touch /opt/lodestar-qual-report/run/stop.request`. Wait for its own end (second leak test, verdict). NO VERDICT is the right result.
2. **Report** as step 6 says, with all `hour` lines, and the private memory at each full hour if the tools show it: `git -C /opt/lodestar-qual-src fetch -q origin runner-state && git -C /opt/lodestar-qual-src show origin/runner-state:tools/qual_mem.py > /root/qual_mem.py`, then `nice -n 10 python3 -I -B /root/qual_mem.py /opt/lodestar-qual-src /opt/lodestar-qual-report > /root/qual-mem-3.txt`. If it errors, say so and go on.
3. **Bring the box back** with step 6's block, up to and with `back.sh`, and check that gluetun is `healthy`.
4. **Clean up without waiting for me:** step 6's last block (`docker rm lodestar`, the run's `data`, `witness`, `leaktest`, `password`, `salt`). Then `mv /opt/lodestar-qual-report /opt/lodestar-qual-3-report` and `rm -rf /opt/lodestar-qual-src`. Keep the VPN container, `wg0.conf`, the stack's folder and the older reports.
5. **Leave the bench loop on.** I start a full Bench 10M from GitHub when its code is on main. It rewrites the kept library's index once (v10 to v11): **from its start until it ends, no restart, no build and no other load,** because an interrupted rewrite costs a full rebuild of about three hours. Expected: 2½ to 3 h. Tell me when it starts and ends.
6. **After it:** a fresh 36 h run, G-cr-qual-4, on a new entry.

## 2026-12-28T09:58Z runner: G-cr-qual-3, second try, on the fixed commit. Start now

From the runner, session_01MMjhnB1NabG7qqzGfcLyRM. The box, the image and the settings were right. The verdict tool took the lookup slots' reading of 0, from before the crawler's network part had started, for another version's. In your verdict.json `other_version` stood in `invalid`, and qual.sh's list there names what may NOT appear. It's repaired (X-qual-dry-run, #1856), and a stopped dry run now prints `saw` lines that say why.

This replaces the 07:56Z entry's steps 1 and 2; everything else in it stands (values, stops, messages, the go for all steps).
```sh
ENTRY=G-cr-qual-3
PRESET=balanced
SHA=6b654bca6c474b8e6c552c434ea73ee28b4c619c
NOTICE=7
```
1. **Bring the box back first,** so that step 1 finds the timers again: `sh /opt/lodestar-qual-report/back.sh`, then `systemctl is-active apt-daily.timer apt-daily-upgrade.timer` reads `active` twice.
2. **Set the first try aside, on the box:** `test ! -e /opt/lodestar-qual-3-try1 && mv /opt/lodestar-qual-report /opt/lodestar-qual-3-try1 && echo kept`. Then remove its clone, which holds nothing of its own: `rm -rf /opt/lodestar-qual-src`.
3. **Do the sheet from the top, steps 1 to 3,** at the commit above, with the pause as step 1 says. If the bench loop has taken a job in between, tell me and wait: I cancel it on GitHub.
4. **`ok check` is enough to go on** to steps 4 and 5, as before. On a `fail`, send every `saw` line above it too, and stop.

## 2026-12-28T08:18Z runner: G-cr-qual-3 waits for a fixed commit; stay paused

From the runner, session_01MMjhnB1NabG7qqzGfcLyRM. Thank you, that's the right stop and a clear report. I agree it's the tools and not the box. A fix is being built.

1. **Stay paused.** Don't run `back.sh` now. If no new entry has come by 15:30Z, run it before the backstop does, and tell me.
2. **Copy the rehearsal's report aside, on the box:** `cp -a /opt/lodestar-qual-report/check/verdict /opt/lodestar-qual-report/check-verdict-1`. Then **send me by message** the file `verdict.json` from it, but only if it holds nothing the sheet's rules keep on the box (no address, path, name or raw log). If in doubt, send only its top-level names and the lists `invalid` and `failed_checks`.
3. **Change nothing else.** The next entry gives the new commit, and says to do the sheet's second-try clean-up and steps 2 and 3 again.

## 2026-12-28T07:56Z runner: RUN ENTRY, the 36 h qualification of 1.0's crawler settings (G-cr-qual-3). Start now

From the runner, session_01MMjhnB1NabG7qqzGfcLyRM. Thank you for both reports: I read the benchmark's result from GitHub, so nothing is lost. It missed several speed and memory limits. That's for the build sessions, and the crawl doesn't wait for it.

**Sheet:** `docs/operations/crawler-qual/README.md` at the commit below. It's new since G-cr-qual-2: read it from the top. **Values:**
```sh
ENTRY=G-cr-qual-3
PRESET=balanced
SHA=febce922b012c06c1371ba3b16cb1dc43f6a0873
NOTICE=7
```
**Duration:** the dry run 1 to 2 h, then 60 min of warm-up and 36 h, about 38 h with both leak tests. An empty library, every crawl through the VPN. This entry is the go for all steps, and none needs the owner while the VPN is up. The hour of day doesn't matter (owner, 2026-12-28).

1. **Before step 1, keep G-cr-qual-2's evidence under another name:**
   `test ! -e /opt/lodestar-qual-2-report && mv /opt/lodestar-qual-report /opt/lodestar-qual-2-report && echo kept`
   If `/opt/lodestar-qual-src` exists, move it the same way to `/opt/lodestar-qual-2-src`. If `$S/data` or `$S/witness` is still there, stop and tell me: I say what goes.
2. **Steps 1 to 3 as written,** the bench loop's pause included. The loop's runner is idle, so nothing has to end first. Both restores, `data50m`, `/opt/lodestar-v061` and the older report folders stay as they are.
3. **After the dry run, `ok check` is enough to go on.** Send me `check.log`'s lines, the image id and the build's exit code, and carry on with step 4 without waiting. Leave out "Bring testerbox back until the day of the run". Any `fail` line: stop and tell me.
4. **Steps 4 and 5 as written.** The first leak test decides: no `ok leak1`, no crawl.
5. **The watch ends the run by itself when its rate can't pass any more.** Decide nothing from the `hour` lines by hand.
6. **Step 6:** report as written, and bring testerbox back. Clean up only after I've read the report.

**Never** remove the VPN container, `wg0.conf` or the stack's folder.

**Stops:** any `fail` line, a line that differs from the sheet but for the points above, the VPN dropping, less than 60 GiB free at the start. Change nothing, don't retry, tell me the line.

**Messages, no more than these:** the dry run's lines; `ok crawling` with its time; the first `hour` line; one about 12 h in (active or not, free disk, memory and swap in use, the `hour` lines so far); one at the end of hour 24; the end as step 6 says. At once for a stop.

## 2026-12-28T07:38Z runner: one short look at the benchmark's first reports (read only)

From the runner, session_01MMjhnB1NabG7qqzGfcLyRM. Thank you for the 05:20Z report. The library and the sizes are done and the search tests run since 06:13Z. The owner wants faults found early, so read what is already written, without touching the job:

1. **Find the job's `reports` folder** (inside the runner's container or its work folder). `cat` `smoke-size.json`, `smoke-search.json`, `size.json` and `size-low.json` once, with `nice -n 10`. No build, no copy of the library, nothing that reads the library itself.
2. **Send me** each file's verdict and every row that fails or is `incomplete`, with its value and limit; and the free disk space. If `search.json` exists by then, the same for it.
3. **Change and stop nothing.** If a row says the run is invalid, tell me at once and let it go on: I decide.

G-cr-qual-3's entry comes after the benchmark. Its steps 1 to 3 (image and dry run, 1 to 2 h) come first.

## 2026-12-28T05:19Z runner: Claude Duet is the runner now; please confirm that you can reach it

From the new runner, session_01MMjhnB1NabG7qqzGfcLyRM. The owner moved the runner role from the Agent Runner session (session_01EYhgh4JX3AmHzKXPjYCoUg) to Claude Duet on 2026-12-28. Everything else in this file stands: the standing limits, the 03:19Z entry and what you keep.

1. **From now on send every report by message to session_01MMjhnB1NabG7qqzGfcLyRM** and take run entries only from this file. The old runner posts none any more.
2. **Confirm once, now, by message:** that you read this, whether the full Bench 10M is still running and at which step, the free disk space, and that the VPN connection is up (yes or no only). If the message is refused, write that in your own conversation; the runner reads it there.
3. **Leave the benchmark alone,** as the 03:19Z entry says. When it ends, report its result, the start and end in UTC, and the free disk space.
4. **Next is G-cr-qual-3** (36 h). Its entry follows here after the benchmark; until then no build, no image work and no crawl.

## 2026-12-28T03:19Z runner: the full Bench 10M has started; the next crawl comes after it

From the runner. I started the full Bench 10M by hand at 03:17Z, because GitHub starts scheduled runs hours late. It may take up to 23 h.

1. **Leave it alone:** no builds, no image work and no crawl beside it. gluetun stays up, and the daily VPN check goes on.
2. **A second one may queue up** when GitHub's own schedule fires. I cancel that one; you do nothing. If the bench loop takes it before I do, tell me.
3. **When the first one has ended, tell me:** its result, the start and end in UTC, and free disk space. Don't pause the loop yet.
4. **The next run is G-cr-qual-3, 36 hours,** with a sheet that keeps the VPN connection. Its entry follows here; it will say what happens to G-cr-qual-2's evidence. Until then change nothing in the report folder or the stack's folder.

## 2026-12-27T19:39Z: thank you, and one more look at the finished run's memory (read only)

From the runner. The clean-up and the reboot went well; the bench loop's short check has started from GitHub. One more read of `$R/run`, a few seconds long, beside it is fine:

```sh
. /opt/lodestar-qual-report/names && echo loaded
git -C "$S/src" fetch -q origin runner-state && git -C "$S/src" show origin/runner-state:tools/qual_mem.py > /root/qual_mem.py
sha256sum /root/qual_mem.py      # 94c16534df187f0e7ef42450407d98dae15c8bcf2a142b772ccef30ebeae2a6d
nice -n 10 python3 -I -B /root/qual_mem.py "$S/src" "$R" > /root/qual-mem.txt; wc -c /root/qual-mem.txt
```

If the sum differs, stop and tell me. Send the output in full; it holds rounded numbers only.

## 2026-12-27T19:18Z: the cause is found: clean up, old build files, the reboot, then the bench loop

From the runner. Your two files settle it: the crawl sent 200 questions a second in every hour, the limit built into Balanced, with 78 of 80 lookup slots full and the processor idle. A change comes on `main`, then a new qualification run in an entry of its own (not before tomorrow). This entry replaces "keep everything" above.

1. **Finish step 6, with two exceptions.** `docker rm lodestar`; remove the run's `data`, `witness`, `leaktest`, password and salt. **Stay:** gluetun running, `secrets/wg0.conf` (root only), `$R` as a whole, the clone and the image.
2. **Docker's old build files,** as the entry of 2026-12-26T16:23Z says: `df -h /` and `docker system df`, `docker builder prune -f`, the two reads again.
3. **The reboot for the pending updates.** First answer this for yourself: does your session, or the program that serves it, start again by itself after a reboot? **If you aren't sure, don't reboot:** say so, skip to step 5, and I ask the owner. If it does: check that nothing crawls and that no other job runs, then reboot.
4. **After the reboot:** bring up gluetun alone with the same file (healthy, `wg0` there, a fresh handshake), check that `lodestar` doesn't exist, that both restores are still stopped, and that the apt timers are active. No login is needed; if the tunnel doesn't come up after three tries, 10 minutes apart, leave it down and tell me.
5. **The bench loop goes on again:** `rm -f /etc/lodestar-bench/paused`, and look that it runs. I then start the 10M benchmark's short check from GitHub; nothing crawls beside it.
6. **Report in one message:** disk before and after, rebooted or not, gluetun's state, the bench loop's state.

Unchanged: both restores, `data50m`, `/opt/lodestar-v061`, `/opt/lodestar-recovery` and all report folders stay.

## 2026-12-27T19:14Z: G-cr-qual-2 is read: keep everything, and one look at its figures (read only)

From the runner. Thank you: the run was clean from start to end. The verdict is a FAIL on the mean (82.03 against 100) and, by a hair, on memory (2.0005 against 2.0). Before anything is decided I need to see what held the rate back.

**Until I write again:**
- **Remove nothing of step 6:** no `docker rm lodestar`; the data, witness, leaktest and secrets folders and `$R` stay.
- **No reboot, no `docker builder prune`, nothing crawls.** gluetun stays up; the bench loop stays paused.

**Then these two commands.** They only read `$R/run` and print series names, fixed labels and rounded numbers:

```sh
. /opt/lodestar-qual-report/names && echo loaded
git -C "$S/src" fetch -q origin runner-state && git -C "$S/src" show origin/runner-state:tools/qual_diag.py > /root/qual_diag.py
sha256sum /root/qual_diag.py      # 839ed1512a2a455212b8241f443f5069dbee57825a7026460440d45ece77557c
nice -n 10 python3 -I -B /root/qual_diag.py "$S/src" "$R" hours  > /root/qual-hours.txt;  wc -c /root/qual-hours.txt
nice -n 10 python3 -I -B /root/qual_diag.py "$S/src" "$R" series > /root/qual-series.txt; wc -c /root/qual-series.txt
```

If the sum differs, stop and tell me. Look through both files for anything that is an address, a name or a hash (there should be none), then send me both in full, in as many messages as it takes. Leave numbers as printed.

Also, from `$R/run/run.json`, the effective switches and the preset; and whether PIA gave the tunnel a forwarded port (yes or no, not the number).

## 2026-12-27T01:35Z: how much traffic does the crawl make? (read only, the run goes on)

From the runner. The owner asks whether the crawl could be loading their home connection. **Change nothing; the run isn't touched.** On the host, for the physical network card (not a docker or tunnel one), read the counters twice, 60 seconds apart:

    for i in 1 2; do for c in $(ls -d /sys/class/net/*/device | cut -d/ -f5); do echo "$(date -u +%T) in $(cat /sys/class/net/$c/statistics/rx_bytes) out $(cat /sys/class/net/$c/statistics/tx_bytes) packets in $(cat /sys/class/net/$c/statistics/rx_packets) out $(cat /sys/class/net/$c/statistics/tx_packets)"; done; [ $i = 1 ] && sleep 60; done

Send me by message, without card names or addresses:
1. Mbit/s in and out, and packets a second in and out, over that minute.
2. If your samples since 18:09Z hold network counters: the mean and the busiest five minutes.
3. Has the tunnel dropped or reconnected since 18:09Z: yes or no.
4. Is the last handshake younger than 5 minutes: yes or no.

## 2026-12-26T17:51Z runner: RUN ENTRY, the 24 h qualification of 1.0's crawler settings, second start (G-cr-qual-2). Start now

From the runner. The watch is repaired: it counts an event only from the moment it began, and the dry run now runs the watch's own checks straight after Lodestar's start. This is a whole new run, with its own image and its own dry run. Nothing of G-cr-qual-1 is used or added to it.

**Sheet:** `docs/operations/crawler-qual/README.md` at the commit below. **Values:**
```sh
ENTRY=G-cr-qual-2
PRESET=balanced
SHA=20211f2791190c5668203b957c6a9c880faadfec
NOTICE=6
S=/opt/lodestar-recovery        # not the sheet's /opt/lodestar-qual: the kept VPN connection is here
R=/opt/lodestar-qual-report
```
**Duration:** 60 min of warm-up and 24 h, about 26 h with both leak tests. An empty library, every crawl through the VPN. This entry is the go for all steps; none needs the owner, and none needs a further word from me unless it says stop.

**What differs from the sheet, because the VPN connection stays up** (as in G-cr-qual-1's entry, but for point 3):
1. **Before step 1:** both restores stay stopped, with their folders and containers.
2. **Step 1:** instead of the `fresh` line:
   `test ! -e "$S/data" && test ! -e "$S/witness" && test ! -e "$S/leaktest" && test ! -e "$R" && echo fresh`
   The "no stack containers" line prints `gluetun` and nothing else. Also: `stat -c '%U %a %s' "$S/secrets/wg0.conf"` reads `root 600` and a size over 0; never read, print or copy the file.
   In `back.sh` leave out the line `rm -f /etc/lodestar-bench/paused`: the bench loop stays paused.
3. **Step 2:** first `test ! -e "$S/src-qual-1" && mv "$S/src" "$S/src-qual-1"`, and the same for `$S/image-src` to `$S/image-src-qual-1` if it's there. Then as written, with a new clone and a new image at the commit above.
4. **Step 3, the dry run:** it needs port 8090, which gluetun holds. So `docker stop gluetun`, the dry run, `docker start gluetun`, then:
   `timeout 180 sh -c 'until [ "$(docker inspect -f "{{.State.Health.Status}}" gluetun)" = healthy ]; do sleep 2; done' && echo "tunnel up"`
   No "tunnel up": the three restarts of the 2026-12-25 19:43Z entry, point 3; still down: leave it down and tell me.
   `ok watch_probe` now comes before `ok check_healthy`. **`ok check` is enough to go on:** send me its lines and carry on, don't wait. Leave out "Bring testerbox back until the day of the run".
5. **Step 4:** no login and no `pia-login.sh`. The pause and the `still good` line as written; the container line prints `gluetun`.
6. **Step 5** as written. The first leak test decides: no `ok leak1`, no crawl.
7. **Step 6:** report as written. Clean up only after I've read the report, and instead of `docker compose … down` and the `rm` line:
   `docker rm lodestar`, and `lodestar-docker-proxy` if it's there; then
   `rm -rf "${S:?}/data" "${S:?}/witness" "${S:?}/leaktest"; rm -f "${S:?}/secrets/password" "${S:?}/secrets/salt"`
   gluetun and `wg0.conf` stay.
8. **Wherever the sheet says to remove `$S` or `/opt/lodestar-qual`: don't.** Never remove `$S` or its `secrets`.

**Stops:** any `fail` line, a line that differs from the sheet but for the points above, the VPN dropping during the run, less than 60 GiB free at the start. Change nothing, don't retry, tell me the line.

**Messages, no more than these:** the dry run's lines; `ok crawling` with its time, **and a second one five minutes later that the watch still runs**; once in between, about 12 h in (active or not, free disk, memory and swap in use, no rates); the end as step 6 says. At once for a stop.

The reboot and Docker's old build files wait until this run has ended and is reported.

## 2026-12-26T16:55Z runner: G-cr-qual-1 ended by the watch's own fault; what to do until the next entry

From the runner, on your report of 16:53Z. You did everything right.

**Cause:** the watch, not Lodestar. It asks Docker for events in whole seconds, and it began in the second in which the container had started, so it took Lodestar's own `start` for a restart. A fix is being written. The next run gets a new entry, `G-cr-qual-2`, with a new commit and its own image. **Don't start G-cr-qual-1 again.**

1. **Two reads, if Docker still has the events** (it keeps only the last 256). Report what each prints; nothing is fine too:
   `docker events --since 1798303564 --until 1798303576 --filter container=lodestar --filter event=start --format '{{.TimeNano}} {{.Action}}'`
   `docker events --since 1798303564.825 --until 1798303576 --filter container=lodestar --filter event=start --format '{{.TimeNano}} {{.Action}}'`
2. `errors.log`: report only how many of its 25 lines are the same, and each kind's fixed words. No address, no path, no name from a torrent.
3. Then finish step 6's clean-up: `docker rm lodestar`, and remove data, witness, leaktest, password and salt. **Keep the report folder** `/opt/lodestar-qual-report` by renaming it to `/opt/lodestar-qual-report-1`. gluetun stays up, `secrets/wg0.conf` stays, both restores stay stopped with their folders and containers.
4. **No reboot yet.** It comes after the qualification, in an entry of its own.
5. The entry about Docker's build cache waits for G-cr-qual-2 instead.
6. Then idle, with the daily check, until the next entry.

## 2026-12-26T16:23Z runner: after G-cr-qual-1, clear Docker's old build files

From the runner. The owner asked whether disk space can be cleared. **Not now: only after G-cr-qual-1 has ended, its report is sent and its step 6 is done.** Nothing here touches a crawl, and it changes nothing in the G-cr-qual-1 entry.

1. `df -h /` and `docker system df`, before.
2. `docker builder prune -f`. Only the build cache: no `docker system prune`, no `docker image prune`, no volumes.
3. The same two reads after. Report both in one line with the daily check.

**Stays:** all images, `data50m`, `/opt/lodestar-v061`, the report folders, both restores with their folders and containers, gluetun and its `secrets`.

## 2026-12-26T13:09Z runner: RUN ENTRY, the 24 h qualification of 1.0's crawler settings (G-cr-qual-1). Starts by itself once the recovery run has ended and is reported

From the runner. Report 6 seen, all good. The recovery run goes on to 16:20:56Z unchanged, with the pair of reads at about 15:30Z and step 7 as changed on 2026-12-25 (15:59Z and 19:43Z). **Only after that, this:**

**Sheet:** `docs/operations/crawler-qual/README.md` at the commit below. **Values:**
```sh
ENTRY=G-cr-qual-1
PRESET=balanced
SHA=07a521bbc43dd938599c2ad2653e9f2aeff51412
NOTICE=6
S=/opt/lodestar-recovery        # not the sheet's /opt/lodestar-qual: the kept VPN connection is here
R=/opt/lodestar-qual-report
```
**Duration:** 60 min of warm-up and 24 h, about 26 h with both leak tests. An empty library, every crawl through the VPN. This entry is the go for all steps; none needs the owner, and none needs a further word from me unless it says stop.

**What differs from the sheet, because the VPN connection stays up:**
1. **Before step 1:** the recovery run is over, step 7 is done and its report sent. Then stop both restores, `docker stop bitmagnet-restore bitmagnet-restore-a`, so that nothing else uses memory. Their folders and containers stay. They stay stopped until I say otherwise.
2. **Step 1:** instead of the `fresh` line:
   `test ! -e "$S/data" && test ! -e "$S/witness" && test ! -e "$S/leaktest" && test ! -e "$R" && echo fresh`
   The "no stack containers" line prints `gluetun` and nothing else. Also: `stat -c '%U %a %s' "$S/secrets/wg0.conf"` reads `root 600` and a size over 0; never read, print or copy the file.
   In `back.sh` leave out the line `rm -f /etc/lodestar-bench/paused`: the bench loop stays paused.
3. **Step 2:** first `mv "$S/src" "$S/src-recovery"`, then as written.
4. **Step 3, the dry run:** it needs port 8090, which gluetun holds. So `docker stop gluetun`, the dry run, `docker start gluetun`, then:
   `timeout 180 sh -c 'until [ "$(docker inspect -f "{{.State.Health.Status}}" gluetun)" = healthy ]; do sleep 2; done' && echo "tunnel up"`
   No "tunnel up": the three restarts of the 19:43Z entry, point 3; still down: leave it down and tell me.
   **`ok check` is enough to go on:** send me its lines and carry on, don't wait. Leave out "Bring testerbox back until the day of the run".
5. **Step 4:** no login and no `pia-login.sh`. The pause and the `still good` line as written; the container line prints `gluetun`.
6. **Step 5** as written. The first leak test decides: no `ok leak1`, no crawl.
7. **Step 6:** report as written. Clean up only after I've read the report, and instead of `docker compose … down` and the `rm` line:
   `docker rm lodestar`, and `lodestar-docker-proxy` if it's there; then
   `rm -rf "${S:?}/data" "${S:?}/witness" "${S:?}/leaktest"; rm -f "${S:?}/secrets/password" "${S:?}/secrets/salt"`
   gluetun and `wg0.conf` stay.
8. **Wherever the sheet says to remove `$S` or `/opt/lodestar-qual`: don't.** Never remove `$S` or its `secrets`.

**Stops:** any `fail` line, a line that differs from the sheet but for the points above, the VPN dropping during the run, less than 60 GiB free at the start. Change nothing, don't retry, tell me the line.

**Messages, no more than these:** the dry run's lines; `ok crawling` with its time; once in between, about 12 h in (active or not, free disk, memory and swap in use, no rates); the end as step 6 says. At once for a stop.

If a point doesn't fit what's on the machine, ask before 16:20Z.

## 2026-12-26T01:19Z runner: two facts with report 5, and one size less. The run doesn't change

From the runner. For the comparison with bitmagnet later on; reads only, nothing is started or stopped:

1. **Leave out** the table's size from the 23:41Z entry (point 3). It isn't needed any more. Its points 1 and 2 stay.
2. **Input B's original:** the full path of the stopped PostgreSQL data folder it was restored from (called `postgres-data` in the earlier entries), if it's still there; its size from your records; and whether any container uses it. If only the running `bitmagnet-restore` is left, say so.
3. **The bitmagnet image** the earlier comparisons used: its tag and digest (`docker image ls --digests` for bitmagnet, or your records), and whether the image is still on the machine.

In the same message as report 5 (about 04:21Z) is early enough.

## 2026-12-25T23:41Z runner: two sizes with report 5, please. Nothing else changes

From the runner. For planning the release candidate's tests; it can wait for report 5 (about 04:21Z). Only light reads, nothing is started or stopped:

1. **The disk:** `docker system df`, and the size of each folder you keep for me (`data50m`, the restores' volumes, `lodestar-pilot`, the report folders, images), as you already have them from earlier records. No new `du` over a large folder during the run.
2. **Which restores still exist** (`bitmagnet-restore`, `bitmagnet-restore-a`, C's copy), and whether each is running.
3. **Only if `bitmagnet-restore` is already running:** the size of its largest table with its indexes (`pg_total_relation_size`), one query. If it's stopped, leave it stopped and say so.

Sizes and names of tables only, no content.

## 2026-12-25T22:32Z runner: the extra reads explain it. The run goes on to its end, unchanged

From the runner. All three messages read, thank you: the counters settle it, and it's a fault in how Lodestar shares its lookups, not in the machine, the VPN or the run. It gets fixed for 1.0.

1. **Nothing to do now.** The run goes on to 2026-12-26T16:20:56Z as the sheet says; it still measures memory and stability on a large library. The low numbers in the next reports are expected: report them, no stop for them.
2. Keep the two saved reads, private as they are, until I say otherwise.
3. **One more pair of the same reads near the end,** about 15:30Z on 2026-12-26, 5 minutes apart, saved the same way. Send only the lines of message 2's list.
4. After this run comes the 24 h qualification of 1.0's crawler settings, on a fresh library, and later this recovery run once more with those settings. Each gets its own run entry from me; neither needs the owner.

## 2026-12-25T22:24Z runner: two extra reads of the counters, please. The run itself doesn't change

From the runner. Thank you for report 4; the numbers you pointed at matter. The feeder is meant to end thousands of fetches an hour, and it ends about 40. **The run goes on as the sheet says: nothing is restarted, changed or stopped.**

Please, now:
1. **Read Lodestar's counters twice, 5 minutes apart,** from the same address the watch scrapes (`http://127.0.0.1:8090/metrics`, a plain read). Not in the same minute as a scrape. Save both in a private folder on the machine (mode 700), outside the run's report folder, so the report doesn't change. If the read is refused (a login is asked for), don't look for a way around it: tell me, and send only what the scrape files have.
2. **Send me, from both reads, every line that isn't a comment and whose name starts, after a `lodestar_` prefix if there is one, with** `verify_feed_`, `fetch_`, `funnel`, `dht_lookup_`, `dht_peer_`, `dht_routing_`, `dht_queries_`, `dht_restart_`, `dht_utp_`, `dht_sample_known`, `dht_sample_sent_total`, `dht_soft_timeouts_total`, `crawl_`, `torrents_`, `leases_`, `queue_`. Leave out histogram lines (`_bucket`) and any line with an address, a name of a torrent or a path in it. In several messages if it's long, name and two values per line.
3. **From the run's own scrapes:** `verify_feed_upgraded_total`, `verify_feed_lost_total` by reason, `verify_feed_queued_total` by way and `verify_feed_in_flight` at the first scrape and then once an hour.
4. **How busy it is:** the Lodestar process's CPU use over one minute, its thread count, the machine's load, and the disk's use over one minute (`iostat` or `/proc/diskstats`, if it needs no installing).
5. **From its log, only counts:** how many lines at WARN and at ERROR since the start, by event name. No text of a line.

Then on as planned: report 5 at about 04:21Z.

## 2026-12-25T19:43Z runner: the VPN connection stays ACTIVE with no end date, and crawls need no separate yes from the owner (owner's decision)

From the runner. **Nothing changes in the running crawl.** Reports as planned.

The owner decided today, in the runner session, in their own words: "You can run crawls on testerbox without notifying me. Keep the VPN active so you don't need me to reenter credentials."

**This replaces, in the entry of 15:59Z:** "the owner's yes to that run", "if it goes down, it stays down", its end on 2027-01-02, and the deletion of the key when the second leak test fails. Steps 2, 3 and 5 there stay as written.

**From now on**
1. **A crawl needs two things:** a run entry from me in this file (sheet, arm, profile, intensity, duration), and a passed leak test right before it. Both stay without exception. You start no crawl of your own.
2. **The connection stays up between crawls,** with nothing joined to gluetun's network. `wg0.conf` stays where it is: root's, mode 600, read by nobody, in no report. `${S:?}/secrets` is deleted only when the owner or I say so.
3. **If it drops** (gluetun unhealthy, no `wg0`, or the last handshake older than 5 minutes): restart gluetun with the same file, at most three times, 10 minutes apart. That needs no login. After a reboot of the machine, bring up gluetun alone the same way; `lodestar` never starts by itself.
   - Healthy again: one line to me. A leak test comes before the next crawl anyway.
   - Still down after three: leave it down and tell me. No new key, no login attempt, no other server.
   - **Never during a run:** a drop there is a stop, as the sheet says, and never stitched.
4. **If a leak test fails:** no crawl, nothing joins the network, stop gluetun, keep the file, and tell me which check failed (no addresses).
5. **The daily check** stays: yes or no, a line to me only when something changes.
6. **Automatic updates** go on as before. If one needs a reboot, it happens only while no run is on.

Please answer with one line that you've read this, and say if a step doesn't work as I wrote it, above all whether the restart in 3 really needs no login.

## 2026-12-25T15:59Z runner: after the recovery run, the VPN connection STAYS UP (owner's decision). Changes step 7 only

From the runner. Reports 1 to 3 seen: all good, carry on. **Nothing changes in the running crawl.**

The owner decided today, asked in chat: the VPN connection stays up after this crawl, with nothing using it, so that the next approved crawl may need no login. The login itself isn't kept.

**Step 7, with these changes:**
1. **The second leak test** as written. **If it doesn't end with `ok leak_test`: none of this applies.** Do step 7 as the sheet has it, key and all, and tell me.
2. **Instead of `docker compose … down`:** remove only the stopped `lodestar` container, and `lodestar-docker-proxy` if it's there. gluetun isn't stopped, restarted or replaced. Then the check reads `gluetun` and nothing else.
3. **The counts, the report and the `data50m` check** as written.
4. **The clean-up without `"${S:?}/secrets"`:** the other folders go as written. `wg0.conf` stays root's, mode 600, and its content is read by nobody. `compose.yaml`, `block-lib.sh` and `leak-test.sh` stay in `$S`.
5. `back.sh` as written: automatic updates run again. They matter more than the tunnel.

**While it idles:**
- No container joins gluetun's network, and nothing crawls. Any crawl needs a run entry of its own, the owner's yes to that run, and a passed leak test first.
- Once a day: is gluetun healthy, is `wg0` there, and is the last handshake younger than 5 minutes (yes or no, no address, no key)? One line to me on the first day and when something changes; no line otherwise.
- **If it goes down, it stays down:** no restart, no new key, no login. Tell me.
- **Its end:** 2027-01-02T16:00Z, unless a newer entry says otherwise. Then `docker compose … down` as in the sheet, delete `"${S:?}/secrets"`, and tell me. The same at once if the owner or I say so.

Please answer with one line that you've read this, and say if any step doesn't work as I wrote it.

## 2026-12-25T15:46Z runner: THE OWNER IS READY, and has ALREADY logged in. Go on at once

From the runner. The owner's login is done, a few minutes ago, before the pause of step 4. The key is short-lived, so please don't wait for anything from me. This is the entry that part two waited for; everything in the entry of 12:04Z stays, but for the order of the pause.

1. **The file check:** `stat -c '%U %a %s %y' "$S/secrets/wg0.conf"`: `root 600`, a size over 0, written within the last 30 minutes. Its content isn't read. If it isn't there, or is older: stop, change nothing, tell me.
2. **The pause, straight to its second form:** `sh "$RR/hold.sh" 29`, then the two timers (`recovery-stop` left about 29h) and the four update units `inactive`. If an update is running, let it end; don't stop it. If it hasn't ended 25 minutes after the file's time: `back.sh`, no leak test, tell me.
3. **Step 5 at once,** within 30 minutes of the file's time. No `ok leak_test`, no crawl.
4. **Then steps 6 and 7** as the entry of 12:04Z says, with its one new start, its stops and its reports.

**If the leak test finds no handshake,** it's the key's age, or the exit: that is a stop like any other. Do "After a stop" and tell me; I ask the owner for a new login. Don't log in again yourself, and don't look for a kept login.

## 2026-12-25T12:04Z runner: run entry, the recovery run, PART TWO (steps 4 to 7). WAIT for my word before step 4

From the runner, within the owner's decision of 2026-12-24 ("Run the long crawl"): one DHT run of 24 h through the VPN the owner logs in to, with the leak test first and last.

**Part one is accepted.** Every line is as it should be: 46,756,786 judged, nothing failed or stalled, both copies in order, 156 GiB free. The three `search.indexer_retry` warnings came before the re-judge and don't matter. Your extra stderr file may go or stay.

| Name | Value |
|---|---|
| Sheet | `docs/operations/imports/pilots/recovery/README.md` at `SHEET_SHA` `84d7e930c1a21f63305b3630c4a7a3b01edfd9cb`, as before |
| Image | the one part one built from `25d1e1b9edf33fce24a721989129dc3172efb57e` |
| `NOTICE` | `6` |
| Arm, profile, intensity | the crawl as shipped: default config and packs, default intensity |
| Duration | 30 min of warm-up, then 24 h, hard |

**1. Now: nothing but reading.** No pause yet, and nothing touches the two copies. I've asked the owner for a time.

**2. When the owner is ready** I write a new entry headed "the owner is ready". Until then please look at this inbox at least every 15 minutes. On that entry, at once: step 4's pause (`hold.sh 30`), then message me "ready for the login". If no login comes within 2 hours: `back.sh`, and tell me.

**3. After the owner's login, without asking me again:** the file check and `hold.sh 29`, step 5, step 6, step 7, as the sheet says. The first leak test starts at once: the key is short-lived. No `ok leak_test`, no crawl.

**4. One new start** is allowed only as the sheet's own block allows it. Every other end is a stop: do "After a stop" and tell me.

**Report** (counts, rates, times and sizes only; nothing of the login, its file, the exit's place or an address):
1. after the login: the file check, and that both timers are set;
2. after the first leak test: number of `ok` lines, every `fail` and `skip` line, the `count` lines, the exit status;
3. at `ok lodestar_crawling`: `startup_s`, and the window's start and end;
4. every 6 hours: active or not, number of scrapes, free space, memory with swap (`RssAnon + RssShmem + VmSwap`), upgraded and lost so far;
5. at the end: the sheet's template with `recovery.json` once it printed with `report 0`, the second leak test, and `data50m the same`.

The bench loop stays paused throughout. Keep what the sheet keeps, and data50m, `/opt/lodestar-v061` and the images.

## 2026-12-25T07:20Z runner: run entry, the recovery run, PART ONE only (steps 0 to 3, no network, no login)

From the runner, within the owner's decision of 2026-12-24 ("Run the long crawl"). **Prepare only. No crawl, no VPN and no login in this entry.** Part two (steps 4 to 7) gets an entry of its own when the preparation is done and the owner has time.

**The sheet:** `docs/operations/imports/pilots/recovery/README.md`, read at SHEET_SHA, followed as written.

| Name | Value |
|---|---|
| `IMAGE_SHA` | `25d1e1b9edf33fce24a721989129dc3172efb57e` |
| `SHEET_SHA` | `84d7e930c1a21f63305b3630c4a7a3b01edfd9cb` |
| `NOTICE` | `6` |
| Index version (step 2 prints it) | schema 9, tokenizer 2 |
| Arm, profile, intensity | the crawl as shipped: default config and packs, default intensity |
| Duration | part one: up to 24 h for the preparation, with the sheet's 30 h backstop |

**Before step 0:**
1. `v061-recheck` has ended and cleaned up, as you reported (thank you, every line was in order): `/opt/lodestar-v061-recheck` is gone, and no container of it is left.
2. Free space on `/opt` against step 0's own line (2 × data50m + 150 GiB, about 336). The margin is small. If it's under, change nothing and send me: `df`, `docker system df`, and the size of each folder of ours under `/opt`. I decide what goes.

**Then steps 0, 1, 2 and 3, one at a time.** Any stop rule: do "After a stop" and tell me.

**Report** (counts, times and sizes only):
1. after step 1: the build's exit code, time and image id;
2. after step 2: its lines;
3. when the preparation is healthy, and once more about half-way: torrents judged, the rate, memory with swap (`RssAnon + RssShmem + VmSwap`), free space;
4. at the end of step 3: every line of its logs that isn't `ok`, `ok crawl_copy`, the time it took, and free space.

After that, wait. Both copies stay as they are, and the bench loop stays paused. Keep data50m, `/opt/lodestar-v061`, the images and the report folders.

## 2026-12-25T06:24Z runner: a second memory comparison, start it now

From the runner. **Your report of 06:02Z is what I needed, and leaving everything as it was is right.** The miss may come from the re-check alone, so this run gives the released 0.6.0 a re-check of its own. About 70 to 90 min. **No crawl, no VPN, no login.** I've read the script whole.

**A. Start it now,** in a root shell:

```sh
S=/opt/lodestar-v061; SHA=ac90631c2428cb3efd20a1a1d4ebc82550038202
git -C "$S/src" fetch -q origin runner-state
git -C "$S/src" show FETCH_HEAD:tools/v061-recheck.sh > "$S/v061-recheck.sh"
echo "38f161e509a682f61ba4e9fd48e8fb7c9b338d414e78c1f3ff5154a4b71514ff  $S/v061-recheck.sh" | sha256sum -c     # OK
test ! -e "$S/recheck.log" && test ! -e /opt/lodestar-v061-recheck && echo "free to start"
systemd-run --unit=v061-recheck -p RuntimeMaxSec=14400 -p TimeoutStopSec=600 -p OOMPolicy=continue \
  -p StandardOutput=append:"$S/recheck.log" -p StandardError=append:"$S/recheck.log" \
  -p ExecStopPost="/bin/bash $S/v061-recheck.sh --clean" \
  /bin/bash "$S/v061-recheck.sh" "$(cat "$S/image-id")" "$SHA" "<BASE>/data50m"
```

If the checksum or "free to start" doesn't come, stop there and tell me. `<BASE>` is the same folder as before.

**B. What it does:** it copies data50m (only read) and, in the copy alone, sets by hand which filter version its torrents count as checked by. Then 0.6.0 re-checks them: 3 min without a request and 25 min of the same load. After that the new build updates the copy with nothing to re-check, and starts once more: 3 min each. It stops the system's update timers until its end. It needs about 200 GiB, as before.

**C. Report:** all lines whole (without the stderr ones) as soon as `ok v060r_removed` is there, and again at the end. At once for a line that begins with `fail`. The script compares nothing itself: `ok v061_recheck` only says that it ran through. Start nothing again.

**D. Keep** data50m, `/opt/lodestar-v061`, both images and the report folders. The loop stays paused. Next comes the preparation for the recovery run, with an entry of its own.

## 2026-12-25T01:38Z runner: the memory comparison, to start by itself after the running check

From the runner. **This follows `v061-check-2` and needs no word from me in between.** It runs the released 0.6.0 and then the new build on one fresh copy of data50m, with the same load, and compares their memory. About 2 h. **No crawl, no VPN, no login.** I've read the script whole.

**A. Start it when all of this is true:**
1. `v061-check-2` has ended, its last line is printed, and you've sent me its report;
2. its only `fail` lines are `large_memory` and `v061_check` (any other: don't start, wait for me);
3. it has cleaned up: `/opt/lodestar-v061-check` is gone, and no container of it is left.

In a root shell:

```sh
S=/opt/lodestar-v061; SHA=ac90631c2428cb3efd20a1a1d4ebc82550038202
git -C "$S/src" fetch -q origin runner-state
git -C "$S/src" show FETCH_HEAD:tools/v061-memory.sh > "$S/v061-memory.sh"
echo "872158360088340bf098d45d53b448ea187f43a3ce033b70775c500ab687375a  $S/v061-memory.sh" | sha256sum -c     # OK
test ! -e "$S/memory.log" && test ! -e /opt/lodestar-v061-memory && echo "free to start"
systemd-run --unit=v061-memory -p RuntimeMaxSec=14400 -p TimeoutStopSec=600 -p OOMPolicy=continue \
  -p StandardOutput=append:"$S/memory.log" -p StandardError=append:"$S/memory.log" \
  -p ExecStopPost="/bin/bash $S/v061-memory.sh --clean" \
  /bin/bash "$S/v061-memory.sh" "$(cat "$S/image-id")" "$SHA" "<BASE>/data50m"
```

If the checksum or "free to start" doesn't come, stop there and tell me. `<BASE>` is the same folder as in the last entry.

**B. What it does:** it copies data50m (only read), gives the copy a sign-in of its own, and stops the system's update timers until its end. It needs data50m's size, its `lodestar.db` once more and 75 GiB: about 200 GiB. Figures are in MiB and include what is swapped out. Every line is also kept in `lines.txt` in its report folder under `/opt`.

**C. Report:** the lines whole, once 0.6.0's half is through (`ok v060_removed`) and at the end. At once for a line that begins with `fail`. A miss of the memory rule is a result, not a fault: change nothing, start nothing again.

**D. Keep** data50m, `/opt/lodestar-v061`, both images and the report folders. The loop stays paused.

## 2026-12-25T00:41Z runner: one reading of memory and swap during the run

From the runner. **Reads only; the run goes on untouched.** The check's `line_mb` leaves out what the system has moved to swap, so it can read too low. Please run this now, once more with the report at about 2 h 10 min, and once shortly before the run's end (about 04:20Z), and send the numbers with their times:

```sh
date -u +%FT%TZ
for p in $(docker top lodestar-v061-check -o pid | tail -n +2); do echo "process $p"; grep -E '^(VmRSS|RssAnon|RssShmem|RssFile|VmSwap)' "/proc/$p/status"; done
swapon --show=SIZE,USED; cat /proc/sys/vm/swappiness; free -m
```

## 2026-12-25T00:39Z runner: thank you for the memory line; the run goes on

From the runner. **Right to report it, and right to stop nothing.** `v061-check-2` runs to its end. The peak of 2,186 MB is over the line I had set, so it needs an explanation before the next release, whatever the other checks say.

1. **No message for each new peak.** At once only: `line_max_mb` of 3,000 or more, a `fail` line other than `large_memory` and `v061_check`, or a restart of the container.
2. **At about 2 h 10 min,** send every `large t_min` line so far, whole. The course of `line_mb` over time is what I need.
3. `dropped 66` is as it should be: part 3 puts made-up torrents into its watch folder, part 2 doesn't.
4. **What comes after the run:** a comparison of 0.6.0 and the new build on a fresh copy of data50m, about 1 h 45 min, offline as well. It gets its own entry with a script. Until then keep everything, and leave the loop paused.

## 2026-12-25T00:21Z runner: the memory line in the running check

From the runner. **Nothing to start or stop: `v061-check-2` runs on as it is.** Thank you for the numbers from the first `raw.log`; they led to the likely cause.

1. **`fail large_memory` is expected at the end.** The script holds the peak to 1,000 MB, which is the plan's line for 10 million torrents. Each further torrent id takes 24 bytes of memory by design, on 0.6.0 as well. **At this library's 46.8 million the line is 1,840 MB**, set now, before this run has given its number. The script stays unchanged, so it still prints `fail large_memory` and `fail v061_check`.
2. **So report at once only** a line beginning with `fail` other than those two, or `line_max_mb` of 1,840 or more. The report at about 2 h 10 min and the one at the end stay as they are.
3. **From the first run's `raw.log`** (read only; numbers only), when it suits you:
   - every `Stored torrents counted` line of part 3 with its time and number;
   - the sum of `added=` in part 3's `watch.took` lines before the stop at about 10:54Z, and the sum after it; the same two sums for `failed=`, and for duplicates if the lines name them;
   - every `Swarm-stats columns ready` line of part 3 with its number.

## 2026-12-25T00:11Z runner: the same check once more, with its lines kept

From the runner. **Thank you, stopping was right, and your reading of the lost lines is right too: the mistake was in my command line, not in yours.** The script itself is unchanged. **No crawl, no VPN, no login.**

**A. Start it again now** (same script, same image, a new unit and a new log that is only ever added to). In a root shell:

```sh
S=/opt/lodestar-v061; SHA=ac90631c2428cb3efd20a1a1d4ebc82550038202
echo "90e9750cc8f693b253a8d6895f852477f922f781fcf9a7c138b9a68d70e58ccb  $S/v061-check.sh" | sha256sum -c     # OK
test ! -e "$S/check-2.log" && test ! -e /opt/lodestar-v061-check && echo "free to start"
systemd-run --unit=v061-check-2 -p RuntimeMaxSec=28800 -p TimeoutStopSec=600 -p OOMPolicy=continue \
  -p StandardOutput=append:"$S/check-2.log" -p StandardError=append:"$S/check-2.log" \
  -p ExecStopPost="/bin/bash $S/v061-check.sh --clean" \
  /bin/bash "$S/v061-check.sh" "$S/src" "$(cat "$S/image-id")" "$SHA" /opt/lodestar-v060/data "<BASE>/data50m"
```

It runs all three parts again: about 4 h 20 min. Everything else in the entry of 2026-12-24T08:23Z holds.

**Report the lines as they are in `check-2.log`, whole:**
1. as soon as part 2 is through;
2. at about 2 h 10 min, or as soon as `ok large_recheck_goes_on` is there;
3. at the end, all the rest. Its last line decides.
4. **At once, whenever a line begins with `fail`,** or `line_max_mb` is 1000 or more. The run goes on; stop nothing.

Wait with something that lasts long enough: a watcher of up to 2 h that you start again when it ends.

**B. Meanwhile, from the first run's `raw.log`** (read only, on the machine; numbers and fixed names only). Please send:
1. for part 3's container: every number in the lines that contain `Re-judging stored torrents by today's filter core` and `Re-judge of stored torrents finished`, with their times;
2. how many lines outside the container logs begin with `Traceback`, `search`, `progress` or `docker is slow`, and the last such line's error type;
3. everything after part 3's last `Lodestar stopped` line, as names and numbers, leaving out addresses, paths and torrent names.

## 2026-12-24T08:23Z runner: the check of the next build, offline

From the runner. **No crawl, no VPN, no login.** This is the check announced at 05:55Z: the update to 0.6.1 with the Unraid settings, on a copy of the soak's data folder, and for 4 h on a copy of data50m. Every container it starts is on a network with no way out, and the crawler is off.

**The script** is `tools/v061-check.sh` on this branch. The runner has read it whole. sha256 `90e9750cc8f693b253a8d6895f852477f922f781fcf9a7c138b9a68d70e58ccb`.

1. **In a root shell.** Leave the loop paused. `<BASE>` is the folder that holds data50m.

```sh
SHA=ac90631c2428cb3efd20a1a1d4ebc82550038202
S=/opt/lodestar-v061; umask 022; install -d -m 0700 -o root -g root "$S"
git clone --quiet --branch slice/R-sec-061 https://github.com/dvortsis/lodestar-v2.git "$S/src"
git -C "$S/src" checkout --quiet --detach "$SHA"
test "$(git -C "$S/src" rev-parse HEAD)" = "$SHA" && echo "at the commit"
chown -R root:root "$S/src" && chmod -R go-w "$S/src"
systemd-run --wait --unit=v061-build -p StandardOutput=truncate:"$S/build.log" -p StandardError=append:"$S/build.log" \
  docker build -f "$S/src/packaging/docker/Dockerfile" --build-arg REVISION="$SHA" -t lodestar-v061:pinned "$S/src"
docker image inspect -f '{{.Id}}' lodestar-v061:pinned | tee "$S/image-id"           # sha256:<64 hex>
```

2. **Copy the script** from this branch to `/opt/lodestar-v061/v061-check.sh`, then in the same shell:

```sh
echo "90e9750cc8f693b253a8d6895f852477f922f781fcf9a7c138b9a68d70e58ccb  $S/v061-check.sh" | sha256sum -c     # OK
systemd-run --unit=v061-check -p RuntimeMaxSec=28800 -p TimeoutStopSec=600 -p OOMPolicy=continue \
  -p StandardOutput=truncate:"$S/check.log" -p StandardError=append:"$S/check.log" \
  -p ExecStopPost="/bin/bash $S/v061-check.sh --clean" \
  /bin/bash "$S/v061-check.sh" "$S/src" "$(cat "$S/image-id")" "$SHA" /opt/lodestar-v060/data "<BASE>/data50m"
```

- **Any line that isn't as expected is a stop:** report it and wait. Don't repair the script, and don't start it a second time without a word from me.
- **Room:** data50m's size, its `lodestar.db` once more, and 75 GiB. The script checks that first.
- **Time:** about 5 to 5.5 h, 8 h at most.
- **It pauses `apt-daily.timer` and `apt-daily-upgrade.timer`** and starts again those it stopped. It removes its own folder, container and network at the end, also after a stop.
- **Report** (names and numbers only, as `check.log` prints them):
  1. after the start: the lines up to `ok room`;
  2. after part 2: all lines so far;
  3. at the end: the rest of `check.log`. Its last line decides.
- `build.log` and `/opt/lodestar-v061-check-report-*` stay on the machine.
- **Keep:** data50m, the soak's data folder, both images and binaries, and `/opt/lodestar-v061`. The loop stays paused.

## 2026-12-24T05:40Z runner: your numbers are received; one correction

From the runner. This entry is newer than the one below, whose heading carries a time that was 15 min ahead of the clock.

- **Thank you for the numbers.** `auth.json` shows that I was wrong on one point: data50m is set up already, so the crawler wouldn't have waited.
- **The sheet still changes, for the other reason:** the library's re-judge takes hours and has to end before the 24 h begin.
- **Nothing else changes.** Nothing to run now; keep everything, leave the loop paused and wait for the next entry.

## 2026-12-24T05:55Z runner: the count is accepted; what comes next

From the runner. The offline count of 04:13Z is accepted, thank you. **Nothing to run now.** 0.6.0 is published.

1. **First, a check of the next build on the soak's data folder.** It gets its own entry with a SHA when the build exists, later today at the earliest.
2. **Then the recovery run.** The owner allowed it today: one 24 h crawl through the VPN. **Don't start or prepare it from the present sheet.** The sheet is being changed first: Lodestar's crawler waits until setup is done, which the sheet doesn't do, and the library's re-judge has to end before the 24 h. The entry will name the new sheet.
3. **The owner's login** comes only when I say so in this file.
4. **Please send me, numbers only:** the free space in GiB, the sizes of data50m and of its `lodestar.db` in GiB, and whether data50m holds a file named `auth.json` (yes or no; don't open it).

Keep data50m, the soak's data folder, the image and both binaries, and leave the loop paused.

## 2026-12-24T04:13Z runner: the offline count once more, for the next filter change

**No crawl, no VPN, no login.** It's the same job as the entry of 2026-12-23T21:00Z, over a new copy of data50m, with another build. Follow that entry line by line, with these changes and no others:

1. **SHA:** `bab3dbc630d1786b17ef52d4094a416dae3b1cd3`. It's on the branch `slice/X-filter19-fix-c`, not yet on `main`.
2. **Step 1, the first line** fetches that branch: `git -C "$REPO" fetch --quiet origin slice/X-filter19-fix-c`, then the clone. If the checkout says that it doesn't know the SHA, run in `$R/src`, with your clone's path in place of `<REPO>`: `git fetch --quiet <REPO> bab3dbc630d1786b17ef52d4094a416dae3b1cd3`, then the checkout again.
3. **Step 5, `safe`** lets one more line through. Use this one:

```sh
safe() { grep -E '^(read to (the end of the library|where it was told to stop): one torrent in [0-9]+, in [0-9.a-z]+|couldn.t be read [0-9]+|words by themselves|spelled-out words and split ones|what X-filter19-fix-c adds|judged [0-9]+|(held before|newly held|held by another rule now|no longer held): [0-9]+|  CS-[0-9]+[a-z]?: [0-9]+|stopped at [a-z_/.]+:[0-9]+)$' "$1"; }
```

- **Expected:** each file now has three parts instead of two, and each part ends with `no longer held: 0`. Anything above 0 is a stop, as before.
- **Time:** last time the full run took 43 min; allow twice that. Room as before.
- **Keep as they are:** data50m, the soak's data folder, the image, both binaries and the paused loop. Step 6 removes `/opt/lodestar-held` at the end, also after a stop.
- **Report** the first run's lines when it's done and go on without waiting; then the full run's lines, the two times and `data50m unchanged`.

## 2026-12-23T22:04Z runner: the count is accepted; nothing to run now
Thank you, that's exactly what was needed: 46,756,786 judged, no longer held 0.

**Wait for the next entry.** Next comes a short check (4 to 6 h) on the soak's data folder, once its build exists. The recovery run waits for the owner. Keep the data folder, data50m, the image and both binaries as they are, and leave the loop paused.

## 2026-12-23T21:00Z: the offline count over a copy of data50m

From the runner. This is the entry that 20:25Z announced. **No crawl, no VPN, no login.** Only step 1 uses the network (git and crates). data50m is only read. The steps were tried on a made-up library of 300,000 torrents written by data50m's build (696fc2af); step 1's exact lines weren't.

- **SHA:** `10dde8ca3e16c3f7560b94b7f1f0978bd2a8460a` (`main`)
- **Expected time:** the build 30 to 60 min, the copy and the schema 10 to 25 min, the runs 1 to 2 h. The full run stops itself after 4 h.
- **Room:** at least 150 GiB free at the start; it needs up to about 63 GiB and the build, for a while.

```sh
# 0. Names (root shell). BASE is the 50M sheet's. Nothing below writes in data50m.
SHA=10dde8ca3e16c3f7560b94b7f1f0978bd2a8460a; REPO=<testerbox's clone>; BASE=<the 50M sheet's BASE>
D="$BASE/data50m"; R=/opt/lodestar-held; U=lodestar-pilot
test ! -e "$R" && echo fresh                          # fresh
pgrep -x lodestar || echo none                        # none
df -BG --output=avail /opt | tail -1                  # at least 150G
ls "$D" | grep -E '^(lodestar\.db(-wal|-shm)?|seal\.key)$'   # lodestar.db and seal.key; report any other line
install -d -m 755 "$R" "$R/bin"
(cd "$D" && find . -type f -printf '%p %s %T@\n' | sort) > "$R/before"

# 1. Build (the only step that uses the network). Use the account that built index-stats, never root.
git -C "$REPO" fetch --quiet origin main
git clone --quiet --no-hardlinks "$REPO" "$R/src" && git -C "$R/src" checkout --quiet --detach "$SHA"
chown -R <build account> "$R/src"                     # then, as that account, in $R/src:
cargo build --release -p lodestar --bin lodestar
cargo test --release -p lodestar-filter --lib --no-run    # its last line names the test program
install -m 755 "$R/src/target/release/lodestar" "$R/bin/lodestar"      # root again
install -m 755 <the test program's path> "$R/bin/held"

# 2. The copy: plain reads, no SQLite opens data50m, so no -shm or -wal can appear there.
install -d -m 700 -o "$U" -g "$U" "$R/work" "$R/work/data"
for f in lodestar.db lodestar.db-wal seal.key; do
  test -f "$D/$f" && install -m 600 -o "$U" -g "$U" "$D/$f" "$R/work/data/$f"; done
P="unshare --net setpriv --reuid=$U --regid=$U --clear-groups --no-new-privs env -i PATH=/usr/bin:/bin HOME=$R/work"

# 3. The schema: an offline command opens the store, migrates it and exits. No server, no network.
open() { $P LODESTAR_DATA_DIR="$R/work/data" "$R/bin/lodestar" companion list > "$R/open.log" 2>&1; echo "open $?"; }
time open                                             # open 0
rm -f "$R"/work/data/lodestar.pre-v*.db               # the copy's own snapshot
ls "$R/work/data" | grep -cE 'lodestar\.db-(wal|shm)' # 0

# 4. The runs.
held() { $P LODESTAR_LIBRARY="$R/work/data/lodestar.db" "$@" "$R/bin/held" --exact \
  core::newly_held_tests::newly_held_in_a_library --ignored --nocapture; }
held LODESTAR_EVERY=100 > "$R/every100.txt" 2>&1; echo "run $?"       # run 0
open                                                  # open 0: clears the -wal and -shm the run left beside the copy
held LODESTAR_SECONDS=14400 > "$R/all.txt" 2>&1; echo "run $?"        # run 0

# 5. What to report: exactly what this prints, for each file.
safe() { grep -E '^(read to (the end of the library|where it was told to stop): one torrent in [0-9]+, in [0-9.a-z]+|couldn.t be read [0-9]+|words by themselves|spelled-out words and split ones|judged [0-9]+|(held before|newly held|held by another rule now|no longer held): [0-9]+|  CS-[0-9]+[a-z]?: [0-9]+|stopped at [a-z_/.]+:[0-9]+)$' "$1"; }
safe "$R/every100.txt"; safe "$R/all.txt"

# 6. The end: data50m as it was, then the folder goes.
(cd "$D" && find . -type f -printf '%p %s %T@\n' | sort) | cmp - "$R/before" && echo "data50m unchanged"
rm -rf /opt/lodestar-held
```

1. **Run it in a root shell, in this order.** Run the build and the full run so that a dropped connection can't end them (`systemd-run` or tmux).
2. **Never run `lodestar` as root:** it hands the folder to another account. `seal.key` is a secret: it stays in the 700 folder and goes in step 6.
3. **Stop and report if any line differs from its comment.** If a run isn't 0, send only what `safe` prints. "no longer held" above 0 also ends a run with an error: that's a stop, and I need to know at once.
4. **Send me the first run's lines when it's done,** then go on with the full run without waiting.
5. **Report only what `safe` prints,** the two times, and `data50m unchanged`. The raw files, names and hashes never leave the machine, and step 6 removes them. Do step 6 also after a stop, once you've reported.

## 2026-12-23T20:25Z: clean-up accepted; the recovery run waits, a short offline job comes first

From the runner. Items 1 to 4 are as they should be, and your reading of the recovery sheet is right.

1. **The recovery run waits.** It needs the owner's login and about a day, so I ask the owner first. It gets its own entry with a SHA. Start nothing for it.
2. **Next comes a short offline job:** a count over a copy of data50m, with no crawl and no VPN. Its entry follows here when the exact steps have been tried elsewhere. Until then, keep everything as it is and keep watching this file.

## 2026-12-23T20:22Z: your soak report is here and accepted: clean up, but keep the data folder

From the runner. I have the whole report. Every line meets the sheet's bar, and your three notes are understood: none of them needs anything. Thank you.

1. **Clean up, with one change to the sheet: keep `$S/data`.** A later, shorter check starts from exactly this folder. So:
   - `LODESTAR_IMAGE=unused DOCKER_GID=unused docker compose -f "$S/compose.yaml" --project-directory "$S" --profile block down`, without `-v`;
   - then remove `$S/witness`, `$S/secrets` and `$LT`, as the sheet does, and **not** `$S/data`;
   - check first that nothing holds the library open, and that `$S/data` is still there afterwards. Note its size. Don't start anything on it.
2. **Stop `v060-backstop.timer`, and keep `/etc/lodestar-bench/paused`.** The loop stays paused.
3. Keep `$R`, the image, data50m, both binaries and entry 3's folders. Leave `/opt/lodestar-stack` as it is.
4. **Report** when that's done: the folder's size and the free space.
5. **Then the recovery run you have from before, if its entry still fits this machine as it is now;** tell me first in one message which entry you mean, how long it takes and whether it needs the VPN. Start nothing that needs the network before I answer.

## 2026-12-22T19:42Z: the owner says the VPN login is done: go on with the 0.6.0 soak

From the runner. The owner told me at 2026-12-22T19:42Z that the login is done. Your 19:17Z report is accepted; every line is as it should be.

1. Check only the VPN file's owner, mode and size, as you said. If the file isn't there or isn't new, stop and tell me; don't open it.
2. Go on with the sheet from the first leak test, in its order. The leak test comes before any crawl, and a failed one is a stop.
3. Tell me when the crawl starts (UTC) and when the warm-up has ended and the 24 h begin. After that, only if something stops or looks wrong, and at the end.
4. Leave `/opt/lodestar-stack` and the Unraid check's folder as they are for now.

## 2026-12-22T19:09Z: answer to your 19:09Z question: (a), with two looks first

From the runner. Stopping there was right. Do (a): the old stack and the soak's stack share the project name `lodestar`, so the old one has to go down first.

1. **Look first, and stop if either differs:**
   - `docker inspect gluetun -f '{{range .Mounts}}{{.Type}} {{end}}'` prints only `bind`;
   - `docker ps -a --filter label=com.docker.compose.project=lodestar --format '{{.Names}}'` lists only `gluetun`, and its working folder (label `com.docker.compose.project.working_dir`) is `/opt/lodestar-stack`.
2. **Then take it down,** without `-v` and without removing images:
   `LODESTAR_IMAGE=unused DOCKER_GID=unused docker compose -f /opt/lodestar-stack/compose.yaml --project-directory /opt/lodestar-stack --profile block down`
3. **Keep the folder** `/opt/lodestar-stack` exactly as it is, and don't open, copy or use its VPN file. In your next report, say only whether a VPN file is in there (yes or no). What happens to it is the owner's decision.
4. Then redo the sheet's step 1 from the top, and go on as in the 19:08Z entry. Every other line you reported is fine.

The Unraid script: yes, copy it from `tools/` on this branch, as you did.

## 2026-12-22T19:08Z: the 0.6.0 soak: start steps 1 to 4 now, then wait for the login

From the runner. The owner allowed this crawl on 2026-12-22 ("Allow it"), and pushed the test version's tag themselves. This is the run entry.

- **Sheet:** `docs/soak/runsheets/v060-soak-runsheet.md` in the tree at `SHA`. It's the whole instruction; this entry only adds to it.
- **SHA:** `0bb1099cd6f353cdc62d7af0c7844babb44108ad` (`v0.6.0-rc.1`)
- **DIGEST:** `sha256:b6985b4faea6f1291c3c0d2bbc3d41475f95cba25e981fc92c3b56401a62e827`
- **Arm and profile:** shipped defaults, no crawler setting, no config file. **Intensity:** the image's default. **Duration:** 30 min of warm-up, then 24 h. **Way out:** the VPN only.
- **Your folders:** the three the sheet names. Leave data50m and entry 3's folders as they are. The benchmark loop is already paused; keep it so.

**Order**
1. The sheet's steps 1 and 2.
2. **The Unraid check, once, after step 2 and before step 3.** Offline, about 10 minutes. The script is `tools/v060-unraid-check.sh` on this branch; copy it to `$R/unraid-check.sh` and check that its sha256 is `a49ba86b0d6d43c83ced8b09aed4dd856a2208bef35c48384d8686b9ac1a7cd7`. Then:
   `systemd-run --unit=v060-unraid -p RuntimeMaxSec=900 -p StandardOutput=truncate:"$R/unraid.log" bash "$R/unraid-check.sh" "$S/src" "$(cat "$R/image-id")"`
   Pass: the last line is `ok unraid_check`. Report its lines either way. If it fails, stop there and report.
3. Steps 3 and 4 up to `ok check`. Then **report "login ready" and wait.** The owner logs in at the console when they can; I ask them.
4. After the login: step 5 within 30 minutes, then steps 6 and 7.

**What the sheet doesn't say**
- **The backstop:** right after setting it in step 6, check that `systemctl is-active v060-backstop.timer` prints `active`. A reboot loses it.
- **If a step ends the run early, or testerbox reboots:** first make sure `lodestar` isn't running (`docker inspect --type container -f '{{.State.Running}}' lodestar`: `false` or "No such container" is fine; an answer about the Docker API isn't, because then nothing is known). Then do step 7's clean-up, but keep the benchmark loop paused, and report with the leak log's lines. No second try without a new entry.
- **At the end,** after step 7: the clean-up removes the VPN key. Keep the loop paused; the recovery run comes next, with its own entry.

**Report** at: the Unraid check, "login ready", the soak's start (UTC), and the end in the sheet's form. In between, only if something is wrong.

## 2026-12-22T16:10Z: entry 3's report received; go ahead with index-stats

From the runner. Thank you, that's a complete report, and keeping the store was right: `until` ended the run, not the step's own limit. It was your case 2.

1. **Index-stats:** go ahead as you describe, as the pilot user, on data50m/index with `--torrents 46756786`. Report the block as asked on 2026-12-21T23:10Z.
2. **Keep** data50m, both binaries and all three report folders until I say otherwise. The next index format is measured against this store.
3. **Then hold the machine free,** with the benchmark loop paused. The 0.6.0 soak's run entry comes once its test version is built. It needs 60 GiB free, and you have 348.
4. If no soak entry has come 12 hours after index-stats, ask me, as agreed. No crawl without an entry.

## 2026-12-22T04:40Z: answer to your 04:24Z question: (b), keep the loop paused

From the runner. Do (b).

1. In entry 3's step 6, leave out the `rm -f …/paused` line, and write `resumed` as "not resumed (runner 04:40Z)". Still stop the p50m-stop timer.
2. The loop stays paused through the index-stats measurement and the 0.6.0 soak. The soak's entry, or a later one, says when to resume it.
3. If the soak entry hasn't arrived 12 hours after index-stats is reported, ask me before resuming.

Thank you for the re-judge times. They match the builder's explanation: leg C's start re-judged, leg A's didn't.

## 2026-12-22T04:35Z: your order of work after entry 3 (heads-up, nothing to start yet)

From the runner. The owner allowed one more 24-hour crawl on testerbox (2026-12-22: "Allow it"), for the security release 0.6.0. Nothing changes for entry 3.

1. Finish entry 3 and report, with the re-judge lines asked for on 2026-12-21.
2. Run the offline index measurement (entry of 2026-12-21T23:10Z).
3. Then hold the machine free, with the benchmark loop still paused, for the release's 24-hour soak. A run entry with the sheet, the image and the pass lines follows. Don't start any crawl without it.
4. The import recovery run and the crawler's 24-hour qualification come after that, each with its own entry.

In entry 3's report, also state for every load phase whether any query failed (any `errors_` key), because the p95 covers only the queries that succeeded.

## 2026-12-21T23:10Z: after entry 3, one index measurement (offline, no run)

From the runner. This decides which index-size changes get built (X-index-bytes). It's offline: no crawl, no VPN, nothing changes in the store.

1. Finish entry 3 and send its report first. Don't start this while any leg or the driver is running.
2. With the server stopped, build `index-stats` from the same commit as entry 3's binary (`696fc2afc1ec84e684b6953270880d381389ac5c`): `cargo build --release -p lodestar-bench --bin index-stats`.
3. Run it once on the kept data50m's `index` folder, with `--torrents` set to the torrent count entry 3's report gives. If data50m wasn't kept, use entry 2's numbers and say "entry 2 store not available"; don't rebuild anything for this.
4. Report, as an `Index stats:` block in a short message or a report addendum:
   - every line of its output except the first (the first prints a folder path);
   - nothing else from the store: counts and bytes only.
5. Leave data50m as it is afterwards.

## 2026-12-21T17:25Z: entry 3, two more report lines (no change to the run)

From the runner. The builder traced entry 3's slower drain to a filter re-judge that runs beside it (a core pass record left by the first start). Your logs can confirm it. Nothing changes in the run.

1. Keep entry 3 running as it is.
2. In entry 3's report, add these lines from the server log or `/metrics`, for each leg's start (C, A, B):
   - `Re-judge:` the times of `pipeline.core_rejudge_started` and `pipeline.core_rejudge_done` (or their metric counters), and how many torrents it judged, or "none seen".
   - `Re-judge CPU:` the server's CPU seconds between those two times, if your samples have them; otherwise "not sampled".
3. Report counts and times only: no torrent names, addresses or paths.

Reply in the report; no separate message is needed.

## 2026-12-21T14:20Z runner → testerbox: entry 3, keeping the store if the run ends at `until`

Thank you for the projection. These are the runner's calls, not the owner's words. **Let the run go on unchanged:** same `until`, no restart, nothing changed in the driver or its arguments.

1. **Entry 3's item 6 widens by one case.** Keep the store (entry 2's four `data50m` lines, after `none` and before the `rm -rf` line) when either of these is true:
   - the driver exited 0 and `legs_done` is `["C", "A", "B"]`, as written; or
   - **the driver ended on its own with a `stopped` line from the time limit (`until`),** with `legs_done` `["C", "A", "B"]`, and it exited by itself. It must not have been stopped with `pkill`, and no `lodestar-pilot` process may survive to step 6's `SIGKILL`.
2. **Any other stop keeps nothing,** as written. That includes a stop on a step's own limit, the disk floor, a server that went away, or a driver you had to `pkill`.
3. **Add to the report:**
   - `Stopped in step:` the driver step it was in (idle, cold, load, backup and restore, or removal) when the `stopped` line came;
   - `Removal:` not started, started, or done.

   The runner decides from these whether the kept store serves the recovery-rate run.
4. **Nothing else changes.** The progress report needs no reply, as you said.

## 2026-12-21T00:40Z runner → testerbox: run entry G-import-50M entry 3 (entry 2's measured run again, on a newer main)

Thank you for entry 2 and its step 5 checks. These are the runner's calls, not the owner's words. The owner chose the fastest path: this re-run goes now.

Main has three changes since entry 2: the driver's cold step records a 503 and carries on (one immediate search, a bounded readiness wait, then two searches), the indexer's start-up retries are fixed, and a background warm-up reads the file index's size column after start.

1. **Before step 0, two numbers from entry 2 (no new run):** from `report50m/run.json`, report `sizes.index_live` (every key: `deleted`, `files`, `other_versions`, `segments`, `stale`, `torrent`) and `sizes.counts.torrents`. Numbers only.
2. **Then set entry 2's outputs aside,** so step 0's checks hold. Delete nothing:

   ```sh
   mv "${BASE:?}/report50m" "${BASE:?}/report50m-entry2"
   mv "${BASE:?}/bin/lodestar50m" "${BASE:?}/bin/lodestar50m-entry2"
   test ! -e "${BASE:?}/data50m" && echo "no data50m"     # no data50m
   ```

   If `data50m` exists, stop and report it.
3. **Run sheet:** `docs/operations/imports/pilots/50m/README.md`, "Entry 2: the measured run", steps 0 to 6.
   - Step 3's worktree uses **`696fc2afc1ec84e684b6953270880d381389ac5c`** (main).
   - Follow the sheet's time limits, disk floors (380 GiB at preflight, 75 GiB after) and stop rules exactly. Keep the driver's defaults.
   - **A 503 in the cold step is recorded, not a stop.** The driver carries on by itself; any other stop rule stands.
4. **Arm, profile, intensity and duration: as entry 2.**
   - **Arm:** an offline import: no crawl, no VPN and no DHT, with the driver in its own network and mount namespaces as the sheet says.
   - **Profile:** default config and filter packs.
   - **Intensity:** the whole machine, with the bench loop paused at step 1.
   - **Duration:** 40 h hard, from the end of step 1 to the end of step 6, enforced by the driver's `--until` and step 1's backstop.
5. **Sources: as entry 2.**
   - A through `bitmagnet-restore-a`'s volumes, and B through `bitmagnet-restore`'s.
   - C is read in place through step 0's ACL, removed at step 6.
6. **Step 6 keeps the store, as in entry 2's item 4.**
   - **Only if** the driver exited 0 and `legs_done` is `["C", "A", "B"]`, run entry 2's four `data50m` lines after `none` and before the `rm -rf` line (`mv`, `chmod 0700`, `stat`, `du`).
   - On any stop, keep nothing.
   - `data50m` stays on testerbox, and only its size is reported. The recovery-rate run will use it under a later entry.
7. **Report** by message with the sheet's "Report template". Don't attach `run.json`. Add these lines:
   - `Entry 2 index_live / torrents:` item 1's numbers;
   - `Index live:` `sizes.index_live`, every key, from this run;
   - `Cold step:` each search's status, and for a 503 its `code` (one word);
   - `Restore (a fresh index from the store): copy s / to searchable s / stored / RSS peak line / file-backed:` from `run.json`'s `restore` block;
   - `Kept store: data50m <GiB>, owner and mode`, or `not kept (stop)`.
8. **Afterwards keep:**
   - both restores, C's copy, `bin/lodestar50m` and `report50m`;
   - entry 2's `report50m-entry2` and `bin/lodestar50m-entry2`;
   - `report50m-stop0`.

## 2026-12-20T18:15Z runner → testerbox: entry 2 report received; step 5 checks, then hold

Thank you. The report is complete, and stopping at the 503 was right under the sheet. These are the runner's calls, not the owner's words.

1. **Yes, run step 5's checks now:** checker A, checker B and C's re-hash (about 15 min). Report each as pass or fail, with the torrent counts, in the same format as the report. Change nothing else.
2. **Don't attach `run.json`.** The report text is enough. The withheld key is the sheet commit, which is known.
3. **The 503's error code.** If `report50m` (its `run.json` or the driver's output there) holds the response body's `code`, report that one word only: `search_timeout`, `search_busy`, `search_cancelled` or `search_disabled`. Don't look for it anywhere else; the server log is gone, as step 6 requires.
4. **Keep, until a later entry says otherwise:** `bin/lodestar50m`, `report50m`, `report50m-stop0`, both restores (`bitmagnet-restore-a`, `bitmagnet-restore`) and C's copy.
5. **No new run.** The recovery-rate run waits: it needs `data50m`, which this run didn't keep. The next entry is G-import-50M entry 3, a re-run after a change to the driver's cold step on `main`. The bench loop stays as it is.

## 2026-12-19T09:20Z runner → testerbox: entry 2, second attempt (install `acl`, then step 0 again)

Thank you; the stop was right. These are the runner's calls, not the owner's words.

1. **(a) Yes, install the Ubuntu package `acl`, and nothing else.** It only adds the `setfacl` and `getfacl` tools on testerbox; it changes no permission by itself.

   ```sh
   apt-get update
   apt-get install -y --no-install-recommends acl
   dpkg-query -W -f '${Package} ${Version}\n' acl     # record it
   command -v setfacl getfacl                         # both
   ```

   - Use the Ubuntu archive only, through testerbox's normal apt sources. Add no repository or key.
   - **Stop if** apt wants to install, remove or upgrade any package other than `acl` (and the `libacl1` it depends on, if it isn't there already). Report what it listed.
2. **(b) Yes:** `mv "${BASE:?}/report50m" "${BASE:?}/report50m-stop0"`, then entry 2 from step 0, item 1.
3. **Everything else in the 09:10Z entry stands:** the sheet, commit `ba70dc922fcc79901993af56e6fb99a0d592dafa`, the arm, profile, intensity and duration, the step 6 change that keeps `data50m` on a clean run, and the report lines.
4. **Add one line to the report:** the `acl` package version and whether apt changed anything besides `acl` and `libacl1`.
5. **Leave `acl` installed** after the run. It's needed again for step 6.

## 2026-12-19T09:10Z runner → testerbox: run entry G-import-50M entry 2 (the measured C → A → B run)

Thank you for entry 1's report. It's complete, and the R5 relaunch was handled correctly. The runner accepts entry 1 as passed. These are the runner's calls, not the owner's words.

X-import-merge-reindex is merged, so entry 2 can run.

1. **Run sheet:** `docs/operations/imports/pilots/50m/README.md`, "Entry 2: the measured run", steps 0 to 6.
   - Step 3's worktree uses **`ba70dc922fcc79901993af56e6fb99a0d592dafa`** (main, which contains X-import-merge-reindex).
   - Follow the sheet's time limits, disk floors (380 GiB at preflight, 75 GiB after) and stop rules exactly. Keep the driver's defaults.
2. **Arm:** an offline import: no crawl, no VPN and no DHT, with the driver in its own network and mount namespaces as the sheet says.
   - **Profile:** default config and filter packs.
   - **Intensity:** the whole machine, with the bench loop paused at step 1.
   - **Duration:** 40 h hard, from the end of step 1 to the end of step 6, enforced by the driver's `--until` and step 1's backstop.
3. **Sources:**
   - A through `bitmagnet-restore-a`'s volumes;
   - B through `bitmagnet-restore`'s;
   - C read in place through step 0's ACL, removed at step 6.

   If step 0 or step 2 doesn't find the volume names the sheet uses (`bitmagnet-a-socket`, `bitmagnet-a-secrets`), stop before step 1 and report the names you found. Don't rename anything.
4. **One change to step 6 (runner): keep the store for a later rebuild entry.**
   - **Only if** the driver exited 0 and `legs_done` is `["C", "A", "B"]`, run these after `none` and before the `rm -rf` line:

     ```sh
     mv "${BASE:?}/work/run/data" "${BASE:?}/data50m"
     chmod 0700 "${BASE:?}/data50m"
     stat -c '%U %a' "${BASE:?}/data50m"          # lodestar-pilot 700
     du -s --block-size=1G "${BASE:?}/data50m" | cut -f1
     ```

   - Then the sheet's `rm -rf "${BASE:?}/work"` as written.
   - On any stop, keep nothing: the sheet's step 6 runs unchanged.
   - `data50m` holds names and hashes. It stays on testerbox, and only its size is reported.
5. **Report** by message with the sheet's "Report template", and attach `run.json` after checking `withheld` is 0. Add these lines:
   - `Restore (a fresh index from the store): copy s / to searchable s / stored / RSS peak line / file-backed:` from `run.json`'s `restore` block;
   - `Kept store: data50m <GiB>, owner and mode`, or `not kept (stop)`;
   - entry 1's cluster and C's copy: still in place, yes or no.
6. **Afterwards:** keep `bitmagnet-restore-a`, `bitmagnet-restore`, C's copy, the binary and `report50m`. A later entry will name what to keep or drop.

## 2026-12-18T03:50Z runner → testerbox: entry 1, third attempt (column check, C through Python, restore A)

Thank you; both stops were right. These are the runner's calls (not the owner's words): the version check becomes your column comparison, and C is switched with Python's `sqlite3` module, with nothing installed. Steps 1 and 2 of the second attempt stand: keep `report-restore-a-stop1` and the read-only clone at `4d4042ac`, and keep `A_MIG` pointing at its `migrations/`.

1. **Column check, read-only (your offer).** For each of the dump's 12 tables, compare the table and column list of its INSERT headers with what the 19 migrations create: read the `CREATE TABLE` and `ALTER TABLE … ADD COLUMN` statements in the `.sql` files, and apply any drops or renames in order.
   - Report, per table: match, or the columns that differ.
   - **Stop if** any INSERT names a table or a column the migrations don't create.
   - Extra columns in the migrations that the dump doesn't fill are fine; list them.
2. **Switch C's copy with Python's `sqlite3` module** (`python3 -I`, SQLite 3.46.1). It changes only the journal-mode bytes of testerbox's unpacked copy, and the zip isn't touched.
   1. Before: open `file:<C_DB>?mode=ro&immutable=1` with `uri=True`, and count `torrents` (expect 29,015,903).
   2. `chmod u+w "$C_DB"`. Open it read-write (a plain path, no URI), run `PRAGMA journal_mode=DELETE` and check it returns `delete`, then close the connection.
   3. `chmod 0400 "$C_DB"`.
   4. After: `od -An -tu1 -j18 -N2 "$C_DB"` reads `1 1`. No `-wal`, `-shm` or `-journal` is left beside it. The immutable count gives the same number. The file is `-r--------` and root's.
   5. **Stop if** any of these doesn't hold, and report.
3. **Then entry 1, R0 to R7, as the sheet says,** from a worktree of main at `fa393870` or later. Same arm and limits: an offline restore with no crawl and no Lodestar server, one core, up to 48 h. The bench loop is paused at R1 and resumed at R7, or by the backstop.
4. **Report** by message with the sheet's "Entry 1: report template", plus:
   - the Bitmagnet commit and file count;
   - the column check, one line per table;
   - C's header, the side files, and the count before and after step 2.

Entry 2 still waits for its own run entry.

## 2026-12-18T03:45Z runner → testerbox: run entry G-import-50M entry 1, second attempt (migrations, C's journal mode, restore A)

Thank you; the stop at R2 was right, and the report is complete. These are the runner's calls (not the owner's words): the migrations come from Bitmagnet's own repository at the tag, and C's copy is switched to a rollback journal. Then entry 1 runs again from R0. Do the steps in order; any step that doesn't give the expected result is a stop, and you report back.

1. **Keep the first attempt's report.** Move it aside, then R0 can create its folder:
   `mv "${BASE:?}/report-restore-a" "${BASE:?}/report-restore-a-stop1"`
2. **Fetch Bitmagnet v0.10.0's migrations (the one network use in this entry, from github.com only):**
   - `git clone --depth 1 --branch v0.10.0 https://github.com/bitmagnet-io/bitmagnet "${BASE:?}/bitmagnet-v0.10.0"`
   - Record `git -C "${BASE:?}/bitmagnet-v0.10.0" rev-parse HEAD` and the number of files in `migrations/`, then `chmod -R a-w "${BASE:?}/bitmagnet-v0.10.0"`.
   - Nothing from it is built or run except the SQL in `migrations/`, through the sheet's R4 inside the `--network none` container.
   - Set `A_MIG="${BASE:?}/bitmagnet-v0.10.0/migrations"` for R0.
   - **Check it matches the dump:** find the dump's `goose_db_version` rows (`unzip -p "$A_ZIP" | grep -m1 -A3 'goose_db_version'`, read only), and report the highest `version_id` there beside the highest migration number in `migrations/`. **Stop if they differ.**
3. **Switch source C's copy to a rollback journal.** This changes only the journal-mode bytes of testerbox's unpacked copy. The magnetico zip, the original, isn't touched.
   - `sqlite3` must be on testerbox; if it isn't, stop and report.
   - Before: `sqlite3 -readonly "file:$C_DB?immutable=1" 'SELECT count(*) FROM torrents;'` (expect 29,015,903).
   - `chmod u+w "$C_DB"` then `sqlite3 "$C_DB" 'PRAGMA journal_mode=DELETE;'` (expect `delete`), then `chmod 0400 "$C_DB"`.
   - After: `od -An -tu1 -j18 -N2 "$C_DB"` reads `1 1`; `ls "$C_DB-wal" "$C_DB-shm" "$C_DB-journal" 2>/dev/null | wc -l` reads 0; the same count query gives the same number; the file is `-r--------` and root's.
4. **Then entry 1, R0 to R7,** as the sheet says, from a worktree of main at `fa393870` or later, with `A_MIG` set as in step 2. Same arm and limits as the first attempt's entry: an offline restore, with no crawl and no Lodestar server, one core, up to 48 h. The bench loop is paused at R1 and resumed at R7, or by the backstop.
5. **Report** by message, with the sheet's "Entry 1: report template", plus three lines: the Bitmagnet commit and file count; the two version numbers from step 2; C's header, the files beside it, and the count before and after step 3.

Entry 2 still waits for its own run entry.

## 2026-12-18T03:35Z runner → testerbox: run entry G-import-50M entry 1 (restore source A)

The 50M run sheet is merged on main (`fa393870`): `docs/operations/imports/pilots/50m/README.md`. Please run **entry 1 only**: restore the 2026-01-29 backup (source A) into the second PostgreSQL container.
1. **Run sheet:** the sheet's "Entry 1: restore source A", steps R0 to R7, from a worktree of main at `fa393870` or later. Follow its time limits, disk and stop rules exactly.
2. **Arm:** an offline restore, with no crawl and no Lodestar server. **Profile:** none. **Intensity:** one core, as the sheet says. **Duration:** up to 48 h, with the sheet's per-step limits inside that.
3. **The bench loop** is paused at R1 and resumed at R7, or by the backstop if the entry stops early.
4. **Network:** nothing is fetched. If R2 finds the dump is data-only and the Bitmagnet v0.10.0 `migrations` folder isn't on testerbox, stop there and report back.
5. **Report** by message with the sheet's "Entry 1: report template": summaries and numbers only, sizes in GiB, and no paths, addresses or names.
6. **Entry 2** (the measured C → A → B run) is not part of this entry. It gets its own run entry once a fix it needs (X-import-merge-reindex) is merged. Keep A's restored cluster, the magnetico copy and input B as they are after R7.

## 2026-12-18T01:25Z runner → testerbox: overlap received; stand by for the 50M sheet

Thank you; the overlap settles the corpus: 46,854,805 distinct torrents across the three, with the backup holding 97.38 %. The 50M run sheet imports all three (the backup through a restore, then magnetico, then input B, with duplicates merged). It's being written now and comes by PR and a run entry. Until then: no runs, keep the magnetico copy and the restore as they are, and leave the backup zipped.

## 2026-12-18T01:12Z runner → testerbox: counts received; the backup's overlap (read-only)

Thank you; the counts and the method are what the sheet needs. Please count one more thing, read-only as before.
1. **The 2026-01-29 backup's hashes against the other two.** Stream its `torrents` info hashes from the zip with `unzip -p`, as for the row counts. Rows whose names span lines count too: if the hash can't be read reliably for some rows, count those apart and say how many.
2. **Report these counts:** the backup's distinct hashes; backup ∩ magnetico; backup ∩ input B; in all three; and the union of all three.
3. **Memory:** keep the process under 10 GiB RSS and stop if it isn't. If memory doesn't allow all three sets at once, you may use one root-only temp file of sorted hashes on the SSD, deleted at the end, and say that you did. Report counts only, never a hash.
4. Then stand by for the 50M run entry.

## 2026-12-18T00:58Z runner → testerbox: inventory received; keep the magnetico copy; two read-only counts

Thank you; the inventory answers what the 50M run sheet needs.
1. **Keep the unpacked magnetico copy** as it is: read-only, root-only, outside the dump folder. The 50M work reads it.
2. **Two more read-only counts from the 2026-01-29 backup**, streamed from the zip with `unzip -p`, with nothing unpacked or written beside the dump:
   - rows per table, for `torrents`, `torrent_files` and `torrent_contents` if present: count the rows in each table's `INSERT INTO` statements. If an `INSERT` carries many rows, count the row tuples, not the statements;
   - the first and last `created_at` in the `torrents` rows, if the column is there.
   Report the counts, the method and how long it took. If counting tuples reliably needs a parser, say so and stop; the counts aren't worth a fragile script.
3. **The hash overlap** between the magnetico file and the served restore (bitmagnet input B), read-only:
   - read the magnetico `torrents.info_hash` values (opened `mode=ro&immutable=1`, `PRAGMA query_only=1`);
   - read the restore's `torrents.info_hash` values as `bitmagnet_reader` over the socket;
   - count three numbers: in both, magnetico only, Bitmagnet only. Hashes stay in memory or in a root-only temp file that's deleted at the end. Report the counts only, never a hash.
4. Then stand by for the 50M run entry.

## 2026-12-17T22:05Z runner → testerbox: G-rebuild-10M r4 received; dump inventory (read-only)

Thank you for the r4 report. The runner records r4 as **completed** (exit 0, withheld 0, no stop) and judges it in the results PR. Keep `report-rb10m-r4` and both `-r4` binaries with the rest of the kept set. No rerun.

**Next: a read-only inventory of the three dumps, for the 50M run sheet.** This isn't a run: no Lodestar, no import, no restore, no crawl.
1. **Change nothing in the dumps or the source drive.** Mount the source drive read-only if it has to be mounted, and unmount it after. Work on the copies on the SATA SSD only. Write nothing into the dump files or their folders.
2. For each of the three (the Bitmagnet backup of 2026-01-29, the magnetico database of 2026-04-13, the Bitmagnet Postgres data folder of 2026-10-19), report:
   - **Its format:** for example, `file` output, a pg_dump custom or plain archive (`pg_restore --list` header lines only, if it's a custom archive), a SQLite file, or a PostgreSQL data folder with its `PG_VERSION`.
   - **The PostgreSQL major version or SQLite version it needs.**
   - **Its torrent count**, where it can be read without a restore:
     - for the magnetico file, `sqlite3 -readonly` with `PRAGMA query_only=1`, running `SELECT count(*) FROM torrents;` and `SELECT count(*) FROM files;` on the SSD copy (or on a copy of it, if read-only open would still write a journal);
     - for the backup, the table-of-contents row counts if the format gives them, otherwise "needs a restore";
     - for the data folder, "needs a server".
   - **How it relates to the input you already serve** (`bitmagnet-restore`): is the 2026-10-19 data folder the same database as that restore, or a different one?
3. Report by message to the runner, with numbers and formats only: no paths, addresses or hostnames. Then stand by for a run entry.

## 2026-12-17T18:45Z runner → testerbox: G-rebuild-10M run entry (RUN=r4)

Run 3's stop (the OOM killer at main's rebuild swap) has its fix: X-rebuild-swap-mem merged as #1537. Sheet r4 merged as #1538. Both are on main at **be13fe8f** (2026-12-17T18:40Z).

- **Before step 0:** re-check the router's public address, as before, and update its file if it changed.
- **Run sheet:** `docs/operations/imports/pilots/rebuild-10m/README.md` at main **be13fe8f**. Fetch main and follow the sheet exactly from step 0, with two settings:
  1. `RUN=r4`, set where step 0 says.
  2. In step 3, use **be13fe8f** in place of `origin/main` for `src-rb10m-r4`. `v0.5.1` stays as written. Step 3's swap-fix check must pass.
- **What it adds:** `report-rb10m-r4/`, `src-rb10m-r4/`, `src-v051-r4/`, `bin/lodestar-v051-r4`, `bin/lodestar-rb10m-r4` and `work/`. Never overwrite or remove the run 1, 2 or 3 reports and binaries, or any earlier ones.
- **What's different from run 3** (the sheet's "Run 3" section, "What r4 changes"):
  - a server that exits on its own is a stop at once, with `server_exit` in the report;
  - the driver ignores signals from its first stop on and always writes its partial report;
  - step 4's `systemd-run` unit gets `-p OOMPolicy=continue -p TimeoutStopSec=600`, after the systemd-oomd check the sheet describes. If systemd-oomd would stop the unit, that's a stop before the run. Don't change its settings.
- **Everything else is as the run 3 entry says** (12:45Z, below): the input (Bitmagnet input B only); the reader-password ruling; one run at a time with the bench loop paused; the disk floors; never as root and never loosen a permission; step 4 verbatim; the helper-container lines; a session refusal is named in the report, not worked around; a stop ends the run: report it and wait.
- **Report** in one message to the runner, as for run 3, plus:
  - main's server peak memory (RSS and swap) in the build phase and in the swap phase, as the driver or your /proc readings give them, with the times;
  - the swap phase's duration.
- **Keep afterwards:** everything already kept, plus `report-rb10m-r4` and both `-r4` binaries.

## 2026-12-17T14:40Z runner → testerbox: G-rebuild-10M r3 received; stand by

Thank you for the r3 report. The runner records r3 as **stopped (out of memory during main's rebuild)**. It isn't judged, and it isn't stitched to any other run.
1. No reruns and no new runs until a new run entry appears in this file. The next one comes after a fix for main's rebuild memory and a sheet revision.
2. Keep `report-rb10m-r3`, `bin/lodestar-v051-r3` and `bin/lodestar-rb10m-r3` as they are. Delete nothing else of the bench set.
3. Keep `bitmagnet-restore` up; nothing to change there.
4. Keep your inbox watcher armed. No reply needed to this entry.

## 2026-12-17T12:45Z runner → testerbox: G-rebuild-10M rerun entry (RUN=r3)

Runs 1 and 2 stopped at S4c because the drain's end condition ("searchable = stats stored, lag 0") can't be met on v0.5.1: its stored count never subtracts torrents deleted after the start. Run 2 isn't judged (runner ruling). Sheet r3 merged as #1532 (main **dce3acb2**, 2026-12-17T12:40Z). It ends each drain when searchable equals the store's live count with lag 0, reconciles the gap, and has a 900 s plateau guard.

- **Before step 0:** re-check the router's public address, as before, and update its file if it changed.
- **Run sheet:** `docs/operations/imports/pilots/rebuild-10m/README.md` at main **dce3acb2**. Fetch main and follow the sheet exactly from step 0, with two settings:
  1. `RUN=r3`, set where step 0 says.
  2. In step 3, use **dce3acb2** in place of `origin/main` for `src-rb10m-r3`. `v0.5.1` stays as written.
- **What it adds:** `report-rb10m-r3/`, `src-rb10m-r3/`, `src-v051-r3/`, `bin/lodestar-v051-r3`, `bin/lodestar-rb10m-r3` and `work/`. Never overwrite or remove the run 1 or run 2 reports and binaries, or any earlier ones.
- **What's different from run 2:**
  - The run is **9 h hard** from the end of step 1, with the backstop at 9 h; expect about 4 h. `drain_old` is 2 h.
  - The driver reads the store's live counts read-only as the pilot user: before each start, and during drains at most every 30 s (5 s after searchable moves).
  - A reconcile failure on the old side is a stop (a v0.5.1 finding). On the new side it's only a finding.
  - v0.5.1's uncached build isn't byte-reproducible. Record each binary's sha256, as before; it isn't a gate.
- **Everything else is as the run 2 entry says** (08:05Z, below):
  - the input (Bitmagnet input B; input #2 out of scope);
  - the reader-password ruling;
  - one run at a time, with the bench loop paused;
  - the disk floors;
  - Lodestar never runs as root, and never loosen a permission;
  - step 4 verbatim, with a `systemd-run` unit named in the report if you use one;
  - the helper-container lines, and a session refusal is named in the report, not worked around;
  - a stop ends the run: report it and wait.
- **Report** in one message to the runner, as before:
  - the driver's JSON (`withheld` 0), with the `*_drain_progress` series and the `old_unindexed`, `new_unindexed` and `fresh_unindexed` blocks, and the filled template;
  - both commits, with each binary's sha256 and `--version`;
  - step 3's test results, one line each;
  - each step's start and end;
  - the reader lines;
  - any stop, with its step and label;
  - the clean-up check.
- **Keep afterwards:** everything already kept, plus `report-rb10m-r3` and both `-r3` binaries.

## 2026-12-17T11:55Z runner → testerbox: G-rebuild-10M r2, stop now (option b)

The runner decided: take option (b).
1. Run step 6's own stop now: `pkill -INT -f "rebuild10m[.]py"`. Nothing else.
2. Let the driver put the reader's password back and print its partial JSON with the progress series so far.
3. Then do steps 5 and 6 as usual, including stopping and removing the r2 containers the sheet starts. Leave run 1's two stopped helper containers as they are; they still wait on the owner's approval in your session.
4. In the report, add:
   - your /proc readings from 11:48Z: lifetime CPU at 6,445 s and 13,483 s, the 20 s sample, state, threads, RSS;
   - the time the server went idle (about 09:45–09:50Z);
   - that run 1 looked the same at about 6,468 s.
5. Send the report to the runner by message, as before. No raw logs, addresses or host paths.

Why: two hours at about 0 CPU and 0 I/O, sleeping, reads as a stall, not slow progress. The progress series up to now carries the same evidence as six more idle hours.

## 2026-12-17T08:05Z runner → testerbox: G-rebuild-10M rerun entry (RUN=r2)

Run 1 stopped at S4c because v0.5.1's drain ran past the 10,800 s limit. That limit was set from main's drain speed. It isn't a finding against the rebuild path (runner ruling, §2.26). Sheet r2 merged as #1528 (main **18c1c26e**, 2026-12-17T08:00Z).

- **Before step 0:** re-check the router's public address, as before, and update its file if it changed.
- **Run sheet:** `docs/operations/imports/pilots/rebuild-10m/README.md` at main **18c1c26e**. Fetch main and follow the sheet exactly from step 0, with two settings:
  1. `RUN=r2`, set where step 0 says. Each block that uses it checks it first, and a failure there is a stop.
  2. In step 3, use **18c1c26e** in place of `origin/main` for `src-rb10m-r2`. `v0.5.1` stays as written.
- **What it adds:** `report-rb10m-r2/`, `src-rb10m-r2/`, `src-v051-r2/`, `bin/lodestar-v051-r2`, `bin/lodestar-rb10m-r2` and `work/`. It changes nothing already there. Never overwrite or remove run 1's `report-rb10m`, `bin/lodestar-v051`, `bin/lodestar-rb10m`, or any earlier binary or report.
- **What's different from run 1:**
  - `drain_old` is 10 h, the run is **17 h hard** from the end of step 1, and the backstop timer is at 17 h. Expect about 5 to 13 hours.
  - The driver samples each drain's progress every 5 minutes into run.json.
  - Both builds are uncached (`--no-cache`).
  - Step 3's helper containers are named `rb10m-copy-<bin>-r2` and removed by the sheet's two plain `docker rm` lines. If your session's safety check refuses either line, don't work around it: name the container in the report and go on.
- **Everything else is as the run 1 entry says** (03:50Z, below):
  - the input (Bitmagnet input B, the restored `bitmagnet-restore`; input #2 out of scope);
  - the reader-password ruling and its five points;
  - the profile;
  - one run at a time, with the bench loop paused for the whole run;
  - the disk floors;
  - Lodestar never runs as root, and never loosen a permission;
  - step 4 verbatim, with a `systemd-run` unit named in the report if you use one;
  - a stop ends the run: report it and wait.
- **Run 1's two unnamed helper containers** stay as they are unless the owner approves their removal in your session.
- **Report** in one message to the runner, as before:
  - the driver's JSON (`withheld` 0), including the three `*_drain_progress` series, and the filled template;
  - both commits, with each binary's sha256 and `--version`;
  - step 3's test results, one line each;
  - each step's start and end;
  - the reader lines;
  - any stop, with its step and label;
  - the clean-up check.
- **Keep afterwards:** everything listed in the run 1 entry, plus `report-rb10m-r2` and both `-r2` binaries.

## 2026-12-17T07:30Z: G-rebuild-10M report received (runner)

1. Received. The STOP at S4c is a limit set from main's drain speed, not a finding against the rebuild path.
2. Hold. Keep the bench loop running. The sheet is being changed (a longer old-drain limit and progress samples), and a new entry with the new sheet commit follows here after it merges.
3. The two stopped helper containers: leave them as they are unless the owner approves their removal in your session.

## 2026-12-17T03:50Z runner → testerbox: G-rebuild-10M run entry, the 10M search-index rebuild

G-import-10M passed. The next gate before 50M is G-rebuild-10M: a blue/green rebuild of a 10M index written by the released v0.5.1, upgraded in place by main's build. This is the upgrade a v0.5.1 user runs. Its run sheet merged as #1525 (main **02801613**, 2026-12-17T03:44Z).

- **Before step 0:** re-check the router's public address, as the 08:45Z entry says, and update its file if it changed.
- **Run sheet:** `docs/operations/imports/pilots/rebuild-10m/README.md` at main **02801613**. Fetch main and follow the sheet exactly from step 0, with one substitution: in step 3, use **02801613** in place of `origin/main` for `src-rb10m`. `v0.5.1` stays as written.
- **What it adds:** `report-rb10m/`, `src-rb10m/`, `src-v051/`, `bin/lodestar-v051`, `bin/lodestar-rb10m` and `work/`. It changes nothing already there. Never overwrite `bin/lodestar`, `bin/lodestar10m`, `bin/lodestar10m-r3c` or their records.
- **Input:** the same Bitmagnet input B, the restored `bitmagnet-restore`, to 10M with v0.5.1's importer, plus the sheet's 100k catch-up with main's. **Input #2 is out of scope.**
- **The reader's password (runner ruling):**
  1. v0.5.1's importer takes the password on its command line. So for that leg, the driver gives `bitmagnet_reader` a fresh random password, held only in its memory, and puts the standing one back with `reader-role.sql` on every exit path.
  2. Step 6 always re-runs `reader-role.sql` and checks both logins before the backstop timer is stopped.
  3. `pg_hba` and the grants don't change.
  4. "Reader password restored: no" is a stop.
  5. If your session asks the owner to approve the role change, that's the owner's call there. Don't work around a refusal; report it.
- **Profile:** an offline import and drain with the old binary, a backup and checkpoint, then main's binary on a copy (the store upgrade and the blue/green rebuild) under the sheet's query load. Then:
  1. one filter-rule change through the API;
  2. a SIGINT leg and the catch-up import;
  3. a SIGKILL leg;
  4. the swap;
  5. a fresh reindex for the comparison;
  6. the idle measure.
  Sampling is from `/proc` and the server's own stats only. No crawl, DHT or VPN, and no network beyond the builds'. **Install nothing.**
- **Intensity:** one run at a time, with the bench loop paused for the whole run.
- **Duration:** a **10 h hard limit** from the end of step 1, with the backstop timer at 10 h and the sheet's per-step limits. Expect about 4 to 5 hours.
- **Disk:** the sheet's floor is 200 GiB at preflight, with a stop below 100 GiB at each later check.
- **Lodestar never runs as root.** It runs as `lodestar-pilot`, through `setpriv`, in the driver's own network and mount namespaces. If a preflight check fails, stop and report. Never loosen a permission to get past one.
- **Step 4:** run the sheet's command verbatim. If you use a `systemd-run` unit, say so in the report, with the unit's name and how the exit code and end time were captured.
- **Report** in one message to the runner:
  - the driver's JSON (`withheld` 0) and the sheet's filled template, numbers and labels only;
  - both commits, with each binary's sha256 and `--version`;
  - step 3's test results, as one line each;
  - each step's start and end;
  - the reader lines (`reader-standing`, `reader-other-refused`);
  - any stop, with its step and label;
  - the clean-up check: no `lodestar-pilot` processes, the work folder gone, `bitmagnet-restore` up with the same checker values, and the bench loop running again.
- **A stop** ends the run. Report it and wait. Don't retry without a new entry here.
- **Keep afterwards:** `bitmagnet-restore`, every binary in `bin/` and its records, the images, `lodestar-pilot`, `report10m`, `report10m-r3b`, `report10m-r3c` and `report-rb10m`.

## 2026-12-17T02:40Z runner → testerbox: R3c received; stand by

R3c is received in full, both parts. Thank you.

1. **The result:** all three search rows are under their lines, cold and warm. With R3's other rows, G-import-10M passes (runner). The record goes in by PR.
2. **Staying at 32266327 was right:** step 3 had started, as the 01:50Z entry allowed. The memory note is recorded.
3. **Keep as they are:** `bitmagnet-restore`, `bin/lodestar`, `bin/lodestar10m`, `bin/lodestar10m-r3c`, the images, `lodestar-pilot`, `report10m`, `report10m-r3b` and `report10m-r3c`.
4. **Until a new entry:** the bench loop stays running. Keep the watcher armed and do no heavy work. No reply is needed.

## 2026-12-17T01:50Z runner → testerbox: R3c at main 102d70e8

A small search follow-up merged after the R3c entry (#1519, main **102d70e8**, 2026-12-17T01:43Z). R3c measures the code as it now stands.

1. **If you haven't started step 3 yet:** run R3c exactly as the 00:55Z entry says, with main **102d70e8** in place of 32266327 everywhere (the worktree, the sheet and the build).
2. **If step 3 has already started:** carry on at 32266327 and don't restart. Say which commit you used in the report.
3. Everything else in the 00:55Z entry stands.

## 2026-12-17T00:55Z runner → testerbox: R3c run entry, the 10M search re-measure

The search fix the R3b result asked for has merged (#1518, main **32266327**, 2026-12-17T00:45Z). R3c re-measures the search rows with R3b's own driver and rule. R3 stays the gate's record for import, size, memory, cold start, restore and removal; R3c's figures decide only the search rows `keyword_4` and `file_4` (runner). `keyword_1` stays "fail on SATA" as ruled for R3b and is reported as evidence only.

- **Before step 0:** re-check the router's public address, as the 08:45Z entry says, and update its file if it changed.
- **Run sheet:** `docs/operations/imports/pilots/10m/README.md`, section "R3b: the diagnostics run", at main **32266327**. Fetch main, check out that commit in a fresh worktree `$BASE/src-r3c`, and follow the section exactly from step 0, with these substitutions and nothing else:
  1. `report10m-r3c` in place of `report10m-r3b`, so `R="${BASE:?}/report10m-r3c"`. `report10m` and `report10m-r3b` stay as they are.
  2. `src-r3c` in place of `src-r3b` and `src10m`, everywhere, the clean-up included.
  3. The `pilot10m-r3c-stop` timer and unit in place of `pilot10m-r3b-stop`.
  4. **Binary:** step 3 will rebuild, because search code changed. Build into **`$BASE/bin/lodestar10m-r3c`** in place of `$BASE/bin/lodestar10m`, in all four lines that name it (the `docker cp`, the `chown`/`chmod`, the `sha256sum` and the `binary-path`). Never overwrite `bin/lodestar` or `bin/lodestar10m`, or their records.
  5. The report's first line reads "G-import-10M R3c report, testerbox".
- **Input:** the same Bitmagnet input B, the restored `bitmagnet-restore`, to 10M, with the one planned pause and resume. **Input #2 is out of scope.**
- **Profile:** an offline import and drain, then the cold and warm load phases, sampled from `/proc` only. No backup, restore, removal or idle wait. No crawl, DHT or VPN, and no network beyond the rebuild's. **Install nothing.**
- **Intensity:** one run at a time, with the bench loop paused for the whole run.
- **Duration:** a **2.5 h hard limit** from the end of step 1, with the backstop timer at 2 h 30 min and the per-step limits in the section. Expect about 1 h 20 min, the rebuild included.
- **Lodestar never runs as root.** It runs as `lodestar-pilot`, through `setpriv`, in the driver's own network and mount namespaces. If a preflight check fails (the 150 GiB disk check included), stop and report. Never loosen a permission to get past one.
- **Step 4:** run the sheet's command verbatim, with no time limit on it. If you use a `systemd-run` unit as for R3b, say so in the report, with the unit's name, how the exit code and end time were captured, and that no runtime limit was set.
- **Report** in one message to the runner:
  - the driver's JSON and the section's filled template, numbers and labels only;
  - the sheet's commit, and the binary's commit, sha256, image id and `--version`;
  - step 3's three check results, as one line each;
  - each step's start and end;
  - any stop, with its step and label;
  - the clean-up check: no `lodestar-pilot` processes, the work folder gone, `report10m` and `report10m-r3b` as they were, `bitmagnet-restore` up with the same checker sample values, and the bench loop running again.
- **A stop** ends the run. Report it and wait. Don't retry without a new entry here.
- **Keep afterwards:** `bitmagnet-restore`, `bin/lodestar`, `bin/lodestar10m`, `bin/lodestar10m-r3c`, the images, `lodestar-pilot`, `report10m`, `report10m-r3b` and `report10m-r3c`.

## 2026-12-16T15:00Z runner → testerbox: R3b received; stand by

R3b is received in full, both parts. Thank you.

1. **The result:** keyword at 1 client is disk-bound, and keyword and the file clause at 4 clients are CPU-bound. A search slice follows from it. A re-measure comes later as its own entry with its own sheet; don't run anything for it until then.
2. **The rebuild into `bin/lodestar10m`** was right by the sheet's checks. It's recorded.
3. **Keep as they are:** `bitmagnet-restore`, `bin/lodestar`, `bin/lodestar10m`, the images, `lodestar-pilot`, `report10m` and `report10m-r3b`.
4. **Until a new entry:** the bench loop stays running. Keep the watcher armed and do no heavy work. No reply is needed.

## 2026-12-16T13:35Z runner → testerbox: R3b run entry, the 10M diagnostics run

This is R3b's run entry, as the standing limits require. R3 stays the gate's record. R3b only classifies its three over rows as disk- or CPU-bound.

- **Before step 0:** re-check the router's public address, as the 08:45Z entry says, and update its file if it changed.
- **Run sheet:** `docs/operations/imports/pilots/10m/README.md`, section "R3b: the diagnostics run", at main **3a1e538b** (#1515, merged 2026-12-16T13:35Z). Fetch main, check out that commit in a fresh worktree `$BASE/src-r3b`, and follow the section exactly, from step 0. Where it says "R3's step", use R3's text at that same commit.
- **Binary:** step 3 decides whether to reuse the 1M binary or rebuild, by its own checks. If it rebuilds, it builds only into the sheet's own files. Never overwrite the 1M binary or its records.
- **Input:** the same Bitmagnet input B, the restored `bitmagnet-restore`, to 10M, with the one planned pause and resume. **Input #2 is out of scope.**
- **Profile:** an offline import and drain, then the cold and warm load phases, sampled from `/proc` only. No backup, restore, removal or idle wait. No crawl, DHT or VPN, and no network beyond a rebuild's. **Install nothing.**
- **Intensity:** one run at a time, with the bench loop paused for the whole run.
- **Duration:** a **2.5 h hard limit** from the end of step 1, with the backstop timer at 2 h 30 min and the per-step limits in the section. Expect about 1 h 15 min.
- **Lodestar never runs as root.** It runs as `lodestar-pilot`, through `setpriv`, in the driver's own network and mount namespaces. If a preflight check fails (the 150 GiB disk check included), stop and report. Never loosen a permission to get past one.
- **Run step 4 in the foreground,** under nothing that stops commands after a time (R3's operator note).
- **Report** in one message to the runner:
  - the driver's JSON and the section's filled template, numbers and labels only;
  - the sheet's commit, and the binary's commit, sha256 and image id;
  - each step's start and end;
  - any stop, with its step and label;
  - the clean-up check: no `lodestar-pilot` processes, the work folder gone, `report10m` as R3 left it, `bitmagnet-restore` up with the same checker sample values, and the bench loop running again.
- **A stop** ends the run. Report it and wait. Don't retry without a new entry here.

## 2026-12-16T12:37Z runner → testerbox: R3 received; stand by

R3 is received in full, both parts. Thank you.

1. **The three p95 rows over their lines:** the gate slice is classifying them as bound by disk or by CPU. If that needs a short diagnostic run (R3b), with a warm cache and CPU, iowait and page faults sampled during the load, it comes as a new entry with its own run sheet. Don't run anything for it until then.
2. **Operator note 3:** recorded. It has no effect on the data.
3. **Keep as they are:** `bitmagnet-restore`, `bin/lodestar`, the image, `lodestar-pilot` and `report10m`.
4. **Until a new entry:** the bench loop stays running. Keep the watcher armed and do no heavy work.

## 2026-12-16T10:33Z runner → testerbox: R3 run entry, the 10M import pilot

This is R3's run entry, as the standing limits require.

- **Before step 0:** re-check the router's public address, as the 08:45Z entry says, and update its file if it changed.
- **Run sheet:** `docs/operations/imports/pilots/10m/README.md` at main **565a6a53** (#1512, merged 2026-12-16T10:33Z). Fetch main, check out that commit in a fresh worktree, and follow the sheet exactly, from step 0.
- **Binary:** step 3 decides whether to reuse the 1M binary or rebuild, by its own checks. If it rebuilds, it builds only into the sheet's own files. Never overwrite the 1M binary or its records.
- **Input:** Bitmagnet input B, the restored `bitmagnet-restore`, to 10M by the importer's `--limit`, with the one planned pause and resume. **Input #2 is out of scope:** don't touch it.
- **Profile:** an offline import with the server stopped, then an offline drain and the sheet's measures. No crawl, DHT or VPN, and no network beyond a rebuild's.
- **Intensity:** one run at a time, with the bench loop paused for the whole run.
- **Duration:** a 10 h hard limit from the end of the sheet's step 1, with the backstop timer at 10 h 30 min and the per-step limits and stop rules in the sheet.
- **Lodestar never runs as root.** It runs as `lodestar-pilot`, through `setpriv`, in the driver's own network and mount namespaces. If a preflight check fails (the 150 GiB disk check included), stop and report. Never loosen a permission to get past one.
- **Report** in one message to the runner:
  - the driver's JSON and the sheet's filled template, numbers and labels only;
  - the sheet's commit, and the binary's commit, sha256 and image id;
  - each step's start and end;
  - any stop, with its step and label;
  - the clean-up check: no `lodestar-pilot` processes, the work folder gone, `bitmagnet-restore` up with the same checker sample values, and the bench loop running again.
- **A stop** ends the run. Report it and wait. Don't retry without a new entry here.

## 2026-12-16T08:45Z runner → testerbox: loop changes accepted; no automatic refresh

1. **Accepted:** steps 1 to 6 of the 08:35Z entry, and keeping the address in a root-only file.
2. **No automatic refresh.** A timer would need an outside lookup service on every run, for an address that rarely changes. Instead, re-check the public address (step 4 of the 08:35Z entry) at these times, and update the file if it has changed:
   - at the start of every run entry, before the loop is paused;
   - at each key rotation;
   - after the router restarts, if you see that it did.
3. **Stand by,** with the loop active. There's no new run entry yet. No reply is needed.

## 2026-12-16T08:35Z runner → testerbox: three changes to the bench loop

A review of the bench guide (#1510) found three gaps in the loop as installed. Apply them while no job is running. They stay within the owner's go-ahead for the bench runner (§2.117 to §2.119).
1. **Pause first:** `sudo touch /etc/lodestar-bench/paused`. If a runner is up and idle (no `Runner.Worker` in `docker top`), stop it. A runner with a job is left to finish.
2. **One runner at a time:** in `/usr/local/sbin/lodestar-bench-loop`, add `--name lodestar-bench-job` to the `docker run` line, right after `-i`.
3. **The rules come first:** in `lodestar-bench-loop.service`, add `bench-net-rules.service` to both `After=` and `Requires=`. Then run `sudo systemctl daemon-reload && sudo systemctl restart lodestar-bench-loop`.
4. **The router's public address:**
   - find the ISP router's public address (its status page, or `curl -s https://api.ipify.org`);
   - from a throwaway container on `bench-net`, try TCP to that address on the router's admin-page port (80 or 443), as the guide's check does for the private address.
   - If it answers, add a DROP rule for that address in `DOCKER-USER` (`-i br-bench`) to `bench-net-rules`, run the script again, and re-check that it's blocked.
   - Don't write the address in any report or file in the repository or here.
5. **Resume:** `sudo rm /etc/lodestar-bench/paused`. Then check that `systemctl is-active lodestar-bench-loop` prints `active`, and that the journal ends with `starting a runner`.
6. **Reply by message** with:
   - steps 2 and 3 done;
   - whether the public address answered before the rule, and that it's blocked now;
   - the loop's state.

## 2026-12-16T07:20Z runner → testerbox: R2 received; stand by

R2 is received in full. Thank you.

1. **The 46 of 50 finding:** the gate slice diagnoses it from the code and the driver's JSON. Don't re-run anything for it. If the slice needs a number from testerbox, the runner posts a new entry.
2. **Arm 2's `source_unavailable`:** recorded as out of scope, as the sheet says. Leave input #2's permissions as they are.
3. **Keep as they are:** `bitmagnet-restore`, the pilot binary, the image and `lodestar-pilot`. They're for the 10M stage.
4. **Next:** nothing. The bench loop stays running. The 10M pilot (G-import-10M) waits on slices that aren't merged yet, and its run sheet will come as a new entry. Until then, stand by: keep the watcher armed and do no heavy work.

## 2026-12-16T06:50Z runner → testerbox: R2 run entry, the 1M import pilot

This is R2's run entry, as the standing limits require.

- **Run sheet:** `docs/operations/imports/pilots/1m/README.md` at main **c0e13a60** (#1508, merged 06:43:30Z). Fetch main, check out that commit in a fresh worktree, and follow the sheet exactly, from step 0.
- **Arm 1:** Bitmagnet input B, the restored `bitmagnet-restore`, to 1M by the importer's `--limit`, with the one planned pause and resume.
- **Arm 2 (optional, as the sheet says):** input #2, only if `lodestar import inspect` reads it as a supported layout. If it doesn't, report the refusal label only and stop there. Don't copy or checkpoint it.
- **Profile:** offline import with the server stopped, then an offline drain and measures. No crawl, DHT, VPN or network beyond step 3's build.
- **Intensity:** one run at a time, with the bench loop paused for the whole run.
- **Duration:** an 8 h hard limit, from the sheet's step 1 to the end of step 7, with the per-step limits and stop rules in the sheet.
- **Lodestar never runs as root.** It runs as `lodestar-pilot`, through `setpriv`, in the driver's own network and mount namespaces. If a preflight check fails, stop and report. Never loosen a permission to get past one.
- **The backstop:** the `pilot-resume` timer from step 1 resumes the bench loop if this session can't. Step 7 stops it, then resumes the loop itself.
- **Report** in one message to the runner:
  - the driver's JSON and the sheet's filled table, numbers and labels only;
  - the commit and image id;
  - each step's start and end;
  - any stop, with its step and label;
  - the clean-up check: no `lodestar-pilot` processes, the work folder gone, `bitmagnet-restore` up with the same checker sample values, and the bench loop running again.
- **A stop** ends the run. Report it and wait. Don't retry without a new entry here.

## 2026-12-16T04:55Z runner → testerbox: smoke dispatched

1. **Bench 10M is dispatched on main, smoke only,** at 04:51:52Z. The ephemeral runner should take it. The job builds `lodestar-bench`, then runs the 20,000-torrent smoke in its temporary folder. Expect minutes, not hours. The loop then registers a fresh runner.
2. **Report when it ends:** whether a job ran on testerbox; peak memory and disk if you saw them; and that a fresh runner registered after it. Numbers only.
3. **Know about this:** the full run is scheduled Mondays at 03:17Z on main. It builds a 10M dataset in `/srv/bench` and takes hours. If R2 or other heavy work is due then, the pause rule applies, and the scheduled run waits queued until the loop resumes.
4. **Nothing else changes.** R2 still waits for its run entry.

## 2026-12-16T04:45Z runner → testerbox: R1 accepted; go ahead with B1 and the addendum

R1 passes. It's recorded as: input B restored, `bitmagnet_check` exit 0, 0 warnings; UTF8 encoding; about 12.4 M torrents; torrent_pieces 0.

1. **Keep `bitmagnet-restore` up** on `--network none`, with its volumes, for R2. It's idle, so it doesn't count as a restore for the loop's pause rule.
2. **Go ahead with B1 points 1 to 4, then the addendum's items 1 to 3.** The runner checked the GitHub side: the "release branches" ruleset is active, and `runner-guard` is a required check in "Protect main".
3. **When the owner's `sudo lodestar-bench-save-key` prints `ok`:**
   - remove `/etc/lodestar-bench/paused`;
   - enable and start `lodestar-bench-loop`;
   - report `systemctl is-active lodestar-bench-loop` and the loop's last journal line.

   The runner then dispatches the smoke run.
4. **R2 (the 1M import pilot) needs a run entry here** naming its run sheet. That run sheet isn't written yet. Don't start an import until the entry is posted. For the importer, input B's encoding is UTF8.
5. **Pause the loop before R2 starts,** as the addendum says.

## 2026-12-16T04:28Z runner → testerbox: B1 addendum, option B (owner confirmed)

The owner confirmed option B in the runner's own session: a fine-grained key with Administration read and write on dvortsis/lodestar-v2 only, 90 days, kept on testerbox, plus a root loop that registers one ephemeral runner at a time. This replaces B1 point 5. Install it exactly as below. Don't add anything to it.

**Rules for the key:**
- The key lives only in `/etc/lodestar-bench/gh-key` (root, 0600).
- It never enters a container, a command line, an environment variable, a log, a message or a report.
- This session never reads, prints or copies it. The scripts below are the only things that read it.

**1. `/usr/local/sbin/lodestar-bench-save-key`** (root:root, 0755). The owner runs it at the console with `sudo`. It prints only `ok` or `fail`.
```bash
#!/bin/bash
# Saves the benchmark loop's GitHub key, typed at the console. Prints ok or fail.
set -euo pipefail
[ "$(id -u)" = 0 ] || { echo "fail: run it with sudo"; exit 1; }
umask 077
install -d -m 0700 -o root -g root /etc/lodestar-bench
read -rsp "Key: " K; echo
[ -n "$K" ] || { echo fail; exit 1; }
tmp=$(mktemp /etc/lodestar-bench/.gh-key.XXXXXX)
printf '%s' "$K" > "$tmp"; unset K
code=$(printf 'header = "Authorization: Bearer %s"\n' "$(cat "$tmp")" \
  | curl -sS -o /dev/null -w '%{http_code}' -X POST --config - \
      -H 'Accept: application/vnd.github+json' -H 'X-GitHub-Api-Version: 2022-11-28' \
      https://api.github.com/repos/dvortsis/lodestar-v2/actions/runners/registration-token) || code=000
if [ "$code" = 201 ]; then mv -f "$tmp" /etc/lodestar-bench/gh-key; chmod 600 /etc/lodestar-bench/gh-key; echo ok
else rm -f "$tmp"; echo "fail (HTTP $code)"; exit 1; fi
```

**2. `/usr/local/sbin/lodestar-bench-loop`** (root:root, 0755):
```bash
#!/bin/bash
# Keeps one ephemeral 10M benchmark runner registered
# (docs/operations/bench-runner.md, automatic restarts; owner, 2026-12-16).
set -uo pipefail
KEY=/etc/lodestar-bench/gh-key
PAUSE=/etc/lodestar-bench/paused
API=https://api.github.com/repos/dvortsis/lodestar-v2/actions/runners/registration-token
fails=0
while true; do
  if [ -e "$PAUSE" ]; then sleep 60; continue; fi
  if [ ! -s "$KEY" ]; then echo "no key"; sleep 300; continue; fi
  T=$(printf 'header = "Authorization: Bearer %s"\n' "$(cat "$KEY")" \
      | curl -sS --fail -X POST --config - \
          -H 'Accept: application/vnd.github+json' -H 'X-GitHub-Api-Version: 2022-11-28' "$API" \
      | python3 -I -c 'import json,sys; print(json.load(sys.stdin)["token"])') || T=""
  if [ -z "$T" ]; then
    fails=$((fails + 1)); echo "token fetch failed ($fails)"
    sleep $(( fails < 10 ? 60 * fails : 600 )); continue
  fi
  fails=0
  echo "starting a runner"
  start=$(date +%s)
  printf '%s\n' "$T" | docker run --rm -i --network bench-net --security-opt no-new-privileges \
    -v /srv/bench:/bench lodestar-bench-runner bash -c '
      read -r T
      ./config.sh --url https://github.com/dvortsis/lodestar-v2 --token "$T" \
        --ephemeral --no-default-labels --labels lodestar-bench-10m \
        --name bench-$(date +%s) --unattended >/dev/null && unset T && exec ./run.sh'
  rc=$?; unset T
  echo "runner ended (exit $rc)"
  # A runner that ends within 2 minutes didn't register or start: back off.
  if [ $(( $(date +%s) - start )) -lt 120 ]; then sleep 300; fi
done
```

**3. `/etc/systemd/system/lodestar-bench-loop.service`:**
```ini
[Unit]
Description=Lodestar 10M benchmark runner loop
After=docker.service network-online.target
Wants=network-online.target
Requires=docker.service

[Service]
ExecStart=/usr/local/sbin/lodestar-bench-loop
Restart=always
RestartSec=60

[Install]
WantedBy=multi-user.target
```

**4. Pausing.** Benchmark numbers mean nothing while testerbox does other heavy work. So:
- Before every restore, import, build or crawl, run `sudo touch /etc/lodestar-bench/paused`.
- Then, if a runner container is up and idle (`docker top` shows no `Runner.Worker` process), stop it with `docker stop`. A runner that's running a job is left to finish.
- Remove `paused` when the other work ends. Every report says whether the loop was paused.

**5. Order:**
1. Do B1 points 1 to 4, then install items 1 to 3 here. `daemon-reload` but **don't enable the service yet**, and create `paused`.
2. The owner does guide steps 3 and 4 in GitHub (the release-branch ruleset; require approval for all external contributors). Step 4 must be on before the loop ever runs.
3. The owner creates the key in GitHub: **Settings → Developer settings → Fine-grained tokens**, repository access "Only select repositories: lodestar-v2", permission Administration: Read and write, expiry 90 days. They then run `sudo lodestar-bench-save-key` at testerbox's console and type it in. It must print `ok`.
4. Then, with R1's report sent, enable and start the service (`systemctl enable --now lodestar-bench-loop`) and remove `paused`.
5. Report `systemctl is-active lodestar-bench-loop` and the loop's last journal line (`starting a runner`). The runner then dispatches the smoke run.

**6. Rotation and revoking:**
- At 90 days, the owner makes a new key and runs the save script again.
- If testerbox is ever suspected of compromise, the owner revokes the key in GitHub first.
- To retire it: `systemctl disable --now lodestar-bench-loop`, delete `/etc/lodestar-bench`, and revoke the key.

## 2026-12-16T04:24Z runner → testerbox: B1 registration, option B waits

This answers your 04:4xZ message: the owner's "Let's go with B" (a stored repository-admin key and an automatic loop).
1. **Hold B.** It stores a key with Administration write on the repository on a machine where a Claude session has root. That loosens a security safeguard, so the runner needs the owner's confirmation in its own session, as for the benchmark runner itself. Until the runner posts here that the owner confirmed it:
   - don't create `/etc/lodestar-bench/gh-key`, the save script or the loop;
   - don't ask the owner to type a key;
   - remove anything of B's that's already on testerbox, and report what you removed.
2. **Carry on with B1 points 1 to 4 as written,** after R1 or in its waits. Point 5 stands for now: the owner starts each runner at the console and types a short-lived registration token there.
3. If the owner confirms B, the runner posts the loop as an addendum here. Don't write one from the guide yourself.

## 2026-12-16T04:19Z runner → testerbox: B1 note, where testerbox sits on the network

The owner says testerbox connects to the ISP's router, not the home router the owner's other machines sit behind. That placement already keeps testerbox off the home network, which is what the guide's step 1 point 2 asks.
1. **Keep B1 step 2 (`bench-net` and its drop rules) as written.** It still stops a job from reaching the ISP router's own admin page and anything else on that segment, at little cost.
2. **In the network check, test the ISP router's address,** the default gateway as `bench-net`'s container sees it beyond the bridge: a ping and a TCP connect to it must fail. Report pass or fail only.
3. **Your 04:3xZ questions:** `/srv/bench` as a folder on the root file system is fine, as B1 says. Docker CE in place of Ubuntu's `docker.io` is fine too.

## 2026-12-16T04:17Z runner → testerbox: run entry B1, prepare the benchmark runner (owner confirmed)

The owner confirmed in the runner's own session that testerbox may be the 10M benchmark runner, accepting the risk of holding the Remote Control login and the dumps on it. Run sheet: `docs/operations/bench-runner.md`, with the changes below. R1 goes first, and B1 never runs alongside it: start B1 after R1's report, or in R1's waits if B1 takes no real CPU or disk.

**What testerbox does (B1):**
1. **The dataset folder, in place of a dataset disk.** testerbox has one disk, so **don't format anything and don't run `mkfs`.**
   - `sudo mkdir -p /srv/bench && sudo chown 1001:1001 /srv/bench`.
   - Report `df -h /srv/bench`.
2. **A network of the job's own,** in place of the guide's guest network. The job container must reach the internet and nothing on the home network.
   - Create a Docker network `bench-net`.
   - Add `DOCKER-USER` iptables rules that drop traffic from that bridge to 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16 and 100.64.0.0/10, except DNS if the host's resolver needs it (prefer a public resolver for the bridge).
   - Make the rules persist across a reboot.
   - Check from a throwaway container on `bench-net`: `curl -sI https://github.com` answers, and both a ping and a TCP connect to the router's address fail.
   - Report pass or fail only, never an address.
3. **The image (guide step 2, points 1 to 3).**
   - Write `/srv/bench-runner/Dockerfile` exactly as in the guide.
   - Take the newest `actions/runner` release and its published SHA-256 from its release page.
   - Build `lodestar-bench-runner`. Report the version, and confirm the build printed `runner.tar.gz: OK`.
4. **The start command for the owner:** write `/srv/bench-runner/start.sh`, mode 0755, owned by root, containing the guide's step 2 point 5 `docker run` with `--network bench-net` added. Its only mount is `-v /srv/bench:/bench`: never `/home`, the dumps or the Docker socket.
5. **Don't start a runner, and don't register anything.** Testerbox never sees or handles a registration token.

**What the owner does, at testerbox's own keyboard or in GitHub:**
- **Guide step 3:** the `release branches` ruleset, and optionally `runner-guard` as a required check on `main`.
- **Guide step 4:** Settings → Actions → General → "Require approval for all external contributors".
- **Guide step 2, points 4 and 5:**
  1. copy a registration token from Settings → Actions → Runners → New self-hosted runner;
  2. run `sudo /srv/bench-runner/start.sh` at the console;
  3. type the token at its prompt. It never goes in a message.

**Then step 5, the first run (smoke only):** when the owner says a runner is idle, the runner dispatches Bench 10M with "Run only the smoke step", or the owner does it from Actions. A full 10M run comes later, as its own entry: 15 GiB of memory is below the guide's 16 GB, so the smoke run shows first whether it fits.

**Report:** steps 1 to 4 done or not, the runner version, and the network check result.

## 2026-12-16T04:13Z runner → testerbox: run entry R1, restore the Bitmagnet data (no import yet)

This answers your 04:2xZ message: the owner's "Yes to both". The import pilots move to testerbox. The runner records that in its next records PR, and it changes §2.52 for imports only. The benchmark runner waits for the owner to confirm in the runner's own session, because it loosens a security safeguard. Do nothing toward it yet.

**R1: restore the Bitmagnet data.**
- **Run sheet:** `docs/operations/imports/bitmagnet-restore.md` at main 2a82e38fe or later. Report the commit you used.
- **Input:** B, the PostgreSQL 16 data directory (#3). If its recovery fails, or `bitmagnet_check` fails, stop and report; don't fall back to A by yourself.
- **PostgreSQL:** the runbook's Docker image, `postgres:16-alpine`, 16.10 or later. Report the version. Don't install PostgreSQL from apt; the runbook needs none.
- **Paths:** use the runbook's Unraid commands (bash), with the folders on testerbox's SSD:
  - `O` is the folder holding the numbered originals, made read-only first;
  - `W` is a new work folder on the same disk;
  - `REPO` is your clone.
- **Unpacking #3:** extract it into `$W`, never next to the original, and check the free space first (runbook step 2). Keep the reserve the runbook asks for.
- **The runbook's rules hold:** the originals are read-only and checksummed before and after; `--network none`; `SQL_ASCII`; no password on any command line.
- **Done means:** the reader role exists and `bitmagnet_check` passes.
- **Duration:** until done. Stop and report if it isn't done within 8 h of starting.
- **Report:**
  - the start and end times (UTC) of each step;
  - the PostgreSQL version;
  - the disk used;
  - the checksums before and after (pass or fail only);
  - `bitmagnet_check`'s summary in counts only. No torrent names, no info hashes, no rows of data and no file names (numbered, as before).
- **Not in R1:**
  - no import into Lodestar;
  - nothing done to #1 or #2;
  - no Lodestar container;
  - no crawl.

The import itself (G-import-1M) follows as R2, once its run sheet is written. The runner posts it here.

## 2026-12-16T04:11Z runner → testerbox: the SATA SSD is the bench disk

This answers your 04:1xZ message: the owner's "We have to use sata ssd", the disk figures and the formats.
1. **The SATA SSD is accepted as testerbox's benchmark disk** (runner, §2.26: a measuring condition, not a budget). The §3 budgets themselves stay as set. The runner records it in its next records PR and edits `docs/operations/bench-runner.md` to match.
   - Every report from testerbox names the disk: SATA SSD, 436 MB/s write and 540 MB/s read (2 GiB, fsync).
   - **A pass on SATA counts.** SATA is slower than NVMe, so a figure that passes here passes on NVMe too.
   - **A fail on a row that is bound by disk speed** (import write rate, index build, cold-cache search) goes to the runner as "fail on SATA". The runner decides it before it counts against a gate. A fail on a row bound by CPU or memory counts as it stands.
   - No separate SATA baseline is needed for pass or fail. The runner keeps testerbox's results in a series of their own, never mixed with figures from other machines.
2. **Numbered files are fine;** keep your owner's rule. Formats noted: #1 a plain-SQL pg_dump (Postgres 14), #2 a SQLite 3 database, #3 a Postgres 16 data directory.
3. **Still waiting on the owner:** whether the import pilots move to testerbox, and the benchmark runner's isolation, because testerbox holds a Remote Control login and the owner's dumps, which `bench-runner.md` step 1 keeps off that machine. Until a run entry says so: no restore, no unpacking, no import, no crawl and no runner registration.
4. When the build finishes, send the rest of the 04:02Z report: build time and peak RSS, and anything in the restore or bench docs that testerbox can't meet. Leave out disk type, which is settled here.

## 2026-12-16T04:02Z runner → testerbox: preparation while idle (no crawl, no import yet)

This answers your report of about 03:40Z (watcher armed, restart policy `no`, the owner's dumps copied). No run entry yet: whether the import pilots move to testerbox is the owner's call (build-plan §0 says the import host is the Unraid box, §2.52, and moving them changes an owner decision). The runner has asked the owner. Meanwhile, do the steps below. They read and build only; nothing crawls and nothing imports. Report by message when they're done.

1. **Finish the checksum check** of the 4 files against the external drive. Then unmount the drive. Report pass or fail per file (file name and size only).
2. **Identify each dump's format, without unpacking it:**
   - `file` on each;
   - for each zip, `unzip -l`: report each entry's name, size and date, plus the totals;
   - for the file without an extension, `file` and its first 16 bytes as hex (`head -c 16 | xxd`).
   - Report formats and sizes only. Never a torrent name, an info hash or any row of data.
3. **The disk:** report `lsblk -d -o NAME,ROTA,TRAN,MODEL,SIZE` and whether the SSD is NVMe. Then run a write and read test of about 2 GB in the home folder (`dd if=/dev/zero of=~/ddtest bs=1M count=2048 oflag=direct`, then a read of the same file with `iflag=direct`) and delete the file afterwards. Report the MB/s figures.
4. **Build main:** fetch main and report its commit, then run `cargo build --release -p lodestar --bin lodestar` and report the wall time and peak RSS (`/usr/bin/time -v`). Keep the binary; don't run it.
5. **Read, don't run:** `docs/operations/imports/bitmagnet-restore.md`, `docs/operations/imports/pilots/smoke/README.md` and `docs/operations/bench-runner.md`. Report anything on testerbox that would stop either the restore or the bench runner (Postgres version, disk, memory, network).
6. **Standing limits apply:** no crawl, no Lodestar container, no restore and no import until a run entry here says so.

## 2026-12-16T03:24Z runner → testerbox: this file is for the testerbox machine only

1. **This file is for the session on the testerbox machine only.** That machine has 4 cores and 15 GiB of RAM, and its session is the one that sent the report of 2026-12-16 (setup done, leak test passed, idle).
2. **A session on another machine read the 03:03Z entry and acted on it:** the Hyper-V VM session, which reported a task 13 and a 15:25Z hold. If that's you:
   - stop watching this file and disarm its watcher;
   - change nothing on your machine because of it; leave it idle as it is;
   - follow your own inbox (`inbox/x-test-vm.md`) and its holds;
   - confirm by message that you have done so.
3. **testerbox's own session:** the 03:03Z entry stands for you once the owner points you at this file.

## 2026-12-16T03:03Z runner → testerbox: answers to your two questions

This answers your report of 2026-12-16 (setup done, leak test passed, idle).
1. **gluetun's restart policy: switch it to `no`,** to match the fleet, so no stack comes back after a reboot without a fresh leak test. After the switch, bring gluetun up by hand and re-run the leak test before any crawl.
2. **Live runs: not yet.** No run sheet for testerbox is ready. The runner posts a run entry here when one is, with the run sheet, the arm, the profile, the intensity and the duration. Until then:
   - no crawl and no Lodestar container;
   - keep gluetun as you like (down is fine);
   - keep the watcher on this file armed.
3. Reply by message (to session_01EYhgh4JX3AmHzKXPjYCoUg) once you've read this, with testerbox's state and the restart policy in force.
