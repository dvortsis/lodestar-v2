#!/usr/bin/env python3
"""G-import-50M driver: the offline import of three sources into one store
(magnetico source C, then Bitmagnet source A, then Bitmagnet source B; about
46.9M unique torrents), with Lodestar unprivileged and no network. Prints
one JSON object of aggregates on stdout; raw logs stay in WORK/logs and are
never reported.

It is a thin layer over the 10M drivers, imported, not copied:
- `../10m/pilot10m.py` (and through it `../1m/pilot.py` and
  `../smoke/smoke.py`): the setpriv runner, the namespaces and /run checks,
  the bench-key check, the drain, the RSS split and its sampler, the idle
  points, the sizes, the names sample, the calibrated removal sample
  (#1509), the scrub and the clean-up;
- `../10m/diag10m.py`: the cold, warm-up and warm load phases, each on a
  restarted server after a quiet check, sampled from /proc, and the
  decision rule (`classify`).

What this file adds (README "What the driver does"):
- its own preflight, for three sources at once: the magnetico copy is
  checked (rollback journal, no -wal or -journal file, the pilot user can
  read it but write neither it nor its folder, nor list the folder) and
  bound read-only; each Bitmagnet socket is bound read-only, with its own
  password copy;
- three legs, one import job each, in the order given (C, A, B): each leg's
  write, then a server start and its drain, with a stop point before each
  leg (time and the free-space floor) that keeps the legs already done in
  the report;
- the file-list mix read from the store, and the fields the server reports
  unpopulated or unavailable (`/api/v1/search/state`);
- each leg's drain and the restore's sampled for the server's CPU seconds
  and progress, one JSON line per `--interval` in WORK/drain-samples.jsonl;
- shared memory added to the RSS split's total, so the 1 GB line reads anon
  plus shmem (the G-rebuild-10M ruling), with file-backed beside it;
- removal of the last leg's job, whose torrents mostly another job also
  holds: the snapshot and its checks by any other job, not one;
- the restore copy and the backup it came from are deleted, as the pilot
  user, straight after the restore is measured;
- the cold start searches once straight after login, as at 10M, then waits
  for search readiness before its first and second searches, and records
  each cold search's status: a refused one (a 503) is a finding, not the
  run's end.

Run it as root inside new network and mount namespaces (README step 4):

  unshare --net --mount --propagation private \\
    python3 -I pilot50m.py --bin BIN --work W --user lodestar-pilot --until EPOCH \\
      --c-source FILE --a-socket SOCKDIR --a-password-file PWFILE \\
      --b-socket SOCKDIR --b-password-file PWFILE
"""
import argparse
import json
import os
import random
import signal
import sqlite3
import subprocess
import sys
import threading
import time
import urllib.error

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "10m"))
import pilot10m  # noqa: E402  (it puts ../1m and ../smoke on the path)
import diag10m  # noqa: E402
import pilot  # noqa: E402
import smoke  # noqa: E402
sys.path.insert(0, os.path.join(HERE, "..", "rebuild-10m"))
import rebuild10m  # noqa: E402  (its drain's progress sampler)
from pilot import Stop, now  # noqa: E402

# Seconds each step may take (README "Time limits"). The whole run is 40 h
# hard, less 30 min for steps 5 and 6; --until caps every step by what's
# left of it.
LIMITS = {
    "run": 40 * 3600 - 1800,
    "cli": 2700,
    "inspect": 7200,
    "write": 12 * 3600,  # each leg
    "drain": 12 * 3600,  # each leg
    "backup": 7200,
    "restore": 12 * 3600,  # copy, reindex and drain together
    "remove": 4 * 3600,
    "healthz": 900,
}
GIB = 1 << 30
PREFLIGHT_FREE = 380 * GIB  # runner, step 0
MIN_FREE = 75 * GIB
LEGS = ("C", "A", "B")  # runner, step 0: C's complete file lists are kept
KINDS = {"C": "magnetico", "A": "bitmagnet", "B": "bitmagnet"}
SAMPLE_ONLY, SAMPLE_SHARED = 50, 50  # the removal check's search samples
SEEDS = {"only": 7, "shared": 8, "merged": 9}
MERGED_CANDIDATES, MERGED_SAMPLE = 500, 50
WAL_VERSION = 2  # SQLite header bytes 18 and 19: 1 rollback journal, 2 WAL
DRAIN_SAMPLES = "drain-samples.jsonl"  # in WORK: each drain's CPU and progress
FREE_SEEN = []  # (step, free bytes) at each floor check and watch sample
WATCH = []  # the run's DiskWatch, stopped at the end


# ------------------------------------------------------------- configure

def split(sup, ch):
    """pilot10m's split, with the supervisor's and the total's shared
    memory, and the line's figure: anon plus shmem, supervisor and child."""
    out = SPLIT10(sup, ch)
    out["sup_shmem"] = sup["RssShmem"]
    out["total_shmem"] = sup["RssShmem"] + ch["RssShmem"]
    out["line"] = out["total_anon"] + out["total_shmem"]
    return out


SPLIT10 = pilot10m.split


