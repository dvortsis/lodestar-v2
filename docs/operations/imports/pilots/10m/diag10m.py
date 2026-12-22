#!/usr/bin/env python3
"""G-import-10M R3b: the diagnostics run for R3's three search rows over
their lines (README "R3b: the diagnostics run"). Prints one JSON object of
aggregates on stdout, as the 10M driver does.

R3 stays the gate's record; this run only classifies keyword p95 at 1 and
4 clients and file-clause p95 at 4 clients as bound by disk or by CPU, by
the rule in `classify`, written down before the run.

It is a thin layer over `pilot10m.py` (and through it the 1M driver),
imported, not copied: the same preflight, isolation, unprivileged runner,
write legs, drain and query mix (same seeds). It skips the backups, the
restore, the removal and the idle wait. After the drain it:
1. stops the server, drops the page cache and starts it again, as R3's
   cold-start step did, and builds the query mix;
2. runs R3's three load phases cold (`cold_phases`);
3. runs one full pass of the query mix (`warmup`);
4. runs the three phases again warm (`warm_phases`);
5. runs the 4-client phase once more with the query client at nice 10
   (`warm_nice_phases`), after and never instead of the unchanged one.
Before every measured phase the server restarts, so the phase starts with
empty in-process caches (runner): cold phases drop the page cache first,
warm ones don't. Then the prelude (login and the mix's first 50 queries)
and a quiet check: the server under 0.05 cores over a 5 s window, waiting
up to 10 minutes.
Each phase is sampled from /proc only, every --interval seconds (1 s or
more): the server's CPU, page faults (/proc/<pid>/stat) and storage reads
(/proc/<pid>/io), the client's CPU (/proc/self/stat), the machine's CPU
and iowait (/proc/stat) and the page cache (/proc/meminfo).

Run it as root inside new network and mount namespaces (README R3b step 4):

  unshare --net --mount --propagation private \\
    python3 -I diag10m.py --bin BIN --work W --user lodestar-pilot --until EPOCH \\
      --pg-socket SOCKDIR --pg-password-file PWFILE
"""
import argparse
import http.client
import json
import os
import random
import re
import subprocess
import sys
import threading
import time
import urllib.error

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import pilot10m  # noqa: E402  (it puts ../1m and ../smoke on the path)
import pilot  # noqa: E402
import smoke  # noqa: E402
from pilot import Stop, now  # noqa: E402

# Seconds each step may take (README R3b "Time limits"). The whole run is
# 2.5 h hard; --until caps every step by what's left of it.
LIMITS = {
    "run": 2 * 3600 + 900,
    "cli": 1800,
    "inspect": 1800,
    "write": 3600,  # each leg; R3's two took 23 min together
    "drain": 3600,  # R3's took 30 min
    "backup": 1800,  # not used: R3b skips the backups
    "restore": 1800,  # not used: R3b skips the restore
    "remove": 1800,  # not used: R3b skips the removal
    "healthz": 600,
}
INTERVAL = 1.0  # seconds between /proc samples; never under 1 s (runner)
NICE = 10  # the query client's niceness in the `warm_nice` phases
CLK_TCK = os.sysconf("SC_CLK_TCK")

# The decision rule (runner's ruling, before the run; README R3b "The rule").
LINES_MS = {"keyword_1": 30.0, "keyword_4": 30.0, "file_4": 150.0}
FEW_MAJFLT_PER_QUERY = 0.1  # "few major faults"
# The cold phase must have read from disk: at least this many major faults a
# query, and at least COLD_OVER_WARM times the warm phase's.
COLD_MAJFLT_PER_QUERY = 1.0
COLD_OVER_WARM = 10.0
# "CPU near the 4 cores' limit", read as the machine saturated with the
# server its main user: the query client shares the cores and takes up to
# about one, so the server alone can't reach four (runner approved).
BUSY_NEAR_ALL = 0.90  # the machine's busy share of CPU time
SERVER_SHARE = 0.60  # ... of which the server's own CPU is at least this share
# A 1-client row can't saturate 4 cores: there, "cpu" is the server using
# at least this many cores itself (runner, I3).
ONE_CLIENT_SERVER_CORES = 0.9
LITTLE_IOWAIT = 0.05  # "little iowait": share of the machine's CPU time
# The quiet check before each measured phase (runner, I1).
QUIET_CORES = 0.05  # the server is quiet under this many cores
QUIET_WINDOW_S = 5.0
QUIET_DEADLINE_S = 600
# The nice variant runs only if this much of the run is left: its quiet
# wait's deadline, its restart and its phase, with room to spare.
NICE_NEEDS_S = QUIET_DEADLINE_S + 180


