"""diag10m.py's parts that need no server, root or network: the /proc
readers, a phase's cost, the sampler, the quiet check, the restarts, the
nice variant, the warm-up pass, the limits, main()'s sequence and the
decision rule.
Run from this folder: python3 -m unittest test_diag10m"""
import http.client
import io
import json
import os
import shutil
import tempfile
import threading
import time
import types
import unittest
import urllib.error
from unittest import mock

import diag10m
import pilot

TCK = diag10m.CLK_TCK


def stat_line(pid, comm, minflt, majflt, utime, stime):
    # Fields 1..15: pid (comm) state ppid pgrp session tty tpgid flags
    # minflt cminflt majflt cmajflt utime stime
    return "%d (%s) S 1 1 1 0 -1 0 %d 0 %d 0 %d %d 20 0 1 0\n" % (
        pid, comm, minflt, majflt, utime, stime)


class FakeProc:
    def __init__(self):
        self.d = tempfile.mkdtemp()

    def set(self, server, client, cpu, cached, read_bytes=0):
        for pid, v in (("42", server), ("self", client)):
            os.makedirs(os.path.join(self.d, pid), exist_ok=True)
            with open(os.path.join(self.d, pid, "stat"), "w") as f:
                f.write(stat_line(1, "lode star) x", *v))
        with open(os.path.join(self.d, "42", "io"), "w") as f:
            f.write("rchar: 1\nwchar: 2\nread_bytes: %d\nwrite_bytes: 0\n" % read_bytes)
        with open(os.path.join(self.d, "stat"), "w") as f:
            f.write("cpu  %d 0 %d %d %d 0 0 0 0 0\ncpu0 1 2 3 4 5 6 7 8\n" % cpu)
        with open(os.path.join(self.d, "meminfo"), "w") as f:
            f.write("MemTotal: 16000000 kB\nMemFree: 100 kB\nMemAvailable: 200 kB\n"
                    "Buffers: 1 kB\nCached: %d kB\nDirty: 0 kB\n" % cached)


class Tmp(unittest.TestCase):
    def setUp(self):
        self.p = FakeProc()
        self.addCleanup(shutil.rmtree, self.p.d)


class Readers(Tmp):
    def test_pid_stat_reads_faults_and_ticks_past_a_comm_with_spaces_and_parens(self):
        self.p.set((10, 2, 300, 40), (1, 0, 5, 6), (1, 2, 3, 4), 1000)
        self.assertEqual(diag10m.pid_stat(42, self.p.d),
                         {"minflt": 10, "majflt": 2, "utime": 300, "stime": 40})

    def test_read_bytes_come_from_the_io_file(self):
        self.p.set((0, 0, 0, 0), (0, 0, 0, 0), (1, 1, 1, 1), 1, read_bytes=8192)
        self.assertEqual(diag10m.pid_read_bytes(42, self.p.d), 8192)

    def test_the_machine_cpu_splits_busy_iowait_and_idle(self):
        self.p.set((0, 0, 0, 0), (0, 0, 0, 0), (100, 50, 800, 30), 1)
        # user 100, system 50, idle 800, iowait 30
        self.assertEqual(diag10m.proc_stat_cpu(os.path.join(self.p.d, "stat")),
                         {"busy": 150, "iowait": 30, "idle": 800, "total": 980})

    def test_a_short_cpu_line_counts_the_missing_fields_as_zero(self):
        path = os.path.join(self.p.d, "stat")
        with open(path, "w") as f:
            f.write("cpu 10 0 5 100\n")  # user nice system idle: no iowait or later
        self.assertEqual(diag10m.proc_stat_cpu(path),
                         {"busy": 15, "iowait": 0, "idle": 100, "total": 115})
        with open(path, "w") as f:
            f.write("intr 1 2\n")
        with self.assertRaises(ValueError):
            diag10m.proc_stat_cpu(path)

    def test_meminfo_is_in_bytes(self):
        self.p.set((0, 0, 0, 0), (0, 0, 0, 0), (1, 1, 1, 1), 2048)
        m = diag10m.meminfo(os.path.join(self.p.d, "meminfo"))
        self.assertEqual(m["Cached"], 2048 * 1024)
        self.assertNotIn("MemTotal", m)


def snap(t, srv, cli, cpu, cached, read_bytes=0):
    s = dict(zip(("minflt", "majflt", "utime", "stime"), srv), read_bytes=read_bytes)
    return {"t": t, "server": s, "client": dict(zip(("minflt", "majflt", "utime", "stime"), cli)),
            "cpu": dict(zip(("busy", "iowait", "idle", "total"), cpu)),
            "mem": {"Cached": cached, "MemAvailable": 7}}


class Delta(unittest.TestCase):
    def test_a_phase_in_cores_shares_faults_and_reads(self):
        a = snap(100.0, (0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 0, 0), 5)
        # 10 s; server used 30 CPU-seconds, client 5; machine 36 s busy of 40.
        b = snap(110.0, (500, 40, 25 * TCK, 5 * TCK), (0, 0, 4 * TCK, 1 * TCK),
                 (36 * TCK, 2 * TCK, 2 * TCK, 40 * TCK), 9, read_bytes=4_000_000)
        d = diag10m.delta(a, b, queries=400, ncpu=4)
        self.assertEqual(d["wall_s"], 10.0)
        self.assertEqual(d["server_cores"], 3.0)
        self.assertEqual(d["client_cores"], 0.5)
        self.assertEqual(d["machine_busy_share"], 0.9)
        self.assertEqual(d["machine_iowait_share"], 0.05)
        self.assertEqual(d["server_share_of_busy"], round(30 / 36, 3))
        self.assertEqual((d["server_majflt"], d["server_minflt"], d["majflt_per_query"]),
                         (40, 500, 0.1))
        self.assertEqual((d["server_read_bytes"], d["read_bytes_per_query"]), (4_000_000, 10000.0))
        self.assertEqual((d["page_cache_start"], d["page_cache_end"]), (5, 9))

    def test_no_queries_gives_no_rate(self):
        a = snap(1.0, (0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 0, 0), 0)
        d = diag10m.delta(a, dict(a, t=2.0), 0, 4)
        self.assertEqual((d["majflt_per_query"], d["read_bytes_per_query"]), (None, None))

    def test_zero_wall_time_gives_no_cores(self):
        a = snap(5.0, (0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 0, 0), 0)
        d = diag10m.delta(a, a, 10, 4)
        self.assertEqual((d["wall_s"], d["server_cores"], d["client_cores"]), (0.0, None, None))


