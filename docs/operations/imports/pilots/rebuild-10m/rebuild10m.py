#!/usr/bin/env python3
"""G-rebuild-10M driver: a v0.5.1 user's upgrade at 10M on real data. The
released binary (search v5-t1, store migration 12) imports Bitmagnet input
B and drains its index; main's binary then starts on a copy, migrates the
store and rebuilds the search index blue/green while the old index serves.
Prints one JSON object of aggregates on stdout; raw logs stay in WORK/logs
and are never reported.

It is a thin layer over the 10M driver (`../10m/pilot10m.py`, and through it
`../1m/pilot.py` and `../smoke/smoke.py`), imported, not copied. Everything
that keeps the run safe is theirs, unchanged: the preflight (root, the
namespaces, the user check, the bench key's per-file check, the tmpfs over
/run, the socket's read-only bind, WORK's layout), the setpriv runner, the
drain, the RSS split, the scrub and the clean-up. `../10m/diag10m.py` gives
the /proc CPU figures. See `../1m/pilot.py`'s docstring for who touches
what.

What this file adds (README "What the driver does"):
- the reader's password rotated for the v0.5.1 import, and put back:
  v0.5.1 takes the password only inside a URL on its command line, so the
  standing password never goes there (`Reader`);
- a recursive copy of a data folder, as the pilot user, links refused;
- the rebuild's monitor (`/api/status`), a duty-cycled query load, a probe
  that measures the swap's gaps, and disk sampling;
- the two interrupted legs (SIGINT, then SIGKILL), with the catch-up import
  while the rebuild is stopped;
- a filter-rule change mid-rebuild, reverted after the swap;
- the comparison with a fresh index of the same store.

Run it as root inside new network and mount namespaces (README step 4):

  unshare --net --mount --propagation private \\
    python3 -I rebuild10m.py --old-bin OLD --new-bin NEW --work W --user lodestar-pilot \\
      --until EPOCH --pg-socket SOCKDIR --pg-admin docker:bitmagnet-restore
"""
import argparse
import base64
import hashlib
import hmac
import itertools
import json
import os
import pwd
import random
import re
import secrets
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "10m"))
import pilot10m  # noqa: E402  (it puts ../1m and ../smoke on the path)
import diag10m  # noqa: E402
import overlap  # noqa: E402
import pilot  # noqa: E402
import smoke  # noqa: E402
from pilot import Stop, now  # noqa: E402

# Seconds each step may take (README "Time limits"). --until caps them all
# by what's left of the whole run's 9 h.
LIMITS = {
    "run": 8 * 3600 + 1800,  # 8.5 h: 9 h less 30 min (runner, after r2)
    "cli": 2700,
    "write_old": 4 * 3600,
    "drain_old": 2 * 3600,  # r2: v0.5.1's drain reached its end at about 1,800 s (runner)
    "backup": 1800,
    "copy": 1800,
    "migrate": 3600,  # launch to /healthz on the first start: the store migration
    "healthz": 600,
    "rebuild": 4 * 3600,  # first launch on the copy to the swap, both legs included
    "stop": 600,
    "catchup": 1800,
    "drain": 3600,
    "reindex": 3 * 3600,
    "compare": 1800,
    "pg": 120,
}
GIB = 1 << 30
PREFLIGHT_FREE = 200 * GIB
MIN_FREE = 100 * GIB
FLOOR_STEPS = ("write", "drain", "backup", "checkpoint", "copy", "rebuild", "catchup", "fresh")
IDLE_AT = (60, 180, 600)  # seconds after the swap; the last is "idle"
NAMES_SEED = 20261217  # the 10M run's
QUERY_SEED = 20261216
COMPARE_SEED = 20261218
COMPARE_QUERIES = 300
CATCHUP = 100_000
CATCHUP_SAMPLE = 50
DUTY = (20, 20, 60)  # seconds at 1 client, at 4 clients, then quiet
PROBE_EVERY = 0.25
STATUS_EVERY = 0.25
DISK_EVERY = 1.0
DU_EVERY = 15.0
PROGRESS_EVERY = 300.0  # a drain's stored, searchable and lag, into run.json
PROGRESS_TIMEOUT = 10  # seconds for one progress request: a hung server can't stretch a limit
CHECK_EVERY = 30.0  # seconds between reads of the store's live count, once the lag is 0
RECHECK_AFTER = 5.0  # ...or this soon after the last, when searchable has moved since it
PLATEAU_S = 900.0  # lag 0 and searchable unchanged this long, short of the live count: a stop
OLD_VERSION = "v5-t1"
ROLE = "bitmagnet_reader"


def configure():
    """Puts this run's limits and floor on the 1M and 10M modules, whose
    functions read them at call time."""
    pilot10m.LIMITS.clear()
    pilot10m.LIMITS.update(LIMITS)
    pilot10m.configure()
    pilot10m.MIN_FREE = pilot.MIN_FREE = MIN_FREE
    pilot10m.FLOOR_STEPS = FLOOR_STEPS


def floor(work, step):
    if step not in FLOOR_STEPS:
        raise ValueError("not a floor step: %s" % step)
    return pilot10m.check_free(work, step, MIN_FREE)


# ------------------------------------------------- the reader's password

def scram_verifier(password, salt=None, iterations=4096):
    """PostgreSQL's SCRAM-SHA-256 verifier for `password` (RFC 7677), so the
    server is sent a verifier and never the password."""
    salt = salt or os.urandom(16)
    salted = hashlib.pbkdf2_hmac("sha256", password.encode(), salt, iterations)
    client = hmac.new(salted, b"Client Key", "sha256").digest()
    stored = hashlib.sha256(client).digest()
    server = hmac.new(salted, b"Server Key", "sha256").digest()
    b64 = lambda b: base64.b64encode(b).decode()  # noqa: E731
    return "SCRAM-SHA-256$%d:%s$%s:%s" % (iterations, b64(salt), b64(stored), b64(server))


def pg_url(password, socket_dir, db="bitmagnet", user=ROLE):
    """v0.5.1's source URL: the socket's folder as a percent-encoded host,
    which tokio-postgres reads as a Unix socket."""
    q = lambda s: urllib.parse.quote(s, safe="")  # noqa: E731
    return "postgresql://%s:%s@%s/%s" % (q(user), q(password), q(socket_dir), q(db))


ROLE_SQL = os.path.join(HERE, "..", "..", "bitmagnet-restore", "reader-role.sql")
LOGIN = ('PGPASSWORD="$(%s)" psql -X -A -t -q -h %s -U %s -d bitmagnet -c "SELECT 1" '
         '>/dev/null')
REFUSED = "password authentication failed"


class Admin:
    """Where PostgreSQL's admin runs. `docker:NAME`: in that container as
    `postgres` (peer auth on its own socket), through `docker_sock`; the
    secret file and socket are the container's own. `local:DIR`: as the
    `postgres` account on DIR's socket, with DIR/reader_pw as the secret
    file (the sandbox rehearsal's throwaway cluster, smoke's
    `pg_bitmagnet.sh`). Every statement and password goes on stdin."""

    def __init__(self, spec, docker_sock=None):
        kind, _, arg = spec.partition(":")
        if kind == "docker" and arg and docker_sock:
            self.prefix = ["docker", "-H", "unix://" + docker_sock, "exec", "-i", "-u", "postgres",
                           arg]
            self.secret, self.socket, self.env = "/run/secrets/reader_pw", "/var/run/postgresql", None
            self.host = []
        elif kind == "local" and arg:
            pw = pwd.getpwnam("postgres")
            self.prefix = pilot.setpriv(pw.pw_uid, pw.pw_gid)
            self.secret, self.socket = os.path.join(arg, "reader_pw"), arg
            self.env = {"PATH": "/usr/bin:/bin", "READER_PW_FILE": self.secret}
            self.host = ["-h", arg, "-U", "postgres"]
        else:
            raise ValueError("--pg-admin is docker:NAME or local:DIR")

    def psql(self):
        return self.prefix + ["psql", "-X", "-A", "-t", "-q", "-v", "ON_ERROR_STOP=1",
                              "-v", "DBNAME=bitmagnet", "-d", "bitmagnet"] + self.host

    def login(self, from_stdin):
        """A `sh -c` that logs in as the reader with the standing password
        (read from the secret file inside) or, with `from_stdin`, with the
        password on its stdin. Never a password on a command line."""
        src = "head -n 1" if from_stdin else "cat %s" % self.secret
        return self.prefix + ["sh", "-c", LOGIN % (src, self.socket, ROLE)]


