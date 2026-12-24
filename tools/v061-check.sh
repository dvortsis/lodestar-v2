#!/usr/bin/env bash
# The update to 0.6.1, checked offline on testerbox: nothing crawls, and no VPN is needed.
#
# usage (root):  v061-check.sh SRC NEW_IMAGE COMMIT SOAK_DATA LARGE_DATA
#                v061-check.sh --clean        what a killed run left behind (also ExecStopPost)
#   SRC         the clone at the candidate's commit (for its made-up library)
#   NEW_IMAGE   the image built from COMMIT, by id
#   SOAK_DATA   the 0.6.0 soak's data folder, LARGE_DATA the large library: both only read
#
# Part 1, Unraid's settings: 0.6.0 -> 0.6.1 -> back to 0.6.0 with the saved copy -> 0.6.1.
# Part 2, a copy of the soak's library: update, the re-check of stored torrents, and back.
# Part 3, a copy of the large library, 4 h: the re-check under a small steady search load and a
# few made-up torrents from its watch folder, with one ordinary stop and start.
#
# Every container is on a network with no way out, with the DHT and tracker scraping off. Prints
# fixed names and numbers only. Raw logs stay in the report folder on the machine.
set -uo pipefail
BASE=${V061_BASE:-/opt}
W=$BASE/lodestar-v061-check # everything the run makes, but the report; removed at the end
N=lodestar-v061-check       # its one container, and its network
MARK=$W/.made-by-v061-check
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
  if [[ -n $pid ]] && cat "/proc/$pid/cmdline" 2>/dev/null | tr '\0' ' ' | grep -q 'v061-check'; then
    echo "fail still_running"
    exit 2
  fi
  [[ -e $W ]] || exit 0 # the run cleaned up itself
  clean
  echo "fail v061_check"
  exit 1
fi

SRC=${1:?src} NEW=${2:?image} COMMIT=${3:?commit} SOAK=${4:?soak data} LARGE=${5:?large data}
# The released 0.6.0, by digest.
OLD=${V061_OLD_IMAGE:-ghcr.io/dvortsis/lodestar-v2@sha256:b2b9bc72c6c15516fc6b3e42a804d42dd803a53eaa9cb32855ea5288ed22b4f0}
# Shorter for a trial on small libraries.
LARGE_S=${V061_LARGE_S:-14400} STOP_AT=${V061_STOP_AT:-7200} EVERY=${V061_EVERY:-300}
SPARE_GIB=${V061_SPARE_GIB:-75}
PAUSED=${V061_PAUSED:-/etc/lodestar-bench/paused}
PASSWORD='v051 fixture password' # of the made-up library, which the soak's began as
[[ $NEW =~ ^sha256:[0-9a-f]{64}$ && $COMMIT =~ ^[0-9a-f]{40}$ ]] || { echo "fail arguments"; exit 2; }
[[ ! -e $W ]] || { echo "fail work_folder_is_free"; exit 2; }
R=$BASE/lodestar-v061-check-report-$(date -u +%Y%m%dT%H%M%SZ)
mkdir -m 700 "$R" && mkdir -m 700 "$W" && : >"$MARK" && echo $$ >"$W/pid" || { echo "fail folders"; exit 2; }
exec 2>"$R/raw.log"
finish() { # the one way out: clean up, then the last line
  local rc=$?
  clean
  if ((rc == 0 && passed)); then echo "ok v061_check"; else echo "fail v061_check"; exit 1; fi
}
bad=0 passed=0
trap finish EXIT
trap 'exit 143' HUP INT TERM

die() { save_log; echo "fail $1"; exit 1; }
bg() { "$@" & wait $!; } # so a signal ends this script at once, not after a long copy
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
rollback() { # DATA [docker args...]: as the guide's "Go back to v0.6.0"
  local data=$1; shift
  docker run --rm --name "$N" --network none --pull never -v "$data:/data" "$@" "$NEW" \
    rollback lodestar.pre-v27.db --yes >&2
}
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


def signed_out(path):
    """The session from before the update must not work after it."""
    try:
        request("/api/v1/stats", session=session_of(path))
    except urllib.error.HTTPError as e:
        sys.exit(0 if e.code == 401 else 1)
    sys.exit(1)


