#!/usr/bin/env python3
"""G-import-10M driver: the offline import at 10M on real data (Bitmagnet
input B), with Lodestar unprivileged and no network. Prints one JSON object
of aggregates on stdout; raw logs stay in WORK/logs and are never reported.

It is a thin layer over the 1M driver (`../1m/pilot.py`), imported, not
copied. Everything that keeps the run safe is the 1M driver's, unchanged:
the preflight (root, namespaces, the user check, the bench key's per-file
check, the tmpfs over /run, the socket's read-only bind, WORK's layout), the
setpriv runner, the two write legs around one SIGINT, the drain, the
calibrated removal sample, the scrub and the clean-up. See that file's
docstring for who touches what.

What this file adds, for 10M (README "What the driver does"):
- 10M limits and a higher free-space floor, set on the 1M module;
- its own step sequence (`main`), because the 1M one waits 15 s for idle
  and reads every name and hash into memory;
- RSS split into anonymous, file-backed and shared memory, at every point;
- idle RSS 1, 3 and 10 minutes after searchable;
- query words from a seeded sample of names, read by SQL;
- the removal check's set arithmetic in SQLite, run as the pilot user
  against a snapshot file in the user's own folder;
- the file-list mix.

Run it as root inside new network and mount namespaces (README step 4):

  unshare --net --mount --propagation private \\
    python3 -I pilot10m.py --bin BIN --work W --user lodestar-pilot --until EPOCH \\
      --pg-socket SOCKDIR --pg-password-file PWFILE
"""
import argparse
import json
import os
import random
import re
import sqlite3
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "1m"))
import pilot  # noqa: E402  (it puts ../smoke on the path too)
import overlap  # noqa: E402
import smoke  # noqa: E402
from pilot import Stop, now  # noqa: E402

# Seconds each step may take (README "Time limits"): about 4 to 5 times the
# 1M run's figures scaled by 10. --until caps them all by what's left of
# the whole run's 10 h.
LIMITS = {
    "run": 9 * 3600,
    "cli": 2700,
    "inspect": 3600,
    "write": 9000,
    "drain": 9000,
    "backup": 1800,
    "restore": 9000,
    "remove": 5400,
    "healthz": 600,
}
GIB = 1 << 30
PREFLIGHT_FREE = 150 * GIB  # free space the run needs before it starts
MIN_FREE = 75 * GIB  # the stop rule at every later check
IDLE_AT = (60, 180, 600)  # seconds after searchable; the last is "idle"
NAMES_SAMPLE = 1_000_000  # names the query mix is drawn from
NAMES_SEED = 20261217
QUERY_SEED = 20261216  # the 1M run's query seed
SHARED_SEED = 11  # the 1M run's seed for the 500 shared hashes
CANDIDATES = 5000  # each removal group's candidates for the search sample
FILES_PARTIAL = 1 << 7  # flags::FILES_PARTIAL
# The steps the 75 GiB stop is checked before, in `main`'s order (README
# "Disk"); preflight checks 150 GiB first.
FLOOR_STEPS = ("backup0", "write", "drain", "backup1", "restore", "remove")