def check_free(path, step, minimum=None):
    """The free-space stop at `step`; records what it found."""
    need = MIN_FREE if minimum is None else minimum
    free = pilot.free_bytes(path)
    FREE_SEEN.append((step, free))
    if free < need:
        raise Stop("STOP: free space under %d GiB before step %s" % (need // GIB, step))
    return free


CHECK_DEADLINE1, CAPPED1 = pilot.check_deadline, pilot.capped


def check_deadline(step):
    """The 1M driver's time check, and a stop once the disk watch has
    tripped. `configure` puts it in `pilot`'s place, so every check in the
    imported drivers (before each phase, each prelude query, a query with
    no answer, the warm-up) reads the trip too."""
    if tripped():
        raise Stop(tripped())
    CHECK_DEADLINE1(step)


def capped(limit):
    """The 1M driver's `capped`, and a stop once the disk watch has tripped:
    no command, read or drain begins after that."""
    if tripped():
        raise Stop(tripped())
    return CAPPED1(limit)


def configure():
    """The 10M driver's settings, then the 50M limits, floor, split and
    stop checks."""
    pilot10m.configure()
    pilot.LIMITS.clear()
    pilot.LIMITS.update(LIMITS)
    pilot.MIN_FREE = pilot10m.MIN_FREE = MIN_FREE
    pilot.check_free = pilot10m.check_free = check_free
    pilot.check_deadline, pilot.capped = check_deadline, capped
    pilot10m.split = split  # SplitSampler and rss_split look it up at call time
    pilot.DEADLINE[0] = pilot.STARTED + LIMITS["run"]


class DiskWatch:
    """Free space under WORK every `every` seconds through the whole run, in
    a thread of root's (`statvfs` on the file system only), so the low point
    between the stop checks is seen too: inside a drain's index merges, or
    with the restore copy beside the backup. Each sample goes into
    FREE_SEEN under the step last checked.

    **It also enforces the floor inside long steps** (runner's review): a
    sample under MIN_FREE (read at each sample) sets `tripped` to the stop
    line and calls `on_trip`, which by default SIGTERMs every process group
    the driver started and every process the pilot user runs, and again at
    each tick until `stop()`: a command launched just as it tripped may not
    have been the pilot user's yet. The step in progress then fails, and
    `run()` reports `tripped` as the stop."""

    def __init__(self, path, every=5.0, free=None, on_trip=None):
        self.path, self.every = path, every
        self.free = free or pilot.free_bytes
        self.on_trip = on_trip or terminate
        self.tripped = None
        self.done = threading.Event()
        self.t = threading.Thread(target=self.run, daemon=True)
        self.t.start()

    def run(self):
        while not self.done.wait(self.every):
            if self.tripped:
                self.on_trip()
                continue
            try:
                f = self.free(self.path)
            except OSError:
                continue
            step = (FREE_SEEN[-1][0] if FREE_SEEN else "start").replace("during ", "")
            FREE_SEEN.append(("during " + step, f))
            if f < MIN_FREE:
                self.tripped = "STOP: free space under %d GiB during %s" % (MIN_FREE // GIB, step)
                self.on_trip()

    def stop(self):
        self.done.set()
        self.t.join()


def terminate():
    """SIGTERM to every process group the driver started (each its group's
    leader; one that has exited is skipped, as its pid may be reused) and to every process the pilot user runs: the step in progress
    fails at once. The clean-up's SIGKILL follows as at any stop."""
    for p in pilot.RUNNING:
        if p.returncode is not None:
            continue
        try:
            if os.getpgid(p.pid) == p.pid:
                os.killpg(p.pid, signal.SIGTERM)
        except (ProcessLookupError, PermissionError):
            pass
    if pilot.PILOT_UID[0]:
        for pid in pilot.user_pids(pilot.PILOT_UID[0]):
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass


def tripped():
    """The disk watch's stop line, if it tripped."""
    return next((w.tripped for w in WATCH if w.tripped), None)


def free_low(seen=None):
    """The lowest free space any floor check saw, in whole GiB, and where."""
    seen = FREE_SEEN if seen is None else seen
    if not seen:
        return None
    step, free = min(seen, key=lambda s: s[1])
    return {"gib": round(free / GIB), "step": step}


# ------------------------------------------------- the magnetico copy

def sqlite_header(path):
    """The SQLite header's write and read versions (1 rollback, 2 WAL)."""
    with open(path, "rb") as f:
        head = f.read(100)
    if len(head) < 100 or not head.startswith(b"SQLite format 3\0"):
        raise Stop("STOP: source C isn't an SQLite file")
    return head[18], head[19]


def c_checks(path, lexists=os.path.lexists, header=sqlite_header):
    """Root's checks on the copy (runner, step 0): a regular file, not in
    WAL mode, with no -wal or -journal beside it (a read-only open of a WAL
    file in a folder it can't write fails, and the adapter refuses a
    source that isn't quiescent)."""
    if os.path.islink(path) or not os.path.isfile(path):
        raise Stop("STOP: source C isn't a regular file")
    w, r = header(path)
    if WAL_VERSION in (w, r):
        raise Stop("STOP: source C is in WAL mode")
    for suffix in ("-wal", "-journal"):
        if lexists(path + suffix):
            raise Stop("STOP: source C has a %s file beside it" % suffix)
    return {"write_version": w, "read_version": r}


def op_c_access(path):
    """As the pilot user: what it can do with the copy and its folder. The
    run needs read only (runner, step 0: traverse on the folders, read on
    the file, nothing else)."""
    d = os.path.dirname(path)
    try:
        os.close(os.open(path, os.O_RDONLY | os.O_NOFOLLOW))
        read = True
    except OSError:
        read = False
    try:  # O_APPEND without O_CREAT or O_TRUNC: opening changes nothing
        os.close(os.open(path, os.O_WRONLY | os.O_APPEND | os.O_NOFOLLOW))
        write = True
    except OSError:
        write = False
    try:
        os.listdir(d)
        listed = True
    except OSError:
        listed = False
    return {"read": read, "write": write, "dir_write": os.access(d, os.W_OK), "dir_list": listed}


def c_access_ok(acc):
    """Stops unless the pilot user can read the copy and do nothing else."""
    if not acc.get("read"):
        raise Stop("STOP: the pilot user can't read source C")
    for k, what in (("write", "write source C"), ("dir_write", "write source C's folder"),
                    ("dir_list", "list source C's folder")):
        if acc.get(k) is not False:
            raise Stop("STOP: the pilot user can %s" % what)
    return acc


# ------------------------------------------------------------- preflight

def user_run(uid, gid, *cmd):
    return subprocess.run(pilot.setpriv(uid, gid) + list(cmd), capture_output=True, text=True,
                          env={"PATH": "/usr/bin:/bin"}, **pilot.QUIET)


def preflight(a):
    """The 1M preflight's checks and layout (`pilot.preflight`), for the
    three sources. Returns (uid, gid, work, run, {leg: source flags},
    C's checks)."""
    if os.geteuid() != 0:
        raise Stop("STOP: the driver runs as root (it drops privileges for lodestar)")
    pilot.isolated()
    uid, gid = pilot.user_ids(a.user)
    pilot.PILOT_UID[0] = uid
    pilot.hide_run()
    work = os.path.abspath(a.work)
    os.mkdir(work, 0o755)  # new: an existing folder is a stop
    for d in ("logs", "tmp"):
        os.mkdir(os.path.join(work, d), 0o700)
    run = os.path.join(work, "run")
    os.mkdir(run, 0o700)
    for f in pilot.bench_files():
        if user_run(uid, gid, "head", "-c", "0", f).returncode == 0:
            raise Stop("STOP: the pilot user can read a file under /etc/lodestar-bench")
    for what, cmd in (("the binary", [os.path.abspath(a.bin), "--version"]),
                      ("the driver", [sys.executable, "-I", os.path.abspath(__file__),
                                      "--as-user", "ping"])):
        if user_run(uid, gid, *cmd).returncode:
            raise Stop("STOP: the pilot user can't run %s" % what)
    for sock in pilot.RUN_SOCKETS:
        if user_run(uid, gid, "test", "-e", sock).returncode == 0:
            raise Stop("STOP: the pilot user can still see a host socket under /run")
    srcs, c = {}, None
    if "C" in a.legs:
        cpath = os.path.abspath(a.c_source)
        c = c_checks(cpath)
        r = user_run(uid, gid, sys.executable, "-I", os.path.abspath(__file__), "--as-user",
                     "c_access", cpath)
        if r.returncode:
            raise Stop("STOP: the pilot user's check of source C failed")
        c["access"] = c_access_ok(json.loads(r.stdout))
        d = os.path.join(run, "src-c")
        pilot.bind_ro(os.path.dirname(cpath), d)
        srcs["C"] = ["--source", "magnetico", "--path", os.path.join(d, os.path.basename(cpath))]
    for leg in ("A", "B"):
        if leg not in a.legs:
            continue
        low = leg.lower()
        sock = os.path.join(run, "pgsock-%s" % low)
        pilot.bind_ro(getattr(a, "%s_socket" % low), sock)
        pw = os.path.join(run, "%s_reader_pw" % low)
        with open(getattr(a, "%s_password_file" % low), "rb") as f, pilot.root_file(pw, f.read()):
            pass
        os.lchown(pw, uid, gid)
        pilot.CLEANUP.append(pw)
        srcs[leg] = ["--source", "bitmagnet", "--host", sock, "--password-file", pw,
                     "--allow-plaintext-loopback"]
    os.lchown(run, uid, gid)  # handed over last, with nothing of root's to follow
    return uid, gid, work, run, srcs, c


def forget(src):
    """A Bitmagnet leg's password copy goes as soon as its leg is written."""
    if "--password-file" not in src:
        return
    p = src[src.index("--password-file") + 1]
    try:
        os.unlink(p)
    except FileNotFoundError:
        pass
    if p in pilot.CLEANUP:
        pilot.CLEANUP.remove(p)


# --------------------------------------------- reads, run as the pilot user

BUCKETS = ((0, 0), (1, 1), (2, 9), (10, 99), (100, 999), (1000, None))


def op_file_mix(db):
    """The file-list mix from the store: torrents by file count (rows marked
    FILES_PARTIAL apart), with a stored file blob or not, and file-count
    percentiles over every torrent and over those with more than one file."""
    c = pilot.ro(db)
    rows = c.execute(
        "SELECT t.file_count, t.flags & ? != 0, f.torrent_id IS NOT NULL, count(*)"
        " FROM torrents t LEFT JOIN torrent_files f ON f.torrent_id = t.id GROUP BY 1, 2, 3",
        (pilot10m.FILES_PARTIAL,)).fetchall()
    c.close()
    return mix_summary(rows)


def pctl(hist, p):
    """The p-th percentile (nearest rank) of a {value: count} histogram."""
    n = sum(hist.values())
    if not n:
        return None
    rank, seen = max(1, -(-n * p // 100)), 0
    for v in sorted(hist):
        seen += hist[v]
        if seen >= rank:
            return v
    return None


def mix_summary(rows):
    """`op_file_mix`'s figures from (file_count, partial, has_blob, n) rows."""
    out = {"torrents": 0, "files": 0, "partial": 0, "with_blob": 0,
           "buckets": {}, "partial_buckets": {}}
    hist, multi = {}, {}
    for fc, part, blob, n in rows:
        out["torrents"] += n
        out["files"] += fc * n
        out["with_blob"] += n if blob else 0
        out["partial"] += n if part else 0
        hist[fc] = hist.get(fc, 0) + n
        if fc > 1:
            multi[fc] = multi.get(fc, 0) + n
        for lo, hi in BUCKETS:
            if fc >= lo and (hi is None or fc <= hi):
                key = "%d+" % lo if hi is None else ("%d" % lo if lo == hi else "%d-%d" % (lo, hi))
                b = out["partial_buckets" if part else "buckets"]
                b[key] = b.get(key, 0) + n
                break
    t = out["torrents"]
    out["files_per_torrent_mean"] = round(out["files"] / t, 2) if t else None
    out["files_p50"], out["files_p95"] = pctl(hist, 50), pctl(hist, 95)
    out["multi_file"] = sum(multi.values())
    out["multi_file_p50"], out["multi_file_p95"] = pctl(multi, 50), pctl(multi, 95)
    out["partial_pct"] = round(out["partial"] / t * 100, 2) if t else None
    return out


GROUPS = ("only", "shared")


def op_snapshot(db, snap, job):
    """Before the removal: the removed job's own hashes (no other job holds
    them) and its shared ones, each in a table of a new SQLite file in the
    pilot user's folder (refusing an existing one), with how many of each a
    rule hides; and every other job's membership count."""
    if os.path.lexists(snap):
        raise SystemExit("the snapshot file exists")
    fd = os.open(snap, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    os.close(fd)
    c = sqlite3.connect("file:%s" % snap, uri=True)
    c.execute("PRAGMA journal_mode = OFF")
    c.execute("PRAGMA synchronous = OFF")
    c.execute("ATTACH ? AS s", ("file:%s?mode=ro" % db,))
    j = int(job)
    q = ("SELECT t.info_hash FROM s.import_membership m JOIN s.torrents t ON t.id = m.torrent_id"
         " WHERE m.job = ? AND %s EXISTS (SELECT 1 FROM s.import_membership o"
         " WHERE o.torrent_id = m.torrent_id AND o.job != ?)")
    out = {}
    c.execute("BEGIN")  # one read of the store for every group
    for g, neg in (("only", "NOT"), ("shared", "")):
        c.execute("CREATE TABLE %s (id INTEGER PRIMARY KEY, h BLOB NOT NULL)" % g)
        c.execute("INSERT INTO %s (h) %s" % (g, q % neg), (j, j))
        n = c.execute("SELECT count(*) FROM %s" % g).fetchone()[0]
        hidden = c.execute("SELECT count(*) FROM %s g JOIN s.torrents t ON t.info_hash = g.h"
                           " WHERE t.flags & ?" % g, (pilot.HIDDEN,)).fetchone()[0]
        out[g] = {"rows": n, "hidden": hidden}
    out["other_jobs"] = {str(k): v for k, v in c.execute(
        "SELECT job, count(*) FROM s.import_membership WHERE job != ? GROUP BY job", (j,))}
    out["stored"] = c.execute("SELECT count(*) FROM s.torrents").fetchone()[0]
    c.commit()
    c.close()
    return out


def op_candidates(snap, group, cap, seed):
    """Up to `cap` of a snapshot group's hashes, in a seeded order."""
    if group not in GROUPS:
        raise SystemExit("no such group")
    c = sqlite3.connect("file:%s?mode=ro" % snap, uri=True)
    n = c.execute("SELECT count(*) FROM %s" % group).fetchone()[0]
    ids = random.Random(int(seed)).sample(range(1, n + 1), min(int(cap), n))
    out = [bytes(c.execute("SELECT h FROM %s WHERE id = ?" % group, (i,)).fetchone()[0]).hex()
           for i in ids]
    c.close()
    return out


def op_removal_check(db, snap, job):
    """After the removal, by join, for every row: the job's own records left
    in the store, its shared records missing from it, its membership rows
    left, every other job's membership count and the store's count."""
    c = sqlite3.connect("file:%s?mode=ro" % snap, uri=True)
    c.execute("ATTACH ? AS s", ("file:%s?mode=ro" % db,))
    j = int(job)
    out = {
        "only_left_in_store": c.execute(
            "SELECT count(*) FROM only g JOIN s.torrents t ON t.info_hash = g.h").fetchone()[0],
        "shared_missing_from_store": c.execute(
            "SELECT count(*) FROM shared g WHERE NOT EXISTS"
            " (SELECT 1 FROM s.torrents t WHERE t.info_hash = g.h)").fetchone()[0],
        "membership_rows_left": c.execute(
            "SELECT count(*) FROM s.import_membership WHERE job = ?", (j,)).fetchone()[0],
        "other_jobs": {str(k): v for k, v in c.execute(
            "SELECT job, count(*) FROM s.import_membership WHERE job != ? GROUP BY job", (j,))},
        "stored": c.execute("SELECT count(*) FROM s.torrents").fetchone()[0],
    }
    c.close()
    return out


def op_merged_sample(db, job, cap, seed, created=0):
    """Up to `cap` torrents the second leg's job merged into (its membership
    rows with `created` 0), in a seeded order, each with the plugin ids of
    the sources the store gives it (`torrents.sources`, bit = `sources.id`).
    With `created` 1, the job's own new rows instead: the control, whose
    sources were all known when they were indexed."""
    c = pilot.ro(db)
    plugins = dict(c.execute("SELECT id, plugin FROM sources"))
    mul = 2654435761 + 2 * int(seed)
    rows = c.execute(
        "SELECT t.info_hash, t.sources FROM import_membership m JOIN torrents t"
        " ON t.id = m.torrent_id WHERE m.job = ? AND m.created = ?"
        " ORDER BY (t.id * ?) % 4294967291 LIMIT ?",
        (int(job), int(created), mul, int(cap))).fetchall()
    c.close()
    return [[bytes(h).hex(), sorted(p for i, p in plugins.items() if bits >> i & 1)]
            for h, bits in rows]


def merged_source(ls, sample, want=None):
    """Whether search sees the source a merge added (README, "Merged rows'
    sources"): for up to `want` merged rows a `hash:` search shows, a
    `hash:<h> source:<plugin>` search for each source the store gives the
    row. Counts only."""
    want = MERGED_SAMPLE if want is None else want
    out = {"candidates": len(sample), "shown": 0, "by_source": {}, "errors": 0}
    for h, plugins in sample:
        if out["shown"] == want:
            break
        pilot.check_deadline("merged source")  # errors here are only counted
        try:
            if not ls.search("hash:" + h)[1]["hits"]:
                continue
        except Exception:
            out["errors"] += 1
            continue
        out["shown"] += 1
        for p in plugins:
            b = out["by_source"].setdefault(p, {"rows": 0, "found": 0})
            b["rows"] += 1
            try:
                if ls.search("hash:%s source:%s" % (h, p))[1]["hits"]:
                    b["found"] += 1
            except Exception:
                out["errors"] += 1
    return out


def op_reindex_log(db):
    """`reindex_log`'s pages and entries (X-reindex-log-prune): what the
    prune left, on a line of its own in the bytes-per-torrent split."""
    c = pilot.ro(db)
    size = c.execute("SELECT coalesce(sum(pgsize), 0) FROM dbstat WHERE name = 'reindex_log'"
                     ).fetchone()[0]
    rows = c.execute("SELECT count(*) FROM reindex_log").fetchone()[0]
    c.close()
    return {"bytes": size, "entries": rows}


def op_rmtree(path):
    """Deletes a folder the pilot user made (the restore copy, a backup),
    never following a link. Returns the bytes freed."""
    freed = 0
    for root, dirs, files in os.walk(path, topdown=False, followlinks=False):
        for f in files:
            p = os.path.join(root, f)
            freed += os.lstat(p).st_size
            os.unlink(p)
        for d in dirs:
            p = os.path.join(root, d)
            if os.path.islink(p):
                os.unlink(p)
            else:
                os.rmdir(p)
    os.rmdir(path)
    return freed


OPS = dict(pilot10m.OPS, c_access=op_c_access, file_mix=op_file_mix, snapshot=op_snapshot,
           merged_sample=op_merged_sample, reindex_log=op_reindex_log,
           candidates=op_candidates, removal_check=op_removal_check, rmtree=op_rmtree)


class Pilot50(diag10m.DiagPilot):
    """The 10M driver's Pilot, with `--as-user` reads run through this file,
    and no server started once the run must end (`DiagPilot`)."""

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

def fields(state):
    """What the approval names (build-plan §0.6): the fields
    `/api/v1/search/state` reports unpopulated (with their state and
    progress) or unavailable. Field names and numbers only."""
    unpop = []
    for f in state.get("unpopulated") or []:
        unpop.append({k: f.get(k) for k in ("field", "state", "done", "upto")})
    return {"unpopulated": unpop, "unavailable": list(state.get("unavailable") or []),
            "rebuild": state.get("rebuild") is not None,
            "catching_up": state.get("catching_up") is not None}


def totals(legs):
    """The run's import across its legs: read, new and merged, write and
    drain time, and end to end, the sum of each leg's write and drain (the
    server is stopped between legs; the gaps aren't counted)."""
    t = {"read": 0, "new": 0, "merged": 0, "write_s": 0.0, "drain_s": 0.0}
    for leg in legs.values():
        c = leg["counters"]
        t["read"] += c["read"]
        t["new"] += c["new"]
        t["merged"] += c["merged"]
        t["write_s"] += leg["write_s"]
        t["drain_s"] += leg["drain"]["searchable_s"]
    t["write_s"], t["drain_s"] = round(t["write_s"], 3), round(t["drain_s"], 3)
    t["end_to_end_s"] = round(t["write_s"] + t["drain_s"], 3)
    t["end_to_end_per_s"] = round(t["read"] / t["end_to_end_s"], 1) if t["end_to_end_s"] else None
    # Merges are reads the store barely writes: stored (new) rows a second
    # is the figure the sheet holds against the line (README, decisions).
    t["new_end_to_end_per_s"] = round(t["new"] / t["end_to_end_s"], 1) \
        if t["end_to_end_s"] else None
    return t


def leg_summary(out, status, write_s, drain):
    """One leg's block: the import's own report and its job's counters, with
    its rates. `drain` is the drain block (searchable_s, stored and new
    rows indexed)."""
    c = status["counters"]
    s = {"job": out["job"], "ended": out["ended"], "refusal": out.get("refusal"),
         "this_run": out["this_run"], "findings": out["findings"], "counters": c,
         "phase": status["phase"], "control": status["control"],
         "write_s": round(write_s, 3), "drain": drain}
    s["write_per_s"] = round(c["read"] / write_s, 1) if write_s else None
    e2e = write_s + drain["searchable_s"]
    s["end_to_end_s"] = round(e2e, 3)
    s["end_to_end_per_s"] = round(c["read"] / e2e, 1) if e2e else None
    s["new_end_to_end_per_s"] = round(c["new"] / e2e, 1) if e2e else None
    s["drain_per_s"] = round(drain["indexed"] / drain["searchable_s"], 1) \
        if drain["searchable_s"] else None
    return s


# --------------------------------------------------------------- cold start

COLD_QUERY = "file:(ext:flac size:>50MB)"  # 10M's first cold file search
READY_POLL_S = 0.25
READY_REQ_S = 60  # one readiness poll's request timeout, cut to the wait's time left
READY_REQ_MIN_S = 0.1  # urllib reads a timeout of 0 as "don't block"
ERROR_CODE_MAX = 40


def check_server(ls):
    """A stop, not a finding, when the server is gone: the disk watch
    tripped (its stop is the cause), or the server's process exited."""
    if tripped():
        raise Stop(tripped())
    proc = getattr(ls, "proc", None)
    if proc is not None and proc.poll() is not None:
        raise Stop("STOP: the server exited in the cold step (log %02d)" % getattr(ls, "n", 0))


def ready_wait(ls, limit):
    """After the immediate search: `/api/v1/stats` polled until the
    server reads search-ready the way the drain reads searchable (the
    start-up count has landed, searchable equals stored, index lag 0), for
    at most `limit` seconds, each poll's request timed out at
    min(`READY_REQ_S`, the wait's time left) so one hung poll can't
    overrun it. Returns (ready, seconds waited, polls that failed). A
    server not ready in time is recorded, not a stop, and the searches go
    ahead; a server that has gone is a stop (`check_server`)."""
    t = now()
    failed = 0
    while True:
        check_server(ls)
        left = limit - (now() - t)
        try:
            s = json.load(ls.req("/api/v1/stats",
                                 timeout=max(READY_REQ_MIN_S, min(READY_REQ_S, left))))
            if not isinstance(s, dict):
                raise ValueError("stats isn't an object")
            stored = s.get("stored_torrents")
            if stored is not None and stored == s.get("searchable_torrents") \
                    and s.get("index_lag_s") == 0:
                return True, now() - t, failed
        except (OSError, ValueError):  # urllib's errors are OSErrors
            failed += 1
        if now() - t >= limit:
            return False, now() - t, failed
        time.sleep(READY_POLL_S)


def error_code(e):
    """The API's error code from an HTTP error's body (`error.code`, a
    snake_case label such as `search_timeout`), "other" for any other
    body, so no message or query reaches the report."""
    try:
        code = json.loads(e.read())["error"]["code"]
    except Exception:
        return "other"
    ok = isinstance(code, str) and 0 < len(code) <= ERROR_CODE_MAX and code[0].isalpha() \
        and all(ch.islower() or ch.isdigit() or ch == "_" for ch in code) and code.isascii()
    return code if ok else "other"


def cold_search(ls, q):
    """One search, timed from the request to its answer: (status, ms, the
    error label or None, the body or None). A refusal (a 503, any HTTP
    error), a 200 whose body isn't a JSON object (`other`), or no answer
    from a server still running, is recorded, not a stop. A server that
    has gone is a stop, checked before the search and on no answer, and so
    is a 401 or 403."""
    check_server(ls)
    t = now()
    try:
        _, body = ls.search(q)
    except urllib.error.HTTPError as e:
        ms = round((now() - t) * 1000, 1)
        diag10m.check_login(e, "cold step")
        return e.code, ms, error_code(e), None
    except OSError:  # no answer: refused, reset or the client's timeout
        ms = round((now() - t) * 1000, 1)
        check_server(ls)  # a server that has gone is a stop, not a finding
        return None, ms, "no_answer", None
    except ValueError:  # a 200 whose body isn't JSON
        return 200, round((now() - t) * 1000, 1), "other", None
    ms = round((now() - t) * 1000, 1)
    if not isinstance(body, dict):
        return 200, ms, "other", None
    return 200, ms, None, body


def cold_start(ls):
    """Step 7 (README): the server started on a dropped page cache, timed
    to `/healthz`; one search straight after login, as at 10M (while the
    start-up count runs: the figure comparable with 10M's
    `first_file_search_ms`); the wait for search readiness (`ready_wait`,
    cut so the start and the wait together stay within the `/healthz`
    limit, and to the run's time left); then the first file search and
    the same search again, each with its status and time. A 503 anywhere
    here is a finding of the run, not its end."""
    st = ls.start()
    t = now()
    ls.login()
    c = {"start_s": round(st, 3)}
    code, ms, err, _ = cold_search(ls, COLD_QUERY)
    c |= {"immediate_code": code, "immediate_ms": ms, "immediate_error": err}
    limit = pilot.capped(max(0.0, pilot.LIMITS["healthz"] - st - (now() - t)))
    ready, waited, failed = ready_wait(ls, limit)
    c |= {"ready": ready, "ready_wait_s": round(waited, 3), "ready_polls_failed": failed}
    code, ms, err, body = cold_search(ls, COLD_QUERY)
    c |= {"first_file_search_code": code, "first_file_search_ms": ms,
          "first_file_search_error": err,
          "first_file_search_hits": len(body.get("hits", [])) if body is not None
          and isinstance(body.get("hits", []), list) else None}
    code, ms, err, _ = cold_search(ls, COLD_QUERY)
    c |= {"second_same_code": code, "second_same_ms": ms, "second_same_error": err}
    return c


# ---------------------------------------------------------------------- run

def args(argv=None):
    ap = argparse.ArgumentParser()
    for a in ("--bin", "--work", "--user"):
        ap.add_argument(a, required=True)
    ap.add_argument("--until", type=int, required=True,
                    help="the whole run's end, seconds since the epoch (README step 1)")
    ap.add_argument("--c-source", help="source C, the magnetico database file")
    for leg in ("a", "b"):
        ap.add_argument("--%s-socket" % leg, help="source %s's socket folder" % leg.upper())
        ap.add_argument("--%s-password-file" % leg, help="source %s's reader password" % leg.upper())
    ap.add_argument("--legs", default=",".join(LEGS),
                    help="the legs in order (the run's are C,A,B; a rehearsal may use fewer)")
    ap.add_argument("--load-secs", type=int, default=20)
    ap.add_argument("--idle-at", default=",".join(map(str, pilot10m.IDLE_AT)))
    ap.add_argument("--names-sample", type=int, default=pilot10m.NAMES_SAMPLE)
    ap.add_argument("--interval", type=float, default=diag10m.INTERVAL)
    ap.add_argument("--preflight-free-gib", type=int, default=PREFLIGHT_FREE // GIB)
    ap.add_argument("--min-free-gib", type=int, default=MIN_FREE // GIB)
    a = ap.parse_args(argv)
    a.legs = tuple(x.strip().upper() for x in a.legs.split(",") if x.strip())
    if not a.legs or len(set(a.legs)) != len(a.legs) or not set(a.legs) <= set(KINDS):
        ap.error("--legs takes C, A and B, each once")
    if "C" in a.legs and not a.c_source:
        ap.error("leg C needs --c-source")
    for leg in ("A", "B"):
        low = leg.lower()
        if leg in a.legs and not (getattr(a, "%s_socket" % low) and
                                  getattr(a, "%s_password_file" % low)):
            ap.error("leg %s needs --%s-socket and --%s-password-file" % (leg, low, low))
    try:
        a.idle_at = tuple(sorted(int(x) for x in a.idle_at.split(",")))
    except ValueError:
        ap.error("--idle-at takes whole seconds, comma-separated")
    if not a.idle_at or a.idle_at[0] < pilot.POST_DRAIN_S:
        ap.error("--idle-at must start at or after %d s" % pilot.POST_DRAIN_S)
    if a.interval < 1.0:
        ap.error("--interval is 1 s or more")
    return a


def tree_cpu_s(pid, proc="/proc"):
    """CPU seconds (user and system) of `pid` and every process under it,
    from /proc: `serve` is a supervisor with the server as its child. Reads
    one `stat` per process, nothing else."""
    kids = {}
    for d in os.listdir(proc):
        if d.isdigit():
            try:
                with open(os.path.join(proc, d, "stat")) as f:
                    ppid = int(f.read().rsplit(")", 1)[1].split()[1])
            except (OSError, ValueError, IndexError):
                continue
            kids.setdefault(ppid, []).append(int(d))
    ticks, todo = 0, [pid]
    while todo:
        p = todo.pop()
        try:
            s = diag10m.pid_stat(p, proc)
        except (OSError, ValueError, IndexError):
            if p == pid:
                raise  # the server is gone: no figure, not a zero
            continue
        ticks += s["utime"] + s["stime"]
        todo += kids.get(p, [])
    return ticks / diag10m.CLK_TCK


class DrainSampler(rebuild10m.Progress):
    """A drain's CPU and progress every `every` s, one JSON line each,
    appended to `path` as it is taken, so a stop keeps what was seen:
    `drain` (which), `utc`, `t_s` since the server's launch, `cpu_s` (the
    server's process tree) and, from `/api/v1/stats` (no table is counted),
    `stored`, `searchable`, `lag_s` and `per_s`. A part that can't be read
    is null or left out, and counted in `errors`."""

    def __init__(self, ls, name, path, every, proc="/proc"):
        super().__init__(ls, [], ls.launched, every)
        self.drain_name, self.path, self.proc, self.samples = name, path, proc, 0

    def sample(self):
        row = {"drain": self.drain_name, "cpu_s": None}
        try:
            super().sample()
            row.update(self.series[-1])
            del self.series[:-1]  # only the last is needed, for the rate
        except Exception:
            self.errors += 1
        # CPU and the time are read together, after the stats answer: a slow
        # one would otherwise set them up to PROGRESS_TIMEOUT apart.
        try:
            row["cpu_s"] = round(tree_cpu_s(self.ls.proc.pid, self.proc), 2)
        except (OSError, ValueError, IndexError, AttributeError):
            self.errors += 1
        row["t_s"] = round(now() - self.t0, 1)
        row["utc"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        with open(self.path, "a") as f:
            f.write(json.dumps(row, sort_keys=True) + "\n")
        self.samples += 1


def sampled_drain(ls, name, work, every, run_drain):
    """`run_drain()` with a DrainSampler beside it, and one sample more at
    its end, a stop included. Returns what it returned, and the samples'
    summary for the report."""
    s = DrainSampler(ls, name, os.path.join(work, DRAIN_SAMPLES), every)
    s.start()
    try:
        out = run_drain()
    finally:
        s.stop()
        try:
            s.sample()
        except Exception:  # not a Stop: a signal mid-request still stops the run
            s.errors += 1
    return out, {"file": DRAIN_SAMPLES, "samples": s.samples, "errors": s.errors}


def run_leg(ls, name, src, work, last, prev_stored, interval=diag10m.INTERVAL):
    """One leg: the import with the server stopped, then a start and the
    drain, with the RSS split sampled to 40 s past searchable. The server is
    left running after the last leg (the idle points follow) and stopped
    after the others. `prev_stored` is the store's count before the leg, so
    the drain's rate counts only the rows this leg added. Returns the leg's
    block and when it became searchable."""
    pilot.check_deadline("write %s" % name)
    check_free(work, "write %s" % name)
    r, write_s = ls.cli("import", "start", *src, "--json", limit=pilot.LIMITS["write"])
    out = json.loads(r.stdout)
    forget(src)
    if out["ended"] != "done":
        raise Stop("STOP: leg %s ended %r (label %s)" % (name, out["ended"], out.get("refusal")))
    st, _ = ls.cli("import", "status", str(out["job"]), "--json")
    status = pilot.one(json.loads(st.stdout))
    pilot.check_deadline("drain %s" % name)
    check_free(work, "drain %s" % name)
    t0 = ls.start()
    ls.login()
    sampler = pilot10m.SplitSampler(ls)
    done = []  # when it was searchable: before the sampler's last sample
    def run_drain():
        out = pilot.drain(ls, pilot.LIMITS["drain"], sampler)
        done.append(now())
        return out
    (searchable, stats, peak), series = sampled_drain(ls, name, work, interval, run_drain)
    t_searchable = done[0]
    drain = {"server_start_s": round(t0, 3), "searchable_s": round(searchable, 3),
             "stored": stats["stored_torrents"], "searchable": stats["searchable_torrents"],
             "indexed": stats["stored_torrents"] - prev_stored, "rss": peak,
             "samples": series}
    time.sleep(max(0, pilot.POST_DRAIN_S - (now() - t_searchable)))
    drain["rss_to_40s_after"] = sampler.stop()
    check_free(work, "after drain %s" % name)
    leg = leg_summary(out, status, write_s, drain)
    leg["source"] = KINDS[name]
    if not last:
        ls.stop()
    return leg, t_searchable


def own_commit(run=subprocess.run):
    """The commit of the checkout this driver runs from (step 3's worktree
    of main), so the report names the code it measured; None if unknown."""
    try:
        r = run(["git", "-C", HERE, "rev-parse", "HEAD"], capture_output=True, text=True,
                timeout=30, stdin=subprocess.DEVNULL)
    except (OSError, subprocess.TimeoutExpired):
        return None
    out = r.stdout.strip()
    return out if r.returncode == 0 and len(out) == 40 else None


def run_legs(ls, legs, srcs, work, R, interval=diag10m.INTERVAL):
    """Every leg in order into R["legs"], each added to R["legs_done"] once
    it has drained, so a stop in a later leg leaves the finished ones in the
    partial report. Returns when the last became searchable."""
    R["legs"] = {}
    t_searchable, stored = None, 0
    for i, leg in enumerate(legs):
        last = i == len(legs) - 1
        R["legs"][leg], t_searchable = run_leg(ls, leg, srcs[leg], work, last, stored, interval)
        stored = R["legs"][leg]["drain"]["stored"]
        R["legs"][leg]["free_gib_after"] = round(pilot.free_bytes(work) / GIB)
        R["legs_done"].append(leg)
    R["import"] = totals(R["legs"])
    return t_searchable


def main(argv=None):
    global MIN_FREE
    a = args(argv)
    configure()
    MIN_FREE = pilot.MIN_FREE = pilot10m.MIN_FREE = a.min_free_gib * GIB
    pilot.DEADLINE[0] = pilot.deadline_from(a.until, time.time(), now(), pilot.DEADLINE[0])
    pilot.check_deadline("preflight")

    R = pilot.PARTIAL
    R["kind"] = "three sources"
    R["legs_planned"] = list(a.legs)
    R["legs_done"] = []
    if os.geteuid() == 0:  # the preflight stops otherwise, with its own message
        check_free(os.path.dirname(os.path.abspath(a.work)), "preflight",
                   a.preflight_free_gib * GIB)
    uid, gid, work, run, srcs, c = preflight(a)
    WATCH.append(DiskWatch(work))
    logs = os.path.join(work, "logs")
    data = os.path.join(run, "data")
    db = os.path.join(data, "lodestar.db")
    ls = Pilot50(a.bin, data, logs, uid, gid, run)
    R["source_c"] = c

    # init: start once, set up, stop. Default config, no rules.
    t_empty = ls.start()
    ls.login()
    time.sleep(5)
    rss_empty = pilot10m.rss_split(ls)
    ls.stop()

    # inspect each source first: proves the user reaches all three
    R["inspect"] = {}
    for leg in a.legs:
        r, dt = ls.cli("import", "inspect", *srcs[leg], "--json", check=False,
                       limit=pilot.LIMITS["inspect"])
        i = {"s": round(dt, 3), "exit": r.returncode, "label": pilot.refusal_label(r.stderr)}
        R["inspect"][leg] = i
        if r.returncode != 0:
            raise Stop("STOP: inspect refused source %s (label %s)" % (leg, i["label"]))
        i |= pilot.inspect_summary(json.loads(r.stdout))

    R["commit"] = own_commit()
    R |= {"machine": pilot.machine(), "limits_s": LIMITS, "cold_start_empty_s": round(t_empty, 3),
          "rss_empty_idle": rss_empty, "free_gib_at_start": round(pilot.free_bytes(work) / GIB),
          "floors_gib": {"preflight": a.preflight_free_gib, "stop": a.min_free_gib},
          "interval_s": a.interval,
          "seeds": {"names": pilot10m.NAMES_SEED, "names_sample": a.names_sample,
                    "queries": pilot10m.QUERY_SEED, "search_samples": SEEDS}}
    empty = ls.as_user("sizes", data)
    R["empty"] = dict(empty["data"], store=empty["store"], counts=empty["counts"])

    # backup0
    pilot.check_deadline("backup0")
    check_free(work, "backup0")
    b0 = os.path.join(run, "backup0")
    _, dt = ls.cli("backup", "--to", b0, limit=pilot.LIMITS["backup"])
    R["backup_pre"] = {"s": round(dt, 3), "bytes": ls.as_user("du", b0)}

    # the legs, each a job of its own; a stop keeps the legs done
    t_searchable = run_legs(ls, a.legs, srcs, work, R, a.interval)

    # idle: nothing runs but the server until the last point
    R["rss_idle_points"] = pilot10m.idle_points(ls, t_searchable, a.idle_at)
    R["rss_idle"] = R["rss_idle_points"]["%ds" % a.idle_at[-1]]
    R["fields"] = fields(ls.get("/api/v1/search/state"))
    if len(a.legs) > 1:
        job2 = R["legs"][a.legs[1]]["job"]
        R["merged_source"] = merged_source(
            ls, ls.as_user("merged_sample", db, job2, MERGED_CANDIDATES, SEEDS["merged"], 0))
        R["merged_source"]["control_new_rows"] = merged_source(
            ls, ls.as_user("merged_sample", db, job2, MERGED_CANDIDATES, SEEDS["merged"], 1))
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
    R["bytes_per_record"] = pilot10m.bytes_per_record(sizes, store, R["empty"], counts["torrents"])
    R["reindex_log"] = rl = ls.as_user("reindex_log", db)
    R["bytes_per_record"]["reindex_log"] = round(rl["bytes"] / counts["torrents"], 1)
    R["file_list_mix"] = ls.as_user("file_mix", db)
    R["file_list_mix"]["no_info"] = {leg: R["legs"][leg]["findings"].get("no_info", 0)
                                     for leg in R["legs"]}

    # cold start, as at 10M, with a readiness wait; a refused search is recorded
    pilot.check_deadline("cold")
    R["page_cache_dropped"] = smoke.drop_caches()
    R["cold"] = cold_start(ls)
    R["rss_after_cold_start"] = pilot10m.rss_split(ls)

    # the query mix, then the load phases cold, warm-up and warm (diag10m)
    names = ls.as_user("names_sample", db, a.names_sample, pilot10m.NAMES_SEED)
    R["seeds"]["names_read"] = len(names)
    qs = smoke.queries(names, random.Random(pilot10m.QUERY_SEED))
    del names
    pilot.SECRETS.update(pilot.secrets_of(qs))
    diag10m.run_phases(ls, qs, R, a.load_secs, a.interval)
    R["rss_after_load"] = pilot10m.rss_split(ls)
    ls.stop()

    # backup1 + restore to searchable, then both deleted as the user
    pilot.check_deadline("backup1")
    check_free(work, "backup1")
    b1 = os.path.join(run, "backup1")
    _, dt = ls.cli("backup", "--to", b1, limit=pilot.LIMITS["backup"])
    R["backup_post"] = {"s": round(dt, 3), "bytes": ls.as_user("du", b1)}
    rdata = os.path.join(run, "restore")
    os.mkdir(os.path.join(logs, "restore"), 0o700)
    rl = Pilot50(a.bin, rdata, os.path.join(logs, "restore"), uid, gid, run)
    check_free(work, "restore")
    t = now()
    left = lambda: max(1, t + pilot.LIMITS["restore"] - now())  # noqa: E731
    copy_s = ls.as_user("copy", ls.as_user("backup_dir", b1), rdata, limit=left())
    rl.cli("reindex", limit=left())
    st = rl.start()
    rl.login()
    rs = pilot10m.SplitSampler(rl)
    done = []
    def restore_drain():
        out = pilot.drain(rl, left(), rs)
        done.append(now())
        return out
    (searchable, rstats, _), series = sampled_drain(rl, "restore", work, a.interval,
                                                    restore_drain)
    check_free(work, "restore peak")  # data, backup and restore copy all present
    R["restore"] = {"copy_s": round(copy_s, 3), "start_s": round(st, 3),
                    "total_to_searchable_s": round(done[0] - t, 3),
                    "searchable": rstats["searchable_torrents"], "stored": rstats["stored_torrents"],
                    "rss": rs.stop(), "samples": series}
    rl.stop()
    R["restore"]["deleted_bytes"] = ls.as_user("rmtree", rdata) + ls.as_user("rmtree", b1)

    # remove the last leg's job: its own rows go, the ones another job holds stay
    pilot.check_deadline("remove")
    check_free(work, "remove")
    job = R["legs"][a.legs[-1]]["job"]
    snap = os.path.join(run, "removal-snapshot.sqlite3")  # the user's; root never opens it
    groups = ls.as_user("snapshot", db, snap, job, limit=pilot.LIMITS["remove"])
    ls.start()
    ls.login()
    pilot.check_deadline("removal samples")
    s_only, tried_only = pilot.shown_sample(
        ls, ls.as_user("candidates", snap, "only", pilot10m.CANDIDATES, SEEDS["only"]),
        SAMPLE_ONLY, SEEDS["only"])
    s_sh, tried_sh = pilot.shown_sample(
        ls, ls.as_user("candidates", snap, "shared", pilot10m.CANDIDATES, SEEDS["shared"]),
        SAMPLE_SHARED, SEEDS["shared"])
    if (len(s_only), len(s_sh)) != (SAMPLE_ONLY, SAMPLE_SHARED):
        raise Stop("STOP: search showed too few rows for the removal check's sample "
                   "(%d of %d, %d of %d)" % (len(s_only), SAMPLE_ONLY, len(s_sh), SAMPLE_SHARED))
    ls.stop()
    r, dt = ls.cli("import", "remove", str(job), "--yes", "--json", limit=pilot.LIMITS["remove"])
    R["remove"] = {"job": job, "s": round(dt, 3), "report": json.loads(r.stdout),
                   "stored_before": groups["stored"], "only": groups["only"]["rows"],
                   "shared": groups["shared"]["rows"]}
    ls.start()
    ls.login()
    searchable, stats, _ = pilot.drain(ls, pilot.LIMITS["remove"])
    ck = {"stored_after": stats["stored_torrents"], "searchable_after": stats["searchable_torrents"],
          "expected_after": groups["stored"] - groups["only"]["rows"],
          "reindex_s": round(searchable, 3)}
    after = ls.as_user("removal_check", db, snap, job, limit=pilot.LIMITS["remove"])
    ck |= {k: v for k, v in after.items() if k not in ("other_jobs", "stored")}
    ck["store_count_after"] = after["stored"]
    ck["other_jobs_before"], ck["other_jobs_after"] = groups["other_jobs"], after["other_jobs"]
    ck["other_jobs_unchanged"] = groups["other_jobs"] == after["other_jobs"]
    ck["hidden"] = {"only": groups["only"]["hidden"], "shared": groups["shared"]["hidden"]}
    ck["not_shown_before"] = {"only": tried_only - len(s_only), "shared": tried_sh - len(s_sh)}
    ck["only_sample"], ck["shared_sample"] = len(s_only), len(s_sh)
    ck["only_sample_found_by_search"] = sum(1 for h in s_only if ls.search("hash:" + h)[1]["hits"])
    ck["shared_sample_found_by_search"] = sum(1 for h in s_sh if ls.search("hash:" + h)[1]["hits"])
    R["remove"]["check"] = ck
    ls.stop()
    R["free_gib_at_end"] = round(pilot.free_bytes(work) / GIB)
    R["free_low"] = free_low()
    R["run_s"] = round(now() - pilot.STARTED, 1)
    return R


BIG = 10 ** 11  # 12 digits and up: only byte counts get this large here


def big(v):
    return isinstance(v, (int, float)) and not isinstance(v, bool) and abs(v) >= BIG


def gib_bigs(obj):
    """The report's hygiene rule (runner, step 0): no 12-digit numbers. Any
    number of 12 digits or more is a byte count (no count, time or rate in
    this report reaches it). Under a key, it moves to `<key>_gib` as GiB to
    two places, so a `_gib` key always holds GiB and a plain key bytes; in a
    list, it becomes the same GiB number (no list here holds byte counts)."""
    if isinstance(obj, dict):
        out = {}
        for k, v in obj.items():
            if big(v) and isinstance(k, str):
                out[k + "_gib"] = round(v / GIB, 2)
            else:
                out[k] = gib_bigs(v)
        return out
    if isinstance(obj, (list, tuple)):
        return [round(v / GIB, 2) if big(v) else gib_bigs(v) for v in obj]
    return obj


def run(argv=None, out=None):
    """The command: the report on success; on a stop, the partial report
    with `stopped` and the legs done, and the stop raised again. Clean-up
    runs either way."""
    try:
        R = main(argv)
        if tripped():  # a run that somehow finished past the floor
            raise Stop(tripped())
        pilot.finish(gib_bigs(R), pilot.SECRETS, out)
    except BaseException as e:
        # The disk watch's stop is the cause; what failed after it is not.
        pilot.PARTIAL["stopped"] = tripped() or (
            str(e) if isinstance(e, SystemExit) else type(e).__name__)
        pilot.PARTIAL["free_low"] = free_low()
        pilot.finish(gib_bigs(pilot.PARTIAL), pilot.SECRETS, out)
        raise
    else:
        diag10m.exit_if_failed(R)
    finally:
        for w in WATCH:
            w.stop()
        pilot.cleanup()


if __name__ == "__main__":
    if len(sys.argv) > 2 and sys.argv[1] == "--as-user":
        print(json.dumps(OPS[sys.argv[2]](*sys.argv[3:])))
    else:
        run()
