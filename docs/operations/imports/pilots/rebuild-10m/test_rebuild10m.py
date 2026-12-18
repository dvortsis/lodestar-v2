"""Tests for rebuild10m.py. Run from this folder:

  python3 -m unittest test_rebuild10m

None needs root, PostgreSQL, Docker or a Lodestar binary: the reader's
rotation runs against a fake psql, and the threads against fake servers.
"""
import base64
import hashlib
import hmac
import io
import json
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.parse

import rebuild10m as rb
import pilot
from pilot import Stop


class Case(unittest.TestCase):
    """Puts the three stop signals' handlers back after each test: the
    driver's own stops set them to ignore what follows."""

    def setUp(self):
        for s_ in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
            self.addCleanup(signal.signal, s_, signal.getsignal(s_))


class Scram(Case):
    def test_the_verifier_is_postgresqls_format_and_derivation(self):
        salt = b"0123456789abcdef"
        v = rb.scram_verifier("pencil", salt=salt)
        head, keys = v.split("$", 1)[1].split("$")
        it, s = head.split(":")
        stored, server = keys.split(":")
        self.assertEqual(v.split("$")[0], "SCRAM-SHA-256")
        self.assertEqual((it, base64.b64decode(s)), ("4096", salt))
        salted = hashlib.pbkdf2_hmac("sha256", b"pencil", salt, 4096)
        ck = hmac.new(salted, b"Client Key", "sha256").digest()
        self.assertEqual(base64.b64decode(stored), hashlib.sha256(ck).digest())
        self.assertEqual(base64.b64decode(server),
                         hmac.new(salted, b"Server Key", "sha256").digest())

    def test_a_fresh_salt_each_time_and_never_the_password(self):
        a, b = rb.scram_verifier("pencil"), rb.scram_verifier("pencil")
        self.assertNotEqual(a, b)
        self.assertNotIn("pencil", a)


class Url(Case):
    def test_the_socket_folder_is_the_encoded_host(self):
        u = rb.pg_url("p@ss/w:rd", "/w/run/pgsock")
        self.assertEqual(u, "postgresql://bitmagnet_reader:p%40ss%2Fw%3Ard@%2Fw%2Frun%2Fpgsock/bitmagnet")
        self.assertEqual(urllib.parse.unquote(u.split("@")[1].split("/")[0]), "/w/run/pgsock")


class FakePg:
    """The admin's commands against one role: `psql` on stdin (ALTER ROLE
    sets the verifier; reader-role.sql puts back the standing password) and
    `sh -c` logins, checked against the current password. Records argv and
    stdin of each call."""

    STANDING = "standing-password"

    def __init__(self):
        self.password = self.STANDING
        self.calls = []
        self.fail_role_sql = False

    def __call__(self, argv, input, **kw):
        self.calls.append((argv, input))
        if "sh" in argv:
            pw = input.strip() if "head -n 1" in argv[-1] else self.STANDING
            if pw == self.password:
                return subprocess.CompletedProcess(argv, 0, "", "")
            return subprocess.CompletedProcess(
                argv, 2, "", 'psql: FATAL:  password authentication failed for user "x"')
        if "bitmagnet_reader is ready" in input:  # reader-role.sql
            if self.fail_role_sql:
                return subprocess.CompletedProcess(argv, 3, "", "STOP")
            self.password = self.STANDING
            return subprocess.CompletedProcess(argv, 0, "bitmagnet_reader is ready\n", "")
        assert input.startswith("SET log_statement = 'none';"), "statement logging stays on"
        if "ALTER ROLE" in input:
            v = input.split("PASSWORD '", 1)[1].split("'", 1)[0]
            assert v.startswith("SCRAM-SHA-256$")
            self.password = ("verifier", v)  # logins with anything else fail
            self.verifier = v
        return subprocess.CompletedProcess(argv, 0, "", "")


def admin():
    a = rb.Admin.__new__(rb.Admin)
    a.prefix, a.secret, a.socket, a.env, a.host = ["X"], "/run/secrets/reader_pw", "/sock", None, []
    return a


class ReaderRotation(Case):
    def setUp(self):
        pilot.SECRETS.clear()
        self.sql = tempfile.NamedTemporaryFile("w", suffix=".sql", delete=False)
        self.sql.write("-- reader-role.sql\n\\echo 'bitmagnet_reader is ready'\n")
        self.sql.close()

    def reader(self, pg):
        return rb.Reader(admin(), run=pg, role_sql=self.sql.name)

    def test_rotate_sends_only_a_verifier_and_restore_checks_both_ways(self):
        pg = FakePg()
        r = self.reader(pg)
        pw = r.rotate()
        self.assertTrue(r.rotated)
        self.assertEqual(len(pw), 48)
        sent = "".join(i for _, i in pg.calls)
        argv = " ".join(" ".join(a) for a, _ in pg.calls)
        self.assertNotIn(pw, sent)  # the server gets its verifier only
        self.assertNotIn(pw, argv)
        self.assertIn(pw, pilot.SECRETS)  # a slip into the report is withheld
        pg.password = pw  # what the verifier stands for, for the next logins
        self.assertTrue(r.restore())
        self.assertEqual(pg.password, FakePg.STANDING)
        logins = [(a, i) for a, i in pg.calls if "sh" in a][-2:]
        self.assertIn("cat /run/secrets/reader_pw", logins[0][0][-1])  # standing: read inside
        self.assertEqual(logins[1][1].strip(), pw)  # the leg's: on stdin, refused
        self.assertIsNone(r.pw)
        n = len(pg.calls)
        self.assertTrue(r.restore())  # again: nothing runs
        self.assertEqual(len(pg.calls), n)

    def test_a_standing_password_that_fails_stops_with_nothing_changed(self):
        pg = FakePg()
        pg.password = "something else"
        r = self.reader(pg)
        with self.assertRaises(Stop):
            r.rotate()
        self.assertFalse(r.rotated)
        self.assertFalse(any("ALTER ROLE" in i for _, i in pg.calls))
        self.assertTrue(r.restore())

    def test_a_failed_reader_role_sql_reports_false_then_retries(self):
        pg = FakePg()
        r = self.reader(pg)
        r.rotate()
        pg.fail_role_sql = True
        self.assertFalse(r.restore())
        pg.fail_role_sql = False
        self.assertTrue(r.restore())

    def test_a_leg_password_still_accepted_is_not_restored(self):
        pg = FakePg()
        r = self.reader(pg)
        r.rotate()
        saved = pg.__call__

        def accept_all(argv, input, **kw):
            if "sh" in argv:
                return subprocess.CompletedProcess(argv, 0, "", "")
            return saved(argv, input, **kw)
        r.run = accept_all
        self.assertFalse(r.restore())

    def test_run_restores_on_a_stop_after_the_rotation(self):
        pg = FakePg()
        r = self.reader(pg)
        pg.password = r.rotate()
        rb.READER[0] = r
        saved = rb.main
        rb.main = lambda argv=None: (_ for _ in ()).throw(Stop("STOP: test"))
        out = io.StringIO()
        try:
            with self.assertRaises(Stop):
                rb.run([], out=out)
        finally:
            rb.main, rb.READER[0] = saved, None
            pilot.PARTIAL.clear()
        self.assertEqual(pg.password, FakePg.STANDING)
        self.assertEqual(json.loads(out.getvalue())["reader"], {"rotated": True, "restored": True})


