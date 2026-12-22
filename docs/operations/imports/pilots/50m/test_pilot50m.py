"""pilot50m.py's parts that need no server, root or network: the 50M
limits and floors, the RSS split's shared memory and line, source C's
checks, the legs and the cold start (with a fake server), the totals, the file-list mix, the
fields, the removal reads, the deletion, an `--as-user` read through a real
child, and the arguments. The 10M and 1M drivers' own tests cover the
parts this file reuses (`../10m/test_pilot10m.py`, `../10m/test_diag10m.py`,
`../1m/test_pilot.py`).
Run from this folder: python3 -m unittest test_pilot50m"""
import io
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
from unittest import mock

import pilot50m
import pilot10m
import pilot

GIB = 1 << 30
HERE = os.path.dirname(os.path.abspath(__file__))


def h(i):
    return bytes.fromhex("%040x" % (0xABC0000000 + i))


def store(path, rows, members, hidden=(), files=None, partial=()):
    """A store with the tables the reads use: torrents (id, info_hash, name,
    file_count, flags), torrent_files, import_membership."""
    files = files or {}
    c = sqlite3.connect(path)
    c.executescript(
        "CREATE TABLE torrents (id INTEGER PRIMARY KEY AUTOINCREMENT, info_hash BLOB NOT NULL"
        " UNIQUE, name TEXT NOT NULL, file_count INTEGER NOT NULL, flags INTEGER NOT NULL);"
        "CREATE TABLE torrent_files (torrent_id INTEGER PRIMARY KEY, data BLOB NOT NULL);"
        "CREATE TABLE import_membership (torrent_id INTEGER NOT NULL, job INTEGER NOT NULL,"
        " created INTEGER NOT NULL, PRIMARY KEY (torrent_id, job)) WITHOUT ROWID;"
        "CREATE INDEX import_membership_job ON import_membership (job);")
    for i in rows:
        flags = (pilot.HIDDEN if i in hidden else 0) | \
            (pilot10m.FILES_PARTIAL if i in partial else 0)
        fc = files.get(i, 1)
        c.execute("INSERT INTO torrents VALUES (?, ?, ?, ?, ?)", (i, h(i), "n%d" % i, fc, flags))
        if fc > 1:
            c.execute("INSERT INTO torrent_files VALUES (?, x'00')", (i,))
    for job, ids in members.items():
        c.executemany("INSERT INTO import_membership VALUES (?, ?, 1)", [(i, job) for i in ids])
    c.commit()
    c.close()


class Tmp(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d)


class Saved(unittest.TestCase):
    """Puts back what `configure` changes on the 1M and 10M modules."""

    def setUp(self):
        saved = (dict(pilot.LIMITS), pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0],
                 pilot10m.MIN_FREE, pilot10m.check_free, pilot10m.split, list(pilot50m.FREE_SEEN),
                 pilot.check_deadline, pilot.capped)

        def restore():
            pilot.LIMITS.clear()
            pilot.LIMITS.update(saved[0])
            pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0] = saved[1:4]
            pilot10m.MIN_FREE, pilot10m.check_free, pilot10m.split = saved[4:7]
            pilot50m.FREE_SEEN[:] = saved[7]
            pilot.check_deadline, pilot.capped = saved[8:]
        self.addCleanup(restore)


class Configure(Saved):
    def test_the_50m_limits_floor_and_split_replace_the_10m_ones(self):
        pilot50m.configure()
        self.assertEqual(pilot.LIMITS, pilot50m.LIMITS)
        self.assertEqual(pilot.MIN_FREE, 75 * GIB)
        self.assertEqual(pilot10m.MIN_FREE, 75 * GIB)
        self.assertIs(pilot.check_free, pilot50m.check_free)
        self.assertIs(pilot10m.check_free, pilot50m.check_free)
        self.assertIs(pilot10m.split, pilot50m.split)
        self.assertEqual(pilot.DEADLINE[0], pilot.STARTED + 40 * 3600 - 1800)

    def test_every_step_fits_the_runs_40_hours(self):
        self.assertEqual(pilot50m.LIMITS["run"], 40 * 3600 - 1800)
        self.assertLessEqual(max(pilot50m.LIMITS.values()), pilot50m.LIMITS["run"])
        self.assertEqual(pilot50m.PREFLIGHT_FREE, 380 * GIB)

    def test_until_still_caps_each_step(self):
        pilot50m.configure()
        pilot.DEADLINE[0] = pilot.now() + 100
        self.assertLessEqual(pilot.capped(pilot.LIMITS["drain"]), 100)
        pilot.DEADLINE[0] = pilot.now() - 1
        with self.assertRaises(pilot.Stop):
            pilot.check_deadline("write C")

    def test_the_disk_watch_stops_the_run_under_the_floor(self):
        pilot50m.FREE_SEEN[:] = [("drain A", 200 * GIB)]
        frees = iter([100 * GIB, 70 * GIB])  # no sample is taken after the trip
        trips, again = [], threading.Event()

        def on_trip():
            trips.append(1)
            if len(trips) == 3:
                again.set()
        w = pilot50m.DiskWatch("/", every=0.01, free=lambda p: next(frees),
                               on_trip=on_trip)
        self.addCleanup(w.stop)
        self.assertTrue(again.wait(10), "it signals at every tick until stopped: %r" % trips)
        self.assertEqual(w.tripped, "STOP: free space under 75 GiB during drain A")
        self.assertEqual([round(f / GIB) for _, f in pilot50m.FREE_SEEN], [200, 100, 70])
        saved = list(pilot50m.WATCH)
        self.addCleanup(lambda: pilot50m.WATCH.__setitem__(slice(None), saved))
        pilot50m.WATCH[:] = [w]
        self.assertEqual(pilot50m.tripped(), w.tripped)

    def test_a_tripped_watch_is_the_reported_stop(self):
        import io
        w = mock.Mock(tripped="STOP: free space under 75 GiB during write C")
        saved, part = list(pilot50m.WATCH), dict(pilot.PARTIAL)
        self.addCleanup(lambda: (pilot50m.WATCH.__setitem__(slice(None), saved),
                                 pilot.PARTIAL.clear(), pilot.PARTIAL.update(part)))

        def main(argv):
            pilot50m.WATCH[:] = [w]
            raise pilot.Stop("STOP: lodestar import exited -15 (label None; log 07)")
        buf = io.StringIO()
        with mock.patch.object(pilot50m, "main", main), \
                mock.patch.object(pilot, "cleanup", lambda: None), \
                self.assertRaises(pilot.Stop):
            pilot50m.run([], buf)
        self.assertEqual(json.loads(buf.getvalue())["stopped"], w.tripped)
        w.stop.assert_called_once()

    def test_terminate_signals_the_drivers_groups_and_the_pilot_user(self):
        sent = []
        p, exited = mock.Mock(pid=4321, returncode=None), mock.Mock(pid=4322, returncode=0)
        with mock.patch.object(pilot, "RUNNING", [exited, p]), \
                mock.patch.object(pilot, "PILOT_UID", [999]), \
                mock.patch.object(pilot, "user_pids", lambda uid: [77, 78]), \
                mock.patch.object(pilot50m.os, "getpgid", lambda pid: pid), \
                mock.patch.object(pilot50m.os, "killpg", lambda g, s: sent.append(("group", g, s))), \
                mock.patch.object(pilot50m.os, "kill", lambda q, s: sent.append(("pid", q, s))):
            pilot50m.terminate()
        T = pilot50m.signal.SIGTERM
        self.assertEqual(sent, [("group", 4321, T), ("pid", 77, T), ("pid", 78, T)])

    def test_the_floor_stops_names_its_size_and_records_what_it_saw(self):
        pilot50m.FREE_SEEN.clear()
        with mock.patch.object(pilot, "free_bytes", lambda p: 100 * GIB):
            self.assertEqual(pilot50m.check_free("/", "write C"), 100 * GIB)
            with self.assertRaisesRegex(pilot.Stop, "under 380 GiB before step preflight"):
                pilot50m.check_free("/", "preflight", 380 * GIB)
        with mock.patch.object(pilot, "free_bytes", lambda p: 74 * GIB):
            with self.assertRaisesRegex(pilot.Stop, "under 75 GiB before step drain A"):
                pilot50m.check_free("/", "drain A")
        self.assertEqual(pilot50m.free_low(), {"gib": 74, "step": "drain A"})
        self.assertIsNone(pilot50m.free_low([]))

    def test_the_disk_watch_records_between_the_checks(self):
        pilot50m.FREE_SEEN[:] = [("drain C", 200 * GIB)]
        frees = iter([150 * GIB, 90 * GIB, 120 * GIB])
        seen = []

        def free(path):
            try:
                return next(frees)
            except StopIteration:
                seen.append(1)
                raise OSError("done")
        w = pilot50m.DiskWatch("/", every=0.01, free=free)
        deadline = pilot.now() + 10
        while not seen and pilot.now() < deadline:
            pilot50m.time.sleep(0.01)
        w.stop()
        self.assertEqual(pilot50m.free_low(), {"gib": 90, "step": "during drain C"})
        self.assertEqual({s for s, _ in pilot50m.FREE_SEEN}, {"drain C", "during drain C"})


