#!/usr/bin/env python3
"""G-import-1M driver: the offline import ladder at 1M on real data, with
Lodestar unprivileged and no network. Prints one JSON object of aggregates
on stdout; raw logs stay in WORK/logs and are never reported.

Run it as root inside new network and mount namespaces (README step 4):

  unshare --net --mount --propagation private \\
    python3 -I pilot.py --bin BIN --work W --user lodestar-pilot --until EPOCH \\
      --kind bitmagnet --pg-socket SOCKDIR --pg-password-file PWFILE
  ... --kind magnetico --source FILE          (arm 2)
  ... --inspect-only ...                      (just `import inspect`)

Who touches what (the trust boundary; README "Rules for this run"):
- WORK, WORK/logs and WORK/tmp are root's (0755, 0700, 0700). The driver's
  logs and the overlap file's build live there; the pilot user can't write
  them, so it can't plant a link root would then follow.
- WORK/run is the pilot user's (0700). Root makes it, binds the source
  read-only into it, writes the password copy, and then hands over only that
  folder and that file (lchown, no walk). After that, root never opens,
  copies, chowns or measures anything inside it: every read of the store,
  every size and the restore copy run as the pilot user (`--as-user`), and
  root only parses their JSON. Root still moves the overlap file in (owned
  by the user already, in root's tmp/, before the rename) and unlinks two
  names it made (the password copy, the overlap file); a rename or an
  unlink follows no link.
- Root also brings `lo` up, mounts a tmpfs over /run (hiding host Unix
  sockets, which the network namespace doesn't cover), reads /proc, drops
  the page cache, checks free space, and at the end kills every process the
  pilot user still has.
- Every `lodestar` command, and every read, runs as the pilot user through
  setpriv: no groups, no capabilities, no_new_privs, no stdin and a session
  of its own (no controlling terminal). No PUID/PGID/LODESTAR_ALLOW_ROOT.

Steps (README "What the driver does"): preflight, init, inspect, backup0,
the write in two legs around one SIGINT, drain, idle, cold, load, insights,
backup1 + restore, then removal by job against overlap.py's file.
"""
import argparse
import fcntl
import json
import os
import platform
import pwd
import random
import re
import signal
import socket
import sqlite3
import struct
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "smoke"))
import overlap  # noqa: E402
import smoke  # noqa: E402
from smoke import BASE, PORT, now  # noqa: E402

# Seconds each step may take before the run stops (README "Time limits").
# --until caps all of them by what's left of the whole run's 8 h.
LIMITS = {
    "run": 6 * 3600,
    "cli": 1800,
    "inspect": 3600,
    "write": 3600,
    "drain": 3600,
    "backup": 1800,
    "restore": 3600,
    "remove": 3600,
    "healthz": 600,
}
PAUSE_POLL_S = 1.0
MIN_FREE = 50 << 30  # the stop rule: free space under 50 GiB
POST_DRAIN_S = 40  # RSS is sampled this long after searchable (drain-memory)
STARTED = now()
DEADLINE = [STARTED + LIMITS["run"]]
PARTIAL = smoke.PARTIAL
RUNNING = smoke.RUNNING
CLEANUP = []  # names root made in the user's folder, unlinked at the end
PILOT_UID = [None]  # the pilot user, once checked: cleanup kills its processes
SECRETS = set()  # the query mix's tokens and queries, once known
HEX = re.compile(r"[0-9a-fA-F]{40}")
WITHHELD = "[withheld]"
HIDDEN = 1 << 11  # flags::HIDDEN: a filter rule hides it from search
FLAGGED = 1 << 13
# Values the driver itself writes (job phases and controls, how a run
# ended, adapters, refusal labels): never a leak, whatever words the
# stored names hold.
# Refusal labels a stop message may name; anything else prints "other".
LABELS = {
    "bad_settings", "tls_required", "source_unavailable", "source_not_quiescent",
    "unsupported_schema", "statement_timeout", "source_changed", "bad_position", "bad_key",
    "superuser_role", "not_a_file", "symlink_escape", "unc_not_approved", "source_corrupt",
    "cancelled",
}
# Host Unix sockets the network namespace doesn't cover; the tmpfs over
# /run hides them, and preflight checks the user can't see them.
RUN_SOCKETS = ("/run/systemd/resolve", "/run/dbus", "/run/docker.sock", "/var/run/docker.sock")
ENUMS = {
    "reading", "committing", "indexing", "complete", "complete_with_issues", "running",
    "paused", "cancelled", "failed", "blocked", "done", "not_running", "bitmagnet",
    "magnetico", "bad_settings", "tls_required", "source_unavailable",
    "source_not_quiescent", "unsupported_schema", "statement_timeout", "source_changed",
    "bad_position", "bad_key", "superuser_role", "not_a_file", "symlink_escape",
    "unc_not_approved", "source_corrupt",
}


class Stop(SystemExit):
    """A stop rule fired: the README says what to do next."""


def remaining():
    return DEADLINE[0] - now()


def deadline_from(until, wall, mono, own):
    """The monotonic deadline: the driver's own limit (`own`, already
    monotonic) or --until (seconds since the epoch, read at `wall` /
    `mono`), whichever comes first."""
    return min(own, mono + (until - wall))