class Signals(Case):
    def test_sigterm_and_sighup_reach_the_restore(self):
        for sig in (signal.SIGTERM, signal.SIGHUP):
            pilot.SECRETS.clear()
            sql = tempfile.NamedTemporaryFile("w", suffix=".sql", delete=False)
            sql.write("\\echo 'bitmagnet_reader is ready'\n")
            sql.close()
            pg = FakePg()
            r = rb.Reader(admin(), run=pg, role_sql=sql.name)

            def main(argv=None):
                pg.password = r.rotate()
                rb.READER[0] = r
                os.kill(os.getpid(), sig)  # as `systemctl stop` or a closed console would
                raise AssertionError("the signal didn't stop the run")
            saved, before = rb.main, signal.getsignal(sig)
            rb.main = main
            out = io.StringIO()
            try:
                with self.assertRaises(Stop):
                    rb.run([], out=out)
            finally:
                rb.main, rb.READER[0] = saved, None
                pilot.PARTIAL.clear()
            self.assertEqual(pg.password, FakePg.STANDING)
            rep = json.loads(out.getvalue())
            self.assertEqual(rep["reader"], {"rotated": True, "restored": True})
            self.assertEqual(rep["stopped"], "STOP: signal %d" % sig)
            self.assertIs(signal.getsignal(sig), before)  # put back after the run


class SecondSignal(Case):
    def test_a_second_sigterm_during_the_restore_still_gets_the_report(self):
        """r3: the unit's stop signalled again while the driver was putting
        the reader back, and run.json came out empty."""
        pilot.SECRETS.clear()
        sql = tempfile.NamedTemporaryFile("w", suffix=".sql", delete=False)
        sql.write("\\echo 'bitmagnet_reader is ready'\n")
        sql.close()
        pg = FakePg()
        saved_call = pg.__call__

        def signal_on_restore(argv, input, **kw):
            if "bitmagnet_reader is ready" in input:
                os.kill(os.getpid(), signal.SIGTERM)  # the second signal
            return saved_call(argv, input, **kw)
        r = rb.Reader(admin(), run=signal_on_restore, role_sql=sql.name)

        def main(argv=None):
            pg.password = r.rotate()
            rb.READER[0] = r
            os.kill(os.getpid(), signal.SIGTERM)  # the first
            raise AssertionError("the signal didn't stop the run")
        saved, before = rb.main, {s_: signal.getsignal(s_) for s_ in
                                  (signal.SIGTERM, signal.SIGHUP, signal.SIGINT)}
        rb.main = main
        out = io.StringIO()
        try:
            with self.assertRaises(Stop):
                rb.run([], out=out)
        finally:
            rb.main, rb.READER[0] = saved, None
            pilot.PARTIAL.clear()
        rep = json.loads(out.getvalue())
        self.assertEqual(rep["stopped"], "STOP: signal %d" % signal.SIGTERM)
        self.assertEqual(rep["reader"], {"rotated": True, "restored": True})
        for s_, h in before.items():
            self.assertIs(signal.getsignal(s_), h, s_)  # all three put back


class ServerDown(Case):
    class Proc:
        def __init__(self, code):
            self.code, self.returncode = code, code

        def poll(self):
            return self.code

    class Ls:
        n = 4

        def __init__(self, proc):
            self.proc = proc

    def test_an_exited_server_is_a_stop_with_its_status(self):
        report = {}
        with self.assertRaises(Stop) as e:
            rb.server_down(self.Ls(self.Proc(-9)), report)
        self.assertEqual(report, {"server_exit": -9})
        self.assertIn("server exited (status -9, log 04)", str(e.exception))

    def test_a_running_server_or_none_is_left_alone(self):
        report = {}
        rb.server_down(self.Ls(self.Proc(None)), report)
        rb.server_down(self.Ls(None), report)
        self.assertEqual(report, {})

    def test_the_status_wait_after_a_restart_stops_at_a_dead_server(self):
        m = rb.Monitor()  # no poll ever answers: the server is gone

        def check():
            raise Stop("STOP: the server exited (status -9, log 04)")
        t = time.monotonic()
        with self.assertRaises(Stop) as e:
            m.fresh(60, "the status after restart", check)
        self.assertIn("server exited", str(e.exception))
        self.assertLess(time.monotonic() - t, 10)  # at once, not after 60 s

    class Disk:
        below = False

    class Mon:
        failed = 0

        def progress(self):
            return {"done": 7, "total": 9}

    def test_the_rebuilds_checks_put_the_servers_exit_first(self):
        disk, mon, report = self.Disk(), self.Mon(), {}
        disk.below, mon.failed = True, 2  # what a dead server leads to
        with self.assertRaises(Stop) as e:
            rb.rebuild_check(self.Ls(self.Proc(137)), report, disk, mon)
        self.assertIn("server exited (status 137, log 04)", str(e.exception))
        self.assertEqual(report, {"server_exit": 137})

    def test_a_running_servers_rebuild_stops_at_the_disk_floor_then_failed(self):
        ls, disk, mon, report = self.Ls(self.Proc(None)), self.Disk(), self.Mon(), {}
        rb.rebuild_check(ls, report, disk, mon)  # all well: nothing
        mon.failed = 1
        disk.below = True
        with self.assertRaises(Stop) as e:
            rb.rebuild_check(ls, report, disk, mon)
        self.assertIn("free space under", str(e.exception))
        disk.below = False
        with self.assertRaises(Stop) as e:
            rb.rebuild_check(ls, report, disk, mon)
        self.assertIn("reported failed", str(e.exception))
        self.assertEqual(report, {"rebuild_failed": {"done": 7, "total": 9, "polls_failed": 1}})

    def test_exited_server_finds_only_a_server_that_exited_on_its_own(self):
        saved = rb.SERVERS[:]
        try:
            rb.SERVERS[:] = [self.Ls(None), self.Ls(self.Proc(None))]
            self.assertIsNone(rb.exited_server())  # stopped by the driver, running
            rb.SERVERS.append(self.Ls(self.Proc(137)))
            self.assertEqual(rb.exited_server(), 137)
        finally:
            rb.SERVERS[:] = saved

    def test_any_stop_while_a_server_is_dead_reports_its_exit_and_flushes(self):
        """A dead server can surface as some other stop (a refused
        request, a read): the report still carries its status, and the
        partial report is flushed before the stop is raised again."""
        class Out(io.StringIO):
            flushed = 0

            def flush(self):
                self.flushed += 1
                super().flush()

        def main(argv=None):
            raise Stop("STOP: a read failed")
        saved, saved_servers = rb.main, rb.SERVERS[:]
        rb.main, rb.SERVERS[:] = main, [self.Ls(self.Proc(137))]
        out = Out()
        try:
            with self.assertRaises(Stop):
                rb.run([], out=out)
        finally:
            rb.main, rb.SERVERS[:] = saved, saved_servers
            pilot.PARTIAL.clear()
        rep = json.loads(out.getvalue())
        self.assertEqual(rep["server_exit"], 137)
        self.assertEqual(rep["stopped"], "STOP: a read failed")
        self.assertGreaterEqual(out.flushed, 1)


