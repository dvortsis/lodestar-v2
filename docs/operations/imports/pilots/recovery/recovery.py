#!/usr/bin/env python3
"""The recovery-rate run's collector (README.md): how fast the verify
feeder upgrades imported torrents whose metadata isn't verified, measured
on testerbox over one 24 h DHT run through the VPN.

The commands, all run as root on testerbox with `python3 -I`:

  count DB [--end]      the start or end counts, read-only, with the
                        server stopped: stored torrents, partial file
                        lists, imports not yet verified, and the rows the
                        feeder can queue. One JSON object on stdout. It
                        leaves no file beside the store, so a store with a
                        write-ahead log is a stop. With --end that log is
                        read too: the copy goes next.
  fold DB               writes a copy's write-ahead log into its store. A
                        server that stops cleanly can still leave one.
  state DB              what the preparation compares: the schema version,
                        the core version the torrents were judged by,
                        whether a re-judge is under way, and the verify
                        feeder's place. Read like `count`.
  settle --url URL --container NAME --password-file FILE --since EPOCH
         --until EPOCH --rejudge yes|no
                        waits while the prepared server re-judges the
                        stored torrents and its index catches up.
  prepared BEFORE AFTER --schema SCHEMA_RS --core CORE_RS
                        checks two `state` results: the store is migrated
                        and judged by this build, and the feeder hasn't
                        moved.
  seal DATA IMAGE_ID    one digest of a copy's files (path, size, time,
                        mode, owner) and the image: the crawl's copy is the
                        prepared one, whole and untouched.
  crawling --container NAME --since EPOCH --until EPOCH
                        waits until the run's server crawls: the DHT, the
                        scrape and the feeder are on, fetches rise between
                        two looks, Docker calls it healthy, and no re-judge
                        has started.
  watch --until EPOCH --start EPOCH --out DIR --stack DIR
                        every minute, gluetun's and Lodestar's container
                        state, the Docker events since the last check, and
                        wg0's counters in gluetun's namespace, none of
                        which may change (a change is a gap, and a gap is a
                        stop); every 10 minutes from --start, a scrape of
                        /metrics on the stack's loopback port. Each scrape is one line in
                        DIR/samples.jsonl; DIR/watch.json says how the
                        watch ended. Exit 0 at --until, 1 on a stop.
  versions DB SCHEMA_RS the store's schema version (read-only) and the
                        build's newest, from its crates/store/src/schema.rs:
                        a pending migration snapshots lodestar.db at start.
  report DIR            DIR/samples.jsonl, watch.json, counts-start.json
                        and counts-end.json in, one JSON of aggregates out.

Nothing it writes carries a hash, a name, an address, a port or a host
path. Only the series and label values in SERIES are kept from a scrape;
anything else in it is dropped unread, and `report` checks its own output
(`clean`) ahead of printing it.
"""
import argparse
import hashlib
import json
import os
import re
import signal
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request

METRICS_URL = "http://127.0.0.1:8090/metrics"
SCRAPE_EVERY = 600  # seconds between scrapes (the brief: every 10 minutes)
WATCH_EVERY = 60  # seconds between container checks
CONTAINERS = ("gluetun", "lodestar")
DAY = 86400.0

# The series kept from a scrape: their bare names (metrics.md adds the
# `lodestar_` prefix on the wire) and, for each label, the values a sample
# may carry. A sample with another label or value is dropped.
SERIES = {
    "verify_feed_queued_total": {"via": {"sighting", "sweep"}},
    "verify_feed_upgraded_total": {},
    "verify_feed_lost_total": {"reason": {"no_metadata", "queue_full"}},
    "verify_feed_in_flight": {},
    "verify_feed_cursor": {},
    "verify_feed_max_id": {},
    "fetch_wanted_lookups": {},
    "fetch_wanted_lost_total": {},
    "metadata_new_verified_total": {"origin": {"network", "recovery"}},
    "fetch_attempts_total": {"transport": {"tcp", "utp"}},
    "fetch_success_total": {"transport": {"tcp", "utp"}},
    "fetch_pending": {},
}
PREFIX = "lodestar_"
LINE = re.compile(r"^([a-zA-Z_:][a-zA-Z0-9_:]*)(?:\{([^}]*)\})?\s+(\S+)(?:\s+\S+)?$")
LABEL = re.compile(r'\s*([a-zA-Z_][a-zA-Z0-9_]*)="((?:[^"\\]|\\.)*)"\s*(?:,|$)')