def check_free(path, step, minimum=None):
    """The free-space stop rule at `step`: MIN_FREE unless `minimum` says
    otherwise. Replaces the 1M driver's, whose message names 50 GiB."""
    need = MIN_FREE if minimum is None else minimum
    free = pilot.free_bytes(path)
    if free < need:
        raise Stop("STOP: free space under %d GiB before step %s" % (need // GIB, step))
    return free


def floor(work, step):
    """The in-run stop at one of FLOOR_STEPS."""
    if step not in FLOOR_STEPS:
        raise ValueError("not a floor step: %s" % step)
    return check_free(work, step)


def configure():
    """Puts the 10M limits and floor on the 1M module, whose functions read
    them at call time."""
    pilot.LIMITS.clear()
    pilot.LIMITS.update(LIMITS)
    pilot.MIN_FREE = MIN_FREE
    pilot.check_free = check_free
    pilot.DEADLINE[0] = pilot.STARTED + LIMITS["run"]


# ------------------------------------------------------------------ memory

def proc_status(pid, proc="/proc"):
    """A process's memory lines from /proc/PID/status, in bytes."""
    with open(os.path.join(proc, str(pid), "status")) as f:
        s = f.read()
    out = {}
    for k in ("VmRSS", "RssAnon", "RssFile", "RssShmem", "VmHWM"):
        m = re.search(r"^%s:\s+(\d+) kB" % k, s, re.M)
        out[k] = int(m.group(1)) * 1024 if m else 0
    return out


def child_of(pid, proc="/proc"):
    """The one child of `pid` (the `serve --child` under the supervisor)."""
    kids = []
    for d in os.listdir(proc):
        if d.isdigit():
            try:
                with open(os.path.join(proc, d, "stat")) as f:
                    ppid = int(f.read().rsplit(")", 1)[1].split()[1])
            except (OSError, ValueError, IndexError):
                continue
            if ppid == pid:
                kids.append(int(d))
    if len(kids) != 1:
        raise SystemExit("expected one server child, found %d" % len(kids))
    return kids[0]


def split(sup, ch):
    """The report's RSS split from the supervisor's and the child's status:
    the child's RSS and its anonymous, file-backed and shared parts, and the
    total (supervisor + child) with its anonymous and file-backed parts."""
    return {"child": ch["VmRSS"], "child_anon": ch["RssAnon"], "child_file": ch["RssFile"],
            "child_shmem": ch["RssShmem"], "child_hwm": ch["VmHWM"],
            "total": sup["VmRSS"] + ch["VmRSS"], "total_anon": sup["RssAnon"] + ch["RssAnon"],
            "total_file": sup["RssFile"] + ch["RssFile"]}


def parent_of(pid, proc="/proc"):
    """A process's parent pid, or None once it has gone."""
    try:
        with open(os.path.join(proc, str(pid), "stat")) as f:
            return int(f.read().rsplit(")", 1)[1].split()[1])
    except (OSError, ValueError, IndexError):
        return None


def rss_split(ls, proc="/proc"):
    pid = ls.proc.pid
    return split(proc_status(pid, proc), proc_status(child_of(pid, proc), proc))


class SplitSampler:
    """The server's RSS split every 0.25 s until stopped. `snapshot()` gives
    each figure's own peak (`peak`) and the whole split at the moment the
    total peaked (`at_total_peak`), since the parts peak at different
    times. Same interface as the 1M driver's Sampler, so `pilot.drain`
    takes it."""

    def __init__(self, ls, read=None, every=0.25, proc="/proc"):
        self.ls, self.every, self.proc, self.child = ls, every, proc, None
        self.read = read or (lambda ls: self.sample())
        self.peak, self.at_peak = {}, {}
        self.done, self.lock = threading.Event(), threading.Lock()
        self.t = threading.Thread(target=self.run, daemon=True)
        self.t.start()

    def add(self, s):
        with self.lock:
            for k, v in s.items():
                self.peak[k] = max(self.peak.get(k, 0), v)
            if s["total"] >= self.at_peak.get("total", -1):
                self.at_peak = dict(s)

    def sample(self):
        """rss_split, with the child's pid found once and kept while it is
        still the server's child, rather than a scan of /proc every 0.25 s
        through the latency phases."""
        pid = self.ls.proc.pid
        try:
            if self.child is None or parent_of(self.child, self.proc) != pid:
                self.child = child_of(pid, self.proc)
            return split(proc_status(pid, self.proc), proc_status(self.child, self.proc))
        except (OSError, SystemExit, ValueError, IndexError):
            self.child = None
            raise

    def run(self):
        while not self.done.wait(self.every):
            try:
                s = self.read(self.ls)
            except (SystemExit, OSError, AttributeError, TypeError, ValueError, IndexError):
                continue  # the child isn't up yet, or is going
            self.add(s)

    def snapshot(self):
        with self.lock:
            return {"peak": dict(self.peak), "at_total_peak": dict(self.at_peak)}

    def stop(self):
        self.done.set()
        self.t.join()
        return self.snapshot()


# --------------------------------------------- reads, run as the pilot user

def op_sizes(data):
    """The 1M driver's sizes, plus the rows marked FILES_PARTIAL."""
    out = pilot.op_sizes(data)
    c = pilot.ro(os.path.join(data, "lodestar.db"))
    out["counts"]["files_partial"] = c.execute(
        "SELECT count(*) FROM torrents WHERE flags & ?", (FILES_PARTIAL,)).fetchone()[0]
    c.close()
    return out


def op_names_sample(db, n, seed):
    """Up to `n` stored names, a seeded uniform sample of torrent ids read by
    SQL in chunks; every name when the store holds no more than `n`."""
    n, c = int(n), pilot.ro(db)
    lo, hi, count = c.execute("SELECT min(id), max(id), count(*) FROM torrents").fetchone()
    if not count:
        c.close()
        return []
    if count <= n:
        out = [r[0] for r in c.execute("SELECT name FROM torrents")]
        c.close()
        return out
    ids = random.Random(int(seed)).sample(range(lo, hi + 1), min(n, hi - lo + 1))
    out = []
    for i in range(0, len(ids), 900):
        chunk = ids[i:i + 900]
        q = "SELECT name FROM torrents WHERE id IN (%s)" % ",".join("?" * len(chunk))
        out += [r[0] for r in c.execute(q, chunk)]
    c.close()
    return out


def op_job_sample(db, job, n, seed):
    """`n` of a job's own hashes, drawn by seeded torrent ids in the job's id
    range and kept if the job holds them; at most 100 tries a hash. Returns
    hex, short if the job is too sparse (the caller stops on that)."""
    job, n, c = int(job), int(n), pilot.ro(db)
    lo, hi = c.execute("SELECT min(torrent_id), max(torrent_id) FROM import_membership"
                       " WHERE job = ?", (job,)).fetchone()
    out, seen = [], set()
    if lo is not None:
        rng = random.Random(int(seed))
        for _ in range(100 * n):
            if len(out) == n or len(seen) > hi - lo:
                break
            tid = rng.randint(lo, hi)
            if tid in seen:
                continue
            seen.add(tid)
            r = c.execute("SELECT t.info_hash FROM import_membership m JOIN torrents t"
                          " ON t.id = m.torrent_id WHERE m.torrent_id = ? AND m.job = ?",
                          (tid, job)).fetchone()
            if r:
                out.append(bytes(r[0]).hex())
    c.close()
    return out


GROUPS = ("only1", "both", "new2", "kept")


def op_snapshot(db, snap, job1, job2):
    """Before the removal: job 1's own hashes, the shared ones, job 2's new
    ones and all of job 2's, each in a table of a new SQLite file in the
    pilot user's folder (refusing an existing one). Returns each group's
    count and how many of it a rule hides."""
    if os.path.lexists(snap):
        raise SystemExit("the snapshot file exists")
    fd = os.open(snap, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    os.close(fd)
    c = sqlite3.connect("file:%s" % snap, uri=True)
    c.execute("PRAGMA journal_mode = OFF")
    c.execute("PRAGMA synchronous = OFF")
    c.execute("ATTACH ? AS s", ("file:%s?mode=ro" % db,))
    j1, j2 = int(job1), int(job2)
    member = ("SELECT t.info_hash FROM s.import_membership m JOIN s.torrents t"
              " ON t.id = m.torrent_id WHERE m.job = ?")
    other = (" AND %s EXISTS (SELECT 1 FROM s.import_membership o"
             " WHERE o.torrent_id = m.torrent_id AND o.job = ?)")
    sql = {"only1": (member + other % "NOT", (j1, j2)),
           "both": (member + other % "", (j1, j2)),
           "new2": (member + other % "NOT", (j2, j1)),
           "kept": (member, (j2,))}
    out = {}
    c.execute("BEGIN")  # one read of the store for every group
    for g in GROUPS:
        c.execute("CREATE TABLE %s (id INTEGER PRIMARY KEY, h BLOB NOT NULL)" % g)
        q, args = sql[g]
        c.execute("INSERT INTO %s (h) %s" % (g, q), args)
        n = c.execute("SELECT count(*) FROM %s" % g).fetchone()[0]
        hidden = c.execute("SELECT count(*) FROM %s g JOIN s.torrents t ON t.info_hash = g.h"
                           " WHERE t.flags & ?" % g, (pilot.HIDDEN,)).fetchone()[0]
        out[g] = {"rows": n, "hidden": hidden}
    c.commit()
    c.close()
    return out


def op_candidates(snap, group, cap, seed):
    """Up to `cap` of a snapshot group's hashes, in a seeded order: the
    candidates `pilot.shown_sample` tries."""
    if group not in GROUPS:
        raise SystemExit("no such group")
    c = sqlite3.connect("file:%s?mode=ro" % snap, uri=True)
    n = c.execute("SELECT count(*) FROM %s" % group).fetchone()[0]
    ids = random.Random(int(seed)).sample(range(1, n + 1), min(int(cap), n))
    out = []
    for i in ids:
        out.append(bytes(c.execute("SELECT h FROM %s WHERE id = ?" % group,
                                   (i,)).fetchone()[0]).hex())
    c.close()
    return out


def op_removal_check(db, snap, job1, job2):
    """After the removal, by join, for every row: job 1's own records left in
    the store, job 2's records missing from it, and the membership and
    quality rows (the 1M driver's `removal`)."""
    out = pilot.op_removal(db, job1, job2)
    c = sqlite3.connect("file:%s?mode=ro" % snap, uri=True)
    c.execute("ATTACH ? AS s", ("file:%s?mode=ro" % db,))
    out["job1_only_left_in_store"] = c.execute(
        "SELECT count(*) FROM only1 g JOIN s.torrents t ON t.info_hash = g.h").fetchone()[0]
    out["job2_missing_from_store"] = c.execute(
        "SELECT count(*) FROM kept g WHERE NOT EXISTS"
        " (SELECT 1 FROM s.torrents t WHERE t.info_hash = g.h)").fetchone()[0]
    c.close()
    return out


OPS = dict(pilot.OPS, sizes=op_sizes, names_sample=op_names_sample, job_sample=op_job_sample,
           snapshot=op_snapshot, candidates=op_candidates, removal_check=op_removal_check)


class Pilot10(pilot.Pilot):
    """The 1M driver's Pilot, with `--as-user` reads run through this file,
    so they reach the ops above."""

    def as_user(self, op, *args, limit=None):
        lim = pilot.capped(limit or pilot.LIMITS["cli"])
        try:
            r = subprocess.run(self.prefix + [sys.executable, "-I", os.path.abspath(__file__),
                                              "--as-user", op, *map(str, args)],
                               env=self.env, capture_output=True, text=True, timeout=lim,
                               **pilot.QUIET)
        except subprocess.TimeoutExpired:
            raise Stop("STOP: the read %s passed its %d s limit" % (op, lim))
        if r.returncode != 0:
            with self.logfile("as-user-%s.log" % op) as f:
                f.write(r.stderr)
            raise Stop("STOP: the read %s failed (log %02d)" % (op, self.n))
        return json.loads(r.stdout)


# -------------------------------------------------------------- summaries

def file_list_mix(imp, counts):
    """How much of what was read had no file list (Bitmagnet's `no_info`,
    one per torrent, legs 1 and 2) and how many stored rows are marked
    FILES_PARTIAL. The size per torrent depends on it."""
    no_info = sum(imp[leg]["findings"].get("no_info", 0) for leg in ("leg1", "leg2"))
    return {"read": imp["read"], "no_info": no_info,
            "no_info_pct": round(no_info / imp["read"] * 100, 2) if imp["read"] else None,
            "stored": counts["torrents"], "files_partial": counts["files_partial"]}


def bytes_per_record(sizes, store, empty, stored):
    """The 1M report's split, per stored torrent, net of the empty store."""
    e = empty
    return {
        "basis": stored,
        "sqlite_tables": round((store["tables"] - e["store"]["tables"]) / stored, 1),
        "sqlite_indexes": round((store["indexes"] - e["store"]["indexes"]) / stored, 1),
        "provenance": round((store["provenance"] - e["store"]["provenance"]) / stored, 1),
        "sqlite_file": round((sizes["db"] - e["db"]) / stored, 1),
        "search_index": round((sizes["index"] - e["index"]) / stored, 1),
        **smoke.index_figures(sizes, e, stored),
        "hot": round((sizes["hot"] - e["hot"]) / stored, 1),
        "all_in": round((sizes["total"] - e["total"]) / stored, 1),
    }


def load_phase(ls, qs, secs, **kw):
    """One query-load phase, with the RSS split sampled through it."""
    s = SplitSampler(ls)
    res = smoke.load(ls, qs, secs, **kw)
    res["rss"] = s.stop()
    return res


def idle_points(ls, t0, at=IDLE_AT, clock=now, sleep=time.sleep, read=rss_split):
    """The RSS split at each of `at` seconds after `t0` (searchable)."""
    out = {}
    for s in at:
        pilot.check_deadline("idle %ds" % s)
        sleep(max(0, min(t0 + s - clock(), pilot.remaining())))
        pilot.check_deadline("idle %ds" % s)
        out["%ds" % s] = dict(read(ls), at_s=round(clock() - t0, 1))
    return out


# ---------------------------------------------------------------------- run

def args(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--work", required=True, help="a new folder: the driver makes it")
    ap.add_argument("--user", required=True)
    ap.add_argument("--until", type=int, required=True,
                    help="the whole run's end, seconds since the epoch (README step 1)")
    ap.add_argument("--pg-socket", required=True, help="the socket volume's folder")
    ap.add_argument("--pg-password-file", required=True, help="the reader's password file")
    ap.add_argument("--limit", type=int, default=10_000_000)
    ap.add_argument("--pause-at", type=int, default=4_000_000)
    ap.add_argument("--load-secs", type=int, default=20)
    ap.add_argument("--idle-at", default=",".join(map(str, IDLE_AT)),
                    help="seconds after searchable, comma-separated; the last is idle")
    ap.add_argument("--names-sample", type=int, default=NAMES_SAMPLE)
    ap.add_argument("--preflight-free-gib", type=int, default=PREFLIGHT_FREE // GIB)
    ap.add_argument("--min-free-gib", type=int, default=MIN_FREE // GIB)
    a = ap.parse_args(argv)
    if not 0 < a.pause_at < a.limit:
        ap.error("--pause-at must be between 0 and --limit")
    try:
        a.idle_at = tuple(sorted(int(x) for x in a.idle_at.split(",")))
    except ValueError:
        ap.error("--idle-at takes whole seconds, comma-separated")
    if not a.idle_at or a.idle_at[0] < pilot.POST_DRAIN_S:
        ap.error("--idle-at must start at or after %d s" % pilot.POST_DRAIN_S)
    a.kind, a.source = "bitmagnet", None  # what pilot.preflight reads
    return a


def main(argv=None):
    global MIN_FREE
    a = args(argv)
    configure()
    MIN_FREE = a.min_free_gib * GIB
    pilot.MIN_FREE = MIN_FREE
    pilot.DEADLINE[0] = pilot.deadline_from(a.until, time.time(), now(), pilot.DEADLINE[0])
    pilot.check_deadline("preflight")

    R = pilot.PARTIAL
    R["kind"] = "bitmagnet"
    if os.geteuid() == 0:  # the 1M preflight stops otherwise, with its own message
        check_free(os.path.dirname(os.path.abspath(a.work)), "preflight",
                   a.preflight_free_gib * GIB)
    uid, gid, work, run, src = pilot.preflight(a)
    if subprocess.run(pilot.setpriv(uid, gid) + [sys.executable, "-I", os.path.abspath(__file__),
                                                 "--as-user", "ping"],
                      capture_output=True, env={"PATH": "/usr/bin:/bin"},
                      **pilot.QUIET).returncode:
        raise Stop("STOP: the pilot user can't run the 10M driver")
    logs = os.path.join(work, "logs")
    data = os.path.join(run, "data")
    db = os.path.join(data, "lodestar.db")
    ls = Pilot10(a.bin, data, logs, uid, gid, run)

    # init: start once, set up, stop. Default config, no rules.
    t_empty = ls.start()
    ls.login()
    time.sleep(5)
    rss_empty = rss_split(ls)
    ls.stop()

    # inspect: proves the user reaches the source, and what it is
    r, dt = ls.cli("import", "inspect", *src, "--json", check=False,
                   limit=pilot.LIMITS["inspect"])
    R["inspect"] = {"s": round(dt, 3), "exit": r.returncode, "label": pilot.refusal_label(r.stderr)}
    if r.returncode != 0:
        raise Stop("STOP: inspect refused the source (label %s)" % R["inspect"]["label"])
    R["inspect"] |= pilot.inspect_summary(json.loads(r.stdout))

    R |= {"machine": pilot.machine(), "limits_s": LIMITS, "cold_start_empty_s": round(t_empty, 3),
          "rss_empty_idle": rss_empty, "free_gib_at_start": round(pilot.free_bytes(work) / GIB),
          "floors_gib": {"preflight": a.preflight_free_gib, "stop": a.min_free_gib},
          "seeds": {"names": NAMES_SEED, "names_sample": a.names_sample, "queries": QUERY_SEED,
                    "shared": SHARED_SEED, "search_samples": [7, 8, 9]}}
    empty = ls.as_user("sizes", data)
    R["empty"] = dict(empty["data"], store=empty["store"], counts=empty["counts"])

    # backup0
    pilot.check_deadline("backup0")
    floor(work, "backup0")
    b0 = os.path.join(run, "backup0")
    _, dt = ls.cli("backup", "--to", b0, limit=pilot.LIMITS["backup"])
    R["backup_pre"] = {"s": round(dt, 3), "bytes": ls.as_user("du", b0)}

    # write: two legs around one SIGINT
    pilot.check_deadline("write")
    floor(work, "write")
    R["import"] = imp = pilot.write_legs(ls, src, a.limit, a.pause_at)
    pilot.forget_password()
    R["after_import_offline"] = ls.as_user("sizes", data)["data"]

    # drain, sampled through to 40 s past searchable
    pilot.check_deadline("drain")
    floor(work, "drain")
    st = ls.start()
    ls.login()
    sampler = SplitSampler(ls)
    searchable, stats, peak = pilot.drain(ls, pilot.LIMITS["drain"], sampler)
    t_searchable = now()
    R["drain"] = {"server_start_s": round(st, 3), "searchable_s": round(searchable, 3),
                  "stored": stats["stored_torrents"], "searchable": stats["searchable_torrents"],
                  "rss": peak}
    imp["end_to_end_s"] = round(imp["write_s"] + searchable, 3)
    imp["end_to_end_per_s"] = round(imp["read"] / imp["end_to_end_s"], 1)
    imp["drain_per_s"] = round(stats["stored_torrents"] / searchable, 1)
    time.sleep(max(0, pilot.POST_DRAIN_S - (now() - t_searchable)))
    R["drain"]["rss_to_40s_after"] = sampler.stop()

    # idle: nothing runs but the server until the last point
    R["rss_idle_points"] = idle_points(ls, t_searchable, a.idle_at)
    R["rss_idle"] = R["rss_idle_points"]["%ds" % a.idle_at[-1]]
    R["have_filter"] = ls.metrics("have_")
    R["review_queue"] = pilot.queue_summary(ls.get("/api/v1/filters/queue"))
    rounds = []
    for _ in range(10):
        t = now()
        ls.get("/api/v1/insights/overview")
        ls.get("/api/v1/insights/fetch")
        rounds.append(now() - t)
    R["insights_round_ms"] = {"mean": round(sum(rounds) / 10 * 1000, 1),
                              "max": round(max(rounds) * 1000, 1),
                              "share_of_30s_pct": round(sum(rounds) / 10 / 30 * 100, 3)}
    ls.stop()
    s = ls.as_user("sizes", data)
    store, sizes, counts = s["store"], s["data"], s["counts"]
    R["sizes"] = dict(sizes, store=store, counts=counts, top_objects=s["top_objects"])
    R["bytes_per_record"] = bytes_per_record(sizes, store, R["empty"], counts["torrents"])
    R["file_list_mix"] = file_list_mix(imp, counts)

    # cold
    pilot.check_deadline("cold")
    R["page_cache_dropped"] = smoke.drop_caches()
    st = ls.start()
    ls.login()
    dt, body = ls.search("file:(ext:flac size:>50MB)")
    R["cold"] = {"start_s": round(st, 3), "first_file_search_ms": round(dt * 1000, 1),
                 "first_file_search_hits": len(body.get("hits", []))}
    dt, _ = ls.search("file:(ext:flac size:>50MB)")
    R["cold"]["second_same_ms"] = round(dt * 1000, 1)
    R["rss_after_cold_start"] = rss_split(ls)

    # load: the query mix from a seeded sample of stored names, in memory only
    names = ls.as_user("names_sample", db, a.names_sample, NAMES_SEED)
    R["seeds"]["names_read"] = len(names)
    qs = smoke.queries(names, random.Random(QUERY_SEED))
    del names
    pilot.SECRETS.update(pilot.secrets_of(qs))
    for _, qq in qs[:50]:
        ls.search(qq)
    R["load_1client"] = load_phase(ls, qs, a.load_secs, threads=1)
    R["load"] = load_phase(ls, qs, a.load_secs)
    R["load_insights_1s"] = load_phase(ls, qs, a.load_secs, insights_every=1.0)
    R["rss_after_load"] = rss_split(ls)
    ls.stop()

    # backup1 + restore (the copy as the pilot user, links refused)
    pilot.check_deadline("backup1")
    floor(work, "backup1")
    b1 = os.path.join(run, "backup1")
    _, dt = ls.cli("backup", "--to", b1, limit=pilot.LIMITS["backup"])
    R["backup_post"] = {"s": round(dt, 3), "bytes": ls.as_user("du", b1)}
    rdata = os.path.join(run, "restore")
    os.mkdir(os.path.join(logs, "restore"), 0o700)
    rl = Pilot10(a.bin, rdata, os.path.join(logs, "restore"), uid, gid, run)
    floor(work, "restore")
    t = now()
    # One limit for the whole restore: copy, reindex and drain share it.
    left = lambda: max(1, t + pilot.LIMITS["restore"] - now())  # noqa: E731
    copy_s = ls.as_user("copy", ls.as_user("backup_dir", b1), rdata, limit=left())
    rl.cli("reindex", limit=left())
    st = rl.start()
    rl.login()
    rs = SplitSampler(rl)
    searchable, rstats, _ = pilot.drain(rl, left(), rs)
    R["restore"] = {"copy_s": round(copy_s, 3), "start_s": round(st, 3),
                    "total_to_searchable_s": round(now() - t, 3),
                    "searchable": rstats["searchable_torrents"], "stored": rstats["stored_torrents"],
                    "rss": rs.stop()}
    rl.stop()

    # remove: cancel job 1, job 2 overlaps 500 of its hashes, remove job 1
    pilot.check_deadline("remove")
    floor(work, "remove")
    ls.cli("import", "cancel", "1")
    shared = ls.as_user("job_sample", db, 1, 500, SHARED_SEED)
    if len(shared) != 500:
        raise Stop("STOP: job 1 gave %d of the 500 shared hashes" % len(shared))
    built = os.path.join(work, "tmp", "overlap.sqlite3")
    old = os.umask(0o077)
    try:
        overlap.write(built, [bytes.fromhex(h) for h in shared], 500)
    finally:
        os.umask(old)
    del shared
    os.lchown(built, uid, gid)  # in root's tmp/, which the user can't reach
    ofile = os.path.join(run, "overlap.sqlite3")
    os.rename(built, ofile)  # replaces a name; follows no link
    pilot.CLEANUP.append(ofile)
    r, dt = ls.cli("import", "start", "--source", "magnetico", "--path", ofile, "--json")
    out = json.loads(r.stdout)
    job2 = out["job"]
    R["overlap_import"] = {"s": round(dt, 3), "counters": out["counters"]}
    ls.start()
    ls.login()
    if ls.drain(ls.launched, expect_job=job2, deadline=pilot.capped(pilot.LIMITS["drain"]))[1] \
            is None:
        raise Stop("STOP: job 2 didn't complete")
    before = ls.get("/api/v1/stats")["stored_torrents"]
    snap = os.path.join(run, "removal-snapshot.sqlite3")  # the user's; root never opens it
    groups = ls.as_user("snapshot", db, snap, 1, job2, limit=pilot.LIMITS["remove"])
    # The search samples are rows search shows *now*, before the removal
    # (#1509): default search leaves out more than flags::HIDDEN.
    pilot.check_deadline("removal samples")
    s1, tried1 = pilot.shown_sample(ls, ls.as_user("candidates", snap, "only1", CANDIDATES, 7), 50, 7)
    s_both, tried_both = pilot.shown_sample(
        ls, ls.as_user("candidates", snap, "both", CANDIDATES, 8), 25, 8)
    s_new, tried_new = pilot.shown_sample(
        ls, ls.as_user("candidates", snap, "new2", CANDIDATES, 9), 25, 9)
    s2 = s_both + s_new
    pilot.full_samples(s1, s_both, s_new)
    ls.stop()
    r, dt = ls.cli("import", "remove", "1", "--yes", "--json", limit=pilot.LIMITS["remove"])
    R["remove"] = {"s": round(dt, 3), "report": json.loads(r.stdout), "stored_before": before,
                   "job1_members": groups["only1"]["rows"] + groups["both"]["rows"],
                   "job2_members": groups["kept"]["rows"], "shared_members": groups["both"]["rows"]}
    ls.start()
    ls.login()
    searchable, stats, _ = pilot.drain(ls, pilot.LIMITS["remove"])
    ck = {"stored_after": stats["stored_torrents"], "searchable_after": stats["searchable_torrents"],
          "expected_after": groups["kept"]["rows"], "reindex_s": round(searchable, 3)}
    ck |= ls.as_user("removal_check", db, snap, 1, job2, limit=pilot.LIMITS["remove"])
    ck["hidden"] = {"job1_only": groups["only1"]["hidden"], "shared": groups["both"]["hidden"],
                    "job2_new": groups["new2"]["hidden"]}
    ck["not_shown_before"] = {"job1_only": tried1 - len(s1), "shared": tried_both - len(s_both),
                              "job2_new": tried_new - len(s_new)}
    ck["job1_sample"], ck["job2_sample"] = len(s1), len(s2)
    ck["job1_sample_found_by_search"] = sum(1 for h in s1 if ls.search("hash:" + h)[1]["hits"])
    ck["job2_sample_found_by_search"] = sum(1 for h in s2 if ls.search("hash:" + h)[1]["hits"])
    R["remove"]["check"] = ck
    ls.stop()
    R["free_gib_at_end"] = round(pilot.free_bytes(work) / GIB)
    R["run_s"] = round(now() - pilot.STARTED, 1)
    return R


def run(argv=None, out=None):
    """The command: the report on success; on a stop, the partial report
    with `stopped`, and the stop raised again. Clean-up runs either way."""
    try:
        pilot.finish(main(argv), pilot.SECRETS, out)
    except BaseException as e:
        pilot.PARTIAL["stopped"] = str(e) if isinstance(e, SystemExit) else type(e).__name__
        pilot.finish(pilot.PARTIAL, pilot.SECRETS, out)
        raise
    finally:
        pilot.cleanup()


if __name__ == "__main__":
    if len(sys.argv) > 2 and sys.argv[1] == "--as-user":
        print(json.dumps(OPS[sys.argv[2]](*sys.argv[3:])))
    else:
        run()
