"""diag10m.py's parts that need no server, root or network: the /proc
readers, a phase's cost, the sampler's interval floor, the nice variant,
the limits and the decision rule.
Run from this folder: python3 -m unittest test_diag10m"""
import os
import shutil
import tempfile
import threading
import unittest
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

    def set(self, server, client, cpu, cached):
        for pid, v in (("42", server), ("self", client)):
            os.makedirs(os.path.join(self.d, pid), exist_ok=True)
            with open(os.path.join(self.d, pid, "stat"), "w") as f:
                f.write(stat_line(1, "lode star) x", *v))
        with open(os.path.join(self.d, "stat"), "w") as f:
            f.write("cpu  %d 0 %d %d %d 0 0 0 0 0\ncpu0 1 2 3 4 5 6 7 8\n" % cpu)
        with open(os.path.join(self.d, "meminfo"), "w") as f:
            f.write("MemTotal: 16000000 kB\nMemFree: 100 kB\nMemAvailable: 200 kB\n"
                    "Buffers: 1 kB\nCached: %d kB\nDirty: 0 kB\n" % cached)


class Readers(unittest.TestCase):
    def setUp(self):
        self.p = FakeProc()
        self.addCleanup(shutil.rmtree, self.p.d)

    def test_pid_stat_reads_faults_and_ticks_past_a_comm_with_spaces_and_parens(self):
        self.p.set((10, 2, 300, 40), (1, 0, 5, 6), (1, 2, 3, 4), 1000)
        self.assertEqual(diag10m.pid_stat(42, self.p.d),
                         {"minflt": 10, "majflt": 2, "utime": 300, "stime": 40})

    def test_the_machine_cpu_splits_busy_iowait_and_idle(self):
        self.p.set((0, 0, 0, 0), (0, 0, 0, 0), (100, 50, 800, 30), 1)
        # user 100, system 50, idle 800, iowait 30
        self.assertEqual(diag10m.proc_stat_cpu(os.path.join(self.p.d, "stat")),
                         {"busy": 150, "iowait": 30, "idle": 800, "total": 980})

    def test_meminfo_is_in_bytes(self):
        self.p.set((0, 0, 0, 0), (0, 0, 0, 0), (1, 1, 1, 1), 2048)
        m = diag10m.meminfo(os.path.join(self.p.d, "meminfo"))
        self.assertEqual(m["Cached"], 2048 * 1024)
        self.assertNotIn("MemTotal", m)


class Delta(unittest.TestCase):
    def snap(self, t, srv, cli, cpu, cached):
        return {"t": t, "server": dict(zip(("minflt", "majflt", "utime", "stime"), srv)),
                "client": dict(zip(("minflt", "majflt", "utime", "stime"), cli)),
                "cpu": dict(zip(("busy", "iowait", "idle", "total"), cpu)),
                "mem": {"Cached": cached, "MemAvailable": 7}}

    def test_a_phase_in_cores_shares_and_faults(self):
        a = self.snap(100.0, (0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 0, 0), 5)
        # 10 s; server used 30 CPU-seconds, client 5; machine 36 s busy of 40.
        b = self.snap(110.0, (500, 40, 25 * TCK, 5 * TCK), (0, 0, 4 * TCK, 1 * TCK),
                      (36 * TCK, 2 * TCK, 2 * TCK, 40 * TCK), 9)
        d = diag10m.delta(a, b, queries=400, ncpu=4)
        self.assertEqual(d["wall_s"], 10.0)
        self.assertEqual(d["server_cores"], 3.0)
        self.assertEqual(d["client_cores"], 0.5)
        self.assertEqual(d["machine_busy_share"], 0.9)
        self.assertEqual(d["machine_iowait_share"], 0.05)
        self.assertEqual(d["server_share_of_busy"], round(30 / 36, 3))
        self.assertEqual((d["server_majflt"], d["server_minflt"], d["majflt_per_query"]),
                         (40, 500, 0.1))
        self.assertEqual((d["page_cache_start"], d["page_cache_end"]), (5, 9))

    def test_no_queries_gives_no_rate(self):
        a = self.snap(1.0, (0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 0, 0), 0)
        self.assertIsNone(diag10m.delta(a, dict(a, t=2.0), 0, 4)["majflt_per_query"])


class Sampler(unittest.TestCase):
    def test_the_interval_is_one_second_or_more(self):
        with self.assertRaises(ValueError):
            diag10m.Diag(1, interval=0.5)
        with self.assertRaises(SystemExit), mock.patch("sys.stderr"):
            diag10m.args(Args.BASE + ["--interval", "0.9"])

    def test_it_samples_the_fake_proc_and_reports_the_phase(self):
        p = FakeProc()
        self.addCleanup(shutil.rmtree, p.d)
        p.set((0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 100, 0), 10)
        d = diag10m.Diag(42, interval=1.0, proc=p.d, ncpu=4)
        p.set((10, 3, TCK, 0), (0, 0, 0, 0), (TCK, 0, 100 + TCK, 0), 20)
        out = d.stop(queries=30)
        self.assertEqual((out["server_majflt"], out["majflt_per_query"]), (3, 0.1))
        self.assertEqual(out["page_cache_end"], 20 * 1024)
        self.assertGreaterEqual(out["samples"], 2)
        self.assertEqual(out["interval_s"], 1.0)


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
                return {"queries": queries}

        def load(ls, qs, secs, **kw):
            calls.append(("load", kw))
            return {"keyword": {"n": 7, "p50_ms": 1}, "file": {"n": 3, "p50_ms": 2},
                    "all": {"n": 10, "p95_ms": 1}, "errors_500": 1}
        nices = []
        with mock.patch.object(diag10m, "Diag", FakeDiag), \
                mock.patch.object(diag10m.pilot10m, "load_phase", load), \
                mock.patch.object(diag10m, "set_nice", nices.append):
            r = diag10m.phase(None, 42, [], 20, 1.0, nice=10, threads=1)
            self.assertEqual((r["diag"], r["nice"]), ({"queries": 10}, 10))
            self.assertEqual(nices, [10, 0])
            self.assertEqual(calls, [("diag", 42, 1.0), ("load", {"threads": 1})])
            r = diag10m.phase(None, 42, [], 20, 1.0)
            self.assertEqual(nices, [10, 0])  # nice 0: left alone

            def boom(*a, **k):
                raise pilot.Stop("STOP: x")
            with mock.patch.object(diag10m.pilot10m, "load_phase", boom):
                with self.assertRaises(pilot.Stop):
                    diag10m.phase(None, 42, [], 20, 1.0, nice=10)
            self.assertEqual(nices, [10, 0, 10, 0])