# Store flags (crates/store/src/lib.rs `flags`, persisted, append only) and
# the verified code of `import_quality.verification`.
PRIVATE = 1 << 0
IMPORTED = 1 << 5
FILES_PARTIAL = 1 << 7
PRIVATE_SOURCE = 1 << 10
REMOTE_UNVERIFIED = 1 << 14
PRIVACY = PRIVATE | PRIVATE_SOURCE | REMOTE_UNVERIFIED
VERIFIED = 2


class Stop(Exception):
    """A stop: the run ends here, and the reason goes in the report."""


class Unread(Stop):
    """Docker didn't answer, or not in a way that can be read. The watch
    stops on it like on any other stop; a wait looks again (MISSED)."""


# What a wait takes for one look that failed, not for an answer.
MISSED = (Unread, OSError, subprocess.TimeoutExpired, ValueError, LookupError, AttributeError)


# ---- scrape ---------------------------------------------------------------


def parse(text):
    """The kept samples of a Prometheus text scrape, as {key: value}.
    A key is the bare name, plus `{label="value"}` when it has a label.
    Returns (samples, dropped): dropped counts kept-series lines whose
    labels or value didn't pass."""
    out, dropped = {}, 0
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        m = LINE.match(line)
        if not m or not m.group(1).startswith(PREFIX):
            continue
        name = m.group(1)[len(PREFIX):]
        allowed = SERIES.get(name)
        if allowed is None:
            continue
        labels = {}
        body = m.group(2) or ""
        pos = 0
        ok = True
        while pos < len(body):
            lm = LABEL.match(body, pos)
            if not lm:
                ok = False
                break
            labels[lm.group(1)] = lm.group(2)
            pos = lm.end()
        if ok and set(labels) != set(allowed):
            ok = False
        if ok and any(labels[k] not in allowed[k] for k in labels):
            ok = False
        try:
            value = float(m.group(3))
        except ValueError:
            ok = False
        if ok and (value != value or value in (float("inf"), float("-inf"))):
            ok = False
        if not ok:
            dropped += 1
            continue
        key = name + "".join('{%s="%s"}' % (k, labels[k]) for k in sorted(labels))
        out[key] = value
    return out, dropped


def scrape(url=METRICS_URL, opener=urllib.request.urlopen):
    with opener(url, timeout=30) as r:
        if getattr(r, "status", 200) != 200:
            raise Stop("STOP: the metrics scrape answered %s" % r.status)
        return r.read().decode("utf-8", "replace")


# ---- the containers ---------------------------------------------------------

FORMAT = "{{.Id}}|{{.State.StartedAt}}|{{.State.Running}}|{{.RestartCount}}|" \
    "{{if .State.Health}}{{.State.Health.Status}}{{end}}|{{.State.Pid}}"
# The Docker events that are a gap in the window since the last check: a
# health change, or a container stopping, dying, being killed or
# restarting. One minute's check sees a flap that came and went between two
# inspects.
EVENTS = ("health_status", "die", "kill", "oom", "stop", "restart", "start")


def inspect(name, run=subprocess.run):
    """A container's state: id, start time, running, restarts, health, pid."""
    r = run(["docker", "inspect", "--type", "container", "-f", FORMAT, name],
            capture_output=True, text=True, timeout=30)
    if r.returncode != 0:
        raise Unread("STOP: %s can't be inspected" % name)
    parts = r.stdout.strip().split("|")
    if len(parts) != 6:
        raise Unread("STOP: %s's state can't be read" % name)
    cid, started, running, restarts, health, pid = parts
    return {"id": cid, "started": started, "running": running == "true",
            "restarts": restarts, "health": health, "pid": pid}


def check_state(base, seen):
    """A gap is a stop: a container that isn't running, was replaced or
    restarted, or a gluetun that isn't healthy."""
    for name in CONTAINERS:
        b, n = base[name], seen[name]
        if not n["running"]:
            raise Stop("STOP: %s not running" % name)
        if n["id"] != b["id"]:
            raise Stop("STOP: %s replaced" % name)
        if n["started"] != b["started"] or n["restarts"] != b["restarts"] or n["pid"] != b["pid"]:
            raise Stop("STOP: %s restarted" % name)
    if seen["gluetun"]["health"] != "healthy":
        raise Stop("STOP: gluetun %s" % (seen["gluetun"]["health"] or "has no health check"))