class Sampler(Tmp):
    def test_the_interval_is_one_second_or_more(self):
        with self.assertRaises(ValueError):
            diag10m.Diag(1, interval=0.5)
        with self.assertRaises(SystemExit), mock.patch("sys.stderr"):
            diag10m.args(Args.BASE + ["--interval", "0.9"])

    def test_it_samples_the_fake_proc_and_reports_the_phase(self):
        self.p.set((0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 100, 0), 10)
        d = diag10m.Diag(42, interval=1.0, proc=self.p.d, ncpu=4)
        self.p.set((10, 3, TCK, 0), (0, 0, 0, 0), (TCK, 0, 100 + TCK, 0), 20, read_bytes=300)
        out = d.stop(queries=30)
        self.assertEqual((out["server_majflt"], out["majflt_per_query"]), (3, 0.1))
        self.assertEqual(out["read_bytes_per_query"], 10.0)
        self.assertEqual(out["page_cache_end"], 20 * 1024)
        self.assertTrue(out["final_sample"])
        self.assertEqual(out["interval_s"], 1.0)

    def test_it_samples_every_interval_until_stopped_and_drops_a_short_tail(self):
        self.p.set((0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 100, 0), 10)
        clock = [0.0]
        waits = threading.Semaphore(0)

        def wait(interval):  # a fake second: no real sleeping
            waits.acquire()
            clock[0] += interval
            return False
        with mock.patch.object(diag10m, "now", lambda: clock[0]):
            d = diag10m.Diag(42, interval=1.0, proc=self.p.d, ncpu=4, wait=wait)
            for i in range(3):
                self.p.set((0, i + 1, 0, 0), (0, 0, 0, 0), (0, 0, 100, (i + 1) * TCK), 10)
                waits.release()
                end = time.monotonic() + 10
                while len(d.snaps) < i + 2 and time.monotonic() < end:
                    time.sleep(0.001)
            self.assertEqual(len(d.snaps), 4)
            clock[0] += 0.1  # stop() comes a sliver after the last sample
            d.done.set()
            waits.release()
            out = d.stop(queries=3)
        self.assertEqual(out["server_majflt"], 3)
        self.assertGreaterEqual(out["samples"], 5)
        # Each full second was all iowait; the 0.1 s tail isn't a step of its own.
        self.assertEqual(out["max_iowait_share"], 1.0)

    def test_a_failed_final_snapshot_falls_back_to_the_last_good_one(self):
        self.p.set((0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 100, 0), 10)
        d = diag10m.Diag(42, interval=1.0, proc=self.p.d, ncpu=4)
        shutil.rmtree(os.path.join(self.p.d, "42"))  # the server is gone
        out = d.stop(queries=5)
        self.assertFalse(out["final_sample"])
        self.assertEqual((out["samples"], out["server_majflt"]), (1, 0))


class Quiet(Tmp):
    def run_quiet(self, ticks_per_window, deadline=600):
        """ticks_per_window: the server's CPU ticks in each successive 5 s window."""
        clock = [0.0]
        used = [0]
        windows = iter(ticks_per_window)

        def sleep(s):
            clock[0] += s
            used[0] += next(windows, 0)
            self.p.set((0, 0, used[0], 0), (0, 0, 0, 0), (1, 1, 1, 1), 1)
        self.p.set((0, 0, 0, 0), (0, 0, 0, 0), (1, 1, 1, 1), 1)
        with mock.patch.object(pilot, "remaining", lambda: 10_000):
            return diag10m.quiet_wait(42, self.p.d, clock=lambda: clock[0], sleep=sleep,
                                      deadline=deadline)

    def test_it_waits_until_the_server_is_under_the_threshold(self):
        busy, idle = 5 * TCK, 0  # a whole core, then nothing
        q = self.run_quiet([busy, busy, idle])
        self.assertEqual(q, {"quiet": True, "waited_s": 15.0, "last_cores": 0.0})

    def test_it_gives_up_at_its_deadline_and_says_not_quiet(self):
        q = self.run_quiet([5 * TCK] * 1000, deadline=20)
        self.assertFalse(q["quiet"])
        self.assertEqual(q["waited_s"], 20.0)
        self.assertEqual(q["last_cores"], 1.0)

    def test_the_threshold_is_strictly_under_0_05_cores(self):
        just = int(0.05 * 5 * TCK)  # exactly 0.05 cores over 5 s at this tick rate
        if just / TCK / 5 == 0.05:
            self.assertFalse(self.run_quiet([just] * 10, deadline=20)["quiet"])
        self.assertTrue(self.run_quiet([0])["quiet"])


