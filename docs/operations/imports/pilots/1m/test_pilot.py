"""pilot.py's and overlap.py's parts that need no server, root or network:
the report's scrub and summaries, the user check, the two write legs (with a
fake process), the stop path's clean-up, how processes are started, the
reads the pilot user runs, the limits, and the overlap file.
Run from this folder: python3 -m unittest test_pilot"""
import io
import json
import os
import sqlite3
import stat
import subprocess
import tempfile
import types
import unittest

import overlap
import pilot

H1 = "0123456789abcdef0123456789abcdef01234567"
H2 = bytes.fromhex("89abcdef0123456789abcdef0123456789abcdef")


class Scrub(unittest.TestCase):
    def test_a_report_without_names_or_hashes_is_unchanged(self):
        r = {"import": {"read": 1000123, "control": "paused", "findings": {"name_lossy": 4}},
             "load": {"keyword": {"p95_ms": 4.1}, "errors_500": 0},
             "machine": {"cpu": "Some CPU @ 2.10GHz", "nproc": 4}}
        clean, n = pilot.scrub(r, {"zelkanor", "zelkanor river"})
        self.assertEqual((clean, n), (r, 0))

    def test_hashes_queries_and_tokens_are_withheld(self):
        r = {"a": H1, "b": "hash:" + H1.upper(), "c": ["x", "Zelkanor River"], "d": "zelkanor",
             H1: 1, "e": {"f": "keep"}}
        clean, n = pilot.scrub(r, {"zelkanor", "zelkanor river"})
        text = json.dumps(clean)
        self.assertNotIn(H1, text.lower())
        self.assertNotIn("zelkanor", text.lower())
        self.assertEqual(n, 5)
        self.assertEqual(clean["e"], {"f": "keep"})
        self.assertEqual(clean["c"][0], "x")

    def test_the_drivers_own_keys_and_labels_survive_common_words(self):
        # Real names hold words like these; the report's keys and the
        # driver's own labels mustn't be withheld for it.
        r = {"counters": {"new": 5, "merged": 1}, "index_live": {"live": 3, "stale": 0},
             "control": "paused", "source": "bitmagnet", "phase": "reading", "hot": 0}
        clean, n = pilot.scrub(r, {"new", "live", "paused", "bitmagnet", "reading", "hot"})
        self.assertEqual((clean, n), (r, 0))

    def test_a_tokens_part_of_a_longer_value_isnt_a_match(self):
        clean, n = pilot.scrub({"phase": "searchable"}, {"able"})
        self.assertEqual((clean, n), ({"phase": "searchable"}, 0))

    def test_secrets_of_the_query_mix_cover_tokens_and_whole_queries(self):
        qs = [("keyword", "the zelkanor"), ("file", "file:(ext:flac size:>50MB) river"),
              ("field", "size:>1GB")]
        s = pilot.secrets_of(qs)
        for want in ("the zelkanor", "zelkanor", "the", "river",
                     "file:(ext:flac size:>50MB) river"):
            self.assertIn(want, s)
        for structural in ("file", "ext", "flac", "size"):
            self.assertNotIn(structural, s)


class Summaries(unittest.TestCase):
    def test_inspect_keeps_the_adapter_and_counts_only(self):
        out = {"source": "bitmagnet", "adapter_version": 3, "dataset": "0011223344556677",
               "schema": "8899aabbccddeeff", "capabilities": {"files": True}, "rows": 12403806,
               "rows_counted": False, "bytes_per_torrent": 2048, "bytes_needed": 1,
               "bytes_free": 2, "enough_space": True, "existing_job": None}
        self.assertEqual(pilot.inspect_summary(out), {
            "source": "bitmagnet", "rows": 12403806, "rows_counted": False, "enough_space": True})

    def test_the_refusal_label_ends_its_line(self):
        err = "lodestar import: /a/[copy]/x.sqlite3 can't be read [source_unavailable]\n"
        self.assertEqual(pilot.refusal_label(err), "source_unavailable")
        self.assertIsNone(pilot.refusal_label("no label here"))
        self.assertIsNone(pilot.refusal_label("a [word] mid-line, then more\n"))
        # A label the driver doesn't know is never passed on.
        self.assertEqual(pilot.refusal_label("x [zelkanor_river]\n"), "other")

    def test_the_review_queue_is_counts_and_never_its_cursor(self):
        q = {"quarantine": [{"at": 1}] * 1000, "decisions_30d": [{}, {}],
             "next_cursor": "1700000000." + H1}
        got = pilot.queue_summary(q)
        self.assertEqual(got, {"quarantine_page": 1000, "decisions_30d_page": 2, "more": True})
        self.assertNotIn(H1, json.dumps(got))
        self.assertEqual(pilot.queue_summary({"quarantine": [], "next_cursor": None}),
                         {"quarantine_page": 0, "more": False})