def events(ids, since, until, run=subprocess.run):
    """The kinds of the Docker events in EVENTS for these containers in
    [since, until], each a fixed name."""
    cmd = ["docker", "events", "--since", str(int(since)), "--until", str(int(until)),
           "--format", "{{.Action}}"]
    for i in ids:
        cmd += ["--filter", "container=" + i]
    for e in EVENTS:
        cmd += ["--filter", "event=" + e]
    r = run(cmd, capture_output=True, text=True, timeout=60)
    if r.returncode != 0:
        raise Stop("STOP: Docker's events can't be read")
    return [line.split(":")[0].strip() for line in r.stdout.splitlines() if line.strip()]


def check_events(kinds):
    if kinds:
        known = [k if k in EVENTS else "other" for k in kinds]
        raise Stop("STOP: a container event (%s)" % ", ".join(sorted(set(known))))


def wg_counters(text, iface="wg0"):
    """wg0's received and sent bytes from a /proc/<pid>/net/dev, or None."""
    for line in text.splitlines():
        name, sep, rest = line.partition(":")
        if sep and name.strip() == iface:
            f = rest.split()
            if len(f) >= 9 and f[0].isdigit() and f[8].isdigit():
                return int(f[0]), int(f[8])
            return None
    return None


def read_netdev(pid):
    with open("/proc/%s/net/dev" % int(pid)) as f:
        return f.read()


def check_wg(prev, cur):
    """The tunnel's counters: wg0 present in gluetun's namespace, and
    neither counter going down (a new interface)."""
    if cur is None:
        raise Stop("STOP: no wg0 in gluetun's namespace")
    if prev is not None and (cur[0] < prev[0] or cur[1] < prev[1]):
        raise Stop("STOP: wg0's counters went down")


def free_gib(path, statvfs=os.statvfs):
    s = statvfs(path)
    return round(s.f_bavail * s.f_frsize / 2 ** 30, 1)


# ---- watch ------------------------------------------------------------------


def write_atomic(path, obj):
    tmp = path + ".tmp"
    with open(tmp, "w") as f:
        json.dump(obj, f, sort_keys=True)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)


def watch(a, clock=time.time, sleep=time.sleep, state=None, get=None, free=None,
          seen_events=None, netdev=None):
    """Every minute: both containers' state, the Docker events since the
    last check, and wg0's counters. Every 10 minutes from a.start: a scrape.
    Until a.until. Writes samples.jsonl as it goes and watch.json at the
    end."""
    state = state or (lambda: {n: inspect(n) for n in CONTAINERS})
    get = get or scrape
    free = free or (lambda: free_gib(a.stack))
    seen_events = seen_events or events
    netdev = netdev or read_netdev
    samples = os.path.join(a.out, "samples.jsonl")
    result = {"stopped": None, "checks": 0, "scrapes": 0, "skipped_scrapes": 0,
              "dropped_lines": 0}
    next_scrape = a.start
    try:
        base = state()
        check_state(base, base)
        ids = [base[n]["id"] for n in CONTAINERS]
        wg = wg_counters(netdev(base["gluetun"]["pid"]))
        check_wg(None, wg)
        last = clock()
        while True:
            t = clock()
            if t >= a.until:
                break
            check_state(base, state())
            check_events(seen_events(ids, last, t))
            cur = wg_counters(netdev(base["gluetun"]["pid"]))
            check_wg(wg, cur)
            wg, last = cur, t
            result["checks"] += 1
            if t >= next_scrape:
                kept, dropped = parse(get())
                result["dropped_lines"] += dropped
                if not kept:
                    raise Stop("STOP: a scrape with none of the series")
                line = {"t": round(t), "free_gib": free(), "m": kept}
                with open(samples, "a") as f:
                    f.write(json.dumps(line, sort_keys=True) + "\n")
                result["scrapes"] += 1
                next_scrape += SCRAPE_EVERY
                while next_scrape <= t:  # a late tick skips, never bunches
                    next_scrape += SCRAPE_EVERY
                    result["skipped_scrapes"] += 1
            sleep(max(0.0, min(WATCH_EVERY, a.until - clock())))
    except Stop as e:
        result["stopped"] = str(e)
    except Exception as e:  # noqa: BLE001  anything else ends the run too
        result["stopped"] = "STOP: the watch failed (%s)" % type(e).__name__
    result["ended"] = round(clock())
    write_atomic(os.path.join(a.out, "watch.json"), result)
    return 0 if result["stopped"] is None else 1


# ---- counts -----------------------------------------------------------------