def check_free(path, step, minimum=None):
    """The 50 GiB stop rule, at `step`."""
    free = free_bytes(path)
    if free < (MIN_FREE if minimum is None else minimum):
        raise Stop("STOP: free space under 50 GiB before step %s" % step)
    return free


def check_deadline(step):
    if remaining() <= 0:
        raise Stop("STOP: the run's time ran out before step %s" % step)


def capped(limit):
    """A step's limit, cut to what's left of the run."""
    left = remaining()
    if left <= 0:
        raise Stop("STOP: the run's time ran out")
    return min(limit, left)


# ---------------------------------------------------------------- privileges

# Every process run as the pilot user: no stdin and a session of its own, so
# it has no controlling terminal and can't reach the operator's console.
QUIET = {"stdin": subprocess.DEVNULL, "start_new_session": True}


def setpriv(uid, gid):
    return ["setpriv", "--reuid=%d" % uid, "--regid=%d" % gid, "--clear-groups",
            "--no-new-privs", "--bounding-set=-all", "--inh-caps=-all", "--"]


def user_ids(name, getpwnam=pwd.getpwnam, grouplist=os.getgrouplist):
    """(uid, gid) of an unprivileged user with no supplementary groups and
    no login shell; anything else stops the run."""
    pw = getpwnam(name)
    if pw.pw_uid == 0 or pw.pw_gid == 0:
        raise Stop("STOP: --user %s is root or in group 0" % name)
    if sorted(set(grouplist(name, pw.pw_gid))) != [pw.pw_gid]:
        raise Stop("STOP: --user %s has supplementary groups" % name)
    if not pw.pw_shell.endswith(("nologin", "false")):
        raise Stop("STOP: --user %s has a login shell" % name)
    return pw.pw_uid, pw.pw_gid


def root_file(path, data=b""):
    """Creates `path` new (never through a link), mode 600, writes `data`,
    and returns the open file, with the path as `.path`."""
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    f = os.fdopen(fd, "wb" if isinstance(data, bytes) else "w")
    f.path = path  # .name is the descriptor's number here
    f.write(data)
    f.flush()
    return f


# ------------------------------------------------------------------- network

def interfaces(dev="/proc/self/net/dev"):
    with open(dev) as f:
        return sorted(l.split(":", 1)[0].strip() for l in f.readlines()[2:] if ":" in l)


def lo_up():
    """SIOCGIFFLAGS / SIOCSIFFLAGS with IFF_UP on lo (no `ip` needed)."""
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        req = struct.pack("16sH14x", b"lo", 0)
        flags = struct.unpack("16sH14x", fcntl.ioctl(s, 0x8913, req))[1]
        fcntl.ioctl(s, 0x8914, struct.pack("16sH14x", b"lo", flags | 1))
    finally:
        s.close()


def isolated():
    """Stops unless this process is in a network namespace holding only lo
    and a mount namespace that isn't its parent's (both made by `unshare`,
    which execs the driver, so its parent is the shell outside)."""
    if interfaces() != ["lo"]:
        raise Stop("STOP: not in an empty network namespace (run under `unshare --net`)")
    if os.readlink("/proc/self/ns/mnt") == os.readlink("/proc/%d/ns/mnt" % os.getppid()):
        raise Stop("STOP: not in a mount namespace of its own (run under `unshare --mount`)")
    for k in list(os.environ):
        if k.lower() in ("http_proxy", "https_proxy", "all_proxy", "no_proxy"):
            del os.environ[k]
    lo_up()


def bind_ro(src, dst):
    """A read-only bind mount in this process's own mount namespace: nothing
    changes on the host, and it goes when the driver exits. Made before the
    folder holding `dst` is handed to the pilot user."""
    os.mkdir(dst, 0o755)
    subprocess.run(["mount", "--bind", src, dst], check=True)
    subprocess.run(["mount", "-o", "remount,bind,ro", dst], check=True)


# -------------------------------------------------------------------- report

def scrub(obj, secrets):
    """The report's backstop. Any key or value carrying an info hash (40 hex
    digits or more), and any value equal to one of `secrets` (the query
    mix's tokens and queries) that isn't one of the driver's own ENUMS,
    becomes WITHHELD. Keys are the driver's schema, so only hashes are
    looked for there. Returns (clean, how many were withheld)."""
    n = [0]
    low = {s.lower() for s in secrets} - ENUMS

    def walk(x):
        if isinstance(x, dict):
            out = {}
            for k, v in x.items():
                if isinstance(k, str) and HEX.search(k):
                    n[0] += 1
                    k = "%s_%d" % (WITHHELD, n[0])
                out[k] = walk(v)
            return out
        if isinstance(x, (list, tuple)):
            return [walk(v) for v in x]
        if isinstance(x, str) and (HEX.search(x) or x.lower() in low):
            n[0] += 1
            return WITHHELD
        return x

    return walk(obj), n[0]


def inspect_summary(out):
    """What a report may carry of `import inspect --json`: the adapter, the
    row count (and whether it was counted) and the space check's verdict.
    Not the digests."""
    return {k: out.get(k) for k in ("source", "rows", "rows_counted", "enough_space")}