# The prelude: the mix's first PRELUDE_N queries after each restart. An HTTP
# error is recorded and the next query runs; the phase fails only when more
# than PRELUDE_MAX_ERRORS of them errored.
PRELUDE_N = 50
PRELUDE_MAX_ERRORS = 0.10
# An error code is reported only when it is a short identifier, so no query,
# name or message can reach the report.
CODE = re.compile(r"[a-z][a-z0-9_]{0,63}")
# The driver's own labels the scrub must not take for a query token (an API
# error's code joins them as it is read, `error_label`).
pilot.ENUMS.update({"other", "prelude", "no_answer"})


# ------------------------------------------------------------------- /proc

def proc_stat_cpu(path="/proc/stat"):
    """The machine's CPU time in ticks: busy (user, nice, system, irq,
    softirq, steal), iowait, idle and the total. A short cpu line (an old
    kernel's) counts the missing fields as 0."""
    with open(path) as f:
        f_ = f.readline().split()
    if not f_ or f_[0] != "cpu":
        raise ValueError("no cpu line")
    v = [int(x) for x in f_[1:9]]
    v += [0] * (8 - len(v))
    user, nice, system, idle, iowait, irq, softirq, steal = v
    busy = user + nice + system + irq + softirq + steal
    return {"busy": busy, "iowait": iowait, "idle": idle, "total": busy + iowait + idle}


def pid_stat(pid, proc="/proc"):
    """A process's minor and major faults and its CPU ticks (utime, stime),
    from /proc/<pid>/stat; `pid` may be "self"."""
    with open(os.path.join(proc, str(pid), "stat")) as f:
        rest = f.read().rsplit(")", 1)[1].split()
    # rest[0] is field 3 (state): minflt is field 10, majflt 12, utime 14, stime 15.
    return {"minflt": int(rest[7]), "majflt": int(rest[9]),
            "utime": int(rest[11]), "stime": int(rest[12])}


def pid_read_bytes(pid, proc="/proc"):
    """Bytes a process caused to be read from storage (`read_bytes` in
    /proc/<pid>/io, which root can read for any process)."""
    with open(os.path.join(proc, str(pid), "io")) as f:
        for line in f:
            if line.startswith("read_bytes:"):
                return int(line.split()[1])
    raise ValueError("no read_bytes")


def meminfo(path="/proc/meminfo"):
    """Page cache and free memory, in bytes."""
    out = {}
    with open(path) as f:
        for line in f:
            k, v = line.split(":", 1)
            if k in ("Cached", "Buffers", "MemFree", "MemAvailable", "Dirty"):
                out[k] = int(v.split()[0]) * 1024
    return out


def snapshot(server_pid, proc="/proc"):
    s = pid_stat(server_pid, proc)
    s["read_bytes"] = pid_read_bytes(server_pid, proc)
    me = pid_stat("self", proc)
    return {"t": now(), "server": s, "client": me,
            "cpu": proc_stat_cpu(os.path.join(proc, "stat")),
            "mem": meminfo(os.path.join(proc, "meminfo"))}