COUNTS = {
    "torrents": "SELECT count(*) FROM torrents",
    "files_partial": "SELECT count(*) FROM torrents WHERE flags & %d != 0" % FILES_PARTIAL,
    "imported_unverified": (
        "SELECT count(*) FROM torrents t LEFT JOIN import_quality q ON q.torrent_id = t.id "
        "WHERE t.flags & %d != 0 AND NOT coalesce(q.verification = %d, t.info_size > 0)"
        % (IMPORTED, VERIFIED)),
    # The feeder's own predicate (crates/store/src/wanted.rs WANTED) less its
    # three exclusions by hash (a private source's item, a tombstone, a
    # quarantine row): an upper bound on what it can queue.
    "wanted_upper": (
        "SELECT count(*) FROM torrents t LEFT JOIN import_quality q ON q.torrent_id = t.id "
        "WHERE t.flags & %d = 0 AND (t.flags & %d != 0 OR (t.flags & %d != 0 "
        "AND NOT coalesce(q.verification = %d, t.info_size > 0)))"
        % (PRIVACY, FILES_PARTIAL, IMPORTED, VERIFIED)),
}


def open_stopped(db, connect=sqlite3.connect, log_too=False):
    """The store of a stopped server, read-only. `immutable`, because a plain
    read-only open leaves root's own -shm and -wal files beside it, which
    Lodestar's account then can't open. That skips a write-ahead log, so a
    store that has one is a stop, unless `log_too` reads it as well."""
    if not os.path.isfile(db) or os.path.islink(db):
        raise Stop("STOP: no store file")
    wal = db + "-wal"
    log = os.path.lexists(wal) and os.lstat(wal).st_size > 0
    if log and not log_too:
        raise Stop("STOP: the store has a write-ahead log")
    return connect("file:%s?mode=ro%s" % (db, "" if log else "&immutable=1"), uri=True)


def fold(db, connect=sqlite3.connect):
    """The write-ahead log of a stopped copy written into its store, by SQLite
    itself, and gone. Never for `data50m`, which is only read."""
    wal = db + "-wal"
    if not os.path.isfile(db) or os.path.realpath(db) != os.path.abspath(db):
        raise Stop("STOP: no store file, or its path goes through a link")
    had = os.path.lexists(wal) and os.lstat(wal).st_size > 0
    conn = connect("file:%s?mode=rw" % db, uri=True)
    try:
        busy = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()[0]
    finally:
        conn.close()
    if busy or (os.path.lexists(wal) and os.lstat(wal).st_size > 0):
        raise Stop("STOP: the write-ahead log can't be written into the store")
    return {"folded": had}


def counts(db, connect=sqlite3.connect, log_too=False):
    """The start or end counts, read-only, server stopped."""
    conn = open_stopped(db, connect, log_too)
    try:
        return {k: conn.execute(q).fetchone()[0] for k, q in COUNTS.items()}
    finally:
        conn.close()


MIGRATION = re.compile(r"^\s*\((\d+),\s*V\d+\),", re.M)


def build_version(schema_rs):
    """The newest store schema version a build migrates to: the last entry
    of `MIGRATIONS` in its crates/store/src/schema.rs."""
    found = [int(v) for v in MIGRATION.findall(schema_rs)]
    if not found:
        raise Stop("STOP: the build's schema version can't be read")
    return found[-1]


def versions(db, schema_rs_path, connect=sqlite3.connect):
    """The store's schema version, read-only and immutable, and the build's:
    a pending migration takes a full snapshot of lodestar.db on the first
    start."""
    with open(schema_rs_path) as f:
        build = build_version(f.read())
    if not os.path.isfile(db) or os.path.islink(db):
        raise Stop("STOP: no store file")
    # immutable: this reads data50m itself, which must gain no -shm or -wal file.
    conn = connect("file:%s?mode=ro&immutable=1" % db, uri=True)
    try:
        store = conn.execute("SELECT max(version) FROM schema_migrations").fetchone()[0]
    finally:
        conn.close()
    if store is None or store > build:
        raise Stop("STOP: the store's schema version doesn't fit the build")
    return {"store": store, "build": build, "pending": store < build}


# ---- the preparation ----------------------------------------------------------

SILENT_LOOKS = 10  # a minute apart
CORE = re.compile(r"^pub const CORE_VERSION: i64 = (\d+);", re.M)
FEED = ("verify_feed.cursor", "verify_feed.pass_started", "verify_feed.rest_until")


def core_version(core_rs):
    """The core version a build judges by, from crates/filter/src/core.rs."""
    found = CORE.findall(core_rs)
    if len(found) != 1:
        raise Stop("STOP: the build's core version can't be read")
    return int(found[0])