class Split(Saved):
    def test_the_line_is_anon_plus_shmem_of_supervisor_and_child(self):
        sup = {"VmRSS": 10, "RssAnon": 6, "RssFile": 3, "RssShmem": 1, "VmHWM": 11}
        ch = {"VmRSS": 1000, "RssAnon": 400, "RssFile": 580, "RssShmem": 20, "VmHWM": 1200}
        s = pilot50m.split(sup, ch)
        self.assertEqual((s["total_anon"], s["total_shmem"], s["line"]), (406, 21, 427))
        self.assertEqual((s["total_file"], s["child_shmem"], s["sup_shmem"]), (583, 20, 1))

    def test_the_10m_sampler_uses_it_once_configured(self):
        pilot50m.configure()
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        for pid, ppid, shm in ((10, 1, 2), (11, 10, 30)):
            os.makedirs(os.path.join(d, str(pid)))
            with open(os.path.join(d, str(pid), "status"), "w") as f:
                f.write("VmHWM:\t9 kB\nVmRSS:\t8 kB\nRssAnon:\t4 kB\nRssFile:\t1 kB\n"
                        "RssShmem:\t%d kB\n" % shm)
            with open(os.path.join(d, str(pid), "stat"), "w") as f:
                f.write("%d (x) S %d 0\n" % (pid, ppid))
        ls = mock.Mock()
        ls.proc.pid = 10
        s = pilot10m.rss_split(ls, proc=d)
        self.assertEqual(s["line"], (4 + 4 + 2 + 30) * 1024)


class SourceC(Tmp):
    def db(self, wal=False, name="c.sqlite3"):
        p = os.path.join(self.d, name)
        c = sqlite3.connect(p)
        c.execute("PRAGMA journal_mode = %s" % ("WAL" if wal else "DELETE"))
        c.execute("CREATE TABLE t (x)")
        c.commit()
        c.close()
        for s in ("-wal", "-shm"):
            if os.path.exists(p + s):
                os.unlink(p + s)
        return p

    def test_a_rollback_file_with_nothing_beside_it_passes(self):
        self.assertEqual(pilot50m.c_checks(self.db()), {"write_version": 1, "read_version": 1})

    def test_wal_mode_is_a_stop(self):
        with self.assertRaisesRegex(pilot.Stop, "WAL mode"):
            pilot50m.c_checks(self.db(wal=True))

    def test_a_wal_or_journal_file_beside_it_is_a_stop(self):
        p = self.db()
        for s in ("-wal", "-journal"):
            open(p + s, "w").close()
            with self.assertRaisesRegex(pilot.Stop, "a %s file" % s):
                pilot50m.c_checks(p)
            os.unlink(p + s)

    def test_a_link_or_another_kind_of_file_is_a_stop(self):
        p = self.db()
        link = os.path.join(self.d, "link")
        os.symlink(p, link)
        with self.assertRaisesRegex(pilot.Stop, "regular file"):
            pilot50m.c_checks(link)
        other = os.path.join(self.d, "other")
        with open(other, "wb") as f:
            f.write(b"x" * 200)
        with self.assertRaisesRegex(pilot.Stop, "isn't an SQLite file"):
            pilot50m.c_checks(other)

    def test_access_must_be_read_only(self):
        ok = {"read": True, "write": False, "dir_write": False, "dir_list": False}
        self.assertEqual(pilot50m.c_access_ok(dict(ok)), ok)
        with self.assertRaisesRegex(pilot.Stop, "can't read"):
            pilot50m.c_access_ok(dict(ok, read=False))
        for k, msg in (("write", "write source C$"), ("dir_write", "write source C's folder"),
                       ("dir_list", "list source C's folder")):
            with self.assertRaisesRegex(pilot.Stop, msg):
                pilot50m.c_access_ok(dict(ok, **{k: True}))
        with self.assertRaises(pilot.Stop):  # a missing answer isn't a "no"
            pilot50m.c_access_ok({"read": True})

    def test_the_access_read_reports_what_this_user_can_do(self):
        p = self.db()
        acc = pilot50m.op_c_access(p)
        self.assertTrue(acc["read"])
        self.assertTrue(acc["dir_list"])  # its own temporary folder
        self.assertEqual(pilot50m.op_c_access(os.path.join(self.d, "none"))["read"], False)

    @unittest.skipIf(os.geteuid() == 0, "root bypasses file modes")
    def test_a_read_only_file_in_a_traverse_only_folder(self):
        sub = os.path.join(self.d, "sub")
        os.mkdir(sub)
        p = os.path.join(sub, "c")
        with open(p, "w") as f:
            f.write("x")
        os.chmod(p, 0o444)
        os.chmod(sub, 0o111)
        self.addCleanup(os.chmod, sub, 0o755)
        self.assertEqual(pilot50m.op_c_access(p),
                         {"read": True, "write": False, "dir_write": False, "dir_list": False})


class Fake:
    """A server and CLI with canned answers, recording what was called."""

    def __init__(self, ended="done"):
        self.calls, self.ended, self.data = [], ended, "/nowhere"
        self.launched = pilot.now()

    def cli(self, *args, check=True, limit=None):
        self.calls.append(("cli",) + args[:2])
        r = mock.Mock()
        if args[:2] == ("import", "start"):
            r.stdout = json.dumps({"job": 3, "ended": self.ended, "refusal": None,
                                   "this_run": {"batches": 1, "records": 900},
                                   "findings": {"no_info": 5},
                                   "counters": {"read": 900, "new": 300, "merged": 600}})
            return r, 90.0
        r.stdout = json.dumps([{"phase": "indexing", "control": "running",
                                "counters": {"read": 900, "new": 300, "merged": 600}}])
        return r, 0.1

    def start(self):
        self.calls.append(("start",))
        return 1.5

    def login(self):
        pass

    def stop(self):
        self.calls.append(("stop",))


def fake_proc(d, procs):
    """A /proc with `procs`: (pid, ppid, utime ticks, stime ticks)."""
    for pid, ppid, utime, stime in procs:
        os.makedirs(os.path.join(d, str(pid)), exist_ok=True)
        with open(os.path.join(d, str(pid), "stat"), "w") as f:
            f.write("%d (lode star) x) S %d 1 1 0 -1 0 0 0 0 0 %d %d 20 0 1 0\n"
                    % (pid, ppid, utime, stime))


class Progressing:
    """A server for the drain sampler: `/api/v1/stats` answers in turn."""
    proc = type("P", (), {"pid": 10})

    def __init__(self, stats):
        self.stats = list(stats)
        self.launched = pilot.now()

    def req(self, path, body=None, timeout=60):
        v = self.stats.pop(0) if len(self.stats) > 1 else self.stats[0]
        if isinstance(v, BaseException):
            raise v
        return io.BytesIO(json.dumps(v).encode())


def stats(searchable):
    return {"stored_torrents": 1000, "searchable_torrents": searchable, "index_lag_s": 2}


