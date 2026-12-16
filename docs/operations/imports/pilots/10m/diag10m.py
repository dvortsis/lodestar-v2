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
   cold-start step did, then the same 50 warm-up queries;
2. runs R3's three load phases on that cold cache (`cold`);
3. runs one full pass of the query mix (`warmup`);
4. runs the three phases again (`warm`);
5. runs the 1- and 4-client phases once more with the query client at
   nice 10 (`warm_nice`), after and never instead of the unchanged ones.
Each phase is sampled from /proc only, every --interval seconds (1 s or
more): the server's CPU and page faults (/proc/<pid>/stat), the client's
CPU (/proc/self/stat), the machine's CPU and iowait (/proc/stat) and the
page cache (/proc/meminfo).

Run it as root inside new network and mount namespaces (README R3b step 4):

  unshare --net --mount --propagation private \\
    python3 -I diag10m.py --bin BIN --work W --user lodestar-pilot --until EPOCH \\
      --pg-socket SOCKDIR --pg-password-file PWFILE
"""
import argparse
import os
import random
import subprocess
import sys
import threading
import time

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
# query, and at least COLD_OVER_WARM times the warm phase's. The server's
# own result cache (keyword searches, 600 s) also makes a later phase
# faster, without the page cache: this keeps it from passing for disk.
COLD_MAJFLT_PER_QUERY = 1.0
COLD_OVER_WARM = 10.0
# "CPU near the 4 cores' limit", read as the machine saturated with the
# server its main user: the query client shares the cores and takes up to
# about one, so the server alone can't reach four.
BUSY_NEAR_ALL = 0.90  # the machine's busy share of CPU time
SERVER_SHARE = 0.60  # ... of which the server's own CPU is at least this share
LITTLE_IOWAIT = 0.05  # "little iowait": share of the machine's CPU time


# ------------------------------------------------------------------- /proc

def proc_stat_cpu(path="/proc/stat"):
    """The machine's CPU time in ticks: busy (user, nice, system, irq,
    softirq, steal), iowait, idle and the total."""
    with open(path) as f:
        f_ = f.readline().split()
    if f_[0] != "cpu":
        raise ValueError("no cpu line")
    v = [int(x) for x in f_[1:9]] + [0] * max(0, 9 - len(f_))
    user, nice, system, idle, iowait, irq, softirq, steal = v[:8]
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
    me = pid_stat("self", proc)
    return {"t": now(), "server": s, "client": me,
            "cpu": proc_stat_cpu(os.path.join(proc, "stat")),
            "mem": meminfo(os.path.join(proc, "meminfo"))}


def delta(a, b, queries, ncpu):
    """What one phase cost, from its first and last snapshots: CPU in cores
    (seconds of CPU per second of wall time), shares of the machine's CPU
    time, page faults (and major faults per query) and the page cache."""
    wall = b["t"] - a["t"]
    tick = lambda d: d / CLK_TCK  # noqa: E731
    srv = {k: b["server"][k] - a["server"][k] for k in a["server"]}
    cli = {k: b["client"][k] - a["client"][k] for k in a["client"]}
    cpu = {k: b["cpu"][k] - a["cpu"][k] for k in a["cpu"]}
    total = cpu["total"] or 1
    server_cores = tick(srv["utime"] + srv["stime"]) / wall if wall > 0 else None
    return {
        "wall_s": round(wall, 1),
        "server_cores": None if server_cores is None else round(server_cores, 2),
        "client_cores": round(tick(cli["utime"] + cli["stime"]) / wall, 2) if wall > 0 else None,
        "machine_busy_share": round(cpu["busy"] / total, 3),
        "machine_iowait_share": round(cpu["iowait"] / total, 3),
        "server_share_of_busy": round(tick(srv["utime"] + srv["stime"]) /
                                      (tick(cpu["busy"]) or 1), 3),
        "ncpu": ncpu,
        "server_majflt": srv["majflt"], "server_minflt": srv["minflt"],
        "majflt_per_query": round(srv["majflt"] / queries, 3) if queries else None,
        "page_cache_start": a["mem"].get("Cached"), "page_cache_end": b["mem"].get("Cached"),
        "mem_available_end": b["mem"].get("MemAvailable"),
    }


class Diag:
    """Snapshots every `interval` s through one phase; `stop()` gives the
    phase's delta, plus the highest iowait share and server cores seen in
    any one interval."""

    def __init__(self, server_pid, interval=INTERVAL, proc="/proc", ncpu=None, wait=None):
        if interval < 1.0:
            raise ValueError("the sampling interval is 1 s or more")
        self.pid, self.interval, self.proc = server_pid, interval, proc
        self.done = threading.Event()
        self.wait = wait or self.done.wait
        self.ncpu = ncpu or os.cpu_count()
        self.snaps = [snapshot(server_pid, proc)]
        self.t = threading.Thread(target=self.run, daemon=True)
        self.t.start()

    def run(self):
        while not self.wait(self.interval) and not self.done.is_set():
            try:
                self.snaps.append(snapshot(self.pid, self.proc))
            except (OSError, ValueError, IndexError):
                pass

    def stop(self, queries):
        self.done.set()
        self.t.join()
        self.snaps.append(snapshot(self.pid, self.proc))
        out = delta(self.snaps[0], self.snaps[-1], queries, self.ncpu)
        # Steps under half the interval (the last, cut short by stop()) are
        # left out of the one-interval maxima: a sliver of time would spike them.
        steps = [delta(a, b, 0, self.ncpu) for a, b in zip(self.snaps, self.snaps[1:])
                 if b["t"] - a["t"] >= self.interval / 2]
        out["samples"] = len(self.snaps)
        out["interval_s"] = self.interval
        out["max_iowait_share"] = max((s["machine_iowait_share"] for s in steps), default=None)
        out["max_server_cores"] = max((s["server_cores"] for s in steps
                                       if s["server_cores"] is not None), default=None)
        return out


# ----------------------------------------------------------------- phases

def set_nice(n):
    """The calling thread's niceness (Linux: per thread). Threads it starts
    after this inherit it, as smoke.load's client threads do."""
    os.setpriority(os.PRIO_PROCESS, 0, n)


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
    """One pass over the whole query mix, in order, one client."""
    d = Diag(server_pid, interval)
    t = now()
    errors = 0
    for i, (_, q) in enumerate(qs):
        if i % 100 == 0:
            try:
                pilot.check_deadline("warm-up")
            except BaseException:
                d.stop(0)
                raise
        try:
            ls.search(q)
        except Exception:
            errors += 1
    return {"queries": len(qs), "errors": errors, "s": round(now() - t, 1),
            "diag": d.stop(len(qs))}