class Restart(unittest.TestCase):
    def test_a_restart_stops_drops_only_when_asked_starts_and_reruns_the_prelude(self):
        log = []

        class Ls:
            proc = type("P", (), {"pid": 7})

            def stop(self):
                log.append("stop")

            def start(self):
                log.append("start")
                return 0.5

            def login(self):
                log.append("login")

            def search(self, q):
                log.append("search")
        qs = [("keyword", "q%d" % i) for i in range(80)]
        with mock.patch.object(diag10m.smoke, "drop_caches", lambda: log.append("drop") or True), \
                mock.patch.object(diag10m.pilot10m, "child_of", lambda pid: 99):
            server, info = diag10m.restart(Ls(), qs, drop=True)
            self.assertEqual(server, 99)
            self.assertEqual(log, ["stop", "drop", "start", "login"] + ["search"] * 50)
            self.assertTrue(info["page_cache_dropped"])
            log.clear()
            diag10m.restart(Ls(), qs, drop=False)
            self.assertEqual(log[:3], ["stop", "start", "login"])


def http_error(status, body):
    return urllib.error.HTTPError("http://127.0.0.1/api/v1/search", status, "refused", {},
                                  io.BytesIO(body if isinstance(body, bytes) else
                                             json.dumps(body).encode()))


class Failing:
    """A server whose searches fail at the given indexes of the mix."""
    proc = type("P", (), {"pid": 7})

    def __init__(self, at, status=503, body=None):
        self.at, self.status, self.ran = set(at), status, []
        self.body = {"error": {"code": "search_busy", "message": "q3 secret"}} \
            if body is None else body

    def stop(self):
        pass

    def start(self):
        return 0.5

    def login(self):
        pass

    def search(self, q):
        self.ran.append(q)
        if int(q[1:]) in self.at:
            raise http_error(self.status, self.body)


QS = [("keyword", "q%d" % i) for i in range(80)]