def signed_in(path):
    wait_for("session_kept", 60, lambda: request("/api/v1/stats", session=session_of(path)))


def six(path):
    wait_for("six_found", 120, lambda: len(request("/api/v1/search?q=fixture&limit=20", session=session_of(path))[1]["hits"]) == 6)


def rows(db):
    """Torrents stored, in a copy nothing has open. A clean stop can leave a write-ahead log, which
    belongs to the store and is read with it."""
    con = sqlite3.connect("file:%s?mode=ro" % db, uri=True, timeout=10)
    n = con.execute("SELECT count(*) FROM torrents").fetchone()[0]
    con.close()
    print(n)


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
BEGUN = re.compile(r"Re-judging stored torrents by today's filter core judged=(\d+)")


def done():
    """The re-check's own last line: judged, held, unreadable."""
    m = DONE.search(log_text())
    print(*(m.groups() if m else ("none",)))
    sys.exit(0 if m else 1)


def resumed(before):
    """After the stop and start: the re-check says how far it was, and that isn't less."""
    got = BEGUN.findall(log_text())
    print("count resumed_at %s" % (got[-1] if got else "none"), flush=True)
    sys.exit(0 if len(got) == 2 and int(got[-1]) >= int(before) > 0 else 1)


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
    """Samples the container every 5 s. `line` is anonymous plus shared memory, as the 50M sheet
    reads the 1 GB budget; the kernel can take the file-backed part back."""

    def __init__(self, pid):
        super().__init__(daemon=True)
        self.line = self.line_max = self.file = 0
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
        line = file = 0
        for pid in self.read("cgroup.procs").split():
            try:
                with open("/proc/%s/status" % pid) as f:
                    got = dict(re.findall(r"^(Rss\w+):\s+(\d+) kB", f.read(), re.M))
            except OSError:
                continue
            line += int(got.get("RssAnon", 0)) + int(got.get("RssShmem", 0))
            file += int(got.get("RssFile", 0))
        if line:
            self.line, self.file = line >> 10, file >> 10
            self.line_max = max(self.line_max, self.line)

    def number(self, v2, v1):
        got = self.read(v2 if self.v2 else v1).strip()
        return int(got) >> 20 if got.isdigit() else -1

    def oom(self):
        got = re.search(r"^oom_kill (\d+)", self.read("memory.events" if self.v2 else "memory.oom_control"), re.M)
        return int(got[1]) if got else 0

    def run(self):
        while True:
            self.sample()
            time.sleep(5)


RATE = 800 / 3600  # made-up torrents a second: what the 0.6.0 soak stored
BURST_AT, BURST_S = (int(x) for x in os.environ.get("V061_BURST", "1800 900").split())
AGAIN = 20  # every 20th is dropped a second time, under another file name


def due(t):
    """How many should have been dropped after t seconds: ten times the rate during the burst."""
    return int(RATE * (t + 9 * min(max(t - BURST_AT, 0), BURST_S)))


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