class IgnoredStops(Case):
    def test_commands_started_after_a_stop_can_still_be_interrupted(self):
        """No SIG_IGN: it would be inherited, and the restore's psql
        couldn't be stopped."""
        before = {s_: signal.getsignal(s_) for s_ in
                  (signal.SIGTERM, signal.SIGHUP, signal.SIGINT)}
        try:
            rb.ignore_stops()
            os.kill(os.getpid(), signal.SIGTERM)  # does nothing now
            got = subprocess.run(
                [sys.executable, "-I", "-c",
                 "import signal as s; print([s.getsignal(x) == s.SIG_DFL"
                 " for x in (s.SIGTERM, s.SIGHUP)])"],
                capture_output=True, text=True, check=True).stdout.strip()
        finally:
            for s_, h in before.items():
                signal.signal(s_, h)
        self.assertEqual(got, "[True, True]")


class OwnStops(Case):
    def test_a_floor_stop_then_step_6s_sigint_reports_the_floor(self):
        """The reviewer's case: the disk floor stops the run, and step 6's
        `pkill -INT` arrives during the reader's restore. The floor stays
        the reported cause."""
        pilot.SECRETS.clear()
        sql = tempfile.NamedTemporaryFile("w", suffix=".sql", delete=False)
        sql.write("\\echo 'bitmagnet_reader is ready'\n")
        sql.close()
        self.addCleanup(os.unlink, sql.name)
        pg = FakePg()
        saved_call = pg.__call__

        def sigint_on_restore(argv, input, **kw):
            if "bitmagnet_reader is ready" in input:
                os.kill(os.getpid(), signal.SIGINT)  # step 6's pkill -INT
            return saved_call(argv, input, **kw)
        r = rb.Reader(admin(), run=sigint_on_restore, role_sql=sql.name)

        class Disk:
            below = True

        class Mon:
            failed = 0

        class Ls:
            n, proc = 1, None

        def main(argv=None):  # as S4: the restore in main's own finally
            rb.READER[0] = r
            try:
                pg.password = r.rotate()
                rb.rebuild_check(Ls(), {}, Disk(), Mon())
                raise AssertionError("the floor didn't stop the run")
            finally:
                r.restore()
        saved = rb.main
        rb.main = main
        out = io.StringIO()
        raised = None
        try:
            rb.run([], out=out)
        except BaseException as e:  # a KeyboardInterrupt here is the bug
            raised = e
        finally:
            rb.main, rb.READER[0] = saved, None
            pilot.PARTIAL.clear()
        self.assertIsInstance(raised, Stop)
        rep = json.loads(out.getvalue())
        self.assertIn("free space under", rep["stopped"])
        self.assertEqual(rep["reader"], {"rotated": True, "restored": True})

    def test_a_sigint_ignores_the_signals_after_it(self):
        saved = rb.main

        def main(argv=None):
            os.kill(os.getpid(), signal.SIGINT)
            raise AssertionError("SIGINT didn't stop the run")
        rb.main = main
        out = io.StringIO()
        try:
            with self.assertRaises(KeyboardInterrupt):
                rb.run([], out=out)
            # during the run's stop the handlers were the no-op one
        finally:
            rb.main = saved
            pilot.PARTIAL.clear()
        self.assertEqual(json.loads(out.getvalue())["stopped"], "KeyboardInterrupt")

    def test_a_stop_on_another_thread_leaves_the_handlers_alone(self):
        before = signal.getsignal(signal.SIGTERM)
        got = []
        t = threading.Thread(target=lambda: got.append(rb.stop("STOP: x")))
        t.start()
        t.join()
        self.assertIsInstance(got[0], Stop)
        self.assertIs(signal.getsignal(signal.SIGTERM), before)
        rb.stop("STOP: y")  # the main thread's does ignore what follows
        self.assertIs(signal.getsignal(signal.SIGTERM), rb._ignored)

    def test_a_signal_after_the_report_adds_no_second_one(self):
        saved_main, saved_finish = rb.main, pilot.finish
        calls = []

        def finish(R, secrets, out=None):
            calls.append(R)
            os.kill(os.getpid(), signal.SIGTERM)  # a late stop of the unit
            saved_finish(R, secrets, out)
        rb.main, pilot.finish = (lambda argv=None: {"ok": 1}), finish
        out = io.StringIO()
        try:
            rb.run([], out=out)
        finally:
            rb.main, pilot.finish = saved_main, saved_finish
            pilot.PARTIAL.clear()
        self.assertEqual(len(calls), 1)
        self.assertEqual(json.loads(out.getvalue())["ok"], 1)


class OwnLegs(Case):
    def test_a_server_stopped_by_the_driver_is_cleared_before_its_child_wait(self):
        """P1: while the SIGKILL leg waits for the child, the supervisor
        it killed isn't a server that exited on its own."""
        class Proc:
            pid = 4242
            returncode = None

            def wait(self, timeout=None):
                self.returncode = -9

            def poll(self):
                return self.returncode
        ls = rb.Pilot.__new__(rb.Pilot)
        ls.proc = Proc()
        seen = []
        saved = (os.getpgid, os.killpg, rb.pilot10m.child_of, os.path.exists)
        os.getpgid = lambda pid: pid
        os.killpg = lambda pid, sig: None
        rb.pilot10m.child_of = lambda pid: 4243

        def exists(path):
            if path == "/proc/4243":
                seen.append(ls.proc)
                return len(seen) < 2  # the child goes at the second look
            return saved[3](path)
        os.path.exists = exists
        try:
            rb.Pilot.signal_and_wait(ls, signal.SIGKILL, 10)
        finally:
            os.getpgid, os.killpg, rb.pilot10m.child_of, os.path.exists = saved
        self.assertTrue(seen)
        self.assertEqual(seen, [None] * len(seen))

    def test_the_idle_points_stop_at_a_dead_server(self):
        class Proc:
            returncode = 137

            def poll(self):
                return 137

        class Ls:
            n, proc = 3, Proc()
        report = {}
        with self.assertRaises(Stop) as e:
            rb.idle_read(report)(Ls())
        self.assertIn("server exited (status 137, log 03)", str(e.exception))
        self.assertEqual(report, {"server_exit": 137})