class Reader:
    """The reader role's password, rotated for the v0.5.1 import and put
    back after it (runner, step 0). The leg's password comes from the OS's
    random source and stays in memory; the server is sent only its SCRAM
    verifier, on stdin, with statement logging off. The standing password
    is never read here: `restore()` re-runs the restore's own
    `reader-role.sql`, which sets it from the secret file inside, then
    checks both ways (the standing password logs in, the leg's is refused).
    `restore()` is safe to call more than once."""

    def __init__(self, admin, run=subprocess.run, role_sql=ROLE_SQL):
        self.admin, self.run, self.role_sql = admin, run, role_sql
        self.rotated = False
        self.restored = None
        self.pw = None

    def _run(self, argv, text):
        try:
            return self.run(argv, input=text, capture_output=True, text=True,
                            timeout=LIMITS["pg"], env=self.admin.env, start_new_session=True)
        except subprocess.TimeoutExpired:
            raise Stop("STOP: an admin command passed its %d s limit" % LIMITS["pg"])

    def sql(self, text):
        r = self._run(self.admin.psql(), "SET log_statement = 'none';\n"
                      "SET log_min_error_statement = panic;\n" + text)
        if r.returncode != 0:
            raise Stop("STOP: psql as the admin exited %d" % r.returncode)
        return r.stdout.strip()

    def login(self, password=None):
        """"ok", "refused" (a password failure) or "error"."""
        r = self._run(self.admin.login(password is not None), (password or "") + "\n")
        if r.returncode == 0:
            return "ok"
        return "refused" if REFUSED in (r.stderr or "") else "error"

    def rotate(self):
        """Returns the leg's password. Stops, with nothing changed, unless
        the standing password logs in first."""
        if self.login() != "ok":
            raise stop("STOP: the reader's standing password didn't log in; nothing changed")
        self.pw = secrets.token_hex(24)
        pilot.SECRETS.add(self.pw)
        self.rotated = True  # from here on, restore() runs
        self.sql("ALTER ROLE %s PASSWORD '%s';\n" % (ROLE, scram_verifier(self.pw)))
        return self.pw

    def restore(self):
        """Re-runs reader-role.sql, then checks both ways. True when the
        standing password logs in and the leg's is refused (or nothing was
        rotated)."""
        if not self.rotated or self.restored:
            return True
        try:
            with open(self.role_sql) as f:
                r = self._run(self.admin.psql(), f.read())
            ok = r.returncode == 0 and "bitmagnet_reader is ready" in (r.stdout + r.stderr)
            self.restored = ok and self.login() == "ok" and self.login(self.pw) == "refused"
        except (Stop, OSError):
            self.restored = False
        if self.restored:
            self.pw = None
        return self.restored


def hide_docker_socket(src):
    """Binds the Docker socket into a new root-only folder, before the 1M
    preflight hides /run, so the driver (root) can still reach the restore's
    admin and the pilot user can't. Returns the bound path."""
    d = tempfile.mkdtemp(prefix="rebuild10m-", dir="/root")
    os.chmod(d, 0o700)
    dst = os.path.join(d, "docker.sock")
    open(dst, "w").close()
    subprocess.run(["mount", "--bind", src, dst], check=True)
    return dst


# -------------------------------------------- reads, run as the pilot user

def op_copytree(src, dst):
    """A data folder copied into a new folder: folders and regular files
    only; a link or anything else is a stop. Returns seconds and bytes."""
    t, total = now(), 0
    os.mkdir(dst, 0o700)
    for root, dirs, files in os.walk(src):
        rel = os.path.relpath(root, src)
        out = dst if rel == "." else os.path.join(dst, rel)
        for d in dirs:
            p = os.path.join(root, d)
            if os.path.islink(p):
                raise SystemExit("a link in the data folder")
            os.mkdir(os.path.join(out, d), 0o700)
        for fn in files:
            p = os.path.join(root, fn)
            if os.path.islink(p) or not os.path.isfile(p):
                raise SystemExit("not a regular file in the data folder")
            fd = os.open(p, os.O_RDONLY | os.O_NOFOLLOW)
            with os.fdopen(fd, "rb") as i, open(os.path.join(out, fn), "xb") as o:
                while True:
                    b = i.read(1 << 20)
                    if not b:
                        break
                    o.write(b)
                    total += len(b)
    return {"s": round(now() - t, 3), "bytes": total}


def op_parts(data):
    """A data folder's bytes by part: the SQLite file and its WAL, each
    index folder by name (`v5-t1`, `v8-t2.building`, …), the snapshots and
    the rest. Names of index folders are versions, not data."""
    du = smoke.du
    db = os.path.join(data, "lodestar.db")
    size = lambda p: os.lstat(p).st_size if os.path.exists(p) else 0  # noqa: E731
    out = {"db": size(db), "wal": size(db + "-wal"), "total": du(data), "index": {}}
    idx = os.path.join(data, "index")
    out["index_other"] = 0  # anything else there, counted, never named
    if os.path.isdir(idx):
        for n in sorted(os.listdir(idx)):
            p = os.path.join(idx, n)
            if not os.path.isdir(p) or os.path.islink(p):
                continue
            if re.fullmatch(r"v\d+-t\d+(\.building)?", n):
                out["index"][n] = du(p)
            else:
                out["index_other"] += 1
    out["index_total"] = du(idx) if os.path.isdir(idx) else 0
    # The store's pre-migration snapshots: `lodestar.pre-v<n>.db` beside it.
    snaps = [os.path.join(data, n) for n in os.listdir(data)
             if re.fullmatch(r"lodestar\.pre-v\d+\.db", n)]
    out["snapshots"] = sum(size(p) for p in snaps)
    out["snapshot_files"] = len(snaps)
    return out


def op_store_counts(db):
    """The store's live counts, read-only: torrents, and the two places a
    torrent held back by a filter goes (quarantine and tombstones)."""
    c = pilot.ro(db)
    out = {t: c.execute("SELECT count(*) FROM %s" % t).fetchone()[0]
           for t in ("torrents", "quarantine", "tombstones")}
    c.close()
    return out


def op_count(db):
    c = pilot.ro(db)
    n = c.execute("SELECT count(*) FROM torrents").fetchone()[0]
    c.close()
    return n


OPS = dict(pilot10m.OPS, copytree=op_copytree, parts=op_parts, count=op_count,
           store_counts=op_store_counts)


class Pilot(pilot10m.Pilot10):
    """The 10M driver's Pilot, with `--as-user` reads run through this file
    (so they reach the ops above) and a signal sent to the server's whole
    session (supervisor and child), as Ctrl-C or a crash would."""

    def __init__(self, *a, **kw):
        super().__init__(*a, **kw)
        SERVERS.append(self)

    def as_user(self, op, *args, limit=None):
        lim = pilot.capped(limit or pilot.LIMITS["cli"])
        try:
            r = subprocess.run(self.prefix + [sys.executable, "-I", os.path.abspath(__file__),
                                              "--as-user", op, *map(str, args)],
                               env=self.env, capture_output=True, text=True, timeout=lim,
                               **pilot.QUIET)
        except subprocess.TimeoutExpired:
            raise stop("STOP: the read %s passed its %d s limit" % (op, lim))
        if r.returncode != 0:
            with self.logfile("as-user-%s.log" % op) as f:
                f.write(r.stderr)
            raise stop("STOP: the read %s failed (log %02d)" % (op, self.n))
        return json.loads(r.stdout)

    def start(self, limit=None):
        """As pilot.Pilot.start, with this start's own /healthz limit (the
        first start on the copy runs the store migration first)."""
        if limit is None:
            return super().start()
        keep = pilot.LIMITS["healthz"]
        pilot.LIMITS["healthz"] = limit
        try:
            return super().start()
        finally:
            pilot.LIMITS["healthz"] = keep

    def signal_and_wait(self, sig, limit):
        """Sends `sig` to the server's session and waits for the supervisor
        to exit. Returns seconds to exit, or a stop past `limit`."""
        t = now()
        if os.getpgid(self.proc.pid) != self.proc.pid:
            raise stop("STOP: the server isn't its own session's leader")
        proc = self.proc
        child = pilot10m.child_of(proc.pid)
        os.killpg(proc.pid, sig)
        try:
            proc.wait(timeout=pilot.capped(limit))
        except subprocess.TimeoutExpired:
            raise stop("STOP: the server didn't exit within %d s of signal %d" % (limit, sig))
        self.proc = None  # stopped by the driver: not a server that exited on its own
        # The child can outlive a supervisor that was killed; wait for it
        # to go too, so the next start doesn't race it.
        while os.path.exists("/proc/%d" % child) and now() - t < limit:
            time.sleep(0.05)
        if os.path.exists("/proc/%d" % child):
            raise stop("STOP: the server's child outlived signal %d" % sig)
        return now() - t

    def status(self):
        return self.get("/api/status")

    LOG_LOCK = threading.Lock()

    def logfile(self, name):
        """As pilot.Pilot.logfile, with its counter under a lock: the disk
        sampler's reads run beside the main thread's commands."""
        with self.LOG_LOCK:
            return super().logfile(name)


