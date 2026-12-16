#!/usr/bin/env python3
"""G-import-1M driver: the offline import ladder at 1M on real data,
Lodestar unprivileged and with no network. Prints one JSON object of
aggregates on stdout; raw logs stay in WORK/logs and are never reported.

Run it as root inside new network and mount namespaces (README step 3):

  unshare --net --mount --propagation private \\
    python3 -I pilot.py --bin BIN --work W --user lodestar-pilot \\
      --kind bitmagnet --pg-socket SOCKDIR --pg-password-file PWFILE
  ... --kind magnetico --source FILE          (arm 2)
  ... --inspect-only ...                      (just `import inspect`)

The driver stays root only for what needs it: bringing up `lo`, two
read-only bind mounts, copying the password, reading /proc and dropping the
page cache. Every `lodestar` command runs as --user through setpriv, with
no groups, no capabilities and no_new_privs. There is no PUID/PGID or
LODESTAR_ALLOW_ROOT anywhere.

Steps (README "What the driver does"):
  preflight  root; a network namespace holding only lo (brought up here);
             a mount namespace of its own; an unprivileged user with no
             groups; an empty work folder, given to that user
  init       start once on a fresh data folder, set the admin password,
             stop. Default config and filter packs: no synthetic rules or
             blocklist, whose words would come from real names
  backup0    `lodestar backup` of the empty store
  inspect    `lodestar import inspect` (also proves the user reaches the
             source)
  write      `import start --limit N`; SIGINT once the job's live progress
             passes --pause-at, so it pauses at a committed batch; then
             `import resume 1 --limit <N - read>`. Write time is the two
             legs; the gap between them is reported, not counted
  drain      start the server; time from launch until searchable ==
             stored and the index lag is 0 (a --limit job ends paused,
             never `complete`); RSS sampled every 0.25 s for the peak
  idle, cold, load, insights, backup1 + restore: as smoke.py
  remove     cancel job 1 (remove refuses a job that can still read);
             job 2 is overlap.py's file, 500 of job 1's hashes and 500
             made-up ones; `import remove 1 --yes`; check by membership,
             store and `hash:` search
"""
import argparse
import fcntl
import json
import os
import platform
import pwd
import random
import re
import shutil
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
STARTED = now()
PARTIAL = smoke.PARTIAL
RUNNING = smoke.RUNNING
SECRETS = set()  # the query mix's tokens and queries, once known
WORK = [None]
MOUNTS = set()  # the driver's read-only bind mounts, never chowned into
HEX = re.compile(r"[0-9a-fA-F]{40}")
WITHHELD = "[withheld]"


class Stop(SystemExit):
    """A stop rule fired: the README says what to do next."""