def load(path, data, seconds, every, tag, first, until, base, floor, folder=""):
    """One search a second, one at a time, and made-up torrents at `due` when given a folder.
    Ends after `seconds`; or sooner, when `until` says so: `done`, 60 searches after the re-check
    ended (never sooner than that); `half`, once half of the stored torrents are judged again."""
    session, seconds, every, first, base, floor = session_of(path), int(seconds), int(every), int(first), int(base), int(floor)
    begun = state()
    pid, starts = begun["State"]["Pid"], begun["State"]["StartedAt"]
    lines = log_text().count("Lodestar started version=")
    memory = Memory(pid)
    memory.start()
    db = os.path.join(data, "lodestar.db")
    began = time.monotonic()
    told, dropped, asked, after, all_ms, ms, retries, during = began, first, 0, 0, [], [], 0, 0
    p = {"found": 0, "held": 0, "unreadable": 0, "judged": 0}
    ended = None

    def report():
        nonlocal ms
        free = os.statvfs(data)
        free = free.f_bavail * free.f_frsize >> 30
        print("%s t_min %d rechecked %d held %d unreadable %d done %d searches %d retries %d p50_ms %d p95_ms %d "
              "max_ms %d line_mb %d line_max_mb %d file_mb %d container_mb %d container_peak_mb %d free_gib %d dropped %d" % (
                  tag, (base + time.monotonic() - began) / 60, p["found"] or 0, p["held"], p["unreadable"], ended is not None,
                  len(ms), retries, at(ms, .5), at(ms, .95), max(ms, default=-1), memory.line, memory.line_max, memory.file,
                  memory.number("memory.current", "memory.usage_in_bytes"),
                  memory.number("memory.peak", "memory.max_usage_in_bytes"), free, dropped), flush=True)
        ms = []
        return free

    def same():
        s = state()
        if memory.oom() or s["State"]["OOMKilled"]:
            fail("no_out_of_memory")
        if not s["State"]["Running"] or s["State"]["Pid"] != pid or s["State"]["StartedAt"] != starts or s["RestartCount"]:
            fail("no_restart")
        # The container's first process watches over the server: a restart inside it shows here.
        if log_text().count("Lodestar started version=") != lines:
            fail("no_restart_inside")

    looked = 0
    while True:
        tick = time.monotonic()
        # The search: until one answers. After a refusal it's the next words' turn, so one search
        # that's too heavy for the machine is counted, and doesn't end the run.
        while True:
            t = time.monotonic()
            try:
                request("/api/v1/search?q=%s&limit=20" % urllib.request.quote(WORDS[asked % len(WORDS)]), session=session)
                break
            except (urllib.error.URLError, OSError, ValueError) as e:
                print("search", repr(e), file=sys.stderr)
                same()
                retries += 1
                asked += 1
                if time.monotonic() - tick > ANSWER:
                    report()
                    fail("searches_answer")
                time.sleep(1)
        ms.append((time.monotonic() - t) * 1000)
        all_ms.append(ms[-1])
        asked += 1
        now = time.monotonic()
        if ended is None:
            during += 1
        else:
            after += 1
        t = base + now - began
        while folder and now - began < seconds - 60 and dropped < due(t):
            made_up(folder, dropped)
            if dropped % AGAIN == AGAIN - 1:
                made_up(folder, dropped - AGAIN // 2, "again")
            dropped += 1
        if now - looked >= 5:
            looked = now
            same()
            if ended is None:
                m = DONE.search(log_text())
                if m:
                    ended = now
                    p.update(found=int(m[1]), held=int(m[2]), unreadable=int(m[3]))
                else:
                    try:
                        p.update(progress(db))
                    except sqlite3.Error as e:
                        print("progress", repr(e), file=sys.stderr)
        if now - told >= every:
            told = now
            if report() < floor:
                fail("disk_free")
        stored = load.stored
        if now - began >= seconds:
            break
        if until == "done" and after >= 60:
            break
        if until == "half" and (ended is not None or p["found"] * 2 >= stored):
            break
        time.sleep(max(0, 1 - (time.monotonic() - tick)))
    if folder:
        # Everything dropped has been taken in before the numbers are read.
        def taken():
            names = os.listdir(os.path.join(folder, "added")) if dropped else []
            return len([x for x in names if x.endswith(".torrent")]) == dropped + dropped // AGAIN
        wait_for("made_up_torrents_added", 900, taken)
    memory.sample()
    report()
    print("%s searches %d during %d after %d p50_ms %d p95_ms %d line_max_mb %d" % (
        tag + "_all", during + after, during, after, at(all_ms, .5), at(all_ms, .95), memory.line_max), flush=True)
    with open(os.environ["V061_OUT"], "w") as f:
        f.write("%d %d %d\n" % (memory.line_max, dropped, ended is not None))
    if until == "done" and ended is None:
        fail("recheck_ended")


if __name__ == "__main__":
    command, args = sys.argv[1], sys.argv[2:]
    if command == "rows":
        rows(*args)
    elif command == "progress":
        print(progress(*args)["found"])
    else:
        if command not in ("done", "resumed", "problems"):
            request.base = url()
        load.stored = int(os.environ.get("V061_STORED", "0"))
        {f.__name__: f for f in (signin, setup, signed_out, signed_in, six, done, resumed, problems, load)}[command](*args)
PY
export V061_NAME=$N V061_OUT=$W/out V061_STORED=0

# ---- before anything is started
step bench_paused test -e "$PAUSED"
step soak_is_stopped idle "$SOAK"
step large_is_not_in_use idle "$LARGE"
step image_commit test "$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$NEW")" = "$COMMIT"
step source_commit test "$(git -C "$SRC" rev-parse HEAD)" = "$COMMIT"
docker image inspect "$OLD" >/dev/null 2>&1 || step old_image docker pull -q "$OLD"
step soak_library test -s "$SOAK/lodestar.db"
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
listing "$SOAK" >"$W/soak.before"
listing "$LARGE" >"$W/large.before"