class RuleChange(Case):
    def test_a_refused_rule_is_recorded_and_the_run_goes_on(self):
        class Ls:
            def req(self, path, body):
                raise urllib.error.HTTPError(path, 409, "conflict", {}, None)
        self.assertEqual(rb.add_rule(Ls(), "word", {"done": 5, "replayed": 1}), {"dropped": 409})

    def test_an_added_rule_records_where(self):
        class Ls:
            def req(self, path, body):
                self.body = body
                return io.BytesIO(b'{"applied": true}')
        ls = Ls()
        self.assertEqual(rb.add_rule(ls, "word", {"done": 5, "replayed": 1}),
                         {"added_at_done": 5, "replayed_before": 1})
        self.assertEqual(ls.body, {"change": {"op": "add_rule", "query": "word", "action": "flag"}})


class RssPeak(Case):
    def test_the_peak_over_sessions(self):
        a = {"peak": {"total": 10, "total_anon": 7}, "at_total_peak": {"total": 10, "total_anon": 2}}
        b = {"peak": {"total": 8, "total_anon": 9}, "at_total_peak": {"total": 8, "total_anon": 9}}
        self.assertEqual(rb.rss_peak([a, b]), {"peak": {"total": 10, "total_anon": 9},
                                               "at_total_peak": {"total": 10, "total_anon": 2}})


class AdminCommands(Case):
    def test_docker_runs_psql_in_the_container_as_postgres_on_stdin(self):
        a = rb.Admin("docker:bitmagnet-restore", "/root/x/docker.sock")
        c = a.psql()
        self.assertEqual(c[:8], ["docker", "-H", "unix:///root/x/docker.sock", "exec", "-i", "-u",
                                 "postgres", "bitmagnet-restore"])
        self.assertIn("ON_ERROR_STOP=1", c)
        self.assertIn("DBNAME=bitmagnet", c)
        self.assertNotIn("-c", c)
        login = a.login(True)
        self.assertEqual(login[8:10], ["sh", "-c"])
        self.assertIn('PGPASSWORD="$(head -n 1)"', login[-1])
        self.assertIn('PGPASSWORD="$(cat /run/secrets/reader_pw)"', a.login(False)[-1])

    def test_anything_else_is_refused(self):
        for spec in ("docker:", "ssh:x", "local:"):
            with self.assertRaises(ValueError):
                rb.Admin(spec, "/s")
        with self.assertRaises(ValueError):
            rb.Admin("docker:x", None)

    def test_the_role_sql_is_the_restores_own(self):
        with open(rb.ROLE_SQL) as f:
            self.assertIn("bitmagnet_reader is ready", f.read())


class OldImport(Case):
    def test_a_failed_import_stops_without_the_url(self):
        url = rb.pg_url("a" * 48, "/w/run/pgsock")

        class Ls:
            n = 7

            def cli(self, *args, check=True, limit=None):
                self.args, self.check = args, check
                return subprocess.CompletedProcess(args, 1, "", "error: db error"), 1.0
        ls = Ls()
        with self.assertRaises(Stop) as e:
            rb.old_import(ls, url, 90000)
        self.assertFalse(ls.check)  # the 1M runner's own message would name the URL
        self.assertNotIn("a" * 48, str(e.exception))
        self.assertNotIn("postgresql", str(e.exception))


class OldSummary(Case):
    def test_the_v051_summary_line(self):
        t = ("x\nImported from bitmagnet: 10000123 read, 9990000 new, 0 already stored, "
             "10123 skipped. More\n")
        self.assertEqual(rb.parse_old_summary(t), {"read": 10000123, "new": 9990000,
                                                   "already_stored": 0, "skipped": 10123})

    def test_no_summary_is_a_stop(self):
        with self.assertRaises(Stop):
            rb.parse_old_summary("nothing")


class Reads(Case):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.src = os.path.join(self.d, "src")
        os.makedirs(os.path.join(self.src, "index", "v5-t1", "files"))
        os.makedirs(os.path.join(self.src, "index", "v8-t2.building"))
        os.makedirs(os.path.join(self.src, "index", "some name"))
        for p, n in (("lodestar.db", 100), ("lodestar.db-wal", 10), ("lodestar.pre-v13.db", 40),
                     ("index/v5-t1/a", 7), ("index/v5-t1/files/b", 5),
                     ("index/v8-t2.building/c", 3), ("index/.lock", 0)):
            with open(os.path.join(self.src, p), "wb") as f:
                f.write(b"x" * n)

    def test_copytree_copies_folders_and_files(self):
        r = rb.op_copytree(self.src, os.path.join(self.d, "dst"))
        self.assertEqual(r["bytes"], 165)
        with open(os.path.join(self.d, "dst", "index", "v5-t1", "files", "b"), "rb") as f:
            self.assertEqual(f.read(), b"xxxxx")
        self.assertEqual(os.stat(os.path.join(self.d, "dst")).st_mode & 0o777, 0o700)

    def test_copytree_refuses_a_link_to_a_file_or_folder(self):
        for name, target in (("l", "lodestar.db"), ("index/ld", "/tmp")):
            os.symlink(target, os.path.join(self.src, name))
            with self.assertRaises(SystemExit):
                rb.op_copytree(self.src, os.path.join(self.d, "dst-" + name.replace("/", "-")))
            os.unlink(os.path.join(self.src, name))

    def test_copytree_refuses_an_existing_destination(self):
        os.mkdir(os.path.join(self.d, "there"))
        with self.assertRaises(FileExistsError):
            rb.op_copytree(self.src, os.path.join(self.d, "there"))

    def test_parts_by_index_folder(self):
        p = rb.op_parts(self.src)
        self.assertEqual((p["db"], p["wal"], p["total"]), (100, 10, 165))
        self.assertEqual((p["snapshots"], p["snapshot_files"]), (40, 1))
        self.assertEqual(p["index"], {"v5-t1": 12, "v8-t2.building": 3})
        self.assertEqual(p["index_other"], 1)  # counted, never named
        self.assertEqual(p["index_total"], 15)


class FakeServer:
    """A Lodestar-shaped object for the threads: scripted status answers."""

    def __init__(self, answers):
        self.answers, self.i = answers, 0

    def status(self):
        a = self.answers[min(self.i, len(self.answers) - 1)]
        self.i += 1
        if isinstance(a, Exception):
            raise a
        return {"search": {"rebuild": a}}