def check_deadline(step):
    if now() - STARTED > LIMITS["run"]:
        raise Stop("STOP: the whole run passed %d h before step %s" % (LIMITS["run"] // 3600, step))


# ---------------------------------------------------------------- privileges

def setpriv(uid, gid):
    return ["setpriv", "--reuid=%d" % uid, "--regid=%d" % gid, "--clear-groups",
            "--no-new-privs", "--bounding-set=-all", "--inh-caps=-all", "--"]


def user_ids(name):
    """(uid, gid) of an unprivileged user with no supplementary groups and
    no login shell; anything else stops the run."""
    pw = pwd.getpwnam(name)
    if pw.pw_uid == 0 or pw.pw_gid == 0:
        raise Stop("STOP: --user %s is root or in group 0" % name)
    if sorted(set(os.getgrouplist(name, pw.pw_gid))) != [pw.pw_gid]:
        raise Stop("STOP: --user %s has supplementary groups" % name)
    if not pw.pw_shell.endswith(("nologin", "false")):
        raise Stop("STOP: --user %s has a login shell" % name)
    return pw.pw_uid, pw.pw_gid


def own(path, uid, gid):
    """Gives `path` and everything under it to the pilot user, so files the
    root driver made or copied (an SQLite -shm from a read, a restored
    backup) never stop the unprivileged binary."""
    os.lchown(path, uid, gid)
    for root, dirs, files in os.walk(path):
        # A bind mount on the same file system isn't an os.path.ismount
        # one, so the driver's own mounts are skipped by path.
        dirs[:] = [d for d in dirs if os.path.join(root, d) not in MOUNTS]
        for n in dirs + files:
            os.lchown(os.path.join(root, n), uid, gid)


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
    and a mount namespace of its own (both made by `unshare`)."""
    if interfaces() != ["lo"]:
        raise Stop("STOP: not in an empty network namespace (run under `unshare --net`)")
    # `unshare` without --fork execs the driver, so its parent (the shell)
    # is still in the old namespaces.
    if os.readlink("/proc/self/ns/mnt") == os.readlink("/proc/%d/ns/mnt" % os.getppid()):
        raise Stop("STOP: not in a mount namespace of its own (run under `unshare --mount`)")
    for k in list(os.environ):
        if k.lower() in ("http_proxy", "https_proxy", "all_proxy", "no_proxy"):
            del os.environ[k]
    lo_up()


def bind_ro(src, dst):
    """A read-only bind mount, in this process's own mount namespace only:
    nothing changes on the host, and the namespace goes when the driver
    exits."""
    os.makedirs(dst, exist_ok=True)
    MOUNTS.add(os.path.abspath(dst))
    subprocess.run(["mount", "--bind", src, dst], check=True)
    subprocess.run(["mount", "-o", "remount,bind,ro", dst], check=True)


# -------------------------------------------------------------------- report

def scrub(obj, secrets):
    """Replaces any string (key or value) that carries an info hash (40 hex
    digits or more) or equals one of `secrets` (the query mix's tokens and
    queries) with WITHHELD. Returns (clean, how many were withheld). The
    driver never puts names or hashes in the report; this is the backstop."""
    n = [0]
    low = {s.lower() for s in secrets}

    def bad(s):
        return bool(HEX.search(s)) or s.lower() in low

    def walk(x):
        if isinstance(x, dict):
            out = {}
            for k, v in x.items():
                if isinstance(k, str) and bad(k):
                    n[0] += 1
                    k = "%s_%d" % (WITHHELD, n[0])
                out[k] = walk(v)
            return out
        if isinstance(x, (list, tuple)):
            return [walk(v) for v in x]
        if isinstance(x, str) and bad(x):
            n[0] += 1
            return WITHHELD
        return x

    return walk(obj), n[0]


def inspect_summary(out):
    """The parts of `import inspect --json` a report may carry: the adapter,
    the row count and whether it was counted, and the space check. Not the
    dataset or schema digests."""
    keep = ("source", "rows", "rows_counted", "enough_space", "bytes_per_torrent",
            "bytes_needed", "bytes_free", "existing_job")
    return {k: out.get(k) for k in keep}


def refusal_label(stderr):
    """The `[label]` a source refusal ends with, or None. Only the label is
    reported: the message around it can name a path."""
    m = re.findall(r"\[([a-z][a-z0-9_]*)\]", stderr)
    return m[-1] if m else None


def machine():
    """Facts about this machine for the report: no names or paths."""
    cpu = None
    try:
        with open("/proc/cpuinfo") as f:
            cpu = next((l.split(":", 1)[1].strip() for l in f if l.startswith("model name")), None)
        with open("/proc/meminfo") as f:
            mem = int(re.search(r"MemTotal:\s+(\d+) kB", f.read()).group(1)) * 1024
    except (OSError, AttributeError):
        mem = None
    return {"nproc": os.cpu_count(), "cpu": cpu, "mem_bytes": mem, "kernel": platform.release(),
            "python": platform.python_version(), "sqlite": sqlite3.sqlite_version}


def job_counters(st):
    """The counters of `import status <job> --json` (a list or one job)."""
    return (st[0] if isinstance(st, list) else st)["counters"]


# ------------------------------------------------------------------- lodestar

class Pilot(smoke.Lodestar):
    """smoke.Lodestar, with every command run as the pilot user through
    setpriv, a time limit on each, and the work folder given to that user
    first. RSS, sizes and the page cache stay with the root driver."""

    def __init__(self, binary, data, logdir, uid, gid, work):
        super().__init__(binary, data, logdir)
        self.uid, self.gid, self.work = uid, gid, work
        self.env = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "HOME": work, "LANG": "C.UTF-8",
                    "LODESTAR_DATA_DIR": data, "LODESTAR_HTTP_BIND": "127.0.0.1:%d" % PORT,
                    "LODESTAR_DHT_ENABLED": "false", "LODESTAR_SCRAPE_ENABLED": "false"}
        self.prefix = setpriv(uid, gid)

    def own(self):
        own(self.work, self.uid, self.gid)

    def cli(self, *args, check=True, limit=None):
        self.own()
        t = now()
        try:
            r = subprocess.run(self.prefix + [self.bin, *args], env=self.env, capture_output=True,
                               text=True, timeout=limit or LIMITS["cli"])
        except subprocess.TimeoutExpired:
            raise Stop("STOP: lodestar %s passed its %d s limit" % (args[0], limit or LIMITS["cli"]))
        dt = now() - t
        self.n += 1
        with open(os.path.join(self.logdir, "cli-%02d-%s.log" % (self.n, args[0])), "w") as f:
            f.write(r.stdout + "\n--- stderr\n" + r.stderr)
        if check and r.returncode != 0:
            raise Stop("STOP: lodestar %s exited %d (label %s; log %s)"
                       % (" ".join(a for a in args[:2]), r.returncode, refusal_label(r.stderr),
                          "cli-%02d" % self.n))
        return r, dt

    def popen(self, *args, stdout, stderr):
        self.own()
        p = subprocess.Popen(self.prefix + [self.bin, *args], env=self.env,
                             stdout=stdout, stderr=stderr)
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
        self.n += 1
        self.log = os.path.join(self.logdir, "serve-%02d.log" % self.n)
        self.launched = t = now()
        with open(self.log, "w") as log:
            self.proc = self.popen("serve", stdout=log, stderr=subprocess.STDOUT)
        while True:
            if self.proc.poll() is not None:
                raise Stop("STOP: the server exited (log serve-%02d)" % self.n)
            try:
                urllib.request.urlopen(BASE + "/healthz", timeout=1).read()
                break
            except Exception:
                time.sleep(0.02)
            if now() - t > LIMITS["healthz"]:
                raise Stop("STOP: the server didn't answer /healthz in %d s" % LIMITS["healthz"])
        return now() - t


class Sampler:
    """Peak RSS of the server while it runs, every 0.25 s, from /proc."""

    def __init__(self, ls):
        self.ls, self.peak, self.done = ls, {"child": 0, "total": 0, "anon": 0}, threading.Event()
        self.t = threading.Thread(target=self.run, daemon=True)
        self.t.start()

    def run(self):
        while not self.done.wait(0.25):
            try:
                child, total, anon, _ = self.ls.rss()
            except (SystemExit, OSError, AttributeError, TypeError):
                continue  # the child isn't up yet, or is going
            for k, v in (("child", child), ("total", total), ("anon", anon)):
                self.peak[k] = max(self.peak[k], v)

    def stop(self):
        self.done.set()
        self.t.join()
        return self.peak


def drain(ls, deadline):
    """Launch → searchable == stored and lag 0, with the RSS peak."""
    s = Sampler(ls)
    searchable, _, stats = ls.drain(ls.launched, deadline=deadline)
    peak = s.stop()
    if searchable is None:
        raise Stop("STOP: the index didn't drain within %d s" % deadline)
    return searchable, stats, peak


def store_names(db):
    """Every stored torrent's decoded name: the query mix's tokens. Held in
    memory only."""
    c = sqlite3.connect("file:%s?mode=ro" % db, uri=True)
    names = [r[0] for r in c.execute("SELECT name FROM torrents")]
    c.close()
    return names


HIDDEN = 1 << 11  # flags::HIDDEN: a filter rule hides it from search


def visible(db, hashes):
    """The hashes among `hashes` whose stored row a filter rule doesn't hide:
    a hidden row is stored and indexed, but search leaves it out, so only
    these can prove anything by a `hash:` search."""
    c = sqlite3.connect("file:%s?mode=ro" % db, uri=True)
    hidden = {bytes(r[0]).hex() for r in c.execute(
        "SELECT info_hash FROM torrents WHERE flags & ?", (HIDDEN,))}
    c.close()
    return sorted(h for h in hashes if h not in hidden)


def secrets_of(qs):
    out = set()
    for _, q in qs:
        out.add(q)
        for t in re.split(r"[^\w]+", q):
            if len(t) >= 3 and not t.isdigit():
                out.add(t)
    return out - {"ext", "size", "files", "file", "flac", "mkv", "largest", "discovered"}


# ---------------------------------------------------------------------- steps

def write_legs(ls, src, limit, pause_at, logs):
    """`import start --limit`, SIGINT past `pause_at`, then `import resume`.
    Returns the report's `import` block."""
    out1 = open(os.path.join(logs, "write-leg1.json"), "w")
    err1 = open(os.path.join(logs, "write-leg1.log"), "w")
    t1 = now()
    p = ls.popen("import", "start", *src, "--limit", str(limit), "--json", stdout=out1, stderr=err1)
    signalled = None
    while p.poll() is None:
        if now() - t1 > LIMITS["write"]:
            p.kill()
            raise Stop("STOP: leg 1 passed its %d s limit" % LIMITS["write"])
        time.sleep(PAUSE_POLL_S)
        if signalled is None:
            r, _ = ls.cli("import", "status", "1", "--json", check=False)
            try:
                read = job_counters(json.loads(r.stdout))["read"]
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
    with open(os.path.join(logs, "write-leg1.json")) as f:
        o1 = json.load(f)
    if signalled is None or o1["ended"] != "paused":
        raise Stop("STOP: leg 1 ended %r without the planned pause" % o1["ended"])
    read1 = o1["counters"]["read"]
    if read1 >= limit:
        raise Stop("STOP: leg 1 reached the limit before the SIGINT paused it")
    t2 = now()
    gap = t2 - t1 - leg1
    r, leg2 = ls.cli("import", "resume", "1", *src, "--limit", str(limit - read1), "--json",
                     limit=LIMITS["write"])
    o2 = json.loads(r.stdout)
    if o2["ended"] != "paused":
        raise Stop("STOP: leg 2 ended %r (the source ran out before the limit?)" % o2["ended"])
    st, _ = ls.cli("import", "status", "1", "--json")
    job = (lambda s: s[0] if isinstance(s, list) else s)(json.loads(st.stdout))
    write = leg1 + leg2
    return {
        "limit": limit, "pause_at": pause_at, "sigint": signalled,
        "leg1": {"s": round(leg1, 3), "this_run": o1["this_run"], "findings": o1["findings"]},
        "leg2": {"s": round(leg2, 3), "this_run": o2["this_run"], "findings": o2["findings"]},
        "gap_s": round(gap, 3), "write_s": round(write, 3),
        "counters": job["counters"], "phase": job["phase"], "control": job["control"],
        "read": job["counters"]["read"], "overshoot": job["counters"]["read"] - limit,
        "write_per_s": round(job["counters"]["read"] / write, 1),
    }


def bench_files(root="/etc/lodestar-bench"):
    """Every regular file under the bench loop's folder (its key among
    them), listed as root; the pilot user must be able to read none."""
    return [os.path.join(r, f) for r, _, fs in os.walk(root) for f in fs
            if os.path.isfile(os.path.join(r, f))]


def preflight(a):
    if os.geteuid() != 0:
        raise Stop("STOP: the driver runs as root (it drops privileges for lodestar)")
    isolated()
    uid, gid = user_ids(a.user)
    work = os.path.abspath(a.work)
    os.makedirs(work, exist_ok=True)
    if os.listdir(work):
        raise Stop("STOP: WORK isn't empty")
    os.chmod(work, 0o700)
    os.lchown(work, uid, gid)
    for f in bench_files():
        probe = subprocess.run(setpriv(uid, gid) + ["head", "-c", "1", f],
                               capture_output=True, env={"PATH": "/usr/bin:/bin"})
        if probe.returncode == 0:
            raise Stop("STOP: the pilot user can read a file under /etc/lodestar-bench")
    probe = subprocess.run(setpriv(uid, gid) + [os.path.abspath(a.bin), "--version"],
                           capture_output=True, env={"PATH": "/usr/bin:/bin"})
    if probe.returncode != 0:
        raise Stop("STOP: the pilot user can't run the binary")
    return uid, gid, work


def source_args(a, work, uid, gid):
    """Binds the source read-only into WORK and returns the import flags.
    The password is copied to a mode-600 file the pilot user owns."""
    if a.kind == "bitmagnet":
        sock = os.path.join(work, "pgsock")
        bind_ro(a.pg_socket, sock)
        pw = os.path.join(work, "reader_pw")
        fd = os.open(pw, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with open(a.pg_password_file, "rb") as f, os.fdopen(fd, "wb") as o:
            o.write(f.read())
        os.lchown(pw, uid, gid)
        return ["--source", "bitmagnet", "--host", sock, "--password-file", pw,
                "--allow-plaintext-loopback"]
    src = os.path.join(work, "src")
    bind_ro(os.path.dirname(os.path.abspath(a.source)), src)
    return ["--source", "magnetico", "--path", os.path.join(src, os.path.basename(a.source))]


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--work", required=True)
    ap.add_argument("--user", required=True)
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

    R = PARTIAL
    R |= {"kind": a.kind, "machine": machine(), "limits_s": LIMITS}
    uid, gid, work = preflight(a)
    WORK[0] = work
    data, logs = os.path.join(work, "data"), os.path.join(work, "logs")
    os.makedirs(logs)
    db = os.path.join(data, "lodestar.db")
    src = source_args(a, work, uid, gid)
    ls = Pilot(a.bin, data, logs, uid, gid, work)
    R["free_bytes_at_start"] = shutil.disk_usage(work).free

    # init: start once, set up, stop. Default config, no rules.
    R["cold_start_empty_s"] = round(ls.start(), 3)
    ls.login()
    time.sleep(5)
    R["rss_empty_idle"] = ls.rss()
    ls.stop()
    empty_store, _, empty_counts = smoke.store_sizes(db)
    R["empty"] = dict(smoke.data_sizes(data), store=empty_store, counts=empty_counts)

    # inspect: proves the user reaches the source, and what it is
    r, dt = ls.cli("import", "inspect", *src, "--json", check=False, limit=LIMITS["inspect"])
    R["inspect"] = {"s": round(dt, 3), "exit": r.returncode, "label": refusal_label(r.stderr)}
    if r.returncode == 0:
        R["inspect"] |= inspect_summary(json.loads(r.stdout))
    if a.inspect_only or r.returncode != 0:
        if r.returncode != 0 and not a.inspect_only:
            raise Stop("STOP: inspect refused the source (label %s)" % R["inspect"]["label"])
        return R

    # backup0
    check_deadline("backup0")
    _, dt = ls.cli("backup", "--to", os.path.join(work, "backup0"), limit=LIMITS["backup"])
    R["backup_pre"] = {"s": round(dt, 3), "bytes": smoke.du(os.path.join(work, "backup0"))}

    # write: two legs around one SIGINT
    check_deadline("write")
    R["import"] = imp = write_legs(ls, src, a.limit, a.pause_at, logs)
    R["after_import_offline"] = smoke.data_sizes(data)

    # drain
    check_deadline("drain")
    st = ls.start()
    ls.login()
    searchable, stats, peak = drain(ls, LIMITS["drain"])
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
    q = ls.get("/api/v1/filters/queue")
    R["review_queue"] = {k: (len(v) if isinstance(v, list) else v) for k, v in q.items()}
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
    store, per, counts = smoke.store_sizes(db)
    c = sqlite3.connect("file:%s?mode=ro" % db, uri=True)
    counts["flagged"] = c.execute(
        "SELECT count(*) FROM torrents WHERE flags & ?", (1 << 13,)).fetchone()[0]
    counts["hidden"] = c.execute(
        "SELECT count(*) FROM torrents WHERE flags & ?", (HIDDEN,)).fetchone()[0]
    counts["filter_hits_by_action"] = dict(c.execute(
        "SELECT action, count(*) FROM filter_hits GROUP BY action"))
    c.close()
    sizes = smoke.data_sizes(data)
    R["sizes"] = dict(sizes, store=store, counts=counts,
                      top_objects=dict(sorted(per.items(), key=lambda kv: -kv[1])[:12]))
    stored = counts["torrents"]
    e = R["empty"]
    R["bytes_per_record"] = {
        "basis": stored,
        "sqlite_tables": round((store["tables"] - empty_store["tables"]) / stored, 1),
        "sqlite_indexes": round((store["indexes"] - empty_store["indexes"]) / stored, 1),
        "provenance": round((store["provenance"] - empty_store["provenance"]) / stored, 1),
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
    qs = smoke.queries(store_names(db), random.Random(20261216))
    SECRETS.update(secrets_of(qs))
    for _, qq in qs[:50]:
        ls.search(qq)
    R["load_1client"] = smoke.load(ls, qs, a.load_secs, threads=1)
    R["load"] = smoke.load(ls, qs, a.load_secs)
    R["load_insights_1s"] = smoke.load(ls, qs, a.load_secs, insights_every=1.0)
    R["rss_after_load"] = ls.rss()
    ls.stop()

    # backup1 + restore
    check_deadline("backup1")
    _, dt = ls.cli("backup", "--to", os.path.join(work, "backup1"), limit=LIMITS["backup"])
    R["backup_post"] = {"s": round(dt, 3), "bytes": smoke.du(os.path.join(work, "backup1"))}
    rdata = os.path.join(work, "restore")
    os.makedirs(os.path.join(work, "logs-restore"))
    rl = Pilot(a.bin, rdata, os.path.join(work, "logs-restore"), uid, gid, work)
    (b1,) = os.listdir(os.path.join(work, "backup1"))
    b1 = os.path.join(work, "backup1", b1)
    t = now()
    os.makedirs(rdata, mode=0o700)
    for fn in os.listdir(b1):
        if fn != "README.txt":
            shutil.copy2(os.path.join(b1, fn), rdata)
    copy_s = now() - t
    rl.cli("reindex", limit=LIMITS["restore"])
    st = rl.start()
    rl.login()
    searchable, rstats, rpeak = drain(rl, LIMITS["restore"])
    R["restore"] = {"copy_s": round(copy_s, 3), "start_s": round(st, 3),
                    "total_to_searchable_s": round(now() - t, 3),
                    "searchable": rstats["searchable_torrents"], "stored": rstats["stored_torrents"],
                    "rss_peak": rpeak}
    rl.stop()
    shutil.rmtree(rdata)
    shutil.rmtree(os.path.join(work, "backup0"))

    # remove: cancel job 1, job 2 overlaps 500 of its hashes, remove job 1
    check_deadline("remove")
    ls.cli("import", "cancel", "1")
    m1 = smoke.membership(db, 1)
    shared = random.Random(11).sample(sorted(m1), 500)
    ofile = os.path.join(work, "overlap.sqlite3")
    overlap.write(ofile, [bytes.fromhex(h) for h in shared], 500)
    r, dt = ls.cli("import", "start", "--source", "magnetico", "--path", ofile, "--json")
    out = json.loads(r.stdout)
    job2 = out["job"]
    R["overlap_import"] = {"s": round(dt, 3), "counters": out["counters"]}
    ls.start()
    ls.login()
    if ls.drain(ls.launched, expect_job=job2, deadline=LIMITS["drain"])[1] is None:
        raise Stop("STOP: job 2 didn't complete")
    before = ls.get("/api/v1/stats")["stored_torrents"]
    ls.stop()
    m1, m2 = smoke.membership(db, 1), smoke.membership(db, job2)
    only1, kept, both = sorted(m1 - m2), sorted(m2), sorted(m1 & m2)
    # Search samples come from rows no rule hides, before the removal.
    vis1, vis_both = visible(db, only1), visible(db, both)
    vis_new = visible(db, sorted(set(kept) - set(both)))
    r, dt = ls.cli("import", "remove", "1", "--yes", "--json", limit=LIMITS["remove"])
    R["remove"] = {"s": round(dt, 3), "report": json.loads(r.stdout), "stored_before": before,
                   "job1_members": len(m1), "job2_members": len(m2), "shared_members": len(both)}
    ls.start()
    ls.login()
    searchable, stats, _ = drain(ls, LIMITS["remove"])
    ck = {"stored_after": stats["stored_torrents"], "searchable_after": stats["searchable_torrents"],
          "expected_after": len(kept), "reindex_s": round(searchable, 3)}
    c = sqlite3.connect("file:%s?mode=ro" % db, uri=True)
    present = {bytes(x[0]).hex() for x in c.execute("SELECT info_hash FROM torrents")}
    ck["job1_membership_rows_left"] = c.execute(
        "SELECT count(*) FROM import_membership WHERE job = 1").fetchone()[0]
    ck["job2_membership_rows"] = c.execute(
        "SELECT count(*) FROM import_membership WHERE job = ?", (job2,)).fetchone()[0]
    ck["import_quality_rows"] = c.execute("SELECT count(*) FROM import_quality").fetchone()[0]
    c.close()
    ck["job1_only_left_in_store"] = sum(1 for h in only1 if h in present)
    ck["job2_missing_from_store"] = sum(1 for h in kept if h not in present)
    ck["hidden"] = {"job1_only": len(only1) - len(vis1), "shared": len(both) - len(vis_both),
                    "job2_new": len(kept) - len(both) - len(vis_new)}
    s1 = random.Random(7).sample(vis1, 50)
    s2 = random.Random(8).sample(vis_both, 25) + random.Random(9).sample(vis_new, 25)
    ck["job1_sample_found_by_search"] = sum(1 for h in s1 if ls.search("hash:" + h)[1]["hits"])
    ck["job2_sample_found_by_search"] = sum(1 for h in s2 if ls.search("hash:" + h)[1]["hits"])
    R["remove"]["check"] = ck
    ls.stop()
    os.remove(ofile)
    R["free_bytes_at_end"] = shutil.disk_usage(work).free
    R["run_s"] = round(now() - STARTED, 1)
    return R


def finish(R, secrets):
    clean, n = scrub(R, secrets)
    clean["withheld"] = n
    print(json.dumps(clean, indent=1, sort_keys=True, default=str))


if __name__ == "__main__":
    try:
        finish(main(), SECRETS)
    except BaseException as e:
        PARTIAL["stopped"] = str(e) if isinstance(e, SystemExit) else type(e).__name__
        finish(PARTIAL, SECRETS)
        raise
    finally:
        for p in RUNNING:
            if p.poll() is None:
                p.kill()
        for leftover in ("reader_pw", "overlap.sqlite3"):
            if WORK[0]:
                try:
                    os.remove(os.path.join(WORK[0], leftover))
                except OSError:
                    pass