def delta(a, b, queries, ncpu):
    """What one phase cost, from its first and last snapshots: CPU in cores
    (seconds of CPU per second of wall time), shares of the machine's CPU
    time, page faults and storage reads (and each per query) and the page
    cache. A zero wall time gives no cores figures."""
    wall = b["t"] - a["t"]
    tick = lambda d: d / CLK_TCK  # noqa: E731
    srv = {k: b["server"][k] - a["server"][k] for k in a["server"]}
    cli = {k: b["client"][k] - a["client"][k] for k in a["client"]}
    cpu = {k: b["cpu"][k] - a["cpu"][k] for k in a["cpu"]}
    total = cpu["total"] or 1
    per_q = lambda n: round(n / queries, 3) if queries else None  # noqa: E731
    return {
        "wall_s": round(wall, 1),
        "server_cores": round(tick(srv["utime"] + srv["stime"]) / wall, 2) if wall > 0 else None,
        "client_cores": round(tick(cli["utime"] + cli["stime"]) / wall, 2) if wall > 0 else None,
        "machine_busy_share": round(cpu["busy"] / total, 3),
        "machine_iowait_share": round(cpu["iowait"] / total, 3),
        "server_share_of_busy": round(tick(srv["utime"] + srv["stime"]) /
                                      (tick(cpu["busy"]) or 1), 3),
        "ncpu": ncpu,
        "server_majflt": srv["majflt"], "server_minflt": srv["minflt"],
        "majflt_per_query": per_q(srv["majflt"]),
        "server_read_bytes": srv.get("read_bytes"),
        "read_bytes_per_query": per_q(srv["read_bytes"]) if "read_bytes" in srv else None,
        "page_cache_start": a["mem"].get("Cached"), "page_cache_end": b["mem"].get("Cached"),
        "mem_available_end": b["mem"].get("MemAvailable"),
    }


class Diag:
    """Snapshots every `interval` s through one phase; `stop()` gives the
    phase's delta, plus the highest iowait share and server cores seen in
    any one interval."""

    def __init__(self, server_pid, interval=INTERVAL, proc="/proc", ncpu=None, wait=None,
                 snap=snapshot):
        if interval < 1.0:
            raise ValueError("the sampling interval is 1 s or more")
        self.pid, self.interval, self.proc, self.snap = server_pid, interval, proc, snap
        self.done = threading.Event()
        self.wait = wait or self.done.wait
        self.ncpu = ncpu or os.cpu_count()
        self.snaps = [snap(server_pid, proc)]
        self.t = threading.Thread(target=self.run, daemon=True)
        self.t.start()

    def run(self):
        while not self.wait(self.interval) and not self.done.is_set():
            try:
                self.snaps.append(self.snap(self.pid, self.proc))
            except (OSError, ValueError, IndexError):
                pass

    def stop(self, queries):
        """The phase's figures. If the final snapshot fails (the server gone,
        say), the last good one stands in, so a stop keeps its real cause."""
        self.done.set()
        self.t.join()
        try:
            self.snaps.append(self.snap(self.pid, self.proc))
            final = True
        except (OSError, ValueError, IndexError):
            final = False
        out = delta(self.snaps[0], self.snaps[-1], queries, self.ncpu)
        # Steps under half the interval (the last, cut short by stop()) are
        # left out of the one-interval maxima: a sliver of time would spike them.
        steps = [delta(a, b, 0, self.ncpu) for a, b in zip(self.snaps, self.snaps[1:])
                 if b["t"] - a["t"] >= self.interval / 2]
        out["samples"] = len(self.snaps)
        out["final_sample"] = final
        out["interval_s"] = self.interval
        out["max_iowait_share"] = max((s["machine_iowait_share"] for s in steps), default=None)
        out["max_server_cores"] = max((s["server_cores"] for s in steps
                                       if s["server_cores"] is not None), default=None)
        return out


def quiet_wait(server_pid, proc="/proc", clock=None, sleep=time.sleep,
               window=QUIET_WINDOW_S, deadline=QUIET_DEADLINE_S):
    """Waits, in `window`-second steps, until the server uses under
    QUIET_CORES cores: index merges left after the drain, or a restart's
    clean-up, would otherwise run inside a measured phase. Gives up after
    `deadline` seconds (or at the run's own deadline) and reports "not
    quiet", which the rule then reads as unsettled for that phase's rows."""
    clock = clock or now
    t0 = clock()
    cores = None
    while True:
        a, ta = pid_stat(server_pid, proc), clock()
        left = min(deadline - (ta - t0), pilot.remaining())
        if left <= 0:
            return {"quiet": False, "waited_s": round(ta - t0, 1), "last_cores": cores}
        sleep(min(window, left))
        b, tb = pid_stat(server_pid, proc), clock()
        if tb > ta:
            cores = round((b["utime"] + b["stime"] - a["utime"] - a["stime"]) / CLK_TCK / (tb - ta), 3)
            if cores < QUIET_CORES:
                return {"quiet": True, "waited_s": round(tb - t0, 1), "last_cores": cores}