def refusal_label(stderr):
    """The `[label]` a source refusal ends its line with, or None. Only a
    known label is reported ("other" for any other): the message before it,
    and anything else from the server, can name a path."""
    m = re.findall(r"\[([a-z][a-z0-9_]*)\]\s*$", stderr, re.M)
    if not m:
        return None
    return m[-1] if m[-1] in LABELS else "other"


def queue_summary(q):
    """`/api/v1/filters/queue` as counts: its cursor holds an info hash, and
    its lists hold rows. The quarantine's true count is in sizes.counts."""
    out = {}
    for k, v in q.items():
        if isinstance(v, list):
            out[k + "_page"] = len(v)
        elif k == "next_cursor":
            out["more"] = v is not None
        elif isinstance(v, (int, float, bool)) or v is None:
            out[k] = v
    return out


def machine():
    """Facts about this machine for the report: no names or paths."""
    cpu = mem = None
    try:
        with open("/proc/cpuinfo") as f:
            cpu = next((l.split(":", 1)[1].strip() for l in f if l.startswith("model name")), None)
        with open("/proc/meminfo") as f:
            mem = int(re.search(r"MemTotal:\s+(\d+) kB", f.read()).group(1)) * 1024
    except (OSError, AttributeError):
        pass
    return {"nproc": os.cpu_count(), "cpu": cpu, "mem_bytes": mem, "kernel": platform.release(),
            "python": platform.python_version(), "sqlite": sqlite3.sqlite_version}


def one(st):
    return st[0] if isinstance(st, list) else st


def free_bytes(path):
    s = os.statvfs(path)
    return s.f_bavail * s.f_frsize


# --------------------------------------------- reads, run as the pilot user

def ro(db):
    return sqlite3.connect("file:%s?mode=ro" % db, uri=True)


def op_sizes(data):
    """Every size and count the report takes from the data folder."""
    db = os.path.join(data, "lodestar.db")
    store, per, counts = smoke.store_sizes(db)
    c = ro(db)
    counts["flagged"] = c.execute("SELECT count(*) FROM torrents WHERE flags & ?",
                                  (FLAGGED,)).fetchone()[0]
    counts["hidden"] = c.execute("SELECT count(*) FROM torrents WHERE flags & ?",
                                 (HIDDEN,)).fetchone()[0]
    counts["filter_hits_by_action"] = dict(c.execute(
        "SELECT action, count(*) FROM filter_hits GROUP BY action"))
    c.close()
    return {"data": smoke.data_sizes(data), "store": store, "counts": counts,
            "top_objects": dict(sorted(per.items(), key=lambda kv: -kv[1])[:12])}


def op_membership(db, job):
    return sorted(smoke.membership(db, int(job)))


def op_hidden(db):
    c = ro(db)
    out = sorted(bytes(r[0]).hex() for r in c.execute(
        "SELECT info_hash FROM torrents WHERE flags & ?", (HIDDEN,)))
    c.close()
    return out


def op_present(db):
    c = ro(db)
    out = sorted(bytes(r[0]).hex() for r in c.execute("SELECT info_hash FROM torrents"))
    c.close()
    return out


def op_removal(db, job1, job2):
    c = ro(db)
    q = "SELECT count(*) FROM import_membership WHERE job = ?"
    out = {"job1_membership_rows_left": c.execute(q, (int(job1),)).fetchone()[0],
           "job2_membership_rows": c.execute(q, (int(job2),)).fetchone()[0],
           "import_quality_rows": c.execute("SELECT count(*) FROM import_quality").fetchone()[0]}
    c.close()
    return out


def op_names(db):
    c = ro(db)
    out = [r[0] for r in c.execute("SELECT name FROM torrents")]
    c.close()
    return out


def op_du(path):
    return smoke.du(path)


def op_backup_dir(folder):
    (name,) = os.listdir(folder)  # `backup --to` makes one folder
    return os.path.join(folder, name)


def op_copy(src, dst):
    """The restore's copy: the backup folder's regular files into a new
    folder, links and anything else refused. Returns seconds."""
    t = now()
    os.mkdir(dst, 0o700)
    for fn in sorted(os.listdir(src)):
        if fn == "README.txt":
            continue
        p = os.path.join(src, fn)
        if os.path.islink(p) or not os.path.isfile(p):
            raise SystemExit("not a regular file in the backup")
        fd = os.open(p, os.O_RDONLY | os.O_NOFOLLOW)
        with os.fdopen(fd, "rb") as i, open(os.path.join(dst, fn), "xb") as o:
            while True:
                b = i.read(1 << 20)
                if not b:
                    break
                o.write(b)
    return now() - t


OPS = {"sizes": op_sizes, "membership": op_membership, "hidden": op_hidden,
       "present": op_present, "removal": op_removal, "names": op_names, "du": op_du,
       "copy": op_copy, "backup_dir": op_backup_dir, "ping": lambda: "ok"}


# ------------------------------------------------------------------- lodestar

