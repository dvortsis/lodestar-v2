"""pilot10m.py's parts that need no server, root or network: the 10M limits
and floors put on the 1M driver, the RSS split and its sampler, the idle
points, the file-list mix, the reads the pilot user runs (names sample, job
sample, removal snapshot, candidates and check), an `--as-user` read through
a real child, and the arguments. The 1M driver's own tests
(`../1m/test_pilot.py`) cover the parts this file reuses.
Run from this folder: python3 -m unittest test_pilot10m"""
import inspect
import os
import re
import shutil
import sqlite3
import stat
import tempfile
import time
import unittest
from unittest import mock

import pilot10m
import pilot

GIB = 1 << 30


def h(i):
    return bytes.fromhex("%040x" % (0xABC0000000 + i))


def store(path, rows, members, hidden=(), partial=()):
    """A store with the tables the reads use: torrents (id, info_hash, name,
    flags), import_membership and import_quality."""
    c = sqlite3.connect(path)
    c.executescript(
        "CREATE TABLE torrents (id INTEGER PRIMARY KEY AUTOINCREMENT, info_hash BLOB NOT NULL"
        " UNIQUE, name TEXT NOT NULL, flags INTEGER NOT NULL);"
        "CREATE TABLE import_membership (torrent_id INTEGER NOT NULL, job INTEGER NOT NULL,"
        " created INTEGER NOT NULL, PRIMARY KEY (torrent_id, job)) WITHOUT ROWID;"
        "CREATE INDEX import_membership_job ON import_membership (job);"
        "CREATE TABLE import_quality (torrent_id INTEGER);")
    for i in rows:
        flags = (pilot.HIDDEN if i in hidden else 0) | (pilot10m.FILES_PARTIAL if i in partial else 0)
        c.execute("INSERT INTO torrents (id, info_hash, name, flags) VALUES (?, ?, ?, ?)",
                  (i, h(i), "name %d" % i, flags))
    for job, ids in members.items():
        c.executemany("INSERT INTO import_membership VALUES (?, ?, 1)", [(i, job) for i in ids])
    c.commit()
    c.close()


class Tmp(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d)


class Configure(unittest.TestCase):
    def setUp(self):
        saved = (dict(pilot.LIMITS), pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0])

        def restore():
            pilot.LIMITS.clear()
            pilot.LIMITS.update(saved[0])
            pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0] = saved[1:]
        self.addCleanup(restore)

    def test_the_10m_limits_and_floor_replace_the_1m_ones(self):
        pilot10m.configure()
        self.assertEqual(pilot.LIMITS, pilot10m.LIMITS)
        self.assertEqual(pilot.LIMITS["run"], 9 * 3600)
        self.assertEqual(pilot.LIMITS["write"], 9000)
        self.assertEqual(pilot.MIN_FREE, 75 * GIB)
        self.assertIs(pilot.check_free, pilot10m.check_free)
        self.assertEqual(pilot.DEADLINE[0], pilot.STARTED + 9 * 3600)

    def test_every_step_fits_the_whole_runs_10_hours(self):
        self.assertLess(max(pilot10m.LIMITS.values()), 10 * 3600)
        self.assertEqual(pilot10m.PREFLIGHT_FREE, 150 * GIB)

    def test_until_still_caps_each_step(self):
        pilot10m.configure()
        pilot.DEADLINE[0] = pilot.now() + 100
        self.assertLessEqual(pilot.capped(pilot.LIMITS["drain"]), 100)
        pilot.DEADLINE[0] = pilot.now() - 1
        with self.assertRaises(pilot.Stop):
            pilot.check_deadline("write")

    def test_the_floor_names_its_own_size(self):
        saved = pilot.free_bytes
        self.addCleanup(setattr, pilot, "free_bytes", saved)
        pilot.free_bytes = lambda path: 100 * GIB
        self.assertEqual(pilot10m.check_free("/", "x"), 100 * GIB)  # over the 75 GiB stop
        with self.assertRaisesRegex(pilot.Stop, "under 150 GiB before step preflight"):
            pilot10m.check_free("/", "preflight", 150 * GIB)
        pilot.free_bytes = lambda path: 74 * GIB
        with self.assertRaisesRegex(pilot.Stop, "under 75 GiB before step write"):
            pilot10m.check_free("/", "write")

    def test_the_1m_preflight_sees_the_10m_floor(self):
        pilot10m.configure()
        d = tempfile.mkdtemp()
        self.addCleanup(os.rmdir, d)
        saved = pilot10m.MIN_FREE
        self.addCleanup(setattr, pilot10m, "MIN_FREE", saved)
        pilot10m.MIN_FREE = 1 << 62
        with self.assertRaisesRegex(pilot.Stop, "before step preflight"):
            pilot.check_free(d, "preflight")  # what pilot.preflight calls