def state(db, connect=sqlite3.connect):
    """What the preparation changes, and what it mustn't."""
    conn = open_stopped(db, connect)
    try:
        schema = conn.execute("SELECT max(version) FROM schema_migrations").fetchone()[0]
        rows = dict(conn.execute(
            "SELECT key, value FROM settings WHERE key IN "
            "('filter.core.judged', 'filter.core.pass', '%s')" % "', '".join(FEED)))
    finally:
        conn.close()
    whole = {k: int(v) for k, v in rows.items()}
    return {"schema": schema, "core": whole.get("filter.core.judged"),
            "rejudging": "filter.core.pass" in whole,
            "feed": {k.split(".")[1]: whole[k] for k in FEED if k in whole}}


def check_prepared(before, after, schema, core):
    """The copy is this build's, and the crawl starts where the imports left it."""
    if after["schema"] != schema:
        raise Stop("STOP: the prepared store isn't at the build's schema")
    if after["rejudging"] or after["core"] != core:
        raise Stop("STOP: the prepared store isn't judged by the build's core")
    if after["feed"] != before["feed"]:
        raise Stop("STOP: the verify feeder moved during the preparation")


def log_events(container, since, run=subprocess.run):
    """How often each re-judge event stands in a container's log since a
    time. Only counts leave this function."""
    x = run(["docker", "logs", "--since", str(int(since)), container],
            capture_output=True, text=True, timeout=120, errors="replace")
    if x.returncode != 0:
        raise Unread("STOP: %s's log can't be read" % container)
    text = x.stdout + x.stderr
    return {k: len(re.findall(r"\bpipeline\.core_rejudge_%s\b" % k, text))
            for k in ("started", "done", "failed", "stalled")}


class Api:
    """The prepared server's own API, signed in with the password the
    preparation made: the session's cookie, and the page's own value that
    goes with it."""

    def __init__(self, url, password):
        self.url, self.password, self.session = url, password, None

    def call(self, path, body=None):
        headers = {"Content-Type": "application/json", "Origin": self.url,
                   "X-Lodestar-Page": self.session[1] if self.session else "none"}
        if self.session:
            headers["Cookie"] = self.session[0]
        data = None if body is None else json.dumps(body).encode()
        return urllib.request.urlopen(
            urllib.request.Request(self.url + path, data=data, headers=headers), timeout=60)

    def lag(self):
        """Seconds the index is behind the store; signs in when there's no
        session, or it has ended."""
        try:
            if self.session is None:
                with self.call("/api/v1/login", {"password": self.password}) as f:
                    self.session = (f.headers["Set-Cookie"].split(";")[0], json.load(f)["page_value"])
            with self.call("/api/v1/stats") as f:
                return json.load(f)["index_lag_s"]
        except urllib.error.HTTPError:
            self.session = None
            raise


def settle(a, clock=time.time, sleep=time.sleep, seen=None, up=None, lag=None):
    """Until the re-judge is done (when one is due) and the index holds every
    stored torrent, looked at twice a minute apart. A batch that fails is
    tried again by Lodestar, and a range it skips is judged later, so neither
    ends the wait: `done` comes only once every torrent is judged. Both are
    counted. A server that ends, one that doesn't answer for SILENT_LOOKS
    looks in a row, a re-judge that isn't due, or the time limit is a stop."""
    seen = seen or (lambda: log_events(a.container, a.since))
    up = up or (lambda: inspect(a.container)["running"])
    if lag is None:
        lag = Api(a.url, read(a.password_file).strip()).lag
    began, quiet, silent = clock(), 0, 0
    while True:
        if clock() >= a.until:
            raise Stop("STOP: the preparation passed its time limit")
        settled = False
        try:
            if not up():
                raise Stop("STOP: the preparation's server ended")
            n = seen()
            if a.rejudge == "no" and n["started"]:
                raise Stop("STOP: a re-judge started that wasn't due")
            settled = (a.rejudge == "no" or n["done"] > 0) and lag() == 0
            silent = 0
        except MISSED:  # one look that fails isn't worth a day's work
            silent += 1
            if silent == SILENT_LOOKS:
                raise Stop("STOP: the preparation's server doesn't answer")
        quiet = quiet + 1 if settled else 0
        if quiet == 2:
            return {"settled_s": round(clock() - began), "rejudge_failed": n["failed"],
                    "rejudge_stalled": n["stalled"]}
        sleep(WATCH_EVERY)


