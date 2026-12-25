#!/usr/bin/env bash
# Is the memory that 0.6.1 used on a large library the re-check of stored torrents, or 0.6.1?
# Offline: nothing crawls, and no VPN is needed.
#
# usage (root):  v061-recheck.sh NEW_IMAGE COMMIT LARGE_DATA
#                v061-recheck.sh --clean      what a killed run left behind (also ExecStopPost)
#   NEW_IMAGE   the image built from COMMIT, by id. LARGE_DATA, the large library, is only read.
#
# On one copy, whose stored filter version is set by hand so that:
#   v060r  the released 0.6.0 re-checks every stored torrent itself: 3 min without a request, then
#          25 min of load, as v061-memory.sh had them
#   v061u  0.6.1 makes its update but finds nothing to re-check: 3 min without a request
#   v061s  0.6.1 started once more: 3 min without a request
#
# Memory is in MiB: anonymous, shared and swapped-out memory of all the container's processes.
# Every line also goes to lines.txt in the report folder. Prints fixed names and numbers only.
set -uo pipefail
BASE=${V061_BASE:-/opt}
W=$BASE/lodestar-v061-recheck # everything the run makes, but the report; removed at the end
N=lodestar-v061-recheck       # its one container, and its network
MARK=$W/.made-by-v061-recheck
TIMERS="apt-daily.timer apt-daily-upgrade.timer"

save_log() { # the container's log goes with the container
  { echo "== container log"; docker logs "$N"; } >&2 2>&1
}
clean() {
  local pid t end
  trap '' HUP INT TERM
  for pid in $(jobs -p); do kill "$pid"; done >/dev/null 2>&1
  docker rm -f "$N" >/dev/null 2>&1
  docker network rm "$N" >/dev/null 2>&1
  if [[ -f $MARK ]]; then
    # Only the timers this run stopped.
    while read -r t; do
      case " $TIMERS " in *" $t "*) systemctl start "$t" >/dev/null 2>&1 || echo "fail timer_started" ;; esac
    done < <(cat "$W/timers" 2>/dev/null)
    # A copy the kill left running can still write for a moment.
    end=$((SECONDS + 60))
    until rm -rf --one-file-system "$W" 2>/dev/null && [[ ! -e $W ]]; do
      ((SECONDS < end)) || break
      sleep 1
    done
  fi
  if [[ -e $W ]] || docker inspect "$N" >/dev/null 2>&1; then echo "fail cleaned"; else echo "ok cleaned"; fi
}

[[ $EUID == 0 ]] || { echo "fail root"; exit 2; }
if [[ ${1:-} == --clean ]]; then
  pid=$(cat "$W/pid" 2>/dev/null)
  if [[ -n $pid ]] && cat "/proc/$pid/cmdline" 2>/dev/null | tr '\0' ' ' | grep -q 'v061-recheck'; then
    echo "fail still_running"
    exit 2
  fi
  [[ -e $W ]] || exit 0 # the run cleaned up itself
  clean
  echo "fail v061_recheck"
  exit 1
fi

NEW=${1:?image} COMMIT=${2:?commit} LARGE=${3:?large data}
# The released 0.6.0, by digest.
OLD=${V061_OLD_IMAGE:-ghcr.io/dvortsis/lodestar-v2@sha256:b2b9bc72c6c15516fc6b3e42a804d42dd803a53eaa9cb32855ea5288ed22b4f0}
# A trial on a small library can have shorter minutes.
MINUTE=${V061_MINUTE:-60}
SPARE_GIB=${V061_SPARE_GIB:-75}
PAUSED=${V061_PAUSED:-/etc/lodestar-bench/paused}
[[ $NEW =~ ^sha256:[0-9a-f]{64}$ && $COMMIT =~ ^[0-9a-f]{40}$ ]] || { echo "fail arguments"; exit 2; }
[[ ! -e $W ]] || { echo "fail work_folder_is_free"; exit 2; }
R=$BASE/lodestar-v061-recheck-report-$(date -u +%Y%m%dT%H%M%SZ)
mkdir -m 700 "$R" && mkdir -m 700 "$W" && : >"$MARK" && echo $$ >"$W/pid" || { echo "fail folders"; exit 2; }
exec 2>"$R/raw.log"
# A signal to the whole unit doesn't end tee before the last line is through.
exec 3>&1 > >(trap '' HUP INT TERM; exec tee -a "$R/lines.txt" >&3)
tee_pid=$!
finish() { # the one way out: clean up, then the last line
  local rc=$?
  clean
  if ((rc == 0 && passed)); then echo "ok v061_recheck"; else echo "fail v061_recheck"; rc=1; fi
  exec >&- 3>&-
  wait "$tee_pid"
  exit "$rc"
}
bad=0 passed=0
trap finish EXIT
trap 'exit 143' HUP INT TERM