# ---- part 1: Unraid's settings
D=$W/unraid
unraid=(-e PUID=99 -e PGID=100)
library() {
  mkdir "$D" && cp -r "$SRC/crates/lodestar/tests/fixtures/v060/data/." "$D/" && gunzip "$D/lodestar.db.gz" &&
    chown -R 99:100 "$D"
}
serves() { # IMAGE VERSION
  start "$1" "$D" "${unraid[@]}" && api signin "$PASSWORD" "$W/s1" 600 && version "$2" && api six "$W/s1" &&
    [[ -z $(find "$D" \( ! -user 99 -o ! -group 100 \) -print -quit) ]]
}
stop_remove() { stop && remove; }
step unraid_library library
step unraid_v060 serves "$OLD" 0.6.0
step unraid_v060_stopped stop_remove
step unraid_updated serves "$NEW" 0.6.1
step unraid_saved_copy test -s "$D/lodestar.pre-v27.db"
no_errors unraid_no_errors
step unraid_v061_stopped stop_remove
step unraid_went_back rollback "$D" "${unraid[@]}"
step unraid_v060_again serves "$OLD" 0.6.0
step unraid_v060_stopped_again stop_remove
step unraid_updated_again serves "$NEW" 0.6.1
step unraid_v061_stopped_again stop_remove

# ---- part 2: the soak's library
D=$W/soak
step soak_copied copy "$SOAK" "$D"
before=$(api rows "$D/lodestar.db") || die soak_counted
echo "count soak_torrents $before"
export V061_STORED=$before
step soak_v060 start "$OLD" "$D"
say soak_v060_signed_in api signin "$PASSWORD" "$W/s2" 900
say soak_v060_searches api load "$W/s2" "$D" 30 "$EVERY" soak_v060 0 none 0 5
step soak_v060_stopped stop
step soak_v060_removed remove
step soak_updated start "$NEW" "$D"
cp -p "$W/s2" "$W/s2.old"
say soak_v061_signed_in api signin "$PASSWORD" "$W/s2" 1800
step soak_version version 0.6.1
step soak_saved_copy test -s "$D/lodestar.pre-v27.db"
bar soak_signed_out_once api signed_out "$W/s2.old"
say soak_recheck_ended api load "$W/s2" "$D" 10800 "$EVERY" soak 0 "done" 0 5
read -r judged held unreadable < <(api "done") || die soak_recheck_line
echo "count soak_rechecked $judged"
echo "count soak_held $held"
echo "count soak_unreadable $unreadable"
step soak_v061_restart_stop stop
step soak_v061_restarted docker start "$N"
say soak_session_kept api signed_in "$W/s2"
no_errors soak_no_errors
step soak_v061_stopped stop
echo "count soak_stop_s $(cat "$W/stop_s")"
step soak_v061_removed remove
after=$(api rows "$D/lodestar.db") || die soak_counted_after
echo "count soak_torrents_after $after"
# A torrent the new version holds back leaves the library, so it's added again here.
bar soak_same_count test "$((after + held))" = "$before"
step soak_went_back rollback "$D"
step soak_v060_again start "$OLD" "$D"
say soak_v060_signed_in_again api signin "$PASSWORD" "$W/s2" 1800
step soak_v060_version version 0.6.0
say soak_v060_searches_again api load "$W/s2" "$D" 30 "$EVERY" soak_back 0 none 0 5
step soak_v060_stopped_again stop
step soak_v060_removed_again remove
listing "$SOAK" >"$W/soak.after"
bar soak_unchanged cmp -s "$W/soak.before" "$W/soak.after"
step soak_copy_removed rm -rf --one-file-system "$W/soak"