def block(k1, k4, f4, diag1, diag4):
    return {"load_1client": {"keyword": {"p95_ms": k1}, "diag": diag1},
            "load": {"keyword": {"p95_ms": k4}, "file": {"p95_ms": f4}, "diag": diag4}}


def diag(majflt=0.0, busy=0.5, server=0.5, iowait=0.0):
    return {"majflt_per_query": majflt, "machine_busy_share": busy,
            "server_share_of_busy": server, "machine_iowait_share": iowait}


class Rule(unittest.TestCase):
    COLD = block(34.9, 78.5, 288.3, diag(2.0), diag(1.0))

    def test_under_the_line_warm_with_few_major_faults_is_disk(self):
        c = diag10m.classify(self.COLD, block(12, 25, 140, diag(0.1), diag(0.0)))
        self.assertEqual({r: v["verdict"] for r, v in c.items()},
                         {"keyword_1": "disk", "keyword_4": "disk", "file_4": "disk"})
        self.assertEqual(c["keyword_1"]["cold_majflt_per_query"], 2.0)

    def test_a_row_already_under_the_line_cold_is_unsettled(self):
        # R3 not reproduced: warming can't be what brought it under.
        cold = block(29.9, 78.5, 149.9, diag(2.0), diag(1.0))
        c = diag10m.classify(cold, block(12, 25, 140, diag(0.0), diag(0.0)))
        self.assertEqual({r: v["verdict"] for r, v in c.items()},
                         {"keyword_1": "unsettled", "keyword_4": "disk", "file_4": "unsettled"})

    def test_under_the_line_but_still_faulting_is_unsettled(self):
        c = diag10m.classify(self.COLD, block(12, 25, 140, diag(0.11), diag(0.5)))
        self.assertEqual({v["verdict"] for v in c.values()}, {"unsettled"})

    def test_over_the_line_warm_with_the_cores_busy_and_little_iowait_is_cpu(self):
        hot = diag(0.0, busy=0.95, server=0.7, iowait=0.01)
        c = diag10m.classify(self.COLD, block(31, 70, 280, hot, hot))
        self.assertEqual({v["verdict"] for v in c.values()}, {"cpu"})

    def test_over_the_line_otherwise_is_unsettled(self):
        for d in (diag(0.0, busy=0.89, server=0.7, iowait=0.01),   # cores not near full
                  diag(0.0, busy=0.95, server=0.59, iowait=0.01),  # mostly the client
                  diag(0.0, busy=0.95, server=0.7, iowait=0.06)):  # iowait
            c = diag10m.classify(self.COLD, block(31, 70, 280, d, d))
            self.assertEqual({v["verdict"] for v in c.values()}, {"unsettled"}, d)

    def test_the_lines_are_the_owners(self):
        self.assertEqual(diag10m.LINES_MS, {"keyword_1": 30.0, "keyword_4": 30.0, "file_4": 150.0})
        c = diag10m.classify(self.COLD, block(30.0, 25, 150.0, diag(), diag()))
        self.assertEqual(c["keyword_1"]["verdict"], "unsettled")  # at the line isn't under it


class Args(unittest.TestCase):
    BASE = ["--bin", "b", "--work", "w", "--user", "u", "--until", "1", "--pg-socket", "s",
            "--pg-password-file", "p"]

    def test_the_defaults_are_r3s(self):
        a = diag10m.args(self.BASE)
        self.assertEqual((a.limit, a.pause_at, a.load_secs, a.names_sample, a.interval, a.kind),
                         (10_000_000, 4_000_000, 20, 1_000_000, 1.0, "bitmagnet"))


class Limits(unittest.TestCase):
    def setUp(self):
        saved = (dict(pilot.LIMITS), pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0])

        def restore():
            pilot.LIMITS.clear()
            pilot.LIMITS.update(saved[0])
            pilot.MIN_FREE, pilot.check_free, pilot.DEADLINE[0] = saved[1:]
        self.addCleanup(restore)

    def test_the_driver_stops_inside_the_runs_2_5_hours(self):
        diag10m.configure()
        self.assertEqual(pilot.LIMITS["run"], 2 * 3600 + 900)
        self.assertLess(max(pilot.LIMITS.values()), int(2.5 * 3600))
        self.assertEqual(pilot.DEADLINE[0], pilot.STARTED + 2 * 3600 + 900)
        self.assertIs(pilot.check_free, diag10m.pilot10m.check_free)


if __name__ == "__main__":
    unittest.main()