die() { save_log; echo "fail $1"; exit 1; }
bg() { # in the background, so a signal ends this script at once, not after a long copy
  if [[ $1 == api ]]; then python3 -I "$W/api.py" "${@:2}" & else "$@" & fi # the client itself, so clean ends it
  wait $!
}
step() { local n=$1; shift; if bg "$@" >&2; then echo "ok $n"; else die "$n"; fi; }
bar() { local n=$1; shift; if "$@" >&2; then echo "ok $n"; else echo "fail $n"; bad=1; fi; }
api() { python3 -I "$W/api.py" "$@"; }
no_errors() { if api problems; then echo "ok $1"; else echo "fail $1"; bad=1; fi; } # and its warnings, by name
say() { # NAME api ARGS: run it with its lines shown, and stop on a failure
  local n=$1; shift
  if bg "$@"; then echo "ok $n"; else die "$n"; fi
}

start() { # IMAGE DATA [docker args...]: a new container on that folder
  local image=$1 data=$2; shift 2
  docker run -d --name "$N" --network "$N" --dns 127.0.0.1 --pull never --stop-timeout=60 \
    -v "$data:/data" -e TZ=Etc/UTC -e LODESTAR_INTENSITY=balanced -e LODESTAR_DHT_ENABLED=false \
    -e LODESTAR_SCRAPE_ENABLED=false "$@" "$image" >&2
}
stop() { # a clean stop: exit code 0, inside the 60 s the template gives it
  local t=$SECONDS
  docker stop "$N" >&2 && [[ $(docker inspect -f '{{.State.ExitCode}}' "$N") == 0 ]] || return 1
  echo "$((SECONDS - t))" >"$W/stop_s"
  ((SECONDS - t < 60))
}
remove() { save_log; docker rm "$N" >&2; }
version() { [[ $(docker logs "$N" 2>&1) == *"Lodestar started version=$1"* ]]; }
listing() { find "$1" -printf '%P %y %s %T@ %m %U %G\n' | sort; }
idle() { [[ -z $(docker ps -q --filter "volume=$1") ]]; } # no running container has it
copy() { # FROM TO: plain reads of the source, then the image's own account
  mkdir "$2" && cp -a "$1/." "$2/" && chown -R 65532:65532 "$2"
}
gib() { du -s --block-size=1G "$1" | cut -f1; }
free_gib() { df --output=avail --block-size=1G "$BASE" | tail -1 | tr -d ' '; }

cat >"$W/api.py" <<'PY'
"""The check's client: signs in, searches, reads the container. Standard library only.
Prints fixed names and numbers; never a name, an address or a path."""
import hashlib
import json
import os
import re
import sqlite3
import statistics
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

NAME = os.environ["V061_NAME"]
WORDS = ["1080p", "the", "x264 720p", "linux", "s01e01", "music flac", "2023", "web 2160p",
         "ubuntu iso", "season", "live", "collection", "fixture", "pdf", "of the"]
ANSWER = 180  # searches are asked until one answers, for this long
OPEN = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def fail(name):
    print("fail " + name, flush=True)
    sys.exit(1)


def docker(*args):
    """What docker prints, on either stream. On a busy machine it can be slow: asked three times."""
    for left in (2, 1, 0):
        try:
            got = subprocess.run(["docker", *args], capture_output=True, text=True, errors="replace", timeout=120)
            return got.stdout + (got.stderr if args[0] == "logs" else "")
        except subprocess.TimeoutExpired:
            print("docker is slow", file=sys.stderr)
            if not left:
                fail("docker_answers")