def rows(block):
    """The three rows' p95 from one set of phases."""
    return {"keyword_1": block["load_1client"]["keyword"]["p95_ms"],
            "keyword_4": block["load"]["keyword"]["p95_ms"],
            "file_4": block["load"]["file"]["p95_ms"]}


def diag_of(block, row):
    return block["load_1client" if row.endswith("_1") else "load"]["diag"]


def classify(cold, warm):
    """The decision rule, fixed before the run (runner's ruling; README R3b
    "The rule"), for each row over its line in R3, read from the unchanged
    warm phases:
    - disk: cold p95 at or over the line (R3 reproduced), warm p95 under
      it, few major faults while warm (at most FEW_MAJFLT_PER_QUERY a
      query), and the cold phase visibly reading from disk (at least
      COLD_MAJFLT_PER_QUERY major faults a query, and COLD_OVER_WARM times
      the warm phase's), so the server's result cache can't pass for it;
    - cpu: warm p95 still over the line, with the machine's CPU near all
      its cores (busy share ≥ BUSY_NEAR_ALL), the server's own CPU at least
      SERVER_SHARE of that, and little iowait (≤ LITTLE_IOWAIT);
    - anything else: unsettled, and the row stays an owner question.
    The cold phases are reported beside, for the faults they took."""
    out = {}
    w, c = rows(warm), rows(cold)
    for row, line in LINES_MS.items():
        d = diag_of(warm, row)
        evidence = {"cold_p95_ms": c[row], "warm_p95_ms": w[row], "line_ms": line,
                    "warm_majflt_per_query": d["majflt_per_query"],
                    "cold_majflt_per_query": diag_of(cold, row)["majflt_per_query"],
                    "warm_busy_share": d["machine_busy_share"],
                    "warm_server_share_of_busy": d["server_share_of_busy"],
                    "warm_iowait_share": d["machine_iowait_share"],
                    "warm_server_cores": d.get("server_cores"),
                    "warm_client_cores": d.get("client_cores")}
        wm, cm = d["majflt_per_query"], diag_of(cold, row)["majflt_per_query"]
        few = wm is not None and wm <= FEW_MAJFLT_PER_QUERY
        cold_read = cm is not None and cm >= COLD_MAJFLT_PER_QUERY and \
            cm >= COLD_OVER_WARM * (wm or 0)
        if c[row] >= line and w[row] < line and few and cold_read:
            verdict = "disk"
        elif (w[row] >= line and d["machine_busy_share"] >= BUSY_NEAR_ALL
              and d["server_share_of_busy"] >= SERVER_SHARE
              and d["machine_iowait_share"] <= LITTLE_IOWAIT):
            verdict = "cpu"
        else:
            verdict = "unsettled"
        out[row] = dict(evidence, verdict=verdict)
    return out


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
    ls = pilot10m.Pilot10(a.bin, data, logs, uid, gid, run)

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
                   "little_iowait": LITTLE_IOWAIT},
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

    # cold start, as R3's step (no idle wait: skipped)
    pilot.check_deadline("cold")
    R["page_cache_dropped"] = smoke.drop_caches()
    st = ls.start()
    ls.login()
    server = pilot10m.child_of(ls.proc.pid)
    dt, _ = ls.search("file:(ext:flac size:>50MB)")
    dt2, _ = ls.search("file:(ext:flac size:>50MB)")
    R["cold"] = {"start_s": round(st, 3), "first_file_search_ms": round(dt * 1000, 1),
                 "second_same_ms": round(dt2 * 1000, 1)}
    names = ls.as_user("names_sample", db, a.names_sample, pilot10m.NAMES_SEED)
    R["seeds"]["names_read"] = len(names)
    qs = smoke.queries(names, random.Random(pilot10m.QUERY_SEED))
    del names
    pilot.SECRETS.update(pilot.secrets_of(qs))
    for _, qq in qs[:50]:
        ls.search(qq)

    def block(nice=0, insights=True):
        b = {"load_1client": phase(ls, server, qs, a.load_secs, a.interval, nice, threads=1),
             "load": phase(ls, server, qs, a.load_secs, a.interval, nice)}
        if insights:
            b["load_insights_1s"] = phase(ls, server, qs, a.load_secs, a.interval, nice,
                                          insights_every=1.0)
        return b

    pilot.check_deadline("cold load")
    R["cold_phases"] = block()
    pilot.check_deadline("warm-up")
    R["warmup"] = warmup(ls, server, qs, a.interval)
    pilot.check_deadline("warm load")
    R["warm_phases"] = block()
    pilot.check_deadline("nice load")
    R["warm_nice_phases"] = block(NICE, insights=False)
    R["classification"] = classify(R["cold_phases"], R["warm_phases"])
    ls.stop()
    R["free_gib_at_end"] = round(pilot.free_bytes(work) / pilot10m.GIB)
    R["run_s"] = round(now() - pilot.STARTED, 1)
    return R


def run(argv=None, out=None):
    try:
        pilot.finish(main(argv), pilot.SECRETS, out)
    except BaseException as e:
        pilot.PARTIAL["stopped"] = str(e) if isinstance(e, SystemExit) else type(e).__name__
        pilot.finish(pilot.PARTIAL, pilot.SECRETS, out)
        raise
    finally:
        pilot.cleanup()


if __name__ == "__main__":
    run()