# ----------------------------------------------------------------- phases

def set_nice(n):
    """The calling thread's niceness (Linux: per thread). Threads it starts
    after this inherit it, as smoke.load's client threads do."""
    os.setpriority(os.PRIO_PROCESS, 0, n)


def error_label(e):
    """The server's error code from an HTTP error. Only Lodestar's own shape
    (`{"error": {"code": ..., "message": ...}}`) gives a code; anything else
    that names an error (a string `error`, an `error=` value, a code that
    isn't an identifier) is "other", since it could hold a query or a name.
    None if the body names no error. The message is never returned."""
    try:
        body = e.read().decode("utf-8", "replace")
    except Exception:
        return None
    try:
        v = json.loads(body)
    except ValueError:
        return "other" if re.search(r"(?:^|[?&;\s])error=", body) else None
    if not isinstance(v, dict) or v.get("error") is None:
        return None
    v = v["error"]
    if not (isinstance(v, dict) and isinstance(v.get("message"), str)):
        return "other"
    code = v.get("code")
    if not (isinstance(code, str) and CODE.fullmatch(code)):
        return "other"
    # One of the API's fixed codes ("internal", say), which is also a word a
    # stored name may hold: the scrub must leave it.
    pilot.ENUMS.add(code)
    return code


def check_login(e, step):
    """A 401 or 403 is a stop: the login is broken, so every query after it
    would fail too."""
    if e.code in (401, 403):
        raise Stop("STOP: the %s got HTTP %d: the login is broken" % (step, e.code))


def check_server(ls, step="prelude"):
    """After a query with no answer: a stop if the run must end or the
    server's process has exited. `pilot.check_deadline` says whether the run
    must end: past `--until` here, and in the 50M driver also once its disk
    watch has tripped (`pilot50m.check_deadline`), since the server it
    signalled can refuse queries for a while before it exits. Otherwise it
    returns, and the query is a finding."""
    pilot.check_deadline(step)
    proc = getattr(ls, "proc", None)
    poll = getattr(proc, "poll", None)
    if poll is not None and poll() is not None:
        raise Stop("STOP: the server exited during the %s" % step)


def prelude(ls, qs):
    """Runs the mix's first PRELUDE_N queries. An HTTP error is recorded by
    status, code and the query's index in the mix (never its text), and so
    is no answer (a timeout or reset) from a server still running
    (`no_answer`) and a 200 that isn't JSON (`other`); the next query runs. Counts `by_code` use the code, or
    `http_<status>` when the answer named none. `failed` when more than
    PRELUDE_MAX_ERRORS of the queries errored. A 401 or 403 (the login is
    broken) or a server that has exited is a stop; whatever stops the
    prelude, what it had recorded is put in the report first
    (`prelude_at_stop`)."""
    errors, by_code, ran, i = [], {}, qs[:PRELUDE_N], 0
    try:
        for i, (_, q) in enumerate(ran):
            pilot.check_deadline("prelude")
            refused = None
            try:
                ls.search(q)
                continue
            except urllib.error.HTTPError as e:
                refused, status, code = e, e.code, error_label(e)
            except (OSError, http.client.HTTPException):
                check_server(ls)
                status, code = None, "no_answer"
            except ValueError:
                status, code = 200, "other"
            errors.append({"index": i, "status": status, "code": code})
            key = code or "http_%d" % status
            by_code[key] = by_code.get(key, 0) + 1
            if refused is not None:
                check_login(refused, "prelude")
    except BaseException:
        pilot.PARTIAL["prelude_at_stop"] = {"queries": len(ran), "index": i,
                                            "errors": errors, "by_code": by_code}
        raise
    return {"queries": len(ran), "errors": errors, "by_code": by_code,
            "failed": len(errors) > PRELUDE_MAX_ERRORS * len(ran)}