class Memory(Tmp):
    def status(self, pid, ppid, rss, anon, file, shmem=0):
        os.makedirs(os.path.join(self.d, str(pid)))
        with open(os.path.join(self.d, str(pid), "status"), "w") as f:
            f.write("Name:\tx\nVmHWM:\t%d kB\nVmRSS:\t%d kB\nRssAnon:\t%d kB\n"
                    "RssFile:\t%d kB\nRssShmem:\t%d kB\n" % (rss + 1, rss, anon, file, shmem))
        with open(os.path.join(self.d, str(pid), "stat"), "w") as f:
            f.write("%d (lo destar) S %d 0 0\n" % (pid, ppid))

    def test_the_split_reads_supervisor_and_child(self):
        self.status(10, 1, 3000, 2000, 1000)
        self.status(11, 10, 600000, 200000, 390000, 10000)
        self.status(12, 1, 5, 5, 0)

        class Ls:
            proc = type("P", (), {"pid": 10})
        s = pilot10m.rss_split(Ls, proc=self.d)
        k = 1024
        self.assertEqual(s, {"child": 600000 * k, "child_anon": 200000 * k,
                             "child_file": 390000 * k, "child_shmem": 10000 * k,
                             "child_hwm": 600001 * k, "total": 603000 * k,
                             "total_anon": 202000 * k, "total_file": 391000 * k})

    def test_the_sampler_finds_the_child_once_and_again_when_it_goes(self):
        self.status(10, 1, 3000, 2000, 1000)
        self.status(11, 10, 600000, 200000, 390000)

        class Ls:
            proc = type("P", (), {"pid": 10})
        s = pilot10m.SplitSampler(Ls, every=3600, proc=self.d)
        self.addCleanup(s.stop)
        calls = []
        real = pilot10m.child_of
        with mock.patch.object(pilot10m, "child_of",
                               lambda pid, proc: calls.append(pid) or real(pid, proc)):
            self.assertEqual(s.sample()["child"], 600000 * 1024)
            self.assertEqual(s.sample()["child"], 600000 * 1024)
            self.assertEqual(len(calls), 1)
            shutil.rmtree(os.path.join(self.d, "11"))
            with self.assertRaises(SystemExit):  # gone, and no child left
                s.sample()
            self.status(12, 10, 700000, 300000, 390000)
            self.assertEqual(s.sample()["child"], 700000 * 1024)
            self.assertEqual(len(calls), 3)

    def test_a_server_without_exactly_one_child_is_an_error(self):
        self.status(10, 1, 1, 1, 0)
        with self.assertRaises(SystemExit):
            pilot10m.child_of(10, proc=self.d)
        self.status(11, 10, 1, 1, 0)
        self.status(13, 10, 1, 1, 0)
        with self.assertRaises(SystemExit):
            pilot10m.child_of(10, proc=self.d)


class Sampler(unittest.TestCase):
    def test_each_peak_and_the_split_at_the_total_peak(self):
        s = pilot10m.SplitSampler(None, read=lambda ls: (_ for _ in ()).throw(OSError()),
                                  every=0.01)
        s.add({"total": 10, "child_anon": 9, "child_file": 1})
        s.add({"total": 30, "child_anon": 5, "child_file": 25})
        s.add({"total": 20, "child_anon": 2, "child_file": 18})
        out = s.stop()
        self.assertEqual(out["peak"], {"total": 30, "child_anon": 9, "child_file": 25})
        self.assertEqual(out["at_total_peak"], {"total": 30, "child_anon": 5, "child_file": 25})

    def test_it_samples_until_stopped_and_skips_failed_reads(self):
        n = [0]

        def read(ls):
            n[0] += 1
            if n[0] % 2:
                raise SystemExit("going")
            return {"total": n[0]}
        s = pilot10m.SplitSampler(None, read=read, every=0.001)
        end = time.monotonic() + 10
        while n[0] < 10 and time.monotonic() < end:
            time.sleep(0.001)
        out = s.stop()
        self.assertGreaterEqual(n[0], 10, "the sampler read %d times in 10 s" % n[0])
        self.assertGreaterEqual(out["peak"]["total"], 10)
        self.assertEqual(out["peak"]["total"] % 2, 0)


