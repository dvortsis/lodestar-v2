#!/usr/bin/env python3
"""The recovery-rate run's collector (README.md): how fast the verify
feeder upgrades imported torrents whose metadata isn't verified, measured
on testerbox over one 24 h DHT run through the VPN.

Four commands, all run as root on testerbox with `python3 -I`:

  count DB              the start or end counts, read-only, with the
                        server stopped: stored torrents, partial file
                        lists, imports not yet verified, and the rows the
                        feeder can queue. One JSON object on stdout.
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
import json
import os
import re
import signal
import sqlite3
import subprocess
import sys
import time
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
        raise Stop("STOP: %s can't be inspected" % name)
    parts = r.stdout.strip().split("|")
    if len(parts) != 6:
        raise Stop("STOP: %s's state can't be read" % name)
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


def counts(db, connect=sqlite3.connect):
    """The start or end counts, read-only (`mode=ro`), server stopped."""
    if not os.path.isfile(db) or os.path.islink(db):
        raise Stop("STOP: no store file")
    conn = connect("file:%s?mode=ro" % db, uri=True)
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


def main(argv=None):
    a = args(argv)
    if a.cmd == "count":
        try:
            print(json.dumps(counts(a.db), sort_keys=True))
        except (Stop, sqlite3.Error) as e:
            print(json.dumps({"stopped": str(e) if isinstance(e, Stop) else "STOP: the store can't be read"}))
            return 1
        return 0
    if a.cmd == "versions":
        try:
            print(json.dumps(versions(a.db, a.schema_rs), sort_keys=True))
        except (Stop, sqlite3.Error, OSError) as e:
            print(json.dumps({"stopped": str(e) if isinstance(e, Stop) else "STOP: the versions can't be read"}))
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