class Pilot(smoke.Lodestar):
    """smoke.Lodestar, with every command run as the pilot user through
    setpriv and a time limit on each. Logs go to root's own folder, each
    opened new and never through a link."""

    def __init__(self, binary, data, logdir, uid, gid, home):
        super().__init__(binary, data, logdir)
        self.uid, self.gid = uid, gid
        self.env = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "HOME": home, "LANG": "C.UTF-8",
                    "LODESTAR_DATA_DIR": data, "LODESTAR_HTTP_BIND": "127.0.0.1:%d" % PORT,
                    "LODESTAR_DHT_ENABLED": "false", "LODESTAR_SCRAPE_ENABLED": "false"}
        self.prefix = setpriv(uid, gid)

    def logfile(self, name):
        self.n += 1
        return root_file(os.path.join(self.logdir, "%02d-%s" % (self.n, name)), "")

    def as_user(self, op, *args, limit=None):
        """Runs OPS[op] as the pilot user and returns its JSON result."""
        lim = capped(limit or LIMITS["cli"])
        try:
            r = subprocess.run(self.prefix + [sys.executable, "-I", os.path.abspath(__file__),
                                              "--as-user", op, *map(str, args)],
                               env=self.env, capture_output=True, text=True, timeout=lim,
                               **QUIET)
        except subprocess.TimeoutExpired:
            raise Stop("STOP: the read %s passed its %d s limit" % (op, lim))
        if r.returncode != 0:
            with self.logfile("as-user-%s.log" % op) as f:
                f.write(r.stderr)
            raise Stop("STOP: the read %s failed (log %02d)" % (op, self.n))
        return json.loads(r.stdout)

    def cli(self, *args, check=True, limit=None):
        lim = capped(limit or LIMITS["cli"])
        t = now()
        try:
            r = subprocess.run(self.prefix + [self.bin, *args], env=self.env, capture_output=True,
                               text=True, timeout=lim, **QUIET)
        except subprocess.TimeoutExpired:
            raise Stop("STOP: lodestar %s passed its %d s limit" % (args[0], lim))
        dt = now() - t
        with self.logfile("cli-%s.log" % args[0]) as f:
            f.write(r.stdout + "\n--- stderr\n" + r.stderr)
        if check and r.returncode != 0:
            raise Stop("STOP: lodestar %s exited %d (label %s; log %02d)"
                       % (" ".join(args[:2]), r.returncode, refusal_label(r.stderr), self.n))
        return r, dt

    def popen(self, *args, stdout, stderr):
        p = subprocess.Popen(self.prefix + [self.bin, *args], env=self.env,
                             stdout=stdout, stderr=stderr, **QUIET)
        RUNNING.append(p)
        return p

    def start(self):
        """As smoke.Lodestar.start, as the pilot user. Returns seconds from
        launch to /healthz; `self.launched` is the launch time."""
        try:
            urllib.request.urlopen(BASE + "/healthz", timeout=1)
            raise Stop("STOP: something already answers on port %d" % PORT)
        except urllib.error.URLError:
            pass
        log = self.logfile("serve.log")
        self.log = log.path
        self.launched = t = now()
        with log:
            self.proc = self.popen("serve", stdout=log, stderr=subprocess.STDOUT)
        lim = capped(LIMITS["healthz"])
        while True:
            if self.proc.poll() is not None:
                raise Stop("STOP: the server exited (log %02d)" % self.n)
            try:
                urllib.request.urlopen(BASE + "/healthz", timeout=1).read()
                break
            except Exception:
                time.sleep(0.02)
            if now() - t > lim:
                raise Stop("STOP: the server didn't answer /healthz in %d s" % lim)
        return now() - t


class Sampler:
    """Peak RSS of the server, every 0.25 s from /proc, until stopped;
    `snapshot()` gives the peak so far."""

    def __init__(self, ls):
        self.ls, self.peak, self.done = ls, {"child": 0, "total": 0, "anon": 0}, threading.Event()
        self.lock = threading.Lock()
        self.t = threading.Thread(target=self.run, daemon=True)
        self.t.start()

    def run(self):
        while not self.done.wait(0.25):
            try:
                child, total, anon, _ = self.ls.rss()
            except (SystemExit, OSError, AttributeError, TypeError, ValueError):
                continue  # the child isn't up yet, or is going
            with self.lock:
                for k, v in (("child", child), ("total", total), ("anon", anon)):
                    self.peak[k] = max(self.peak[k], v)

    def snapshot(self):
        with self.lock:
            return dict(self.peak)

    def stop(self):
        self.done.set()
        self.t.join()
        return self.snapshot()


def drain(ls, limit, sampler=None):
    """Launch → searchable == stored and lag 0. Returns (seconds, the last
    stats, the RSS peak so far); a given sampler keeps running."""
    s = sampler or Sampler(ls)
    lim = capped(limit)
    searchable, _, stats = ls.drain(ls.launched, deadline=lim)
    peak = s.snapshot() if sampler else s.stop()
    if searchable is None:
        raise Stop("STOP: the index didn't drain within %d s" % lim)
    return searchable, stats, peak


def shown_sample(ls, hashes, want, seed, cap=5000):
    """Up to `want` of `hashes` that a `hash:` search shows now, tried in a
    seeded order, at most `cap` tries. Returns (sample, tries)."""
    order = list(hashes)
    random.Random(seed).shuffle(order)
    out, tries = [], 0
    for h in order[:cap]:
        if len(out) == want:
            break
        tries += 1
        if ls.search("hash:" + h)[1]["hits"]:
            out.append(h)
    return out, tries