def seal(data, image):
    """One digest over every file and folder of a copy, by path, kind and mode,
    size, time and owner, and the image it was prepared with. `cp -a` keeps
    all of these, so a whole copy of the prepared copy has the same seal."""
    h = hashlib.sha256(image.encode())

    def failed(_):
        raise Stop("STOP: the copy can't be read")

    if not os.path.isdir(data) or os.path.islink(data):
        raise Stop("STOP: no copy")
    for root, dirs, files in os.walk(data, onerror=failed):
        dirs.sort()
        for name in [""] + sorted(files) + [d for d in dirs if os.path.islink(os.path.join(root, d))]:
            path = os.path.join(root, name) if name else root
            s = os.lstat(path)
            size = s.st_size if name else 0
            target = os.readlink(path) if os.path.islink(path) else ""
            row = (os.path.relpath(path, data), s.st_mode, size, s.st_mtime_ns, s.st_uid, s.st_gid, target)
            h.update(repr(row).encode())
    return h.hexdigest()


# ---- the crawl's start -------------------------------------------------------

# What only a server with its DHT, its scrape and its verify feeder on shows.
CRAWL_SERIES = ("dht_routing_nodes", "verify_feed_max_id", "fetch_attempts_total")


def crawl_look(text):
    """Three numbers of a scrape: the DHT's nodes, the feeder's highest id and
    the fetch attempts, summed over their labels. None for one that's missing."""
    out = {}
    for raw in text.splitlines():
        m = LINE.match(raw.strip())
        if m and m.group(1).startswith(PREFIX) and m.group(1)[len(PREFIX):] in CRAWL_SERIES:
            name = m.group(1)[len(PREFIX):]
            out[name] = out.get(name, 0.0) + float(m.group(3))
    return [out.get(k) for k in CRAWL_SERIES]


def crawling(a, clock=time.time, sleep=time.sleep, look=None, seen=None, get=None, env=None):
    """Until the run's server crawls: nodes in the DHT's table, the feeder
    walking, more fetch attempts than at the look before, and Docker calling
    the container healthy (its first change to that is an event the watch
    would stop on). A server that ended, a re-judge, or a switch-off the
    container was given is a stop at once. A look that fails is taken again.
    The time limit is a stop, so a held or paused crawler ends the run within
    minutes."""
    look = look or (lambda: inspect(a.container))
    seen = seen or (lambda: log_events(a.container, a.since))
    get = get or scrape
    env = env or (lambda: container_env(a.container))
    before = None
    while clock() < a.until:
        try:
            c = look()
            if not c["running"]:
                raise Stop("STOP: lodestar not running")
            if switched_off(env()):
                raise Stop("STOP: the DHT or the scrape is switched off for the run")
            if any(seen().values()):
                raise Stop("STOP: a re-judge runs")
            nodes, walked, tried = crawl_look(get())
            if (c["health"] == "healthy" and before is not None and nodes and walked
                    and tried is not None and tried > before):
                return
            before = tried if tried is not None else before
        except MISSED:
            pass
        sleep(30)
    raise Stop("STOP: nothing is being fetched")


def container_env(name, run=subprocess.run):
    x = run(["docker", "inspect", "--type", "container", "-f", "{{json .Config.Env}}", name],
            capture_output=True, text=True, timeout=30)
    if x.returncode != 0:
        raise Unread("STOP: %s can't be inspected" % name)
    return json.loads(x.stdout) or []


def switched_off(env):
    """Whether a container's environment carries the preparation's switches."""
    names = {e.partition("=")[0] for e in env}
    return bool(names & {"LODESTAR_DHT_ENABLED", "LODESTAR_SCRAPE_ENABLED"})


# ---- report -----------------------------------------------------------------


def delta(first, last, key):
    a, b = first["m"].get(key), last["m"].get(key)
    if a is None or b is None:
        return None
    if b < a:
        raise Stop("STOP: %s went down (a restart)" % key.split("{")[0])
    return b - a


def per(v, hours):
    return None if v is None or hours <= 0 else round(v / hours, 1)


def share(part, whole):
    return None if part is None or not whole else round(part / whole, 4)


def gauge(samples, key):
    vals = [s["m"][key] for s in samples if key in s["m"]]
    if not vals:
        return None
    return {"mean": round(sum(vals) / len(vals), 1), "max": max(vals)}


def walk(samples):
    """The walk's progress: ids read per hour, counting a new pass's restart
    from 0, and where the last pass stands."""
    pts = [(s["t"], s["m"].get("verify_feed_cursor"), s["m"].get("verify_feed_max_id"))
           for s in samples]
    pts = [p for p in pts if p[1] is not None]
    if len(pts) < 2:
        return None
    read, passes = 0.0, 0
    for (_, a, prev_max), (_, b, _) in zip(pts, pts[1:]):
        if b >= a:
            read += b - a
        else:  # a new pass began between the two scrapes: the old pass's tail, then the new one's start
            passes += 1
            read += max(0, (prev_max or a) - a) + b
    hours = (pts[-1][0] - pts[0][0]) / 3600.0
    last_max = pts[-1][2]
    return {"ids_per_hour": per(read, hours), "new_passes": passes,
            "pass_done": share(pts[-1][1], last_max)}


