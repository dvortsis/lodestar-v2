"""pilot50m.py's parts that need no server, root or network: the 50M
limits and floors, the RSS split's shared memory and line, source C's
checks, the legs (with a fake server), the totals, the file-list mix, the
fields, the removal reads, the deletion, an `--as-user` read through a real
child, and the arguments. The 10M and 1M drivers' own tests cover the
parts this file reuses (`../10m/test_pilot10m.py`, `../10m/test_diag10m.py`,
`../1m/test_pilot.py`).
Run from this folder: python3 -m unittest test_pilot50m"""
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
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
                 pilot10m.MIN_FREE, pilot10m.check_free, pilot10m.split, list(pilot50m.FREE_SEEN))

        def restore():
            pilot.LIMITS.clear()
            pilot.LIMITS.update(saved[0])
            pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0] = saved[1:4]
            pilot10m.MIN_FREE, pilot10m.check_free, pilot10m.split = saved[4:7]
            pilot50m.FREE_SEEN[:] = saved[7]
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

    def test_the_floor_steps_follow_the_legs(self):
        self.assertEqual(pilot50m.floor_steps(("C", "A", "B")),
                         ("backup0", "write C", "drain C", "write A", "drain A", "write B",
                          "drain B", "backup1", "restore", "remove"))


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


class Legs(Tmp):
    def setUp(self):
        super().setUp()
        for target, value in (
                ("drain", lambda ls, lim, s: (30.0, {"stored_torrents": 1300,
                                                     "searchable_torrents": 1300}, {"peak": {}})),
                ("check_free", lambda path, step, minimum=None: 500 * GIB)):
            p = mock.patch.object(pilot50m if target == "check_free" else pilot, target, value)
            p.start()
            self.addCleanup(p.stop)
        p = mock.patch.object(pilot10m, "SplitSampler", lambda ls: mock.Mock(stop=lambda: {}))
        p.start()
        self.addCleanup(p.stop)
        p = mock.patch.object(pilot50m.time, "sleep", lambda s: None)
        p.start()
        self.addCleanup(p.stop)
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


class Summaries(unittest.TestCase):
    def leg(self, read, new, merged, write, drain):
        return {"counters": {"read": read, "new": new, "merged": merged}, "write_s": write,
                "drain": {"searchable_s": drain}}

    def test_totals_add_the_legs_write_and_drain(self):
        t = pilot50m.totals({"C": self.leg(100, 100, 0, 10, 20), "A": self.leg(60, 20, 40, 5, 5)})
        self.assertEqual((t["read"], t["new"], t["merged"]), (160, 120, 40))
        self.assertEqual((t["write_s"], t["drain_s"], t["end_to_end_s"]), (15, 25, 40))
        self.assertEqual(t["end_to_end_per_s"], 4.0)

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
        out = pilot50m.gib_bigs({"a": 10 ** 11, "b": [99_999_999_999, True], "c": {"d": 3 * GIB * 100},
                                 "e": 1.5e12})
        self.assertEqual(out, {"a": "93.13 GiB", "b": [99_999_999_999, True],
                               "c": {"d": "300.00 GiB"}, "e": 1.5e12})

    def test_the_report_passes_through_it(self):
        import io
        buf = io.StringIO()
        with mock.patch.object(pilot50m, "main", lambda argv: {"total": 2 * 10 ** 11}), \
                mock.patch.object(pilot, "cleanup", lambda: None):
            pilot50m.run([], buf)
        self.assertIn('"total": "186.26 GiB"', buf.getvalue())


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