def state():
    s = json.loads(docker("inspect", NAME) or "[]")
    if not s:
        fail("container_there")
    return s[0]


def url():
    nets = state()["NetworkSettings"]["Networks"]
    return "http://%s:8090" % next(iter(nets.values()))["IPAddress"]


def request(path, body=None, session=None, timeout=60):
    req = urllib.request.Request(request.base + path, data=None if body is None else json.dumps(body).encode())
    if body is not None:
        req.add_header("Content-Type", "application/json")
    if session:
        req.add_header("Cookie", session[0])
        if session[1]:
            req.add_header("X-Lodestar-Page", session[1])
    with OPEN.open(req, timeout=timeout) as r:
        raw = r.read()
        return r.headers, json.loads(raw) if raw else {}


def wait_for(name, seconds, probe):
    """Calls probe until it answers something true; one slow or failed answer never ends it."""
    began = told = time.monotonic()
    while True:
        try:
            got = probe()
            if got:
                return got
        except (urllib.error.URLError, OSError, ValueError, KeyError, sqlite3.Error) as e:
            print(name, repr(e), file=sys.stderr)
        if not state()["State"]["Running"]:
            fail("running")
        now = time.monotonic()
        if now - began >= seconds:
            fail(name)
        if now - told >= 300:
            told = now
            print("wait_min %d" % ((now - began) / 60), flush=True)
        time.sleep(1)