class Idle(unittest.TestCase):
    def setUp(self):
        saved = pilot.DEADLINE[0]
        self.addCleanup(pilot.DEADLINE.__setitem__, 0, saved)
        pilot.DEADLINE[0] = pilot.now() + 3600

    def test_the_runs_deadline_stops_the_wait(self):
        pilot.DEADLINE[0] = pilot.now() + 5
        slept = []

        def sleep(s):  # the wait uses up the run's time
            slept.append(s)
            pilot.DEADLINE[0] = pilot.now() - 1
        with self.assertRaisesRegex(pilot.Stop, "before step idle 600s"):
            pilot10m.idle_points(None, pilot.now(), (600,), sleep=sleep, read=lambda ls: {})
        self.assertLessEqual(slept[0], 5)

    def test_points_wait_from_searchable_not_from_each_other(self):
        clock = [100.0]
        slept = []

        def sleep(s):
            slept.append(s)
            clock[0] += s
        out = pilot10m.idle_points(None, 95.0, (60, 180, 600), clock=lambda: clock[0],
                                   sleep=sleep, read=lambda ls: {"total": 1})
        self.assertEqual(slept, [55.0, 120.0, 420.0])
        self.assertEqual(list(out), ["60s", "180s", "600s"])
        self.assertEqual(out["600s"], {"total": 1, "at_s": 600.0})

    def test_a_point_already_passed_is_taken_at_once(self):
        out = pilot10m.idle_points(None, 0.0, (60,), clock=lambda: 70.0,
                                   sleep=lambda s: self.assertEqual(s, 0), read=lambda ls: {})
        self.assertEqual(out["60s"]["at_s"], 70.0)


class Summaries(unittest.TestCase):
    def test_the_file_list_mix_sums_both_legs(self):
        imp = {"read": 10_000_000, "leg1": {"findings": {"no_info": 3_400_000, "x": 1}},
               "leg2": {"findings": {"no_info": 5_100_000}}}
        self.assertEqual(pilot10m.file_list_mix(imp, {"torrents": 9_990_000, "files_partial": 8_600_000}),
                         {"read": 10_000_000, "no_info": 8_500_000, "no_info_pct": 85.0,
                          "stored": 9_990_000, "files_partial": 8_600_000})

    def test_a_leg_without_no_info_counts_zero(self):
        imp = {"read": 4, "leg1": {"findings": {}}, "leg2": {"findings": {"no_info": 1}}}
        self.assertEqual(pilot10m.file_list_mix(imp, {"torrents": 4, "files_partial": 1})
                         ["no_info_pct"], 25.0)