class Users(unittest.TestCase):
    def pw(self, uid=990, gid=990, shell="/usr/sbin/nologin"):
        return lambda name: types.SimpleNamespace(pw_uid=uid, pw_gid=gid, pw_shell=shell)

    def test_an_unprivileged_user_with_no_groups_passes(self):
        self.assertEqual(pilot.user_ids("p", self.pw(), lambda n, g: [g]), (990, 990))

    def test_root_extra_groups_and_a_login_shell_stop(self):
        for pw, groups in ((self.pw(uid=0), [990]), (self.pw(gid=0), [0]),
                           (self.pw(), [990, 27]), (self.pw(shell="/bin/bash"), [990])):
            with self.assertRaises(pilot.Stop):
                pilot.user_ids("p", pw, lambda n, g, gs=groups: gs)


class FakeProc:
    """`import start`: runs `polls` wait() rounds, then exits writing `out`
    (or sooner, once signalled, writing `on_sigint`)."""

    def __init__(self, stdout, polls, out, on_sigint=None):
        self.stdout, self.polls, self.out, self.on_sigint = stdout, polls, out, on_sigint
        self.returncode, self.signalled = None, False

    def wait(self, timeout=None):
        if self.returncode is not None:
            return self.returncode
        if self.polls > 0:
            self.polls -= 1
            raise subprocess.TimeoutExpired("import", timeout)
        self.stdout.write(json.dumps(self.on_sigint if self.signalled else self.out))
        self.stdout.flush()
        self.returncode = 0
        return 0

    def send_signal(self, _):
        self.signalled, self.polls = True, 0

    def poll(self):
        return self.returncode

    def kill(self):
        self.returncode = -9


class FakeLs:
    def __init__(self, tmp, reads, polls, leg1, on_sigint, leg2, final):
        self.tmp, self.reads, self.polls = tempfile.mkdtemp(dir=tmp), list(reads), polls
        self.leg1, self.on_sigint, self.leg2, self.final = leg1, on_sigint, leg2, final
        self.n, self.calls = 0, []

    def logfile(self, name):
        self.n += 1
        return pilot.root_file(os.path.join(self.tmp, "%02d-%s" % (self.n, name)), "")

    def popen(self, *args, stdout, stderr):
        self.calls.append(args)
        self.proc = FakeProc(stdout, self.polls, self.leg1, self.on_sigint)
        return self.proc

    def cli(self, *args, check=True, limit=None):
        self.calls.append(args)
        if args[:2] == ("import", "status") and self.proc.returncode is None:
            r = self.reads.pop(0) if self.reads else None
            body = "" if r is None else json.dumps([{"counters": {"read": r}}])
        elif args[:2] == ("import", "status"):
            body = json.dumps([self.final])
        else:
            body = json.dumps(self.leg2)
        return types.SimpleNamespace(stdout=body, returncode=0), 2.0


def leg(ended, read):
    return {"ended": ended, "counters": {"read": read}, "this_run": {"records": read},
            "findings": {}}