class Prelude(unittest.TestCase):
    def test_a_503_on_query_3_is_counted_and_the_run_goes_on(self):
        ls = Failing([3])
        r = diag10m.prelude(ls, QS)
        self.assertEqual(ls.ran, ["q%d" % i for i in range(50)])
        self.assertEqual(r, {"queries": 50, "by_code": {"search_busy": 1}, "failed": False,
                             "errors": [{"index": 3, "status": 503, "code": "search_busy"}]})
        self.assertNotIn("secret", json.dumps(r))

    def test_only_more_than_a_tenth_fails_it(self):
        self.assertFalse(diag10m.prelude(Failing(range(5)), QS)["failed"])
        r = diag10m.prelude(Failing(range(6)), QS)
        self.assertTrue(r["failed"])
        self.assertEqual(r["by_code"], {"search_busy": 6})

    def test_only_lodestars_own_error_shape_gives_a_code(self):
        own = {"error": {"code": "rate_limited", "message": "m"}}
        for body, code in ((own, "rate_limited"),
                           ({"error": "matrix"}, "other"),
                           (b"error=ubuntu&q=x", "other"),
                           ({"error": {"code": "matrix"}}, "other"),
                           ({"error": {"code": "two words", "message": "m"}}, "other"),
                           (b"<html>unavailable</html>", None),
                           ([1], None), ({}, None)):
            self.assertEqual(diag10m.error_label(http_error(503, body)), code, body)
        for body in (b"error=ubuntu", {"error": "matrix"}):
            r = diag10m.prelude(Failing([0], body=body), QS)
            self.assertEqual((r["by_code"], r["errors"][0]["code"]), ({"other": 1}, "other"))
            self.assertEqual(pilot.scrub(r, {"ubuntu", "matrix"}), (r, 0))
        r = diag10m.prelude(Failing([0], status=502, body=b"gateway"), QS)
        self.assertEqual(r["by_code"], {"http_502": 1})

    def test_the_scrub_leaves_the_codes_and_the_failure_label(self):
        pilot.ENUMS.discard("internal")  # another test may have read this code
        ls = Failing(range(6), status=500, body={"error": {"code": "internal", "message": "m"}})
        out = {"failed": "prelude", "prelude": diag10m.prelude(ls, QS)}
        self.assertEqual(out["prelude"]["by_code"], {"internal": 6})
        clean, withheld = pilot.scrub(out, {"Prelude", "iNTERNAL", "q3"})
        self.assertEqual((clean, withheld), (out, 0))

    def test_a_refused_cold_search_is_recorded_not_raised(self):
        ms, err = diag10m.cold_search(Failing([3]), "q3")
        self.assertEqual(err, {"status": 503, "code": "search_busy"})
        self.assertGreaterEqual(ms, 0)

    def silent(self, exc, exited):
        class Silent(Failing):
            def search(self, q):
                if q == "q3":
                    raise exc
        ls = Silent([])
        ls.proc = type("P", (), {"pid": 7, "poll": lambda self: exited})()
        return ls

    def test_no_answer_from_a_running_server_is_recorded_and_the_run_goes_on(self):
        for exc in (TimeoutError(), ConnectionResetError(), urllib.error.URLError("reset"),
                    http.client.IncompleteRead(b"")):
            r = diag10m.prelude(self.silent(exc, None), QS)
            self.assertEqual(r["errors"], [{"index": 3, "status": None, "code": "no_answer"}])

    def test_a_server_that_has_exited_is_a_stop(self):
        with self.assertRaisesRegex(pilot.Stop, "server exited during the prelude"):
            diag10m.prelude(self.silent(ConnectionResetError(), 1), QS)

    def test_a_cold_search_with_no_answer_is_recorded_or_a_stop_if_the_server_exited(self):
        for exc in (TimeoutError(), urllib.error.URLError("reset"),
                    http.client.IncompleteRead(b"")):
            _, err = diag10m.cold_search(self.silent(exc, None), "q3")
            self.assertEqual(err, {"status": None, "code": "no_answer"})
            with self.assertRaisesRegex(pilot.Stop, "exited during the cold step"):
                diag10m.cold_search(self.silent(exc, 1), "q3")

    def test_a_401_or_403_in_the_cold_step_is_a_stop(self):
        for status in (401, 403):
            with self.assertRaisesRegex(pilot.Stop, "HTTP %d: the login is broken" % status):
                diag10m.cold_search(Failing([3], status=status), "q3")

    def test_an_answer_that_isnt_json_is_other(self):
        r = diag10m.prelude(self.silent(ValueError("no JSON"), None), QS)
        self.assertEqual(r["errors"], [{"index": 3, "status": 200, "code": "other"}])

    def test_refusals_past_the_deadline_stop_the_prelude(self):
        left = [100]

        class Ls(Failing):
            def search(self, q):
                if q == "q3":
                    left[0] = 0
                super().search(q)
        ls = Ls(range(3, 80))
        self.addCleanup(pilot.PARTIAL.pop, "prelude_at_stop", None)
        with mock.patch.object(pilot, "remaining", lambda: left[0]), \
                self.assertRaisesRegex(pilot.Stop, "time ran out"):
            diag10m.prelude(ls, QS)
        self.assertEqual(len(ls.ran), 4)

    def test_time_running_out_in_the_start_probe_launches_nothing(self):
        d, left = tempfile.mkdtemp(), [100]
        self.addCleanup(shutil.rmtree, d)

        def probe(*a, **k):
            left[0] = 0
            raise urllib.error.URLError("refused")
        with mock.patch.object(pilot, "remaining", lambda: left[0]), \
                mock.patch.object(pilot.urllib.request, "urlopen", probe), \
                mock.patch.object(pilot.subprocess, "Popen") as popen, \
                self.assertRaisesRegex(pilot.Stop, "time ran out"):
            diag10m.DiagPilot("b", d, d, 1, 1, d).start()
        popen.assert_not_called()

    def test_no_answer_once_the_run_must_end_is_a_stop(self):
        ls = self.silent(ConnectionResetError(), None)
        diag10m.check_server(ls)  # time left, the server running: no stop
        with mock.patch.object(pilot, "remaining", lambda: 0), \
                self.assertRaisesRegex(pilot.Stop, "time ran out"):
            diag10m.check_server(ls)

    def run_one_phase(self, ls, left, quiet_wait, phase):
        """run_phases over one warm phase, with `left[0]` s of the run left."""
        plan = [p for p in diag10m.PLAN if p[0] == "warm_phases"][:1]
        with mock.patch.object(diag10m, "PLAN", plan), \
                mock.patch.object(diag10m, "phase", phase), \
                mock.patch.object(diag10m, "quiet_wait", quiet_wait), \
                mock.patch.object(diag10m.pilot10m, "child_of", lambda pid: 9), \
                mock.patch.object(pilot, "remaining", lambda: left[0]), \
                self.assertRaisesRegex(pilot.Stop, "time ran out"):
            diag10m.run_phases(ls, QS, {}, load_secs=20, interval=1.0)

    def test_time_running_out_in_the_stop_starts_no_server(self):
        left, started = [100], []

        class Ls(Failing):
            def stop(self):
                left[0] = 0

            def start(self):
                started.append(1)
                return 0.5
        self.run_one_phase(Ls([]), left, None, None)
        self.assertEqual(started, [])

    def test_time_running_out_in_the_quiet_wait_starts_no_load(self):
        left, loads = [100], []

        def quiet_wait(pid):
            left[0] = 0
            return {"quiet": False}
        self.run_one_phase(Failing([]), left, quiet_wait, lambda *a, **k: loads.append(1) or {})
        self.assertEqual(loads, [])

    def test_a_401_or_403_stops_at_once_and_keeps_what_was_recorded(self):
        for status in (401, 403):
            pilot.PARTIAL.clear()
            self.addCleanup(pilot.PARTIAL.clear)
            ls = Failing(range(80), status=status,
                         body={"error": {"code": "unauthorized", "message": "m"}})
            with self.assertRaisesRegex(pilot.Stop, "HTTP %d: the login is broken" % status):
                diag10m.prelude(ls, QS)
            self.assertEqual(ls.ran, ["q0"])
            self.assertEqual(pilot.PARTIAL["prelude_at_stop"]["errors"],
                             [{"index": 0, "status": status, "code": "unauthorized"}])

    def run_driver(self, ls):
        """run() over a main() that is just the cold phases against `ls`;
        returns the written report and what it raised."""
        plan = [p for p in diag10m.PLAN if p[0] == "cold_phases"]
        out = io.StringIO()

        def main(argv):
            pilot.PARTIAL.clear()
            diag10m.run_phases(ls, QS, pilot.PARTIAL, load_secs=20, interval=1.0)
            return pilot.PARTIAL
        self.addCleanup(pilot.PARTIAL.clear)
        with mock.patch.object(diag10m, "PLAN", plan), \
                mock.patch.object(diag10m, "main", main), \
                mock.patch.object(diag10m.smoke, "drop_caches", lambda: True), \
                mock.patch.object(diag10m.pilot10m, "child_of", lambda pid: 9), \
                mock.patch.object(pilot, "cleanup", lambda: None):
            with self.assertRaises(SystemExit) as caught:
                diag10m.run([], out)
        return json.loads(out.getvalue()), caught.exception

    def test_a_401_on_every_search_stops_the_run_non_zero(self):
        ls = Failing(range(80), status=401)
        report, e = self.run_driver(ls)
        self.assertIn("login is broken", report["stopped"])
        self.assertIn("login is broken", str(e))
        self.assertEqual(len(report["prelude_at_stop"]["errors"]), 1)

    def test_every_prelude_failing_writes_the_report_and_exits_non_zero(self):
        report, e = self.run_driver(Failing(range(80)))
        self.assertEqual(report["result"], "failed")
        self.assertEqual(report["failed_phases"], ["cold_phases load_1client", "cold_phases load",
                                                   "cold_phases load_insights_1s"])
        self.assertEqual(set(report["classification"]), set(diag10m.LINES_MS))
        self.assertNotIn("stopped", report)
        self.assertTrue(str(e).startswith("FAILED"))

    def test_a_failed_prelude_is_in_the_phases_result_and_the_next_phase_runs(self):
        measured = []
        plan = [p for p in diag10m.PLAN if p[0] == "cold_phases"][:2]
        servers = iter([Failing(range(6)), Failing([3])])

        class Ls(Failing):
            def start(self):
                self.now = next(servers)
                return 0.5

            def search(self, q):
                self.now.search(q)

        def phase(ls, pid, qs, secs, interval, nice=0, **kw):
            measured.append(kw)
            return {}
        R = {}
        with mock.patch.object(diag10m, "PLAN", plan), \
                mock.patch.object(diag10m, "phase", phase), \
                mock.patch.object(diag10m, "quiet_wait", lambda pid: {"quiet": True}), \
                mock.patch.object(diag10m.smoke, "drop_caches", lambda: True), \
                mock.patch.object(diag10m.pilot10m, "child_of", lambda pid: 9), \
                mock.patch.object(pilot, "check_deadline", lambda step: None):
            ran = diag10m.run_phases(Ls([]), QS, R, load_secs=20, interval=1.0)
        first, second = R["cold_phases"]["load_1client"], R["cold_phases"]["load"]
        self.assertEqual(first["failed"], "prelude")
        self.assertEqual(first["prelude"]["by_code"], {"search_busy": 6})
        self.assertEqual(second["prelude"]["by_code"], {"search_busy": 1})
        self.assertNotIn("failed", second)
        self.assertEqual((measured, ran), ([{}], [("cold_phases", "load")]))
        self.assertEqual(R["classification"]["keyword_1"]["verdict"], "unsettled")