class UserReads(Tmp):
    def setUp(self):
        super().setUp()
        self.db = os.path.join(self.d, "lodestar.db")
        # 1..200 in job 1; job 2 shares 150..169 and adds 201..230.
        store(self.db, range(1, 231), {1: range(1, 201), 2: list(range(150, 170)) + list(range(201, 231))},
              hidden={3, 155, 205}, partial={1, 2})

    def test_the_names_sample_is_seeded_and_sized(self):
        a = pilot10m.op_names_sample(self.db, 50, 1)
        self.assertEqual(len(a), 50)
        self.assertEqual(len(set(a)), 50)
        self.assertEqual(a, pilot10m.op_names_sample(self.db, "50", "1"))
        self.assertNotEqual(sorted(a), sorted(pilot10m.op_names_sample(self.db, 50, 2)))
        self.assertEqual(len(pilot10m.op_names_sample(self.db, 1000, 1)), 230)

    def test_the_names_sample_of_an_empty_store_is_empty(self):
        db = os.path.join(self.d, "empty.db")
        store(db, [], {})
        self.assertEqual(pilot10m.op_names_sample(db, 10, 1), [])

    def test_the_job_sample_holds_only_the_jobs_hashes(self):
        s = pilot10m.op_job_sample(self.db, 2, 40, 11)
        self.assertEqual(len(s), 40)
        job2 = {h(i).hex() for i in list(range(150, 170)) + list(range(201, 231))}
        self.assertLessEqual(set(s), job2)
        self.assertEqual(len(set(s)), 40)
        self.assertEqual(s, pilot10m.op_job_sample(self.db, 2, 40, 11))

    def test_a_job_too_small_gives_a_short_sample(self):
        self.assertEqual(len(pilot10m.op_job_sample(self.db, 2, 60, 11)), 50)
        self.assertEqual(pilot10m.op_job_sample(self.db, 9, 5, 11), [])

    def test_the_snapshot_splits_the_jobs_and_counts_hidden_rows(self):
        snap = os.path.join(self.d, "snap.sqlite3")
        g = pilot10m.op_snapshot(self.db, snap, 1, 2)
        self.assertEqual(g, {"only1": {"rows": 180, "hidden": 1}, "both": {"rows": 20, "hidden": 1},
                             "new2": {"rows": 30, "hidden": 1}, "kept": {"rows": 50, "hidden": 2}})
        self.assertEqual(stat.S_IMODE(os.stat(snap).st_mode), 0o600)
        with self.assertRaises(SystemExit):
            pilot10m.op_snapshot(self.db, snap, 1, 2)

    def test_the_snapshot_refuses_a_link(self):
        snap = os.path.join(self.d, "snap.sqlite3")
        os.symlink(os.path.join(self.d, "elsewhere"), snap)
        with self.assertRaises(SystemExit):
            pilot10m.op_snapshot(self.db, snap, 1, 2)
        self.assertFalse(os.path.exists(os.path.join(self.d, "elsewhere")))

    def test_candidates_are_a_seeded_subset_of_their_group(self):
        snap = os.path.join(self.d, "snap.sqlite3")
        pilot10m.op_snapshot(self.db, snap, 1, 2)
        c = pilot10m.op_candidates(snap, "both", 5000, 8)
        self.assertEqual(sorted(c), sorted(h(i).hex() for i in range(150, 170)))
        self.assertEqual(c, pilot10m.op_candidates(snap, "both", 5000, 8))
        self.assertEqual(len(pilot10m.op_candidates(snap, "only1", 7, 7)), 7)
        with self.assertRaises(SystemExit):
            pilot10m.op_candidates(snap, "torrents", 1, 1)

    def test_the_removal_check_counts_by_join(self):
        snap = os.path.join(self.d, "snap.sqlite3")
        pilot10m.op_snapshot(self.db, snap, 1, 2)
        c = sqlite3.connect(self.db)
        # A removal that leaves two of job 1's own and loses one of job 2's.
        c.execute("DELETE FROM import_membership WHERE job = 1")
        c.execute("DELETE FROM torrents WHERE id BETWEEN 3 AND 149 OR id = 210")
        c.commit()
        c.close()
        out = pilot10m.op_removal_check(self.db, snap, 1, 2)
        self.assertEqual(out["job1_only_left_in_store"], 2 + 31)  # 1, 2 and 170..200
        self.assertEqual(out["job2_missing_from_store"], 1)
        self.assertEqual(out["job1_membership_rows_left"], 0)
        self.assertEqual(out["job2_membership_rows"], 50)

    def test_sizes_add_the_files_partial_count(self):
        saved = pilot.op_sizes
        self.addCleanup(setattr, pilot, "op_sizes", saved)
        pilot.op_sizes = lambda data: {"counts": {"torrents": 230}}
        out = pilot10m.op_sizes(self.d)
        self.assertEqual(out["counts"], {"torrents": 230, "files_partial": 2})


class AsUser(Tmp):
    def test_a_10m_read_round_trips_through_this_file(self):
        db = os.path.join(self.d, "lodestar.db")
        store(db, range(1, 11), {1: range(1, 11)})
        ls = pilot10m.Pilot10("/bin/true", self.d, self.d, os.getuid(), os.getgid(), self.d)
        ls.prefix = []  # this user already; the 1M tests cover the real prefix
        ls.env = dict(ls.env, PATH=os.environ.get("PATH", "/usr/bin:/bin"))
        self.assertEqual(ls.as_user("ping"), "ok")
        self.assertEqual(len(ls.as_user("names_sample", db, 5, 1)), 5)
        self.assertEqual(len(ls.as_user("job_sample", db, 1, 3, 1)), 3)
        with self.assertRaisesRegex(pilot.Stop, "the read candidates failed"):
            ls.as_user("candidates", os.path.join(self.d, "missing"), "both", 1, 1)