class WriteLegs(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.src = ["--source", "bitmagnet"]

    def fake(self, **kw):
        base = dict(reads=[None, 500, 1500], polls=10, leg1=leg("paused", 10000),
                    on_sigint=leg("paused", 1500), leg2=leg("paused", 8500),
                    final={"counters": {"read": 10003}, "phase": "reading", "control": "paused"})
        base.update(kw)
        return FakeLs(self.tmp.name, **base)

    def test_a_sigint_pause_then_a_resume_for_the_rest(self):
        ls = self.fake()
        got = pilot.write_legs(ls, self.src, 10000, 1000)
        self.assertTrue(ls.proc.signalled)
        resume = [c for c in ls.calls if c[:2] == ("import", "resume")][0]
        self.assertEqual(resume, ("import", "resume", "1", *self.src, "--limit", "8500", "--json"))
        self.assertEqual((got["read"], got["overshoot"]), (10003, 3))
        self.assertEqual(got["sigint"]["read_seen"], 1500)
        self.assertEqual(got["leg2"]["limit"], 8500)
        self.assertEqual(got["write_s"], round(got["leg1"]["s"] + got["leg2"]["s"], 3))

    def test_leg_one_at_the_limit_is_a_stop(self):
        ls = self.fake(on_sigint=leg("paused", 10000))
        with self.assertRaisesRegex(pilot.Stop, "reached the limit"):
            pilot.write_legs(ls, self.src, 10000, 1000)

    def test_leg_one_ending_without_the_pause_is_a_stop(self):
        ls = self.fake(reads=[None], polls=1, leg1=leg("paused", 10000))
        with self.assertRaisesRegex(pilot.Stop, "without the planned pause"):
            pilot.write_legs(ls, self.src, 10000, 1000)
        ls = self.fake(on_sigint=leg("done", 1500))
        with self.assertRaisesRegex(pilot.Stop, "without the planned pause"):
            pilot.write_legs(ls, self.src, 10000, 1000)

    def test_a_source_that_runs_out_in_leg_two_is_a_stop(self):
        ls = self.fake(leg2=leg("done", 3000))
        with self.assertRaisesRegex(pilot.Stop, "leg 2 ended"):
            pilot.write_legs(ls, self.src, 10000, 1000)


class StopPath(unittest.TestCase):
    def test_a_stop_reports_scrubbed_and_unlinks_what_root_made(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        made = [os.path.join(tmp.name, n) for n in ("reader_pw", "overlap.sqlite3")]
        saved = pilot.main
        self.addCleanup(setattr, pilot, "main", saved)
        self.addCleanup(pilot.PARTIAL.clear)
        self.addCleanup(pilot.SECRETS.clear)

        def stopping(argv=None):
            for p in made:
                open(p, "w").close()
                pilot.CLEANUP.append(p)
            pilot.SECRETS.add("zelkanor")
            pilot.PARTIAL.update({"leak": "zelkanor", "hash": H1, "read": 7})
            raise pilot.Stop("STOP: leg 1 exited 1")

        pilot.main = stopping
        out = io.StringIO()
        with self.assertRaises(pilot.Stop):
            pilot.run([], out)
        got = json.loads(out.getvalue())
        self.assertEqual(got["stopped"], "STOP: leg 1 exited 1")
        self.assertEqual((got["leak"], got["hash"], got["read"], got["withheld"]),
                         (pilot.WITHHELD, pilot.WITHHELD, 7, 2))
        for p in made:
            self.assertFalse(os.path.exists(p))
        self.assertEqual(pilot.CLEANUP, [])


class UserReads(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.d = self.tmp.name

    def test_hidden_lists_only_rows_a_rule_hides(self):
        db = os.path.join(self.d, "s.db")
        c = sqlite3.connect(db)
        c.execute("CREATE TABLE torrents (info_hash BLOB, flags INTEGER)")
        a, b = bytes(20), b"\x01" * 20
        c.executemany("INSERT INTO torrents VALUES (?, ?)",
                      [(a, pilot.FLAGGED), (b, pilot.HIDDEN | pilot.FLAGGED)])
        c.commit()
        c.close()
        self.assertEqual(pilot.op_hidden(db), [b.hex()])
        self.assertEqual(pilot.op_present(db), sorted([a.hex(), b.hex()]))

    def test_the_restore_copy_takes_regular_files_and_refuses_links(self):
        src, dst = os.path.join(self.d, "b"), os.path.join(self.d, "r")
        os.mkdir(src)
        for n, body in (("lodestar.db", b"db"), ("README.txt", b"r"), ("config.toml", b"c")):
            with open(os.path.join(src, n), "wb") as f:
                f.write(body)
        pilot.op_copy(src, dst)
        self.assertEqual(sorted(os.listdir(dst)), ["config.toml", "lodestar.db"])
        with open(os.path.join(dst, "lodestar.db"), "rb") as f:
            self.assertEqual(f.read(), b"db")
        os.symlink("/etc/hostname", os.path.join(src, "seal.key"))
        with self.assertRaises(SystemExit):
            pilot.op_copy(src, os.path.join(self.d, "r2"))

    def test_root_files_are_new_private_and_never_through_a_link(self):
        p = os.path.join(self.d, "log")
        with pilot.root_file(p, "x"):
            pass
        self.assertEqual(stat.S_IMODE(os.stat(p).st_mode), 0o600)
        with self.assertRaises(FileExistsError):
            pilot.root_file(p, "y")
        link = os.path.join(self.d, "link")
        os.symlink(os.path.join(self.d, "elsewhere"), link)
        with self.assertRaises(OSError):
            pilot.root_file(link, "z")
        self.assertFalse(os.path.exists(os.path.join(self.d, "elsewhere")))


class Namespace(unittest.TestCase):
    def dev(self, names):
        f = tempfile.NamedTemporaryFile("w", delete=False)
        f.write("Inter-| head\n face |bytes\n")
        for n in names:
            f.write("%6s: 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n" % n)
        f.close()
        self.addCleanup(os.remove, f.name)
        return f.name

    def test_only_lo_counts_as_isolated(self):
        self.assertEqual(pilot.interfaces(self.dev(["lo"])), ["lo"])
        self.assertEqual(pilot.interfaces(self.dev(["lo", "eth0"])), ["eth0", "lo"])


class Overlap(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.out = os.path.join(self.tmp.name, "o.sqlite3")

    def test_it_holds_the_shared_hashes_and_new_ones_mode_600_without_a_wal(self):
        shared = [bytes.fromhex(H1), H2]
        t, files = overlap.write(self.out, shared, 30)
        self.assertEqual(t, 32)
        self.assertGreaterEqual(files, 32)
        self.assertEqual(stat.S_IMODE(os.stat(self.out).st_mode), 0o600)
        self.assertEqual(os.listdir(self.tmp.name), ["o.sqlite3"])
        c = sqlite3.connect(self.out)
        hs = {bytes(r[0]) for r in c.execute("SELECT info_hash FROM torrents")}
        self.assertTrue(set(shared) <= hs)
        self.assertEqual(len(hs), 32)
        self.assertEqual(c.execute("PRAGMA user_version").fetchone()[0], 3)
        self.assertEqual(c.execute("PRAGMA journal_mode").fetchone()[0], "delete")
        c.close()

    def test_new_hashes_are_made_up_and_stable(self):
        self.assertEqual(overlap.new_hashes(3), overlap.new_hashes(3))
        self.assertNotEqual(overlap.new_hashes(1, 1), overlap.new_hashes(1, 2))

    def test_it_refuses_an_existing_file_and_bad_hashes(self):
        open(self.out, "w").close()
        with self.assertRaises(FileExistsError):
            overlap.write(self.out, [H2], 1)
        with self.assertRaises(ValueError):
            overlap.write(self.out + "2", [b"short"], 1)


class Processes(unittest.TestCase):
    """Every process the pilot user runs has no stdin and a session of its
    own, so no controlling terminal: it can't reach the operator's console."""

    def setUp(self):
        self.seen = []
        saved = (pilot.subprocess.run, pilot.subprocess.Popen)
        self.addCleanup(lambda: (setattr(pilot.subprocess, "run", saved[0]),
                                 setattr(pilot.subprocess, "Popen", saved[1])))

        def fake(cmd, **kw):
            self.seen.append((cmd, kw))
            # a pid past pid_max: never a real process, should anything signal it
            return types.SimpleNamespace(stdout="[]", stderr="", returncode=0, pid=1 << 30)

        pilot.subprocess.run = fake
        pilot.subprocess.Popen = fake
        self.ls = pilot.Pilot("/bin/true", "/nonexistent", tempfile.mkdtemp(), 990, 991, "/x")
        self.addCleanup(pilot.RUNNING.clear)

    def test_commands_reads_and_the_server_get_no_terminal(self):
        self.ls.cli("import", "status", "1", "--json")
        self.ls.as_user("ping")
        self.ls.popen("serve", stdout=None, stderr=None)
        self.assertEqual(len(self.seen), 3)
        for cmd, kw in self.seen:
            self.assertEqual(cmd[:len(self.ls.prefix)], pilot.setpriv(990, 991))
            self.assertIs(kw["stdin"], subprocess.DEVNULL)
            self.assertTrue(kw["start_new_session"])
            self.assertNotIn("LODESTAR_ALLOW_ROOT", kw["env"])
            self.assertNotIn("PUID", kw["env"])


class ShownSample(unittest.TestCase):
    """The removal check samples rows search shows before the removal, so
    rows the default search leaves out (hidden, Adult) never count as
    missing afterwards (R2's 46 of 50)."""

    def ls(self, shown):
        def search(q):
            return 0.0, {"hits": [1] if q[len("hash:"):] in shown else []}
        return types.SimpleNamespace(search=search)

    def test_only_shown_rows_are_sampled_and_tries_are_counted(self):
        hashes = ["%040x" % i for i in range(100)]
        shown = set(hashes[::2])  # every other row is Adult or hidden
        got, tries = pilot.shown_sample(self.ls(shown), hashes, 25, 8)
        self.assertEqual(len(got), 25)
        self.assertTrue(set(got) <= shown)
        # It stops at the 25th shown row: every row tried is either in the
        # sample or not shown, and the last one tried is in the sample.
        order = list(hashes)
        __import__("random").Random(8).shuffle(order)
        self.assertEqual(order[:tries], [h for h in order[:tries] if h in got or h not in shown])
        self.assertEqual(sum(1 for h in order[:tries] if h in shown), 25)
        self.assertIn(order[tries - 1], got)
        # Seeded: the same sample again, in a shuffled order, not the input's.
        self.assertEqual(got, pilot.shown_sample(self.ls(shown), hashes, 25, 8)[0])
        self.assertNotEqual(got, [h for h in hashes if h in shown][:25])

    def test_too_few_shown_rows_give_a_short_sample_within_the_cap(self):
        hashes = ["%040x" % i for i in range(30)]
        got, tries = pilot.shown_sample(self.ls(set(hashes[:3])), hashes, 25, 1)
        self.assertEqual((sorted(got), tries), (sorted(hashes[:3]), 30))
        got, tries = pilot.shown_sample(self.ls(set()), hashes, 25, 1, cap=10)
        self.assertEqual((got, tries), ([], 10))


class FullSamples(unittest.TestCase):
    def test_a_short_sample_is_a_stop(self):
        pilot.full_samples(["a"] * 50, ["b"] * 25, ["c"] * 25)
        for short in ((49, 25, 25), (50, 0, 25), (50, 25, 24), (0, 0, 0)):
            with self.assertRaisesRegex(pilot.Stop, "too few rows"):
                pilot.full_samples(*(["x"] * n for n in short))


class AsUser(unittest.TestCase):
    def test_a_read_round_trips_through_a_child_and_json(self):
        d = tempfile.mkdtemp()
        self.addCleanup(lambda: __import__("shutil").rmtree(d))
        with open(os.path.join(d, "f"), "wb") as f:
            f.write(b"x" * 123)
        ls = pilot.Pilot("/bin/true", d, d, os.getuid(), os.getgid(), d)
        ls.prefix = []  # this user already; the real prefix is tested above
        ls.env = dict(ls.env, PATH=os.environ.get("PATH", "/usr/bin:/bin"))
        self.assertEqual(ls.as_user("ping"), "ok")
        self.assertEqual(ls.as_user("du", d), 123)
        with self.assertRaisesRegex(pilot.Stop, "the read du failed"):
            ls.as_user("du", os.path.join(d, "missing", "x"), 1)


class Limits(unittest.TestCase):
    def test_until_becomes_the_deadline_when_it_comes_first(self):
        # wall 1000 s since the epoch, read at monotonic 50; own limit at 5000.
        self.assertEqual(pilot.deadline_from(1600, 1000, 50, 5000), 650)
        self.assertEqual(pilot.deadline_from(99999, 1000, 50, 5000), 5000)
        self.assertLess(pilot.deadline_from(900, 1000, 50, 5000), 50)  # already past

    def test_free_space_under_the_floor_is_a_stop(self):
        d = tempfile.mkdtemp()
        self.assertGreater(pilot.check_free(d, "x", minimum=1), 0)
        with self.assertRaisesRegex(pilot.Stop, "under 50 GiB before step write"):
            pilot.check_free(d, "write", minimum=1 << 62)
        self.assertEqual(pilot.MIN_FREE, 50 << 30)

    def test_user_pids_reads_the_real_uid(self):
        self.assertIn(os.getpid(), pilot.user_pids(os.getuid()))
        self.assertNotIn(os.getpid(), pilot.user_pids(os.getuid() + 4242))

    def test_the_driver_stops_within_six_hours_and_until_caps_each_step(self):
        self.assertEqual(pilot.LIMITS["run"], 6 * 3600)
        saved = pilot.DEADLINE[0]
        self.addCleanup(pilot.DEADLINE.__setitem__, 0, saved)
        pilot.DEADLINE[0] = pilot.now() + 100
        self.assertLessEqual(pilot.capped(3600), 100)
        pilot.DEADLINE[0] = pilot.now() - 1
        with self.assertRaises(pilot.Stop):
            pilot.capped(3600)
        with self.assertRaises(pilot.Stop):
            pilot.check_deadline("drain")


if __name__ == "__main__":
    unittest.main()