class Nice(unittest.TestCase):
    def test_threads_started_after_set_nice_inherit_it(self):
        seen = {}

        def outer():  # its own thread, so this process's main thread keeps its niceness
            diag10m.set_nice(os.getpriority(os.PRIO_PROCESS, 0) + 3)
            inner = threading.Thread(target=lambda: seen.update(
                inner=os.getpriority(os.PRIO_PROCESS, 0)))
            inner.start()
            inner.join()
            seen["outer"] = os.getpriority(os.PRIO_PROCESS, 0)
        base = os.getpriority(os.PRIO_PROCESS, 0)
        t = threading.Thread(target=outer)
        t.start()
        t.join()
        self.assertEqual(seen, {"outer": base + 3, "inner": base + 3})
        self.assertEqual(os.getpriority(os.PRIO_PROCESS, 0), base)

    def test_a_phase_runs_niced_and_puts_the_niceness_back_even_on_a_stop(self):
        calls = []

        class FakeDiag:
            def __init__(self, pid, interval):
                calls.append(("diag", pid, interval))

            def stop(self, queries):
                calls.append(("stop", queries))
                return {"queries": queries}

        def load(ls, qs, secs, **kw):
            calls.append(("load", kw))
            return {"keyword": {"n": 7, "p50_ms": 1}, "file": {"n": 3, "p50_ms": 2},
                    "all": {"n": 10, "p95_ms": 1}, "errors_500": 1}
        nices = []
        base = os.getpriority(os.PRIO_PROCESS, 0)
        with mock.patch.object(diag10m, "Diag", FakeDiag), \
                mock.patch.object(diag10m.pilot10m, "load_phase", load), \
                mock.patch.object(diag10m, "set_nice", nices.append):
            r = diag10m.phase(None, 42, [], 20, 1.0, nice=10, threads=1)
            self.assertEqual((r["diag"], r["nice"]), ({"queries": 10}, 10))
            self.assertEqual(nices, [10, base])
            self.assertEqual(calls, [("diag", 42, 1.0), ("load", {"threads": 1}), ("stop", 10)])
            diag10m.phase(None, 42, [], 20, 1.0)
            self.assertEqual(nices, [10, base])  # nice 0: left alone

            def boom(*a, **k):
                raise pilot.Stop("STOP: x")
            calls.clear()
            with mock.patch.object(diag10m.pilot10m, "load_phase", boom):
                with self.assertRaises(pilot.Stop):
                    diag10m.phase(None, 42, [], 20, 1.0, nice=10)
            self.assertEqual(nices, [10, base, 10, base])
            self.assertEqual(calls[-1], ("stop", 0))  # the sampler stopped too