def old_import(ls, url, limit):
    """v0.5.1's `import-bitmagnet URL --limit N`, one leg. Returns its counts
    from the summary line, and seconds."""
    # check=False: the 1M runner's own stop message names its first two
    # arguments, and the second is the URL, password and all.
    r, dt = ls.cli("import-bitmagnet", url, "--limit", str(limit), check=False,
                   limit=pilot.LIMITS["write_old"])
    if r.returncode != 0:
        raise stop("STOP: v0.5.1's import exited %d (label %s; log %02d)"
                   % (r.returncode, pilot.refusal_label(r.stderr), ls.n)) from None
    return parse_old_summary(r.stdout + "\n" + r.stderr), dt


SUMMARY = re.compile(r"Imported from bitmagnet: (\d+) read, (\d+) new, (\d+) already stored, "
                     r"(\d+) skipped")


def parse_old_summary(text):
    m = SUMMARY.search(text)
    if not m:
        raise stop("STOP: v0.5.1's import printed no summary")
    return dict(zip(("read", "new", "already_stored", "skipped"), map(int, m.groups())))


# ------------------------------------------------------ measuring threads

class Every(threading.Thread):
    """Calls `fn` every `every` seconds until stopped; an exception from it
    is counted, not raised."""

    def __init__(self, fn, every):
        super().__init__(daemon=True)
        self.fn, self.every, self.done, self.errors = fn, every, threading.Event(), 0

    def run(self):
        while not self.done.is_set():
            try:
                self.fn()
            except (Exception, SystemExit):  # a failed read's Stop too: count it, keep going
                self.errors += 1
            self.done.wait(self.every)

    def stop(self):
        self.done.set()
        self.join()


class Progress(Every):
    """A drain's progress every PROGRESS_EVERY s, from `/api/v1/stats`, each
    request limited to PROGRESS_TIMEOUT s: seconds since `t0` (the server's
    launch, as pilot.drain's deadline counts), stored, searchable, the index lag, and the rate
    since the last sample. It appends to `series`, a list already in the
    report, so a stop's partial report says how far the drain got."""

    def __init__(self, ls, series, t0, every=PROGRESS_EVERY):
        self.ls, self.series, self.t0 = ls, series, t0
        super().__init__(self.sample, every)

    def sample(self):
        st = json.load(self.ls.req("/api/v1/stats", timeout=PROGRESS_TIMEOUT))
        row = {"t_s": round(now() - self.t0, 1), "stored": st["stored_torrents"],
               "searchable": st["searchable_torrents"], "lag_s": st["index_lag_s"]}
        if self.series:
            prev = self.series[-1]
            dt = row["t_s"] - prev["t_s"]
            row["per_s"] = round((row["searchable"] - prev["searchable"]) / dt, 1) if dt > 0 else None
        self.series.append(row)


def drain_reconciled(ls, limit, counts, check_every=CHECK_EVERY, plateau_s=PLATEAU_S,
                     clock=now, sleep=time.sleep, seen=None, recheck_after=RECHECK_AFTER):
    """Launch → the index holds every torrent the store holds now: lag 0
    and searchable equal to the store's live count (`counts()`, read-only
    as the pilot user, at most every `check_every` s).

    Not stats' `stored_torrents`: that's the count at the server's start
    plus what its writer stored since, and torrents deleted after the start
    (the enrichment pass refiling one that a filter then holds back, into
    quarantine or tombstones) never come off it, while the index drops
    them (r2, README "Run 2"). Returns (seconds from launch, the last
    stats, the last live counts); `seen`, a dict, holds the last of each
    meanwhile, so a stop's report has them too.

    A plateau is a stop, a finding: lag 0 for `plateau_s` with neither
    searchable nor the live count moving, and the two still apart. The
    live count is in the key because v0.5.1's lag ignores `reindex_log`:
    the store can still be deleting (and the index replaying) at lag 0."""
    lim = pilot.capped(limit)
    seen = {} if seen is None else seen
    t0, last_check, live, checked_at = ls.launched, None, None, None
    flat = None  # ((searchable, live count), since) while the lag is 0
    while True:
        t_stats = clock()
        st = ls.get("/api/v1/stats")
        seen["stats"] = st
        searchable, lag = st["searchable_torrents"], st["index_lag_s"]
        if lag == 0:
            since = None if last_check is None else clock() - last_check
            if since is None or since >= check_every or \
                    (searchable != checked_at and since >= recheck_after):
                last_check, checked_at = clock(), searchable
                live = counts()
                seen["live"] = live
                if searchable == live["torrents"]:
                    # The stats read that matched, not the count's own time.
                    return t_stats - t0, st, live
            key = (searchable, live["torrents"])
            if flat is None or flat[0] != key:
                flat = (key, clock())
            elif clock() - flat[1] >= plateau_s:
                raise stop("STOP: the index stayed at %s with lag 0 for %d s while the store held "
                           "%s (a finding)" % (searchable, plateau_s, live["torrents"]))
        else:
            flat = None
        if clock() - t0 > lim:
            raise stop("STOP: the index didn't reach the store's live count within %d s" % lim)
        sleep(0.25)


def unindexed(stats, start, end):
    """How stats' stored count differs from the index, and why: torrents
    deleted since the start (stats keeps counting them), against what
    filters held back meanwhile. `start` is the live counts before the
    server started (None when unknown), `end` the drain's last."""
    stored = stats.get("stored_torrents")  # main's is null until its count is read
    out = {"stats_stored": stored, "searchable": stats["searchable_torrents"],
           "live_end": end["torrents"],
           "unindexed": None if stored is None or stats["searchable_torrents"] is None
           else stored - stats["searchable_torrents"],
           "quarantine_end": end["quarantine"], "tombstones_end": end["tombstones"]}
    if start is not None:
        deleted = start["torrents"] - end["torrents"]
        held = (end["quarantine"] - start["quarantine"]) + (end["tombstones"] - start["tombstones"])
        out |= {"live_start": start["torrents"], "deleted_since_start": deleted,
                "quarantine_added": end["quarantine"] - start["quarantine"],
                "tombstones_added": end["tombstones"] - start["tombstones"],
                # Every deleted torrent was held back (a hybrid's two hashes
                # can make held exceed deleted), and stats counted from the
                # same start.
                "reconciled": stored == start["torrents"] and held >= deleted
                and out["unindexed"] == deleted}
    return out


def check_reconciled(u):
    """The old side's gap must reconcile; a gap that doesn't is a stop, a
    v0.5.1 finding (runner, r3)."""
    if not u.get("reconciled"):
        raise stop("STOP: v0.5.1's counts don't reconcile (a finding; old_unindexed)")