# ---- part 3: the large library
D=$W/large
FLOOR=$((SPARE_GIB / 2))
new_password=$(head -c 24 /dev/urandom | base64)
t=$SECONDS
step large_copied copy "$LARGE" "$D"
echo "count large_copy_s $((SECONDS - t))"
# Nobody here knows its password: the copy is set up anew.
rm -f "$D/auth.json"
mkdir "$W/watch" && chown 65532:65532 "$W/watch"
before=$(api rows "$D/lodestar.db") || die large_counted
echo "count large_torrents $before"
export V061_STORED=$before
began=$SECONDS
step large_updated start "$NEW" "$D" -v "$W/watch:/watch" -e LODESTAR_WATCH_DIR=/watch
say large_set_up api setup "$new_password" "$W/s3" 5400
step large_version version 0.6.1
saved_copy() { [[ -n $(find "$D" -maxdepth 1 -name 'lodestar.pre-v*.db' -size +0 -newer "$W/large.before" -print -quit) ]]; }
step large_saved_copy saved_copy
# At 2 h, or once half is done: a re-check that has ended has no place to go on from.
say large_first_part api load "$W/s3" "$D" "$STOP_AT" "$EVERY" large 0 half 0 "$FLOOR" "$W/watch"
read -r line1 dropped ended <"$W/out"
used=$((SECONDS - began))
no_errors large_no_errors
step large_stopped stop
echo "count large_stop_s $(cat "$W/stop_s")"
place=$(api progress "$D/lodestar.db") || die large_place
echo "count large_place $place"
t=$SECONDS
step large_started docker start "$N"
say large_session_kept api signed_in "$W/s3"
echo "count large_restart_s $((SECONDS - t))"
goes_on() {
  local end=$((SECONDS + 900))
  until api resumed "$place" >"$W/resumed"; do
    ((SECONDS < end)) || { cat "$W/resumed"; return 1; }
    sleep 5
  done
  cat "$W/resumed"
}
# Only a library far too small ends sooner than that: then this part has tested nothing.
if ((ended || place == 0)); then echo "fail large_recheck_still_running"; bad=1; else say large_recheck_goes_on goes_on; fi
left=$((LARGE_S - used))
((left > 120)) || left=120
say large_second_part api load "$W/s3" "$D" "$left" "$EVERY" large "$dropped" none "$used" "$FLOOR" "$W/watch"
read -r line2 dropped ended <"$W/out"
echo "count large_recheck_ended $ended"
no_errors large_no_errors_after
step large_stopped_at_the_end stop
echo "count large_stop_s $(cat "$W/stop_s")"
held=$(python3 -I - "$D/lodestar.db" <<'PY'
import sqlite3
import sys
con = sqlite3.connect("file:%s?mode=ro" % sys.argv[1], uri=True, timeout=10)
got = con.execute("SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'filter.core.held'").fetchone()
print(got[0] if got else 0)
PY
)
((ended)) && held=$(api "done" | cut -d' ' -f2)
step large_removed remove
after=$(api rows "$D/lodestar.db") || die large_counted_after
echo "count large_torrents_after $after"
echo "count large_held $held"
echo "count large_dropped $dropped"
echo "count large_dropped_twice $((dropped / 20))"
bar large_same_count test "$((after + held))" = "$((before + dropped))"
failed=$(find "$W/watch/failed" -type f 2>/dev/null | wc -l)
bar large_none_refused test "$failed" = 0
# The owner's 1 GB line, on anonymous plus shared memory.
bar large_memory test "$((line1 > line2 ? line1 : line2))" -lt 1000
listing "$LARGE" >"$W/large.after"
bar large_unchanged cmp -s "$W/large.before" "$W/large.after"

((bad)) || passed=1