def cold_search(ls, q):
    """One of the cold step's searches: (ms, None), or (ms, the status and
    code) when the server refused it, or gave no answer (`no_answer`) while
    still running, which doesn't end the run. A broken login, a server that
    has exited or the run's end does."""
    t = now()
    try:
        dt, _ = ls.search(q)
    except urllib.error.HTTPError as e:
        ms = round((now() - t) * 1000, 1)
        check_login(e, "cold step")
        return ms, {"status": e.code, "code": error_label(e)}
    except (OSError, http.client.HTTPException):
        ms = round((now() - t) * 1000, 1)
        check_server(ls, "cold step")
        return ms, {"status": None, "code": "no_answer"}
    return round(dt * 1000, 1), None


class DiagPilot(pilot10m.Pilot10):
    """The 10M driver's Pilot, which launches nothing once the run must end:
    the check is the last thing before the process, after `start`'s probe."""

    def popen(self, *args, **kw):
        pilot.check_deadline("launch")
        return super().popen(*args, **kw)


def restart(ls, qs, drop):
    """Before each measured phase: stop the server and start it again, so
    the phase starts with empty in-process caches (the result cache, the
    file clauses' id sets, the index readers); `drop` also drops the page
    cache first (cold phases only). Then the prelude, as R3's: login and the
    mix's first 50 queries (`prelude`). Returns the new server pid, what it
    cost and the prelude's result."""
    t = now()
    ls.stop()
    dropped = smoke.drop_caches() if drop else None
    pilot.check_deadline("server start")  # the stop above can take minutes
    start_s = ls.start()
    ls.login()
    server = pilot10m.child_of(ls.proc.pid)
    pre = prelude(ls, qs)
    return server, {"page_cache_dropped": dropped, "start_s": round(start_s, 3),
                    "s": round(now() - t, 1), "prelude": pre}


def phase(ls, server_pid, qs, secs, interval, nice=0, **kw):
    """One load phase as R3 ran it (smoke.load, with the RSS split), sampled
    by Diag; with `nice`, the query client runs at that niceness, and the
    driver's own is put back after, a stop included."""
    d = Diag(server_pid, interval)
    before = os.getpriority(os.PRIO_PROCESS, 0)
    if nice:
        set_nice(nice)
    try:
        res = pilot10m.load_phase(ls, qs, secs, **kw)
    except BaseException:
        d.stop(0)
        raise
    finally:
        if nice:
            set_nice(before)
    queries = sum(v["n"] for k, v in res.items() if isinstance(v, dict) and "p50_ms" in v)
    res["diag"] = d.stop(queries)
    res["nice"] = nice
    return res


def warmup(ls, server_pid, qs, interval):
    """One pass over the whole query mix, in order, one client. A failed
    query is counted, not raised, so whether the run must end is checked
    after each one, and every 100 queries. A 401 or 403, or no answer from a
    server that has exited, is a stop."""
    d = Diag(server_pid, interval)
    t = now()
    errors = 0
    try:
        for i, (_, q) in enumerate(qs):
            if i % 100 == 0:
                pilot.check_deadline("warm-up")
            try:
                ls.search(q)
            except urllib.error.HTTPError as e:
                check_login(e, "warm-up")
                errors += 1
                pilot.check_deadline("warm-up")
            except Exception:
                errors += 1
                check_server(ls, "warm-up")
    except BaseException:
        d.stop(0)
        raise
    return {"queries": len(qs), "errors": errors, "s": round(now() - t, 1),
            "diag": d.stop(len(qs))}


# The measured phases, in order: (block, name, load arguments, niceness,
# drop the page cache first). The nice variant runs 4 clients only, to keep
# the worst case of the quiet waits inside the 2.5 h (runner).
PLAN = [
    ("cold_phases", "load_1client", {"threads": 1}, 0, True),
    ("cold_phases", "load", {}, 0, True),
    ("cold_phases", "load_insights_1s", {"insights_every": 1.0}, 0, True),
    ("warmup", None, None, 0, False),
    ("warm_phases", "load_1client", {"threads": 1}, 0, False),
    ("warm_phases", "load", {}, 0, False),
    ("warm_phases", "load_insights_1s", {"insights_every": 1.0}, 0, False),
    ("warm_nice_phases", "load", {}, NICE, False),
]
ROW_PHASE = {"keyword_1": ("load_1client", "keyword"), "keyword_4": ("load", "keyword"),
             "file_4": ("load", "file")}