class Warmup(unittest.TestCase):
    def fake_diag(self, stops):
        class FakeDiag:
            def __init__(self, pid, interval):
                pass

            def stop(self, queries):
                stops.append(queries)
                return {}
        return FakeDiag

    def test_it_runs_every_query_once_and_counts_errors(self):
        stops, seen = [], []

        class Ls:
            def search(self, q):
                seen.append(q)
                if q == "bad":
                    raise OSError("refused")
        qs = [("keyword", "a"), ("rare", "bad"), ("file", "c")]
        with mock.patch.object(diag10m, "Diag", self.fake_diag(stops)), \
                mock.patch.object(pilot, "check_deadline", lambda step: None):
            out = diag10m.warmup(Ls(), 42, qs, 1.0)
        self.assertEqual((out["queries"], out["errors"], seen, stops), (3, 1, ["a", "bad", "c"], [3]))

    def test_the_runs_deadline_stops_it_and_its_sampler(self):
        stops, seen = [], []

        def deadline(step):
            if len(seen) >= 100:
                raise pilot.Stop("STOP: the run's time ran out before step warm-up")

        class Ls:
            def search(self, q):
                seen.append(q)
        with mock.patch.object(diag10m, "Diag", self.fake_diag(stops)), \
                mock.patch.object(pilot, "check_deadline", deadline):
            with self.assertRaisesRegex(pilot.Stop, "warm-up"):
                diag10m.warmup(Ls(), 42, [("keyword", "q")] * 250, 1.0)
        self.assertEqual((len(seen), stops), (100, [0]))

    def test_a_broken_login_or_an_exited_server_stops_it(self):
        for exc, why in ((http_error(401, {}), "login is broken"),
                         (http_error(403, {}), "login is broken"),
                         (ConnectionResetError(), "exited during the warm-up")):
            stops, ls = [], mock.Mock()
            ls.search.side_effect = exc
            ls.proc.poll.return_value = 1
            with mock.patch.object(diag10m, "Diag", self.fake_diag(stops)), \
                    mock.patch.object(pilot, "remaining", lambda: 100), \
                    self.assertRaisesRegex(pilot.Stop, why):
                diag10m.warmup(ls, 42, [("keyword", "q")] * 5, 1.0)
            self.assertEqual((ls.search.call_count, stops), (1, [0]))

    def test_a_failed_query_past_the_deadline_stops_it_at_once(self):
        stops, seen, left = [], [], [100]

        class Ls:
            def search(self, q):
                seen.append(q)
                if len(seen) == 3:
                    left[0] = 0
                    raise OSError("refused")
        with mock.patch.object(diag10m, "Diag", self.fake_diag(stops)), \
                mock.patch.object(pilot, "remaining", lambda: left[0]):
            with self.assertRaisesRegex(pilot.Stop, "warm-up"):
                diag10m.warmup(Ls(), 42, [("keyword", "q")] * 50, 1.0)
        self.assertEqual((len(seen), stops), (3, [0]))


def ph(p95s, diag, quiet=True):
    out = {cls: {"p95_ms": v} for cls, v in p95s.items()}
    out["diag"] = diag
    out["quiet"] = {"quiet": quiet}
    return out


def block(k1, k4, f4, diag1, diag4, quiet=True):
    return {"load_1client": ph({"keyword": k1}, diag1, quiet),
            "load": ph({"keyword": k4, "file": f4}, diag4, quiet)}


def diag(majflt=0.0, busy=0.5, server=0.5, iowait=0.0, cores=0.5):
    return {"majflt_per_query": majflt, "machine_busy_share": busy,
            "server_share_of_busy": server, "machine_iowait_share": iowait,
            "server_cores": cores, "client_cores": 0.4, "read_bytes_per_query": 123.0}


def verdicts(c):
    return {r: v["verdict"] for r, v in c.items()}