def keep(headers, body, path):
    cookie = re.match(r"[^=;\s]+=[^;\s]+", headers.get("Set-Cookie", ""))
    if not cookie:
        fail("session_cookie")
    session = [cookie[0], body.get("page_value", "")]
    with open(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as f:
        json.dump(session, f)
    return session


def session_of(path):
    with open(path) as f:
        return json.load(f)


def signin(password, path, seconds):
    began = time.monotonic()
    session = keep(*wait_for("answers_sign_in", int(seconds), lambda: request("/api/v1/login", {"password": password})), path)
    print("count ready_s %d" % (time.monotonic() - began), flush=True)
    if request("/api/v1/auth", session=session)[1].get("notice_required"):
        notice = request("/api/v1/legal/notice")[1]["version"]
        request("/api/v1/legal/accept", {"version": notice}, session)


def setup(password, path, seconds):
    """First sign-in of a library whose sign-in file was left out of the copy."""
    began = time.monotonic()

    def token():
        return re.search(r"setup token\s+([0-9A-Fa-f]{4}(?:-[0-9A-Fa-f]{4}){3})", log_text())

    found = wait_for("setup_token", int(seconds), token)[1]
    notice = wait_for("answers_setup", int(seconds), lambda: request("/api/v1/legal/notice"))[1]["version"]
    keep(*request("/api/v1/setup", {"token": found, "password": password, "notice_version": notice}), path)
    print("count ready_s %d" % (time.monotonic() - began), flush=True)


def progress(db):
    con = sqlite3.connect("file:%s?mode=ro" % db, uri=True, timeout=10)
    try:
        got = dict(con.execute("SELECT key, CAST(value AS INTEGER) FROM settings WHERE key IN "
                               "('filter.core.found', 'filter.core.held', 'filter.core.unreadable', 'filter.core.judged')"))
    finally:
        con.close()
    return {k: got.get("filter.core." + k, 0) for k in ("found", "held", "unreadable", "judged")}


def log_text():
    return docker("logs", NAME)


DONE = re.compile(r"Re-judge of stored torrents finished judged=(\d+) held=(\d+) unreadable=(\d+)")


def problems():
    """How often each event of level ERROR or WARN was logged, by its fixed name. Fails on an ERROR."""
    seen = {}
    for line in log_text().splitlines():
        m = re.match(r"\S+\s+(ERROR|WARN) ([a-z0-9_]+(?:\.[a-z0-9_]+)*)[:\s]", line)
        if m:
            seen[m.groups()] = seen.get(m.groups(), 0) + 1
    for (level, name), n in sorted(seen.items()):
        print("log %s %s %d" % (level.lower(), name, n), flush=True)
    sys.exit(1 if any(level == "ERROR" for level, _ in seen) else 0)


class Memory(threading.Thread):
    """Samples every process of the container every 5 s, in MiB. `mem` is anonymous plus shared
    memory plus what of it the kernel has swapped out: what the processes hold, wherever it is.
    `file` is the file-backed part in memory, which the kernel can take back."""

    def __init__(self, pid):
        super().__init__(daemon=True)
        self.began = time.monotonic()
        self.samples = []  # (seconds, mem, anon, shmem, swap, file)
        groups = [x.strip().split(":", 2) for x in open("/proc/%d/cgroup" % pid)]
        v2 = [p for i, c, p in groups if i == "0"]
        v1 = [p for i, c, p in groups if "memory" in c.split(",")]
        self.v2 = not v1
        self.root = "/sys/fs/cgroup" + ("/memory" + v1[0] if v1 else v2[0])

    def read(self, name):
        try:
            with open(os.path.join(self.root, name)) as f:
                return f.read()
        except OSError:
            return ""

    def sample(self):
        sums = dict.fromkeys(("RssAnon", "RssShmem", "VmSwap", "RssFile"), 0)
        for pid in self.read("cgroup.procs").split():
            try:
                with open("/proc/%s/status" % pid) as f:
                    got = dict(re.findall(r"^(\w+):\s+(\d+) kB", f.read(), re.M))
            except OSError:
                continue
            for k in sums:
                sums[k] += int(got.get(k, 0))
        anon, shmem, swap, file = (v / 1024 for v in sums.values())
        if anon:
            self.samples.append((time.monotonic() - self.began, anon + shmem + swap, anon, shmem, swap, file))

    def window(self, since, until):
        return [x for x in self.samples if since <= x[0] < until]

    def oom(self):
        got = re.search(r"^oom_kill (\d+)", self.read("memory.events" if self.v2 else "memory.oom_control"), re.M)
        return int(got[1]) if got else 0

    def run(self):
        while True:
            self.sample()
            time.sleep(5)


def middle(rows, i=1):
    return statistics.median(x[i] for x in rows) if rows else -1


def show(tag, rows, more=""):
    print("%s mem_median_mib %d mem_peak_mib %d anon_mib %d shmem_mib %d swap_mib %d file_mib %d%s" % (
        tag, middle(rows), max((x[1] for x in rows), default=-1), *(middle(rows, i) for i in (2, 3, 4, 5)), more), flush=True)


class Watch:
    """Fails when the container, or the server inside it, isn't the one that was there."""

    def __init__(self):
        s = state()
        self.pid, self.starts = s["State"]["Pid"], s["State"]["StartedAt"]
        self.lines = log_text().count("Lodestar started version=")
        self.memory = Memory(self.pid)
        self.memory.start()

    def look(self):
        s = state()
        if self.memory.oom() or s["State"]["OOMKilled"]:
            fail("no_process_ended_for_lack_of_memory")
        if not s["State"]["Running"] or s["State"]["Pid"] != self.pid or s["State"]["StartedAt"] != self.starts or s["RestartCount"]:
            fail("no_restart")
        # The container's first process watches over the server: a restart inside it shows here.
        if log_text().count("Lodestar started version=") != self.lines:
            fail("no_restart_inside")


def note(name, **values):
    """Keeps a phase's figures for the verdict."""
    path = os.environ["V061_OUT"]
    kept = json.load(open(path)) if os.path.exists(path) else {}
    kept.setdefault(name, {}).update(values)
    with open(path, "w") as f:
        json.dump(kept, f)


def idle(tag, seconds):
    """No request at all but the image's own health check."""
    watch, end = Watch(), time.monotonic() + int(seconds)
    while time.monotonic() < end:
        time.sleep(5)
        watch.look()
    rows = watch.memory.samples
    show(tag + " idle", rows)
    note(tag, idle=middle(rows))


RATE = 800 / 3600  # made-up torrents a second: what the 0.6.0 soak stored
AGAIN = 20  # every 20th is dropped a second time, under another file name


def due(t):
    """How many should have been dropped after t seconds."""
    return int(RATE * t)


def made_up(folder, n, file="sample"):
    """One small, valid .torrent with a name of its own, put in place whole."""
    name = b"v061 check sample %06d" % n
    info = b"d6:lengthi%de4:name%d:%s12:piece lengthi262144e6:pieces20:%se" % (
        200000 + n % 1000, len(name), name, hashlib.sha1(name).digest())
    path = os.path.join(folder, "%s-%06d" % (file, n))
    with open(path + ".part", "wb") as f:
        f.write(b"d4:info" + info + b"e")
    os.chown(path + ".part", 65532, 65532)
    os.rename(path + ".part", path + ".torrent")


def at(values, q):
    return sorted(values)[min(len(values) - 1, int(len(values) * q))] if values else -1


def load(tag, path, data, seconds, every, first, floor, folder):
    """One search a second, one at a time, and made-up torrents at `due`, for `seconds`."""
    session, seconds, every, first, floor = session_of(path), int(seconds), int(every), int(first), int(floor)
    watch = Watch()
    db = os.path.join(data, "lodestar.db")
    began = told = time.monotonic()
    dropped, asked, ms, retries, looked, ended, found = first, 0, [], 0, 0, None, 0

    def report(now):
        nonlocal ms, retries
        rows = watch.memory.window(told - began, now - began)
        free = os.statvfs(data)
        free = free.f_bavail * free.f_frsize >> 30
        show("%s min %d" % (tag, (now - began) / 60), rows, " rechecked %d done %d searches %d retries %d p50_ms %d p95_ms %d free_gib %d dropped %d" % (
            found, ended is not None, len(ms), retries, at(ms, .5), at(ms, .95), free, dropped))
        ms, retries = [], 0
        return free

    while True:
        tick = time.monotonic()
        # The search: until one answers. After a refusal it's the next words' turn, so one search
        # that's too heavy for the machine is counted, and doesn't end the run.
        while True:
            t = time.monotonic()
            words, asked = WORDS[asked % len(WORDS)], asked + 1
            try:
                request("/api/v1/search?q=%s&limit=20" % urllib.request.quote(words), session=session)
                break
            except (urllib.error.URLError, OSError, ValueError) as e:
                print("search", repr(e), file=sys.stderr)
                watch.look()
                retries += 1
                if time.monotonic() - tick > ANSWER:
                    fail("searches_answer")
                time.sleep(1)
        now = time.monotonic()
        ms.append((now - t) * 1000)
        while dropped - first < due(now - began):
            made_up(folder, dropped)
            dropped += 1
        if now - looked >= 5:
            looked = now
            watch.look()
            if ended is None:
                m = DONE.search(log_text())
                if m:
                    ended, found = now, int(m[1])
                else:
                    try:
                        found = progress(db)["found"] or found
                    except sqlite3.Error as e:
                        print("progress", repr(e), file=sys.stderr)
        if now - told >= every or now - began >= seconds:
            if report(now) < floor:
                fail("disk_free")
            told = now
        if now - began >= seconds:
            break
        time.sleep(max(0, 1 - (time.monotonic() - tick)))
    rows, unit = watch.memory.samples, float(os.environ["V061_MINUTE"])
    steady, same = watch.memory.window(10 * unit, 25 * unit), watch.memory.window(0, 25 * unit)
    show(tag + " min_10_to_25", steady)
    show(tag + " min_0_to_25", same)
    show(tag + " all", rows)
    note(tag, median=middle(steady), peak=max(x[1] for x in rows), peak25=max(x[1] for x in same), dropped=dropped)


def mark(db, version):
    """Sets, in a copy nothing has open, the filter version its torrents count as judged by."""
    con = sqlite3.connect(db, timeout=10)
    with con:
        top = con.execute("SELECT coalesce(max(id), 0) FROM torrents").fetchone()[0]
        for key in ("pass", "after", "phase", "start", "found", "held", "unreadable"):
            con.execute("DELETE FROM settings WHERE key = ?", ("filter.core." + key,))
        for key, value in (("judged", int(version)), ("seen", top)):
            con.execute("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                        ("filter.core." + key, value))
    con.close()


def ran(expected):
    """Whether this start re-checks stored torrents, as it should or shouldn't."""
    sys.exit(0 if ("Re-judging stored torrents" in log_text()) == (expected == "yes") else 1)


if __name__ == "__main__":
    command, args = sys.argv[1], sys.argv[2:]
    if command in ("signin", "setup", "load"):
        request.base = url()
    {f.__name__: f for f in (signin, setup, idle, load, problems, mark, ran)}[command](*args)
PY
export V061_NAME=$N V061_OUT=$W/figures.json V061_MINUTE=$MINUTE

# ---- before anything is started
step bench_paused test -e "$PAUSED"
step large_is_not_in_use idle "$LARGE"
step image_commit test "$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$NEW")" = "$COMMIT"
docker image inspect "$OLD" >/dev/null 2>&1 || step old_image docker pull -q "$OLD"
step large_library test -s "$LARGE/lodestar.db"
need=$(($(gib "$LARGE") + $(gib "$LARGE/lodestar.db") + SPARE_GIB))
echo "count free_gib $(free_gib)"
echo "count needed_gib $need"
step room test "$(free_gib)" -ge "$need"
for t in $TIMERS; do
  if systemctl is-active --quiet "$t"; then
    echo "$t" >>"$W/timers"
    step timer_stopped systemctl stop "$t"
  fi
done
updates_idle() {
  local end=$((SECONDS + 900))
  while systemctl is-active --quiet apt-daily.service || systemctl is-active --quiet apt-daily-upgrade.service; do
    ((SECONDS < end)) || return 1
    sleep 5
  done
}
step updates_idle updates_idle
step network docker network create --internal "$N"
listing "$LARGE" >"$W/large.before"
echo "count machine_mib $(awk '/^MemTotal/ {print int($2 / 1024)}' /proc/meminfo)"
swap_used() { awk '/^SwapTotal/ {t = $2} /^SwapFree/ {f = $2} END {print int((t - f) / 1024)}' /proc/meminfo; }
echo "count machine_swap_used_mib $(swap_used)"

D=$W/large
FLOOR=$((SPARE_GIB / 2))
password=$(head -c 24 /dev/urandom | base64)
step large_copied copy "$LARGE" "$D"
# Nobody here knows its password: the copy is set up anew.
rm -f "$D/auth.json"
mkdir "$W/watch" && chown 65532:65532 "$W/watch"
watched=(-v "$W/watch:/watch" -e LODESTAR_WATCH_DIR=/watch)

mark() { api mark "$D/lodestar.db" "$1" && chown -R 65532:65532 "$D"; }

# ---- the released 0.6.0, with a re-check of its own
step v060r_marked mark 8
step v060r_started start "$OLD" "$D" "${watched[@]}"
say v060r_ready api setup "$password" "$W/s" 5400
step v060r_version version 0.6.0
say v060r_idle api idle v060r $((3 * MINUTE))
step v060r_rechecks api ran yes
say v060r_load api load v060r "$W/s" "$D" $((25 * MINUTE)) $((5 * MINUTE)) 0 "$FLOOR" "$W/watch"
no_errors v060r_no_errors
step v060r_stopped stop
step v060r_removed remove

# ---- 0.6.1: the update without a re-check, then one more start
step v061_marked mark 11
for run in v061u v061s; do
  step "${run}_started" start "$NEW" "$D"
  say "${run}_ready" api signin "$password" "$W/s" 5400
  step "${run}_version" version 0.6.1
  say "${run}_idle" api idle "$run" $((3 * MINUTE))
  step "${run}_rechecks_nothing" api ran no
  no_errors "${run}_no_errors"
  step "${run}_stopped" stop
  step "${run}_removed" remove
done
listing "$LARGE" >"$W/large.after"
bar large_unchanged cmp -s "$W/large.before" "$W/large.after"

((bad)) || passed=1