class Args(unittest.TestCase):
    BASE = ["--bin", "b", "--work", "w", "--user", "u", "--until", "1", "--pg-socket", "s",
            "--pg-password-file", "p"]

    def test_the_defaults_are_the_10m_runs(self):
        a = pilot10m.args(self.BASE)
        self.assertEqual((a.limit, a.pause_at, a.load_secs, a.idle_at, a.names_sample),
                         (10_000_000, 4_000_000, 20, (60, 180, 600), 1_000_000))
        self.assertEqual((a.preflight_free_gib, a.min_free_gib, a.kind), (150, 75, "bitmagnet"))

    def test_bad_values_are_refused(self):
        for extra in (["--pause-at", "0"], ["--pause-at", "10000000"], ["--idle-at", "30,600"],
                      ["--idle-at", "a"], ["--limit", "100", "--pause-at", "200"]):
            with self.assertRaises(SystemExit), open(os.devnull, "w") as null:
                import contextlib
                with contextlib.redirect_stderr(null):
                    pilot10m.args(self.BASE + extra)


class Floors(unittest.TestCase):
    def test_main_checks_the_stop_before_each_floor_step_in_order(self):
        src = inspect.getsource(pilot10m.main)
        self.assertEqual(tuple(re.findall(r'floor\(work, "(\w+)"\)', src)), pilot10m.FLOOR_STEPS)
        self.assertEqual(pilot10m.FLOOR_STEPS,
                         ("backup0", "write", "drain", "backup1", "restore", "remove"))
        # The only direct check in main is preflight's 150 GiB.
        self.assertEqual(re.findall(r'check_free\([^,]+, "(\w+)"', src), ["preflight"])

    def test_floor_refuses_a_step_it_doesnt_know(self):
        with self.assertRaises(ValueError):
            pilot10m.floor("/", "idle")


class Sentinel(Exception):
    pass


class MainWiring(unittest.TestCase):
    """main() up to the 1M preflight, which a sentinel replaces: no server,
    root or namespace needed."""

    def setUp(self):
        saved = (dict(pilot.LIMITS), pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0],
                 pilot10m.MIN_FREE, dict(pilot.PARTIAL))

        def restore():
            pilot.LIMITS.clear()
            pilot.LIMITS.update(saved[0])
            pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0], pilot10m.MIN_FREE = saved[1:5]
            pilot.PARTIAL.clear()
            pilot.PARTIAL.update(saved[5])
        self.addCleanup(restore)
        self.reached = []

        def preflight(a):
            self.reached.append(a)
            raise Sentinel()
        p = mock.patch.object(pilot, "preflight", preflight)
        p.start()
        self.addCleanup(p.stop)

    def argv(self, until, *extra):
        return ["--bin", "b", "--work", "/nonexistent/w", "--user", "u", "--until", str(until),
                "--pg-socket", "s", "--pg-password-file", "p", *extra]

    def free(self, gib):
        return mock.patch.object(pilot, "free_bytes", lambda path: gib * GIB)

    def test_an_until_in_the_past_stops_before_preflight(self):
        with self.assertRaisesRegex(pilot.Stop, "ran out before step preflight"):
            pilot10m.main(self.argv(int(time.time()) - 60))
        self.assertEqual(self.reached, [])

    def test_as_root_149_gib_free_stops_at_the_150_gib_preflight(self):
        with mock.patch.object(pilot10m.os, "geteuid", return_value=0), self.free(149):
            with self.assertRaisesRegex(pilot.Stop, "under 150 GiB before step preflight"):
                pilot10m.main(self.argv(int(time.time()) + 3600))
        self.assertEqual(self.reached, [])
        with mock.patch.object(pilot10m.os, "geteuid", return_value=0), self.free(150):
            with self.assertRaises(Sentinel):
                pilot10m.main(self.argv(int(time.time()) + 3600))

    def test_min_free_gib_reaches_the_1m_modules_check(self):
        with mock.patch.object(pilot10m.os, "geteuid", return_value=1000), self.free(1):
            with self.assertRaises(Sentinel):  # not root: the 150 GiB check is the 1M preflight's
                pilot10m.main(self.argv(int(time.time()) + 3600, "--min-free-gib", "42"))
        self.assertIs(pilot.check_free, pilot10m.check_free)
        self.assertEqual(pilot.MIN_FREE, 42 * GIB)
        with self.free(42):
            pilot.check_free("/", "write")
        with self.free(41), self.assertRaisesRegex(pilot.Stop, "under 42 GiB before step write"):
            pilot.check_free("/", "write")
        with self.free(41), self.assertRaisesRegex(pilot.Stop, "under 42 GiB before step drain"):
            pilot10m.floor("/", "drain")
        self.assertLessEqual(pilot.DEADLINE[0], pilot.now() + 3600)


if __name__ == "__main__":
    unittest.main()
