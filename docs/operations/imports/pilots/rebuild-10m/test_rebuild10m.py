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
import subprocess
import tempfile
import threading
import time
import unittest
import urllib.parse

import rebuild10m as rb
import pilot
from pilot import Stop


class Scram(unittest.TestCase):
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


class Url(unittest.TestCase):
    def test_the_socket_folder_is_the_encoded_host(self):
        u = rb.pg_url("p@ss/w:rd", "/w/run/pgsock")
        self.assertEqual(u, "postgresql://bitmagnet_reader:p%40ss%2Fw%3Ard@%2Fw%2Frun%2Fpgsock/bitmagnet")
        self.assertEqual(urllib.parse.unquote(u.split("@")[1].split("/")[0]), "/w/run/pgsock")


class FakePsql:
    """psql as the admin: holds one role's verifier, records each stdin."""

    def __init__(self, verifier="SCRAM-SHA-256$4096:c2FsdA==$a:b", fail_on=None):
        self.verifier, self.inputs, self.argv, self.fail_on = verifier, [], [], fail_on

    def __call__(self, argv, input, **kw):
        self.argv.append(argv)
        self.inputs.append(input)
        if self.fail_on and self.fail_on in input:
            return subprocess.CompletedProcess(argv, 1, "", "error")
        self.assertions(input)
        if "SELECT rolpassword" in input:
            return subprocess.CompletedProcess(argv, 0, self.verifier + "\n", "")
        if "ALTER ROLE" in input:
            self.verifier = input.split("PASSWORD '", 1)[1].split("'", 1)[0]
        return subprocess.CompletedProcess(argv, 0, "", "")

    def assertions(self, text):
        assert text.startswith("SET log_statement = 'none';"), "statement logging stays on"


class ReaderRotation(unittest.TestCase):
    def setUp(self):
        pilot.SECRETS.clear()

    def test_rotate_sends_a_verifier_then_restore_puts_the_standing_one_back(self):
        f = FakePsql()
        r = rb.Reader(["psql"], run=f)
        pw = r.rotate()
        self.assertTrue(r.rotated)
        self.assertNotIn(pw, "".join(f.inputs))  # only its verifier was sent
        self.assertNotIn(pw, " ".join(" ".join(a) for a in f.argv))
        self.assertTrue(f.verifier.startswith("SCRAM-SHA-256$"))
        self.assertNotEqual(f.verifier, "SCRAM-SHA-256$4096:c2FsdA==$a:b")
        self.assertIn(pw, pilot.SECRETS)  # a slip into the report is withheld
        self.assertTrue(r.restore())
        self.assertEqual(f.verifier, "SCRAM-SHA-256$4096:c2FsdA==$a:b")
        n = len(f.inputs)
        self.assertTrue(r.restore())  # again: nothing sent
        self.assertEqual(len(f.inputs), n)

    def test_a_non_scram_password_stops_with_nothing_changed(self):
        f = FakePsql(verifier="md5abc")
        r = rb.Reader(["psql"], run=f)
        with self.assertRaises(Stop):
            r.rotate()
        self.assertFalse(r.rotated)
        self.assertFalse(any("ALTER ROLE" in i for i in f.inputs))
        self.assertTrue(r.restore())

    def test_a_restore_that_fails_or_doesnt_match_reports_false(self):
        f = FakePsql()
        r = rb.Reader(["psql"], run=f)
        r.rotate()
        f.fail_on = "ALTER ROLE"
        self.assertFalse(r.restore())
        f.fail_on = None
        self.assertTrue(r.restore())  # a later call tries again

    def test_restore_without_a_rotation_does_nothing(self):
        f = FakePsql()
        self.assertTrue(rb.Reader(["psql"], run=f).restore())
        self.assertEqual(f.inputs, [])

    def test_run_restores_on_a_stop_after_the_rotation(self):
        f = FakePsql()
        r = rb.Reader(["psql"], run=f)
        r.rotate()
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
        self.assertEqual(f.verifier, "SCRAM-SHA-256$4096:c2FsdA==$a:b")
        self.assertEqual(json.loads(out.getvalue())["reader"], {"rotated": True, "restored": True})


class Admin(unittest.TestCase):
    def test_docker_runs_psql_in_the_container_as_postgres_on_stdin(self):
        c = rb.admin_command("docker:bitmagnet-restore", "/root/x/docker.sock")
        self.assertEqual(c[:8], ["docker", "-H", "unix:///root/x/docker.sock", "exec", "-i", "-u",
                                 "postgres", "bitmagnet-restore"])
        self.assertIn("ON_ERROR_STOP=1", c)
        self.assertNotIn("-c", c)

    def test_anything_else_is_refused(self):
        for spec in ("docker:", "ssh:x", "local:"):
            with self.assertRaises(ValueError):
                rb.admin_command(spec, "/s")
        with self.assertRaises(ValueError):
            rb.admin_command("docker:x", None)