def drain_with_counts(ls, limit, db, start, series, failed, holder):
    """The reconciled drain of `ls` with its progress, and its gap's
    figures in `holder` (a dict in the report) whether it ends or stops."""
    seen = {}
    try:
        return drain_progress(
            ls, lambda: drain_reconciled(ls, limit, lambda: ls.as_user("store_counts", db),
                                         plateau_s=PLATEAU_S, seen=seen),
            series, failed)
    finally:
        if "stats" in seen and "live" in seen:
            holder.update(unindexed(seen["stats"], start, seen["live"]))
        elif start is not None:
            holder["live_start"] = start["torrents"]


def drain_progress(ls, run_drain, series, failed=None, every=PROGRESS_EVERY):
    """`run_drain()`, with the drain's progress sampled into `series`
    meanwhile, and once more at the end (a stop included). `failed`, a dict
    in the report, gets the count of samples that couldn't be taken."""
    p = Progress(ls, series, ls.launched, every)
    p.start()
    try:
        return run_drain()
    finally:
        p.stop()
        try:
            p.sample()
        except Exception:  # not a Stop: SIGTERM or SIGHUP mid-request still stops the run
            p.errors += 1
        if failed is not None:
            failed["samples_failed"] = p.errors


class Monitor:
    """`/api/status`'s search.rebuild, polled while the server is up. Keeps
    each phase's first and last time seen, the last progress, the groups
    reported unavailable, and when the rebuild was last seen (the swap
    ends when it's gone and the index answers at the new version)."""

    def __init__(self):
        self.lock = threading.Lock()
        self.last = None  # the last rebuild object seen
        self.phases = {}  # phase -> [first, last] seen (monotonic)
        self.unavailable = set()
        self.gone_at = None  # first poll with no rebuild, after one was seen
        self.seen = False
        self.polls = self.banner = self.failed = self.poll_errors = 0
        self.session_polls = 0  # polls answered since this server started
        self.thread = None
        self.ls = None

    def poll(self):
        try:
            st = self.ls.status()
        except Exception:
            with self.lock:
                self.poll_errors += 1
            raise
        rb = ((st.get("search") or {}).get("rebuild"))
        t = now()
        with self.lock:
            self.polls += 1
            self.session_polls += 1
            if rb:
                self.seen = True
                self.banner += 1
                self.last = dict(rb, at=t)
                ph = self.phases.setdefault(rb["phase"], [t, t])
                ph[1] = t
                if rb["phase"] == "failed":
                    self.failed += 1
                self.unavailable.update(rb.get("unavailable") or [])
            elif self.seen and self.gone_at is None:
                self.gone_at = t

    def start(self, ls):
        """Polls `ls`, a server just started: what an earlier server
        reported is dropped, so `fresh()` can only return this one's."""
        with self.lock:
            self.ls, self.last, self.session_polls = ls, None, 0
        self.thread = Every(self.poll, STATUS_EVERY)
        self.thread.start()

    def fresh(self, limit, what, check=None):
        """This server's first answer: its progress, or None once the
        rebuild has gone (swapped). Waits up to `limit` seconds, calling
        `check` (which may stop the run) on each poll."""
        def ok():
            if check:
                check()
            return self.session_polls > 0
        wait_for(ok, limit, what)
        return self.progress()

    def stop(self):
        if self.thread:
            self.thread.stop()
            self.thread = None

    def progress(self):
        with self.lock:
            return dict(self.last) if self.last else None


class Load:
    """The query load while the server is up: DUTY's cycle of 1 client, 4
    clients and a quiet spell, over the 10M mix (the same seeds); and a
    probe, one cheap query every PROBE_EVERY s, whose answers time the
    swap. Every failure is counted, connection errors included (the 10M
    load counted only HTTP errors). Latencies are kept per client count and
    class; the server's CPU is taken per phase from /proc."""

    def __init__(self, qs, probe_q, duty=DUTY):
        self.qs, self.probe_q, self.duty = qs, probe_q, duty
        self.lock = threading.Lock()
        self.lat = {1: {}, 4: {}}
        self.errors = {1: {}, 4: {}}
        self.probe_ok, self.probe_fail = [], []
        self.cpu = {1: [], 4: []}
        self.it = itertools.cycle(qs)
        self.done = threading.Event()
        self.threads = []
        self.ls = None
        self.cycles = 0

    def _one(self, n):
        with self.lock:
            cls, q = next(self.it)
        t = now()
        try:
            dt, _ = self.ls.search(q)
        except urllib.error.HTTPError as e:
            self._err(n, "http_%d" % e.code)
            return
        except Exception as e:
            self._err(n, type(e).__name__)
            return
        with self.lock:
            self.lat[n].setdefault(cls, []).append((t, dt))

    def _err(self, n, what):
        with self.lock:
            self.errors[n][what] = self.errors[n].get(what, 0) + 1

    def _phase(self, n, secs):
        end = now() + secs
        try:
            pid = pilot10m.child_of(self.ls.proc.pid)
            a = diag10m.snapshot(pid)
        except Exception:
            pid = a = None

        def worker():
            while now() < end and not self.done.is_set():
                self._one(n)

        ts = [threading.Thread(target=worker, daemon=True) for _ in range(n)]
        for x in ts:
            x.start()
        for x in ts:
            x.join()
        if a is not None:
            try:
                b = diag10m.snapshot(pid)
                with self.lock:
                    qn = sum(1 for v in self.lat[n].values() for (t, _) in v if t >= a["t"])
                    self.cpu[n].append(diag10m.delta(a, b, qn, os.cpu_count()))
            except Exception:
                pass

    def _cycle(self):
        one, four, quiet = self.duty
        while not self.done.is_set():
            self._phase(1, one)
            if self.done.is_set():
                break
            self._phase(4, four)
            self.cycles += 1
            self.done.wait(quiet)

    def _probe(self):
        while not self.done.is_set():
            t = now()
            try:
                self.ls.search(self.probe_q, limit=1)
                with self.lock:
                    self.probe_ok.append(t)
            except Exception:
                with self.lock:
                    self.probe_fail.append(t)
            self.done.wait(PROBE_EVERY)

    def start(self, ls, duty=True):
        self.ls, self.done = ls, threading.Event()
        targets = [self._probe] + ([self._cycle] if duty else [])
        self.threads = [threading.Thread(target=f, daemon=True) for f in targets]
        for x in self.threads:
            x.start()

    def stop(self):
        self.done.set()
        for x in self.threads:
            x.join()
        self.threads = []

    def summary(self, between=None):
        """p50 and p95 by class for each client count, all cycles together
        (or only queries started inside `between`, a (from, to) pair)."""
        out = {}
        with self.lock:
            for n in (1, 4):
                rows, every = {}, []
                for cls, v in self.lat[n].items():
                    xs = [dt for t, dt in v if between is None or between[0] <= t < between[1]]
                    if xs:
                        rows[cls] = latency(xs)
                        every += xs
                rows["all"] = latency(every) if every else None
                rows["errors"] = dict(self.errors[n])
                out["clients_%d" % n] = rows
        return out

    def gaps(self, t0, t1):
        """The probe across [t0, t1]: answers, failures, and the longest
        time between two answers (from t0 or to t1 at the ends)."""
        with self.lock:
            ok = sorted(t for t in self.probe_ok if t0 <= t <= t1)
            fail = sum(1 for t in self.probe_fail if t0 <= t <= t1)
        edges = [t0] + ok + [t1]
        gaps = [(a, b - a) for a, b in zip(edges, edges[1:])]
        longest = max(g for _, g in gaps)
        return {"answers": len(ok), "failures": fail, "longest_gap_s": round(longest, 3),
                "gaps_over_1s": [[round(a - t0, 2), round(g, 2)] for a, g in gaps if g > 1]}


def latency(xs):
    return {"n": len(xs), "p50_ms": round(smoke.pct(xs, 50) * 1000, 1),
            "p95_ms": round(smoke.pct(xs, 95) * 1000, 1)}