def report(samples, watch_result, start, end):
    """The aggregates (README "What the report holds")."""
    out = {"stopped": watch_result.get("stopped"), "scrapes": len(samples),
           "dropped_lines": watch_result.get("dropped_lines", 0),
           "skipped_scrapes": watch_result.get("skipped_scrapes", 0),
           "counts_start": start, "counts_end": end}
    if start and end:
        out["counts_change"] = {k: end[k] - start[k] for k in start if k in end}
    if len(samples) < 2:
        out["measured"] = None
        return out
    first, last = samples[0], samples[-1]
    hours = (last["t"] - first["t"]) / 3600.0
    m = {"hours": round(hours, 2)}
    up = delta(first, last, "verify_feed_upgraded_total")
    nm = delta(first, last, 'verify_feed_lost_total{reason="no_metadata"}')
    qf = delta(first, last, 'verify_feed_lost_total{reason="queue_full"}')
    m["upgraded"] = up
    m["upgraded_per_hour"] = per(up, hours)
    m["upgraded_per_day"] = per(up, hours / 24.0)
    m["lost"] = {"no_metadata": nm, "queue_full": qf}
    m["lost_per_hour"] = {"no_metadata": per(nm, hours), "queue_full": per(qf, hours)}
    m["queued"] = {v: delta(first, last, 'verify_feed_queued_total{via="%s"}' % v)
                   for v in ("sighting", "sweep")}
    m["fetch_wanted_lost"] = delta(first, last, "fetch_wanted_lost_total")
    ended = None if up is None or nm is None else up + nm
    m["no_metadata_share"] = share(nm, ended)
    m["in_flight"] = gauge(samples, "verify_feed_in_flight")
    m["wanted_lookups"] = gauge(samples, "fetch_wanted_lookups")
    m["walk"] = walk(samples)
    crawl = {"new_verified_per_hour": per(
        delta(first, last, 'metadata_new_verified_total{origin="network"}'), hours)}
    att = [delta(first, last, 'fetch_attempts_total{transport="%s"}' % t) for t in ("tcp", "utp")]
    ok = [delta(first, last, 'fetch_success_total{transport="%s"}' % t) for t in ("tcp", "utp")]
    if None not in att and None not in ok:
        crawl["fetch_attempts_per_hour"] = per(sum(att), hours)
        crawl["fetch_success_share"] = share(sum(ok), sum(att))
    crawl["fetch_pending"] = gauge(samples, "fetch_pending")
    m["crawl"] = crawl
    frees = [s["free_gib"] for s in samples if s.get("free_gib") is not None]
    m["free_gib_low"] = min(frees) if frees else None
    # Days to clear what's left: the rows wanted at the end, at the
    # rate the feeder ended them (upgraded or lost) per day; and how many of
    # them that rate says would upgrade.
    left = (end or {}).get("wanted_upper")
    per_day = None if ended is None or hours <= 0 else ended / (hours / 24.0)
    m["remaining"] = left
    m["days_to_clear"] = None if left is None or not per_day else round(left / per_day, 1)
    sh = m["no_metadata_share"]
    m["remaining_upgrades_expected"] = None if left is None or sh is None else round(left * (1 - sh))
    out["measured"] = m
    return out


# What a report may never carry (README "Rules"): a hex run of 32 or more
# (a hash), a dotted IPv4 address, a host:port, a path, or a 12-digit number.
BANNED = [
    re.compile(r"[0-9a-fA-F]{32,}"),
    re.compile(r"\b\d{1,3}(\.\d{1,3}){3}\b"),
    re.compile(r"[A-Za-z0-9.-]+:\d{2,5}\b"),
    re.compile(r"(^|[\s\"'=])/[A-Za-z0-9._-]"),
    re.compile(r"\d{12,}"),
]


def clean(text):
    """The banned patterns found in a report's text, by index; empty when clean."""
    return [i for i, rx in enumerate(BANNED) if rx.search(text)]