class OldSummary(unittest.TestCase):
    def test_the_v051_summary_line(self):
        t = ("x\nImported from bitmagnet: 10000123 read, 9990000 new, 0 already stored, "
             "10123 skipped. More\n")
        self.assertEqual(rb.parse_old_summary(t), {"read": 10000123, "new": 9990000,
                                                   "already_stored": 0, "skipped": 10123})

    def test_no_summary_is_a_stop(self):
        with self.assertRaises(Stop):
            rb.parse_old_summary("nothing")


class Reads(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.src = os.path.join(self.d, "src")
        os.makedirs(os.path.join(self.src, "index", "v5-t1", "files"))
        os.makedirs(os.path.join(self.src, "index", "v8-t2.building"))
        for p, n in (("lodestar.db", 100), ("lodestar.db-wal", 10),
                     ("index/v5-t1/a", 7), ("index/v5-t1/files/b", 5),
                     ("index/v8-t2.building/c", 3), ("index/.lock", 0)):
            with open(os.path.join(self.src, p), "wb") as f:
                f.write(b"x" * n)

    def test_copytree_copies_folders_and_files(self):
        r = rb.op_copytree(self.src, os.path.join(self.d, "dst"))
        self.assertEqual(r["bytes"], 125)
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
        self.assertEqual((p["db"], p["wal"], p["total"]), (100, 10, 125))
        self.assertEqual(p["index"], {"v5-t1": 12, "v8-t2.building": 3})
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


class MonitorPolls(unittest.TestCase):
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

    def test_no_rebuild_before_one_is_seen_is_not_a_swap(self):
        m = rb.Monitor()
        m.ls = FakeServer([None, None])
        m.poll()
        m.poll()
        self.assertIsNone(m.gone_at)


class LoadFigures(unittest.TestCase):
    def test_gaps_across_a_window(self):
        ld = rb.Load([("common", "x")], "x")
        ld.probe_ok = [10.0, 10.25, 10.5, 12.5, 12.75]
        ld.probe_fail = [11.0, 11.5, 20.0]
        g = ld.gaps(10.0, 13.0)
        self.assertEqual(g, {"answers": 5, "failures": 2, "longest_gap_s": 2.0})
        self.assertEqual(ld.gaps(30.0, 31.0), {"answers": 0, "failures": 0, "longest_gap_s": 1.0})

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
        self.assertEqual(ld.unavailable, {"file_size"})
        self.assertGreater(len(ld.probe_ok), 0)
        n = srv.n
        time.sleep(0.3)
        self.assertEqual(srv.n, n)  # nothing runs after stop()


class Compare(unittest.TestCase):
    def test_totals_approximations_and_first_pages(self):
        a = [(10, False, ["a"]), (5, True, ["b"]), (0, False, []), (7, False, ["c", "d"])]
        b = [(10, False, ["a"]), (6, False, ["b"]), (0, False, []), (7, False, ["d", "c"])]
        self.assertEqual(rb.compare_summary(a, b),
                         {"queries": 4, "same_total": 3, "approx_either": 1, "exact_both": 3,
                          "same_total_exact_both": 3, "same_first_page": 3, "with_hits": 3})


class Logs(unittest.TestCase):
    def test_the_swap_lines_high_water(self):
        d = tempfile.mkdtemp()
        p = os.path.join(d, "serve.log")
        with open(p, "w") as f:
            f.write('{"id":"search.other","disk_high_water_bytes":1}\n'
                    '{"id":"search.swapped","msg":"Index: swapped to the rebuilt index",'
                    '"disk_high_water_bytes":"12345678"}\n')
        self.assertEqual(rb.swapped_high_water(p), 12345678)
        self.assertIsNone(rb.swapped_high_water(os.path.join(d, "none")))


class DiskSampling(unittest.TestCase):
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
        self.assertEqual((r["free_at_start"], r["min_free"], r["growth_high_water"]), (1000, 50, 950))
        self.assertEqual(r["parts_high_water"]["total"], 200)
        self.assertEqual(r["index_high_water"], {"v5-t1": 7, "v8-t2.building": 6})


class Arguments(unittest.TestCase):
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


class Limits(unittest.TestCase):
    def test_the_run_fits_in_10_hours_with_30_minutes_kept(self):
        self.assertLessEqual(rb.LIMITS["run"], 10 * 3600 - 1800)

    def test_configure_puts_them_on_the_1m_module(self):
        rb.configure()
        self.assertEqual(pilot.LIMITS["rebuild"], rb.LIMITS["rebuild"])
        self.assertEqual(pilot.MIN_FREE, rb.MIN_FREE)
        with self.assertRaises(ValueError):
            rb.floor("/", "preflight")


if __name__ == "__main__":
    unittest.main()