def rb_(phase, done, replayed=0, unavailable=()):
    return {"phase": phase, "done": done, "total": 100, "replayed": replayed, "errors": 0,
            "unavailable": list(unavailable), "from": "v5-t1", "to": "v8-t2"}


class MonitorPolls(Case):
    def test_phases_progress_unavailable_and_the_swap(self):
        m = rb.Monitor()
        m.ls = FakeServer([None, rb_("building", 10, unavailable=["file_size"]),
                           rb_("building", 60, 3), OSError("down"),
                           rb_("finishing", 100, 4), rb_("swapping", 100, 4), None, None])
        for _ in range(8):
            try:
                m.poll()
            except OSError:
                pass
        self.assertEqual(set(m.phases), {"building", "finishing", "swapping"})
        self.assertEqual(m.progress()["replayed"], 4)
        self.assertEqual(m.unavailable, {"file_size"})
        self.assertEqual((m.polls, m.banner, m.poll_errors), (7, 4, 1))
        self.assertIsNotNone(m.gone_at)
        self.assertGreaterEqual(m.gone_at, m.phases["swapping"][1])

    def test_a_restart_drops_the_last_servers_progress(self):
        m = rb.Monitor()
        m.ls = FakeServer([rb_("building", 60)])
        m.poll()
        self.assertEqual(m.progress()["done"], 60)
        polled = threading.Event()

        class Slow(FakeServer):
            def status(self):
                polled.wait(10)
                return super().status()
        m.start(Slow([rb_("building", 0)]))  # the restart: a rebuild back at 0
        try:
            self.assertIsNone(m.progress())  # not the stopped server's 60
            with self.assertRaises(Stop):
                m.fresh(0.3, "the status after restart")
            polled.set()
            self.assertEqual(m.fresh(10, "the status after restart")["done"], 0)
        finally:
            polled.set()
            m.stop()

    def test_no_rebuild_before_one_is_seen_is_not_a_swap(self):
        m = rb.Monitor()
        m.ls = FakeServer([None, None])
        m.poll()
        m.poll()
        self.assertIsNone(m.gone_at)


class LoadFigures(Case):
    def test_gaps_across_a_window(self):
        ld = rb.Load([("common", "x")], "x")
        ld.probe_ok = [10.0, 10.25, 10.5, 12.5, 12.75]
        ld.probe_fail = [11.0, 11.5, 20.0]
        g = ld.gaps(10.0, 13.0)
        self.assertEqual(g, {"answers": 5, "failures": 2, "longest_gap_s": 2.0,
                             "gaps_over_1s": [[0.5, 2.0]]})
        self.assertEqual(ld.gaps(30.0, 31.0), {"answers": 0, "failures": 0, "longest_gap_s": 1.0,
                                               "gaps_over_1s": []})

    def test_summary_by_clients_and_class_within_a_window(self):
        ld = rb.Load([("common", "x")], "x")
        ld.lat[1] = {"keyword": [(t, t / 1000) for t in range(1, 101)]}
        ld.lat[4] = {"file": [(5.0, 0.2), (50.0, 0.4)]}
        ld.errors[4] = {"URLError": 2}
        s = ld.summary()
        self.assertEqual(s["clients_1"]["keyword"], {"n": 100, "p50_ms": 50.0, "p95_ms": 96.0})
        self.assertEqual(s["clients_4"]["errors"], {"URLError": 2})
        w = ld.summary((0.0, 10.0))
        self.assertEqual(w["clients_4"]["file"]["n"], 1)
        self.assertEqual(w["clients_1"]["keyword"]["n"], 9)

    def test_every_failure_counts_connection_errors_included(self):
        class Down:
            def search(self, q, limit=50):
                raise ConnectionRefusedError()
        ld = rb.Load([("common", "x")], "x")
        ld.ls = Down()
        ld._one(4)
        self.assertEqual(ld.errors[4], {"ConnectionRefusedError": 1})

    def test_the_duty_cycle_runs_both_client_counts_and_stops(self):
        class Up:
            def __init__(self):
                self.n, self.lock = 0, threading.Lock()
                self.proc = None

            def search(self, q, limit=50):
                with self.lock:
                    self.n += 1
                time.sleep(0.001)
                return 0.001, {"hits": [], "unavailable": ["file_size"]}
        ld = rb.Load([("common", "x"), ("file", "y")], "x", duty=(1, 1, 1))
        srv = Up()
        ld.start(srv)
        deadline = time.monotonic() + 15
        while ld.cycles < 1 and time.monotonic() < deadline:
            time.sleep(0.05)
        ld.stop()
        self.assertGreaterEqual(ld.cycles, 1)
        s = ld.summary()
        self.assertTrue(s["clients_1"]["all"]["n"] > 0 and s["clients_4"]["all"]["n"] > 0)
        self.assertGreater(len(ld.probe_ok), 0)
        self.assertEqual(ld.threads, [])
        self.assertTrue(ld.done.is_set())  # every worker checks it before each query


class Compare(Case):
    def test_totals_approximations_and_first_pages(self):
        a = [(10, False, ["a"], False), (5, True, ["b"], False), (0, False, [], False),
             (7, False, ["c", "d"], False), (9, False, ["e"], True)]
        b = [(10, False, ["a"], False), (6, False, ["b"], False), (0, False, [], False),
             (7, False, ["d", "c"], False), (9, False, ["e"], False)]
        self.assertEqual(rb.compare_summary(a, b),
                         {"queries": 4, "same_total": 3, "approx_either": 1, "exact_both": 3,
                          "same_total_exact_both": 3, "same_first_page": 3,
                          "same_first_page_set": 4, "with_hits": 3, "stopped_either": 1})

    def test_every_query_stopped(self):
        x = [(1, False, [], True)]
        self.assertEqual(rb.compare_summary(x, x)["queries"], 0)


class CompareDeadline(Case):
    def test_the_comparison_stops_past_its_deadline(self):
        class Ls:
            def search(self, q, limit=50):
                return 0.0, {"total": 1, "total_approx": False, "hits": [{"info_hash": "x"}],
                             "stopped": True}
        self.assertEqual(rb.compare(Ls(), [("c", "q")], pilot.now() + 60),
                         [(1, False, ["x"], True)])
        with self.assertRaises(Stop):
            rb.compare(Ls(), [("c", "q")], pilot.now() - 1)


class DiskErrorsAfterStop(Case):
    def test_failed_samples_stay_counted_after_stop(self):
        class Ls:
            def as_user(self, op, data):
                raise Stop("STOP: the read parts failed")
        saved = pilot.free_bytes
        pilot.free_bytes = lambda p: 10**12
        try:
            d = rb.Disk(Ls(), "/w", "/w/run/data", floor_bytes=1)
            d.start()
            deadline = time.monotonic() + 10
            while d.threads[1].errors < 1 and time.monotonic() < deadline:
                time.sleep(0.01)
            d.stop()
        finally:
            pilot.free_bytes = saved
        self.assertGreaterEqual(d.report()["sample_errors"], 1)