def load(d):
    def js(name):
        p = os.path.join(d, name)
        if not os.path.exists(p):
            return None
        with open(p) as f:
            return json.load(f)
    samples = []
    p = os.path.join(d, "samples.jsonl")
    if os.path.exists(p):
        with open(p) as f:
            lines = [line for line in f if line.strip()]
        for i, line in enumerate(lines):
            try:
                samples.append(json.loads(line))
            except ValueError:
                if i != len(lines) - 1:  # only a last line cut short by a stop is skipped
                    raise Stop("STOP: samples.jsonl can't be read")
    return samples, js("watch.json") or {}, js("counts-start.json"), js("counts-end.json")


def build(d):
    try:
        samples, w, start, end = load(d)
        out = report(samples, w, start, end)
    except Stop as e:
        out = {"stopped": str(e), "measured": None}
    text = json.dumps(out, sort_keys=True, indent=1)
    found = clean(text)
    if found:
        return json.dumps({"withheld": len(found)}), 1
    return text, 0


# ---- main -------------------------------------------------------------------


def on_signal(signum, _frame):
    """A signal ends the watch as a stop, so watch.json says why."""
    raise Stop("STOP: signal %s" % signal.Signals(signum).name)



def args(argv=None):
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = p.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("count")
    c.add_argument("db")
    c.add_argument("--end", action="store_true", help="after the run: read a write-ahead log too")
    fo = sub.add_parser("fold")
    fo.add_argument("db")
    st = sub.add_parser("state")
    st.add_argument("db")
    se = sub.add_parser("settle")
    se.add_argument("--url", required=True)
    se.add_argument("--container", required=True)
    se.add_argument("--password-file", required=True)
    se.add_argument("--since", type=float, required=True)
    se.add_argument("--until", type=float, required=True)
    se.add_argument("--rejudge", choices=("yes", "no"), required=True)
    pr = sub.add_parser("prepared")
    pr.add_argument("before", help="the `state` before the preparation")
    pr.add_argument("after", help="the `state` after it")
    pr.add_argument("--schema", required=True, help="the build's crates/store/src/schema.rs")
    pr.add_argument("--core", required=True, help="the build's crates/filter/src/core.rs")
    sl = sub.add_parser("seal")
    sl.add_argument("data")
    sl.add_argument("image")
    cr = sub.add_parser("crawling")
    cr.add_argument("--container", required=True)
    cr.add_argument("--since", type=float, required=True)
    cr.add_argument("--until", type=float, required=True)
    w = sub.add_parser("watch")
    w.add_argument("--until", type=float, required=True, help="the 24 h cap, epoch seconds")
    w.add_argument("--start", type=float, required=True, help="the warm-up's end, epoch seconds")
    w.add_argument("--out", required=True)
    w.add_argument("--stack", required=True, help="the stack folder, for free space")
    v = sub.add_parser("versions")
    v.add_argument("db")
    v.add_argument("schema_rs", help="the build's crates/store/src/schema.rs")
    r = sub.add_parser("report")
    r.add_argument("dir")
    a = p.parse_args(argv)
    if a.cmd == "watch" and not a.start < a.until:
        p.error("--start must come ahead of --until")
    return a


def read(path):
    with open(path) as f:
        return f.read()


def prepared(a):
    before, after = json.loads(read(a.before)), json.loads(read(a.after))
    check_prepared(before, after, build_version(read(a.schema)), core_version(read(a.core)))
    return {"prepared": True, "schema": after["schema"], "core": after["core"]}


# Each prints one JSON object, or a stop and exit 1.
COMMANDS = {
    "count": lambda a: counts(a.db, log_too=a.end),
    "fold": lambda a: fold(a.db),
    "state": lambda a: state(a.db),
    "versions": lambda a: versions(a.db, a.schema_rs),
    "settle": settle,
    "prepared": prepared,
    "seal": lambda a: {"seal": seal(a.data, a.image)},
    "crawling": lambda a: {"crawling": crawling(a) is None},
}


def main(argv=None):
    a = args(argv)
    if a.cmd in COMMANDS:
        try:
            print(json.dumps(COMMANDS[a.cmd](a), sort_keys=True))
        except Stop as e:
            print(json.dumps({"stopped": str(e)}))
            return 1
        except Exception as e:  # noqa: BLE001  its text could name a path or an address
            print(json.dumps({"stopped": "STOP: %s failed (%s)" % (a.cmd, type(e).__name__)}))
            return 1
        return 0
    if a.cmd == "watch":
        signal.signal(signal.SIGTERM, on_signal)  # the backstop or the disk watch
        signal.signal(signal.SIGHUP, on_signal)
        signal.signal(signal.SIGINT, on_signal)
        return watch(a)
    text, rc = build(a.dir)
    print(text)
    return rc


if __name__ == "__main__":
    sys.exit(main())