def full_samples(s1, s_both, s_new):
    """A short sample would let the removal check pass with nothing to
    prove (0 found of 0), as a broken index or a wrong visibility default
    would make it: so it's a stop."""
    if (len(s1), len(s_both), len(s_new)) != (50, 25, 25):
        raise Stop("STOP: search showed too few rows for the removal check's sample "
                   "(%d of 50, %d of 25, %d of 25)" % (len(s1), len(s_both), len(s_new)))


def secrets_of(qs):
    out = set()
    for _, q in qs:
        out.add(q)
        for t in re.split(r"[^\w]+", q):
            if len(t) >= 3 and not t.isdigit():
                out.add(t)
    return out - {"ext", "size", "files", "file", "flac", "mkv", "largest", "discovered"}


# ---------------------------------------------------------------------- steps

def write_legs(ls, src, limit, pause_at):
    """`import start --limit`, SIGINT past `pause_at`, then `import resume`.
    Returns the report's `import` block."""
    if not 0 < pause_at < limit:
        raise Stop("STOP: --pause-at must be between 0 and --limit")
    out1 = ls.logfile("write-leg1.json")
    err1 = ls.logfile("write-leg1.log")
    lim = capped(LIMITS["write"])
    t1 = now()
    p = ls.popen("import", "start", *src, "--limit", str(limit), "--json", stdout=out1, stderr=err1)
    signalled = None
    while True:
        try:
            p.wait(timeout=PAUSE_POLL_S)
            break
        except subprocess.TimeoutExpired:
            pass
        if now() - t1 > lim:
            p.kill()
            raise Stop("STOP: leg 1 passed its %d s limit" % lim)
        if signalled is None:
            r, _ = ls.cli("import", "status", "1", "--json", check=False)
            try:
                read = one(json.loads(r.stdout))["counters"]["read"]
            except (ValueError, KeyError, IndexError, TypeError):
                continue  # no live progress yet
            if read >= pause_at:
                p.send_signal(signal.SIGINT)
                signalled = {"at_s": round(now() - t1, 3), "read_seen": read}
    leg1 = now() - t1
    out1.close()
    err1.close()
    if p.returncode != 0:
        raise Stop("STOP: leg 1 exited %d" % p.returncode)
    with open(out1.path) as f:
        o1 = json.load(f)
    if signalled is None or o1["ended"] != "paused":
        raise Stop("STOP: leg 1 ended %r without the planned pause" % o1["ended"])
    read1 = o1["counters"]["read"]
    if read1 >= limit:
        raise Stop("STOP: leg 1 reached the limit before the SIGINT paused it")
    gap = now() - t1 - leg1
    r, leg2 = ls.cli("import", "resume", "1", *src, "--limit", str(limit - read1), "--json",
                     limit=LIMITS["write"])
    o2 = json.loads(r.stdout)
    if o2["ended"] != "paused":
        raise Stop("STOP: leg 2 ended %r (the source ran out before the limit?)" % o2["ended"])
    st, _ = ls.cli("import", "status", "1", "--json")
    job = one(json.loads(st.stdout))
    write = leg1 + leg2
    read = job["counters"]["read"]
    return {
        "limit": limit, "pause_at": pause_at, "sigint": signalled,
        "leg1": {"s": round(leg1, 3), "this_run": o1["this_run"], "findings": o1["findings"]},
        "leg2": {"s": round(leg2, 3), "limit": limit - read1, "this_run": o2["this_run"],
                 "findings": o2["findings"]},
        "gap_s": round(gap, 3), "write_s": round(write, 3),
        "counters": job["counters"], "phase": job["phase"], "control": job["control"],
        "read": read, "overshoot": read - limit, "write_per_s": round(read / write, 1),
    }


def bench_files(root="/etc/lodestar-bench"):
    """Every regular file under the bench loop's folder (its key among
    them), listed as root; the pilot user must be able to read none."""
    return [os.path.join(r, f) for r, _, fs in os.walk(root) for f in fs
            if os.path.isfile(os.path.join(r, f))]


def preflight(a):
    """Checks, then lays out WORK (the module's docstring). Returns
    (uid, gid, work, run, the source's flags)."""
    if os.geteuid() != 0:
        raise Stop("STOP: the driver runs as root (it drops privileges for lodestar)")
    isolated()
    uid, gid = user_ids(a.user)
    PILOT_UID[0] = uid
    hide_run()
    work = os.path.abspath(a.work)
    os.mkdir(work, 0o755)  # new: an existing folder is a stop
    check_free(work, "preflight")
    for d in ("logs", "tmp"):
        os.mkdir(os.path.join(work, d), 0o700)
    run = os.path.join(work, "run")
    os.mkdir(run, 0o700)
    env = {"PATH": "/usr/bin:/bin"}
    for f in bench_files():
        if subprocess.run(setpriv(uid, gid) + ["head", "-c", "0", f], capture_output=True,
                          env=env, **QUIET).returncode == 0:
            raise Stop("STOP: the pilot user can read a file under /etc/lodestar-bench")
    for what, cmd in (("the binary", [os.path.abspath(a.bin), "--version"]),
                      ("the driver", [sys.executable, "-I", os.path.abspath(__file__),
                                      "--as-user", "ping"])):
        if subprocess.run(setpriv(uid, gid) + cmd, capture_output=True, env=env,
                          **QUIET).returncode:
            raise Stop("STOP: the pilot user can't run %s" % what)
    for sock in RUN_SOCKETS:
        if subprocess.run(setpriv(uid, gid) + ["test", "-e", sock], env=env,
                          **QUIET).returncode == 0:
            raise Stop("STOP: the pilot user can still see a host socket under /run")
    if a.kind == "bitmagnet":
        sock = os.path.join(run, "pgsock")
        bind_ro(a.pg_socket, sock)
        pw = os.path.join(run, "reader_pw")
        with open(a.pg_password_file, "rb") as f, root_file(pw, f.read()):
            pass
        os.lchown(pw, uid, gid)
        CLEANUP.append(pw)
        src = ["--source", "bitmagnet", "--host", sock, "--password-file", pw,
               "--allow-plaintext-loopback"]
    else:
        d = os.path.join(run, "src")
        bind_ro(os.path.dirname(os.path.abspath(a.source)), d)
        src = ["--source", "magnetico", "--path", os.path.join(d, os.path.basename(a.source))]
    os.lchown(run, uid, gid)  # handed over last, with nothing of root's to follow
    return uid, gid, work, run, src