class Logs(Case):
    def test_the_swap_lines_high_water(self):
        d = tempfile.mkdtemp()
        p = os.path.join(d, "serve.log")
        with open(p, "w") as f:
            f.write('{"id":"search.other","disk_high_water_bytes":1}\n'
                    '{"id":"search.swapped","msg":"Index: swapped to the rebuilt index",'
                    '"disk_high_water_bytes":"12345678"}\n')
        self.assertEqual(rb.swapped_high_water(p), 12345678)
        self.assertIsNone(rb.swapped_high_water(os.path.join(d, "none")))


class DiskSampling(Case):
    def test_high_water_and_the_floor(self):
        class Ls:
            def __init__(self):
                self.k = 0

            def as_user(self, op, data):
                self.k += 1
                return {"total": 100 * self.k, "index_total": 10 * self.k, "db": 5, "wal": self.k,
                        "snapshots": 0, "index": {"v5-t1": 7, "v8-t2.building": 3 * self.k}}
        saved = pilot.free_bytes
        frees = iter([1000, 900, 50, 800])
        pilot.free_bytes = lambda p: next(frees)
        try:
            d = rb.Disk(Ls(), "/w", "/w/run/data", floor_bytes=100)
            d.free()
            d.free()
            d.parts()
            d.parts()
            d.free()
        finally:
            pilot.free_bytes = saved
        r = d.report()
        self.assertTrue(d.below)
        self.assertEqual(r["sample_errors"], 0)
        self.assertEqual((r["free_at_start"], r["min_free"], r["growth_high_water"]), (1000, 50, 950))
        self.assertEqual(r["parts_high_water"]["total"], 200)
        self.assertEqual(r["index_high_water"], {"v5-t1": 7, "v8-t2.building": 6})


class Arguments(Case):
    base = ["--old-bin", "o", "--new-bin", "n", "--work", "w", "--user", "u", "--until", "1",
            "--pg-socket", "s", "--pg-admin", "docker:bitmagnet-restore"]

    def test_defaults(self):
        a = rb.args(self.base)
        self.assertEqual((a.limit, a.catchup, a.sigint_at, a.sigkill_at, a.rule_at),
                         (10_000_000, 100_000, 0.35, 0.70, 0.10))
        self.assertEqual((a.duty, a.idle_at), ((20, 20, 60), (60, 180, 600)))
        self.assertEqual((a.preflight_free_gib, a.min_free_gib), (200, 100))
        self.assertEqual((a.kind, a.pg_password_file), ("bitmagnet", os.devnull))

    def test_the_triggers_must_be_in_order(self):
        for extra in (["--sigint-at", "0.8"], ["--rule-at", "0.5"], ["--sigkill-at", "1.0"],
                      ["--duty", "1,2"], ["--pg-admin", "ssh:x"]):
            with self.assertRaises(SystemExit):
                rb.args(self.base + extra)


class DrainProgress(Case):
    class Stats:
        def __init__(self):
            self.launched = pilot.now()
            self.n, self.lock = 0, threading.Lock()

        def req(self, path, timeout=60):
            assert path == "/api/v1/stats"
            assert timeout == rb.PROGRESS_TIMEOUT == 10  # a hung server can't stretch a limit
            with self.lock:
                self.n += 1
                n = self.n
            return io.BytesIO(json.dumps({"stored_torrents": 1000,
                                          "searchable_torrents": min(1000, 100 * n),
                                          "index_lag_s": 5}).encode())

    def test_samples_land_in_the_series_with_a_rate(self):
        ls, series = self.Stats(), []
        p = rb.Progress(ls, series, ls.launched, every=0.01)
        p.start()
        deadline = time.monotonic() + 10
        while len(series) < 3 and time.monotonic() < deadline:
            time.sleep(0.005)
        p.stop()
        self.assertGreaterEqual(len(series), 3)
        self.assertEqual(set(series[0]), {"t_s", "stored", "searchable", "lag_s"})
        self.assertEqual((series[0]["stored"], series[0]["searchable"]), (1000, 100))
        self.assertIn("per_s", series[1])

    def test_a_stopped_drain_still_records_its_last_sample(self):
        ls, series = self.Stats(), []

        def drain():
            deadline = time.monotonic() + 10  # the sampler's first, at the start
            while not series and time.monotonic() < deadline:
                time.sleep(0.005)
            raise Stop("STOP: the index didn't drain within 1 s")
        failed = {}
        with self.assertRaises(Stop):
            rb.drain_progress(ls, drain, series, failed, every=3600)
        self.assertEqual(len(series), 2)  # the first, at the start, and the last, at the stop
        self.assertEqual(series[-1]["searchable"], 200)
        self.assertEqual(failed, {"samples_failed": 0})

    def test_failed_samples_are_counted(self):
        class Down:
            launched = pilot.now()

            def req(self, path, timeout=60):
                raise TimeoutError()
        series, failed = [], {}
        rb.drain_progress(Down(), lambda: (1.0, {}, {}), series, failed, every=3600)
        self.assertEqual(series, [])
        self.assertGreaterEqual(failed["samples_failed"], 1)

    def test_a_drain_that_ends_returns_its_result(self):
        ls, series = self.Stats(), []
        r = rb.drain_progress(ls, lambda: (12.5, {"stored_torrents": 1}, {"torrents": 1}), series,
                              every=3600)
        self.assertEqual(r[0], 12.5)
        self.assertGreaterEqual(len(series), 1)


    def test_a_signal_during_the_last_sample_still_stops_the_run(self):
        """SIGTERM arriving while the final stats request is in flight: the
        handler's Stop must reach run(), not be counted as a failed sample."""
        class Signals:
            launched = pilot.now()

            def __init__(self):
                self.calls = 0

            def req(self, path, timeout=60):
                self.calls += 1
                if self.calls > 1:  # the final sample, after the drain
                    os.kill(os.getpid(), signal.SIGTERM)
                return io.BytesIO(b'{"stored_torrents": 1, "searchable_torrents": 1, '
                                  b'"index_lag_s": 0}')
        ls, series = Signals(), []

        def drain():
            deadline = time.monotonic() + 10  # the sampler's first, at the start
            while not series and time.monotonic() < deadline:
                time.sleep(0.005)
            return 1.0, {}, {}
        stops = rb.install_stops()
        try:
            with self.assertRaises(Stop) as e:
                rb.drain_progress(ls, drain, series, {}, every=3600)
        finally:
            for sig, old in stops.items():
                signal.signal(sig, old)
        self.assertEqual(str(e.exception), "STOP: signal %d" % signal.SIGTERM)