class Disk:
    """Free space on WORK's file system every DISK_EVERY s (root, statvfs:
    nothing inside run/ is opened), and the working copy's parts every
    DU_EVERY s, read as the pilot user. Keeps the lowest free figure and the
    highest total of each part, and stops the run below the floor."""

    def __init__(self, ls, work, data, floor_bytes=None):
        self.ls, self.work, self.data = ls, work, data
        self.floor = MIN_FREE if floor_bytes is None else floor_bytes
        self.start_free = pilot.free_bytes(work)
        self.min_free = self.start_free
        self.high = {"total": 0, "index_total": 0, "db": 0, "wal": 0, "snapshots": 0}
        self.high_index = {}
        self.below = False
        self.threads = []
        self.errors = 0

    def free(self):
        f = pilot.free_bytes(self.work)
        self.min_free = min(self.min_free, f)
        if f < self.floor:
            self.below = True

    def parts(self):
        p = self.ls.as_user("parts", self.data)
        self.add(p)

    def add(self, p):
        for k in self.high:
            self.high[k] = max(self.high[k], p.get(k, 0))
        for k, v in p["index"].items():
            self.high_index[k] = max(self.high_index.get(k, 0), v)

    def start(self):
        self.threads = [Every(self.free, DISK_EVERY), Every(self.parts, DU_EVERY)]
        for x in self.threads:
            x.start()

    def stop(self):
        for x in self.threads:
            x.stop()
        self.errors += sum(x.errors for x in self.threads)
        self.threads = []

    def report(self):
        return {"free_at_start": self.start_free, "min_free": self.min_free,
                "growth_high_water": self.start_free - self.min_free,
                "parts_high_water": dict(self.high), "index_high_water": dict(self.high_index),
                "sample_errors": self.errors + sum(x.errors for x in self.threads)}


# ---------------------------------------------------------------- helpers

def rss_peak(snaps):
    """The peak over several samplers' snapshots (one per server session):
    each figure's own highest, and the whole split where the total was
    highest."""
    peak, at = {}, {}
    for sn in snaps:
        for k, v in sn.get("peak", {}).items():
            peak[k] = max(peak.get(k, 0), v)
        if sn.get("at_total_peak", {}).get("total", -1) > at.get("total", -1):
            at = dict(sn["at_total_peak"])
    return {"peak": peak, "at_total_peak": at}