def hide_run():
    """A tmpfs over /run in the driver's own mount namespace: the network
    namespace doesn't cover host Unix sockets (resolved's varlink, dbus,
    Docker's), so they're hidden from everything the driver starts. The
    source's socket is bound from its own folder, outside /run."""
    subprocess.run(["mount", "-t", "tmpfs", "-o", "mode=755,nosuid,nodev,noexec,size=1m",
                    "pilot-run", "/run"], check=True)


def forget_password():
    """The write legs are the source's last use: the password copy goes at
    once (the end of the run is the backstop)."""
    for p in [p for p in CLEANUP if p.endswith("reader_pw")]:
        try:
            os.unlink(p)
        except FileNotFoundError:
            pass
        CLEANUP.remove(p)


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--work", required=True, help="a new folder: the driver makes it")
    ap.add_argument("--user", required=True)
    ap.add_argument("--until", type=int, required=True,
                    help="the whole run's end, seconds since the epoch (README step 1)")
    ap.add_argument("--kind", choices=["bitmagnet", "magnetico"], required=True)
    ap.add_argument("--pg-socket", help="bitmagnet: the socket volume's folder")
    ap.add_argument("--pg-password-file", help="bitmagnet: the reader's password file")
    ap.add_argument("--source", help="magnetico: the database file")
    ap.add_argument("--limit", type=int, default=1_000_000)
    ap.add_argument("--pause-at", type=int, default=400_000)
    ap.add_argument("--load-secs", type=int, default=20)
    ap.add_argument("--inspect-only", action="store_true")
    a = ap.parse_args(argv)
    if a.kind == "bitmagnet" and not (a.pg_socket and a.pg_password_file):
        ap.error("--kind bitmagnet needs --pg-socket and --pg-password-file")
    if a.kind == "magnetico" and not a.source:
        ap.error("--kind magnetico needs --source")
    if not 0 < a.pause_at < a.limit:
        ap.error("--pause-at must be between 0 and --limit")
    DEADLINE[0] = deadline_from(a.until, time.time(), now(), DEADLINE[0])
    check_deadline("preflight")

    R = PARTIAL
    R["kind"] = a.kind
    uid, gid, work, run, src = preflight(a)
    logs = os.path.join(work, "logs")
    data = os.path.join(run, "data")
    db = os.path.join(data, "lodestar.db")
    ls = Pilot(a.bin, data, logs, uid, gid, run)

    # init: start once, set up, stop. Default config, no rules.
    t_empty = ls.start()
    ls.login()
    time.sleep(5)
    rss_empty = ls.rss()
    ls.stop()

    # inspect: proves the user reaches the source, and what it is
    r, dt = ls.cli("import", "inspect", *src, "--json", check=False, limit=LIMITS["inspect"])
    R["inspect"] = {"s": round(dt, 3), "exit": r.returncode, "label": refusal_label(r.stderr)}
    if r.returncode == 0:
        R["inspect"] |= inspect_summary(json.loads(r.stdout))
    if a.inspect_only:
        return {"kind": a.kind, "inspect": R["inspect"]}
    if r.returncode != 0:
        raise Stop("STOP: inspect refused the source (label %s)" % R["inspect"]["label"])

    R |= {"machine": machine(), "limits_s": LIMITS, "cold_start_empty_s": round(t_empty, 3),
          "rss_empty_idle": rss_empty, "free_gib_at_start": round(free_bytes(work) / 2**30)}
    empty = ls.as_user("sizes", data)
    R["empty"] = dict(empty["data"], store=empty["store"], counts=empty["counts"])

    # backup0
    check_deadline("backup0")
    check_free(work, "backup0")
    b0 = os.path.join(run, "backup0")
    _, dt = ls.cli("backup", "--to", b0, limit=LIMITS["backup"])
    R["backup_pre"] = {"s": round(dt, 3), "bytes": ls.as_user("du", b0)}

    # write: two legs around one SIGINT
    check_deadline("write")
    check_free(work, "write")
    R["import"] = imp = write_legs(ls, src, a.limit, a.pause_at)
    forget_password()
    R["after_import_offline"] = ls.as_user("sizes", data)["data"]

    # drain, sampled on through the idle wait to 40 s past searchable
    check_deadline("drain")
    st = ls.start()
    ls.login()
    sampler = Sampler(ls)
    searchable, stats, peak = drain(ls, LIMITS["drain"], sampler)
    t_searchable = now()
    R["drain"] = {"server_start_s": round(st, 3), "searchable_s": round(searchable, 3),
                  "stored": stats["stored_torrents"], "searchable": stats["searchable_torrents"],
                  "rss_peak": peak}
    imp["end_to_end_s"] = round(imp["write_s"] + searchable, 3)
    imp["end_to_end_per_s"] = round(imp["read"] / imp["end_to_end_s"], 1)
    imp["drain_per_s"] = round(stats["stored_torrents"] / searchable, 1)

    # idle
    time.sleep(15)
    R["rss_idle"] = ls.rss()
    R["have_filter"] = ls.metrics("have_")
    R["review_queue"] = queue_summary(ls.get("/api/v1/filters/queue"))
    rounds = []
    for _ in range(10):
        t = now()
        ls.get("/api/v1/insights/overview")
        ls.get("/api/v1/insights/fetch")
        rounds.append(now() - t)
    R["insights_round_ms"] = {"mean": round(sum(rounds) / 10 * 1000, 1),
                              "max": round(max(rounds) * 1000, 1),
                              "share_of_30s_pct": round(sum(rounds) / 10 / 30 * 100, 3)}
    time.sleep(max(0, POST_DRAIN_S - (now() - t_searchable)))
    R["drain"]["rss_peak_to_40s_after"] = sampler.stop()
    ls.stop()
    s = ls.as_user("sizes", data)
    store, sizes, counts, e = s["store"], s["data"], s["counts"], R["empty"]
    R["sizes"] = dict(sizes, store=store, counts=counts, top_objects=s["top_objects"])
    stored = counts["torrents"]
    R["bytes_per_record"] = {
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

    # cold
    check_deadline("cold")
    R["page_cache_dropped"] = smoke.drop_caches()
    st = ls.start()
    ls.login()
    dt, body = ls.search("file:(ext:flac size:>50MB)")
    R["cold"] = {"start_s": round(st, 3), "first_file_search_ms": round(dt * 1000, 1),
                 "first_file_search_hits": len(body.get("hits", []))}
    dt, _ = ls.search("file:(ext:flac size:>50MB)")
    R["cold"]["second_same_ms"] = round(dt * 1000, 1)
    R["rss_after_cold_start"] = ls.rss()

    # load: the query mix from the stored names, in memory only
    qs = smoke.queries(ls.as_user("names", db), random.Random(20261216))
    SECRETS.update(secrets_of(qs))
    for _, qq in qs[:50]:
        ls.search(qq)
    R["load_1client"] = smoke.load(ls, qs, a.load_secs, threads=1)
    R["load"] = smoke.load(ls, qs, a.load_secs)
    R["load_insights_1s"] = smoke.load(ls, qs, a.load_secs, insights_every=1.0)
    R["rss_after_load"] = ls.rss()
    ls.stop()

    # backup1 + restore (the copy as the pilot user, links refused)
    check_deadline("backup1")
    check_free(work, "backup1")
    b1 = os.path.join(run, "backup1")
    _, dt = ls.cli("backup", "--to", b1, limit=LIMITS["backup"])
    R["backup_post"] = {"s": round(dt, 3), "bytes": ls.as_user("du", b1)}
    rdata = os.path.join(run, "restore")
    os.mkdir(os.path.join(logs, "restore"), 0o700)
    rl = Pilot(a.bin, rdata, os.path.join(logs, "restore"), uid, gid, run)
    check_free(work, "restore")
    t = now()
    copy_s = ls.as_user("copy", ls.as_user("backup_dir", b1), rdata, limit=LIMITS["restore"])
    rl.cli("reindex", limit=LIMITS["restore"])
    st = rl.start()
    rl.login()
    searchable, rstats, rpeak = drain(rl, LIMITS["restore"])
    R["restore"] = {"copy_s": round(copy_s, 3), "start_s": round(st, 3),
                    "total_to_searchable_s": round(now() - t, 3),
                    "searchable": rstats["searchable_torrents"], "stored": rstats["stored_torrents"],
                    "rss_peak": rpeak}
    rl.stop()

    # remove: cancel job 1, job 2 overlaps 500 of its hashes, remove job 1
    check_deadline("remove")
    ls.cli("import", "cancel", "1")
    m1 = set(ls.as_user("membership", db, 1))
    shared = random.Random(11).sample(sorted(m1), 500)
    built = os.path.join(work, "tmp", "overlap.sqlite3")
    old = os.umask(0o077)
    try:
        overlap.write(built, [bytes.fromhex(h) for h in shared], 500)
    finally:
        os.umask(old)
    os.lchown(built, uid, gid)  # in root's tmp/, which the user can't reach
    ofile = os.path.join(run, "overlap.sqlite3")
    os.rename(built, ofile)  # replaces a name; follows no link
    CLEANUP.append(ofile)
    r, dt = ls.cli("import", "start", "--source", "magnetico", "--path", ofile, "--json")
    out = json.loads(r.stdout)
    job2 = out["job"]
    R["overlap_import"] = {"s": round(dt, 3), "counters": out["counters"]}
    ls.start()
    ls.login()
    if ls.drain(ls.launched, expect_job=job2, deadline=capped(LIMITS["drain"]))[1] is None:
        raise Stop("STOP: job 2 didn't complete")
    before = ls.get("/api/v1/stats")["stored_torrents"]
    m1, m2 = set(ls.as_user("membership", db, 1)), set(ls.as_user("membership", db, job2))
    hidden = set(ls.as_user("hidden", db))
    only1, kept, both, new2 = sorted(m1 - m2), sorted(m2), sorted(m1 & m2), sorted(m2 - m1)
    # The search samples are rows search shows *now*, before the removal.
    # Default search leaves out more than flags::HIDDEN (Adult while "Show
    # adult content" is off, §20.9), so a sample is calibrated against the
    # running server rather than predicted from the store.
    check_deadline("removal samples")
    s1, tried1 = shown_sample(ls, only1, 50, 7)
    s_both, tried_both = shown_sample(ls, both, 25, 8)
    s_new, tried_new = shown_sample(ls, new2, 25, 9)
    s2 = s_both + s_new
    full_samples(s1, s_both, s_new)
    ls.stop()
    r, dt = ls.cli("import", "remove", "1", "--yes", "--json", limit=LIMITS["remove"])
    R["remove"] = {"s": round(dt, 3), "report": json.loads(r.stdout), "stored_before": before,
                   "job1_members": len(m1), "job2_members": len(m2), "shared_members": len(both)}
    ls.start()
    ls.login()
    searchable, stats, _ = drain(ls, LIMITS["remove"])
    ck = {"stored_after": stats["stored_torrents"], "searchable_after": stats["searchable_torrents"],
          "expected_after": len(kept), "reindex_s": round(searchable, 3)}
    ck |= ls.as_user("removal", db, 1, job2)
    present = set(ls.as_user("present", db))
    ck["job1_only_left_in_store"] = sum(1 for h in only1 if h in present)
    ck["job2_missing_from_store"] = sum(1 for h in kept if h not in present)
    ck["hidden"] = {"job1_only": sum(1 for h in only1 if h in hidden),
                    "shared": sum(1 for h in both if h in hidden),
                    "job2_new": sum(1 for h in new2 if h in hidden)}
    # Rows tried before enough were shown: hidden by a rule, Adult, or
    # anything else the default search leaves out.
    ck["not_shown_before"] = {"job1_only": tried1 - len(s1), "shared": tried_both - len(s_both),
                              "job2_new": tried_new - len(s_new)}
    ck["job1_sample"], ck["job2_sample"] = len(s1), len(s2)
    ck["job1_sample_found_by_search"] = sum(1 for h in s1 if ls.search("hash:" + h)[1]["hits"])
    ck["job2_sample_found_by_search"] = sum(1 for h in s2 if ls.search("hash:" + h)[1]["hits"])
    R["remove"]["check"] = ck
    ls.stop()
    R["free_gib_at_end"] = round(free_bytes(work) / 2**30)  # whole GiB: no host disk detail
    R["run_s"] = round(now() - STARTED, 1)
    return R


def finish(R, secrets, out=None):
    clean, n = scrub(R, secrets)
    clean["withheld"] = n
    print(json.dumps(clean, indent=1, sort_keys=True, default=str), file=out or sys.stdout)


def user_pids(uid, proc="/proc"):
    """Every process whose real uid is `uid`."""
    out = []
    for d in os.listdir(proc):
        if d.isdigit():
            try:
                with open(os.path.join(proc, d, "status")) as f:
                    m = re.search(r"^Uid:\s+(\d+)", f.read(), re.M)
            except OSError:
                continue
            if m and int(m.group(1)) == uid:
                out.append(int(d))
    return out


def cleanup():
    """Kills what the driver started, each in its own session (the `serve`
    supervisor and its `serve --child` alike), then every process left
    running as the pilot user, and unlinks the names root made in the
    user's folder (the password copy, the overlap file)."""
    for p in RUNNING:
        try:
            # Only a group the driver made: start_new_session makes each
            # process its group's leader, so pgid == pid. Anything else
            # (a reused pid, a test's fake) is never signalled as a group.
            if os.getpgid(p.pid) == p.pid:
                os.killpg(p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
    if PILOT_UID[0]:
        for pid in user_pids(PILOT_UID[0]):
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
    for p in RUNNING:
        try:
            p.wait(timeout=10)
        except subprocess.TimeoutExpired:
            pass
    while CLEANUP:
        try:
            os.unlink(CLEANUP.pop())
        except FileNotFoundError:
            pass


def run(argv=None, out=None):
    """The command: the report on success; on a stop, the partial report
    with `stopped`, and the stop raised again. Clean-up runs either way."""
    try:
        finish(main(argv), SECRETS, out)
    except BaseException as e:
        PARTIAL["stopped"] = str(e) if isinstance(e, SystemExit) else type(e).__name__
        finish(PARTIAL, SECRETS, out)
        raise
    finally:
        cleanup()


if __name__ == "__main__":
    if len(sys.argv) > 2 and sys.argv[1] == "--as-user":
        print(json.dumps(OPS[sys.argv[2]](*sys.argv[3:])))
    else:
        run()