class Rule(unittest.TestCase):
    COLD = block(34.9, 78.5, 288.3, diag(2.0), diag(1.0))
    HOT = diag(0.0, busy=0.95, server=0.7, iowait=0.01, cores=1.2)

    def test_under_the_line_warm_with_few_major_faults_is_disk(self):
        c = diag10m.classify(self.COLD, block(12, 25, 140, diag(0.1), diag(0.0)))
        self.assertEqual(verdicts(c), {"keyword_1": "disk", "keyword_4": "disk", "file_4": "disk"})
        self.assertEqual(c["keyword_1"]["cold_majflt_per_query"], 2.0)
        self.assertEqual(c["keyword_1"]["warm_read_bytes_per_query"], 123.0)

    def test_a_row_already_under_the_line_cold_is_unsettled(self):
        # R3 not reproduced: warming can't be what brought it under.
        cold = block(29.9, 78.5, 149.9, diag(2.0), diag(1.0))
        c = diag10m.classify(cold, block(12, 25, 140, diag(0.0), diag(0.0)))
        self.assertEqual(verdicts(c), {"keyword_1": "unsettled", "keyword_4": "disk",
                                       "file_4": "unsettled"})

    def test_under_the_line_but_still_faulting_is_unsettled(self):
        c = diag10m.classify(self.COLD, block(12, 25, 140, diag(0.11), diag(0.5)))
        self.assertEqual(set(verdicts(c).values()), {"unsettled"})

    def test_disk_needs_the_cold_phase_to_have_read_from_disk(self):
        no_reads = block(34.9, 78.5, 288.3, diag(0.9), diag(0.0))
        c = diag10m.classify(no_reads, block(12, 25, 140, diag(0.0), diag(0.0)))
        self.assertEqual(set(verdicts(c).values()), {"unsettled"})
        c = diag10m.classify(block(34.9, 78.5, 288.3, diag(1.0), diag(1.0)),
                             block(12, 25, 140, diag(0.1), diag(0.1)))
        self.assertEqual(set(verdicts(c).values()), {"disk"})  # exactly 1 a query, 10 times
        c = diag10m.classify(block(34.9, 78.5, 288.3, diag(0.99), diag(1.0)),
                             block(12, 25, 140, diag(0.1), diag(0.1)))
        self.assertEqual(c["keyword_1"]["verdict"], "unsettled")

    def test_four_clients_over_the_line_with_the_machine_saturated_is_cpu(self):
        c = diag10m.classify(self.COLD, block(31, 70, 280, self.HOT, self.HOT))
        self.assertEqual(verdicts(c), {"keyword_1": "cpu", "keyword_4": "cpu", "file_4": "cpu"})

    def test_four_client_cpu_needs_every_condition(self):
        for d in (diag(0.0, busy=0.89, server=0.7, iowait=0.01),   # cores not near full
                  diag(0.0, busy=0.95, server=0.59, iowait=0.01),  # mostly the client
                  diag(0.0, busy=0.95, server=0.7, iowait=0.06),   # iowait
                  diag(0.11, busy=0.95, server=0.7, iowait=0.01)):  # still faulting (I2)
            c = diag10m.classify(self.COLD, block(31, 70, 280, self.HOT, d))
            self.assertEqual((c["keyword_4"]["verdict"], c["file_4"]["verdict"]),
                             ("unsettled", "unsettled"), d)

    def test_one_client_cpu_is_the_server_using_a_core_itself(self):
        # A 1-client row can't saturate 4 cores (I3): busy 0.3 is fine, cores decide.
        one = diag(0.0, busy=0.3, server=0.7, iowait=0.01, cores=0.9)
        c = diag10m.classify(self.COLD, block(31, 70, 280, one, self.HOT))
        self.assertEqual(c["keyword_1"]["verdict"], "cpu")
        for d in (diag(0.0, busy=0.3, server=0.7, iowait=0.01, cores=0.89),
                  diag(0.0, busy=0.3, server=0.7, iowait=0.06, cores=1.0),
                  diag(0.11, busy=0.3, server=0.7, iowait=0.01, cores=1.0)):
            c = diag10m.classify(self.COLD, block(31, 70, 280, d, self.HOT))
            self.assertEqual(c["keyword_1"]["verdict"], "unsettled", d)

    def test_the_thresholds_hold_at_their_edges(self):
        edge = diag(0.1, busy=0.90, server=0.60, iowait=0.05, cores=0.9)
        c = diag10m.classify(self.COLD, block(30.0, 30.0, 150.0, edge, edge))
        self.assertEqual(set(verdicts(c).values()), {"cpu"})  # at the line counts as over

    def test_a_phase_that_wasnt_quiet_leaves_its_rows_unsettled(self):
        warm = block(12, 25, 140, diag(0.0), diag(0.0))
        warm["load"]["quiet"] = {"quiet": False}
        c = diag10m.classify(self.COLD, warm)
        self.assertEqual(verdicts(c), {"keyword_1": "disk", "keyword_4": "unsettled",
                                       "file_4": "unsettled"})
        cold = block(34.9, 78.5, 288.3, diag(2.0), diag(1.0), quiet=False)
        c = diag10m.classify(cold, block(12, 25, 140, diag(0.0), diag(0.0)))
        self.assertEqual(set(verdicts(c).values()), {"unsettled"})

    def test_a_phase_with_no_successful_row_is_unsettled_not_an_error(self):
        warm = block(12, 25, 140, diag(0.0), diag(0.0))
        del warm["load"]["file"]
        c = diag10m.classify(self.COLD, warm)
        self.assertEqual(c["file_4"]["verdict"], "unsettled")
        c = diag10m.classify({}, {})
        self.assertEqual(set(verdicts(c).values()), {"unsettled"})

    def test_the_lines_are_the_owners(self):
        self.assertEqual(diag10m.LINES_MS, {"keyword_1": 30.0, "keyword_4": 30.0, "file_4": 150.0})


class Args(unittest.TestCase):
    BASE = ["--bin", "b", "--work", "w", "--user", "u", "--until", "1", "--pg-socket", "s",
            "--pg-password-file", "p"]

    def test_the_defaults_are_r3s(self):
        a = diag10m.args(self.BASE)
        self.assertEqual((a.limit, a.pause_at, a.load_secs, a.names_sample, a.interval, a.kind),
                         (10_000_000, 4_000_000, 20, 1_000_000, 1.0, "bitmagnet"))


class State(unittest.TestCase):
    def setUp(self):
        saved = (dict(pilot.LIMITS), pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0],
                 diag10m.pilot10m.MIN_FREE, dict(pilot.PARTIAL))

        def restore():
            pilot.LIMITS.clear()
            pilot.LIMITS.update(saved[0])
            pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0] = saved[1:4]
            diag10m.pilot10m.MIN_FREE = saved[4]
            pilot.PARTIAL.clear()
            pilot.PARTIAL.update(saved[5])
        self.addCleanup(restore)


class Limits(State):
    def test_the_driver_stops_inside_the_runs_2_5_hours(self):
        diag10m.configure()
        self.assertEqual(pilot.LIMITS["run"], 2 * 3600 + 900)
        self.assertLess(max(pilot.LIMITS.values()), int(2.5 * 3600))
        self.assertEqual(pilot.DEADLINE[0], pilot.STARTED + (2 * 3600 + 900))
        self.assertIs(pilot.check_free, diag10m.pilot10m.check_free)

    def test_the_worst_case_fits_the_driver_limit(self):
        # At R3's write and drain (23 + 30 min), with every quiet wait at its
        # 10 min deadline, each phase's 20 s, a minute's restart and 5
        # minutes for the rest: the six phases the rule reads fit the
        # driver's 2 h 15 min with room, and the nice variant runs only if
        # its own worst case still fits.
        measured = [p for p in diag10m.PLAN if p[0] not in ("warmup", "warm_nice_phases")]
        each = diag10m.QUIET_DEADLINE_S + 20 + 60
        worst = 53 * 60 + len(measured) * each + 300
        self.assertEqual(len(measured), 6)
        self.assertLess(worst, diag10m.LIMITS["run"])
        self.assertGreaterEqual(diag10m.NICE_NEEDS_S, each)