def rebuild_check(ln, report, disk, mon):
    """The checks every wait of the rebuild makes, in this order: the
    server still running (its exit is the stop to report, whatever else
    follows from it), the disk floor, and the rebuild not `failed`."""
    server_down(ln, report)
    if disk.below:
        raise stop("STOP: free space under %d GiB during the rebuild" % (MIN_FREE // GIB))
    if mon.failed:
        p = mon.progress() or {}
        report["rebuild_failed"] = {"done": p.get("done"), "total": p.get("total"),
                                    "polls_failed": mon.failed}
        raise stop("STOP: the rebuild reported failed")


def idle_read(report):
    """The idle points' RSS read, after checking the server still runs."""
    def read(ls):
        server_down(ls, report)
        return pilot10m.rss_split(ls)
    return read


SERVERS = []  # every Pilot this run started: run() checks them on a stop


def exited_server():
    """The exit status of a server that exited on its own (one the driver
    didn't stop: its `proc` is still set), or None."""
    for ls in SERVERS:
        p = getattr(ls, "proc", None)
        if p is not None and p.poll() is not None:
            return p.returncode
    return None


def server_down(ls, report):
    """A server that has exited (the kernel's OOM killer, a crash) is a stop
    at once, with its exit status in the report: the status polls alone
    would only fail, and the wait would run to its limit (r3)."""
    p = ls.proc
    if p is not None and p.poll() is not None:
        report["server_exit"] = p.returncode
        raise stop("STOP: the server exited (status %s, log %02d)" % (p.returncode, ls.n))


def wait_for(cond, limit, what, every=0.25):
    """Polls `cond()` until true; a stop past `limit` seconds."""
    lim = pilot.capped(limit)
    t = now()
    while not cond():
        if now() - t > lim:
            raise stop("STOP: %s didn't happen within %d s" % (what, lim))
        time.sleep(every)
    return now() - t


def swapped_high_water(log):
    """The `disk_high_water_bytes` the rebuild logs at the swap
    (`search.swapped`), from the server's log in root's folder; None when
    absent. Only the number is read."""
    try:
        with open(log, errors="replace") as f:
            for line in f:
                if "search.swapped" in line or "swapped to the rebuilt index" in line:
                    m = re.search(r"disk_high_water_bytes\D{0,4}(\d+)", line)
                    if m:
                        return int(m.group(1))
    except OSError:
        pass
    return None


def rules(ls):
    return {r["query"]: r["id"] for r in ls.get("/api/v1/filters").get("rules", [])}


def apply_change(ls, change, password=None):
    body = {"change": change}
    if password:
        body["password"] = password
    return json.load(ls.req("/api/v1/filters/apply", body))


def add_rule(ls, word, before):
    """The mid-rebuild rule change: a `flag` rule on `word`. A refusal is
    recorded (`dropped`, with the HTTP code) and the run carries on."""
    try:
        apply_change(ls, {"op": "add_rule", "query": word, "action": "flag"})
    except urllib.error.HTTPError as e:
        return {"dropped": e.code}
    return {"added_at_done": before["done"], "replayed_before": before["replayed"]}


def compare(ls, qs, deadline):
    """Each query's total (and whether it's approximate) and first page.
    Stops once `deadline` (monotonic) has passed."""
    out = []
    for _, q in qs:
        if now() > deadline:
            raise stop("STOP: the comparison passed its limit")
        _, body = ls.search(q, limit=10)
        out.append((body.get("total"), body.get("total_approx"),
                    [h.get("info_hash") or h.get("hash") for h in body.get("hits", [])],
                    bool(body.get("stopped"))))
    return out


def compare_summary(a, b):
    """The two indexes' answers to the same queries. A query either index
    stopped early (its cost guard) is left out and counted on its own."""
    pairs = list(zip(a, b))
    stopped = sum(1 for x, y in pairs if x[3] or y[3])
    a, b = zip(*[(x, y) for x, y in pairs if not (x[3] or y[3])]) if stopped < len(pairs) else ((), ())
    out = _summary(a, b)
    out["stopped_either"] = stopped
    return out


def _summary(a, b):
    same_total = sum(1 for x, y in zip(a, b) if x[0] == y[0])
    approx = sum(1 for x, y in zip(a, b) if x[1] or y[1])
    same_exact = sum(1 for x, y in zip(a, b) if x[0] == y[0] and not (x[1] or y[1]))
    exact = sum(1 for x, y in zip(a, b) if not (x[1] or y[1]))
    return {"queries": len(a), "same_total": same_total, "approx_either": approx,
            "exact_both": exact, "same_total_exact_both": same_exact,
            "same_first_page": sum(1 for x, y in zip(a, b) if x[2] == y[2]),
            "same_first_page_set": sum(1 for x, y in zip(a, b) if set(x[2]) == set(y[2])),
            "with_hits": sum(1 for x in a if x[0])}


# ---------------------------------------------------------------------- run

def args(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--old-bin", required=True, help="v0.5.1's binary")
    ap.add_argument("--new-bin", required=True, help="main's binary")
    ap.add_argument("--work", required=True, help="a new folder: the driver makes it")
    ap.add_argument("--user", required=True)
    ap.add_argument("--until", type=int, required=True,
                    help="the whole run's end, seconds since the epoch (README step 1)")
    ap.add_argument("--pg-socket", required=True, help="the socket volume's folder")
    ap.add_argument("--pg-admin", required=True, help="docker:CONTAINER, or local:DIR (rehearsal)")
    ap.add_argument("--docker-socket", default="/var/run/docker.sock")
    ap.add_argument("--limit", type=int, default=10_000_000)
    ap.add_argument("--catchup", type=int, default=CATCHUP)
    ap.add_argument("--sigint-at", type=float, default=0.35, help="share of the build done")
    ap.add_argument("--sigkill-at", type=float, default=0.70, help="share of the build done")
    ap.add_argument("--rule-at", type=float, default=0.10, help="share of the build done")
    ap.add_argument("--duty", default=",".join(map(str, DUTY)),
                    help="seconds at 1 client, at 4 clients, quiet")
    ap.add_argument("--idle-at", default=",".join(map(str, IDLE_AT)))
    ap.add_argument("--names-sample", type=int, default=pilot10m.NAMES_SAMPLE)
    ap.add_argument("--preflight-free-gib", type=int, default=PREFLIGHT_FREE // GIB)
    ap.add_argument("--min-free-gib", type=int, default=MIN_FREE // GIB)
    a = ap.parse_args(argv)
    if not 0 < a.rule_at < a.sigint_at < a.sigkill_at < 1:
        ap.error("need 0 < --rule-at < --sigint-at < --sigkill-at < 1")
    try:
        a.duty = tuple(int(x) for x in a.duty.split(","))
        a.idle_at = tuple(sorted(int(x) for x in a.idle_at.split(",")))
    except ValueError:
        ap.error("--duty and --idle-at take whole seconds, comma-separated")
    if len(a.duty) != 3 or min(a.duty) < 1:
        ap.error("--duty is three whole seconds, each at least 1")
    if not a.idle_at or a.idle_at[0] < 1:
        ap.error("--idle-at must start at 1 s or later")
    if a.pg_admin.partition(":")[0] not in ("docker", "local"):
        ap.error("--pg-admin is docker:NAME or local:DIR")
    # What pilot.preflight reads: a Bitmagnet socket bound read-only, and
    # no password copy (the standing password is never read here).
    a.kind, a.source, a.pg_password_file = "bitmagnet", None, os.devnull
    a.bin = a.old_bin  # the binary the 1M preflight checks the user can run
    return a


READER = [None]  # the rotation, once made: run() restores it on every path


def main(argv=None):
    global MIN_FREE
    a = args(argv)
    configure()
    MIN_FREE = a.min_free_gib * GIB
    pilot10m.MIN_FREE = pilot.MIN_FREE = MIN_FREE
    pilot.DEADLINE[0] = pilot.deadline_from(a.until, time.time(), now(), pilot.DEADLINE[0])
    pilot.check_deadline("preflight")
    R = pilot.PARTIAL
    R["kind"] = "rebuild"
    if os.geteuid() == 0:  # the 1M preflight stops otherwise, with its own message
        pilot10m.check_free(os.path.dirname(os.path.abspath(a.work)), "preflight",
                            a.preflight_free_gib * GIB)
    docker_sock = None
    if a.pg_admin.startswith("docker:") and os.geteuid() == 0:
        pilot.isolated()  # the bind must land in the driver's own mount namespace
        docker_sock = hide_docker_socket(a.docker_socket)
    uid, gid, work, run, _ = pilot.preflight(a)
    pilot.forget_password()  # the empty copy preflight made
    env = {"PATH": "/usr/bin:/bin"}
    if subprocess.run(pilot.setpriv(uid, gid) + [sys.executable, "-I", os.path.abspath(__file__),
                                                 "--as-user", "ping"],
                      capture_output=True, env=env, **pilot.QUIET).returncode:
        raise stop("STOP: the pilot user can't run the rebuild driver")
    if docker_sock and subprocess.run(pilot.setpriv(uid, gid) + ["test", "-e", docker_sock],
                                      env=env, **pilot.QUIET).returncode == 0:
        raise stop("STOP: the pilot user can see the bound Docker socket")
    for b in (a.new_bin,):  # the old one is checked by preflight
        if subprocess.run(pilot.setpriv(uid, gid) + [os.path.abspath(b), "--version"],
                          capture_output=True, env=env, **pilot.QUIET).returncode:
            raise stop("STOP: the pilot user can't run the new binary")
    admin = Admin(a.pg_admin, docker_sock)
    logs = os.path.join(work, "logs")
    sock = os.path.join(run, "pgsock")
    old = os.path.join(run, "v5")
    ckpt = os.path.join(run, "checkpoint")
    data = os.path.join(run, "data")
    fresh = os.path.join(run, "fresh")
    for d in ("old", "new", "fresh"):
        os.mkdir(os.path.join(logs, d), 0o700)
    lo = Pilot(a.old_bin, old, os.path.join(logs, "old"), uid, gid, run)
    R |= {"machine": pilot.machine(), "limits_s": LIMITS,
          "free_gib_at_start": round(pilot.free_bytes(work) / GIB),
          "floors_gib": {"preflight": a.preflight_free_gib, "stop": a.min_free_gib},
          "seeds": {"names": NAMES_SEED, "names_sample": a.names_sample, "queries": QUERY_SEED,
                    "compare": COMPARE_SEED},
          "triggers": {"rule_at": a.rule_at, "sigint_at": a.sigint_at,
                       "sigkill_at": a.sigkill_at, "duty_s": a.duty}}

    # ---- S4: the old binary, a fresh store, its import and its v5 index
    t = lo.start()
    lo.login()
    R["old_init"] = {"start_s": round(t, 3), "rss": pilot10m.rss_split(lo)}
    lo.stop()
    pilot.check_deadline("write")
    floor(work, "write")
    READER[0] = reader = Reader(admin)
    try:
        pw = reader.rotate()
        url = pg_url(pw, sock)
        del pw
        counts, dt = old_import(lo, url, a.limit)
        del url
    finally:
        ok = reader.restore()
        R["reader"] = {"rotated": reader.rotated, "restored": ok}
    if not ok:
        raise stop("STOP: the reader's password wasn't put back")
    R["old_import"] = dict(counts, write_s=round(dt, 3),
                           per_s=round(counts["read"] / dt, 1) if dt else None)
    pilot.check_deadline("drain")
    floor(work, "drain")
    old_db = os.path.join(old, "lodestar.db")
    before = lo.as_user("store_counts", old_db)  # the server is stopped
    st = lo.start()
    lo.login()
    sampler = pilot10m.SplitSampler(lo)
    lim = pilot.LIMITS["drain_old"]
    R["old_drain_progress"] = []  # in the report from now on, a stop's too
    R["old_drain_progress_errors"] = {}
    R["old_unindexed"] = {}
    searchable, stats, live = drain_with_counts(
        lo, lim, old_db, before, R["old_drain_progress"], R["old_drain_progress_errors"],
        R["old_unindexed"])
    check_reconciled(R["old_unindexed"])
    R["old_drain"] = {"server_start_s": round(st, 3), "searchable_s": round(searchable, 3),
                      "stored": stats["stored_torrents"], "searchable": stats["searchable_torrents"],
                      "rss": sampler.stop(),
                      # from the first status after /healthz: the start left out
                      "per_s": round(stats["searchable_torrents"] / max(0.001, searchable - st), 1),
                      "end_to_end_per_s": round(counts["read"] / (dt + searchable), 1)}
    lo.stop()
    parts = lo.as_user("parts", old)
    R["old_parts"] = parts
    if list(parts["index"]) != [OLD_VERSION]:
        raise stop("STOP: the old store's index isn't %s alone" % OLD_VERSION)
    pilot.check_deadline("backup")
    floor(work, "backup")
    b = os.path.join(run, "backup")
    _, bdt = lo.cli("backup", "--to", b, limit=pilot.LIMITS["backup"])
    R["old_backup"] = {"s": round(bdt, 3), "bytes": lo.as_user("du", b)}
    floor(work, "checkpoint")
    R["checkpoint"] = lo.as_user("copytree", old, ckpt, limit=pilot.LIMITS["copy"])

    # the query mix, from the v5 store's names (the 10M seeds)
    names = lo.as_user("names_sample", os.path.join(old, "lodestar.db"), a.names_sample,
                       NAMES_SEED, limit=pilot.LIMITS["copy"])
    R["seeds"]["names_read"] = len(names)
    qs = smoke.queries(names, random.Random(QUERY_SEED))
    rule_tok = smoke.rule_tokens(names)[0]
    del names
    pilot.SECRETS.update(pilot.secrets_of(qs))
    pilot.SECRETS.add(rule_tok[0])
    probe_q = next(q for c, q in qs if c == "field")
    cmp_qs = random.Random(COMPARE_SEED).sample(qs, min(COMPARE_QUERIES, len(qs)))

    # ---- S5: main's binary on a copy: migrate, rebuild, serve meanwhile
    floor(work, "copy")
    R["copy"] = lo.as_user("copytree", old, data, limit=pilot.LIMITS["copy"])
    ln = Pilot(a.new_bin, data, os.path.join(logs, "new"), uid, gid, run)
    pilot.check_deadline("rebuild")
    floor(work, "rebuild")
    rb_deadline = now() + pilot.capped(pilot.LIMITS["rebuild"])
    left = lambda: max(1, rb_deadline - now())  # noqa: E731
    disk = Disk(ln, work, data)
    disk.parts()
    disk.start()
    mon, load = Monitor(), Load(qs, probe_q, a.duty)
    legs, gaps = [], []
    sampler = None
    new_db = os.path.join(data, "lodestar.db")
    session_start = [None]

    def counts_before_start():
        """The store's counts with the server stopped: the start the new
        side's gap is reconciled from, for the session that swaps. Read
        before each start's clock begins, so no reported time includes it."""
        session_start[0] = ln.as_user("store_counts", new_db)

    def up(limit=None):
        nonlocal sampler
        t = ln.start(limit=min(limit or pilot.LIMITS["healthz"], left()))
        ln.login()
        sampler = pilot10m.SplitSampler(ln)
        mon.start(ln)
        load.start(ln)
        return t

    def down(sig, limit):
        load.stop()
        mon.stop()
        r = sampler.stop()
        return ln.signal_and_wait(sig, min(limit, left())), r

    def check_disk():
        rebuild_check(ln, R, disk, mon)

    counts_before_start()
    t_launch = now()
    migrate_s = up(pilot.LIMITS["migrate"])
    R["migrate"] = {"launch_to_healthz_s": round(migrate_s, 3)}
    p0 = mon.fresh(min(60, left()), "the first status", check_disk)
    if p0 is None:
        raise stop("STOP: the new binary started no rebuild")
    R["rebuild_start"] = {k: p0.get(k) for k in ("phase", "done", "total")}
    R["rebuild_start"]["index"] = ln.as_user("parts", data)["index"]
    R["rebuild_start"]["unavailable"] = sorted(p0.get("unavailable") or [])
    total = p0["total"] or 1
    leg_t0 = now()

    def reach(share, what):
        def ok():
            check_disk()
            p = mon.progress()
            return (p and p["done"] >= share * total) or mon.gone_at is not None
        wait_for(ok, left(), what)
        return mon.gone_at is None

    # the filter-rule change: a flag rule on a word in about 1 % of names
    R["rule"] = {"names_with_token": rule_tok[1], "action": "flag"}
    if reach(a.rule_at, "the rule's point"):
        R["rule"] |= add_rule(ln, rule_tok[0], mon.progress())
    else:
        R["rule"]["missed"] = True
    rule_on = "added_at_done" in R["rule"]

    # leg A: SIGINT, the catch-up import while stopped, restart
    for leg, share, sig in (("sigint", a.sigint_at, signal.SIGINT),
                            ("sigkill", a.sigkill_at, signal.SIGKILL)):
        if not reach(share, "the %s point" % leg):
            legs.append({"leg": leg, "missed": True})
            continue
        p = mon.progress()
        rate = (p["done"] - (legs[-1]["done_at_restart"] if legs else p0["done"])) / \
            max(0.001, now() - leg_t0)
        t_stop = now()
        exit_s, rss = down(sig, pilot.LIMITS["stop"])
        L = {"leg": leg, "done_before": p["done"], "replayed_before": p["replayed"],
             "rate_before_per_s": round(rate, 1), "exit_s": round(exit_s, 3), "rss": rss}
        if leg == "sigint":
            pilot.check_deadline("catchup")
            floor(work, "catchup")
            built = os.path.join(work, "tmp", "catchup.sqlite3")
            old_mask = os.umask(0o077)
            try:
                overlap.write(built, [], a.catchup)
            finally:
                os.umask(old_mask)
            os.lchown(built, uid, gid)
            cfile = os.path.join(run, "catchup.sqlite3")
            os.rename(built, cfile)
            pilot.CLEANUP.append(cfile)
            r, cdt = ln.cli("import", "start", "--source", "magnetico", "--path", cfile, "--json",
                            limit=min(pilot.LIMITS["catchup"], left()))
            out = json.loads(r.stdout)
            R["catchup"] = {"write_s": round(cdt, 3), "job": out.get("job"),
                            "counters": out.get("counters"), "ended": out.get("ended")}
        counts_before_start()  # after the catch-up's writes, before the clock
        t_up = now()
        up(pilot.LIMITS["migrate"])
        q = mon.fresh(min(60, left()), "the status after restart", check_disk)
        L |= {"healthz_after_s": round(now() - t_up, 3),
              "done_at_restart": q["done"] if q else None,
              "phase_at_restart": q["phase"] if q else None,
              "stopped_s": round(t_up - t_stop, 3)}
        if q:
            lost = max(0, p["done"] - q["done"])
            L |= {"work_kept": q["done"], "work_lost": lost,
                  "time_lost_s": round(lost / rate, 1) if rate > 0 else None}
        legs.append(L)
        gaps.append((t_stop, now()))
        leg_t0 = now()

    # the swap: the rebuild's status goes and the new version serves
    wait_for(lambda: (check_disk() or True) and mon.gone_at is not None, left(), "the swap")
    t_gone = mon.gone_at
    last = mon.progress()
    ph = {k: [round(v[0] - t_launch, 3), round(v[1] - t_launch, 3)] for k, v in mon.phases.items()}
    starts = [mon.phases[k][0] for k in ("finishing", "swapping") if k in mon.phases]
    sw = [min(starts) if starts else t_gone]
    R["swap"] = {"phases_seen_s": ph, "last_progress": {k: last.get(k) for k in
                 ("phase", "done", "total", "replayed", "errors")} if last else None,
                 "swapping_to_gone_s": round(t_gone - sw[0], 3)}
    wait_for(lambda: now() > t_gone + 5.5, 30, "the probe's tail")  # the probe still runs
    R["swap"]["probe"] = load.gaps(sw[0] - 5, t_gone + 5)
    stopped = sum(b - a_ for a_, b in gaps)
    built_s = (mon.phases.get("finishing") or mon.phases.get("swapping") or [t_gone])[0]
    R["rebuild"] = {"wall_s": round(t_gone - t_launch, 3), "stopped_s": round(stopped, 3),
                    "migrate_s": round(migrate_s, 3),
                    "active_s": round(t_gone - t_launch - stopped - migrate_s, 3),
                    "to_finishing_s": round(built_s - t_launch, 3), "total": total,
                    "polls": mon.polls, "banner_polls": mon.banner, "failed_polls": mon.failed,
                    "poll_errors": mon.poll_errors,
                    "unavailable": sorted(mon.unavailable)}
    R["rebuild"]["per_s_active"] = round(total / R["rebuild"]["active_s"], 1) \
        if R["rebuild"]["active_s"] > 0 else None
    R["legs"] = legs
    if rule_on and legs and "replayed_before" in legs[0]:
        # `replayed` restarts at 0 with each start, so the rule's window is
        # the first session's: from the rule to the SIGINT. It counts every
        # entry replayed in that window, the rule's among them.
        R["rule"]["replayed_rule_to_sigint"] = legs[0]["replayed_before"] - \
            R["rule"]["replayed_before"]
    if last:
        R["rule"]["replayed_at_swap_since_last_start"] = last.get("replayed")
    R["serving"] = load.summary((t_launch, t_gone))
    R["serving"]["cpu"] = {"clients_%d" % n: load.cpu[n] for n in (1, 4)}
    R["serving"]["cycles"] = load.cycles

    # after the swap: the new index catches up (the rule stays until S8)
    s = ln.get("/api/v1/stats")
    R["after_swap"] = {"stored": s["stored_torrents"], "searchable": s["searchable_torrents"],
                       "lag_s": s["index_lag_s"]}
    load.stop()
    t0 = now()
    R["after_swap_drain_progress"], R["after_swap_drain_progress_errors"] = [], {}
    # Like for like with the old side, from the swapping session's start:
    # recorded, and `reconciled` false is a finding, not a stop.
    R["new_unindexed"] = {}
    searchable, stats, live = drain_with_counts(
        ln, pilot.LIMITS["drain"], new_db, session_start[0], R["after_swap_drain_progress"],
        R["after_swap_drain_progress_errors"], R["new_unindexed"])
    R["new_unindexed"]["old_live_end"] = R["old_unindexed"]["live_end"]
    R["catchup"] = dict(R.get("catchup", {}), searchable_after_swap_s=round(now() - t0, 3),
                        stored=stats["stored_torrents"], searchable=stats["searchable_torrents"])
    made = overlap.new_hashes(a.catchup)
    sample = random.Random(COMPARE_SEED).sample(made, min(CATCHUP_SAMPLE, len(made)))
    R["catchup"]["sample"] = len(sample)
    R["catchup"]["sample_found_by_search"] = sum(
        1 for h in sample if ln.search("hash:" + (h.hex() if isinstance(h, bytes) else h))[1]["hits"])
    check_disk()  # the floor holds after the swap too
    mon.stop()
    disk.stop()
    disk.parts()
    R["disk"] = disk.report()
    R["index_after_swap"] = ln.as_user("parts", data)
    R["disk_logged_high_water"] = swapped_high_water(ln.log)

    # idle: nothing runs but the server, to 10 min after the swap
    last_rss = sampler.stop()
    R["rss_rebuild"] = rss_peak([L["rss"] for L in legs if "rss" in L] + [last_rss])
    R["rss_rebuild"]["sessions"] = [L["rss"] for L in legs if "rss" in L] + [last_rss]
    R["rss_idle_points"] = pilot10m.idle_points(ln, t_gone, a.idle_at, read=idle_read(R))
    R["rss_idle"] = R["rss_idle_points"]["%ds" % a.idle_at[-1]]
    ln.stop()

    # ---- S8: a fresh index of the same store, and the same queries on both
    pilot.check_deadline("fresh")
    floor(work, "fresh")
    R["fresh_copy"] = ln.as_user("copytree", data, fresh, limit=pilot.LIMITS["copy"])
    lf = Pilot(a.new_bin, fresh, os.path.join(logs, "fresh"), uid, gid, run)
    t = now()
    # One limit for the whole fresh index: reindex and drain share it.
    left_f = lambda: max(1, t + pilot.LIMITS["reindex"] - now())  # noqa: E731
    _, rdt = lf.cli("reindex", limit=left_f())
    floor(work, "fresh")
    lf.start()
    lf.login()
    fs = pilot10m.SplitSampler(lf)
    R["fresh_drain_progress"], R["fresh_drain_progress_errors"] = [], {}
    fresh_db = os.path.join(fresh, "lodestar.db")
    R["fresh_unindexed"] = {}
    searchable, fstats, flive = drain_with_counts(
        lf, left_f(), fresh_db, None, R["fresh_drain_progress"], R["fresh_drain_progress_errors"],
        R["fresh_unindexed"])
    floor(work, "fresh")
    R["fresh"] = {"reindex_cli_s": round(rdt, 3), "to_searchable_s": round(now() - t, 3),
                  "stored": fstats["stored_torrents"], "searchable": fstats["searchable_torrents"],
                  "live": flive["torrents"], "rss": fs.stop()}
    # The comparison set, plus the rule's own check: both indexes were
    # built with the rule in force, so each must count the same flagged
    # torrents, and those with the rule's word.
    rule_qs = [("rule", "flagged:yes"), ("rule", "flagged:yes " + rule_tok[0])] if rule_on else []
    deadline = now() + pilot.capped(pilot.LIMITS["compare"])
    fresh_answers = compare(lf, cmp_qs + rule_qs, deadline)
    lf.stop()
    R["fresh"]["parts"] = lf.as_user("parts", fresh)
    ln.start()
    ln.login()
    swapped_answers = compare(ln, cmp_qs + rule_qs, deadline)
    n = len(cmp_qs)
    R["compare"] = compare_summary(swapped_answers[:n], fresh_answers[:n])
    if rule_on:
        R["rule"]["check"] = {
            "flagged_swapped": swapped_answers[n][0], "flagged_fresh": fresh_answers[n][0],
            "flagged_with_word_swapped": swapped_answers[n + 1][0],
            "flagged_with_word_fresh": fresh_answers[n + 1][0],
            "approx_any": any(x[1] for x in swapped_answers[n:] + fresh_answers[n:])}

    # the rule is reverted, through the API, as the UI would (a weakening
    # change: the admin password goes with it)
    rid = rules(ln).get(rule_tok[0]) if rule_on else None
    if not rule_on:
        pass
    elif rid is None:
        R["rule"]["reverted"] = False
    else:
        try:
            apply_change(ln, {"op": "remove_rule", "id": rid}, smoke.PASSWORD)
            R["rule"]["reverted"] = rule_tok[0] not in rules(ln)
        except urllib.error.HTTPError as e:
            R["rule"]["reverted"] = False
            R["rule"]["revert_http"] = e.code
    ln.stop()
    R["free_gib_at_end"] = round(pilot.free_bytes(work) / GIB)
    R["run_s"] = round(now() - pilot.STARTED, 1)
    return R


def run(argv=None, out=None):
    """The command: the report on success; on a stop, the partial report
    with `stopped`, and the stop raised again. The reader's password is put
    back and clean-up runs either way."""
    stops = install_stops()
    try:
        report = main(argv)
        ignore_stops()  # a late signal mustn't add a second report
        pilot.finish(report, pilot.SECRETS, out)
    except BaseException as e:
        # The first stop is the one reported: a second signal (systemd
        # sends SIGTERM to every process of a stopped unit, a console may
        # send more) must not cut the restore or the partial report short
        # (r3: run.json was empty).
        ignore_stops()
        pilot.PARTIAL["stopped"] = str(e) if isinstance(e, SystemExit) else type(e).__name__
        code = exited_server()
        if code is not None:  # whatever stop came of it (a failed request, a read)
            pilot.PARTIAL.setdefault("server_exit", code)
        if READER[0] is not None:
            pilot.PARTIAL["reader"] = {"rotated": READER[0].rotated,
                                       "restored": READER[0].restore()}
        pilot.finish(pilot.PARTIAL, pilot.SECRETS, out)
        (out or sys.stdout).flush()
        raise
    finally:
        if READER[0] is not None:
            READER[0].restore()
        pilot.cleanup()
        for sig, old in stops.items():
            signal.signal(sig, old)


def _ignored(_sig, _frame):
    pass


def stop(msg):
    """A Stop of the driver's own that ends the run (a limit, the disk
    floor, `failed`, a dead server): from here on, a signal mustn't replace
    it as the reported cause while the run unwinds (the reader's restore,
    the drain's last sample). On the main thread only: signal handlers
    can't be set from another, and a sampler thread's Stop is counted, not
    raised. The admin's own two Stops stay plain: the reader's restore
    catches them and the run goes on."""
    if threading.current_thread() is threading.main_thread():
        ignore_stops()
    return Stop(msg)


def ignore_stops():
    """From the first stop on: SIGTERM, SIGHUP and SIGINT do nothing, so
    the reader's password is put back and the partial report written. A
    kill that can't be caught (SIGKILL) is the sheet's step 6's to clean
    up after. A Python handler, not SIG_IGN: the commands the clean-up
    starts (the restore's psql) get the default dispositions back on
    exec, so they can still be interrupted."""
    for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(sig, _ignored)


def install_stops():
    """SIGTERM (a stopped unit, a shutdown) and SIGHUP (a closed console)
    raise a Stop, so the reader's password is put back and clean-up runs as
    on any other stop, and SIGINT a KeyboardInterrupt; each ignores the
    signals after it. Returns the handlers they replace."""
    def stopped(sig, _frame):
        ignore_stops()  # the first is the stop to report
        raise Stop("STOP: signal %d" % sig)

    def interrupted(_sig, _frame):
        ignore_stops()
        raise KeyboardInterrupt
    old = {sig: signal.signal(sig, stopped) for sig in (signal.SIGTERM, signal.SIGHUP)}
    old[signal.SIGINT] = signal.signal(signal.SIGINT, interrupted)
    return old


if __name__ == "__main__":
    if len(sys.argv) > 2 and sys.argv[1] == "--as-user":
        print(json.dumps(OPS[sys.argv[2]](*sys.argv[3:])))
    else:
        run()