def p95(block, row):
    """A row's p95 from one block, or None if its phase or class has no
    successful query."""
    name, cls = ROW_PHASE[row]
    return ((block.get(name) or {}).get(cls) or {}).get("p95_ms")


def classify(cold, warm):
    """The decision rule, fixed before the run (runner's rulings; README R3b
    "The rule"), for each row over its line in R3, from the unchanged
    phases. Every phase starts on a restarted server, and its quiet check
    must have passed, cold and warm, or the row is unsettled.
    - disk: cold p95 at or over the line (R3 reproduced), warm p95 under
      it, few major faults while warm (at most FEW_MAJFLT_PER_QUERY a
      query), and the cold phase visibly reading from disk (at least
      COLD_MAJFLT_PER_QUERY major faults a query, and COLD_OVER_WARM times
      the warm phase's);
    - cpu: warm p95 still at or over the line, few major faults while warm,
      little iowait (≤ LITTLE_IOWAIT), and the CPU busy: for 4 clients the
      machine near all its cores (busy share ≥ BUSY_NEAR_ALL) with the
      server at least SERVER_SHARE of it; for 1 client, the server at least
      ONE_CLIENT_SERVER_CORES cores itself;
    - anything else: unsettled, and the row stays an owner question.
    Faults, reads and CPU are the phase's, all classes together: a
    keyword_4 verdict can be driven by the file queries in the same phase."""
    out = {}
    for row, line in LINES_MS.items():
        name = ROW_PHASE[row][0]
        cp, wp = cold.get(name) or {}, warm.get(name) or {}
        cd, wd = cp.get("diag") or {}, wp.get("diag") or {}
        c, w = p95(cold, row), p95(warm, row)
        quiet = (cp.get("quiet") or {}).get("quiet") is True and \
            (wp.get("quiet") or {}).get("quiet") is True
        wm, cm = wd.get("majflt_per_query"), cd.get("majflt_per_query")
        evidence = {"cold_p95_ms": c, "warm_p95_ms": w, "line_ms": line, "quiet": quiet,
                    "warm_majflt_per_query": wm, "cold_majflt_per_query": cm,
                    "warm_read_bytes_per_query": wd.get("read_bytes_per_query"),
                    "cold_read_bytes_per_query": cd.get("read_bytes_per_query"),
                    "warm_busy_share": wd.get("machine_busy_share"),
                    "warm_server_share_of_busy": wd.get("server_share_of_busy"),
                    "warm_iowait_share": wd.get("machine_iowait_share"),
                    "warm_server_cores": wd.get("server_cores"),
                    "warm_client_cores": wd.get("client_cores")}
        verdict = "unsettled"
        if quiet and None not in (c, w, wm):
            few = wm <= FEW_MAJFLT_PER_QUERY
            cold_read = cm is not None and cm >= COLD_MAJFLT_PER_QUERY and \
                cm >= COLD_OVER_WARM * wm
            iowait_low = (wd.get("machine_iowait_share") or 0) <= LITTLE_IOWAIT
            if row.endswith("_1"):
                busy = (wd.get("server_cores") or 0) >= ONE_CLIENT_SERVER_CORES
            else:
                busy = (wd.get("machine_busy_share") or 0) >= BUSY_NEAR_ALL and \
                    (wd.get("server_share_of_busy") or 0) >= SERVER_SHARE
            if c >= line and w < line and few and cold_read:
                verdict = "disk"
            elif w >= line and few and iowait_low and busy:
                verdict = "cpu"
        out[row] = dict(evidence, verdict=verdict)
    return out