class Main(State):
    """main()'s sequence with every heavy step faked: what runs, in what
    order, and what is skipped."""

    def test_it_imports_drains_then_restarts_before_every_phase_and_nothing_else(self):
        log = []

        class Ls:
            def __init__(self, *a):
                self.proc = type("P", (), {"pid": 7})

            def start(self):
                log.append("start")
                return 0.1

            def login(self):
                pass

            def stop(self):
                log.append("stop")

            def cli(self, *args, **kw):
                log.append("cli " + " ".join(args[:2]))
                return types.SimpleNamespace(returncode=0, stdout="{}", stderr=""), 0.1

            def search(self, q):
                return 0.01, {}

            def as_user(self, op, *a, **kw):
                log.append("read " + op)
                return ["alpha beta gamma"] * 10

        def phase(ls, pid, qs, secs, interval, nice=0, **kw):
            log.append(("phase", nice, tuple(sorted(kw.items())), pid))
            r = {"p95_ms": 10.0, "p50_ms": 1.0, "n": 1}
            return {"keyword": dict(r), "file": dict(r), "nice": nice,
                    "diag": {"majflt_per_query": 0.0, "machine_busy_share": 0.1,
                             "server_share_of_busy": 0.5, "machine_iowait_share": 0.0}}

        def warmup(ls, pid, qs, interval):
            log.append("warmup")
            return {}
        pids = iter(range(100, 200))
        imp = {"read": 10, "write_s": 1.0}
        patches = [
            mock.patch.object(pilot, "preflight", lambda a: (1, 1, "/w", "/w/run", ["--x"])),
            mock.patch.object(diag10m.subprocess, "run",
                              lambda *a, **k: types.SimpleNamespace(returncode=0)),
            mock.patch.object(diag10m, "DiagPilot", Ls),
            mock.patch.object(pilot, "write_legs", lambda *a: log.append("write") or dict(imp)),
            mock.patch.object(pilot, "forget_password", lambda: None),
            mock.patch.object(pilot, "drain", lambda *a: (log.append("drain") or 5.0,
                                                          {"stored_torrents": 10,
                                                           "searchable_torrents": 10}, {})),
            mock.patch.object(diag10m.smoke, "drop_caches", lambda: log.append("drop") or True),
            mock.patch.object(diag10m.pilot10m, "child_of", lambda pid: next(pids)),
            mock.patch.object(diag10m.pilot10m, "floor", lambda w, st: log.append("floor " + st)),
            mock.patch.object(diag10m.pilot10m, "idle_points",
                              lambda *a, **k: self.fail("no idle wait in R3b")),
            mock.patch.object(pilot, "free_bytes", lambda p: 500 << 30),
            mock.patch.object(diag10m.os, "geteuid", lambda: 1000),
            mock.patch.object(diag10m, "phase", phase),
            mock.patch.object(diag10m, "warmup", warmup),
            mock.patch.object(diag10m, "quiet_wait",
                              lambda pid: log.append("quiet") or {"quiet": True}),
            mock.patch.object(diag10m.smoke, "queries", lambda names, rng: [("keyword", "q")] * 60),
        ]
        for p in patches:
            p.start()
            self.addCleanup(p.stop)
        argv = Args.BASE[:6] + ["--until", str(int(time.time()) + 3600)] + Args.BASE[8:]
        R = diag10m.main(argv)
        text = " ".join(x for x in log if isinstance(x, str))
        for skipped in ("backup", "remove", "reindex", "cancel"):
            self.assertNotIn(skipped, text)
        events = [x if isinstance(x, str) else x[:3] for x in log
                  if x in ("write", "drain", "drop", "start", "stop", "quiet", "warmup")
                  or isinstance(x, tuple)]
        cold = ["stop", "drop", "start", "quiet"]
        warm = ["stop", "start", "quiet"]
        self.assertEqual(events, [
            "start", "stop",                          # init
            "write", "start", "drain", "stop",        # import and drain
            "drop", "start",                          # R3's cold start, the query mix
            *cold, ("phase", 0, (("threads", 1),)),
            *cold, ("phase", 0, ()),
            *cold, ("phase", 0, (("insights_every", 1.0),)),
            "warmup",
            *warm, ("phase", 0, (("threads", 1),)),
            *warm, ("phase", 0, ()),
            *warm, ("phase", 0, (("insights_every", 1.0),)),
            *warm, ("phase", 10, ()),
            "stop"])
        # each phase on the pid its own restart found
        self.assertEqual([x[3] for x in log if isinstance(x, tuple)],
                         [100, 101, 102, 103, 104, 105, 106])
        self.assertEqual([x for x in log if isinstance(x, str) and x.startswith("floor")],
                         ["floor write", "floor drain"])
        self.assertEqual(set(R["classification"]), {"keyword_1", "keyword_4", "file_4"})
        self.assertEqual(set(R["warm_nice_phases"]), {"load"})
        self.assertEqual(R["cold_phases"]["load"]["quiet"], {"quiet": True})
        self.assertTrue(R["cold_phases"]["load"]["restart"]["page_cache_dropped"])
        self.assertIsNone(R["warm_phases"]["load"]["restart"]["page_cache_dropped"])

    def test_the_nice_variant_is_skipped_when_its_worst_case_wont_fit(self):
        R = {"cold_phases": {}, "warm_phases": {}}
        plan = [p for p in diag10m.PLAN if p[0] == "warm_nice_phases"]
        with mock.patch.object(diag10m, "PLAN", plan), \
                mock.patch.object(pilot, "remaining", lambda: diag10m.NICE_NEEDS_S - 1):
            ran = diag10m.run_phases(None, [], R, load_secs=20, interval=1.0)
        self.assertEqual(ran, [])
        self.assertEqual(R["warm_nice_phases"]["skipped"], "not enough time left")
        self.assertIn("classification", R)


if __name__ == "__main__":
    unittest.main()