class FakeClock:
    """A clock that moves only when the code under test sleeps."""

    def __init__(self):
        self.t = 1000.0

    def __call__(self):
        return self.t

    def sleep(self, s):
        self.t += s


class ReconciledDrain(Case):
    """The drain's end (r3): searchable equal to the store's live count with
    lag 0, not stats' stored count, which keeps torrents deleted after the
    start (r2's plateau: 2,880 short, lag 0, for hours)."""

    def server(self, script, clock):
        class Ls:
            launched = clock()

            def __init__(self):
                self.i = 0

            def get(self, path):
                assert path == "/api/v1/stats"
                row = script[min(self.i, len(script) - 1)]
                self.i += 1
                return {"stored_torrents": row[0], "searchable_torrents": row[1],
                        "index_lag_s": row[2]}
        return Ls()

    def test_r2s_plateau_ends_when_searchable_meets_the_live_count(self):
        clock = FakeClock()
        # stats keeps 10,000 stored; the store holds 9,970 once refiling deleted 30
        ls = self.server([(10000, 5000, 40), (10000, 9970, 0)], clock)
        reads = []

        def counts():
            reads.append(clock())
            return {"torrents": 9970, "quarantine": 25, "tombstones": 5}
        took, st, live = rb.drain_reconciled(ls, 3600, counts, clock=clock, sleep=clock.sleep)
        self.assertEqual((st["searchable_torrents"], live["torrents"]), (9970, 9970))
        self.assertEqual(len(reads), 1)  # read only once the lag was 0
        self.assertAlmostEqual(took, 0.25)

    def test_the_live_count_is_read_at_most_every_check_interval(self):
        clock = FakeClock()
        ls = self.server([(100, 90, 0)] * 400 + [(100, 95, 0)], clock)
        reads = []

        def counts():
            reads.append(clock())
            return {"torrents": 95 if clock() - ls.launched >= 100 else 96,
                    "quarantine": 0, "tombstones": 0}
        rb.drain_reconciled(ls, 3600, counts, check_every=30, plateau_s=10**6, clock=clock,
                            sleep=clock.sleep)
        gaps = [b - a for a, b in zip(reads, reads[1:])]
        # 30 s apart while searchable stood still; the last, after it moved, 5 s or more
        self.assertTrue(len(gaps) >= 2 and min(gaps[:-1]) >= 30 and gaps[-1] >= 5)

    def test_a_plateau_short_of_the_live_count_is_a_stop(self):
        clock = FakeClock()
        ls = self.server([(10000, 9970, 0)], clock)
        with self.assertRaises(Stop) as e:
            rb.drain_reconciled(ls, 7200, lambda: {"torrents": 9990, "quarantine": 0,
                                                    "tombstones": 0},
                                plateau_s=900, clock=clock, sleep=clock.sleep)
        self.assertIn("stayed at 9970 with lag 0 for 900 s while the store held 9990",
                      str(e.exception))
        self.assertLess(clock() - ls.launched, 1000)  # not the whole 7,200 s limit

    def test_the_end_is_the_matching_stats_read_not_the_counts_own_time(self):
        clock = FakeClock()
        ls = self.server([(100, 100, 0)], clock)

        def counts():
            clock.sleep(40)  # a slow count(*) over 10M rows
            return {"torrents": 100, "quarantine": 0, "tombstones": 0}
        took, _, _ = rb.drain_reconciled(ls, 3600, counts, clock=clock, sleep=clock.sleep)
        self.assertEqual(took, 0)

    def test_searchable_moving_brings_the_next_read_forward(self):
        """With the lag at 0, a change in searchable re-reads the live count
        5 s after the last read, not 30 s: the end's resolution is 5 s."""
        clock = FakeClock()
        # lag 0 throughout; searchable reaches 100 at 2 s, the live count is 100
        script = [(100, 90, 0)] * 8 + [(100, 100, 0)] * 400
        ls = self.server(script, clock)
        reads = []

        def counts():
            reads.append(clock() - ls.launched)
            return {"torrents": 100, "quarantine": 0, "tombstones": 0}
        took, _, _ = rb.drain_reconciled(ls, 3600, counts, check_every=30, recheck_after=5,
                                         clock=clock, sleep=clock.sleep)
        self.assertEqual(reads[0], 0)
        self.assertAlmostEqual(reads[1], 5.0)  # not 30
        self.assertAlmostEqual(took, 5.0)

    def test_a_live_count_still_falling_is_not_a_plateau(self):
        """v0.5.1's lag ignores reindex_log: searchable can sit still at lag
        0 while the store is still deleting. That's not a finding."""
        clock = FakeClock()
        ls = self.server([(10000, 9970, 0)], clock)

        def counts():
            # one torrent deleted every 120 s until the store reaches 9,970
            return {"torrents": max(9970, 9990 - int((clock() - ls.launched) // 120)),
                    "quarantine": 0, "tombstones": 0}
        took, _, live = rb.drain_reconciled(ls, 7200, counts, plateau_s=900, clock=clock,
                                            sleep=clock.sleep)
        self.assertEqual(live["torrents"], 9970)
        self.assertGreater(took, 900)  # past one plateau window, and no stop

    def test_a_lag_that_flickers_never_counts_as_a_plateau(self):
        """The other side: a lag that keeps leaving 0 restarts the plateau
        window, so such a run ends at its limit, not as a finding."""
        clock = FakeClock()
        ls = self.server([(100, 90, i % 2) for i in range(20000)], clock)
        with self.assertRaises(Stop) as e:
            rb.drain_reconciled(ls, 1800, lambda: {"torrents": 95, "quarantine": 0,
                                                    "tombstones": 0},
                                plateau_s=900, clock=clock, sleep=clock.sleep)
        self.assertIn("within 1800 s", str(e.exception))

    def test_a_stop_keeps_the_last_stats_and_live_counts(self):
        clock = FakeClock()
        ls = self.server([(100, 90, 0)], clock)
        seen = {}
        with self.assertRaises(Stop):
            rb.drain_reconciled(ls, 7200, lambda: {"torrents": 95, "quarantine": 1,
                                                    "tombstones": 0},
                                plateau_s=900, clock=clock, sleep=clock.sleep, seen=seen)
        self.assertEqual((seen["stats"]["searchable_torrents"], seen["live"]["torrents"]), (90, 95))

    def test_progress_resets_the_plateau(self):
        clock = FakeClock()
        script = [(100, 50 + i // 2000, 0) for i in range(8000)] + [(100, 60, 0)]
        ls = self.server(script, clock)
        took, _, _ = rb.drain_reconciled(
            ls, 10**6, lambda: {"torrents": 60, "quarantine": 0, "tombstones": 0},
            plateau_s=900, clock=clock, sleep=clock.sleep)
        self.assertGreater(took, 900)  # each step held under 900 s: never a plateau

    def test_the_limit_still_applies(self):
        clock = FakeClock()
        ls = self.server([(100, 10, 5)], clock)
        with self.assertRaises(Stop) as e:
            rb.drain_reconciled(ls, 60, lambda: {"torrents": 100}, clock=clock,
                                sleep=clock.sleep)
        self.assertIn("within 60 s", str(e.exception))


class Unindexed(Case):
    def test_r2s_case_reconciles(self):
        start = {"torrents": 9997333, "quarantine": 0, "tombstones": 0}
        end = {"torrents": 9994453, "quarantine": 2860, "tombstones": 20}
        stats = {"stored_torrents": 9997333, "searchable_torrents": 9994453}
        u = rb.unindexed(stats, start, end)
        self.assertEqual((u["unindexed"], u["deleted_since_start"]), (2880, 2880))
        self.assertEqual((u["quarantine_added"], u["tombstones_added"]), (2860, 20))
        self.assertTrue(u["reconciled"])

    def test_a_deletion_nothing_held_back_doesnt_reconcile(self):
        start = {"torrents": 100, "quarantine": 0, "tombstones": 0}
        end = {"torrents": 90, "quarantine": 4, "tombstones": 0}
        u = rb.unindexed({"stored_torrents": 100, "searchable_torrents": 90}, start, end)
        self.assertFalse(u["reconciled"])

    def test_a_stats_count_not_from_the_same_start_doesnt_reconcile(self):
        start = {"torrents": 100, "quarantine": 0, "tombstones": 0}
        end = {"torrents": 90, "quarantine": 10, "tombstones": 0}
        u = rb.unindexed({"stored_torrents": 95, "searchable_torrents": 90}, start, end)
        self.assertFalse(u["reconciled"])

    def test_a_null_stats_count_is_recorded_not_a_crash(self):
        u = rb.unindexed({"stored_torrents": None, "searchable_torrents": 97},
                         {"torrents": 97, "quarantine": 0, "tombstones": 0},
                         {"torrents": 97, "quarantine": 0, "tombstones": 0})
        self.assertIsNone(u["unindexed"])
        self.assertFalse(u["reconciled"])

    def test_a_gap_that_doesnt_reconcile_stops_the_old_side(self):
        with self.assertRaises(Stop) as e:
            rb.check_reconciled({"reconciled": False})
        self.assertIn("don't reconcile", str(e.exception))
        with self.assertRaises(Stop):
            rb.check_reconciled({})  # a drain that never got its figures
        rb.check_reconciled({"reconciled": True})

    def test_the_drains_figures_reach_the_report_on_a_stop(self):
        class Ls:
            launched = pilot.now()

            def get(self, path):
                return {"stored_torrents": 100, "searchable_torrents": 90, "index_lag_s": 0}

            def req(self, path, timeout=60):
                return io.BytesIO(json.dumps(self.get(path)).encode())

            def as_user(self, op, db):
                return {"torrents": 95, "quarantine": 5, "tombstones": 0}
        holder, start = {}, {"torrents": 100, "quarantine": 0, "tombstones": 0}
        saved = rb.PLATEAU_S
        rb.PLATEAU_S = 0.05  # a plateau at once
        try:
            with self.assertRaises(Stop):
                rb.drain_with_counts(Ls(), 3600, "/db", start, [], {}, holder)
        finally:
            rb.PLATEAU_S = saved
        self.assertEqual((holder["live_start"], holder["live_end"], holder["deleted_since_start"],
                          holder["quarantine_added"]), (100, 95, 5, 5))
        self.assertFalse(holder["reconciled"])  # 10 unindexed against 5 deleted

    def test_without_a_start_it_records_only(self):
        u = rb.unindexed({"stored_torrents": 100, "searchable_torrents": 97},
                         None, {"torrents": 97, "quarantine": 3, "tombstones": 0})
        self.assertEqual(u["unindexed"], 3)
        self.assertNotIn("reconciled", u)


class StoreCountsLive(Case):
    """The live read on a WAL store while another connection writes."""

    def test_committed_counts_while_a_writer_holds_an_uncommitted_insert(self):
        import sqlite3
        with tempfile.TemporaryDirectory() as d:
            db = os.path.join(d, "lodestar.db")
            w = sqlite3.connect(db, isolation_level=None)
            w.execute("PRAGMA journal_mode=WAL")
            w.executescript("CREATE TABLE torrents (id INTEGER); CREATE TABLE quarantine (h BLOB);"
                            "CREATE TABLE tombstones (h BLOB); INSERT INTO torrents VALUES (1),(2);")
            w.execute("BEGIN IMMEDIATE")
            w.execute("INSERT INTO torrents VALUES (3)")  # not committed
            t = time.monotonic()
            self.assertEqual(rb.op_store_counts(db),
                             {"torrents": 2, "quarantine": 0, "tombstones": 0})
            self.assertLess(time.monotonic() - t, 5)  # within the busy timeout
            r = pilot.ro(db)
            with self.assertRaises(sqlite3.OperationalError):
                r.execute("INSERT INTO torrents VALUES (4)")
            r.close()
            w.execute("COMMIT")
            self.assertEqual(rb.op_store_counts(db)["torrents"], 3)
            w.close()


class StoreCounts(Case):
    def test_counts_read_only(self):
        d = tempfile.mkdtemp()
        db = os.path.join(d, "lodestar.db")
        import sqlite3
        c = sqlite3.connect(db)
        c.executescript("CREATE TABLE torrents (id INTEGER); CREATE TABLE quarantine (hash BLOB);"
                        "CREATE TABLE tombstones (hash BLOB); INSERT INTO torrents VALUES (1),(2);"
                        "INSERT INTO quarantine VALUES (x'00');")
        c.close()
        self.assertEqual(rb.op_store_counts(db), {"torrents": 2, "quarantine": 1, "tombstones": 0})


class Limits(Case):
    def test_the_run_fits_in_9_hours_with_30_minutes_kept(self):
        self.assertEqual(rb.LIMITS["run"], 9 * 3600 - 1800)
        self.assertEqual(rb.LIMITS["drain_old"], 7200)
        self.assertEqual(rb.PROGRESS_EVERY, 300)

    def test_configure_puts_them_on_the_1m_module(self):
        rb.configure()
        self.assertEqual(pilot.LIMITS["rebuild"], rb.LIMITS["rebuild"])
        self.assertEqual(pilot.MIN_FREE, rb.MIN_FREE)
        with self.assertRaises(ValueError):
            rb.floor("/", "preflight")


if __name__ == "__main__":
    unittest.main()