def run_phases(ls, qs, R, load_secs, interval):
    """PLAN's phases in order, each (but the warm-up) on a restarted server
    after its quiet check; results into R. A phase whose prelude failed is
    recorded as `failed` and not measured; the run goes on, and R's
    `result` is "failed" (`failed_phases` names them), so the driver exits
    non-zero once the report is written (`exit_if_failed`).
    The classification is settled
    before the nice variant, which runs only if NICE_NEEDS_S of the run are
    left. Returns the (block, name) of each measured phase run."""
    ran = []
    server = None
    for block, name, kw, nice, drop in PLAN:
        pilot.check_deadline("%s %s" % (block, name or ""))
        if block == "warm_nice_phases" and "classification" not in R:
            # The rule reads only the cold and warm phases: settle it first.
            R["classification"] = classify(R.get("cold_phases", {}), R.get("warm_phases", {}))
            if pilot.remaining() < NICE_NEEDS_S:
                R["warm_nice_phases"] = {"skipped": "not enough time left",
                                         "left_s": round(pilot.remaining())}
                break
        if block == "warmup":
            R["warmup"] = warmup(ls, server, qs, interval)
            continue
        server, re_ = restart(ls, qs, drop)
        pre = re_.pop("prelude")
        if pre["failed"]:
            # Not measured: the rule reads its rows as unsettled.
            R.setdefault(block, {})[name] = {"failed": "prelude", "prelude": pre,
                                             "restart": re_}
            R["result"] = "failed"  # the run goes on, and ends non-zero
            R.setdefault("failed_phases", []).append("%s %s" % (block, name))
            continue
        q = quiet_wait(server)
        pilot.check_deadline("%s %s" % (block, name))  # the wait can use up the time
        res = phase(ls, server, qs, load_secs, interval, nice, **kw)
        res["restart"], res["quiet"], res["prelude"] = re_, q, pre
        R.setdefault(block, {})[name] = res
        ran.append((block, name))
    if "classification" not in R:
        R["classification"] = classify(R.get("cold_phases", {}), R.get("warm_phases", {}))
    return ran


# ---------------------------------------------------------------------- run

