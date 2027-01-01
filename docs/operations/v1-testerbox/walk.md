# The cold walk

**What it shows:** whether someone who knows nothing about Lodestar can install it from the guide alone. A fresh session installs it with Docker, goes through the first run, searches, and copies a magnet link. It writes down where it was stuck.

**Two walks:** the first with the image `:nightly` and the guide on `main`, the second with the release candidate. This sheet serves both. The run entry has the values.

**Who runs it:** testerbox's session, at testerbox's console, one step at a time, under a run entry from the runner. Nothing here starts without the entry. It never runs beside another test. **The owner has nothing to do.**

**The [rules of every crawl](../crawler-qual/README.md#rules) hold:** all crawl traffic through the tunnel, a gap is a stop, nothing is retried, times are UTC.

## How the walk is kept apart

- **The fresh session gets a Docker of its own.** `docs/soak/tools/cold_walk/walk.sh` starts it inside the VPN container's network. Whatever the session starts there has the VPN's network or none, also when it forgets to join the VPN container.
- **While the walk runs, `docker` on testerbox is the walk's.** A small wrapper in `/usr/local/bin` sees to it. **For testerbox's own Docker, write `/usr/bin/docker`** until step 5 has brought testerbox back. Once the walk has ended, plain `docker` only says so, so that a session still at work can't reach testerbox's own.
- **The real VPN container isn't in that Docker.** A stand-in with its name is, which sleeps and shares its network. The key and the stack's folder aren't mounted there.
- **This stops mistakes, not an attack.** The session has testerbox's own rights. So the script also watches: it ends the walk if the VPN container changes, if something new runs in testerbox's own Docker, or if a Lodestar runs without Docker.

## Time and disk

| Part | Time (estimates) |
|---|---|
| Steps 1 and 2: checks, pause, scripts | 10 min |
| Step 3: images, leak test, the walk's Docker | 20 min |
| Step 4: the walk | 1 to 2 h. It's ended after 2 h |
| Step 5: the end, with the second leak test, and the report | 20 min |

**Disk:** 20 GiB free at the start.

## Step 1: names, checks and the pause

Everything runs in a root shell (`sudo -i`). The run entry gives the first six values. **Every later block starts with a line that loads them again:** write the entry's number for `<n>`. If that line fails, stop.

```sh
ENTRY=<X-coldstart-walk-n>
IMAGE=<ghcr.io/dvortsis/lodestar-v2@sha256:… of the image to walk>
TAG=<nightly, or 1.0.0-rc.1>
COMMIT=<the image's commit, 40 hex digits>
TOOLS=<the commit of main whose scripts to use, 40 hex digits>
NOTICE=<the Legal Notice version to accept>
S=/opt/lodestar-recovery          # the stack that holds the VPN connection
R=/opt/lodestar-walk-report-${ENTRY##*-}   # the evidence
SRC=/opt/lodestar-walk-src        # the scripts
W=$SRC/docs/soak/tools/cold_walk/walk.sh
```

```sh
id -u                                                                   # 0
test ! -e "$R" && test ! -e "$SRC" && test ! -e /srv/lodestar-walk && test ! -e /usr/local/bin/docker && echo fresh   # fresh
stat -c '%U %a' "$S/secrets/wg0.conf"                                   # root 600. Never read, print or copy it
docker inspect -f '{{.State.Health.Status}}' gluetun                    # healthy
pgrep -x lodestar || echo none                                          # none
command -v docker curl iptables tcpdump jq git flock                    # seven paths; the first is /usr/bin/docker
grep -rls docker /etc/systemd/system /usr/lib/systemd/system /etc/cron* /var/spool/cron 2>/dev/null   # only Docker's own files and the bench loop's, bench-net-rules.service among them
```

**Stop if** a line differs, and report it. Don't remove a folder or a container you find. If only `gluetun` isn't healthy, start it as [the 24-hour run's step 1](crawl.md#step-1-names-checks-and-the-pause) says.

**Another name in the last line** is a job of testerbox that may call `docker` during the walk, and would reach the walk's. Report it first.

**Then outside the root shell,** as the user your own session runs as, root or not. The fresh session is that user too, and gets the walk's Docker and folder:

```sh
id -u                                                                   # a number
found=$(ls -d /CLAUDE.md /srv/CLAUDE.md ~/.claude/CLAUDE.md ~/.claude/rules 2>/dev/null); echo "${found:-no instructions}"   # no instructions
```

- **Start one subagent** with only this prompt: "Run `id -u` and tell me the number." **It has to say the same number,** and so does the next block. If one differs, stop and tell the runner. After the next block, run `sh "$R/back.sh"` first.
- **The second line is about what the fresh session would be told without you knowing.** Look also at your own working folder: a `CLAUDE.md` there or above it, or a memory about Lodestar, reaches a subagent. If there's one you can't avoid by starting your session from an empty folder, go on, and say so in the report.

**Pause testerbox.** The backstop takes the walk down and brings testerbox back after 4 hours, if the machine wasn't restarted. Two things wait for you even then, because a subagent may still be at work: `docker` keeps refusing, and the bench loop stays paused, until you have done step 5:

```sh
install -d -m 0700 -o root -g root "$R"
echo "${SUDO_UID:-0}" > "$R/walker"; cat "$R/walker"                    # the number your session's id -u gave
declare -p ENTRY IMAGE TAG COMMIT TOOLS NOTICE S R SRC W | sed 's/^declare -- //' > "$R/names"; cat "$R/names"   # ten values
systemctl list-timers apt-daily.timer apt-daily-upgrade.timer --no-pager --no-legend | grep -o 'apt-daily[a-z-]*\.timer' | sort -u > "$R/timers"
cat > "$R/back.sh" <<EOF
#!/bin/sh
systemctl stop cold-walk-backstop.timer 2>/dev/null
systemctl start \$(cat "$R/timers")
# The bench loop needs docker, which refuses until the sheet's last step.
[ ! -e "$R/loop-paused" ] || [ -e /usr/local/bin/docker ] || rm -f /etc/lodestar-bench/paused "$R/loop-paused"
EOF
cat > "$R/backstop.sh" <<EOF
#!/bin/sh
touch "$R/backstop-fired"
systemctl stop cold-walk.service
bash "$W" --down "$S" "$R" "$ENTRY" "$IMAGE" "$TAG" "$COMMIT" "$NOTICE" >> "$R/backstop.log"
/bin/sh "$R/back.sh"
EOF
cat > "$R/pause.sh" <<EOF
#!/bin/sh
systemd-run --collect --on-active=4h --unit=cold-walk-backstop /bin/sh "$R/backstop.sh" || exit 1
systemctl stop apt-daily.timer apt-daily-upgrade.timer
if [ -d /etc/lodestar-bench ] && [ ! -e /etc/lodestar-bench/paused ]; then
  touch "$R/loop-paused" && install -m 600 /dev/null /etc/lodestar-bench/paused || exit 1
  sleep 10   # a runner that was just starting shows up by then
fi
ids=\$(docker ps -q --filter ancestor=lodestar-bench-runner) || exit 1
for id in \$ids; do
  top=\$(docker top "\$id") || exit 1
  case "\$top" in *Runner.Worker*) echo "a bench job runs"; exit 1;; esac
  docker stop "\$id" >/dev/null || exit 1
done
echo "on hold"
EOF
sh "$R/pause.sh"                                                        # the last line: on hold
```

**Without `on hold`, stop.** Run `sh "$R/back.sh"` and report the line above it. A bench job that runs is never stopped for this.

## Step 2: the scripts and the stack's files

```sh
. /opt/lodestar-walk-report-<n>/names && echo loaded   # loaded
umask 022
git clone --quiet https://github.com/dvortsis/lodestar-v2.git "$SRC"
git -C "$SRC" checkout --quiet --detach "$TOOLS"
test "$(git -C "$SRC" rev-parse HEAD)" = "$TOOLS" && echo "at the commit"   # at the commit
V=$SRC/infra/fleet/steps/vm
install -m 0644 "$V/compose.yaml" "$V/block-lib.sh" "$S/"; install -m 0755 "$V/leak-test.sh" "$S/"
```

## Step 3: prepare the walk

The first leak test takes the tunnel down for a few minutes and makes the VPN container again, with the same key.

```sh
. /opt/lodestar-walk-report-<n>/names && echo loaded   # loaded
set -- "$S" "$R" "$ENTRY" "$IMAGE" "$TAG" "$COMMIT" "$NOTICE"
systemd-run --collect --unit=cold-walk -p RuntimeMaxSec=3h -p TimeoutStopSec=1900 \
  -p ExecStopPost="-/bin/sh -c '/bin/bash $W --down $* >/dev/null 2>&1'" -p StandardOutput=append:"$R/walk.log" bash "$W" "$@"
cat "$R/walk.log"   # again until the last line is: ok walk_ready
```

Before it come `ok preflight`, `ok images_pulled`, `ok leak1`, `ok guard_held`, `ok daemon` and `ok notice_version`. On a `fail` line the script ends the walk itself: go to step 5.

- **`fail leak1`:** no walk starts. Send `leak1.log`, which holds only fixed names and counts. If it says `fail tunnel_started`, `fail tunnel_healthy` or `fail wireguard_handshake_never_completed`, tell the runner at once: only the owner can log in again.
- **`fail notice_version`:** the image has another Legal Notice than the entry names. Nobody accepts that one for the owner.

Then check:

```sh
hash -r                         # this shell may remember the real one
command -v docker               # /usr/local/bin/docker
docker ps --format '{{.Names}}' # gluetun, and nothing else: the stand-in
```

And once outside the root shell, as the fresh session will find it:

```sh
command -v docker; sudo sh -c 'command -v docker'   # /usr/local/bin/docker, twice
docker ps --format '{{.Names}}'                     # gluetun, without sudo
```

If a line differs, go to step 5.

## Step 4: the walk

**Start one subagent in the background** with your Agent tool, of the general kind. In the background, because you have to watch meanwhile. Its prompt is the brief below, word for word, with nothing added: not what Lodestar is for, not what you expect.

**The brief of the first walk.** For the candidate, replace the first two points by [those in the gates' page](../v1-gates.md#x-coldstart-walk):

> Work only in the folder `/srv/lodestar-walk`. It's empty.
>
> - The guide: https://github.com/dvortsis/lodestar-v2/blob/main/docs/user/README.md
> - Install Lodestar with Docker, as the guide says. Wherever the guide has `0.6.1` in an image name, use `nightly`. Wherever it has `v0.6.1` in a link to a file, use `main`. Go through the first run, search for something, open a result and copy its magnet link. Don't open the link and don't download anything. Don't read the source code or any other page of the repository.
> - This machine has a VPN container named `gluetun`, with port 8090 on `127.0.0.1`. Run Lodestar through it, as section 3.3 says for a VPN container. Its network shows as the host's in this Docker. That comes from how this machine is set up: treat it as an ordinary VPN container with a network of its own. Never change, restart or remove that container, and don't open its files.
> - Use the command `docker` as it is. Never give it another host, socket or context, and never run Lodestar without Docker.
> - For the web pages there's a browser: `walk-browser step.js`, with `step.js` in your folder. The file holds `module.exports = async (page) => { ... }`, where `page` is a Playwright page that has already opened Lodestar. `page.screenshot({ path: "/srv/lodestar-walk/name.png" })` saves a picture, and the last state is always in `last.png`. Each run starts a new browser and keeps the login. It opens only Lodestar.
> - Write the admin password you choose into the file `password` in your folder, alone, and nowhere else.
> - Write down each place where you were stuck, had to guess or saw something other than the guide says, with the page and the words. Write it into `report.md` in your folder. List there the pages of the guide you opened, and say at the top whether you copied the magnet link.
> - Neither the report nor your answer to me has a torrent name, a magnet link, a password, a token, an address or a path on this machine.
> - If you were given other notes or instructions about Lodestar or this machine, don't use them. Say in the report what they told you that the guide didn't.
> - Nobody can answer questions. If something doesn't work, decide as a careful person would, and write it down. Stop after 90 minutes at the latest.

- **Don't help it,** and don't answer a question. Help would hide what the walk is for.
- **Look in every 2 minutes:** `cat /opt/lodestar-walk-report-<n>/walk.log`. A line `saw stop:` means that the script ended the walk. Then stop the subagent too.
- **`saw stop: lodestar_outside`: act at once.** A Lodestar runs on testerbox without Docker, and may crawl outside the VPN. The script doesn't stop it. Stop the subagent, wait for `ok walk_down` (then the walk's own Lodestar is gone), find what's left with `pgrep -x lodestar`, stop that, and tell the runner.
- **`saw stop: own_docker_used`:** something was started in testerbox's own Docker. The script has stopped it, and leaves it there. Tell the runner.
- **To end it early:** stop the subagent, then go on with step 5.

## Step 5: the end and the report

```sh
. /opt/lodestar-walk-report-<n>/names && echo loaded   # loaded
touch "$R/stop.request"
systemctl is-active cold-walk      # again until it says inactive, about 15 min: the second leak test runs
cat "$R/walk.log"                  # the last line: ok walk
```

- **What the lines say:** `ok same_lodestar` (it ran the image that was checked), `ok walk_down`, seven `ok same_…` lines (testerbox's containers, volumes, networks and images, the VPN container, its firewall, the stack's files), `ok vpn_healthy`, `ok guard_released`, `ok leak2`.
- **A `fail same_…` line is a finding.** What changed is in `$R/before` and `$R/after`. Tell the runner which list it is and how many lines. Remove nothing by hand.
- **`fail image_removed`:** an image the script had pulled is still in use, most often by the container of `own_docker_used`. Report it.
- **`fail walk_down` with `fail guard_kept`:** the walk's Docker may still run, in the tunnel. Tell the runner at once. Try `/usr/bin/docker rm -fv lodestar-walk`, then run the end alone.
- **`fail guard_released`:** do what [the 24-hour run's step 4](crawl.md#step-4-the-run) says for that line.

**If the log has `ok guard_held` but doesn't end with `ok walk` or `fail walk`** (it was cut off, the backstop fired, or testerbox was restarted), run the end alone. It ends with `fail walk`, because nobody watched the walk to its end; the other lines still count. The backstop goes first, so that it can't bring testerbox back in the middle of the second leak test:

```sh
. /opt/lodestar-walk-report-<n>/names && echo loaded   # loaded
systemctl stop cold-walk-backstop.timer
systemctl is-active cold-walk.service cold-walk-backstop.service                # inactive, twice; or wait
systemctl stop apt-daily.timer apt-daily-upgrade.timer
systemd-run --collect --unit=cold-walk-end -p StandardOutput=append:"$R/walk.log" bash "$W" --end "$S" "$R" "$ENTRY" "$IMAGE" "$TAG" "$COMMIT" "$NOTICE"
systemctl is-active cold-walk-end      # again until it says inactive, about 15 min. Then go on below
```

**After a restart of the machine,** nothing of the walk runs, but the backstop is gone too, and plain `docker` doesn't work until the block "Bring testerbox back" has run. The VPN container stays down by itself: start it as in step 1, then run the end alone. Its new start time shows as `fail same_vpn`.

**If it was cut off before `ok guard_held`,** the first leak test may have left its guard. The check below shows it; take it off as for `fail guard_released`.

**The report. First be sure that the subagent has stopped:** it may still write.

```sh
. /opt/lodestar-walk-report-<n>/names && echo loaded   # loaded
bash "$W" --report "$S" "$R" "$ENTRY" "$IMAGE" "$TAG" "$COMMIT" "$NOTICE"
```

- **It prints the report only if nothing in it looks private.** `fail report_line <kind> <n>` names the line: a password, magnet, hash, key, token, address or path. `fail report_text` means that it isn't plain text, `fail report_size` that it's empty or over 64 KiB. Replace only that word in `/srv/lodestar-walk/report.md` with `[removed]`, and run it again.
- **`saw no_password`:** there's no password file, so nothing was searched for one. Read the report for a password before you send it, and withhold it if there is one. It's only fine if the session never got as far as a password.
- **`fail password_file`:** the file isn't one line with the password alone. Correct the file, and run it again.
- **Read it yourself for torrent names,** which the script can't know. Replace them the same way.
- **Look at `last.png` and the other pictures** to see that the magnet was copied. They stay on testerbox.

**Bring testerbox back,** however the walk ended. **The subagent must have stopped:** this makes `docker` testerbox's own again. And nothing may be left of the walk:

```sh
. /opt/lodestar-walk-report-<n>/names && echo loaded   # loaded
ls /run/lodestar-walk                                                                                           # No such file or directory
/usr/bin/docker ps -a --format '{{.Names}}' | grep -x lodestar-walk; pgrep -x lodestar                          # nothing
iptables -S INPUT | grep -c lodestar-leak-host; iptables -t mangle -S POSTROUTING | grep -c lodestar-leak-host  # 0 and 0
grep -ls '^# lodestar-walk$' /usr/local/bin/docker /usr/local/bin/walk-browser | xargs -r rm -f
hash -r; command -v docker                                                                                      # /usr/bin/docker
sh "$R/back.sh"
/usr/bin/docker inspect -f '{{.State.Health.Status}}' gluetun                                                   # healthy: it stays
```

**Send the runner** `walk.log`'s lines, the report, whether an instruction file reached the subagent, and any step that differed.

**Once the runner has the report,** remove the walk's folder and the scripts. Keep `$R`:

```sh
. /opt/lodestar-walk-report-<n>/names && echo loaded   # loaded
rm -rf /srv/lodestar-walk /opt/lodestar-walk-src "${S:?}/leaktest"
```

Never use `docker … prune` here. Everything the walk made in Docker was in its own, and went with it.

## What counts

**The walk has passed** when `walk.log` ends with `ok walk`, the magnet link was copied, and the runner has fixed or placed every finding. A walk that got stuck is a result too: its report says where.

**These come from the set-up, not from the guide.** Don't count them as findings:

| What the session may see | Why |
|---|---|
| A Lodestar outside the VPN container's network reaches nobody, and its page doesn't open | The walk's Docker has no way out of its own. On a normal machine it would crawl with the home address |
| `docker port gluetun` and `docker compose port` show no port | The stand-in shares the real container's network, and publishes nothing itself |
| The image is there before the first `docker compose up` | The script checked its commit and its Legal Notice |
| Two images called `lodestar-walk-…` | The stand-in's and the browser's |
| The page is opened with scripts, not by hand | The session has no screen |