class Drain(Tmp):
    def lines(self):
        with open(os.path.join(self.d, pilot50m.DRAIN_SAMPLES)) as f:
            return [json.loads(x) for x in f]

    def test_the_tree_is_the_server_and_everything_under_it(self):
        proc = os.path.join(self.d, "proc")
        fake_proc(proc, [(10, 1, 100, 20), (11, 10, 300, 40), (12, 11, 5, 0), (13, 1, 999, 9)])
        self.assertEqual(pilot50m.tree_cpu_s(10, proc), 465 / pilot50m.diag10m.CLK_TCK)
        with self.assertRaises(OSError):
            pilot50m.tree_cpu_s(99, proc)

    def test_each_sample_records_cpu_and_progress_on_its_own_line(self):
        proc = os.path.join(self.d, "proc")
        path = os.path.join(self.d, pilot50m.DRAIN_SAMPLES)
        fake_proc(proc, [(10, 1, 100, 0), (11, 10, 100, 0)])
        s = pilot50m.DrainSampler(Progressing([stats(100), OSError(), stats(400)]), "A", path,
                                  1.0, proc)
        s.sample()
        fake_proc(proc, [(11, 10, 300, 0)])
        s.sample()
        s.sample()
        a, b, c = self.lines()
        tck = pilot50m.diag10m.CLK_TCK
        self.assertEqual((a["drain"], a["cpu_s"], a["searchable"], a["stored"], a["lag_s"]),
                         ("A", round(200 / tck, 2), 100, 1000, 2))
        self.assertRegex(a["utc"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        self.assertEqual(b["cpu_s"], round(400 / tck, 2))  # stats failed: CPU still kept
        self.assertNotIn("searchable", b)
        self.assertIn("t_s", b)
        self.assertEqual((c["searchable"], s.errors, s.samples), (400, 1, 3))

    def test_the_series_keeps_the_end_of_a_drain_that_stops(self):
        ls = Progressing([stats(100)])
        ls.proc = None  # the server gone: progress is still written
        path = os.path.join(self.d, pilot50m.DRAIN_SAMPLES)

        def stop():
            # Wait for the thread's own first sample, then change the answer:
            # only the sample taken after the drain can see it (every=1000).
            end = time.monotonic() + 30
            while not (os.path.exists(path) and os.path.getsize(path)):
                if time.monotonic() > end:
                    raise AssertionError("no first sample")
                time.sleep(0.01)
            ls.stats = [stats(999)]
            raise pilot.Stop("STOP: the index didn't drain")
        with self.assertRaises(pilot.Stop):
            pilot50m.sampled_drain(ls, "A", self.d, 1000.0, stop)
        last = self.lines()[-1]
        self.assertEqual((last["cpu_s"], last["searchable"]), (None, 999))

    def test_cpu_and_time_are_read_together_after_a_slow_stats_answer(self):
        proc = os.path.join(self.d, "proc")
        fake_proc(proc, [(10, 1, 100, 0)])
        clock = [500.0]

        class Slow(Progressing):
            def req(self, path, body=None, timeout=60):
                clock[0] += 10
                fake_proc(proc, [(10, 1, 700, 0)])
                return super().req(path, body, timeout)
        ls = Slow([stats(1)])
        ls.launched = 500.0
        with mock.patch.object(pilot50m, "now", lambda: clock[0]), \
                mock.patch.object(pilot50m.rebuild10m, "now", lambda: clock[0]):
            pilot50m.DrainSampler(ls, "A", os.path.join(self.d, pilot50m.DRAIN_SAMPLES), 1.0,
                                  proc).sample()
        a = self.lines()[-1]
        self.assertEqual((a["t_s"], a["cpu_s"]), (10.0, round(700 / pilot50m.diag10m.CLK_TCK, 2)))


class Legs(Tmp):
    def setUp(self):
        super().setUp()
        self.checks = []
        for target, value in (
                ("drain", lambda ls, lim, s: (30.0, {"stored_torrents": 1300,
                                                     "searchable_torrents": 1300}, {"peak": {}})),
                ("check_free", lambda path, step, minimum=None: self.checks.append(step))):
            p = mock.patch.object(pilot50m if target == "check_free" else pilot, target, value)
            p.start()
            self.addCleanup(p.stop)
        p = mock.patch.object(pilot10m, "SplitSampler", lambda ls: mock.Mock(stop=lambda: {}))
        p.start()
        self.addCleanup(p.stop)
        p = mock.patch.object(pilot50m.time, "sleep", lambda s: None)
        p.start()
        self.addCleanup(p.stop)
        self.addCleanup(pilot.DEADLINE.__setitem__, 0, pilot.DEADLINE[0])
        pilot.DEADLINE[0] = pilot.now() + 3600

    def test_a_leg_writes_forgets_the_password_drains_and_stops(self):
        pw = os.path.join(self.d, "a_reader_pw")
        open(pw, "w").close()
        pilot.CLEANUP.append(pw)
        ls = Fake()
        src = ["--source", "bitmagnet", "--host", "x", "--password-file", pw]
        leg, _ = pilot50m.run_leg(ls, "A", src, self.d, False, 1000)
        self.assertFalse(os.path.exists(pw))
        self.assertNotIn(pw, pilot.CLEANUP)
        self.assertEqual([c[:3] for c in ls.calls],
                         [("cli", "import", "start"), ("cli", "import", "status"), ("start",),
                          ("stop",)])
        self.assertEqual(leg["source"], "bitmagnet")
        self.assertEqual(leg["drain"]["indexed"], 300)  # 1,300 stored, 1,000 before
        self.assertEqual(leg["drain_per_s"], 10.0)
        self.assertEqual(leg["write_per_s"], 10.0)
        self.assertEqual(leg["end_to_end_s"], 120.0)
        self.assertEqual(leg["end_to_end_per_s"], 7.5)
        self.assertEqual(leg["new_end_to_end_per_s"], 2.5)
        self.assertEqual(self.checks, ["write A", "drain A", "after drain A"])
        self.assertEqual(leg["drain"]["samples"]["file"], pilot50m.DRAIN_SAMPLES)
        self.assertGreaterEqual(leg["drain"]["samples"]["samples"], 1)

    def test_a_leg_is_searchable_when_its_drain_ends_not_after_the_last_sample(self):
        clock = [1000.0]

        def sampled_drain(ls, name, work, every, run_drain):
            out = run_drain()
            clock[0] += 60  # the last sample, on a slow server
            return out, {}
        with mock.patch.object(pilot50m, "now", lambda: clock[0]), \
                mock.patch.object(pilot50m, "sampled_drain", sampled_drain):
            _, t = pilot50m.run_leg(Fake(), "B", ["--path", "p"], self.d, True, 0)
        self.assertEqual(t, 1000.0)

    def test_the_last_leg_leaves_the_server_running(self):
        ls = Fake()
        pilot50m.run_leg(ls, "B", ["--source", "magnetico", "--path", "p"], self.d, True, 0)
        self.assertNotIn(("stop",), ls.calls)

    def test_a_leg_that_doesnt_end_done_is_a_stop(self):
        with self.assertRaisesRegex(pilot.Stop, "leg C ended 'blocked'"):
            pilot50m.run_leg(Fake("blocked"), "C", ["--path", "p"], self.d, False, 0)

    def test_the_time_check_comes_before_the_write(self):
        pilot.DEADLINE[0] = pilot.now() - 1
        ls = Fake()
        with self.assertRaisesRegex(pilot.Stop, "before step write A"):
            pilot50m.run_leg(ls, "A", ["--path", "p"], self.d, False, 0)
        self.assertEqual(ls.calls, [])


    def test_a_stop_in_a_later_leg_keeps_the_legs_done(self):
        legs = iter([Fake(), Fake("blocked")])
        calls = []
        real = pilot50m.run_leg

        def leg(ls, name, src, work, last, stored, interval):
            calls.append((name, last, stored))
            return real(next(legs), name, src, work, last, stored, interval)
        R = {"legs_done": []}
        with mock.patch.object(pilot50m, "run_leg", leg), \
                mock.patch.object(pilot, "free_bytes", lambda p: 300 * GIB), \
                self.assertRaisesRegex(pilot.Stop, "leg A ended 'blocked'"):
            pilot50m.run_legs(None, ("C", "A", "B"), {"C": ["--path", "c"], "A": ["--path", "a"],
                                                      "B": ["--path", "b"]}, self.d, R)
        self.assertEqual(R["legs_done"], ["C"])
        self.assertEqual(list(R["legs"]), ["C"])
        self.assertEqual(R["legs"]["C"]["free_gib_after"], 300)
        self.assertEqual(calls, [("C", False, 0), ("A", False, 1300)])  # C's stored carried on
        self.assertNotIn("import", R)

    def test_the_partial_report_carries_them(self):
        import io
        buf = io.StringIO()

        def main(argv):
            pilot.PARTIAL.update(legs_done=["C"], legs={"C": {"job": 1}})
            raise pilot.Stop("STOP: leg A ended 'blocked' (label x)")
        saved = dict(pilot.PARTIAL)
        self.addCleanup(lambda: (pilot.PARTIAL.clear(), pilot.PARTIAL.update(saved)))
        with mock.patch.object(pilot50m, "main", main), \
                mock.patch.object(pilot, "cleanup", lambda: None), \
                self.assertRaises(pilot.Stop):
            pilot50m.run([], buf)
        out = json.loads(buf.getvalue())
        self.assertEqual(out["legs_done"], ["C"])
        self.assertIn("leg A ended", out["stopped"])
        self.assertIn("free_low", out)

    def test_all_legs_add_up(self):
        R = {"legs_done": []}
        with mock.patch.object(pilot, "free_bytes", lambda p: 300 * GIB):
            pilot50m.run_legs(Fake(), ("C", "A"), {"C": ["--path", "c"], "A": ["--path", "a"]},
                              self.d, R)
        self.assertEqual(R["legs_done"], ["C", "A"])
        self.assertEqual(R["import"]["read"], 1800)


class Commit(unittest.TestCase):
    def test_the_driver_names_its_checkouts_commit(self):
        ok = mock.Mock(returncode=0, stdout="a" * 40 + "\n")
        self.assertEqual(pilot50m.own_commit(lambda *a, **k: ok), "a" * 40)
        bad = mock.Mock(returncode=128, stdout="")
        self.assertIsNone(pilot50m.own_commit(lambda *a, **k: bad))

        def missing(*a, **k):
            raise FileNotFoundError("git")
        self.assertIsNone(pilot50m.own_commit(missing))


class Merged(Tmp):
    def test_the_sample_is_the_second_jobs_merges_with_their_sources(self):
        db = os.path.join(self.d, "s.db")
        store(db, range(1, 9), {1: range(1, 6), 2: range(4, 9)})
        c = sqlite3.connect(db)
        c.executescript("CREATE TABLE sources (id INTEGER PRIMARY KEY, plugin TEXT);"
                        "INSERT INTO sources VALUES (0, 'dht'), (3, 'magnetico'), (4, 'bitmagnet');"
                        "ALTER TABLE torrents ADD COLUMN sources INTEGER NOT NULL DEFAULT 8;"
                        "UPDATE torrents SET sources = 24 WHERE id IN (4, 5);"
                        "UPDATE import_membership SET created = 0 WHERE job = 2 AND torrent_id IN (4, 5);")
        c.commit()
        c.close()
        out = pilot50m.op_merged_sample(db, 2, 10, 9)
        self.assertEqual(sorted(out), sorted([[h(4).hex(), ["bitmagnet", "magnetico"]],
                                              [h(5).hex(), ["bitmagnet", "magnetico"]]]))
        self.assertEqual(len(pilot50m.op_merged_sample(db, 2, 1, 9)), 1)
        control = pilot50m.op_merged_sample(db, 2, 10, 9, 1)  # job 2's own new rows
        self.assertEqual(sorted(r[0] for r in control), sorted(h(i).hex() for i in (6, 7, 8)))

    def test_the_search_check_counts_by_source(self):
        class S:
            def search(self, q):
                if q == "hash:00":  # not shown: skipped
                    return 0, {"hits": []}
                if q == "hash:0e":  # the first search itself fails
                    raise ValueError("500")
                if "source:bitmagnet" in q:  # the stale field
                    return 0, {"hits": []}
                if "source:bad" in q:
                    raise ValueError("400")
                return 0, {"hits": [1]}
        sample = [["00", ["magnetico"]], ["0e", ["magnetico"]], ["01", ["bitmagnet", "magnetico"]],
                  ["02", ["bad", "magnetico"]], ["03", ["magnetico"]]]
        out = pilot50m.merged_source(S(), sample, want=2)
        self.assertEqual(out["shown"], 2)
        self.assertEqual(out["by_source"], {"bitmagnet": {"rows": 1, "found": 0},
                                            "magnetico": {"rows": 2, "found": 2},
                                            "bad": {"rows": 1, "found": 0}})
        self.assertEqual(out["errors"], 2)


class Preflight(Tmp):
    def test_binds_and_password_copies_come_before_the_handover(self):
        events = []
        c = os.path.join(self.d, "c.sqlite3")
        con = sqlite3.connect(c)
        con.execute("CREATE TABLE t (x)")
        con.commit()
        con.close()
        pws = {}
        for leg in ("a", "b"):
            pws[leg] = os.path.join(self.d, "%s_pw" % leg)
            with open(pws[leg], "w") as f:
                f.write("secret-" + leg)
        a = pilot50m.args(["--bin", "/bin/true", "--work", os.path.join(self.d, "w"),
                           "--user", "u", "--until", "1", "--c-source", c,
                           "--a-socket", "/sa", "--a-password-file", pws["a"],
                           "--b-socket", "/sb", "--b-password-file", pws["b"]])
        ok = json.dumps({"read": True, "write": False, "dir_write": False, "dir_list": False})

        def user_run(uid, gid, *cmd):
            events.append(("user",) + tuple(os.path.basename(x) for x in cmd[-2:]))
            fail = cmd[0] in ("head", "test")  # a bench file or a host socket: not reachable
            return mock.Mock(returncode=1 if fail else 0, stdout=ok)

        def bind(src, dst):
            events.append(("bind", os.path.basename(dst)))
            os.mkdir(dst)
        saved = list(pilot.CLEANUP)
        self.addCleanup(lambda: pilot.CLEANUP.__setitem__(slice(None), saved))
        with mock.patch.object(pilot50m.os, "geteuid", lambda: 0), \
                mock.patch.object(pilot, "isolated", lambda: None), \
                mock.patch.object(pilot, "user_ids", lambda n: (4242, 4243)), \
                mock.patch.object(pilot, "hide_run", lambda: None), \
                mock.patch.object(pilot, "bench_files", lambda: ["/k"]), \
                mock.patch.object(pilot, "bind_ro", bind), \
                mock.patch.object(pilot50m, "user_run", user_run), \
                mock.patch.object(pilot50m.os, "lchown",
                                  lambda p, u, g: events.append(("chown", os.path.basename(p)))):
            uid, gid, work, run, srcs, cc = pilot50m.preflight(a)
        names = [e for e in events if e[0] in ("bind", "chown")]
        self.assertEqual(names, [("bind", "src-c"), ("bind", "pgsock-a"), ("chown", "a_reader_pw"),
                                 ("bind", "pgsock-b"), ("chown", "b_reader_pw"), ("chown", "run")])
        c_check = events.index(("user", "c_access", "c.sqlite3"))
        self.assertLess(c_check, events.index(("bind", "src-c")))  # checked before it's bound
        for leg in ("a", "b"):
            pw = os.path.join(run, "%s_reader_pw" % leg)
            self.assertEqual(os.stat(pw).st_mode & 0o777, 0o600)
            with open(pw) as f:
                self.assertEqual(f.read(), "secret-" + leg)
            self.assertIn(pw, pilot.CLEANUP)
        self.assertEqual(srcs["C"][:2], ["--source", "magnetico"])
        self.assertEqual(srcs["B"][srcs["B"].index("--host") + 1], os.path.join(run, "pgsock-b"))
        self.assertEqual(cc["access"]["read"], True)

    def test_c_failing_the_users_check_is_a_stop_before_any_bind(self):
        c = os.path.join(self.d, "c.sqlite3")
        sqlite3.connect(c).execute("CREATE TABLE t (x)").connection.commit()
        a = pilot50m.args(["--bin", "/bin/true", "--work", os.path.join(self.d, "w"),
                           "--user", "u", "--until", "1", "--legs", "C", "--c-source", c])
        bad = json.dumps({"read": True, "write": True, "dir_write": False, "dir_list": False})
        binds = []
        with mock.patch.object(pilot50m.os, "geteuid", lambda: 0), \
                mock.patch.object(pilot, "isolated", lambda: None), \
                mock.patch.object(pilot, "user_ids", lambda n: (4242, 4243)), \
                mock.patch.object(pilot, "hide_run", lambda: None), \
                mock.patch.object(pilot, "bench_files", lambda: []), \
                mock.patch.object(pilot, "bind_ro", lambda s, d: binds.append(d)), \
                mock.patch.object(pilot50m, "user_run",
                                  lambda u, g, *cmd: mock.Mock(returncode=1 if cmd[0] == "test" else 0,
                                                               stdout=bad)), \
                self.assertRaisesRegex(pilot.Stop, "can write source C$"):
            pilot50m.preflight(a)
        self.assertEqual(binds, [])


class Summaries(unittest.TestCase):
    def leg(self, read, new, merged, write, drain):
        return {"counters": {"read": read, "new": new, "merged": merged}, "write_s": write,
                "drain": {"searchable_s": drain}}

    def test_totals_add_the_legs_write_and_drain(self):
        t = pilot50m.totals({"C": self.leg(100, 100, 0, 10, 20), "A": self.leg(60, 20, 40, 5, 5)})
        self.assertEqual((t["read"], t["new"], t["merged"]), (160, 120, 40))
        self.assertEqual((t["write_s"], t["drain_s"], t["end_to_end_s"]), (15, 25, 40))
        self.assertEqual(t["end_to_end_per_s"], 4.0)
        self.assertEqual(t["new_end_to_end_per_s"], 3.0)

    def test_fields_keep_names_states_and_numbers_only(self):
        f = pilot50m.fields({"unpopulated": [{"field": "source", "state": "backfilling",
                                              "done": 4, "upto": 8, "extra": "x"}],
                             "unavailable": ["file.size"], "rebuild": None, "catching_up": None,
                             "searchable_torrents": 9})
        self.assertEqual(f, {"unpopulated": [{"field": "source", "state": "backfilling",
                                              "done": 4, "upto": 8}],
                             "unavailable": ["file.size"], "rebuild": False,
                             "catching_up": False})
        self.assertEqual(pilot50m.fields({})["unpopulated"], [])

    def test_percentiles_by_nearest_rank(self):
        self.assertEqual(pilot50m.pctl({1: 50, 10: 45, 100: 5}, 50), 1)
        self.assertEqual(pilot50m.pctl({1: 50, 10: 45, 100: 5}, 95), 10)
        self.assertEqual(pilot50m.pctl({1: 50, 10: 45, 100: 5}, 96), 100)
        self.assertIsNone(pilot50m.pctl({}, 50))


class Hygiene(unittest.TestCase):
    def test_numbers_of_12_digits_become_gib(self):
        out = pilot50m.gib_bigs({"a": 10 ** 11, "b": [99_999_999_999, True],
                                 "c": {"d": 3 * GIB * 100, "n": 7}})
        self.assertEqual(out, {"a_gib": 93.13, "b": [99_999_999_999, True],
                               "c": {"d_gib": 300.0, "n": 7}})

    def test_floats_and_list_items_too(self):
        self.assertEqual(pilot50m.gib_bigs({"f": 2.0 * 10 ** 11, "l": [3 * 10 ** 11, 5]}),
                         {"f_gib": 186.26, "l": [279.4, 5]})

    def test_the_report_passes_through_it(self):
        import io
        buf = io.StringIO()
        with mock.patch.object(pilot50m, "main", lambda argv: {"total": 2 * 10 ** 11}), \
                mock.patch.object(pilot, "cleanup", lambda: None):
            pilot50m.run([], buf)
        self.assertEqual(json.loads(buf.getvalue())["total_gib"], 186.26)


class Reads(Tmp):
    def test_the_file_list_mix(self):
        db = os.path.join(self.d, "s.db")
        store(db, range(1, 11), {}, files={2: 5, 3: 40, 4: 400, 5: 4000, 6: 0},
              partial=(7, 8))
        m = pilot50m.op_file_mix(db)
        self.assertEqual(m["torrents"], 10)
        self.assertEqual(m["with_blob"], 4)
        self.assertEqual(m["partial"], 2)
        self.assertEqual(m["partial_pct"], 20.0)
        self.assertEqual(m["buckets"], {"0": 1, "1": 3, "2-9": 1, "10-99": 1, "100-999": 1,
                                        "1000+": 1})
        self.assertEqual(m["partial_buckets"], {"1": 2})
        self.assertEqual(m["files"], 5 + 40 + 400 + 4000 + 5)
        self.assertEqual((m["files_p50"], m["files_p95"]), (1, 4000))
        self.assertEqual((m["multi_file"], m["multi_file_p50"]), (4, 40))

    def snapshot(self):
        db = os.path.join(self.d, "s.db")
        # job 1: 1-6; job 2: 5-9; job 3 (removed): 8-12, of which 8 and 9 are shared
        store(db, range(1, 13), {1: range(1, 7), 2: range(5, 10), 3: range(8, 13)},
              hidden=(10, 8))
        snap = os.path.join(self.d, "snap.sqlite3")
        return db, snap, pilot50m.op_snapshot(db, snap, 3)

    def test_the_snapshot_splits_the_removed_job_by_any_other_job(self):
        db, snap, g = self.snapshot()
        self.assertEqual(g["only"], {"rows": 3, "hidden": 1})
        self.assertEqual(g["shared"], {"rows": 2, "hidden": 1})
        self.assertEqual(g["other_jobs"], {"1": 6, "2": 5})
        self.assertEqual(g["stored"], 12)
        with self.assertRaisesRegex(SystemExit, "exists"):
            pilot50m.op_snapshot(db, snap, 3)
        self.assertEqual(sorted(pilot50m.op_candidates(snap, "only", 10, 7)),
                         sorted(h(i).hex() for i in (10, 11, 12)))
        self.assertEqual(len(pilot50m.op_candidates(snap, "shared", 1, 8)), 1)
        with self.assertRaises(SystemExit):
            pilot50m.op_candidates(snap, "torrents", 1, 1)

    def test_the_check_after_an_exact_removal(self):
        db, snap, _ = self.snapshot()
        c = sqlite3.connect(db)
        c.execute("DELETE FROM torrents WHERE id IN (10, 11, 12)")
        c.execute("DELETE FROM import_membership WHERE job = 3")
        c.commit()
        c.close()
        self.assertEqual(pilot50m.op_removal_check(db, snap, 3),
                         {"only_left_in_store": 0, "shared_missing_from_store": 0,
                          "membership_rows_left": 0, "other_jobs": {"1": 6, "2": 5},
                          "stored": 9})

    def test_the_check_sees_collateral_and_leftovers(self):
        db, snap, _ = self.snapshot()
        c = sqlite3.connect(db)
        c.execute("DELETE FROM torrents WHERE id IN (9, 10)")
        c.execute("DELETE FROM import_membership WHERE job = 2 AND torrent_id = 9")
        c.commit()
        c.close()
        ck = pilot50m.op_removal_check(db, snap, 3)
        self.assertEqual((ck["only_left_in_store"], ck["shared_missing_from_store"]), (2, 1))
        self.assertEqual((ck["membership_rows_left"], ck["other_jobs"]["2"]), (5, 4))

    def test_the_reindex_logs_pages_and_entries(self):
        db = os.path.join(self.d, "s.db")
        store(db, range(1, 3), {})
        c = sqlite3.connect(db)
        c.execute("CREATE TABLE reindex_log (seq INTEGER PRIMARY KEY AUTOINCREMENT,"
                  " torrent_id INTEGER NOT NULL)")
        c.executemany("INSERT INTO reindex_log (torrent_id) VALUES (?)", [(i,) for i in range(500)])
        c.commit()
        c.close()
        out = pilot50m.op_reindex_log(db)
        self.assertEqual(out["entries"], 500)
        self.assertGreater(out["bytes"], 0)

    def test_rmtree_deletes_a_tree_without_following_links(self):
        keep = os.path.join(self.d, "keep")
        os.mkdir(keep)
        with open(os.path.join(keep, "k"), "w") as f:
            f.write("keep")
        t = os.path.join(self.d, "t")
        os.makedirs(os.path.join(t, "sub"))
        with open(os.path.join(t, "sub", "f"), "wb") as f:
            f.write(b"12345")
        os.symlink(keep, os.path.join(t, "dirlink"))
        os.symlink(os.path.join(keep, "k"), os.path.join(t, "filelink"))
        freed = pilot50m.op_rmtree(t)
        self.assertFalse(os.path.lexists(t))
        self.assertTrue(os.path.exists(os.path.join(keep, "k")))
        self.assertGreaterEqual(freed, 5)

    def test_an_as_user_read_through_a_real_child(self):
        db = os.path.join(self.d, "s.db")
        store(db, range(1, 4), {}, files={2: 3})
        for op, args, want in (("ping", [], "ok"), ("file_mix", [db], None)):
            r = subprocess.run([sys.executable, "-I", os.path.join(HERE, "pilot50m.py"),
                                "--as-user", op, *args], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            out = json.loads(r.stdout)
            if want is not None:
                self.assertEqual(out, want)
            else:
                self.assertEqual(out["torrents"], 3)


class Forget(Tmp):
    def test_a_magnetico_leg_has_no_password_to_forget(self):
        pilot50m.forget(["--source", "magnetico", "--path", "x"])  # no error

    def test_a_password_already_gone_is_fine(self):
        p = os.path.join(self.d, "b_reader_pw")
        pilot.CLEANUP.append(p)
        pilot50m.forget(["--password-file", p])
        self.assertNotIn(p, pilot.CLEANUP)


class Stopped(Exception):
    pass


class WiredLs:
    """A Pilot50 whose every call succeeds; stops the run after the restore."""

    def __init__(self, *a):
        self.proc = mock.Mock()

    def start(self):
        return 0.1

    def login(self):
        pass

    def stop(self):
        if "restore" in pilot.PARTIAL:
            raise Stopped()

    def cli(self, *args, **kw):
        return mock.Mock(returncode=0, stdout="{}", stderr=""), 0.1

    def get(self, path):
        return {}

    def metrics(self, prefix):
        return {}

    def as_user(self, op, *args, **kw):
        if op == "sizes":
            return {"data": {}, "store": {}, "counts": {"torrents": 10}, "top_objects": []}
        return {"reindex_log": {"bytes": 1}, "file_mix": {},
                "names_sample": []}.get(op, 0)


class Wiring(Saved):
    """main() with every heavy step faked, up to the end of the restore."""

    def fakes(self, ls_class, qs=(), more=()):
        """Fakes main()'s heavy steps; returns its arguments."""
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        os.mkdir(os.path.join(d, "logs"))
        pilot.DEADLINE[0] = pilot.now() + 3600
        self.watch = mock.Mock(tripped=None)
        self.seen, self.sampled = seen, sampled = {}, []

        def run_legs(ls, legs, srcs, work, R, interval=None):
            seen["legs"] = interval
            R["legs"] = {"C": {"job": 1, "findings": {}}}
            return pilot.now()

        def sampled_drain(ls, name, work, every, run_drain):
            sampled.append((name, every))
            return run_drain(), {"samples": 1}
        fake = lambda value: lambda *a, **k: value  # noqa: E731
        stats = {"searchable_torrents": 10, "stored_torrents": 10}
        for obj, name, value in (
                (pilot50m.os, "geteuid", fake(1000)),
                (pilot50m, "preflight", fake((1, 1, d, d, {"C": []}, {}))),
                (pilot50m, "DiskWatch", fake(self.watch)),
                (pilot50m, "WATCH", []),
                (pilot50m, "Pilot50", ls_class),
                (pilot50m, "check_free", fake(None)),
                (pilot50m, "own_commit", fake(None)),
                (pilot50m, "run_legs", run_legs),
                (pilot50m, "fields", fake({})),
                (pilot50m, "cold_start", fake({})),
                (pilot50m, "sampled_drain", sampled_drain),
                (pilot50m.time, "sleep", fake(None)),
                (pilot, "inspect_summary", fake({})),
                (pilot, "machine", fake({})),
                (pilot, "free_bytes", fake(500 * GIB)),
                (pilot, "queue_summary", fake({})),
                (pilot, "drain", fake((1.0, stats, {}))),
                (pilot10m, "rss_split", fake({})),
                (pilot10m, "idle_points", fake({"600s": {}})),
                (pilot10m, "bytes_per_record", fake({})),
                (pilot10m, "SplitSampler", fake(mock.Mock(stop=lambda: {}))),
                (pilot50m.smoke, "drop_caches", fake(True)),
                (pilot50m.smoke, "queries", fake(qs)),
                *more):
            p = mock.patch.object(obj, name, value)
            p.start()
            self.addCleanup(p.stop)
        pilot.PARTIAL.clear()
        self.addCleanup(pilot.PARTIAL.clear)
        return ["--bin", "b", "--work", d, "--user", "u", "--until", str(2**40),
                "--c-source", "c", "--legs", "C", "--idle-at", "600", "--interval", "7"]

    def test_the_interval_reaches_the_legs_and_the_restore_is_sampled(self):
        argv = self.fakes(WiredLs, more=[
            (pilot50m.diag10m, "run_phases", lambda *a, **k: [])])
        with self.assertRaises(Stopped):
            pilot50m.main(argv)
        self.assertEqual(self.seen["legs"], 7.0)
        self.assertEqual(self.sampled, [("restore", 7.0)])
        self.assertEqual(pilot.PARTIAL["restore"]["samples"], {"samples": 1})

    def test_the_restores_time_ends_with_its_drain_not_the_last_sample(self):
        clock = [1000.0]

        def sampled_drain(ls, name, work, every, run_drain):
            clock[0] += 5
            out = run_drain()
            clock[0] += 60  # the last sample, on a slow server
            return out, {}
        argv = self.fakes(WiredLs, more=[
            (pilot50m.diag10m, "run_phases", lambda *a, **k: []),
            (pilot50m, "sampled_drain", sampled_drain),
            (pilot50m, "now", lambda: clock[0])])
        with self.assertRaises(Stopped):
            pilot50m.main(argv)
        self.assertEqual(pilot.PARTIAL["restore"]["total_to_searchable_s"], 5.0)

    def stopped_run(self, nth, stop, answer):
        """run() with the real load phases, where `stop()` happens during
        the nth search and every search from then on raises `answer()`,
        while the server's process still runs. Returns the report, what
        run() raised, the searches made and the servers started after."""
        n = {"searches": 0, "late": 0}

        class Ls(WiredLs):
            def __init__(self, *a):
                self.proc = mock.Mock(pid=7, poll=lambda: None)

            def start(self):
                n["late"] += n["searches"] >= nth
                return super().start()

            def search(self, q):
                n["searches"] += 1
                if n["searches"] == nth:
                    stop()
                if n["searches"] >= nth:
                    raise answer()
                return 0.01, {}
        diag = pilot50m.diag10m
        fake = lambda value: lambda *a, **k: value  # noqa: E731
        argv = self.fakes(Ls, qs=[("keyword", "q%d" % i) for i in range(80)], more=[
            (diag, "Diag", fake(mock.Mock(stop=lambda queries: {}))),
            (diag, "quiet_wait", fake({"quiet": True})),
            (diag, "phase", lambda *a, **k: {}),
            (pilot10m, "child_of", fake(9)),
            (pilot, "cleanup", fake(None))])
        out = io.StringIO()
        with self.assertRaises(BaseException) as caught:
            pilot50m.run(argv, out)
        return json.loads(out.getvalue()), caught.exception, n["searches"], n["late"]

    # The cold phases' three preludes are 150 searches; the warm-up follows.
    PLACES = (("a prelude", 3), ("a prelude's last query", 50), ("the warm-up", 153),
              ("the warm-up's last query", 230))

    def test_no_server_starts_after_the_disk_watch_trips(self):
        line = "STOP: free space under 75 GiB during cold"

        def trip():
            self.watch.tripped = line
        for answer in (lambda: urllib.error.URLError("refused"),
                       lambda: http_error(503, b"{}")):
            for where, nth in self.PLACES:
                with self.subTest(where=where, answer=repr(answer())):
                    report, e, searches, late = self.stopped_run(nth, trip, answer)
                    self.assertEqual((searches, late), (nth, 0))
                    self.assertEqual((report["stopped"], str(e)), (line, line))

    def test_no_server_starts_after_the_runs_time_is_up(self):
        def expire():
            pilot.DEADLINE[0] = pilot.now() - 1
        for where, nth in self.PLACES:
            with self.subTest(where=where):
                report, e, searches, late = self.stopped_run(
                    nth, expire, lambda: urllib.error.URLError("refused"))
                self.assertIn("time ran out", report["stopped"])
                self.assertEqual((searches, late), (nth, 0))

    def test_no_server_starts_after_a_stop_signal(self):
        for where, nth in self.PLACES:  # SIGINT, as the sheet's backstop sends
            with self.subTest(where=where):
                report, e, searches, late = self.stopped_run(nth, lambda: None, KeyboardInterrupt)
                self.assertIsInstance(e, KeyboardInterrupt)
                self.assertEqual(report["stopped"], "KeyboardInterrupt")
                self.assertEqual((searches, late), (nth, 0))


class AfterATrip(Saved, Tmp):
    """Each way the driver begins work, once the disk watch has tripped."""

    def setUp(self):
        Tmp.setUp(self)
        Saved.setUp(self)
        pilot50m.configure()
        pilot.DEADLINE[0] = pilot.now() + 3600
        self.ls = pilot50m.Pilot50("b", self.d, self.d, 1, 1, self.d)
        begun = AssertionError("a process was started")
        for obj, name, value in (
                (pilot50m, "WATCH", [mock.Mock(tripped="STOP: free space under 75 GiB")]),
                (pilot.subprocess, "Popen", mock.Mock(side_effect=begun)),
                (pilot.subprocess, "run", mock.Mock(side_effect=begun))):
            p = mock.patch.object(obj, name, value)
            p.start()
            self.addCleanup(p.stop)

    def test_no_server_command_or_read_begins(self):
        for begin in (lambda: self.ls.popen("serve", stdout=None, stderr=None),
                      lambda: self.ls.cli("backup"),
                      lambda: self.ls.as_user("du", "x")):
            with self.assertRaisesRegex(pilot.Stop, "under 75 GiB"):
                begin()

    def test_a_trip_during_the_start_probe_launches_nothing(self):
        w = pilot50m.WATCH[0]
        line, w.tripped = w.tripped, None

        def probe(*a, **k):
            w.tripped = line
            raise urllib.error.URLError("refused")
        with mock.patch.object(pilot.urllib.request, "urlopen", probe), \
                self.assertRaisesRegex(pilot.Stop, "under 75 GiB"):
            self.ls.start()
        pilot.subprocess.Popen.assert_not_called()

    def test_the_merged_source_searches_stop(self):
        ls = mock.Mock()
        ls.search.side_effect = urllib.error.URLError("refused")
        with self.assertRaisesRegex(pilot.Stop, "under 75 GiB"):
            pilot50m.merged_source(ls, [[h(i).hex(), []] for i in range(5)])
        ls.search.assert_not_called()


class Exit(Saved):
    def test_a_failed_phase_is_written_and_then_exits_non_zero(self):
        out = io.StringIO()
        with mock.patch.object(pilot50m, "main", lambda argv: {"result": "failed"}), \
                mock.patch.object(pilot50m, "WATCH", []), \
                mock.patch.object(pilot, "cleanup", lambda: None), \
                self.assertRaisesRegex(SystemExit, "FAILED"):
            pilot50m.run([], out)
        self.assertEqual(json.loads(out.getvalue())["result"], "failed")


class Args(unittest.TestCase):
    BASE = ["--bin", "b", "--work", "w", "--user", "u", "--until", "1",
            "--c-source", "c", "--a-socket", "s", "--a-password-file", "p",
            "--b-socket", "s", "--b-password-file", "p"]

    def test_defaults(self):
        a = pilot50m.args(self.BASE)
        self.assertEqual(a.legs, ("C", "A", "B"))
        self.assertEqual((a.preflight_free_gib, a.min_free_gib), (380, 75))
        self.assertEqual((a.load_secs, a.idle_at, a.interval), (20, (60, 180, 600), 1.0))
        self.assertEqual(a.names_sample, 1_000_000)

    def test_bad_arguments_are_refused(self):
        for extra in (["--legs", "C,C"], ["--legs", "D"], ["--legs", ""], ["--interval", "0.5"],
                      ["--idle-at", "10"], ["--idle-at", "x"]):
            with self.assertRaises(SystemExit), mock.patch("sys.stderr"):
                pilot50m.args(self.BASE + extra)

    def test_each_leg_needs_its_source(self):
        bare = ["--bin", "b", "--work", "w", "--user", "u", "--until", "1"]
        for legs in ("C", "A", "B"):
            with self.assertRaises(SystemExit), mock.patch("sys.stderr"):
                pilot50m.args(bare + ["--legs", legs])
        a = pilot50m.args(bare + ["--legs", "c,a", "--c-source", "c", "--a-socket", "s",
                                  "--a-password-file", "p"])
        self.assertEqual(a.legs, ("C", "A"))


def http_error(code, body):
    return urllib.error.HTTPError("http://127.0.0.1/api/v1/search", code, "refused", {},
                                  io.BytesIO(body if isinstance(body, bytes) else
                                             json.dumps(body).encode()))


READY = {"stored_torrents": 1300, "searchable_torrents": 1300, "index_lag_s": 0}
BUSY = {"error": {"code": "search_timeout", "message": "The search took too long."}}


class ColdFake:
    """A server for the cold step: `stats` answers `/api/v1/stats` in turn
    (the last one repeats; bytes are a raw body), `searches` answers the
    searches in turn; an exception in either is raised. `timeouts` keeps
    each stats poll's request timeout."""

    def __init__(self, stats, searches):
        self.stats, self.searches, self.calls = list(stats), list(searches), []
        self.timeouts = []

    def start(self):
        self.calls.append("start")
        return 2.5

    def login(self):
        self.calls.append("login")

    def req(self, path, body=None, timeout=60):
        self.calls.append(path)
        self.timeouts.append(timeout)
        v = self.stats.pop(0) if len(self.stats) > 1 else self.stats[0]
        if isinstance(v, BaseException):
            raise v
        return io.BytesIO(v if isinstance(v, bytes) else json.dumps(v).encode())

    def search(self, q):
        self.calls.append(("search", q))
        v = self.searches.pop(0)
        if isinstance(v, BaseException):
            raise v
        return 0.004, v


class Cold(Saved):
    def setUp(self):
        super().setUp()
        pilot.DEADLINE[0] = pilot.now() + 3600
        p = mock.patch.object(pilot50m.time, "sleep", lambda s: None)
        p.start()
        self.addCleanup(p.stop)

    def test_a_200_waits_for_ready_then_records_both_searches(self):
        stats = [{"stored_torrents": None, "searchable_torrents": 1300, "index_lag_s": 0},
                 {"stored_torrents": 1300, "searchable_torrents": 1200, "index_lag_s": 0},
                 {"stored_torrents": 1300, "searchable_torrents": 1300, "index_lag_s": None},
                 READY]
        ls = ColdFake(stats, [{"hits": []}, {"hits": [1, 2, 3]}, {"hits": [1, 2, 3]}])
        c = pilot50m.cold_start(ls)
        q = ("search", pilot50m.COLD_QUERY)
        self.assertEqual(ls.calls, ["start", "login", q] + ["/api/v1/stats"] * 4 + [q, q])
        self.assertEqual({k: c[k] for k in ("start_s", "ready", "ready_polls_failed")},
                         {"start_s": 2.5, "ready": True, "ready_polls_failed": 0})
        self.assertEqual((c["immediate_code"], c["immediate_error"]), (200, None))
        self.assertIsInstance(c["immediate_ms"], float)
        self.assertGreaterEqual(c["ready_wait_s"], 0)
        self.assertEqual((c["first_file_search_code"], c["first_file_search_error"],
                          c["first_file_search_hits"]), (200, None, 3))
        self.assertEqual((c["second_same_code"], c["second_same_error"]), (200, None))
        for k in ("first_file_search_ms", "second_same_ms"):
            self.assertIsInstance(c[k], float)
            self.assertGreaterEqual(c[k], 0)

    def test_a_503_is_recorded_and_the_step_carries_on(self):
        ls = ColdFake([READY], [{"hits": []}, http_error(503, BUSY), {"hits": [1]}])
        c = pilot50m.cold_start(ls)
        self.assertEqual((c["first_file_search_code"], c["first_file_search_error"],
                          c["first_file_search_hits"]), (503, "search_timeout", None))
        self.assertIsInstance(c["first_file_search_ms"], float)
        self.assertGreaterEqual(c["first_file_search_ms"], 0)
        self.assertEqual((c["second_same_code"], c["second_same_error"]), (200, None))

    def test_both_searches_refused_are_both_recorded(self):
        busy = {"error": {"code": "search_busy", "message": "Try again in a moment."}}
        ls = ColdFake([READY], [{"hits": []}, http_error(503, BUSY), http_error(503, busy)])
        c = pilot50m.cold_start(ls)
        self.assertEqual((c["first_file_search_code"], c["first_file_search_error"]),
                         (503, "search_timeout"))
        self.assertEqual((c["second_same_code"], c["second_same_error"]), (503, "search_busy"))
        self.assertIsInstance(c["second_same_ms"], float)

    def test_a_server_never_ready_is_recorded_not_a_stop(self):
        pilot.LIMITS["healthz"] = 0
        not_yet = {"stored_torrents": None, "searchable_torrents": 1300, "index_lag_s": None}
        ls = ColdFake([not_yet], [{"hits": []}, {"hits": []}, {"hits": []}])
        c = pilot50m.cold_start(ls)
        self.assertFalse(c["ready"])
        self.assertEqual(ls.calls.count("/api/v1/stats"), 1)
        self.assertEqual((c["first_file_search_code"], c["first_file_search_hits"]), (200, 0))
        self.assertEqual(c["second_same_code"], 200)

    def test_failed_polls_are_counted_and_the_wait_goes_on(self):
        ls = ColdFake([urllib.error.URLError("reset"), http_error(500, b"x"),
                       b"not json", b"[1]", READY], [{"hits": []}] * 3)
        c = pilot50m.cold_start(ls)
        self.assertEqual((c["ready"], c["ready_polls_failed"]), (True, 4))

    def test_the_wait_is_capped_by_the_runs_time_left(self):
        pilot.DEADLINE[0] = pilot.now() - 1
        with self.assertRaisesRegex(pilot.Stop, "time ran out"):
            pilot50m.cold_start(ColdFake([READY], [{"hits": []}]))

    def test_no_answer_is_recorded_too(self):
        ls = ColdFake([READY], [TimeoutError(), urllib.error.URLError("timed out"),
                                TimeoutError()])
        c = pilot50m.cold_start(ls)
        self.assertEqual((c["immediate_code"], c["immediate_error"]), (None, "no_answer"))
        self.assertEqual((c["first_file_search_code"], c["first_file_search_error"]),
                         (None, "no_answer"))
        self.assertEqual((c["second_same_code"], c["second_same_error"]), (None, "no_answer"))

    def test_a_server_that_exited_is_a_stop_not_a_finding(self):
        class Exits(ColdFake):
            """The server's process exits at `when`: at login (so before
            the immediate search), at the immediate search (no answer), or
            at a readiness poll (so in the wait)."""

            def __init__(self, when, stats, searches):
                super().__init__(stats, searches)
                self.when, self.n, self.exited = when, 4, False
                self.proc = mock.Mock(poll=lambda: 1 if self.exited else None)

            def login(self):
                self.exited = self.exited or self.when == "login"

            def search(self, q):
                self.exited = self.exited or self.when == "search"
                return super().search(q)

            def req(self, path, body=None, timeout=60):
                self.exited = self.exited or self.when == "stats"
                return super().req(path, body, timeout)

        for when, stats, searches in (
                ("login", [{"stored_torrents": None}], []),
                ("search", [READY], [urllib.error.URLError("refused")]),
                ("stats", [{"stored_torrents": None}], [{"hits": []}])):
            with self.assertRaisesRegex(pilot.Stop, r"server exited in the cold step \(log 04\)"):
                pilot50m.cold_start(Exits(when, stats, searches))

    def test_a_401_or_403_is_a_stop(self):
        for status in (401, 403):
            with self.assertRaisesRegex(pilot.Stop, "HTTP %d: the login is broken" % status):
                pilot50m.cold_start(ColdFake([READY], [http_error(status, b"{}")]))

    def test_a_tripped_disk_watch_is_the_stop(self):
        w = mock.Mock(tripped="STOP: free space under 75 GiB during cold")
        with mock.patch.object(pilot50m, "WATCH", [w]), \
                self.assertRaisesRegex(pilot.Stop, "under 75 GiB during cold"):
            pilot50m.cold_start(ColdFake([{"stored_torrents": None}], []))

    def test_the_immediate_search_runs_before_the_wait_and_a_503_there_carries_on(self):
        not_yet = {"stored_torrents": None, "searchable_torrents": 0, "index_lag_s": None}
        ls = ColdFake([not_yet, READY], [http_error(503, BUSY), {"hits": [1]}, {"hits": [1]}])
        c = pilot50m.cold_start(ls)
        q = ("search", pilot50m.COLD_QUERY)
        self.assertEqual(ls.calls, ["start", "login", q] + ["/api/v1/stats"] * 2 + [q, q])
        self.assertEqual((c["immediate_code"], c["immediate_error"]), (503, "search_timeout"))
        self.assertIsInstance(c["immediate_ms"], float)
        self.assertGreaterEqual(c["immediate_ms"], 0)
        self.assertEqual((c["ready"], c["first_file_search_code"], c["first_file_search_hits"],
                          c["second_same_code"]), (True, 200, 1, 200))

    def test_the_immediate_search_scrubs_its_error_body(self):
        ls = ColdFake([READY], [http_error(503, b"<html>busy at /var/x</html>"),
                                {"hits": []}, {"hits": []}])
        c = pilot50m.cold_start(ls)
        self.assertEqual((c["immediate_code"], c["immediate_error"]), (503, "other"))

    def test_a_malformed_200_body_is_other_not_a_crash(self):
        class Bad(ColdFake):
            def search(self, q):
                self.calls.append(("search", q))
                v = self.searches.pop(0)
                if v == "bad":
                    raise json.JSONDecodeError("bad", "x", 0)
                return 0.004, v

        c = pilot50m.cold_start(Bad([READY], ["bad", ["not", "an", "object"], {"hits": 7}]))
        self.assertEqual((c["immediate_code"], c["immediate_error"]), (200, "other"))
        self.assertEqual((c["first_file_search_code"], c["first_file_search_error"],
                          c["first_file_search_hits"]), (200, "other", None))
        self.assertEqual((c["second_same_code"], c["second_same_error"]), (200, None))

    def test_the_wait_shares_the_healthz_limit_with_the_start(self):
        pilot.LIMITS["healthz"] = 2  # the fake start took 2.5 s: no wait left, one poll
        not_yet = {"stored_torrents": None, "searchable_torrents": 1300, "index_lag_s": None}
        ls = ColdFake([not_yet], [{"hits": []}] * 3)
        c = pilot50m.cold_start(ls)
        self.assertFalse(c["ready"])
        self.assertEqual(ls.calls.count("/api/v1/stats"), 1)
        self.assertEqual(ls.timeouts, [pilot50m.READY_REQ_MIN_S])

    def test_a_poll_is_timed_out_within_the_wait(self):
        pilot.LIMITS["healthz"] = 900
        ls = ColdFake([READY], [{"hits": []}] * 3)
        pilot50m.cold_start(ls)
        self.assertEqual(ls.timeouts, [pilot50m.READY_REQ_S])
        pilot.LIMITS["healthz"] = 32.5  # 30 s left after the fake's 2.5 s start
        ls = ColdFake([READY], [{"hits": []}] * 3)
        pilot50m.cold_start(ls)
        self.assertEqual(len(ls.timeouts), 1)
        self.assertLessEqual(ls.timeouts[0], 30)
        self.assertGreater(ls.timeouts[0], 29)

    def test_only_a_label_of_the_error_body_is_kept(self):
        for body, want in ((BUSY, "search_timeout"), (b"<html>busy</html>", "other"),
                           ({"error": {"code": "Search Timeout"}}, "other"),
                           ({"error": {"code": "x" * 41}}, "other"),
                           ({"error": {"code": "caf\u00e9"}}, "other"),
                           ({"error": {"code": 503}}, "other"), ({"error": None}, "other")):
            self.assertEqual(pilot50m.error_code(http_error(503, body)), want, body)

    def test_the_block_passes_the_reports_hygiene(self):
        ls = ColdFake([READY], [http_error(503, BUSY), http_error(503, BUSY), {"hits": [1]}])
        c = pilot50m.gib_bigs(pilot50m.cold_start(ls))
        self.assertFalse([v for v in c.values() if pilot50m.big(v)])
        json.dumps(c)  # serialises as it stands


class Main(Saved):
    def test_a_past_until_stops_before_anything(self):
        with self.assertRaisesRegex(pilot.Stop, "ran out before step preflight"):
            pilot50m.main(Args.BASE[:7] + ["0"] + Args.BASE[8:])

    def test_not_root_is_a_stop(self):
        with mock.patch.object(pilot50m.os, "geteuid", lambda: 1000), \
                self.assertRaisesRegex(pilot.Stop, "runs as root"):
            pilot50m.main(Args.BASE[:7] + [str(2**40)] + Args.BASE[8:])

    def test_the_380_gib_preflight_floor_comes_first_as_root(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        argv = ["--bin", "b", "--work", os.path.join(d, "w"), "--user", "u",
                "--until", str(2**40)] + Args.BASE[8:]
        with mock.patch.object(pilot50m.os, "geteuid", lambda: 0), \
                mock.patch.object(pilot, "free_bytes", lambda p: 379 * GIB), \
                self.assertRaisesRegex(pilot.Stop, "under 380 GiB before step preflight"):
            pilot50m.main(argv)
        self.assertFalse(os.path.exists(os.path.join(d, "w")))  # nothing made


if __name__ == "__main__":
    unittest.main()