def args(argv=None):
    ap = argparse.ArgumentParser()
    for a in ("--bin", "--work", "--user", "--pg-socket", "--pg-password-file"):
        ap.add_argument(a, required=True)
    ap.add_argument("--until", type=int, required=True,
                    help="the whole run's end, seconds since the epoch (README R3b step 1)")
    ap.add_argument("--limit", type=int, default=10_000_000)
    ap.add_argument("--pause-at", type=int, default=4_000_000)
    ap.add_argument("--load-secs", type=int, default=20)
    ap.add_argument("--names-sample", type=int, default=pilot10m.NAMES_SAMPLE)
    ap.add_argument("--interval", type=float, default=INTERVAL,
                    help="seconds between /proc samples; at least 1")
    ap.add_argument("--preflight-free-gib", type=int, default=pilot10m.PREFLIGHT_FREE // pilot10m.GIB)
    ap.add_argument("--min-free-gib", type=int, default=pilot10m.MIN_FREE // pilot10m.GIB)
    a = ap.parse_args(argv)
    if not 0 < a.pause_at < a.limit:
        ap.error("--pause-at must be between 0 and --limit")
    if a.interval < 1.0:
        ap.error("--interval is 1 s or more")
    a.kind, a.source = "bitmagnet", None  # what pilot.preflight reads
    return a


def configure():
    """The 10M driver's settings, then R3b's shorter limits."""
    pilot10m.configure()
    pilot.LIMITS.clear()
    pilot.LIMITS.update(LIMITS)
    pilot.DEADLINE[0] = pilot.STARTED + LIMITS["run"]


def main(argv=None):
    a = args(argv)
    configure()
    pilot10m.MIN_FREE = a.min_free_gib * pilot10m.GIB
    pilot.MIN_FREE = pilot10m.MIN_FREE
    pilot.DEADLINE[0] = pilot.deadline_from(a.until, time.time(), now(), pilot.DEADLINE[0])
    pilot.check_deadline("preflight")

    R = pilot.PARTIAL
    R["kind"] = "bitmagnet"
    R["stage"] = "R3b diagnostics"
    if os.geteuid() == 0:
        pilot10m.check_free(os.path.dirname(os.path.abspath(a.work)), "preflight",
                            a.preflight_free_gib * pilot10m.GIB)
    uid, gid, work, run, src = pilot.preflight(a)
    if subprocess.run(pilot.setpriv(uid, gid) + [sys.executable, "-I", pilot10m.__file__,
                                                 "--as-user", "ping"],
                      capture_output=True, env={"PATH": "/usr/bin:/bin"},
                      **pilot.QUIET).returncode:
        raise Stop("STOP: the pilot user can't run the 10M driver's reads")
    logs = os.path.join(work, "logs")
    data = os.path.join(run, "data")
    db = os.path.join(data, "lodestar.db")
    ls = DiagPilot(a.bin, data, logs, uid, gid, run)

    # init, as R3
    ls.start()
    ls.login()
    ls.stop()
    r, _ = ls.cli("import", "inspect", *src, "--json", check=False, limit=pilot.LIMITS["inspect"])
    if r.returncode != 0:
        raise Stop("STOP: inspect refused the source (label %s)" % pilot.refusal_label(r.stderr))
    R |= {"machine": pilot.machine(), "limits_s": LIMITS, "interval_s": a.interval,
          "nice": NICE, "free_gib_at_start": round(pilot.free_bytes(work) / pilot10m.GIB),
          "rule": {"lines_ms": LINES_MS, "few_majflt_per_query": FEW_MAJFLT_PER_QUERY,
                   "cold_majflt_per_query": COLD_MAJFLT_PER_QUERY,
                   "cold_over_warm": COLD_OVER_WARM,
                   "busy_near_all": BUSY_NEAR_ALL, "server_share": SERVER_SHARE,
                   "one_client_server_cores": ONE_CLIENT_SERVER_CORES,
                   "little_iowait": LITTLE_IOWAIT, "quiet_cores": QUIET_CORES,
                   "quiet_window_s": QUIET_WINDOW_S, "quiet_deadline_s": QUIET_DEADLINE_S},
          "seeds": {"names": pilot10m.NAMES_SEED, "queries": pilot10m.QUERY_SEED}}

    # write and drain, as R3 (no backup: skipped)
    pilot.check_deadline("write")
    pilot10m.floor(work, "write")
    R["import"] = imp = pilot.write_legs(ls, src, a.limit, a.pause_at)
    pilot.forget_password()
    pilot.check_deadline("drain")
    pilot10m.floor(work, "drain")
    ls.start()
    ls.login()
    searchable, stats, _ = pilot.drain(ls, pilot.LIMITS["drain"])
    R["drain"] = {"searchable_s": round(searchable, 3), "stored": stats["stored_torrents"],
                  "searchable": stats["searchable_torrents"]}
    imp["end_to_end_per_s"] = round(imp["read"] / (imp["write_s"] + searchable), 1)
    ls.stop()

    # cold start, as R3's step (no idle wait: skipped); then the query mix
    pilot.check_deadline("cold")
    R["page_cache_dropped"] = smoke.drop_caches()
    st = ls.start()
    ls.login()
    ms, err = cold_search(ls, "file:(ext:flac size:>50MB)")
    ms2, err2 = cold_search(ls, "file:(ext:flac size:>50MB)")
    R["cold"] = {"start_s": round(st, 3), "first_file_search_ms": ms, "second_same_ms": ms2,
                 "first_file_search_error": err, "second_same_error": err2}
    names = ls.as_user("names_sample", db, a.names_sample, pilot10m.NAMES_SEED)
    R["seeds"]["names_read"] = len(names)
    qs = smoke.queries(names, random.Random(pilot10m.QUERY_SEED))
    del names
    pilot.SECRETS.update(pilot.secrets_of(qs))

    # the measured phases, each on a restarted server after a quiet check
    run_phases(ls, qs, R, a.load_secs, a.interval)
    ls.stop()
    R["free_gib_at_end"] = round(pilot.free_bytes(work) / pilot10m.GIB)
    R["run_s"] = round(now() - pilot.STARTED, 1)
    return R


def exit_if_failed(R):
    """After the report is written: a run with a failed phase exits non-zero."""
    if R.get("result") == "failed":
        raise SystemExit("FAILED: a phase's prelude failed (failed_phases in the report)")


def run(argv=None, out=None):
    try:
        R = main(argv)
        pilot.finish(R, pilot.SECRETS, out)
    except BaseException as e:
        pilot.PARTIAL["stopped"] = str(e) if isinstance(e, SystemExit) else type(e).__name__
        pilot.finish(pilot.PARTIAL, pilot.SECRETS, out)
        raise
    else:
        exit_if_failed(R)
    finally:
        pilot.cleanup()


if __name__ == "__main__":
    run()
