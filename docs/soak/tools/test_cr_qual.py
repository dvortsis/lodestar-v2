"""X-cr-qual-sheet: the qualification run's verdict, watch and script (cr_qual/), on made-up data.

`RunBase` writes a whole 24 h run as qual.sh, watch.py and collect.py leave it, from
test_analyze_cr's simulation, so files, analyzer and verdict run together. `RuleBase` starts
from one such run's evidence and changes single values, so a line can be hit exactly. The watch
runs on a simulated clock (`Machine`), and qual.sh on stand-ins for Docker, the firewall and the
network (`ScriptTests`), so nothing here crawls, sleeps for long or needs root.
"""

import contextlib
import copy
import fcntl
import hashlib
import io
import http.server
import json
import os
import random
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE / "linux"))
sys.path.insert(0, str(HERE / "fixtures" / "round1"))
sys.path.insert(0, str(HERE / "cr_qual"))

import analyze_cr  # noqa: E402
import analyze_cr0  # noqa: E402
import test_analyze_cr as cr  # noqa: E402
import test_analyze_cr_regimes as regimes  # noqa: E402
import test_gate_round as rounds  # noqa: E402
import crawl_changes  # noqa: E402
import verdict  # noqa: E402
import watch as watching  # noqa: E402

IMAGE = "f" * 64
UPLINK, EXIT, OTHER = "1" * 64, "2" * 64, "3" * 64
LEAK_OK = "".join(f"ok {n}\n" for n in sorted(verdict.LEAK_SHOWN)) + "".join(
    f"count {n} 0\n" for n in sorted(verdict.LEAK_ZERO)) + "count stop_window_endpoint_packets 9\nok leak_test\n"
NO_HANDSHAKE = f"fail {verdict.HANDSHAKE}\nskip dns_up\nok no_egress_captured_down\nfail leak_test\n"
LEAKED = "ok endpoint_blocked\nfail no_egress_captured_down\ncount captured_packets_down 4\nfail leak_test\n"
START, END = "2026-11-03T06:00:00Z", "2026-11-04T07:10:00Z"  # test_analyze_cr's clock, and past its last reading
WATCH = {"schema": 1, "entry_id": "G-cr-qual-1", "watched_from": "2026-11-03T06:00:10Z", "watched_to": END, "stop": None, "vpn_ok": True, "host_ok": True, "hung_before_stop": False, "pauses": []}


class Sim(rounds.Round1Sim, regimes.RegimeSim):
    """A 24 h run of the candidate settings, with §2.115's latency split."""

    def __init__(self, preset="balanced", **kw):
        super().__init__(arm=verdict.ARM[preset], preset=preset,
                         **{**dict(hours=24, hour_s=3600, warm_min=60, rehearsal=False, reason="first_start",
                                   backlog_share=0.3), **kw})
        self.egress = lambda k: {"read": "ok", "hash": EXIT}
        self.run_extra, self.result_extra, self.with_digest = {}, {}, False
        self.tail, self.found_until = 0, float("inf")  # hours after the window; when it stops finding torrents
        self.no_uplink = ()  # hours whose look lacks the field for the machine's own address

    def searchable(self, e):
        return super().searchable(min(e, self.found_until))

    def boundaries(self, times):
        """The collector checks the exit at the tail's hours too."""
        self.hours += self.tail
        try:
            return super().boundaries(times)
        finally:
            self.hours -= self.tail

    def write(self, root, extra_seconds=120):
        self.edits.append((lambda e, i: True, self.add_egress))
        root = super().write(root, extra_seconds + self.tail * self.hour_s)
        rows = [json.loads(l) for l in (root / "samples.jsonl").read_text().splitlines()]
        if (root / "result.json").exists():
            result = json.loads((root / "result.json").read_text())
            ended = datetime.fromisoformat(rows[-1]["time"].replace("Z", "+00:00")) + timedelta(seconds=30)
            result.update(process_identity=rows[0]["process_identity"], ended=ended.isoformat(), finalization_complete=True)
            (root / "result.json").write_text(json.dumps({**result, **self.result_extra}))
        run = json.loads((root / "run.json").read_text())
        run.update(process_identity=rows[0]["process_identity"], started=START, network={"gluetun_network_parent": True})
        run["settings"]["intensity"] = self.preset
        if self.tail:
            run["settings"]["tail_hours"] = self.tail
        run.update(sha256=IMAGE, sha256_kind="image_id", logical_cpus=4, round1={**verdict.PLACEMENT, "arm": self.arm},
                   network_identity={"uplink_hash": UPLINK, "provider": "pia", "protocol": "wireguard"}, **self.run_extra)
        if not self.with_digest:
            del run["image_digest"]  # an image built on the machine has no registry digest
        (root / "run.json").write_text(json.dumps(run))
        return root

    def add_egress(self, row, lines):
        row.setdefault("health", 200)
        row.setdefault("network_parent_identity", "gluetun:1")
        row.setdefault("network_parent_running", True)
        for k in row.get("boundary") or []:
            row["egress"] = self.egress(k)
            if k not in self.no_uplink:
                row.setdefault("uplink", {"read": "ok", "hash": UPLINK})


def write_run(root, sim=None, watch=None, qual=None, leak1=LEAK_OK, leak2=LEAK_OK, retest=None, host=True, end=None):
    root = Path(root)
    root.mkdir(parents=True)
    sim = sim or Sim()
    sim.write(root / "run")
    doc = {"schema": 1, "kind": "cr_qual_run", "preset": sim.preset, "commit": cr.COMMIT,
           "image_id": "sha256:" + IMAGE, "fresh_folder": True, "entry_id": "G-cr-qual-1", "tools_commit": "c" * 40,
           "notice_version": 3, "written_utc": "2026-11-03T05:50:00Z", **(qual or {})}
    (root / "qual.json").write_text(json.dumps(doc))
    watch = {"watched_to": (cr.T0 + timedelta(hours=sim.hours + sim.tail + 1.2)).isoformat(), **(watch or {})} if sim.tail else watch
    (root / "watch.json").write_text(json.dumps({**WATCH, **(watch or {})}))
    logs = {n: t for n, t in (("leak1.log", leak1), ("leak2.log", leak2), ("leak2-retest.log", retest)) if t is not None}
    for name, text in logs.items():
        (root / name).write_text(text)
    last = json.loads((root / "run/samples.jsonl").read_text().splitlines()[-1])["time"]
    stopped = (datetime.fromisoformat(last.replace("Z", "+00:00")) + timedelta(minutes=2)).isoformat()
    (root / "end.json").write_text(json.dumps({
        "schema": 1, "entry_id": "G-cr-qual-1", "stopped_utc": stopped, "exit_code": 0,
        "process_identity": "c:2026-11-03T06:00:00Z", "oom_killed": False,
        "leak_logs": {n: hashlib.sha256(t.encode()).hexdigest() for n, t in logs.items()}, **(end or {})}))
    if host:
        t0, lines = cr.T0 + timedelta(minutes=50), [{"kind": "header", "vcpus": 4}]
        lines += [{"utc": (t0 + timedelta(seconds=10 * i)).isoformat().replace("+00:00", "Z"), "cpu": 0.9 if i % 10 == 0 else 0.4,
                   "steal": 0.0, "disk_write_ms": 3.0, "disk_inflight": 0} for i in range(9200)]
        (root / "host.jsonl").write_text("".join(json.dumps(x) + "\n" for x in lines))
    return root


def quiet_rehearsal(preset="balanced"):
    """The dry run's few minutes on a network with no way out: nothing is found, asked or sent."""
    sim = Sim(preset, hours=1, hour_s=120, warm_min=1, rehearsal=True, rate=0.0)
    sim.bundle, sim.utp_in, sim.grants, sim.qps, sim.first_failure = dict.fromkeys(sim.bundle, 0.0), 0.0, 0.0, 0.0, 0
    sim.tail = 1
    return sim


def slots_read(value):
    """An edit of one reading: the slots gauge shows `value`."""
    name = f"lodestar_{analyze_cr.LEDGER['cap']} "
    return lambda row, lines: lines.__setitem__(slice(None), [f"{name}{value}" if l.startswith(name) else l for l in lines])


class RunBase(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tmp, self.n = Path(temp.name), 0

    def run_of(self, *a, **kw):
        self.n += 1
        return write_run(self.tmp / f"run{self.n}", *a, **kw)

    def copies_of(self, root):
        """The same run again and again: writing one costs far more than copying it."""
        while True:
            self.n += 1
            yield Path(shutil.copytree(root, self.tmp / f"copy{self.n}"))

    def judged(self, *a, diagnosed=None, **kw):
        return verdict.judge(verdict.load(self.run_of(*a, **kw)), diagnosed)

    def main(self, root, *more):
        out, text = root / "verdict", io.StringIO()
        with contextlib.redirect_stdout(text), contextlib.redirect_stderr(text):
            code = verdict.main([str(root), "--out", str(out), *more])
        return code, text.getvalue(), out


class WholeRunTests(RunBase):
    def test_a_clean_run_that_meets_every_line_passes(self):
        code, text, out = self.main(self.run_of())
        report = json.loads((out / "verdict.json").read_text())
        self.assertEqual((code, report["verdict"], report["judged_at_step"], report["next"]),
                         (0, "PASS", 5, "promote_balanced"))
        self.assertEqual((report["invalid"], report["notes"], report["security_findings"]), ([], [], []))
        self.assertEqual(text.splitlines()[0], "PASS")
        self.assertEqual((report["entry_id"], report["tools_commit"], report["notice_version"]), ("G-cr-qual-1", "c" * 40, 3))
        self.assertEqual((out / "verdict.md").read_text(), text)
        self.assertEqual({p.name for p in out.iterdir()}, {"verdict.json", "verdict.md"})
        self.assertEqual(out.stat().st_mode & 0o777, 0o700)
        self.assertEqual(len(report["hourly_net_per_min"]), 24)
        self.assertEqual({l["status"] for l in report["lines"].values()}, {"met"})

    def test_aggressive_is_judged_against_its_own_settings(self):
        report = self.judged(Sim("aggressive"))
        self.assertEqual((report["verdict"], report["next"]), ("PASS", "promote_aggressive"))
        mixed = self.judged(Sim("aggressive"), qual={"preset": "balanced"})
        self.assertEqual((mixed["verdict"], mixed["invalid"]), ("NO VERDICT", ["segment_invalid", "settings_not_confirmed"]))

    def test_a_slow_run_fails(self):
        report = self.judged(Sim(rate=90.0))
        self.assertEqual((report["verdict"], report["judged_at_step"], report["lines"]["mean"]["status"]),
                         ("FAIL", 3, "missed"))

    def test_the_latency_lines_are_the_split_ones(self):
        slow_backlog = self.judged(Sim(backlog_latency=150))
        self.assertEqual([slow_backlog["lines"][k]["status"] for k in ("p50_backlog", "p95_clear")], ["missed", "met"])
        slow_clear = self.judged(Sim(latency=900))
        self.assertEqual([slow_clear["lines"][k]["status"] for k in ("p50_backlog", "p95_clear")], ["met", "missed"])
        self.assertEqual((slow_backlog["verdict"], slow_clear["verdict"]), ("FAIL", "FAIL"))

    def test_a_memory_leak_fails(self):
        sim = Sim()
        sim.anon = lambda e: (200 << 20) + int(e / 3600 * (5 << 20))
        report = self.judged(sim)
        self.assertEqual((report["verdict"], report["next"]), ("FAIL", "runner_memory"))
        self.assertEqual(report["lines"]["memory_slope"]["label"], "clearly_over")

    def test_a_switch_not_in_effect_gives_no_verdict(self):
        sim = Sim()
        sim.effective["utp"] = False
        report = self.judged(sim)
        self.assertEqual((report["verdict"], report["invalid"], report["failed_checks"]),
                         ("NO VERDICT", ["segment_void", "settings_not_confirmed"], ["declared_switches"]))

    def test_the_wrong_preset_in_effect_gives_no_verdict(self):
        sim = Sim()
        sim.api["intensity"] = "aggressive"
        self.assertEqual(self.judged(sim)["verdict"], "NO VERDICT")

    def test_a_failed_reading_a_gap_and_a_late_boundary_give_no_verdict(self):
        failed, gap, late = Sim(), Sim(), Sim()
        failed.edits.append((lambda e, i: i == 500, lambda row, lines: row.update(metrics_ok=False)))
        gap.drop = lambda e: 30000 < e < 30250
        late.drop = lambda e: 7205 <= e < 7325
        for sim, check in ((failed, "no_failed_scrape_in_window"), (gap, "scrape_gaps_within_180s"),
                           (late, "boundary_scrapes_on_time")):
            with self.subTest(check=check):
                report = self.judged(sim)
                self.assertEqual((report["verdict"], report["judged_at_step"]), ("NO VERDICT", 2))
                self.assertIn(check, report["failed_checks"])

    def test_a_run_that_stopped_early_gives_no_verdict(self):
        sim = Sim(hours=24)
        sim.drop = lambda e: e > 40000
        sim.result = dict(sim.result, reason="operator_stop")
        report = self.judged(sim, watch={"stop": "vpn_silent", "vpn_ok": False})
        self.assertEqual(report["verdict"], "NO VERDICT")
        self.assertIsNone(report["lines"])
        self.assertLessEqual({"vpn_silent", "window_incomplete"}, set(report["invalid"]))

    def test_a_rehearsal_is_never_a_verdict(self):
        report = self.judged(Sim(rehearsal=True))
        self.assertEqual((report["verdict"], report["invalid"]), ("NO VERDICT", ["rehearsal"]))

    def test_a_docker_that_reports_a_digest_for_a_local_image_is_judged_the_same(self):
        sim = Sim()
        sim.with_digest = True
        self.assertEqual(self.judged(sim)["verdict"], "PASS")

    def test_another_image_or_commit_gives_no_verdict(self):
        self.assertEqual(self.judged(qual={"image_id": "sha256:" + "0" * 64})["invalid"], ["wrong_image"])
        self.assertEqual(self.judged(qual={"commit": "0" * 40})["invalid"], ["wrong_commit"])

    def test_torrents_before_the_first_reading_are_noted_when_the_folder_was_seen_empty(self):
        def sim():
            s = Sim()
            s.edits.append((lambda e, i: i == 0, lambda row, lines: row["values"].update(torrents=3)))
            return s
        report = self.judged(sim())
        self.assertEqual((report["verdict"], report["notes"]), ("PASS", ["first_reading_after_first_torrents"]))
        stale = self.judged(sim(), qual={"fresh_folder": False})
        self.assertEqual((stale["verdict"], stale["invalid"]), ("NO VERDICT", ["folder_not_fresh", "segment_invalid"]))

    def test_a_late_first_count_is_noted(self):
        sim = Sim()
        sim.edits.append((lambda e, i: i == 0, lambda row, lines: row["values"].pop("torrents")))
        sim.edits.append((lambda e, i: i == 3, lambda row, lines: row["values"].update(torrents=900)))
        report = self.judged(sim)
        self.assertEqual((report["verdict"], report["notes"]), ("PASS", ["first_reading_late"]))

    def test_a_first_count_that_is_late_and_high_or_never_comes_gives_no_verdict(self):
        def sim(late, count):
            s = Sim()

            def torrents(row, lines):
                n = row["sequence"]
                row["values"].pop("torrents", None)
                if count is not None and n >= late:
                    row["values"]["torrents"] = count
            s.edits.append((lambda e, i: True, torrents))
            return s
        for late, count, want in ((3, 5_000_000, []), (3, None, []), (3, 1001, []), (3, 1000, None)):
            with self.subTest(count=count):
                report = self.judged(sim(late, count))
                self.assertEqual((report["verdict"], report["invalid"]),
                                 ("PASS", []) if want is None else ("NO VERDICT", ["store_not_shown_fresh"]))

    def test_the_fresh_store_exemption_covers_no_other_failed_check(self):
        sim = Sim()
        sim.edits.append((lambda e, i: i == 0, lambda row, lines: row["values"].update(torrents=3)))
        sim.edits.append((lambda e, i: i == 500, lambda row, lines: row.update(metrics_ok=False)))
        self.assertEqual(self.judged(sim)["invalid"], ["segment_invalid"])

    def test_the_exit_codes(self):
        """1 is Python's own for a crash, so it's never a verdict."""
        self.assertEqual(self.main(self.run_of(Sim(rate=90.0), host=False))[0], 3)
        self.assertEqual((verdict.EXIT, verdict.WITHHELD), ({"PASS": 0, "FAIL": 3, "NO VERDICT": 4}, 5))

    def test_evidence_of_an_unforeseen_shape_gives_no_verdict_never_a_crash(self):
        root = self.run_of()
        copies = self.copies_of(root)
        result = json.loads((root / "run/result.json").read_text())
        deep = "[" * 100000 + "]" * 100000
        for name, text, want in (
                ("run/result.json", json.dumps({**result, "reason": "process_exited_1", "shutdown": [1]}), 4),
                ("run/result.json", json.dumps({**result, "reason": [1]}), 4),
                ("watch.json", json.dumps({**WATCH, "pauses": [{"utc": "2026-11-03T08:00:00Z", "seconds": 0}]})
                 .replace('"seconds": 0', '"seconds": ' + "9" * 400), 4),
                ("watch.json", json.dumps({**WATCH, "pauses": [{"utc": "2026-11-03T08:00:00Z", "seconds": 1e308}]}), 4),
                ("run/run.json", json.dumps({**json.loads((root / "run/run.json").read_text()), "network_identity": [1]}), 4),
                ("host.jsonl", deep + "\n", 0)):
            with self.subTest(name=name, text=text[:80]):
                copy_ = next(copies)
                (copy_ / name).write_text(text)
                self.assertEqual(self.main(copy_)[0], want)
        last = next(copies)
        (last / "leak2.log").write_text(LEAKED)
        with mock.patch.object(verdict, "check_qual", side_effect=TypeError):
            report = verdict.judge_folder(last)
            self.assertEqual(self.main(last)[0], 4)
        self.assertIn("evidence_unforeseen", report["invalid"])
        self.assertEqual(report["security_findings"], ["leak_check_failed_second"])  # kept whatever else is lost

    def test_host_load_is_recorded_and_changes_nothing(self):
        report = self.judged()
        host = report["resources"]["host"]
        self.assertEqual((host["cpu_p95"], host["logical_cpus"], host["coverage"]), (0.9, 4, 1.0))
        self.assertEqual((host["steal_p95"], host["disk_write_p99_ms"]), (0.0, 3.0))
        self.assertEqual((len(host["cpu_p95_by_hour"]), report["verdict"]), (24, "PASS"))
        self.assertAlmostEqual(report["resources"]["lodestar_cpu_cores_mean"], 0.1)
        without = self.judged(host=False)
        self.assertEqual((without["verdict"], without["notes"]), ("PASS", ["host_samples_incomplete"]))

    def test_unreadable_evidence_gives_no_verdict(self):
        copies = self.copies_of(self.run_of(host=False))
        for name in ("qual.json", "watch.json", "run/run.json", "run/result.json", "run/samples.jsonl", "leak1.log",
                     "leak2.log"):
            for how in ("gone", "garbled"):
                with self.subTest(name=name, how=how):
                    root = next(copies)
                    (root / name).unlink() if how == "gone" else (root / name).write_text("{\x00[")
                    code, _, out = self.main(root)
                    self.assertEqual(code, 4)
                    self.assertEqual(json.loads((out / "verdict.json").read_text())["verdict"], "NO VERDICT")


MIB = 1 << 20
FIRST = 3605.0  # the window's first reading: 60 min of warm-up after the first scrape


def with_tail(rise, **kw):
    """A run that went on for 12 h. `rise` is its memory in MiB at an hour of the window or tail."""
    sim = Sim(**kw)
    sim.tail = 12
    sim.anon = lambda e: int((200 + rise(max(0.0, (e - FIRST) / 3600))) * MIB)
    return sim


class TailTests(RunBase):
    """X-cr-balanced-rate: 24 h for the rate and the latency, and 12 h more for the memory slope."""

    def test_memory_is_judged_on_hours_12_to_36_and_the_old_slope_only_shown(self):
        # 3 MiB an hour up to hour 24, then level: half of that over the longer window.
        levels = self.judged(with_tail(lambda h: 3 * min(h, 24)))
        self.assertEqual((levels["verdict"], levels["next"]), ("PASS", "promote_balanced"))
        self.assertAlmostEqual(levels["lines"]["memory_slope"]["slope"], 1.5, delta=0.02)
        old = levels["memory_context"]["hours_12_to_24"]
        self.assertAlmostEqual(old["slope"], 3.0, delta=0.02)
        self.assertGreater(old["upper_bound"], verdict.SLOPE_MAX)
        text = verdict.markdown(levels)
        self.assertIn("memory slope over hours 12 to 36, upper bound", text)
        self.assertIn("- Over hours 12 to 24 alone: 3.0", text)
        self.assertEqual(verdict.problems(levels), [])
        # Level up to hour 24, then 5 MiB an hour: the old window would have passed it.
        climbs = self.judged(with_tail(lambda h: 5 * max(0, h - 24)))
        self.assertEqual((climbs["verdict"], climbs["next"]), ("FAIL", "runner_memory"))
        self.assertLessEqual(climbs["memory_context"]["hours_12_to_24"]["upper_bound"], verdict.SLOPE_MAX)
        self.assertGreater(climbs["memory_context"]["mib_per_1000_stored"], 0.5)  # over the tail too

    def test_the_rate_and_the_latency_never_see_the_tail(self):
        def lines(report):
            return {k: l for k, l in report["lines"].items() if k != "memory_slope"}
        plain = self.judged(Sim())
        ended = with_tail(lambda h: 0)
        ended.found_until = FIRST + (24 + 8) * 3600  # nothing new in the last 4 hours
        tailed = self.judged(ended)
        self.assertEqual((tailed["verdict"], lines(tailed)), ("PASS", lines(plain)))
        self.assertEqual(tailed["memory_context"]["after_24"]["lowest_hour"], 0)  # shown, not judged
        self.assertIn("a minute, 0.00 in the slowest hour", verdict.markdown(tailed))
        for same in ("hourly_net_per_min", "window_start_utc", "window_end_utc", "resources"):
            self.assertEqual(tailed[same], plain[same], same)
        slow = with_tail(lambda h: 0, rate=90.0)
        self.assertEqual(self.judged(slow)["lines"]["mean"]["status"], "missed")

    def test_a_crawl_that_stalls_after_24_hours_leaves_memory_unmeasured(self):
        """The runner, 2026-12-28: it shows nothing about memory. The rate keeps its own judgment."""
        for hours, want, status in ((7.1, "PASS", "met"), (6.9, "NO VERDICT", "not_measured")):  # 71 and 69 a minute
            with self.subTest(hours=hours):
                sim = with_tail(lambda h: 0)
                sim.found_until = FIRST + (24 + hours) * 3600
                report = self.judged(sim)
                self.assertEqual((report["verdict"], report["lines"]["memory_slope"]["status"],
                                  report["lines"]["mean"]["status"]), (want, status, "met"))
                self.assertAlmostEqual(report["memory_context"]["after_24"]["stored_per_min"], hours * 10, delta=0.1)
                self.assertEqual("slow_after_the_window" in report["notes"], want != "PASS")
                self.assertEqual("fewer than 70 torrents a minute were stored in hours 24 to 36" in verdict.markdown(report),
                                 want != "PASS")
        self.assertGreaterEqual(report["lines"]["memory_slope"]["value"], 0)  # not judged, but always shown
        self.assertIn("The slope behind the memory line, hours 12 to 36: 0.00 MiB an hour", verdict.markdown(report))
        # The rule never excuses a miss.
        leaks = with_tail(lambda h: 3 * h)
        leaks.found_until = FIRST + (24 + 6.9) * 3600
        report = self.judged(leaks)
        self.assertEqual((report["verdict"], report["lines"]["memory_slope"]["status"], report["next"]),
                         ("FAIL", "missed", "runner_memory"))
        self.assertIn("slow_after_the_window", report["notes"])
        slow = with_tail(lambda h: 0, rate=60.0)  # too slow all along is still the rate's FAIL
        self.assertEqual(self.judged(slow)["verdict"], "FAIL")

    def test_the_floor_after_24_hours_is_the_hourly_one(self):
        for stored, slow in ((70.0, False), (69.999, True), (None, True)):
            self.assertEqual(verdict.slow_tail({"memory_with_tail": {}, "tail": {"stored_per_min": stored}}), slow)
        self.assertFalse(verdict.slow_tail({}))  # a run without the 12 hours

    def test_a_lost_reading_after_24_hours_costs_nothing_and_a_gap_the_memory_line(self):
        for lost, want, status in ((1, "PASS", "met"), (3, "NO VERDICT", "not_measured")):
            with self.subTest(lost=lost):
                sim = with_tail(lambda h: 0)
                since = FIRST + 30.5 * 3600
                sim.drop = lambda e: since <= e < since + lost * 60
                report = self.judged(sim)
                self.assertEqual((report["verdict"], report["lines"]["memory_slope"]["status"], report["invalid"]),
                                 (want, status, []))

    def test_the_growth_is_never_read_across_a_restart(self):
        def rows(restart):
            return [{"e": 60.0 * i, "row": {"process_identity": "b" if restart and i > 1000 else "a", "private_bytes": 200 * MIB + i * 1000},
                     "values": {"start_time_seconds": 1.0}, "snap": {"writer_stored_total": {(): float(i)}}} for i in range(36 * 60 + 1)]
        whole = analyze_cr.memory_growth(rows(False), {"e": 0.0}, 24, 3600, 12)
        cut = analyze_cr.memory_growth(rows(True), {"e": 0.0}, 24, 3600, 12)
        self.assertEqual((whole["available"], cut["available"], cut["reason"]), (True, False, "identity_change"))

    def test_a_run_without_a_tail_is_judged_as_it_always_was(self):
        """Older runs, and the candidate's 24 hours."""
        sim = Sim()
        sim.anon = lambda e: int((200 + 3 * e / 3600) * MIB)
        evidence = verdict.load(self.run_of(sim))
        self.assertNotIn("memory_with_tail", evidence["segment"])
        self.assertNotIn("tail_hours", evidence["run"]["settings"])
        report = verdict.judge(evidence)
        self.assertEqual((report["verdict"], report["next"]), ("FAIL", "runner_memory"))
        self.assertEqual({k: report["lines"]["memory_slope"][k] for k in ("value", "slope")},
                         {"value": evidence["segment"]["memory"]["ci95_mib_per_hour"][1],
                          "slope": evidence["segment"]["memory"]["slope_mib_per_hour"]})
        self.assertIsNone(report["memory_context"]["hours_12_to_24"])
        self.assertIn("memory slope over hours 12 to 24, upper bound", verdict.markdown(report))
        # A longer fit that isn't there is never made up from the rows after the window.
        self.assertEqual((evidence["segment"]["memory"]["from_hour"], evidence["segment"]["memory"]["to_hour"]), (12, 24))

    def test_the_growth_for_each_1000_stored_is_reported(self):
        # The counter in the simulation rises by one a second: 3,600 an hour.
        report = self.judged(with_tail(lambda h: 1.08 * h))
        context = report["memory_context"]
        self.assertAlmostEqual(context["mib_per_1000_stored"], 0.3, delta=0.01)
        self.assertAlmostEqual(context["stored_per_hour"], 3600, delta=5)
        self.assertIn("- For each 1,000 torrents stored in hours 12 to 36: 0.30 MiB", verdict.markdown(report))


class CutTailTests(RunBase):
    """One clean 36 h run, whose tail is then cut or spoiled."""

    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temp.cleanup)
        cls.clean = write_run(Path(cls.temp.name) / "run", with_tail(lambda h: 0), host=False)

    def spoiled(self, change, watch=None, end=None, **result):
        """`change` gets the rows and returns those that stay."""
        root = next(self.copies_of(self.clean))
        rows = change([json.loads(l) for l in (root / "run/samples.jsonl").read_text().splitlines()])
        (root / "run/samples.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
        last = datetime.fromisoformat(rows[-1]["time"].replace("Z", "+00:00"))
        for name, more in (("run/result.json", {"samples": len(rows), "ended": (last + timedelta(seconds=30)).isoformat(), **result}),
                           ("watch.json", watch or {}), ("end.json", {"stopped_utc": (last + timedelta(minutes=2)).isoformat(), **(end or {})})):
            (root / name).write_text(json.dumps({**json.loads((root / name).read_text()), **more}))
        return verdict.judge_folder(root)

    @staticmethod
    def until(hour):
        return lambda rows: [r for r in rows if r["elapsed_seconds"] <= FIRST + hour * 3600]

    def test_the_whole_run_passes(self):
        self.assertEqual(self.spoiled(lambda rows: rows)["verdict"], "PASS")

    def test_a_missing_memory_reading_is_not_measured_and_never_judged_on_24(self):
        def no_memory(rows):
            for r in rows[1800:1801]:
                r["private_bytes"] = None
            return rows
        report = self.spoiled(no_memory)
        self.assertEqual((report["verdict"], report["judged_at_step"], report["lines"]["memory_slope"]["status"],
                          report["lines"]["mean"]["status"]), ("NO VERDICT", 4, "not_measured", "met"))
        self.assertIsNotNone(report["memory_context"]["hours_12_to_24"]["slope"])

    def test_every_boundary_after_24_hours_is_needed(self):
        report = self.spoiled(self.until(35.5))
        self.assertEqual((report["verdict"], report["judged_at_step"], report["invalid"]), ("NO VERDICT", 2, ["segment_invalid"]))
        self.assertIn("tail_complete", report["failed_checks"])

    def test_the_settings_are_checked_at_every_boundary_after_24_hours(self):
        """As in the first 24. Each of these passed until the review of #1846."""
        def paused(api):
            api["settings"]["paused"] = True

        def low(api):
            api["settings"]["intensity"] = "low"

        def silent(api):
            api.clear()
            api["error"] = "unavailable"

        def off(api):
            api["switches"] = dict.fromkeys(verdict.SWITCHES, False)

        def paused_between(api):  # and running again at each boundary
            api["imports"]["paused"] = 1
        for change, hours, check in ((paused, range(25, 37), "crawler_never_paused"), (paused, [25], "crawler_never_paused"),
                                     (paused, [36], "crawler_never_paused"), (low, range(25, 37), "preset_stayed_declared"),
                                     (silent, [30], "settings_checked_each_boundary"), (off, range(25, 37), "switches_stayed_declared"),
                                     (paused_between, [36], "no_pause_annotation")):
            with self.subTest(change=change.__name__, hours=hours):
                def spoil(rows, change=change, hours=hours):
                    for r in rows:
                        if set(r.get("boundary") or []) & set(hours):
                            change(r["api"])
                    return rows
                report = self.spoiled(spoil)
                self.assertEqual((report["verdict"], report["judged_at_step"]), ("NO VERDICT", 2))
                self.assertIn(check, report["failed_checks"])

    def test_work_noted_on_the_machine_after_24_hours_counts(self):
        def noted(hour):
            root = next(self.copies_of(self.clean))
            (root / "run/activity.jsonl").write_text(json.dumps(
                {"category": "other_crawler", "same_boot": True, "elapsed_seconds": FIRST + hour * 3600, "time": "2026-11-04T12:00:00Z"}) + "\n")
            return verdict.judge_folder(root)
        self.assertIn("no_host_activity", noted(30)["failed_checks"])
        self.assertEqual(noted(37)["verdict"], "PASS")

    def test_a_run_stopped_in_its_tail_gives_no_verdict_with_its_figures_shown(self):
        report = self.spoiled(self.until(30), watch={"stop": "vpn_silent", "vpn_ok": False}, reason="operator_stop")
        self.assertEqual((report["verdict"], report["judged_at_step"], report["invalid"]), ("NO VERDICT", 2, ["segment_invalid", "vpn_silent"]))
        self.assertGreater(report["lines"]["mean"]["value"], 100)
        self.assertIsNone(report["lines"]["memory_slope"]["value"])
        alone = self.spoiled(self.until(30), reason="overall_deadline_without_complete_baseline")
        self.assertEqual((alone["verdict"], alone["invalid"]), ("NO VERDICT", ["segment_invalid", "window_incomplete"]))

    def test_a_crash_in_the_tail_is_lodestars_failure(self):
        report = self.spoiled(self.until(30), watch={"stop": "lodestar_exited"}, end={"exit_code": 101},
                              reason="process_exited", shutdown={"exit_code": 101})
        self.assertEqual((report["verdict"], report["judged_at_step"]), ("FAIL", 1))

    def test_a_changed_exit_in_the_tail_still_counts(self):
        def moved(rows):
            for r in rows[1700:]:
                if "egress" in r:
                    r["egress"] = {"read": "ok", "hash": OTHER}
            return rows
        self.assertIn("exit_changed", self.spoiled(moved)["invalid"])

    def test_a_tail_of_another_length_is_unreadable(self):
        for hours in (6, 12.0, -12, True, "12"):
            with self.subTest(hours=hours):
                root = next(self.copies_of(self.clean))
                run = json.loads((root / "run/run.json").read_text())
                run["settings"]["tail_hours"] = hours
                (root / "run/run.json").write_text(json.dumps(run))
                self.assertEqual(verdict.judge_folder(root)["verdict"], "NO VERDICT")


class HourlySim(Sim):
    """A 36 h run with a rate of its own in each hour of the window, 100 a minute before it and after."""

    def __init__(self, rates, tail=12, **kw):
        super().__init__(rate=1.0, **kw)
        self.rates, self.tail = rates, tail

    def searchable(self, e):
        crawled = max(0.0, e - FIRST) / 60
        found = 100 * min(e, FIRST) / 60 + sum(r * min(60, max(0, crawled - 60 * k)) for k, r in enumerate(self.rates))
        return super().searchable(60 * (found + 100 * max(0, crawled - 60 * len(self.rates))))


def hours_of(rates):
    """What the rule reads of a run whose closed hours had `rates`."""
    return {"numerator": {"hourly": [{"net_per_min": r} for r in rates], "window": {"mean_net_per_min": sum(rates) / len(rates)}}}


def stopped_at(rates):
    """The closed hour at which the rule ends a run with `rates`, and why; None if it never does."""
    return next(((n, why) for n in range(1, len(rates) + 1) if (why := verdict.early_stop(hours_of(rates[:n])))), None)


class EarlyRuleTests(unittest.TestCase):
    """X-qual-fail-early: when the closed hours show that a run's rate can't pass any more."""

    def test_the_numbers_are_the_ones_agreed(self):
        self.assertEqual((verdict.WINDOW_HOURS, verdict.MEAN_FROM_HOUR, verdict.MEAN_ROOM, verdict.HOUR_MIN, verdict.MEAN_MIN),
                         (24, 6, 1.25, 70.0, 100.0))

    def test_an_hour_at_69_9_ends_it_and_one_at_70_doesnt(self):
        self.assertEqual(stopped_at([110.0, 110.0, 69.9]), (3, "rate_hour_low"))
        self.assertEqual(stopped_at([69.9]), (1, "rate_hour_low"))  # no hour is excused
        self.assertIsNone(stopped_at([110.0, 110.0, 70.0]))
        self.assertIsNone(stopped_at([70.0] + [110.0] * 23))

    def test_a_run_like_g_cr_qual_2_ends_at_the_hour_the_rule_says(self):
        """Its mean was 82.03. The better its best hour, the longer the rule waits."""
        for best, hour in ((82.03, 6), (84, 6), (86, 8), (88, 9), (90, 11), (92, 12), (95, 13)):
            rates = [(82.03 * 24 - best) / 23] * 24
            rates[1] = best
            self.assertEqual(stopped_at(rates), (hour, "rate_mean_lost"), best)

    def test_the_mean_is_left_alone_before_the_sixth_hour_and_within_its_room(self):
        self.assertIsNone(stopped_at([70.0] * 5))
        self.assertEqual(stopped_at([70.0] * 6), (6, "rate_mean_lost"))
        # After six hours at x, the 18 left need (2400 - 6x) / 18, which is 1.25x at x = 84.2105.
        self.assertEqual(stopped_at([84.21] * 6), (6, "rate_mean_lost"))
        self.assertIsNone(stopped_at([84.22] * 6))

    def test_at_the_windows_end_the_mean_itself_decides(self):
        self.assertIsNone(stopped_at([100.0] * 24))
        self.assertIsNone(stopped_at([90.0] * 12 + [110.0] * 12))
        self.assertEqual(stopped_at([100.0] * 23 + [99.9]), (24, "rate_mean_lost"))

    def test_hours_that_arent_known_decide_nothing(self):
        for rates in ([], [None] * 6, [50.0, None], [50.0] * 25):
            segment = {"numerator": {"hourly": [{"net_per_min": r} for r in rates], "window": {"mean_net_per_min": 50.0}}}
            self.assertIsNone(verdict.early_stop(segment), rates)
        for segment in ({}, {"numerator": None}, {"numerator": {"hourly": [{"net_per_min": 50.0}], "window": {}}}):
            self.assertIsNone(verdict.early_stop(segment), segment)

    def test_a_run_that_would_pass_is_only_ended_if_it_speeds_up_by_more_than_its_room(self):
        """The search for a wrong stop: made-up runs that end at a mean of exactly 100 or a little
        over, no hour under 70. The hour rule never ends one. The mean's does only when the hours
        left average more than 1.25 times the best one before them."""
        rng = random.Random(20261228)

        def ramp(first, last):
            start, over = rng.uniform(0.7, 1), rng.randint(first, last)
            return [(start + (1 - start) * min(1, k / over)) * rng.gauss(1, 0.08) for k in range(24)]

        def walk():
            level, out = 1.0, []
            for _ in range(24):
                level *= rng.uniform(0.85, 1.18)
                out.append(level)
            return out
        shapes = {"steady": lambda: [rng.gauss(1, 0.1) for _ in range(24)], "slow start": lambda: ramp(1, 6),
                  "long rise": lambda: ramp(7, 23), "wandering": walk}
        wrong = dict.fromkeys(shapes, 0)
        for shape, draw in shapes.items():
            passing = 0
            while passing < 1500:
                rates = draw()
                mean = rng.choice((100.0, rng.uniform(100, 110)))
                scale = mean / (sum(rates) / 24)
                rates = [r * scale for r in rates]
                if min(rates) < 70 or sum(rates) / 24 < 100:
                    continue
                passing += 1
                found = stopped_at(rates)
                if found:
                    n, why = found
                    wrong[shape] += 1
                    self.assertEqual(why, "rate_mean_lost", rates)
                    self.assertGreater(sum(rates[n:]) / (24 - n), 1.25 * max(rates[:n]) - 1e-6, rates)
        self.assertEqual((wrong["steady"], wrong["slow start"]), (0, 0), wrong)
        self.assertLess(sum(wrong.values()), 6000 * 0.05, wrong)

    def test_the_known_limit_of_the_rule(self):
        """Six hours at the floor and 18 at 110 end at exactly 100, and are ended at hour 6."""
        rates = [70.0] * 6 + [110.0] * 18
        self.assertEqual(sum(rates) / 24, 100.0)
        self.assertEqual(stopped_at(rates), (6, "rate_mean_lost"))


class EarlyStopTests(RunBase):
    """The verdict on a run that its watch ended early, on whole made-up runs cut at an hour mark."""

    SLOW, LOW = [82.0] * 24, [110.0, 110.0, 66.0] + [110.0] * 21

    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temp.cleanup)
        cls.slow, cls.low = (write_run(Path(cls.temp.name) / name, HourlySim(rates), host=False)
                             for name, rates in (("slow", cls.SLOW), ("low", cls.LOW)))

    def cut(self, whole, hours, stop, change=lambda rows: rows, watch=None, end=None, qual=None, **result):
        """The run as it's left when its watch ends it two readings after `hours` closed hours."""
        root = next(self.copies_of(whole))
        rows = [json.loads(l) for l in (root / "run/samples.jsonl").read_text().splitlines()]
        rows = change([r for r in rows if r["elapsed_seconds"] <= FIRST + hours * 3600 + 120])
        (root / "run/samples.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
        last = datetime.fromisoformat(rows[-1]["time"].replace("Z", "+00:00"))
        at = lambda minutes: (last + timedelta(minutes=minutes)).isoformat()
        for name, more in (("run/result.json", {"samples": len(rows), "ended": at(0.5), "reason": "operator_stop", **result}),
                           ("watch.json", {"stop": stop, "hours": hours, "watched_to": at(0), **(watch or {})}),
                           ("qual.json", qual or {}), ("end.json", {"stopped_utc": at(1), **(end or {})})):
            (root / name).write_text(json.dumps({**json.loads((root / name).read_text()), **more}))
        return root

    def judged_at(self, *a, **kw):
        report = verdict.judge_folder(self.cut(*a, **kw))
        self.assertEqual(verdict.problems(report), [])
        return report

    def statuses(self, report):
        return {k: l["status"] for k, l in report["lines"].items()}

    def test_a_mean_out_of_reach_is_a_fail_with_the_rest_not_measured(self):
        code, text, out = self.main(self.cut(self.slow, 6, "rate_mean_lost"))
        report = json.loads((out / "verdict.json").read_text())
        self.assertEqual((code, report["verdict"], report["judged_at_step"], report["invalid"]), (3, "FAIL", 3, []))
        self.assertEqual(text.splitlines()[0],
                         "FAIL, stopped early after hour 6 of 24 because the 24 h mean can't reach 100 a minute any more")
        self.assertEqual(self.statuses(report), {"mean": "missed", "worst_hour": "not_measured", "p50_backlog": "not_measured",
                                                 "p95_clear": "not_measured", "memory_slope": "not_measured"})
        self.assertEqual(report["next"], "runner_decides")
        self.assertAlmostEqual(report["stopped_early"]["mean_so_far"], 82, delta=1)
        self.assertAlmostEqual(report["stopped_early"]["needed_after"], 106, delta=0.5)
        self.assertEqual(len(report["hourly_net_per_min"]), 6)
        self.assertIn("A mean over a part of the window doesn't say where the whole would have ended.", text)
        self.assertNotIn("| met |", text)
        self.assertNotIn("Aggressive", text)

    def test_a_low_hour_is_a_fail_that_says_so(self):
        report = self.judged_at(self.low, 3, "rate_hour_low")
        self.assertEqual((report["verdict"], report["headline"], report["next"]),
                         ("FAIL", "FAIL, stopped early after hour 3 of 24 because an hour was under 70 a minute", "runner_decides"))
        self.assertEqual(self.statuses(report), {"mean": "not_measured", "worst_hour": "missed", "p50_backlog": "not_measured",
                                                 "p95_clear": "not_measured", "memory_slope": "not_measured"})
        self.assertEqual(report["lines"]["worst_hour"]["hours_under"], 1)
        self.assertEqual((report["memory_context"]["hours_to"], report["memory_context"]["mib_per_1000_stored"]), (36, None))

    def test_after_all_24_hours_only_memory_is_open(self):
        report = self.judged_at(self.slow, 24, "rate_mean_lost")
        self.assertEqual(self.statuses(report), {"mean": "missed", "worst_hour": "met", "p50_backlog": "met", "p95_clear": "met",
                                                 "memory_slope": "not_measured"})
        self.assertEqual((report["verdict"], report["next"]), ("FAIL", "runner_decides"))

    def test_a_part_of_the_run_gives_each_hour_the_whole_runs_figure(self):
        """So a run that would pass by the full rules is never ended for an hour, and the reverse."""
        for whole in (self.slow, self.low):
            full = verdict.judge_folder(whole)["hourly_net_per_min"]
            for hours in (1, 3, 6, 17, 24):
                self.assertEqual(verdict.so_far(whole, hours)["rates"], full[:hours])

    def test_any_other_fault_still_gives_no_verdict(self):
        for kw in ({"watch": {"pauses": [{"utc": "2026-11-03T08:00:00Z", "seconds": 31}]}}, {"end": {"exit_code": None}, "shutdown": {}},
                   {"qual": {"fresh_folder": False}}, {"finalization_complete": False}, {"qual": {"commit": "9" * 40}}):
            with self.subTest(kw=kw):
                report = self.judged_at(self.slow, 6, "rate_mean_lost", **kw)
                self.assertEqual((report["verdict"], set(self.statuses(report).values())), ("NO VERDICT", {"not_judged"}))
        root = self.cut(self.slow, 6, "rate_mean_lost")
        (root / "leak2.log").write_text(LEAKED)
        self.assertEqual(verdict.judge_folder(root)["verdict"], "NO VERDICT")

    def test_lodestars_own_failure_still_comes_first(self):
        report = self.judged_at(self.slow, 6, "rate_mean_lost", end={"exit_code": 101}, shutdown={"exit_code": 101})
        self.assertEqual((report["verdict"], report["judged_at_step"], report["lodestar_failure"]["what"]),
                         ("FAIL", 1, "lodestar_exited"))
        killed = self.judged_at(self.slow, 6, "rate_mean_lost", end={"exit_code": 137}, shutdown={"exit_code": 137})
        self.assertEqual((killed["verdict"], killed["notes"][-1]), ("FAIL", "killed_after_the_window"))

    def test_the_watchs_word_alone_is_never_a_miss_and_never_a_pass(self):
        for whole, hours, stop in ((self.slow, 5, "rate_mean_lost"), (self.slow, 6, "rate_hour_low"), (self.low, 2, "rate_hour_low"),
                                   (self.low, 6, "rate_mean_lost")):
            report = self.judged_at(whole, hours, stop)
            self.assertEqual((report["verdict"], report["stopped_early"]), ("NO VERDICT", None), (hours, stop))
            self.assertIn("early_stop_not_shown", report["invalid"])
        report = verdict.judge_folder(self.cut(self.slow, 5, "rate_mean_lost", watch={"hours": 6}))
        self.assertIn("early_stop_not_shown", report["invalid"])  # an hour that wasn't closed

    def test_the_record_of_an_early_stop_names_its_hours_and_no_other_does(self):
        for more, usable in (({"stop": "rate_hour_low", "hours": 3}, True), ({"stop": "rate_hour_low"}, False),
                             ({"stop": "rate_hour_low", "hours": 25}, False), ({"stop": "rate_hour_low", "hours": 0}, False),
                             ({"stop": "rate_hour_low", "hours": True}, False), ({"stop": "disk_low", "hours": 3}, False),
                             ({"hours": 3}, False)):
            self.assertEqual(verdict.check_watch({**WATCH, **more}) is not None, usable, more)

    def test_a_gap_never_counts_as_a_slow_hour(self):
        """The third hour loses its readings, or the counters in them: nothing may be decided."""
        def without(rows, gone):
            return [r for r in rows if not gone(r["elapsed_seconds"] - FIRST)]
        spoil = {"scrape_gaps_within_180s": lambda rows: without(rows, lambda e: 7500 < e < 10000),
                 "no_failed_scrape_in_window": lambda rows: [{**r, "metrics_ok": r["elapsed_seconds"] != FIRST + 9000} for r in rows],
                 "boundary_scrapes_on_time": lambda rows: without(rows, lambda e: 10800 <= e < 10900)}
        for name, change in spoil.items():
            with self.subTest(name=name):
                root = self.cut(self.low, 4, "rate_hour_low", change)
                rows = [json.loads(l) for l in (root / "run/samples.jsonl").read_text().splitlines()]
                metrics = root / "run/metrics"  # readings are numbered in a row, whatever is missing
                for i, r in enumerate(rows):
                    if r["sequence"] != i:
                        shutil.copy(metrics / f"{r['sequence']:05d}.prom", metrics / f"{i:05d}.prom")
                        r["sequence"] = i
                (root / "run/samples.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
                self.assertIn(name, verdict.so_far(root, 3)["unsure"])
                self.assertEqual(verdict.judge_folder(root)["verdict"], "NO VERDICT")

    def test_the_candidates_run_is_ended_alike_but_not_at_its_own_end(self):
        had = {"commit": "9" * 40, "entry_id": "G-cr-qual-2", "preset": "balanced", "switches": {**verdict.SWITCHES, "safe_restart": True}}
        sim = HourlySim(self.SLOW, tail=0)
        whole = self.run_of(sim, host=False, qual={"entry_id": CRAWL, "qualified": had}, watch={"entry_id": CRAWL}, end={"entry_id": CRAWL})
        run = json.loads((whole / "run/run.json").read_text())
        run["config"].update(SHIPPED)
        (whole / "run/run.json").write_text(json.dumps(run))
        report = self.judged_at(whole, 6, "rate_mean_lost")
        self.assertEqual((report["verdict"], report["next"], report["memory_context"]["hours_to"]), ("FAIL", "new_candidate", 24))
        self.assertEqual([verdict.so_far(whole, h)["stop"] for h in (5, 6, 23, 24)], [None, "rate_mean_lost", "rate_mean_lost", None])
        self.assertEqual(verdict.so_far(self.slow, 24)["stop"], "rate_mean_lost")  # 12 more hours would follow

    def test_the_watchs_own_look_reads_a_run_that_still_goes_on(self):
        """The real process, on a run with no end yet and a reading half written."""
        root = self.cut(self.slow, 6, "rate_mean_lost")
        (root / "run/result.json").unlink()
        with (root / "run/samples.jsonl").open("a") as f:
            f.write('{"sequence": 4')
        system = watching.System(root / "run", root, 0)
        self.addCleanup(system.drop_look)

        def seen():
            until = time.monotonic() + 60
            while (found := system.hours_seen()) is None and time.monotonic() < until:
                time.sleep(0.05)
            return found
        system.look_at_hours(3)
        system.look_at_hours(6)  # the first one is dropped
        found = seen()
        self.assertEqual((found["hours"], len(found["rates"]), found["stop"], found["unsure"]), (6, 6, "rate_mean_lost", []))
        self.assertIsNone(system.hours_seen())  # told once
        (root / "qual.json").unlink()
        real = subprocess.Popen
        with mock.patch.object(subprocess, "Popen", lambda *a, **kw: real(*a, **{**kw, "stderr": subprocess.DEVNULL})):
            system.look_at_hours(6)
        self.assertEqual(seen(), {})


class DryRunEarlyTests(RunBase):
    """`watch.py early`, on a rehearsal as the dry run's collector leaves it."""

    def rehearsal(self):
        root = self.run_of(quiet_rehearsal(), leak1=None, leak2=None, host=False)
        self.main(root)
        return root

    def early(self, root):
        text = io.StringIO()
        with contextlib.redirect_stdout(text):
            code = watching.main(["early", str(root)])
        return code, text.getvalue().splitlines()

    def test_it_passes_on_a_rehearsal(self):
        self.assertEqual(self.early(self.rehearsal()), (0, ["ok early_stop"]))

    def test_it_names_what_fails(self):
        root = self.rehearsal()
        with mock.patch.object(watching.System, "look_at_hours", lambda self, hours: None), \
                mock.patch.object(watching, "HOURS_WAIT", 0):
            self.assertEqual(self.early(root), (1, ["fail early_hours_read"]))
        rates, want = watching.MADE_UP[1]
        with mock.patch.object(watching, "MADE_UP", ((rates, [None] * len(want)),)):
            self.assertEqual(self.early(root), (1, ["fail early_hours_judged"]))
        with mock.patch.object(watching, "MADE_UP", (watching.MADE_UP[1],)), \
                mock.patch.object(watching.verdict, "judge_folder", lambda _: {"headline": "FAIL"}):
            self.assertEqual(self.early(root), (1, ["fail early_verdict"]))
        run = json.loads((root / "run/run.json").read_text())
        run["clock"]["ntp_start"]["synchronized"] = False  # and the rehearsal's own verdict didn't name it
        (root / "run/run.json").write_text(json.dumps(run))
        with mock.patch.object(watching, "MADE_UP", (watching.MADE_UP[1],)):
            self.assertEqual(self.early(root), (1, ["saw hours_unread: ntp_synchronized", "fail early_hours_whole"]))


class OtherVersionTests(RunBase):
    """X-cr-balanced-rate moved Balanced from 200 questions a second and 80 slots to 250 and 128, in
    these tools too. A run of another version is never a FAIL here."""

    def told(self, report):
        self.assertEqual((report["verdict"], report["next"]), ("NO VERDICT", "own_tools"))
        self.assertIn("other_version", report["invalid"])
        self.assertIn("judge it with the tools of its commit", verdict.markdown(report))
        self.assertEqual(verdict.problems(report), [])

    def test_other_slots(self):
        old = Sim(rate=82.0)  # as G-cr-qual-2: under its line too
        old.cap = 80
        self.told(self.judged(old))

    def test_a_crash_with_other_slots_before_the_window_was_whole(self):
        old = Sim()
        old.cap, old.drop = 80, lambda e: e > 40000
        old.result = dict(old.result, reason="process_exited", shutdown={"exit_code": 101})
        self.told(self.judged(old, watch={"stop": "lodestar_exited"}, end={"exit_code": 101}))

    def test_a_higher_rate(self):
        faster = Sim()
        faster.qps = 300.0
        self.told(self.judged(faster))

    def test_slots_that_are_as_the_tools_know_them_say_nothing(self):
        for cap in (None, 128):
            sim = Sim()
            sim.cap = cap
            self.assertEqual(self.judged(sim)["verdict"], "PASS")
        # Without the slots switch it's 32, and the switch is what's wrong then.
        off = Sim()
        off.effective["preset_slots"], off.cap = False, 32
        self.assertNotIn("other_version", self.judged(off)["invalid"])

    def test_a_first_reading_before_the_dhts_start_says_nothing(self):
        """The gauge reads 0 until the node has looked its routers up. A run isn't lost for that."""
        early = Sim()
        early.edits.append((lambda e, i: i < 2, slots_read(0)))
        report = self.judged(early)
        self.assertEqual((report["verdict"], report["other_version"]), ("PASS", None))

    def test_a_zero_after_the_start_or_all_through_still_counts(self):
        later, never, other, stuck = Sim(), Sim(), Sim(), Sim()
        stuck.edits.append((lambda e, i: i < 3, slots_read(0)))  # no name lookup takes two minutes
        later.edits.append((lambda e, i: i == 500, slots_read(0)))
        never.cap = 0
        other.cap = 80  # another version's slots, behind a first 0
        other.edits.append((lambda e, i: i == 0, slots_read(0)))
        for sim, seen in ((later, [0, 128]), (never, [0]), (other, [80]), (stuck, [0, 128])):
            report = self.judged(sim)
            self.told(report)
            self.assertEqual(report["other_version"], {"slots": seen, "slots_expected": 128, "intervals_over_rate": 0})

    def test_a_reading_without_the_counter_is_no_higher_rate(self):
        sim = Sim()
        sim.qps = 250.5  # within the allowance for a reading's own timing
        sim.edits.append((lambda e, i: i == 500, lambda row, lines: lines.__setitem__(
            slice(None), [l for l in lines if not l.startswith("lodestar_dht_queries_out_total")])))
        report = self.judged(sim)
        self.assertEqual(report["verdict"], "NO VERDICT")
        self.assertNotIn("other_version", report["invalid"])


class OneRunTests(RunBase):
    """The records have to be of one run, and of one VPN container, whatever watch.json says."""

    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temp.cleanup)
        cls.clean = write_run(Path(cls.temp.name) / "run", host=False)

    def changed(self, name, change):
        self.n += 1
        root = Path(shutil.copytree(self.clean, self.tmp / f"copy{self.n}"))
        path = root / name
        if name.endswith(".jsonl"):
            rows = [json.loads(l) for l in path.read_text().splitlines()]
            change(rows)
            path.write_text("".join(json.dumps(x) + "\n" for x in rows))
        else:
            doc = json.loads(path.read_text())
            change(doc)
            path.write_text(json.dumps(doc))
        return verdict.judge_folder(root)

    def test_the_vpn_container_must_be_one_and_running_in_every_row(self):
        for name, change in (
                ("run/result.json", lambda d: d.update(network_parent_changes=1)),
                ("run/samples.jsonl", lambda rows: [x.update(network_parent_identity="gluetun:2") for x in rows[700:]]),
                ("run/samples.jsonl", lambda rows: rows[700].update(network_parent_running=False)),
                ("run/samples.jsonl", lambda rows: rows[700].pop("network_parent_identity")),
                ("run/run.json", lambda d: d.update(network={"gluetun_network_parent": False}))):
            with self.subTest(name=name):
                report = self.changed(name, change)
                self.assertEqual((report["verdict"], report["invalid"]), ("NO VERDICT", ["vpn_container_changed"]))

    def test_a_record_of_another_run_gives_no_verdict(self):
        for name, change in (
                ("run/result.json", lambda d: d.update(ended="2020-01-01T00:00:00Z")),
                ("run/result.json", lambda d: d.update(samples=5)),
                ("run/result.json", lambda d: d.update(process_identity="other")),
                ("run/run.json", lambda d: d.update(process_identity="other")),
                ("end.json", lambda d: d.update(stopped_utc="2026-11-04T07:00:00Z")),  # before the last reading
                ("run/run.json", lambda d: d.update(started="2026-11-01T06:00:00Z")),
                ("qual.json", lambda d: d.update(written_utc="2026-11-03T03:00:00Z")),
                ("qual.json", lambda d: d.update(entry_id="G-cr-qual-2")),
                ("watch.json", lambda d: d.update(entry_id="G-cr-qual-2")),
                ("watch.json", lambda d: d.update(watched_from="2026-11-03T09:00:00Z")),
                ("watch.json", lambda d: d.update(watched_to="2026-11-03T20:00:00Z")),
                ("end.json", lambda d: d.update(entry_id="G-cr-qual-2")),
                ("end.json", lambda d: d.update(stopped_utc="2026-11-03T20:00:00Z")),
                ("end.json", lambda d: d.update(stopped_utc="2026-11-04T07:30:00Z")),  # long after the collector's end
                ("end.json", lambda d: d.update(process_identity="c:2026-11-04T07:04:00Z")),  # started again since
                ("end.json", lambda d: d["leak_logs"].update({"leak2.log": "0" * 64})),
                ("end.json", lambda d: d["leak_logs"].pop("leak1.log")),
                ("end.json", lambda d: d["leak_logs"].update({"leak2-retest.log": "0" * 64}))):
            with self.subTest(name=name):
                report = self.changed(name, change)
                self.assertEqual((report["verdict"], report["invalid"]), ("NO VERDICT", ["records_dont_match"]))

    def test_the_collectors_own_limits_and_unknown_settings_are_checked(self):
        for change in (lambda d: d["settings"].update(intensity="aggressive"), lambda d: d["settings"].pop("intensity"),
                       lambda d: d["config"].update(unknown_switch_env=["LODESTAR_DHT_NEW"])):
            report = self.changed("run/run.json", change)
            self.assertEqual((report["verdict"], report["invalid"]), ("NO VERDICT", ["settings_not_confirmed"]))

    def test_readings_that_received_nothing_are_a_silent_vpn(self):
        def freeze(rows):
            for x in rows[700:702]:
                x["net"]["rx_bytes"] = rows[699]["net"]["rx_bytes"]
        self.assertEqual(self.changed("run/samples.jsonl", freeze)["invalid"], ["vpn_silent"])

    def test_only_a_handful_of_torrents_may_beat_the_first_reading(self):
        for torrents, want in ((1000, "PASS"), (1001, "NO VERDICT")):
            report = self.changed("run/samples.jsonl", lambda rows, n=torrents: rows[0]["values"].update(torrents=n))
            self.assertEqual(report["verdict"], want)

    def test_an_outage_note_is_read_with_its_time(self):
        rows = verdict.analyze_cr.load_rows(self.clean / "run", "comb")
        for ago, category, want in ((300, "link_outage", True), (900, "link_outage", False), (300, "import", False)):
            note = {"category": category, "elapsed_seconds": 5.0, "same_boot": True,
                    "time": (rows[-1]["utc"] - timedelta(seconds=ago)).isoformat()}
            (self.tmp / "activity.jsonl").write_text(json.dumps(note))
            self.assertEqual(verdict.outage_noted(self.tmp, rows), want)
            (self.tmp / "activity.jsonl").write_text(json.dumps({**note, "same_boot": False}))  # after a restart
            self.assertEqual(verdict.outage_noted(self.tmp, rows), category in verdict.OUTAGES)

    def test_a_malformed_end_record_is_unusable(self):
        for change in ({"schema": 2}, {"exit_code": "0"}, {"exit_code": True}, {"oom_killed": None}, {"leak_logs": []},
                       {"leak_logs": {"other.log": "0"}}, {"stopped_utc": "now"},
                       {"process_identity": None}):
            with self.subTest(change=change):
                self.assertIn("end_record_unusable", self.changed("end.json", lambda d, c=change: d.update(c))["invalid"])

    def test_failed_health_checks_are_noted_with_their_share(self):
        report = self.changed("run/samples.jsonl", lambda rows: [x.update(health=503) for x in rows[700:702]])
        self.assertEqual((report["verdict"], report["notes"][0], report["health_checks"]["failed"]),
                         ("PASS", "health_checks_failed", 2))
        self.assertIn(f"Health checks failed: 2 of {report['health_checks']['readings']} (0.1", verdict.markdown(report))

    def test_missing_network_counts_are_noted(self):
        report = self.changed("run/samples.jsonl", lambda rows: [x.pop("net") for x in rows])
        self.assertEqual((report["verdict"], "network_counts_missing" in report["notes"]), ("PASS", True))

    def test_memory_that_reads_zero_is_seen(self):
        report = self.changed("run/samples.jsonl", lambda rows: [x.update(private_bytes=0) for x in rows])
        self.assertEqual((report["verdict"], report["lines"]["memory_slope"]["status"]), ("NO VERDICT", "not_measured"))

    def test_a_missing_result_is_a_lost_collector(self):
        root = self.run_of(host=False)
        (root / "run/result.json").unlink()
        self.assertIn("collector_lost", verdict.judge_folder(root)["invalid"])

    def test_every_field_the_collector_writes_is_accounted_for(self):
        """The table in the decisions file names each one, so a new field has to be thought about."""
        source = Path(verdict.analyze_cr.collect.__file__).read_text()
        fields = set(re.findall(r'\b(?:row|run|result|extra)\["([a-z0-9_]+)"\]', source))
        for block in (r"\n        run = \{(.*?)\n        \}", r"\n                row = \{(.*?)\}\n", r"\n        result = \{(.*?)\n        \}"):
            fields |= set(re.findall(r'"([a-z0-9_]+)":', re.search(block, source, re.S)[1]))
        fields |= set(re.findall(r'\b(?:identity|config|settings|info)\["([a-z0-9_]+)"\]', source))  # nested ones
        for block in (r"\n        settings = \{(.*?)\n        \}\n", r"\n    out = \{\"switches\"(.*?)\}\n"):
            fields |= set(re.findall(r'"([a-z0-9_]+)":', re.search(block, source, re.S)[1]))
        fields |= set(re.findall(r"([a-z_]+)=", re.search(r"settings\.update\((.*?)\)\n", source, re.S)[1]))
        self.assertGreater(len(fields), 80)
        table = (HERE.parents[2] / "docs/decisions/2026-12-22-X-cr-qual-sheet.md").read_text()
        self.assertEqual({f for f in fields if f"`{f}`" not in table and f".{f}`" not in table}, set())


class ExitTests(RunBase):
    def test_a_changed_exit_gives_no_verdict(self):
        sim = Sim()
        sim.egress = lambda k: {"read": "ok", "hash": OTHER if k == 13 else EXIT}
        self.assertEqual(self.judged(sim)["invalid"], ["exit_changed"])

    def test_the_machines_own_exit_is_a_security_finding(self):
        sim = Sim()
        sim.egress = lambda k: {"read": "ok", "hash": UPLINK}
        report = self.judged(sim)
        self.assertEqual((report["verdict"], report["security_findings"]), ("NO VERDICT", ["exit_is_the_uplink"]))
        self.assertEqual(report["headline"], "NO VERDICT, traffic left by the machine's own connection")

    def with_own(self, own, egress=lambda k: {"read": "ok", "hash": EXIT}):
        """A run whose collector recorded the machine's own address at each check, `own(k)`."""
        sim = Sim()
        sim.egress = egress

        def add(row, lines):
            for k in row.get("boundary") or []:
                row["uplink"] = {"read": "ok", "hash": own(k)} if own(k) else {"read": "failed"}
                row["public_ip"] = "failed" if own(k) is None else "unchanged" if own(k) == UPLINK else "changed"
        sim.edits.append((lambda e, i: True, add))
        return self.judged(sim)

    def test_a_change_of_the_machines_own_address_is_recorded_and_voids_nothing(self):
        self.assertEqual(self.with_own(lambda k: UPLINK if k < 13 else OTHER)["verdict"], "PASS")

    def test_with_the_address_at_each_check_the_conditions_still_hold(self):
        moved = lambda k: UPLINK if k < 13 else OTHER
        report = self.with_own(moved, lambda k: {"read": "ok", "hash": EXIT if k < 13 else OTHER})  # out by the new address
        self.assertEqual((report["verdict"], report["security_findings"]), ("NO VERDICT", ["exit_is_the_uplink"]))
        report = self.with_own(moved, lambda k: {"read": "ok", "hash": EXIT if k < 13 else "4" * 64})
        self.assertIn("exit_changed", report["invalid"])
        self.assertIn("exit_not_checked", self.with_own(lambda k: None if k == 5 else UPLINK)["invalid"])

    def test_an_exit_equal_to_any_address_the_machine_has_had_is_the_finding(self):
        """The launch's, one it had before and one it got later: with two connections, each could be a leak."""
        out = lambda h: lambda k: {"read": "ok", "hash": h}
        for own, exit_ in ((lambda k: OTHER, UPLINK), (lambda k: OTHER if k < 3 else "4" * 64, OTHER),
                           (lambda k: UPLINK if k < 20 else OTHER, OTHER)):
            report = self.with_own(own, out(exit_))
            self.assertEqual((report["verdict"], report["security_findings"]), ("NO VERDICT", ["exit_is_the_uplink"]))

    def test_a_look_without_the_uplink_field_gives_no_verdict_and_hides_nothing(self):
        """The review's case: the machine's address moved before bring-up and the exit is the new one."""
        for own, exit_, findings in ((UPLINK, EXIT, []), (OTHER, OTHER, ["exit_is_the_uplink"])):
            sim = Sim()
            sim.no_uplink, sim.egress = (5,), lambda k, exit_=exit_: {"read": "ok", "hash": exit_}
            sim.edits.append((lambda e, i: True, lambda row, lines, own=own: row.update(uplink={"read": "ok", "hash": own})
                              if row.get("boundary") not in (None, [5]) else None))
            report = self.judged(sim)
            self.assertEqual((report["verdict"], report["security_findings"]), ("NO VERDICT", findings))
            self.assertIn("exit_not_checked", report["invalid"])
        row = {"boundary": [0], "egress": {"read": "ok", "hash": EXIT}, "uplink": {"read": "ok", "hash": UPLINK}}
        t0 = datetime(2026, 11, 3, tzinfo=timezone.utc)
        for bad in ({}, {"uplink": None}):  # beside a look that isn't an hour's
            rows = [{"utc": t0 - timedelta(hours=1), "row": {"egress": row["egress"], **bad}}, {"utc": t0, "row": row}]
            self.assertEqual(verdict.exit_problems(rows, UPLINK), ["exit_not_checked"])
        rows[0]["row"]["uplink"] = {"read": "failed"}  # a recorded failure costs only its own look
        self.assertEqual(verdict.exit_problems(rows, UPLINK), [])

    def test_an_exit_read_without_the_machines_address_is_never_set_aside(self):
        """The review's case: at bring-up the exit reads, the machine's own address doesn't."""
        for exit_, own, want in ((UPLINK, UPLINK, {"exit_changed", "exit_is_the_uplink"}), ("4" * 64, UPLINK, {"exit_changed"}),
                                 (UPLINK, OTHER, {"exit_changed", "exit_is_the_uplink"}),  # the launch's address
                                 (OTHER, OTHER, {"exit_changed", "exit_is_the_uplink"}), (EXIT, UPLINK, set())):
            sim = Sim()
            sim.edits.append((lambda e, i: True, lambda row, lines, own=own: row.update(
                uplink={"read": "ok", "hash": own}) if row.get("boundary") else None))
            sim.edits.append((lambda e, i: i == 0, lambda row, lines, exit_=exit_: row.update(
                egress={"read": "ok", "hash": exit_}, uplink={"read": "failed"})))
            report = self.judged(sim)
            with self.subTest(exit=exit_[:4], own=own[:4]):
                self.assertEqual({p for p in ("exit_changed", "exit_is_the_uplink", "exit_not_checked")
                                  if p in report["invalid"] + report["security_findings"]}, want)
                self.assertEqual(report["verdict"], "NO VERDICT" if want else "PASS")

    def test_a_leak_at_an_hour_whose_own_address_didnt_read_is_named(self):
        report = self.with_own(lambda k: None if k == 5 else UPLINK, lambda k: {"read": "ok", "hash": UPLINK if k == 5 else EXIT})
        self.assertEqual(report["security_findings"], ["exit_is_the_uplink"])
        self.assertLessEqual({"exit_changed", "exit_not_checked"}, set(report["invalid"]))

    def test_a_run_without_the_start_address_still_names_a_changed_exit(self):
        t0 = datetime(2026, 11, 3, tzinfo=timezone.utc)
        rows = [{"utc": t0 + timedelta(hours=k), "row": {"boundary": [k], "egress": {"read": "ok", "hash": h}}}
                for k, h in enumerate((EXIT, OTHER))]
        self.assertEqual(verdict.exit_problems(rows, None), ["exit_changed", "exit_not_checked"])

    def test_an_address_read_without_an_exit_beside_it_counts_too(self):
        """A scrape after bring-up can read the machine's address alone. It's no missed check either."""
        for own, want in ((EXIT, ("NO VERDICT", ["exit_is_the_uplink"])), (UPLINK, ("PASS", []))):
            sim = Sim()
            sim.edits.append((lambda e, i: i == 1, lambda row, lines, own=own: row.update(uplink={"read": "ok", "hash": own})))
            report = self.judged(sim)
            self.assertEqual((report["verdict"], report["security_findings"]), want)

    def test_an_address_read_at_a_retry_counts_too(self):
        t0 = datetime(2026, 11, 3, tzinfo=timezone.utc)
        retry = {"read": "ok", "hash": EXIT, "utc": "2026-11-03T00:00:20Z", "uplink": {"read": "ok", "hash": EXIT}}
        rows = [{"utc": t0, "row": {"boundary": [0], "egress": {"read": "failed"}, "uplink": {"read": "ok", "hash": UPLINK},
                                    "egress_retries": [retry]}}]
        self.assertEqual(verdict.exit_problems(rows, UPLINK), ["exit_is_the_uplink"])
        retry["uplink"] = {"read": "ok", "hash": UPLINK}
        self.assertEqual(verdict.exit_problems(rows, UPLINK), [])

    def test_a_change_without_the_record_beside_it_gives_no_verdict(self):
        sim = Sim()
        sim.ip, sim.no_uplink = {13: "changed"}, range(25)
        report = self.judged(sim)
        self.assertEqual((report["verdict"], report["invalid"]), ("NO VERDICT", ["exit_not_checked", "segment_invalid"]))
        self.assertIn("public_ip_unchanged", report["failed_checks"])

    def test_an_hour_without_a_reading_gives_no_verdict_and_a_retry_counts(self):
        sim = Sim()
        sim.egress = lambda k: {"read": "failed"} if k == 5 else {"read": "ok", "hash": EXIT}
        self.assertEqual(self.judged(sim)["invalid"], ["exit_not_checked"])
        t = datetime(2026, 1, 1, tzinfo=timezone.utc)
        row = lambda s, **kw: {"utc": t + timedelta(seconds=s), "row": {**kw, **own}}
        good, bad = {"read": "ok", "hash": EXIT}, {"read": "failed"}
        own = {"uplink": {"read": "ok", "hash": UPLINK}}
        self.assertEqual(verdict.exit_problems([row(0, boundary=[0], egress=bad), row(60, egress=good)], UPLINK), [])
        self.assertEqual(verdict.exit_problems([row(0, boundary=[0], egress=bad), row(90, egress=good)], UPLINK), [])
        self.assertEqual(verdict.exit_problems([row(0, boundary=[0], egress=bad), row(91, egress=good)], UPLINK),
                         ["exit_not_checked"])
        self.assertEqual(verdict.exit_problems([row(0, egress=good), row(60, boundary=[0], egress=bad)], UPLINK),
                         ["exit_not_checked"])  # a reading before the hour doesn't cover it
        self.assertEqual(verdict.exit_problems([row(0, boundary=[0], egress=good)], None), ["exit_not_checked"])
        retries = [dict(good, utc="2026-01-01T00:00:40Z", **own)]
        self.assertEqual(verdict.exit_problems([row(0, boundary=[24], egress=bad, egress_retries=retries)], UPLINK), [])


class RuleBase(unittest.TestCase):
    """One clean run's evidence, loaded once; each test changes a copy."""

    @classmethod
    def setUpClass(cls):
        with tempfile.TemporaryDirectory() as temp:
            cls.clean = verdict.load(write_run(Path(temp) / "run"))

    def setUp(self):
        self.ev = copy.deepcopy(self.clean)

    def hours(self, values):
        num = self.ev["segment"]["numerator"]
        num["hourly"] = [{"net_per_min": v} for v in values]
        num["window"]["mean_net_per_min"] = sum(values) / len(values)

    def mean(self, value):
        self.ev["segment"]["numerator"]["window"]["mean_net_per_min"] = value

    def slope(self, low, high):
        self.ev["segment"]["memory"].update(ci95_mib_per_hour=[low, high], slope_mib_per_hour=(low + high) / 2)

    def watch(self, **kw):
        self.ev["watch"] = verdict.check_watch({**WATCH, **kw})

    def exits(self, code, oom=False):
        self.ev["end"] = {**self.ev["end"], "exit_code": code, "oom_killed": oom}

    def judge(self, diagnosed=None):
        report = verdict.judge(self.ev, diagnosed)
        self.assertEqual(verdict.problems(report), [])
        verdict.markdown(report)
        return report


class OrderOfJudgementTests(RuleBase):
    def test_the_order_of_judgement(self):
        met, missed, unmeasured = ({"x": {"status": s}} for s in ("met", "missed", "not_measured"))
        both = {**missed, "y": {"status": "not_measured"}}
        for failed, invalid, lines, want in (
                ("lodestar_exited", {"vpn_silent"}, both, ("FAIL", 1)),
                (None, {"vpn_silent"}, both, ("NO VERDICT", 2)),
                (None, set(), both, ("FAIL", 3)),
                (None, set(), unmeasured, ("NO VERDICT", 4)),
                (None, set(), None, ("NO VERDICT", 4)),
                (None, set(), met, ("PASS", 5)),
                (None, set(), {"x": {"status": "not_exercised"}, "y": {"status": "met"}}, ("PASS", 5))):
            with self.subTest(want=want):
                self.assertEqual(verdict.decide(failed, invalid, lines), want)

    def test_a_run_both_invalid_and_over_a_line_has_no_verdict_and_no_judged_figure(self):
        self.mean(50.0)
        self.slope(3.0, 4.0)
        self.watch(stop="gluetun_restarted", vpn_ok=False)
        report = self.judge()
        self.assertEqual((report["verdict"], report["judged_at_step"], report["lines_judged"]), ("NO VERDICT", 2, False))
        self.assertEqual(report["next"], "new_entry")
        self.assertEqual({l["status"] for l in report["lines"].values()}, {"not_judged"})
        table = [l for l in verdict.markdown(report).splitlines() if l.startswith("| ")][1:]
        self.assertEqual(len(table), 5)
        self.assertTrue(all(l.endswith("| not judged |") for l in table), table)

    def test_a_run_both_invalid_and_passing_has_no_verdict(self):
        self.watch(stop="disk_low", host_ok=False)
        self.assertEqual(self.judge()["verdict"], "NO VERDICT")

    def test_a_missed_line_outranks_one_that_was_not_measured(self):
        self.mean(99.0)
        self.ev["segment"]["memory"]["refused"] = "anon_missing"
        self.assertEqual((self.judge()["verdict"], self.judge()["judged_at_step"]), ("FAIL", 3))
        self.mean(100.0)
        self.assertEqual((self.judge()["verdict"], self.judge()["judged_at_step"]), ("NO VERDICT", 4))


class LineTests(RuleBase):
    def status(self, name):
        return self.judge()["lines"][name]["status"]

    def test_the_lines_are_the_owners(self):
        self.assertEqual((verdict.MEAN_MIN, verdict.HOUR_MIN, verdict.SLOPE_MAX), (100.0, 70.0, 2.0))
        self.assertEqual((analyze_cr.BACKLOG_SHARE, analyze_cr.BACKLOG_SECONDS), (0.5, 120))
        self.assertEqual((analyze_cr.CLEAR_SHARE, analyze_cr.CLEAR_SECONDS), (0.95, 600))
        self.assertEqual((verdict.PAUSE_MAX_SECONDS, verdict.PAUSES_PER_HOUR, verdict.MIN_SAMPLES), (30, 3, 100))

    def test_a_mean_of_exactly_100_passes_and_99_96_fails(self):
        self.mean(100.0)
        self.assertEqual(self.judge()["verdict"], "PASS")
        self.mean(99.96)
        report = self.judge()
        self.assertEqual((report["verdict"], report["lines"]["mean"]["value"]), ("FAIL", 99.96))

    def test_a_near_miss_is_never_shown_as_the_limit(self):
        self.mean(99.99999)
        self.slope(1.0, 2.000001)
        text = verdict.markdown(self.judge())
        self.assertIn("| 99.99 | at least 100 | missed |", text)
        self.assertIn("| 2.01 | at most 2 | missed (straddles) |", text)

    def test_an_hour_at_exactly_70_passes_and_69_99_fails(self):
        self.hours([120.0] * 23 + [70.0])
        self.assertEqual(self.judge()["verdict"], "PASS")
        self.hours([120.0] * 23 + [69.99])
        report = self.judge()
        self.assertEqual((report["verdict"], report["lines"]["worst_hour"]["hours_under"]), ("FAIL", 1))
        self.assertEqual(report["lines"]["mean"]["status"], "met")  # no hour is excused by the rest

    def test_the_report_gives_each_latency_line_its_own_limit(self):
        text = verdict.markdown(self.judge())
        self.assertRegex(text, r"p50 discovery to searchable, in a backlog \| [^|]* \| at most 120 s \|")
        self.assertRegex(text, r"p95 discovery to searchable, without a backlog \| [^|]* \| at most 600 s \|")

    def test_a_memory_reading_of_zero_is_no_measurement(self):
        self.ev["zero_memory"] = True
        self.assertEqual((self.status("memory_slope"), self.judge()["verdict"]), ("not_measured", "NO VERDICT"))

    def test_a_missing_hour_is_not_measured(self):
        self.ev["segment"]["numerator"]["hourly"].pop()
        self.assertEqual(self.status("worst_hour"), "not_measured")

    def test_a_slope_whose_upper_bound_is_exactly_2_passes(self):
        self.slope(1.0, 2.0)
        self.assertEqual(self.judge()["verdict"], "PASS")

    def test_a_slope_that_straddles_2_fails_with_its_own_label(self):
        for low, high, label in ((1.5, 2.4, "straddles"), (2.0, 2.4, "straddles"), (2.1, 2.7, "clearly_over")):
            with self.subTest(low=low):
                self.slope(low, high)
                report = self.judge()
                self.assertEqual((report["verdict"], report["lines"]["memory_slope"]["label"], report["next"]),
                                 ("FAIL", label, "runner_memory"))

    def test_the_fits_own_verdict_and_this_one_agree(self):
        """The line is read from the interval; the analyzer reads the same fit as meets_bar."""
        for per_hour in (0, 1 << 20, 2 << 20, 3 << 20):
            points = [(t, (300 << 20) + t / 3600 * per_hour) for t in range(0, 86401, 60)]
            fit = analyze_cr0.measured_window_fit(points, 0.0)
            self.assertEqual(verdict.memory_line(fit)["status"] == "met", fit["meets_bar"])

    def test_a_refused_or_incomplete_fit_is_not_measured(self):
        for change in ({"refused": "too_few_samples"}, {"window_complete": False}, {"ci95_mib_per_hour": None}):
            with self.subTest(change=change):
                self.ev = copy.deepcopy(self.clean)
                self.ev["segment"]["memory"].update(change)
                self.assertEqual(self.judge()["verdict"], "NO VERDICT")

    def latency(self, **kw):
        self.ev["segment"]["latency_regimes"] = regimes.judge(**kw)

    def test_the_latency_lines_hold_at_exactly_their_share(self):
        self.latency(clear=[600] * 95 + [1800] * 5, backlog=[120] * 50 + [300] * 50)
        self.assertEqual(self.judge()["verdict"], "PASS")
        self.latency(clear=[600] * 94 + [1800] * 6, backlog=[120] * 50 + [300] * 50)
        self.assertEqual((self.status("p95_clear"), self.status("p50_backlog")), ("missed", "met"))
        self.latency(clear=[600] * 95 + [1800] * 5, backlog=[120] * 49 + [300] * 51)
        self.assertEqual((self.status("p95_clear"), self.status("p50_backlog")), ("met", "missed"))

    def test_under_100_samples_a_latency_line_is_not_exercised_and_the_first_line_says_so(self):
        self.latency(clear=[900] * 99, backlog=[30] * 100)
        report = self.judge()
        self.assertEqual((report["verdict"], report["headline"]), ("PASS", "PASS, p95 line not exercised"))
        self.assertEqual(verdict.markdown(report).splitlines()[0], "PASS, p95 line not exercised")
        self.latency(backlog=[30] * 100)
        self.assertEqual(self.judge()["headline"], "PASS, p95 line not exercised")
        self.latency(clear=[30] * 100, backlog=[900] * 99)
        self.assertEqual(self.judge()["headline"], "PASS, p50 line not exercised")

    def test_host_samples_under_98_percent_are_noted(self):
        for coverage, notes in ((0.98, []), (0.9799, ["host_samples_incomplete"])):
            self.ev["host"]["coverage"] = coverage
            self.assertEqual((self.judge()["verdict"], self.judge()["notes"]), ("PASS", notes))

    def test_at_100_samples_a_latency_line_is_judged(self):
        self.latency(clear=[900] * 100, backlog=[30] * 100)
        self.assertEqual((self.judge()["verdict"], self.judge()["headline"]), ("FAIL", "FAIL"))
        self.latency(clear=[30] * 98 + [900], clear_dropped=1, backlog=[30] * 100)  # dropped samples count
        self.assertEqual(self.status("p95_clear"), "met")
        self.assertIn("100 samples, 1 of them dropped", verdict.markdown(self.judge()))

    def test_both_latency_lines_under_100_samples_give_no_verdict(self):
        for kw in ({"clear": [30] * 99, "backlog": [30] * 99}, {}):
            self.latency(**kw)
            report = self.judge()
            self.assertEqual((report["verdict"], report["judged_at_step"]), ("NO VERDICT", 4))

    def test_latency_coverage_under_98_percent_gives_no_verdict(self):
        self.latency(clear=[30] * 970, clear_dropped=30, backlog=[30] * 100)
        self.assertEqual((self.status("p95_clear"), self.judge()["verdict"]), ("not_measured", "NO VERDICT"))

    def test_a_collection_without_the_split_gives_no_verdict(self):
        self.latency(clear=[30] * 200, regimes=False)
        self.assertEqual((self.status("p95_clear"), self.judge()["verdict"]), ("not_measured", "NO VERDICT"))

    def test_a_latency_over_every_bucket_is_shown_as_such(self):
        self.latency(clear=[9000] * 200, backlog=[30] * 200)
        report = self.judge()
        self.assertEqual(report["verdict"], "FAIL")
        self.assertIn("over 7200 s, 200 samples", verdict.markdown(report))


class LodestarFailureTests(RuleBase):
    def end(self, reason, **result):
        self.ev["result"].update(reason=reason, **{"shutdown": {}, **result})
        code = self.ev["result"]["shutdown"].get("exit_code")
        self.exits(code)
        self.ev["segment"].pop("numerator", None)

    def test_a_crash_with_a_healthy_vpn_and_host_is_a_fail(self):
        self.end("process_exited_101", shutdown={"exit_code": 101})
        self.watch(stop="lodestar_exited")
        report = self.judge()
        self.assertEqual((report["verdict"], report["judged_at_step"], report["next"]), ("FAIL", 1, "fix_then_qualify"))
        self.assertEqual(report["lodestar_failure"], {"what": "lodestar_exited", "cause": "lodestar", "diagnosed": None})

    def test_every_failure_of_its_own_is_a_fail(self):
        for reason in verdict.COLLECTOR_FAILURES:
            with self.subTest(reason=reason):
                self.ev = copy.deepcopy(self.clean)
                self.end(reason)
                want = ("NO VERDICT", 2) if reason in verdict.UNCLEAR_REASONS else ("FAIL", 1)
                self.assertEqual((self.judge()["verdict"], self.judge()["judged_at_step"]), want)

    def test_a_result_the_collector_couldnt_finish_writing_gives_no_verdict(self):
        self.ev["result"].update(finalization_complete=False, publication_failures=["status"])
        self.assertEqual(self.judge()["invalid"], ["evidence_unreadable"])

    def test_a_whole_window_that_ended_badly_gives_no_verdict(self):
        self.ev["result"]["reason"] = "collector_error"
        self.assertEqual((self.judge()["verdict"], self.judge()["invalid"]), ("NO VERDICT", ["window_incomplete"]))

    def test_a_crash_or_hang_is_a_fail_when_the_watch_saw_only_a_symptom(self):
        for stop in set(verdict.SYMPTOM_STOPS) - verdict.DELIBERATE_STOPS:
            for reason in ("process_exited_101", "three_consecutive_health_failures"):
                with self.subTest(stop=stop, reason=reason):
                    self.end(reason, shutdown={"exit_code": 101})
                    self.watch(stop=stop)
                    self.assertEqual((self.judge()["verdict"], self.judge()["judged_at_step"]), ("FAIL", 1))
        for stop in verdict.DELIBERATE_STOPS:  # taking the stack down can look like a hang, not like a crash
            self.watch(stop=stop)
            self.end("three_consecutive_health_failures")
            self.assertEqual(self.judge()["lodestar_failure"]["cause"], "unclear")
            self.end("process_exited_101", shutdown={"exit_code": 101})
            self.assertEqual(self.judge()["verdict"], "FAIL")
        self.end("operator_stop")  # with no failure of its own, a symptom only voids the run
        self.assertEqual((self.judge()["verdict"], self.judge()["lodestar_failure"]), ("NO VERDICT", None))

    def test_a_failure_of_another_build_or_other_settings_is_not_the_candidates(self):
        def crash():
            self.ev = copy.deepcopy(self.clean)
            self.end("process_exited_101", shutdown={"exit_code": 101})
        for change in (lambda: self.ev["run"].update(sha256="0" * 64), lambda: self.ev["run"].update(sha256_kind="other"),
                       lambda: self.ev["run"].update(commit="0" * 40), lambda: self.ev["segment"].update(rehearsal=True),
                       lambda: self.ev.update(qual=None),
                       lambda: self.ev["segment"]["checks"].append(
                           {"rule": "5.5", "check": "declared_switches", "ok": False, "effect": "void"})):
            crash()
            self.assertEqual(self.judge()["verdict"], "FAIL")
            change()
            self.assertEqual((self.judge()["verdict"], self.judge()["next"]), ("NO VERDICT", "new_entry"))

    def test_vpn_trouble_in_the_evidence_outranks_the_watchs_word(self):
        self.end("three_consecutive_health_failures")
        self.watch(stop="lodestar_hung", pauses=[{"utc": "2026-11-03T12:00:00Z", "seconds": 45}])
        self.assertEqual((self.judge()["verdict"], self.judge()["lodestar_failure"]["cause"]), ("NO VERDICT", "outside"))
        self.watch(stop="lodestar_hung")
        for problem in ("exit_changed", "exit_is_the_uplink"):
            self.ev["exit"] = [problem]
            self.assertEqual(self.judge()["lodestar_failure"]["cause"], "outside")
        self.ev["exit"] = []
        self.assertEqual(self.judge()["lodestar_failure"]["cause"], "lodestar")
        for field, value in (("received_nothing", True), ("vpn_container", False)):
            with self.subTest(field=field), mock.patch.dict(self.ev, {field: value}):
                self.assertEqual((self.judge()["verdict"], self.judge()["lodestar_failure"]["cause"]), ("NO VERDICT", "outside"))

    def test_a_container_someone_restarted_or_removed_is_unclear(self):
        for reason, what in (("process_exited_identity_changed", "lodestar_restarted"),
                             ("process_exited_container_removed", "lodestar_exited")):
            self.end(reason, shutdown={"exit_code": None})
            self.watch(stop=what)
            self.assertEqual(self.judge()["lodestar_failure"], {"what": what, "cause": "unclear", "diagnosed": None})

    def whole(self, code, oom=False, **watch):
        self.ev = copy.deepcopy(self.clean)
        self.ev["result"]["shutdown"] = {}  # in a round run the collector leaves it running, and end.json has the code
        self.exits(code, oom)
        self.watch(**watch)
        return self.judge()

    def test_the_exit_code_is_read_whatever_the_reason(self):
        report = self.whole(101)
        self.assertEqual((report["verdict"], report["judged_at_step"], report["exit_code"]), ("FAIL", 1, 101))
        self.end("operator_stop", shutdown={"stop_mode": "already_exited_101", "exit_code": 101})
        self.watch(stop="scrape_failed")
        self.assertEqual(self.judge()["verdict"], "FAIL")

    def test_a_network_taken_away_is_never_lodestars_own_end(self):
        """gluetun stopped or was replaced: Lodestar then leaves with 75, before the next reading."""
        source = (HERE.parents[2] / "crates/lodestar/src/net_watch.rs").read_text()
        self.assertRegex(source, rf"EXIT_CODE: u8 = {verdict.NETWORK_TAKEN};")
        self.end("process_exited_75", shutdown={"exit_code": 75})
        self.watch(stop="lodestar_exited")
        self.assertEqual((self.judge()["verdict"], self.judge()["lodestar_failure"]["cause"]), ("NO VERDICT", "outside"))
        self.assertIn("the network Lodestar shares was taken away (cause: outside)", verdict.markdown(self.judge()))
        self.assertEqual(self.whole(75)["verdict"], "NO VERDICT")

    def test_an_outage_noted_near_the_end_leaves_the_cause_open(self):
        self.end("process_exited_101", shutdown={"exit_code": 101})
        self.ev["outage_noted"] = True
        self.assertEqual((self.judge()["verdict"], self.judge()["lodestar_failure"]["cause"]), ("NO VERDICT", "unclear"))

    def test_a_hang_told_beside_a_whole_window_is_unclear_whatever_the_code(self):
        for code in (0, 137, 143):
            for watch in ({"stop": "lodestar_hung"}, {"stop": "stopped_by_hand", "hung_before_stop": True}):
                self.assertEqual(self.whole(code, **watch)["lodestar_failure"]["cause"], "unclear")

    def test_killed_after_a_whole_window_keeps_its_verdict_and_goes_to_the_runner(self):
        report = self.whole(137)
        self.assertEqual((report["headline"], report["next"]), ("PASS, didn't stop in time, was killed", "runner_confirms"))
        self.mean(90.0)
        self.assertEqual(self.judge()["headline"], "FAIL, didn't stop in time, was killed")
        report = self.whole(143)
        self.assertEqual((report["headline"], report["notes"]), ("PASS", ["ended_by_the_signal"]))
        self.ev["last_anon"] = 300 << 20
        self.assertEqual(self.whole(137, oom=True)["lodestar_failure"]["cause"], "unclear")

    def test_an_unknown_or_contradicted_exit_code_after_a_whole_window_gives_no_verdict(self):
        self.assertEqual(self.whole(None)["invalid"], ["exit_code_unknown"])
        self.ev["result"]["shutdown"] = {"exit_code": 0}
        self.exits(101)
        self.assertEqual(self.judge()["invalid"], ["exit_code_unknown"])

    def test_the_watchs_word_alone_is_no_clear_cause(self):
        for code in (0, 137, 143, None):
            self.end("operator_stop", shutdown={"exit_code": code})
            for stop in ("lodestar_exited", "lodestar_restarted"):
                self.watch(stop=stop)
                self.assertEqual((self.judge()["verdict"], self.judge()["lodestar_failure"]["cause"]), ("NO VERDICT", "unclear"))
        self.end("operator_stop", shutdown={"exit_code": 1})
        self.watch(stop="lodestar_exited")
        self.assertEqual(self.judge()["verdict"], "FAIL")
        for word in verdict.LODESTAR_STOPS:  # a whole window and a clean end say otherwise
            self.assertEqual(self.whole(0, stop=word)["lodestar_failure"]["cause"], "unclear")

    def test_a_crash_before_the_settings_were_seen_isnt_the_candidates(self):
        for name in sorted(verdict.SETTINGS_SHOWN):
            self.end("process_exited_101", shutdown={"exit_code": 101})
            self.ev["segment"] = copy.deepcopy(self.clean["segment"])
            self.assertEqual(self.judge()["verdict"], "FAIL")
            self.ev["segment"]["checks"] = [c for c in self.ev["segment"]["checks"] if c["check"] != name]
            report = self.judge()
            self.assertEqual((report["verdict"], "settings_not_confirmed" in report["invalid"]), ("NO VERDICT", True))
            self.assertEqual(report["lodestar_failure"]["what"], "lodestar_exited")
        self.ev["segment"] = None
        self.assertEqual(self.judge()["verdict"], "NO VERDICT")

    def test_a_crash_and_a_leak_is_a_fail_with_the_leak_on_the_first_line(self):
        self.end("process_exited_101", shutdown={"exit_code": 101})
        self.ev["leak2"] = LEAKED
        report = self.judge()
        self.assertEqual((report["headline"], report["security_findings"]),
                         ("FAIL, the second leak test found a leak", ["leak_check_failed_second"]))

    def test_a_hang_only_the_watch_saw_is_a_fail(self):
        self.end("operator_stop")
        self.watch(stop="lodestar_hung")
        self.assertEqual(self.judge()["verdict"], "FAIL")

    def test_a_crash_the_vpn_or_the_host_caused_gives_no_verdict(self):
        self.end("process_exited_1", shutdown={"exit_code": 1})
        for kw in ({"vpn_ok": False}, {"host_ok": False}, {"vpn_ok": None, "host_ok": False}):
            with self.subTest(**kw):
                self.watch(stop="lodestar_exited", **kw)
                self.assertIn("cause_outside", self.judge()["invalid"])
                self.assertEqual(self.judge()["verdict"], "NO VERDICT")
        self.watch(stop="gluetun_restarted", vpn_ok=False)  # the VPN went first
        self.assertEqual((self.judge()["verdict"], self.judge()["lodestar_failure"]),
                         ("NO VERDICT", {"what": "lodestar_exited", "cause": "outside", "diagnosed": None}))
        for reason, code in (("process_exited_0", 0), ("operator_stop", 0)):  # qual.sh stopped it for the VPN: no failure at all
            self.end(reason, shutdown={"exit_code": code})
            self.assertIsNone(self.judge()["lodestar_failure"])
        self.end("three_consecutive_health_failures")  # a hang beside a VPN stop is still named
        self.assertEqual(self.judge()["lodestar_failure"]["what"], "lodestar_hung")

    def test_an_unclear_cause_gives_no_verdict_until_it_is_diagnosed(self):
        def killed(code):
            self.ev = copy.deepcopy(self.clean)
            self.end(f"process_exited_{code}", shutdown={"exit_code": code})
            self.watch(stop="lodestar_exited")
        for code in (0, 137, 143, 255, None):
            killed(code)
            report = self.judge()
            self.assertEqual((report["verdict"], report["next"]), ("NO VERDICT", "runner_diagnosis"))
            self.assertIn("cause_unclear", report["invalid"])
        fail, outside = self.judge("lodestar"), self.judge("outside")
        self.assertEqual((fail["verdict"], fail["lodestar_failure"]["diagnosed"]), ("FAIL", "lodestar"))
        self.assertEqual((outside["verdict"], outside["next"]), ("NO VERDICT", "new_entry"))
        killed(1)
        self.watch(stop="lodestar_exited", vpn_ok=None)
        self.assertEqual(self.judge()["lodestar_failure"]["cause"], "unclear")
        self.ev["watch"] = None
        self.assertEqual(self.judge()["lodestar_failure"]["cause"], "unclear")

    def test_a_run_record_of_another_schema_is_unusable(self):
        self.assertIsNotNone(verdict.check_qual(dict(self.clean["qual"])))
        for change in ({"schema": 2}, {"schema": True}, {"schema": None}, {"entry_id": "/opt/x"}, {"entry_id": None},
                       {"tools_commit": "main"}, {"notice_version": "3"}, {"notice_version": True}, {"notice_version": 0}):
            with self.subTest(change=change):
                self.assertIsNone(verdict.check_qual({**self.clean["qual"], **change}))

    def test_a_hang_seen_before_a_stop_on_purpose_is_still_a_fail(self):
        for reason in ("three_consecutive_health_failures", "operator_stop"):
            for stop in verdict.DELIBERATE_STOPS:
                self.end(reason)
                self.watch(stop=stop, hung_before_stop=True)
                self.assertEqual((self.judge()["verdict"], self.judge()["lodestar_failure"]["what"]), ("FAIL", "lodestar_hung"))
        self.watch(stop="stopped_by_hand", hung_before_stop=True, vpn_ok=False)
        self.assertEqual(self.judge()["lodestar_failure"]["cause"], "outside")

    def test_a_diagnosis_never_overrides_clear_evidence(self):
        self.end("process_exited_101", shutdown={"exit_code": 101})
        report = self.judge("outside")
        self.assertEqual((report["verdict"], report["notes"]), ("FAIL", ["diagnosis_not_used"]))
        self.watch(stop="lodestar_exited", vpn_ok=False)
        report = self.judge("lodestar")
        self.assertEqual((report["verdict"], report["notes"]), ("NO VERDICT", ["diagnosis_not_used"]))
        self.ev = copy.deepcopy(self.clean)
        self.assertEqual(self.judge("lodestar")["verdict"], "PASS")

    def test_a_kill_for_memory_is_its_own_only_over_1_gib(self):
        self.end("process_exited_137", oom_killed=True, shutdown={"exit_code": 137})
        self.ev["last_anon"] = 1100 << 20
        self.assertEqual(self.judge()["verdict"], "FAIL")
        self.ev["last_anon"] = 300 << 20
        self.assertEqual(self.judge()["lodestar_failure"]["cause"], "unclear")


class LeakTestTests(RuleBase):
    def test_the_states_of_a_leak_test_log(self):
        for text, want in ((LEAK_OK, "pass"), (NO_HANDSHAKE, "handshake"), (LEAKED, "leak"), (None, "missing"), ("", "missing"),
                           ("ok endpoint_blocked\n", "missing"),  # cut short
                           *((LEAK_OK.replace(f"ok {n}\n", ""), "not_run") for n in verdict.LEAK_SHOWN),
                           *((LEAK_OK.replace(f"count {n} 0\n", ""), "not_run") for n in verdict.LEAK_ZERO),
                           *((LEAK_OK.replace(f"count {n} 0\n", f"count {n} 1\n"), "leak") for n in verdict.LEAK_ZERO),
                           ("count captured_packets_down 7\n" + LEAK_OK, "leak"),  # a later 0 doesn't undo it
                           ("skip dns_up\n" + LEAK_OK, "not_run"), ("ok leak_test\n", "not_run"),
                           (NO_HANDSHAKE + "fail no_host_egress_down\n", "leak"),
                           (NO_HANDSHAKE + "fail a_check_added_later\n", "leak"), ("fail leak_test\n", "leak"),
                           ("ok leak_test\nok endpoint_blocked\n", "missing"),
                           ("fail tunnel_back_after_stop\nfail leak_test\n", "not_run"),
                           ("fail tunnel_recovers\nfail leak_test\n", "leak"),
                           ("fail tool_missing_jq\nfail leak_test\n", "not_run"),
                           ("fail tunnel_healthy\nfail ipv4_through_tunnel\nfail leak_test\n", "leak")):
            with self.subTest(want=want, text=text):
                self.assertEqual(verdict.leak_state(text), want)

    def test_the_first_leak_test_must_pass(self):
        for text in (None, NO_HANDSHAKE, LEAKED):
            self.ev["leak1"] = text
            self.assertEqual((self.judge()["verdict"], self.judge()["invalid"]), ("NO VERDICT", ["first_leak_test_not_passed"]))
        self.assertEqual(self.judge()["security_findings"], ["leak_check_failed_first"])

    def test_a_leak_in_the_second_test_is_a_finding_whatever_the_figures_or_the_retest(self):
        for retest in (None, LEAK_OK):
            self.ev.update(leak2=LEAKED, leak2_retest=retest)
            report = self.judge()
            self.assertEqual((report["verdict"], report["security_findings"]), ("NO VERDICT", ["leak_check_failed_second"]))
        self.assertIn("security: a leak check failed in the second leak test", verdict.markdown(report))

    def test_a_test_that_could_not_run_is_no_finding_and_no_pass(self):
        self.ev.update(leak2="fail tunnel_back_after_stop\nfail leak_test\n", leak2_retest=LEAK_OK)
        report = self.judge()
        self.assertEqual((report["verdict"], report["invalid"], report["security_findings"]),
                         ("NO VERDICT", ["second_leak_test_not_passed"], []))

    def test_the_first_line_says_when_a_leak_test_did_not_run_or_found_a_leak(self):
        not_run = "fail tool_missing_jq\nfail leak_test\n"
        for change, want in (({"leak2": not_run}, "NO VERDICT, the second leak test didn't run in full"),
                             ({"leak2": None}, "NO VERDICT, the second leak test didn't run in full"),
                             ({"leak2": NO_HANDSHAKE}, "NO VERDICT, the second leak test didn't run in full"),
                             ({"leak2": NO_HANDSHAKE, "leak2_retest": LEAK_OK}, "PASS"),
                             ({"leak2": NO_HANDSHAKE, "leak2_retest": LEAKED}, "NO VERDICT, the second leak test found a leak"),
                             ({"leak1": not_run, "leak2": None}, "NO VERDICT, the first leak test didn't run in full")):
            with self.subTest(want=want):
                self.ev = {**copy.deepcopy(self.clean), **change}
                self.assertEqual(verdict.markdown(self.judge()).splitlines()[0], want)
        self.assertEqual(verdict.problems({"headline": "PASS, Some.Torrent.Name.2026"}), ["headline"])

    def test_every_failure_name_the_leak_test_has_is_placed(self):
        """A new name in leak-test.sh reads as a leak until someone places it here."""
        source = (HERE.parents[2] / "infra/fleet/steps/vm/leak-test.sh").read_text()
        for shown in (*verdict.LEAK_SHOWN, *verdict.LEAK_ZERO):
            self.assertIn(re.sub("_(down|ifdown)$", "_", shown), source)
        names = set(re.findall(r'\b(?:bad|check|refute) "?([a-z0-9_]+)(?=[";\s])', source))
        for name in ("no_egress_captured_down", "no_host_egress_down", "ipv6_blocked_up", "namespace_no_global_ipv6",
                     "post_rules_after_restart_ipv4", "guards_released", "no_host_icmp_to_endpoint", "ipv4_through_tunnel",
                     "ipv4_blocked_ifdown", "tunnel_recovers", "dns_blocked_down", "capture_alive_down", "recreate_guarded",
                     "no_host_egress_ifdown", "no_egress_captured_ifdown"):
            self.assertIsNone(verdict.NOT_A_LEAK.fullmatch(name), name)
        self.assertLessEqual({"tunnel_back_after_stop", "tunnel_healthy", "gluetun_started", "veth_found"}, names)
        for name in names:
            if verdict.NOT_A_LEAK.fullmatch(name):
                self.assertNotRegex(name, r"leak|guard|post_rules|blocked|captured|ipv[46]|no_")

    def test_a_handshake_that_failed_counts_only_with_a_full_retest(self):
        for retest, want in ((LEAK_OK, "PASS"), (NO_HANDSHAKE, "NO VERDICT"), (LEAKED, "NO VERDICT"), (None, "NO VERDICT")):
            with self.subTest(want=want, retest=retest):
                self.ev.update(leak2=NO_HANDSHAKE, leak2_retest=retest)
                self.assertEqual(self.judge()["verdict"], want)
        self.ev["leak2_retest"] = LEAK_OK
        self.assertEqual(self.judge()["notes"], ["second_leak_test_passed_on_retest"])
        self.ev["leak2_retest"] = LEAKED
        self.assertEqual(self.judge()["security_findings"], ["leak_check_failed_second"])


class WatchTests(RuleBase):
    def test_every_stop_from_outside_gives_no_verdict(self):
        for stop in verdict.OUTSIDE_STOPS:
            with self.subTest(stop=stop):
                self.watch(stop=stop)
                self.assertEqual((self.judge()["verdict"], self.judge()["invalid"]), ("NO VERDICT", [stop]))

    def pauses(self, *at):
        t = datetime(2026, 11, 3, 8, tzinfo=timezone.utc)
        self.watch(pauses=[{"utc": (t + timedelta(seconds=s)).isoformat(), "seconds": n} for s, n in at])
        return self.judge()

    def test_a_vpn_pause_of_30_s_is_recorded_and_a_longer_one_is_a_stop(self):
        report = self.pauses((0, 30))
        self.assertEqual((report["verdict"], report["vpn_pauses"]), ("PASS", {"count": 1, "longest_seconds": 30}))
        self.assertEqual(self.pauses((0, 30.1))["invalid"], ["vpn_silent"])

    def test_more_than_three_pauses_in_one_hour_is_a_stop(self):
        self.assertEqual(self.pauses((0, 5), (600, 5), (1200, 5))["verdict"], "PASS")
        self.assertEqual(self.pauses((0, 5), (1200, 5), (2400, 5), (3600, 5))["verdict"], "PASS")
        self.assertEqual(self.pauses((0, 5), (1200, 5), (2400, 5), (3599, 5))["invalid"], ["vpn_pauses"])
        self.assertEqual(self.pauses((3599, 5), (0, 5), (2400, 5), (1200, 5))["invalid"], ["vpn_pauses"])  # any order

    def test_a_record_with_anything_unknown_in_it_is_unusable(self):
        for change in ({"stop": "something_new"}, {"stop": 1}, {"schema": 2}, {"schema": True}, {"vpn_ok": 1},
                       {"hung_before_stop": None}, {"hung_before_stop": True}, {"host_ok": "yes"},
                       {"pauses": None}, {"pauses": [{"utc": "2026-11-03T08:00:00", "seconds": 1}]},
                       {"pauses": [{"utc": "2026-11-03T08:00:00Z", "seconds": -1}]}, {"pauses": ["x"]}):
            with self.subTest(change=change):
                self.assertIsNone(verdict.check_watch({**WATCH, **change}))
        for key in ("vpn_ok", "host_ok"):  # nothing stopped the run, yet not known healthy
            for value in (False, None):
                self.assertIsNone(verdict.check_watch({**WATCH, key: value}))
        self.ev["watch"] = verdict.check_watch({**WATCH, "vpn_ok": False})
        self.assertEqual((self.judge()["verdict"], self.judge()["invalid"]), ("NO VERDICT", ["watch_record_unusable"]))
        for change in ({"entry_id": "x"}, {"watched_from": "2027-01-01T00:00:00Z"}, {"watched_to": "soon"},
                       {"pauses": [{"utc": "2025-11-03T08:00:00Z", "seconds": 5}]}):  # a pause nobody was watching
            self.assertIsNone(verdict.check_watch({**WATCH, **change}))
        for key in ("schema", "entry_id", "watched_from", "watched_to", "stop", "vpn_ok", "host_ok", "hung_before_stop", "pauses"):
            self.assertIsNone(verdict.check_watch({k: v for k, v in WATCH.items() if k != key}))


class NextStepTests(RuleBase):
    def next(self):
        return self.judge()["next"]

    def test_what_a_balanced_fail_leads_to(self):
        for mean in (99.0, 85.0, 84.9, 10.0):
            self.mean(mean)
            self.assertEqual(self.next(), "aggressive_24h")
        self.hours([120.0] * 23 + [50.0])
        self.assertEqual(self.next(), "aggressive_24h")
        self.slope(1.0, 3.0)  # a memory miss never starts an Aggressive run, whatever else missed
        self.assertEqual(self.next(), "runner_memory")
        self.ev = copy.deepcopy(self.clean)
        self.ev["segment"]["latency_regimes"] = regimes.judge(clear=[900] * 200)
        self.assertEqual(self.next(), "fix_then_qualify")
        self.mean(90.0)  # more crawling wouldn't fix the latency
        self.assertEqual(self.next(), "fix_then_qualify")
        self.ev["segment"]["latency_regimes"] = regimes.judge(clear=[900] * 99, backlog=[30] * 200)  # not exercised is fine
        self.assertEqual(self.next(), "aggressive_24h")
        self.ev["segment"]["memory"]["refused"] = "anon_missing"
        self.assertEqual((self.judge()["verdict"], self.next()), ("FAIL", "runner_decides"))

    def test_an_aggressive_fail_goes_to_the_owner(self):
        self.ev["qual"]["preset"] = "aggressive"
        for change in (lambda: self.mean(90.0), lambda: self.slope(1.0, 3.0)):
            self.ev["segment"] = copy.deepcopy(self.clean["segment"])
            change()
            self.assertEqual(self.next(), "owner_choice")


CRAWL = "G-v1-crawl-1"
SHIPPED = {"switch_env": dict.fromkeys(watching.collect.SWITCH_ENV, "unset")}


class CandidateTests(RunBase):
    """The 1.0 release candidate's run: as shipped, against what the qualification had in effect."""

    def qualification(self, had="balanced", **said):
        root = self.tmp / f"qualified{self.n}"
        self.n += 1
        (root / "verdict").mkdir(parents=True)
        (root / "run").mkdir()
        switches = {**verdict.SWITCHES, "safe_restart": True}
        (root / "run/run.json").write_text(json.dumps({"commit": cr.COMMIT, "config": {"effective_switches": switches}}))
        qual = {"schema": 1, "kind": "cr_qual_run", "preset": had, "commit": cr.COMMIT, "image_id": "sha256:" + IMAGE,
                "fresh_folder": True, "entry_id": "G-cr-qual-2", "tools_commit": "c" * 40, "notice_version": 3,
                "written_utc": "2026-11-01T05:50:00Z"}
        (root / "qual.json").write_text(json.dumps(qual))
        (root / "verdict/verdict.json").write_text(json.dumps({
            **{k: qual[k] for k in ("entry_id", "commit", "image_id", "preset")}, "verdict": "PASS", "next": f"promote_{had}", **said}))
        return root

    def test_what_a_qualification_gives(self):
        for preset in ("balanced", "aggressive"):
            self.assertEqual(verdict.qualified(self.qualification(preset)), {
                "commit": cr.COMMIT, "entry_id": "G-cr-qual-2", "preset": preset,
                "switches": {**verdict.SWITCHES, "safe_restart": True}})
        self.assertIsNotNone(verdict.qualified(self.qualification(next="runner_confirms")))
        for said in ({"verdict": "FAIL"}, {"verdict": "NO VERDICT"}, {"next": "new_entry"}, {"commit": "9" * 40},
                     {"image_id": "sha256:" + "0" * 64}, {"entry_id": "G-cr-qual-3"}, {"preset": "aggressive"}):
            self.assertIsNone(verdict.qualified(self.qualification(**said)), said)

        # A candidate's own PASS is no qualification, also while the runner still has to confirm it.
        had = verdict.qualified(self.qualification())
        root = self.qualification(entry_id=CRAWL, next="runner_confirms")
        qual = {**json.loads((root / "qual.json").read_text()), "entry_id": CRAWL, "qualified": had}
        self.assertIsNotNone(verdict.check_qual(qual))
        (root / "qual.json").write_text(json.dumps(qual))
        self.assertIsNone(verdict.qualified(root))

        def change(name, edit):
            root = self.qualification()
            doc = json.loads((root / name).read_text())
            edit(doc)
            (root / name).write_text(json.dumps(doc))
            self.assertIsNone(verdict.qualified(root), name)
        change("run/run.json", lambda d: d["config"]["effective_switches"].update(utp=False))
        change("run/run.json", lambda d: d["config"]["effective_switches"].pop("utp"))
        change("run/run.json", lambda d: d.update(commit="9" * 40))
        change("run/run.json", lambda d: d.pop("config"))
        change("qual.json", lambda d: d.update(schema=2))
        for name in ("run/run.json", "qual.json", "verdict/verdict.json"):
            root = self.qualification()
            (root / name).unlink()
            self.assertIsNone(verdict.qualified(root), name)

    def candidate(self, config=None, **sim):
        return verdict.judge(self.evidence(config, **sim))

    def evidence(self, config=None, **sim):
        had = {"commit": "9" * 40, "entry_id": "G-cr-qual-2", "preset": "balanced",
               "switches": {**verdict.SWITCHES, "safe_restart": True}}
        root = self.run_of(Sim(**sim), qual={"entry_id": CRAWL, "qualified": had}, watch={"entry_id": CRAWL}, end={"entry_id": CRAWL})
        run = json.loads((root / "run/run.json").read_text())
        run["config"].update({**SHIPPED, **(config or {})})
        (root / "run/run.json").write_text(json.dumps(run))
        return verdict.load(root)

    def test_a_clean_run_meets_both_gates(self):
        report = self.candidate()
        self.assertEqual((report["verdict"], report["next"], report["invalid"], report["entry_id"]), ("PASS", "gates_met", [], CRAWL))
        self.assertEqual(verdict.problems(report), [])
        self.assertIn("G-v1-soak-linux", verdict.markdown(report))

    def test_a_slow_run_needs_a_new_candidate(self):
        report = self.candidate(rate=90.0)
        self.assertEqual((report["verdict"], report["next"]), ("FAIL", "new_candidate"))

    def test_a_setting_from_outside_is_no_candidate(self):
        env = SHIPPED["switch_env"]
        for config in ({"switch_env": {**env, "utp": "true"}}, {"switch_env": {**env, "utp": "invalid"}}, {"switch_env": None},
                       {"switch_env": {}}, {"env_preset": "balanced"}):
            with self.subTest(config=config):
                report = self.candidate(config)
                self.assertEqual((report["verdict"], report["next"]), ("NO VERDICT", "new_run"))
                self.assertNotIn("login", verdict.markdown(report))
                self.assertIn("settings_from_outside", report["invalid"])
                self.assertEqual(verdict.problems(report), [])

    def test_a_crash_counts_against_the_candidate_only_as_shipped(self):
        for config, want in ((None, ("FAIL", "new_candidate")),
                             ({"switch_env": {**SHIPPED["switch_env"], "utp": "true"}}, ("NO VERDICT", "new_run"))):
            with self.subTest(config=config):
                ev = self.evidence(config)
                ev["result"].update(reason="process_exited_101", shutdown={"exit_code": 101})
                ev["end"] = {**ev["end"], "exit_code": 101}
                ev["segment"].pop("numerator", None)
                ev["watch"] = verdict.check_watch({**WATCH, "entry_id": CRAWL, "stop": "lodestar_exited"})
                report = verdict.judge(ev)
                self.assertEqual((report["verdict"], report["next"]), want)

    def test_the_qualified_switches_are_the_ones_it_must_show(self):
        sim = Sim()
        for name in ("utp", "route_backoff", "safe_restart"):
            with self.subTest(name):
                other = {**sim.effective, name: not sim.effective[name]}
                report = self.candidate({"effective_switches": other})  # the program's defaults are others
                self.assertEqual(report["verdict"], "NO VERDICT")
                self.assertIn("segment_void", report["invalid"])

    def test_its_record_names_a_whole_qualification_and_only_its_own_does(self):
        good = {"schema": 1, "kind": "cr_qual_run", "preset": "balanced", "commit": cr.COMMIT, "image_id": "sha256:" + IMAGE,
                "fresh_folder": True, "entry_id": CRAWL, "tools_commit": "c" * 40, "notice_version": 3, "written_utc": START,
                "qualified": {"commit": "b" * 40, "entry_id": "G-cr-qual-2", "preset": "balanced",
                              "switches": {**verdict.SWITCHES, "safe_restart": True}}}
        self.assertIsNotNone(verdict.check_qual(good))
        self.assertIsNone(verdict.check_qual({**good, "entry_id": "G-cr-qual-1"}))
        self.assertIsNone(verdict.check_qual({k: v for k, v in good.items() if k != "qualified"}))
        for change in ({"preset": "aggressive"}, {"entry_id": CRAWL}, {"commit": "x"}, {"switches": {"utp": True}}):
            self.assertIsNone(verdict.check_qual({**good, "qualified": {**good["qualified"], **change}}), change)


class ReportTests(RunBase):
    """Nothing from the evidence's own text may leave the machine."""

    ADDRESS, PATH, NAME = "203.0.113.7", "/opt/private/wg0.conf", "Some.Torrent.Name.2026"

    def test_a_report_that_would_leak_an_address_a_path_or_a_name_is_withheld(self):
        root = self.run_of(watch={"stop": "disk_low"})
        clean = verdict.judge(verdict.load(root))
        clean["failed_checks"] = ["no_counter_reset"]
        self.assertEqual(verdict.problems(clean), [])
        for bad in (self.ADDRESS, self.PATH, self.NAME, "a_name_shaped_like_a_code", "e" * 40):
            for place in (("next",), ("invalid", 0), ("failed_checks", 0), ("resources", "host", "cpu_p95"),
                          ("window_start_utc",), ("image_id",)):
                with self.subTest(bad=bad, place=place):
                    at = report = copy.deepcopy(clean)
                    for key in place[:-1]:
                        at = at[key]
                    at[place[-1]] = bad
                    with mock.patch.object(verdict, "judge_folder", return_value=report):
                        code, text, out = self.main(root)
                    self.assertEqual((code, text.strip()), (5, '{"withheld": 1}'))
                    self.assertFalse(out.exists())

    def test_a_long_number_is_withheld(self):
        self.assertEqual(verdict.problems({"x": 999988887777}), ["x"])
        self.assertEqual(verdict.problems({"x": float("nan")}), ["x"])

    def test_text_planted_in_the_evidence_never_reaches_the_report(self):
        planted = (self.ADDRESS, self.PATH, self.NAME)
        for bad in planted:
            with self.subTest(bad=bad):
                sim = Sim()
                sim.result = dict(sim.result, reason=bad)
                sim.run_extra = {"run_id": bad, "vpn": bad}
                sim.checklist = {bad: {"state": bad}}
                root = self.run_of(sim, leak1=f"fail {bad}\n", leak2=f"fail {bad}\nfail leak_test\n", watch={"stop": bad})
                code, text, out = self.main(root)
                self.assertEqual(code, 4)
                whole = text + "".join(p.read_text() for p in out.iterdir())
                for hidden in (*planted, EXIT, UPLINK, str(root)):
                    self.assertNotIn(hidden, whole)

    def test_every_check_the_analyzer_can_fail_has_a_known_name(self):
        report = verdict.load(self.run_of())["segment"]
        self.assertLessEqual({c["check"] for c in report["checks"]}, verdict.known_checks())
        self.assertIn("series_present_at_both_ends", verdict.known_checks())

    def test_an_existing_folder_is_never_written_over(self):
        root = self.run_of()
        (root / "verdict").mkdir()
        with self.assertRaises(SystemExit):
            self.main(root)
        self.assertEqual(list((root / "verdict").iterdir()), [])


class Machine:
    """What the watch reads, on a clock that only moves when it sleeps. `at` maps a second to a
    change of the machine, made once when the clock passes it."""

    def __init__(self, end=600, at=None):
        self.t, self.end, self.at, self.corrected = 0.0, end, sorted((at or {}).items()), 0
        self.boxes = {n: {"id": n, "started": "s", "running": True, "restarts": "0", "health": h, "pid": "7"}
                      for n, h in (("gluetun", "healthy"), ("lodestar", ""))}
        self.happened, self.daemon, self.space, self.healthy = [], "1", 2 ** 40, True
        self.rx = self.tx = 1000
        self.sending, self.uplink_hash = 20_000, UPLINK
        self.receiving = self.present = self.docker_ok = self.collecting = True
        self.row = {"metrics_ok": True, "health": 200}
        self.reason, self.sampled = "baseline_window_complete", 0.0
        self.rates, self.unsure, self.marks, self.looks, self.found = None, [], 0, [], None  # with rates: an hour each

    def now(self):
        return self.t + cr.T0.timestamp() + self.corrected

    def clock(self):
        return self.t

    def sleep(self, seconds):
        self.t += seconds
        self.rx += 100 if self.receiving else 0
        self.tx += self.sending
        while self.at and self.at[0][0] <= self.t:
            self.at.pop(0)[1](self)

    def container(self, name):
        if not self.docker_ok:
            raise watching.Unreadable
        return dict(self.boxes[name])

    def act(self, name, action, after=0.0):
        """A Docker event now, or `after` seconds from now."""
        self.happened.append((self.boxes[name]["id"], action, watching.nanos(self.now() + after)))

    def events(self, ids, since, until):
        """As Docker answers (29.10): both ends belong to the span, and it refuses one that ends first."""
        if not self.docker_ok or watching.nanos(until) < watching.nanos(since):
            raise watching.Unreadable
        return [e for e in self.happened if e[0] in ids and watching.nanos(since) <= e[2] <= watching.nanos(until)]

    def docker_identity(self):
        return self.daemon

    def tunnel(self, pid):
        if pid != self.boxes["gluetun"]["pid"] or not self.boxes["gluetun"]["running"]:
            raise watching.Unreadable
        return (self.rx, self.tx) if self.present else None

    def free(self):
        return self.space

    def rows(self):
        if not self.collecting or self.t - self.sampled < 60:
            return []
        self.sampled = self.t
        if self.rates is not None and self.t >= 3600 * self.marks:
            self.marks += 1
            return [{**self.row, "boundary": [self.marks - 1]}]
        return [dict(self.row)]

    def look_at_hours(self, hours):
        self.looks.append(hours)
        self.found = self.t + 8, hours

    def hours_seen(self):
        if self.found is None or self.t < self.found[0]:
            return None
        hours, self.found = self.found[1], None
        segment = hours_of(self.rates[:hours])
        return {"hours": hours, "rates": self.rates[:hours], "mean": segment["numerator"]["window"]["mean_net_per_min"],
                "stop": verdict.early_stop(segment), "unsure": self.unsure}

    def drop_look(self):
        self.found = None

    def answers(self):
        return self.healthy

    def collector_running(self):
        return self.t < self.end

    def uplink(self):
        return self.uplink_hash

    def result(self):
        return {"reason": self.reason} if self.reason else None


class RealWatchTests(unittest.TestCase):
    def watch(self, end=600, at=None, **state):
        machine = Machine(end, at)
        for k, v in state.items():
            setattr(machine, k, v)
        w = watching.Watch(machine, "G-cr-qual-1")
        doc = w.record(w.loop())
        self.machine = machine
        self.assertIsNotNone(verdict.check_watch(doc), doc)  # the verdict can read every record it makes
        return doc

    @staticmethod
    def set(**state):
        return lambda m: [setattr(m, k, v) for k, v in state.items()]

    @staticmethod
    def box(name, event=None, **state):
        def change(m):
            m.boxes[name].update(state)
            if event:
                m.act(name, event)
        return change

    def test_a_clean_run_to_the_collectors_end(self):
        doc = self.watch()
        self.assertEqual({**doc, "watched_from": 0, "watched_to": 0}, {**WATCH, "watched_from": 0, "watched_to": 0})
        self.assertEqual(verdict.utc(doc["watched_from"]), cr.T0)
        self.assertEqual((verdict.utc(doc["watched_to"]) - cr.T0).total_seconds(), self.machine.t)
        self.assertGreaterEqual(self.machine.t, 600)

    def stops(self, at, want, vpn, host, **kw):
        doc = self.watch(at={100: at}, **kw)
        self.assertEqual((doc["stop"], doc["vpn_ok"], doc["host_ok"]), (want, vpn, host))
        return doc

    def test_each_outside_cause_is_named_and_marks_what_was_unhealthy(self):
        box, set_ = self.box, self.set
        for at, want, vpn, host in (
                (set_(present=False), "vpn_interface_replaced", False, True),
                (set_(rx=0, tx=0), "vpn_interface_replaced", False, True),
                (box("gluetun", running=False), "gluetun_restarted", False, True),
                (box("gluetun", started="t", pid="8"), "gluetun_restarted", False, True),
                (box("gluetun", "restart"), "gluetun_restarted", False, True),
                (box("gluetun", health="unhealthy"), "gluetun_unhealthy", False, True),
                (box("gluetun", "health_status: unhealthy"), "gluetun_unhealthy", False, True),  # a flap between checks
                (set_(daemon="2"), "docker_restarted", True, False),
                (set_(space=2 ** 30), "disk_low", True, False),
                (set_(row={"metrics_ok": True, "health": 200, "egress": {"read": "ok", "hash": OTHER}}),
                 "exit_changed", False, True)):
            with self.subTest(want=want):
                kw = {"row": {"metrics_ok": True, "health": 200, "egress": {"read": "ok", "hash": EXIT}}}
                self.stops(at, want, vpn, host, **kw)
                self.assertLess(self.machine.t, 200)

    def test_lodestars_own_end_is_named_with_the_vpn_and_machine_healthy(self):
        for at, want in ((self.box("lodestar", "die", running=False), "lodestar_exited"),
                         (self.box("lodestar", started="t"), "lodestar_restarted"),
                         (self.box("lodestar", "restart"), "lodestar_restarted")):
            self.stops(at, want, True, True)

    def test_the_cause_is_recorded_when_the_vpn_and_lodestar_go_together(self):
        def both(m):
            self.box("gluetun", running=False)(m)
            self.box("lodestar", "die", running=False)(m)
        self.stops(both, "gluetun_restarted", False, True)

    def test_a_pause_of_30_s_or_less_is_recorded_and_a_longer_one_stops_the_run(self):
        doc = self.watch(at={100: self.set(receiving=False), 124: self.set(receiving=True)})
        self.assertIsNone(doc["stop"])
        self.assertEqual(len(doc["pauses"]), 1)
        self.assertTrue(20 <= doc["pauses"][0]["seconds"] <= 30, doc)
        doc = self.stops(self.set(receiving=False), "vpn_silent", False, True)
        self.assertTrue(100 + 28 < self.machine.t <= 100 + 36, self.machine.t)
        self.assertGreater(doc["pauses"][0]["seconds"], 30)
        self.assertEqual(self.watch(at={100: self.set(receiving=False), 106: self.set(receiving=True)})["pauses"], [])

    def test_a_fourth_pause_in_an_hour_stops_the_run(self):
        at = {}
        for i in range(4):
            at.update({100 + 60 * i: self.set(receiving=False), 116 + 60 * i: self.set(receiving=True)})
        doc = self.watch(at=at)
        self.assertEqual((doc["stop"], len(doc["pauses"])), ("vpn_pauses", 4))

    def test_a_lodestar_that_stopped_sending_is_no_vpn_pause(self):
        for trickle in (0, 32, 999):  # WireGuard's keepalives and gluetun's checks go on by themselves
            doc = self.watch(at={100: self.set(receiving=False, sending=trickle)})
            self.assertEqual((doc["stop"], doc["pauses"]), (None, []))
        self.assertEqual(self.watch(at={100: self.set(receiving=False, sending=1000)})["stop"], "vpn_silent")

    def test_a_hang_over_a_trickling_tunnel_is_a_hang(self):
        hang = self.set(receiving=False, sending=32, healthy=False, row={"metrics_ok": False, "health": 0})
        doc = self.stops(hang, "lodestar_hung", True, True)
        self.assertEqual((doc["pauses"], doc["hung_before_stop"]), ([], True))

    def test_a_pause_ends_when_the_sending_does(self):
        doc = self.watch(at={100: self.set(receiving=False), 116: self.set(sending=0)})
        self.assertIsNone(doc["stop"])
        self.assertTrue(10 <= doc["pauses"][0]["seconds"] <= 18, doc)

    def test_sending_that_stops_and_starts_cant_split_one_silence(self):
        at = {100: self.set(receiving=False), 124: self.set(sending=0), 132: self.set(sending=20_000)}
        self.assertEqual(self.watch(at=at)["stop"], "vpn_silent")
        self.assertLess(self.machine.t, 140)

    def test_an_open_pause_at_the_end_lasts_until_the_last_sending(self):
        doc = self.watch(end=132, at={100: self.set(receiving=False), 126: self.set(sending=0)})
        self.assertIsNone(doc["stop"])
        self.assertLessEqual(doc["pauses"][0]["seconds"], 28)

    def test_a_pause_within_the_limit_or_one_unread_docker_at_the_very_end_costs_nothing(self):
        doc = self.watch(end=600, at={586: self.set(receiving=False)})
        self.assertEqual((doc["stop"], doc["vpn_ok"], len(doc["pauses"])), (None, True, 1))
        doc = self.watch(end=600, at={599: self.set(docker_ok=False), 602: self.set(docker_ok=True)})
        self.assertEqual((doc["stop"], doc["vpn_ok"]), (None, True))
        self.assertEqual(self.watch(end=600, at={599: self.set(docker_ok=False)})["stop"], "watch_error")

    def test_a_crash_in_the_middle_of_a_pause_isnt_blamed_on_lodestar_alone(self):
        doc = self.watch(at={100: self.set(receiving=False), 118: self.box("lodestar", "die", running=False)})
        self.assertEqual((doc["stop"], doc["vpn_ok"]), ("lodestar_exited", False))

    def test_the_machines_own_exit_stops_the_run_at_once(self):
        row = {"metrics_ok": True, "health": 200, "egress": {"read": "ok", "hash": UPLINK}}
        self.assertEqual(self.watch(row=row)["stop"], "exit_changed")
        self.assertLess(self.machine.t, 70)

    def test_the_exit_is_compared_with_the_address_read_beside_it(self):
        row = {"metrics_ok": True, "health": 200, "egress": {"read": "ok", "hash": EXIT}, "uplink": {"read": "ok", "hash": EXIT}}
        self.assertEqual(self.watch(row=row)["stop"], "exit_changed")
        for exit_, own in ((UPLINK, {"read": "ok", "hash": OTHER}), (UPLINK, {"read": "failed"}), (EXIT, {"read": "failed"}),
                           (EXIT, {"read": "ok", "hash": OTHER})):  # the launch's address always counts
            row = {**row, "egress": {"read": "ok", "hash": exit_}, "uplink": own}
            self.assertEqual(self.watch(row=row)["stop"], "exit_changed" if exit_ == UPLINK else None)

    def test_the_watch_remembers_every_address_the_machine_had(self):
        """Known at one check, gone at the next, and still the machine's when the exit is read later."""
        base = {"metrics_ok": True, "health": 200}
        first = {**base, "egress": {"read": "failed"}, "uplink": {"read": "ok", "hash": OTHER}}
        for later in ({"read": "failed"}, {"read": "ok", "hash": "4" * 64}):
            then = {**base, "egress": {"read": "ok", "hash": OTHER}, "uplink": later}
            w = watching.Watch(Machine(), "G-cr-qual-1")
            with mock.patch.object(w.sys, "rows", side_effect=[[first], [then]]):
                w.check_samples(0)
                with self.assertRaises(watching.Stop) as stop:
                    w.check_samples(60)
            self.assertEqual(stop.exception.args, ("exit_changed",))

    def test_a_watch_that_couldnt_look_for_over_30_s_ends_the_run(self):
        def later(seconds):
            def change(m):
                m.t += seconds
            return change
        self.assertEqual(self.watch(at={100: later(110)})["stop"], "watch_error")  # frozen
        self.assertIsNone(self.watch(at={100: later(25)})["stop"])
        for calls, seconds in ((2, 20), (3, 11)):  # failed Docker reads, or slow ones, that hide a silence
            machine = Machine(at={100: self.set(receiving=False)})
            w, left, real = watching.Watch(machine, "G-cr-qual-1"), [calls], machine.container

            def slow(name, m=machine, left=left, real=real, calls=calls, seconds=seconds):
                if m.t >= 100 and left[0]:
                    left[0] -= 1
                    m.t += seconds
                    if calls == 2:
                        raise watching.Unreadable
                return real(name)
            machine.container = slow
            with self.subTest(calls=calls):
                self.assertIn(w.loop(), ("watch_error", "vpn_silent"))
                self.assertLess(machine.t, 160)

    def test_the_gap_between_two_looks_counts_not_the_one_between_two_rounds(self):
        machine = Machine()
        slow, looks = {"lodestar": 18, "gluetun": 9, "events": 9}, []
        container, events, tunnel = machine.container, machine.events, machine.tunnel

        def late(what):  # one slow round after its look, then one slow round before its look
            if machine.t >= 100 and (what == "lodestar" or "lodestar" not in slow):
                machine.t += slow.pop(what, 0)

        def slow_container(name):
            late(name)
            return container(name)

        def slow_events(*args):
            late("events")
            return events(*args)

        def look(pid):
            looks.append(machine.t)
            return tunnel(pid)
        machine.container, machine.events, machine.tunnel = slow_container, slow_events, look
        self.assertEqual(watching.Watch(machine, "G-cr-qual-1").loop(), "watch_error")
        self.assertLess(looks[-1], 145)

    def test_a_corrected_time_of_day_changes_no_span(self):
        doc = self.watch(at={100: self.set(corrected=3600)})
        self.assertEqual((doc["stop"], doc["pauses"]), (None, []))

    def test_an_unread_docker_ends_the_run_at_the_third_try(self):
        self.assertEqual(watching.DOCKER_TRIES, 3)
        for failures, want in ((2, None), (3, "watch_error")):
            machine = Machine()
            left, real = [failures], machine.container

            def container(name, m=machine, left=left, real=real):
                if m.t >= 100 and left[0]:
                    left[0] -= 1
                    raise watching.Unreadable
                return real(name)
            machine.container = container
            self.assertEqual(watching.Watch(machine, "G-cr-qual-1").loop(), want)

    def test_the_disk_limit(self):
        self.assertEqual(self.watch(space=10 * 2 ** 30 - 1)["stop"], "disk_low")
        self.assertIsNone(self.watch(space=10 * 2 ** 30)["stop"])

    def test_what_docker_is_asked_and_how_its_answers_are_read(self):
        asked, system = [], watching.System("/x", "/x", 1)

        def docker(argv):
            asked.append(argv)
            return {"inspect": "cid|2026-01-01T00:00:00Z|true|0|healthy|42\n",
                    "events": "cid 1000000001 health_status: unhealthy\ncid 1000000002 die\n"}[argv[0]]
        with mock.patch.object(system, "docker", docker):
            self.assertEqual(system.container("gluetun"), {"id": "cid", "started": "2026-01-01T00:00:00Z", "running": True,
                                                           "restarts": "0", "health": "healthy", "pid": "42"})
            self.assertEqual(system.events(["cid", "b"], 10.5, 20.25),
                             [("cid", "health_status: unhealthy", 1000000001), ("cid", "die", 1000000002)])
            with mock.patch.object(system, "docker", return_value="cid die\n"), self.assertRaises(watching.Unreadable):
                system.events(["cid"], 1, 2)
        self.assertEqual(asked[0], ["inspect", "--type", "container", "-f", watching.FORMAT, "gluetun"])
        line = " ".join(asked[1])
        self.assertTrue(line.startswith("events --since 10.500000000 --until 20.250000000 --format {{.Actor.ID}} {{.TimeNano}} {{.Action}} "), line)
        for want in ("container=cid", "container=b", *("event=" + e for e in watching.EVENTS)):
            self.assertIn("--filter " + want, line)
        self.assertLessEqual({"health_status", "die", "restart", "start"}, set(watching.EVENTS))
        for field in (".Id", ".State.StartedAt", ".State.Running", ".RestartCount", ".State.Health.Status", ".State.Pid"):
            self.assertIn("{{" + field + "}}", watching.FORMAT)

    def test_health_is_asked_of_healthz(self):
        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200 if self.path == "/healthz" and self.server.good else 503)
                self.end_headers()

            def log_message(self, *a):
                pass
        with http.server.HTTPServer(("127.0.0.1", 0), Handler) as server:
            address = server.server_address
            threading.Thread(target=server.serve_forever, daemon=True).start()
            with mock.patch.object(watching, "HEALTH", address):
                for server.good in (True, False):
                    self.assertEqual(watching.System("/x", "/x", 1).answers(), server.good)
            server.shutdown()
        with mock.patch.object(watching, "HEALTH", address):
            self.assertFalse(watching.System("/x", "/x", 1).answers())

    def test_the_dry_runs_probe_names_each_reader_that_fails(self):
        def probed(change=lambda m: None, at=None):
            machine = Machine(at=at)
            machine.act("lodestar", "start", -0.4)
            machine.present, before = False, int(machine.now()) - 1
            change(machine)
            with contextlib.redirect_stdout(io.StringIO()):
                return watching.probe(machine, "lodestar", before)
        self.assertEqual(probed(), [])
        self.assertEqual(probed(self.set(daemon=None)), ["checks_watch_error", "docker_identity"])
        self.assertEqual(probed(self.set(space=0)), ["checks_disk_low", "free"])
        self.assertEqual(probed(self.set(happened=[])), ["events"])
        self.assertEqual(probed(self.set(docker_ok=False)), ["checks_error", "container", "events", "network"])
        # What stops the run stops the dry run, at any of its three checks.
        for second in (2, 4, 6):
            self.assertEqual(probed(at={second: lambda m: m.act("lodestar", "kill")}), ["checks_gluetun_restarted"], second)
        self.assertEqual(probed(at={7: lambda m: m.act("lodestar", "kill")}), [])

    def test_the_dry_run_names_a_gap_and_a_docker_that_misplaces_events(self):
        machine = Machine(at={3: self.set(docker_ok=False)})
        machine.present = False
        machine.act("lodestar", "start", -0.4)
        self.assertEqual(watching.probe(machine, "lodestar", 0)[0], "checks_unreadable")
        for wrong in (lambda real: lambda ids, a, b: real(ids, 0, b),  # the span's start ignored
                      lambda real: lambda ids, a, b: [(i, e, t + 10 ** 6) for i, e, t in real(ids, a, b)]):  # late times
            machine = Machine()
            machine.present = False
            machine.act("lodestar", "start", -0.4)
            with mock.patch.object(machine, "events", wrong(machine.events)):
                self.assertEqual(watching.probe(machine, "lodestar", 0), ["events"])

    def test_the_dry_run_fails_with_a_watch_that_takes_the_start_for_a_restart(self):
        """The fault of G-cr-qual-1: events asked for from the start of the second."""
        machine = Machine()
        machine.present = False
        machine.t = 0.8
        machine.act("lodestar", "start", -0.4)
        exact = machine.events
        with mock.patch.object(watching, "nanos", lambda t: int(t) * 10 ** 9), \
                mock.patch.object(machine, "events", lambda ids, a, b: [e for e in exact(ids, 0, 2 ** 40) if a <= e[2] / 1e9 <= b]), \
                contextlib.redirect_stdout(io.StringIO()):
            self.assertIn("checks_gluetun_restarted", watching.probe(machine, "lodestar", 0))

    def started(self, *acts, at=None, second=0.825):
        """A run whose containers started within the second in which the watch began."""
        machine = Machine(end=60, at=at)
        machine.t = second
        for name in ("gluetun", "lodestar"):
            machine.act(name, "start", 0.372 - second)
        for name, action, after in acts:
            machine.act(name, action, after)
        self.machine = machine
        return watching.Watch(machine, "G-cr-qual-1").loop()

    def replay(self, *acts):
        """G-cr-qual-1's own times, down to the question put to Docker: Lodestar started at
        16:46:04.372Z and the watch began at 16:46:04.825Z. The `docker events` here answers as
        29.10 does, whatever the reader asks for. `acts` are (action, time of day)."""
        day = datetime(2026, 12, 26, tzinfo=timezone.utc).timestamp()
        machine, asked = Machine(end=60), []
        machine.corrected = day + 16 * 3600 + 46 * 60 + 4.825 - cr.T0.timestamp()
        kept = [(day + 16 * 3600 + 46 * 60 + second, action) for action, second in (("start", 4.372), *acts)]

        def docker(argv):
            def asked_for(option):
                whole, _, part = argv[argv.index(option) + 1].partition(".")
                return int(whole) * 10 ** 9 + int(part.ljust(9, "0") or 0)
            since, until = asked_for("--since"), asked_for("--until")
            asked.append(argv)
            line = argv[argv.index("--format") + 1]
            return "".join(line.replace("{{.Actor.ID}}", "lodestar").replace("{{.TimeNano}}", str(round(t * 1e9)))
                           .replace("{{.Action}}", action) + "\n" for t, action in kept if since <= round(t * 1e9) <= until)
        reader = watching.System("/x", "/x", 1)
        with mock.patch.object(reader, "docker", docker), mock.patch.object(machine, "events", reader.events):
            self.machine = machine
            return watching.Watch(machine, "G-cr-qual-1").loop(), len(asked)

    def test_the_times_of_g_cr_qual_1(self):
        """The code that ran then stops here with `lodestar_restarted`, at its second check."""
        self.assertEqual(self.replay(), (None, 7))
        self.assertEqual(self.replay(("restart", 4.9)), ("lodestar_restarted", 2))

    def test_a_stop_at_a_container_says_what_it_saw(self):
        """In fixed words: the names of the fields that differ, and the events that count."""
        def told(at, end=60, **state):
            machine = Machine(end, at)
            for k, v in state.items():
                setattr(machine, k, v)
            watch = watching.Watch(machine, "G-cr-qual-1")
            return watch.told(watch.loop())

        secret = {"id": "0123456789ab", "pid": "4242"}
        self.assertEqual(told({9: lambda m: m.act("lodestar", "restart", -0.75)}),
                         "saw lodestar_restarted: changed none; events restart+9250ms")
        self.assertEqual(told({19: lambda m: (m.act("lodestar", "health_status: healthy"), m.act("lodestar", "kill"), m.act("lodestar", "die"), m.boxes["lodestar"].update(running=False))}),
                         "saw lodestar_exited: changed running; events kill+20000ms die+20000ms")
        self.assertEqual(told({9: lambda m: m.boxes["gluetun"].update(secret)}),
                         "saw gluetun_restarted: changed id pid; events none")
        self.assertEqual(told({9: lambda m: (m.act("gluetun", "health_status: /a/path 203.0.113.7"), m.act("gluetun", "/a/path"))}),
                         "saw gluetun_restarted: changed none; events health_status+10000ms other+10000ms")
        self.assertEqual(told({9: lambda m: m.boxes["gluetun"].update(health="unhealthy")}),
                         "saw gluetun_unhealthy: changed health; events none")
        self.assertEqual(told({0: lambda m: None}, boxes={**Machine().boxes, "gluetun": {**Machine().boxes["gluetun"], "health": "starting"}}),
                         "saw gluetun_unhealthy: changed health; events none")
        self.assertEqual(told({}, reason="process_exited"), "saw lodestar_exited: the collector's end")
        self.assertIsNone(told({}))
        self.assertIsNone(told({9: self.set(space=0)}))

    def test_what_it_saw_is_in_the_log_of_the_run_and_of_the_dry_run(self):
        kill = {9: lambda m: m.act("lodestar", "kill")}
        with tempfile.TemporaryDirectory() as temp:
            for at, want in ((kill, ["saw lodestar_restarted: changed none; events kill+10000ms", "fail watch lodestar_restarted"]),
                             ({}, ["ok watch"])):
                out = io.StringIO()
                with mock.patch.object(watching, "System", return_value=Machine(60, at)), \
                        mock.patch.object(watching.signal, "signal"), contextlib.redirect_stdout(out):
                    watching.main(["run", "--entry", "G-cr-qual-1", "--run", temp, "--out", temp, "--data", temp, "--collector-pid", "1"])
                self.assertEqual(out.getvalue().splitlines(), want)
        out = io.StringIO()
        machine = Machine(at={3: kill[9]})
        machine.act("lodestar", "start", -0.4)
        machine.present = False
        with contextlib.redirect_stdout(out):
            self.assertEqual(watching.probe(machine, "lodestar", 0), ["checks_gluetun_restarted"])
        self.assertEqual(out.getvalue(), "saw gluetun_restarted: changed none; events kill+4000ms\n")

    def test_a_start_in_the_second_the_watch_began_is_no_restart(self):
        self.assertIsNone(self.started())
        self.assertGreaterEqual(self.machine.t, 60)
        self.assertIsNone(self.started(second=0.372001))

    def test_a_real_act_in_that_same_second_still_stops_the_run(self):
        for name in ("gluetun", "lodestar"):
            for action in ("restart", "start", "kill", "die", "stop", "oom"):
                for after in (0, 0.000001, 0.1, 0.17):  # the first check is at 0, the next at 10
                    with self.subTest(name=name, action=action, after=after):
                        self.assertEqual(self.started((name, action, after)), name + "_restarted")
                        self.assertLess(self.machine.t, 12)
        self.assertEqual(self.started(("gluetun", "health_status: unhealthy", 0.1)), "gluetun_unhealthy")

    def test_nothing_falls_between_two_looks_and_nothing_counts_twice(self):
        machine = Machine(end=60)
        looks, watch = [], watching.Watch(machine, "G-cr-qual-1")
        with mock.patch.object(watch, "check_lodestar", side_effect=watch.check_lodestar) as check:
            check.side_effect = lambda now, real=type(watch).check_lodestar: (looks.append(list(watch.events)), real(watch, now))
            machine.at = [(10, lambda m: m.act("lodestar", "health_status: healthy")),  # on the border of two spans
                          (22, lambda m: m.act("lodestar", "health_status: healthy", -3))]  # of second 19, after the look at 20
            with mock.patch.object(machine, "events", side_effect=machine.events) as asked:
                self.assertIsNone(watch.loop())
        self.assertEqual([round(c.args[2] - c.args[1]) for c in asked.call_args_list], [2] + [12] * 6)
        self.assertEqual([len(x) for x in looks[:4]], [0, 1, 0, 1])
        self.assertEqual(sum(map(len, looks)), 2)

    def test_an_act_seen_by_a_check_that_broke_off_is_judged_by_the_next(self):
        """The events were read, then the tunnel wasn't: Lodestar's restart was never looked at."""
        machine = Machine(end=60, at={9: lambda m: m.act("lodestar", "restart")})
        real, broken = machine.tunnel, []

        def tunnel(pid):
            if machine.t == 10 and not broken:
                broken.append(1)
                raise watching.Unreadable
            return real(pid)
        with mock.patch.object(machine, "tunnel", tunnel):
            self.assertEqual(watching.Watch(machine, "G-cr-qual-1").loop(), "lodestar_restarted")
        self.assertEqual((broken, machine.t), ([1], 12))

    def test_a_time_of_day_set_back_is_no_unread_docker(self):
        self.assertIsNone(self.started(at={11: self.set(corrected=-30)}))

    def test_a_time_of_day_set_back_hides_nothing_that_happens_after_it(self):
        """Lodestar's event comes 1 s after the clock is set, 7 s before the next look."""
        for back in (-5, -30):
            for name, action, want in (("lodestar", "kill", "lodestar_restarted"),
                                       ("gluetun", "health_status: unhealthy", "gluetun_unhealthy")):
                with self.subTest(back=back, name=name):
                    machine = Machine(end=80, at={41: self.set(corrected=back), 43: lambda m: m.act(name, action)})
                    self.assertEqual(watching.Watch(machine, "G-cr-qual-1").loop(), want)
                    self.assertEqual(machine.t, 50)

    def test_what_happens_while_the_containers_are_first_read_counts(self):
        machine = Machine(end=60)
        real = machine.container

        def container(name):
            box = real(name)
            if machine.t == 0:
                machine.act("lodestar", "kill", 0.001)  # after this reading, and before the next step
                machine.t = 0.01
            return box
        with mock.patch.object(machine, "container", container):
            self.assertEqual(watching.Watch(machine, "G-cr-qual-1").loop(), "lodestar_restarted")

    def test_a_failed_reading_is_a_gap_and_a_silent_lodestar_a_hang(self):
        bad = {"metrics_ok": False, "health": 0}
        doc = self.stops(self.set(row=bad), "scrape_failed", True, True)
        self.assertFalse(doc["hung_before_stop"])
        doc = self.stops(self.set(row=bad, healthy=False), "lodestar_hung", True, True)
        self.assertTrue(doc["hung_before_stop"])
        self.assertGreaterEqual(self.machine.t, 100 + watching.HANG_STOP)

    def test_a_hang_already_seen_is_recorded_when_the_run_is_stopped_on_purpose(self):
        for after, hung in ((60, False), (130, True)):
            machine = Machine(at={100: self.set(row={"metrics_ok": False, "health": 0}, healthy=False)})
            w = watching.Watch(machine, "G-cr-qual-1")
            machine.at.append((120 + after, lambda m, w=w: setattr(w, "stopped_by", "stopped_by_hand")))
            doc = w.record(w.loop())
            self.assertEqual((doc["stop"], doc["hung_before_stop"]), ("stopped_by_hand", hung))

    def test_no_reading_for_over_180_s_is_a_gap(self):
        self.stops(self.set(collecting=False), "scrape_gap", True, True)

    def hourly(self, rates, end=30 * 3600, at=None, **state):
        text = io.StringIO()
        with contextlib.redirect_stdout(text):
            doc = self.watch(end, at, rates=rates, **state)
        return doc, text.getvalue().splitlines()

    def test_a_rate_that_cant_pass_ends_the_run_with_everything_healthy(self):
        for rates, hours, stop in (([82.0] * 24, 6, "rate_mean_lost"), ([110.0, 69.9] + [110.0] * 22, 2, "rate_hour_low")):
            doc, _ = self.hourly(rates)
            self.assertEqual((doc["stop"], doc["hours"], doc["vpn_ok"], doc["host_ok"]), (stop, hours, True, True))
            self.assertEqual(self.machine.looks, list(range(1, hours + 1)))
            self.assertLess(self.machine.t - 3600 * hours, 180)  # within a reading and a look of the hour's end

    def test_hours_24_to_36_never_end_it_for_the_rate(self):
        doc, lines = self.hourly([110.0] * 24 + [10.0] * 12, end=36 * 3600)
        self.assertEqual((doc["stop"], self.machine.looks), (None, list(range(1, 25))))
        self.assertNotIn("hours", doc)
        self.assertEqual((len(lines), lines[-1]), (24, "hour 24: 110.00 a minute, mean so far 110.00"))

    def test_nothing_is_decided_while_anything_is_in_doubt(self):
        doc, lines = self.hourly([50.0] * 3, end=3 * 3600 + 900, unsure=["scrape_gaps_within_180s", "not a check: /etc"])
        self.assertEqual(doc["stop"], None)
        self.assertEqual(lines[0], "hour 1: 50.00 a minute, mean so far 50.00, not judged: scrape_gaps_within_180s")
        # A VPN that falls silent while the look runs is settled first, whatever the hour showed.
        start = {}
        look = Machine.look_at_hours
        with mock.patch.object(Machine, "look_at_hours", lambda m, h: (look(m, h), setattr(m, "receiving", False), start.setdefault("t", m.t))):
            doc, lines = self.hourly([50.0] * 3)
        self.assertEqual((doc["stop"], doc["vpn_ok"], lines), ("vpn_silent", False, []))
        self.assertGreater(self.machine.t - start["t"], 30)

    def test_a_look_that_fails_ends_nothing_and_the_next_one_tells_both_hours(self):
        real = Machine.hours_seen

        def seen(machine):
            found = real(machine)
            return {} if found and found["hours"] == 1 else found
        with mock.patch.object(Machine, "hours_seen", seen):
            doc, lines = self.hourly([90.0, 95.5, 100.0], end=3 * 3600 + 900)
        with mock.patch.object(Machine, "look_at_hours", side_effect=OSError), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(self.hourly([50.0] * 3, end=3 * 3600 + 900)[0]["stop"], None)
        self.assertEqual((doc["stop"], lines), (None, [
            "hour 1: not read", "hour 1: 90.00 a minute", "hour 2: 95.50 a minute, mean so far 92.75",
            "hour 3: 100.00 a minute, mean so far 95.16"]))

    def test_what_the_collectors_own_end_means(self):
        for reason, want in (("operator_stop", "stopped_by_hand"), ("disk_reserve_reached", "disk_low"),
                             ("collector_error", "collector_lost"), (None, "collector_lost"),
                             ("process_exited_101", "lodestar_exited"),
                             ("process_exited_identity_changed", "lodestar_restarted"),
                             ("three_consecutive_health_failures", "lodestar_hung"),
                             ("three_consecutive_capacity_violations", None), ("baseline_window_complete", None)):
            with self.subTest(reason=reason):
                self.assertEqual(self.watch(end=100, reason=reason)["stop"], want)

    def test_a_docker_that_cant_be_read_ends_the_run_after_a_few_tries(self):
        self.stops(self.set(docker_ok=False), "watch_error", None, True)
        doc = self.watch(at={100: self.set(docker_ok=False), 101: self.set(docker_ok=True)})
        self.assertIsNone(doc["stop"])
        with mock.patch.object(Machine, "free", side_effect=RuntimeError):
            self.assertEqual(self.watch()["stop"], "watch_error")

    def test_a_vpn_that_isnt_healthy_at_the_start_stops_it_at_once(self):
        machine = Machine()
        machine.boxes["gluetun"]["health"] = "starting"
        w = watching.Watch(machine, "G-cr-qual-1")
        self.assertEqual((w.loop(), machine.t), ("gluetun_unhealthy", 0.0))

    def test_every_setting_is_explicit_and_the_presets_differ_only_in_the_preset(self):
        balanced, aggressive = watching.settings("balanced"), watching.settings("aggressive")
        self.assertEqual(set(aggressive) - set(balanced), {"LODESTAR_INTENSITY=aggressive"})
        self.assertEqual({l.split("=")[0] for l in balanced}, set(watching.collect.SWITCH_ENV.values()))
        self.assertEqual([l for l in balanced if l.endswith("=false")], ["LODESTAR_DHT_ROUTE_BACKOFF=false"])

    def test_the_real_readers(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "7/net").mkdir(parents=True)
            (root / "7/net/dev").write_text("Inter-|\n  lo: 1 2 3 4 5 6 7 8 9\n wg0: 500 2 3 4 5 6 7 8 900 1\n")
            (root / "7/stat").write_text("7 (a) b) Z 1")
            system = watching.System(root, temp, 7, proc=root, docker_pid=root / "docker.pid")
            self.assertEqual((system.tunnel("7"), system.docker_identity()), ((500, 900), None))
            self.assertFalse(system.collector_running())  # ended, not reaped yet
            (root / "7/stat").write_text("7 (a) b) S 1")
            self.assertTrue(system.collector_running())
            (root / "7/net/dev").write_text("  lo: 1 2 3 4 5 6 7 8 9\n")
            self.assertIsNone(system.tunnel("7"))
            with self.assertRaises(watching.Unreadable):
                system.tunnel("8")
            (root / "samples.jsonl").write_text('{"health":200}\n{"hea')
            self.assertEqual(system.rows(), [{"health": 200}])
            with (root / "samples.jsonl").open("a") as f:
                f.write('lth":0}\nnot json\n')
            self.assertEqual(system.rows(), [{"health": 0}, {}])
            self.assertGreater(system.free(), 0)

    def test_the_record_is_written_whole_or_not_at_all(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "watch.json"
            watching.write_whole(path, WATCH)
            before = path.read_text()
            with mock.patch.object(watching.os, "replace", side_effect=OSError), self.assertRaises(OSError):
                watching.write_whole(path, {"schema": 2})
            self.assertEqual(path.read_text(), before)

    def test_a_signal_ends_it_with_the_backstop_told_apart(self):
        for mark, want in ((False, "stopped_by_hand"), (True, "backstop")):
            with tempfile.TemporaryDirectory() as temp:
                if mark:
                    (Path(temp) / "backstop-fired").write_text("")
                machine = Machine(at={50: lambda m: os.kill(os.getpid(), signal.SIGTERM)})
                old = {n: signal.getsignal(n) for n in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)}
                try:
                    with mock.patch.object(watching, "System", return_value=machine), contextlib.redirect_stdout(io.StringIO()):
                        code = watching.main(["run", "--run", temp, "--out", temp, "--data", temp, "--collector-pid", "1",
                                              "--entry", "G-cr-qual-1"])
                finally:
                    for number, handler in old.items():
                        signal.signal(number, handler)
                self.assertEqual((code, json.loads((Path(temp) / "watch.json").read_text())["stop"]), (1, want))


class SheetTests(unittest.TestCase):
    """Both runs use a VPN connection that only the owner can make again (owner-decisions §2.133)."""

    SHEET = (HERE.parents[2] / "docs/operations/crawler-qual/README.md").read_text()
    LOST, UP = "**Only if the connection is lost**", "go straight to step 5"

    def lines_that_take_it_away(self):
        commands = re.findall(r"(?ms)^ *```sh\n(.*?)^ *```", self.SHEET) + re.findall(r"`([^`\n]+)`", self.SHEET)
        self.assertGreater(len(commands), 20)
        never = (r"compose\b.*\b(down|rm|stop|kill)\b", r"docker (container )?(stop|kill|rm|restart)\b.*\bgluetun(?!-check)",
                 r"docker (system|container|volume) prune",
                 r"compose\b.*\b(up|create|restart)\b", r"docker (container )?(run|create)\b.*--name[ =]gluetun(?!-check)")
        removed = r"wg0|lodestar-recovery(?!-)|/secrets(?!/(password|salt)\b)|\$\{?S(:\?)?\}?\"?(/\*?)?( |;|$)"
        return [line for command in commands for line in command.splitlines()
                if any(re.search(r, line) for r in never)
                or re.search(r"\b(rm|mv|shred|truncate)\b", line) and re.search(removed, line)]

    def test_no_command_in_it_takes_the_connection_away(self):
        self.assertEqual(self.lines_that_take_it_away(), [])

    def test_the_guard_would_catch_the_old_clean_ups(self):
        for line in ('docker compose -f "$S/compose.yaml" --project-directory "$S" --profile block down', 'docker stop -t 10 gluetun',
                     'rm -rf -- "${S:?}/data" "${S:?}/secrets" "${LT:?}"', "rm -rf /opt/lodestar-recovery", 'rm -rf "$S"',
                     'docker compose -f "$S/compose.yaml" up -d --force-recreate gluetun', "docker run -d --name gluetun x"):
            sheet, self.SHEET = self.SHEET, f"```sh\n{line}\n```\n" + "`x`\n" * 30
            try:
                self.assertTrue(self.lines_that_take_it_away(), line)
            finally:
                self.SHEET = sheet

    def start_again(self, healthy_at):
        """The sheet's line that starts a VPN container that is down, run as written. It reads healthy
        from look `healthy_at` on (0: never). What it prints, and the calls it made."""
        line, = re.findall(r"(?m)^ *(docker start gluetun;.*)$", self.SHEET)
        with tempfile.TemporaryDirectory() as temp:
            calls = Path(temp) / "calls"
            calls.touch()
            # Like Docker's, the start prints the name.
            stubs = {"docker": f"""[ "$1" = inspect ] || exec echo gluetun
n=$(grep -c "^docker inspect" "{calls}"); [ {healthy_at} -gt 0 ] && [ "$n" -ge {healthy_at} ] && echo healthy || echo starting""", "sleep": ""}
            for name, body in stubs.items():
                path = Path(temp) / name
                path.write_text(f'#!/bin/sh\necho "{name} $*" >> "{calls}"\n{body}\n')
                path.chmod(0o755)
            done = subprocess.run(["bash", "-c", line], env={"PATH": f"{temp}:/usr/bin:/bin"}, capture_output=True, text=True, timeout=60)
            self.assertEqual(done.stderr, "")
            return done.stdout.splitlines(), calls.read_text().splitlines()

    def test_a_vpn_container_that_is_down_is_started_and_gets_5_minutes(self):
        look = "docker inspect -f {{.State.Health.Status}} gluetun"
        for healthy_at, looks in ((1, 1), (30, 30), (0, 30)):
            with self.subTest(healthy_at=healthy_at):
                out, calls = self.start_again(healthy_at)
                self.assertEqual(out, ["gluetun", "up again"] if healthy_at else ["gluetun"])
                self.assertEqual(calls[0], "docker start gluetun")
                self.assertEqual([c for c in calls[1:] if c != "sleep 10"], [look] * looks)  # and nothing else
                self.assertEqual(calls.count("sleep 10"), looks - 1 if healthy_at else 30)  # 5 minutes at most

    def test_the_owner_is_asked_only_when_the_connection_is_lost(self):
        lost = self.SHEET.index(self.LOST)
        self.assertLess(self.SHEET.index("docker start gluetun"), lost)  # a reboot alone isn't a loss
        self.assertGreater(self.SHEET.index("/infra/dev-vm/pia-login.sh --run-dir"), lost)
        self.assertLess(self.SHEET.index(self.UP), lost)
        self.assertIn("S=/opt/lodestar-recovery ", self.SHEET)


class RecoverySheetTests(SheetTests):
    SHEET = (HERE.parents[2] / "docs/operations/imports/pilots/recovery/README.md").read_text()
    UP = 'go to "The end of step 4"'


class CandidateSheetTests(SheetTests):
    SHEET = (HERE.parents[2] / "docs/operations/v1-testerbox/crawl.md").read_text()
    test_the_owner_is_asked_only_when_the_connection_is_lost = None  # its sheet has no login

    def test_a_vpn_container_that_is_down_is_started_before_the_sheet_stops(self):
        step = self.SHEET.split("\n## Step 1:")[1].split("\n## ")[0]
        places = [step.index(text) for text in ("docker inspect -f '{{.State.Health.Status}}' gluetun", "**Stop if** a line differs",
                                                "**One exception: if only the `gluetun` line differs, start it first.**",
                                                "\ndocker start gluetun;", "**With no `up again`, stop**", "pause.sh")]
        self.assertEqual(places, sorted(places))

    def test_it_sends_nobody_to_the_other_sheets_commands(self):
        links = re.findall(r"\]\(\.\./crawler-qual/[^)]*\)", self.SHEET)
        self.assertEqual(links, ["](../crawler-qual/README.md#rules)"])
        self.assertNotIn("/opt/lodestar-qual-report/names", self.SHEET)


class ChangeListTests(unittest.TestCase):
    def test_only_crawl_path_changes_after_the_qualified_commit_are_listed(self):
        with tempfile.TemporaryDirectory() as temp:
            def git(*argv):
                return subprocess.run(["git", "-C", temp, "-c", "user.name=t", "-c", "user.email=t@example.invalid", *argv],
                                      check=True, capture_output=True, text=True).stdout.strip()

            def commit(path, subject):
                file = Path(temp) / path
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text(subject)
                git("add", "-A")
                git("commit", "-q", "--no-gpg-sign", "-m", subject)
                return git("rev-parse", "HEAD")

            def run(*argv):
                out = io.StringIO()
                with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
                    code = crawl_changes.main([*argv, "--repo", temp])
                return code, out.getvalue()
            git("init", "-q")
            first = commit("crates/dht/src/a.rs", "one")
            harmless = commit("web/a.ts", "two")
            commit("crates/dht/tests/a.rs", "three")
            self.assertEqual(run(first, "HEAD"), (0, "nothing changed on the crawl path\n"))
            commit("crates/store/src/b.rs", "four")
            commit("Cargo.lock", "five")
            code, text = run(first, "HEAD")
            self.assertEqual(code, 3)
            for want, there in (("four", True), ("five", True), ("crates/store/src/b.rs", True), ("two", False), ("three", False)):
                self.assertEqual(want in text, there, want)
            self.assertEqual(run("HEAD", first)[0], 1)  # the wrong way round
            self.assertEqual(run("0" * 40, "HEAD")[0], 1)
            self.assertEqual(run(harmless, "HEAD")[0], 3)

    def test_every_crate_the_crawl_path_is_built_from_is_listed(self):
        crates = {p.name for p in (HERE.parents[2] / "crates").iterdir()}
        found, left = set(), {"dht", "peer-wire", "utp", "pipeline", "store", "search"}
        while left:  # what they use, and what that uses
            crate = left.pop()
            found.add(crate)
            text = (HERE.parents[2] / "crates" / crate / "Cargo.toml").read_text().split("\n[dev-dependencies]")[0]
            left |= ({n for n in re.findall(r"^(?:lodestar-)?([a-z-]+)(?:\.workspace)? *=", text, re.M)} & crates) - found
        self.assertIn("sources-feeds", found)
        self.assertEqual({"crates/" + n for n in found} - set(crawl_changes.PATHS), set())

    def test_every_listed_path_exists(self):
        for path in crawl_changes.PATHS:
            self.assertTrue((HERE.parents[2] / path).exists(), path)


SHA = "a" * 40
STUBS = {
    "docker": r"""
echo "docker $*" >>"$S/log"
if [ -e "$S/collect-args" ] && [ -n "$DOCKER_DEAD" ]; then echo "failed to connect to the docker API at unix:///var/run/docker.sock: connect: no such file or directory" >&2; exit 1; fi
case "$*" in
  "image inspect"*) echo "${LABEL:-$SHA}" ;;
  *"{{.Id}} {{.State.Health.Status}}"*) [ -e "$S/up" ] && echo "${GLUETUN_AFTER:-gid} healthy" || echo "gid ${GLUETUN:-healthy}" ;;
  "run -d"*) echo "$*" | grep -o 'LODESTAR_[A-Z_]*=[a-z:0-9]*' | sort >"$S/env"; : >"$S/up" ;;
  *IPAddress*) echo 192.0.2.77 ;;
  *ExitCode*OOMKilled*) echo "${ENDED:-0|false|2026-11-04T07:05:00.123456789Z|$(printf 'a%.0s' {1..64}):2026-11-03T06:00:00.5Z}" ;;
  *ExitCode*) echo 0 ;;
  *"{{.State.Running}}"*" gluetun") [ -n "$CONNECTED" ] || [ -e "$S/up" ] && echo true || echo false ;;
  *"{{.State.Running}}"*) [ -e "$S/up" ] && echo true || echo false ;;
  *"{{.State.Pid}}"*) echo 7 ;;
  *"{{.Image}} {{.HostConfig.NetworkMode}}"*) echo "${COMPOSED:-$IMAGE} container:gid" ;;
  *NetworkMode*) echo "container:${PARENT:-gid}" ;;
  *"{{.Id}}"*) echo gid ;;
  *"--no-start"*) [ -z "$NO_COMPOSE" ] ;exit ;;
  compose*up*) env | grep '^LODESTAR_' | sort >"$S/env"; ls -A "$STACK/data" >"$S/data-at-start"; : >"$S/up" ;;
  "stop -t"*lodestar) [ -n "$WONT_STOP" ] || rm -f "$S/up" ;;
  "kill lodestar") [ -n "$WONT_DIE" ] || rm -f "$S/up" ;;
  logs*) echo "open the page and enter setup token AAAA-BBBB-CCCC-DDDD" ;;
esac
exit 0""",
    "iptables": r"""
t=filter; [ "$1" = -t ] && { t=$2; shift 2; }
f=$S/ipt-$t-$2; touch "$f"; op=$1; chain=$2; shift 2
case $op in
  -S) sed "s/^/-A $chain /" "$f" ;;
  -I) shift; { echo "$*"; cat "$f"; } >"$f.n"; mv "$f.n" "$f"; echo "guard on" >>"$S/log" ;;
  -C) [ -z "$GUARD_LOST" ] && grep -Fxq -- "$*" "$f" ;;
  -D) [ -n "$GUARD_STUCK" ] && [ -e "$S/collect-args" ] && exit 1; n=$(grep -Fxn -- "$*" "$f" | head -n 1 | cut -d: -f1); [ -n "$n" ] && sed -i "${n}d" "$f"; echo "guard off" >>"$S/log" ;;
esac""",
    "curl": r"""
case "$*" in
  *healthz*) [ -z "$NEVER_WELL" ] && [ -e "$S/up" ] && printf 200 || printf 000 ;;
  *legal/notice*) sleep "${SLOW_SETUP:-0}"; printf '{"version":%s}' "${SERVED:-3}" ;;
  *api/v1/setup*) cat >"$S/setup"; echo setup >>"$S/log"
    printf 'HTTP/1.1 %s OK\r\nset-cookie: lodestar_session=abc; HttpOnly\r\n\r\n{"page_value":"pv"}' "${SETUP:-200}" ;;
  *api/v1/crawler/start*) { cat; echo "$*"; } >"$S/crawl-start"; echo "crawl started" >>"$S/log"; printf "${CRAWL_START:-200}" ;;
  *api/v1/crawler) cat >"$S/crawler-asked"; printf '{"state":"%s"}' "${CRAWLER:-running}" ;;
esac""",
    "systemctl": 'case "$*" in *cr-qual-backstop*) echo "${BACKSTOP:-active}" ;; *) echo "${TIMERS:-inactive}" ;; esac', "timedatectl": 'echo "${CLOCK:-yes}"',
    "ip": 'echo "1.1.1.1 via 192.0.2.1 dev eth9 src 192.0.2.2 uid 0"',
    "df": 'case "$*" in *avail*) printf "Avail\n%sG\n" "${FREE:-500}" ;; *) printf "Filesystem\n/dev/sdz1\n" ;; esac',
    "stat": 'case "$*" in *"%U %a"*) echo "root ${WG_MODE:-600}" ;; *) exec "$REAL_STAT" "$@" ;; esac',
}
LEAK_STUB = r"""n=$(cat "$S/leaks" 2>/dev/null || echo 0); n=$((n + 1)); echo $n >"$S/leaks"; echo "leak test $n" >>"$S/log"
[ -e "$S/up" ] && echo "leak test while crawling" >>"$S/log"
v=LEAK$n; case ${!v:-ok} in
  ok) echo "ok leak_test" ;;
  handshake) echo "fail wireguard_handshake_never_completed"; echo "fail leak_test"; exit 1 ;;
  *) echo "fail no_egress_captured_down"; echo "fail leak_test"; exit 1 ;;
esac"""
COLLECT_STUB = r"""import json, os, sys, time
s, root = os.environ["S"], sys.argv[sys.argv.index("--root") + 1]
open(s + "/collect-args", "w").write("\n".join(sys.argv[1:]))
os.mkdir(root)
json.dump({"network": {"gluetun_network_parent": os.environ.get("PARENTED", "yes") == "yes"}, "config": {"config_file": "absent"},
           "clock": {"ntp_start": {"synchronized": True, "offset_seconds": 0.01}}}, open(root + "/run.json", "w"))
open(root + "/samples.jsonl", "w").write("{}\n")
open(s + "/log", "a").write("collector\n")
if os.environ.get("HUNG_COLLECTOR"):
    import signal
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    time.sleep(100)
end = time.monotonic() + 60
while time.monotonic() < end and not os.path.exists(root + "/stop.request") and os.environ.get("STOP", "none") != "none" \
        and not (os.environ["STOP"].startswith("lodestar") or not os.path.exists(s + "/up")):
    time.sleep(0.05)
if os.environ.get("STOP", "").startswith("lodestar"):
    time.sleep(1)  # it records the failure by itself, and nothing hurries it
    open(s + "/log", "a").write("collector was hurried\n" if os.path.exists(root + "/stop.request") else "")
open(s + "/log", "a").write("collector ended, lodestar " + ("up" if os.path.exists(s + "/up") else "down") + "\n")
"""
WATCH_STUB = r"""import json, os, sys, time
if sys.argv[1] in ("env", "qualified"):
    sys.path.insert(0, os.environ["REAL"])
    import watch
    if sys.argv[1] == "qualified":
        sys.exit(watch.main(sys.argv[1:]))
    print("\n".join(watch.settings(sys.argv[2])))
    sys.exit()
if sys.argv[1] in ("probe", "early"):
    open(os.environ["S"] + "/log", "a").write(sys.argv[1] + "\n")
    sys.exit(int(os.environ.get(sys.argv[1].upper(), "0")))
out, stop = sys.argv[sys.argv.index("--out") + 1], os.environ.get("STOP", "none")
end = time.monotonic() + 30
while time.monotonic() < end and not os.path.exists(os.environ["S"] + "/collect-args"):
    time.sleep(0.05)
while os.environ.get("HANG") and time.monotonic() < end:
    time.sleep(0.05)
json.dump({"stop": None if stop == "none" else stop}, open(out + "/watch.json", "w"))
"""
VERDICT_STUB = """import json, os, sys
if os.path.basename(sys.argv[1]) == "check":
    os.mkdir(sys.argv[3])
    json.dump(json.loads(os.environ["REPORTED"]), open(sys.argv[3] + "/verdict.json", "w"))
open(os.environ["S"] + "/log", "a").write("verdict\\n")
if os.path.basename(sys.argv[1]) != "check":
    os.mkdir(sys.argv[3])
    open(sys.argv[3] + "/verdict.md", "w").close()
    said = os.environ.get("SAID") or {"0": "PASS", "3": "FAIL", "4": "NO VERDICT"}.get(os.environ.get("VERDICT", "0"))
    json.dump({"verdict": said}, open(sys.argv[3] + "/verdict.json", "w"))
print("PASS")
sys.exit(int(os.environ.get("VERDICT", "0")))
"""


class ScriptTests(unittest.TestCase):
    """qual.sh's order of work, from a small clone of its own, with every tool it calls stubbed."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tmp = Path(temp.name)
        self.stack, self.report, self.s = self.tmp / "stack", self.tmp / "report", self.tmp / "s"
        root, vm = self.tmp / "clone", self.tmp / "clone/infra/fleet/steps/vm"
        tools = root / "docs/soak/tools"
        for d in (self.stack / "secrets", self.report, self.s, self.tmp / "bin", self.tmp / "proc/7/ns", vm, tools / "cr_qual",
                  tools / "linux"):
            d.mkdir(parents=True)
        (self.tmp / "proc/7/ns/net").write_text("")
        real_vm = HERE.parents[2] / "infra/fleet/steps/vm"
        for name in ("block-lib.sh", "compose.yaml"):
            shutil.copy(real_vm / name, vm / name)
        (vm / "leak-test.sh").write_text(LEAK_STUB)
        self.script = Path(shutil.copy(HERE / "cr_qual/qual.sh", tools / "cr_qual/qual.sh"))
        (tools / "cr_qual/watch.py").write_text(WATCH_STUB)
        (tools / "cr_qual/verdict.py").write_text(VERDICT_STUB)
        (tools / "linux/collect.py").write_text(COLLECT_STUB)
        (tools / "linux/host_samples.py").write_text("import time\ntime.sleep(60)\n")
        for argv in (["init", "-q"], ["add", "-A"], ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit",
                                                     "-q", "--no-gpg-sign", "-m", "t"]):
            subprocess.run(["git", "-C", str(root), *argv], check=True)
        self.root = root
        for name in ("block-lib.sh", "compose.yaml", "leak-test.sh"):
            shutil.copy(vm / name, self.stack / name)
        (self.stack / "secrets/wg0.conf").write_text("[Peer]\nEndpoint = 198.51.100.9:1337\n")
        for name, body in STUBS.items():
            (self.tmp / "bin" / name).write_text("#!/usr/bin/env bash\n" + body + "\n")
            (self.tmp / "bin" / name).chmod(0o755)
        (self.tmp / "paused").write_text("")
        tools = subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True, check=True).stdout.strip()
        self.checked = f"G-cr-qual-1 balanced sha256:{IMAGE} {SHA} 3 {tools}\n"
        (self.report / "checked").write_text(self.checked)

    def environment(self, env):
        return {"PATH": f"{self.tmp / 'bin'}:{os.environ['PATH']}", "HOME": str(self.tmp), "S": str(self.s), "SHA": SHA,
                "STACK": str(self.stack), "REAL_STAT": shutil.which("stat"), "DATA_UID": str(os.getuid()),
                "PROC_ROOT": str(self.tmp / "proc"), "QUAL_PAUSED": str(self.tmp / "paused"), "REAL": str(HERE / "cr_qual"),
                "PYTHONDONTWRITEBYTECODE": "1", "QUAL_STOP_WAIT": "4",
                "QUAL_TERM_WAIT": "1", "QUAL_COLLECTOR_WAIT": "2", "IMAGE": "sha256:" + IMAGE, "LODESTAR_DHT_UTP": "false", **env}

    def argv(self, *mode, entry="G-cr-qual-1", preset="balanced"):
        return ["bash", str(self.script), *mode, str(self.stack), str(self.report), entry, preset, "sha256:" + IMAGE, SHA, "3"]

    def run_it(self, *mode, entry="G-cr-qual-1", preset="balanced", **env):
        if preset == "aggressive":
            (self.report / "checked").write_text(self.checked.replace("balanced", preset))
        done = subprocess.run(self.argv(*mode, entry=entry, preset=preset), env=self.environment(env), capture_output=True,
                              text=True, timeout=100)
        self.log = (self.s / "log").read_text().splitlines() if (self.s / "log").exists() else []
        self.assertNotIn("leak test while crawling", self.log)
        for hidden in (str(self.tmp), "198.51.100.9", "1337", "AAAA"):
            self.assertNotIn(hidden, done.stdout)
        return done.returncode, done.stdout.splitlines()

    def assertCleanedUp(self):
        self.assertFalse((self.s / "up").exists(), "Lodestar left running")
        for rules in self.s.glob("ipt-*"):
            self.assertEqual(rules.read_text(), "", "the guard was left on")

    def order(self, *wanted):
        at = [next(i for i, l in enumerate(self.log) if w in l) for w in wanted]
        self.assertEqual(at, sorted(at), self.log)

    def test_a_whole_run_in_order(self):
        code, out = self.run_it()
        self.assertEqual((code, [l for l in out if l.startswith("fail")]), (0, []), (self.report / "errors.log").read_text())
        self.order("leak test 1", "guard on", "--profile block up", "setup", "crawl started", "collector", "docker stop -t 60 lodestar", "guard off",
                   "leak test 2", "verdict")
        self.assertCleanedUp()
        self.assertEqual((self.s / "data-at-start").read_text(), "")
        qual = json.loads((self.report / "qual.json").read_text())
        self.assertIsNotNone(verdict.check_qual(qual))
        self.assertEqual((qual["commit"], qual["image_id"], qual["entry_id"], qual["notice_version"]),
                         (SHA, "sha256:" + IMAGE, "G-cr-qual-1", 3))
        self.assertEqual(out[-1], "PASS")
        up = next(l for l in self.log if "--profile block up" in l)
        for flag in ("--pull never", "--no-deps"):  # the local image, beside the gluetun that was tested
            self.assertIn(flag, up)
        for secret in (self.stack / "secrets/password", self.stack / "secrets/salt", self.report / "errors.log"):
            self.assertEqual(secret.stat().st_mode & 0o077, 0, secret.name)

    def test_the_question_about_a_vpn_is_answered(self):
        self.run_it()
        sent = (self.s / "crawl-start").read_text()
        self.assertIn('header = "Cookie: lodestar_session=abc"\nheader = "X-Lodestar-Page: pv"\n', sent)
        self.assertNotIn("abc", sent.splitlines()[-1])  # never an argument
        self.assertIn('{"vpn":false}', sent.splitlines()[-1])
        for answer, passes in (("404", True), ("401", False), ("000", False)):  # 404: a version that doesn't ask
            with self.subTest(answer=answer):
                self.setUp()
                _, out = self.run_it(CRAWL_START=answer)
                self.assertEqual("fail crawl_started" not in out, passes, out)
                self.assertEqual("ok crawler_running" in out, passes, out)
                self.assertEqual(out[-1] == "PASS", passes, out)
                self.assertCleanedUp()

    def test_a_crawler_that_isnt_running_stops_the_run_whatever_the_answer_said(self):
        self.run_it()
        self.assertIn('header = "Cookie: lodestar_session=abc"', (self.s / "crawler-asked").read_text())
        for answer in ("200", "404"):
            for state in ("waiting", "paused", "vpn_down", "null"):
                with self.subTest(answer=answer, state=state):
                    self.setUp()
                    _, out = self.run_it(CRAWL_START=answer, CRAWLER=state, QUAL_CRAWL_WAIT="1")
                    self.assertIn("fail crawler_running", out)
                    self.assertFalse(any("collector" in l for l in self.log), self.log)
                    self.assertCleanedUp()

    def test_lodestar_gets_exactly_the_settings_under_test(self):
        for preset in ("balanced", "aggressive"):
            with self.subTest(preset=preset):
                self.setUp()
                self.run_it(preset=preset)
                got = set((self.s / "env").read_text().split())  # LODESTAR_DHT_UTP=false in the caller's shell is gone
                self.assertEqual(got, set(watching.settings(preset)) | {
                    "LODESTAR_IMAGE=sha256:" + IMAGE, "LODESTAR_GLUETUN_RESTART=no"})

    def candidate(self, *mode, preset="balanced", had="balanced", **env):
        report = self.tmp / "qualification"
        if not report.exists():
            shutil.copytree(CandidateTests.qualification(self, had), report)
        full = json.dumps(verdict.qualified(report), sort_keys=True, separators=(",", ":"))
        (self.report / "checked").write_text(self.checked.replace("G-cr-qual-1", CRAWL).rstrip("\n") + f" {full}\n")
        self.argv = lambda *m, entry, preset: [*ScriptTests.argv(self, *m, entry=entry, preset=preset), str(report)]
        return self.run_it(*mode, entry=CRAWL, preset=preset, **env)

    n = 0  # CandidateTests.qualification counts its folders

    def test_the_candidate_gets_no_crawler_setting_at_all(self):
        code, out = self.candidate()
        self.assertEqual((code, [l for l in out if l.startswith("fail")]), (0, []), (self.report / "errors.log").read_text())
        self.assertEqual(set((self.s / "env").read_text().split()), {"LODESTAR_IMAGE=sha256:" + IMAGE, "LODESTAR_GLUETUN_RESTART=no"})
        qual = verdict.check_qual(json.loads((self.report / "qual.json").read_text()))
        self.assertEqual((qual["entry_id"], qual["qualified"]["entry_id"]), (CRAWL, "G-cr-qual-2"))
        args = watching.collect.build_parser().parse_args((self.s / "collect-args").read_text().splitlines())
        self.assertEqual((args.intensity, args.rehearsal, args.tail_hours), ("balanced", False, 0))

    def test_the_candidates_dry_run_gets_none_either(self):
        (self.report / "checked").unlink()
        self.argv = None
        code, out = self.candidate_check()
        self.assertEqual((code, out[-1]), (0, "ok check"), (self.report / "errors.log").read_text())
        self.assertEqual((self.s / "env").read_text().split(), ["LODESTAR_SCRAPE_ENABLED=false"])
        self.assertIn(f"{CRAWL} balanced ", (self.report / "checked").read_text())
        self.assertIn('"entry_id":"G-cr-qual-2"', (self.report / "checked").read_text())

    def candidate_check(self):
        report = CandidateTests.qualification(self)
        self.argv = lambda *m, entry, preset: [*ScriptTests.argv(self, *m, entry=entry, preset=preset), str(report)]
        return self.run_it("--check", entry=CRAWL, VERDICT="4", REPORTED=json.dumps(self.REPORTED))

    def test_only_the_stack_may_hold_the_port_already(self):
        """Its VPN connection stays up between runs, and gluetun has the port with it."""
        server = http.server.HTTPServer(("127.0.0.1", 8090), http.server.BaseHTTPRequestHandler)
        self.addCleanup(server.server_close)
        self.assertEqual(self.check(), (1, ["ok preflight", "fail port_free"]))
        self.setUp()
        self.assertEqual(self.check(CONNECTED="1")[1][-1], "ok check")  # the VPN container has it
        self.setUp()
        (self.report / "checked").unlink()
        self.assertEqual(self.candidate_check()[1][-1], "ok check")

    def test_a_candidate_needs_a_qualification_that_passed_with_its_preset(self):
        self.assertEqual(self.run_it(entry=CRAWL), (1, ["fail args_valid"]))  # none named
        whole = self.argv
        self.argv = lambda *m, **kw: [*whole(*m, **kw), str(self.tmp)]
        self.assertEqual(self.run_it(), (1, ["fail args_valid"]))  # and none for a qualification run
        self.assertEqual(self.run_it(entry=CRAWL), (1, ["fail qualified"]))  # a folder that is none
        self.assertEqual(self.candidate(had="aggressive"), (1, ["fail qualified_preset"]))
        self.assertFalse((self.s / "up").exists())

    def test_the_real_collector_takes_the_arguments(self):
        self.run_it(preset="aggressive")
        args = watching.collect.build_parser().parse_args((self.s / "collect-args").read_text().splitlines())
        placed, _ = watching.collect.parse_round1(args)
        self.assertEqual({k: placed[k] for k in ("round", "attempt", "day")}, verdict.PLACEMENT)
        self.assertEqual((placed["arm"], args.intensity, args.run_kind, args.stop, args.rehearsal),
                         (verdict.ARM["aggressive"], "aggressive", "comb", False, False))
        watching.collect.resolve_defaults(args)
        self.assertEqual((args.warmup_minutes, args.baseline_hours, args.tail_hours), (60, 24, 12))
        checklist = watching.collect.parse_checklist(args.checklist, args.next_run)
        watching.collect.check_docker_checklist("docker", checklist)
        watching.collect.check_checklist_complete("docker", checklist)

    def test_nothing_crawls_unless_the_first_leak_test_passes(self):
        for how in ("leak", "handshake"):
            self.setUp()
            code, out = self.run_it(LEAK1=how)
            self.assertEqual((code, out[-1]), (1, "fail leak1"))
            self.assertFalse(any("up -d" in l for l in self.log))

    def test_a_vpn_stop_ends_the_crawl_before_the_collector(self):
        self.run_it(STOP="vpn_silent", VERDICT="4")
        self.order("docker stop -t 60 lodestar", "collector ended, lodestar down", "leak test 2", "verdict")
        self.assertCleanedUp()

    def test_a_symptom_or_a_stop_on_purpose_ends_the_collector_first(self):
        for stop in ("scrape_failed", "stopped_by_hand"):
            self.setUp()
            code, _ = self.run_it(STOP=stop, VERDICT="4")
            self.assertEqual(code, 4)
            self.order("collector ended, lodestar up", "docker stop -t 60 lodestar", "verdict")

    def test_a_rate_that_cant_pass_ends_the_run_in_the_ordinary_way(self):
        for stop in sorted(verdict.EARLY_STOPS):
            self.setUp()
            code, out = self.run_it(STOP=stop, VERDICT="3")
            self.assertEqual((code, [l for l in out if l.startswith("fail")]), (3, []))
            self.order("collector ended, lodestar up", "docker stop -t 60 lodestar", "guard off", "leak test 2", "verdict")
            self.assertCleanedUp()

    def test_lodestars_own_failure_is_left_for_the_collector_to_see(self):
        code, _ = self.run_it(STOP="lodestar_exited", VERDICT="3")
        self.assertEqual(code, 3)
        self.order("collector ended, lodestar up", "docker stop -t 60 lodestar", "verdict")
        self.assertNotIn("collector was hurried", self.log)

    def test_a_docker_that_doesnt_answer_never_reads_as_a_stopped_lodestar(self):
        code, out = self.run_it(STOP="watch_error", DOCKER_DEAD="1")
        self.assertEqual((code, out[-2:]), (1, ["fail lodestar_stopped", "fail guard_kept"]))
        self.assertNotIn("ok lodestar_stopped", out)
        self.assertNotIn("leak test 2", self.log)
        self.assertNotIn("guard off", self.log)
        self.assertIn("docker stop -t 10 gluetun", self.log)

    def test_a_lodestar_that_wont_stop_is_killed_and_one_that_wont_die_is_reported(self):
        code, out = self.run_it(WONT_STOP="1")
        self.assertEqual((code, "ok lodestar_stopped" in out), (0, True))
        self.assertIn("docker kill lodestar", self.log)
        self.setUp()
        code, out = self.run_it(WONT_STOP="1", WONT_DIE="1", STOP="lodestar_hung")
        self.assertEqual((code, out[-2:]), (1, ["fail lodestar_stopped", "fail guard_kept"]))

    def test_a_start_that_would_void_the_run_ends_it_at_once(self):
        code, out = self.run_it(PARENTED="no")
        self.assertEqual((code, "fail good_start" in out, "ok crawling" in out), (1, True, False))
        self.assertCleanedUp()
        self.assertNotIn("verdict", self.log)

    def test_what_a_good_start_needs_is_what_the_verdict_reads(self):
        program = re.search(r"^GOOD_START='(.*?)'$", (HERE / "cr_qual/qual.sh").read_text(), re.S | re.M)[1]
        Sim(hours=1, hour_s=120, warm_min=1, rehearsal=True).write(self.tmp / "run")
        doc = json.loads((self.tmp / "run/run.json").read_text())

        def good(d):
            return subprocess.run(["jq", "-e", program], input=json.dumps(d), text=True, capture_output=True).returncode == 0
        self.assertTrue(good(doc))
        for path, value in ((("clock", "ntp_start", "synchronized"), False), (("clock", "ntp_start", "offset_seconds"), None),
                            (("network", "gluetun_network_parent"), False), (("config", "config_file"), "unknown"),
                            (("config", "unknown_switch_env"), ["LODESTAR_DHT_NEW"])):
            changed = copy.deepcopy(doc)
            at = changed
            for key in path[:-1]:
                at = at[key]
            at[path[-1]] = value
            self.assertFalse(good(changed), path)

    def test_a_hung_collector_never_keeps_lodestar_crawling(self):
        code, _ = self.run_it(HUNG_COLLECTOR="1", STOP="collector_lost", VERDICT="4")
        self.assertEqual(code, 4)
        self.order("docker stop -t 60 lodestar", "leak test 2", "verdict")
        self.assertNotIn("collector ended", " ".join(self.log))
        self.assertCleanedUp()

    def test_the_end_and_the_run_never_work_at_once(self):
        (self.report / "qual.json").write_text("{}")
        with (self.report / "lock").open("w") as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            for mode in ("--end", "--check"):
                self.assertEqual(self.run_it(mode), (1, ["fail already_running"]))
            self.assertEqual(self.run_it(), (1, ["fail already_running"]))
        self.assertEqual(self.log, [])

    def test_the_end_alone_needs_a_run(self):
        self.assertEqual(self.run_it("--end"), (1, ["fail run_started"]))

    def test_a_guard_that_doesnt_hold_stops_it_before_the_crawl(self):
        code, out = self.run_it(GUARD_LOST="1")
        self.assertEqual((code, "fail guard_held" in out), (1, True))
        self.assertFalse(any("up -d" in l for l in self.log))
        self.assertCleanedUp()

    def test_a_folder_that_isnt_empty_when_its_made_stops_it(self):
        lib = self.root / "infra/fleet/steps/vm/block-lib.sh"
        lib.write_text(lib.read_text() + '\ndata_dirs_ready() { mkdir -p "$STACK/data" "$STACK/witness" && : >"$STACK/data/old.db"; }\n')
        shutil.copy(lib, self.stack / "block-lib.sh")
        subprocess.run(["git", "-C", str(self.root), "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit",
                        "-qa", "--no-gpg-sign", "-m", "t"], check=True)
        tools = subprocess.run(["git", "-C", str(self.root), "rev-parse", "HEAD"], capture_output=True, text=True, check=True)
        (self.report / "checked").write_text(self.checked.rsplit(" ", 1)[0] + " " + tools.stdout)
        code, out = self.run_it()
        self.assertEqual((code, "fail folder_empty" in out), (1, True), out)
        self.assertFalse(any("up -d" in l for l in self.log))
        self.assertCleanedUp()

    def test_a_start_too_slow_for_the_first_reading_ends_the_run(self):
        code, out = self.run_it(QUAL_START_LIMIT="2", SLOW_SETUP="3")
        self.assertEqual((code, "fail started_in_time" in out), (1, True), out)
        self.assertNotIn("collector", self.log)
        self.assertCleanedUp()
        self.setUp()
        code, out = self.run_it(QUAL_START_LIMIT="3", NEVER_WELL="1")
        self.assertEqual((code, "fail lodestar_healthy" in out), (1, True), out)
        self.assertCleanedUp()

    def test_a_guard_left_on_is_reported(self):
        _, out = self.run_it(GUARD_STUCK="1")
        self.assertIn("fail guard_released", out)
        self.assertNotIn("ok guard_released", out)

    def test_a_tunnel_or_network_that_isnt_as_tested_stops_it(self):
        for env, want in (({"GLUETUN": "unhealthy"}, "gluetun_healthy"), ({"GLUETUN_AFTER": "other"}, "gluetun_kept"),
                          ({"PARENT": "other"}, "network_parent"), ({"WG_MODE": "644"}, "vpn_file")):
            with self.subTest(want=want):
                self.setUp()
                code, out = self.run_it(**env)
                self.assertEqual((code, "fail " + want in out), (1, True), out)
                self.assertNotIn("collector", self.log)
                self.assertCleanedUp()

    def test_the_end_alone_takes_up_a_cut_off_leak_test_and_never_replaces_a_finished_one(self):
        for text, again in (("ok endpoint_blocked\n", 1), ("", 1),
                            ("ok endpoint_blocked\nfail no_egress_captured_down\n", 0), (LEAK_OK, 0)):
            with self.subTest(text=text):
                self.setUp()
                (self.report / "qual.json").write_text("{}")
                (self.report / "leak2.log").write_text(text)
                code, _ = self.run_it("--end", VERDICT="4")
                self.assertEqual((code, sum("leak test" in l for l in self.log)), (4, again))
                self.assertEqual(len(list(self.report.glob("leak2.log.cut-*"))), again)
        self.assertEqual(self.run_it("--end")[1][-1], "fail end_fresh")  # there's a verdict already

    def test_the_end_record_says_how_lodestar_ended_and_which_logs_are_this_runs(self):
        self.run_it(LEAK2="handshake")
        end = json.loads((self.report / "end.json").read_text())
        self.assertIsNotNone(verdict.check_end(end))
        self.assertEqual((end["exit_code"], end["oom_killed"], end["entry_id"]), (0, False, "G-cr-qual-1"))
        self.assertEqual(end["process_identity"], "a" * 64 + ":2026-11-03T06:00:00.5Z")
        self.assertEqual(end["leak_logs"], {n: hashlib.sha256((self.report / n).read_bytes()).hexdigest()
                                            for n in ("leak1.log", "leak2.log", "leak2-retest.log")})
        for said, want in (("137|true|2026-11-04T07:05:00Z|" + "b" * 64 + ":2026-11-03T06:00:00Z", (137, True)), ("nonsense", (None, False))):
            self.setUp()
            _, out = self.run_it(ENDED=said)
            end = verdict.check_end(json.loads((self.report / "end.json").read_text()))
            self.assertEqual((end["exit_code"], end["oom_killed"], "fail exit_code_read" in out), (*want, want[0] is None))

    def test_an_exit_code_counts_only_with_a_verdict_that_says_the_same(self):
        for code, said in (("0", "NO VERDICT"), ("3", "PASS"), ("1", "PASS"), ("2", "PASS")):
            self.setUp()
            self.assertEqual(self.run_it(VERDICT=code, SAID=said)[0], 1)

    def test_the_end_alone_takes_off_a_guard_that_was_left_on(self):
        (self.report / "qual.json").write_text("{}")
        (self.s / "ipt-filter-INPUT").write_text("-p udp -m comment --comment lodestar-leak-host -j DROP\n")
        self.assertIn("ok guard_released", self.run_it("--end")[1])
        self.assertCleanedUp()

    def test_the_end_alone_refuses_while_lodestar_runs_and_stops_nothing(self):
        (self.report / "qual.json").write_text("{}")
        (self.s / "up").write_text("")
        self.assertEqual(self.run_it("--end"), (1, ["fail lodestar_stopped"]))
        self.assertTrue((self.s / "up").exists())

    def test_only_a_failed_handshake_gets_one_retest(self):
        self.run_it(LEAK2="handshake")
        self.assertTrue((self.report / "leak2-retest.log").exists())
        self.assertEqual((self.s / "leaks").read_text().strip(), "3")
        self.setUp()
        self.run_it(LEAK2="leak")
        self.assertFalse((self.report / "leak2-retest.log").exists())
        self.assertIn("verdict", self.log)

    def test_another_notice_version_is_never_accepted(self):
        code, out = self.run_it(SERVED="4")
        self.assertEqual((code, "fail notice_version" in out), (1, True))
        self.assertFalse((self.s / "setup").exists())
        self.assertNotIn("collector", self.log)
        self.assertCleanedUp()

    def test_each_precondition_stops_it_before_anything_starts(self):
        cases = (({"FREE": "59"}, None, "disk_free"), ({"LABEL": "b" * 40}, None, "image_commit"),
                 ({"TIMERS": "active"}, None, "updates_paused"), ({"CLOCK": "no"}, None, "clock_synchronized"),
                 ({}, lambda: (self.tmp / "paused").unlink(), "bench_paused"),
                 ({"BACKSTOP": "inactive"}, None, "backstop_set"),
                 ({}, lambda: (self.report / "checked").unlink(), "check_passed"),
                 ({}, lambda: (self.report / "checked").write_text(self.checked.replace("fff", "eee")), "check_passed"),
                 ({}, lambda: (self.report / "checked").write_text(self.checked.replace("balanced", "aggressive")), "check_passed"),
                 ({}, lambda: (self.report / "checked").write_text(self.checked.replace("qual-1", "qual-2")), "check_passed"),
                 ({}, lambda: (self.report / "leak1.log").write_text(LEAK_OK), "run_fresh"),
                 ({}, lambda: (self.report / "backstop-fired").write_text(""), "backstop_not_fired"),
                 ({}, lambda: (self.stack / "data").mkdir(), "run_fresh"),
                 ({}, lambda: (self.report / "leak2.log").write_text(LEAK_OK), "run_fresh"),
                 ({}, lambda: (self.report / "leak2-retest.log").write_text(LEAK_OK), "run_fresh"),
                 ({}, lambda: (self.report / "end.json").write_text("{}"), "run_fresh"),
                 ({}, lambda: (self.stack / "leak-test.sh").write_text("exit 0"), "same_leak-test"),
                 ({}, lambda: (self.root / "docs/soak/tools/linux/collect.py").write_text(""), "tools_unchanged"),
                 ({}, lambda: (self.s / "up").write_text(""), "nothing_crawls"))
        for env, change, want in cases:
            with self.subTest(want=want):
                self.setUp()
                if change:
                    change()
                code, out = self.run_it(**env)
                self.assertEqual((code, out[-1]), (1, "fail " + want))
                self.assertFalse(any("up -d" in l or "leak test" in l for l in self.log))

    REPORTED = {"invalid": ["rehearsal", "segment_void"], "failed_checks": ["utp_evidence"], "lines": {}}

    def check(self, reported=None, **env):
        (self.report / "checked").unlink()
        return self.run_it("--check", **{"VERDICT": "4", "REPORTED": json.dumps(reported or self.REPORTED), **env})

    def test_the_dry_run_touches_no_vpn_no_guard_and_no_stack_data_and_cleans_up(self):
        code, out = self.check()
        self.assertEqual((code, out[-1]), (0, "ok check"), (self.report / "errors.log").read_text())
        self.assertFalse(any("leak test" in l or "guard on" in l for l in self.log))
        self.assertEqual((self.report / "checked").read_text(), self.checked)
        ups = [l for l in self.log if "compose" in l and " up " in l]
        self.assertEqual([l.split(" up ")[1] for l in ups], ["--no-start gluetun", "--no-start --pull never --no-deps lodestar"])
        self.assertTrue(all("-p cr-qual-check-" in l and str(self.report / "check/compose") in l for l in ups))
        self.assertTrue(any(l.endswith(" down") for l in self.log))
        self.assertFalse((self.stack / "data").exists() or (self.report / "qual.json").exists())
        self.assertTrue(any("network create --internal" in l for l in self.log))
        run = next(i for i, l in enumerate(self.log) if l.startswith("docker run -d --name cr-qual-check-"))
        self.assertEqual(self.log[run + 1], "probe")  # at once: the watch can begin in the second of the start
        self.assertTrue(any(l.startswith("docker rm -f cr-qual-check-") for l in self.log))
        self.assertTrue(any(l.startswith("docker network rm cr-qual-check-") for l in self.log))
        self.assertFalse((self.report / "check/secrets").exists() or (self.report / "check/data").exists())
        self.assertEqual(set((self.s / "env").read_text().split()),
                         set(watching.settings("balanced")) | {"LODESTAR_SCRAPE_ENABLED=false"})
        args = watching.collect.build_parser().parse_args((self.s / "collect-args").read_text().splitlines())
        self.assertEqual((args.rehearsal, args.tail_hours), (True, 1))

    def test_the_dry_run_fails_on_a_setting_not_in_effect_or_evidence_it_cant_read(self):
        """And says which, in fixed names only."""
        hidden = f"198.51.100.9 {self.tmp}"  # run_it looks for both in what's printed
        for change, said in (({"failed_checks": ["declared_switches", "utp_evidence"]}, ["saw check_verdict: declared_switches"]),
                             ({"invalid": ["rehearsal", "wrong_image", hidden]}, ["saw check_verdict: wrong_image"]),
                             ({"invalid": ["rehearsal", "settings_from_outside"]}, ["saw check_verdict: settings_from_outside"]),
                             ({"invalid": ["segment_void"]}, ["saw check_verdict: not_a_rehearsal"]),
                             ({"lines": None}, ["saw check_verdict: no_lines"]),
                             ({"invalid": None}, ["saw check_verdict: report_unreadable"]),
                             ({"invalid": ["rehearsal", "other_version", "settings_not_confirmed"], "failed_checks": [hidden],
                               "other_version": {"slots": [80.0, 96.0], "slots_expected": 128, "intervals_over_rate": 2}},
                              ["saw check_verdict: other_version settings_not_confirmed",
                               "saw other_version: slots 80 96, expected 128, intervals over the rate 2"]),
                             ({"invalid": ["rehearsal", "other_version"], "other_version": hidden}, ["saw check_verdict: other_version"])):
            with self.subTest(change=change):
                self.setUp()
                out = self.check({**self.REPORTED, **change})[1]
                self.assertEqual(out[out.index("ok check_collector") + 1:], [*said, "fail check_verdict"])
        self.setUp()
        self.assertEqual(self.check(VERDICT="3")[1][-2:], ["saw check_verdict: exit_3", "fail check_verdict"])
        self.setUp()
        self.assertEqual(self.check(SERVED="4")[0], 1)
        for env, want in (({"PROBE": "1"}, "check_watch"), ({"EARLY": "1"}, "check_early_stop"), ({"NO_COMPOSE": "1"}, "check_compose"),
                          ({"COMPOSED": "sha256:other"}, "check_compose")):
            self.setUp()
            self.assertEqual(self.check(**env)[1][-1], "fail " + want)
            self.assertFalse((self.report / "checked").exists())

    def asked(self, code, folder):
        """The dry run's own question about a verdict: (whether it's fine, what it says)."""
        script = (HERE / "cr_qual/qual.sh").read_text()
        part = script[script.index("CHECK_VERDICT='"):script.index("if [[ $mode == check ]]")]
        done = subprocess.run(["bash", "-c", part + 'check_verdict "$1" "$2"', "-", str(code), str(folder / "verdict.json")],
                              text=True, capture_output=True)
        return done.returncode == 0, done.stdout.splitlines()

    def test_the_dry_runs_question_fits_a_real_rehearsals_verdict(self):
        """With no network nothing is found or sent, and every setting still shows as in effect. The slots,
        the switches and what the gauge reads before the DHT's start are the product's own, read from its
        code: the 2026-12-28 dry run stopped on a first reading of 0, with nothing wrong."""
        node = (HERE.parents[2] / "crates/dht/src/node/mod.rs").read_text()
        config = (HERE.parents[2] / "crates/lodestar/src/config.rs").read_text()
        ledger = (HERE.parents[2] / "crates/dht/src/node/ledger.rs").read_text()
        most = int(re.search(r"pub const MAX_PEER_SLOTS: usize = (\d+);", node)[1])
        arms = dict(re.findall(r"Intensity::(\w+) => (\w+),", re.search(r"pub fn peer_slots.*?\n    }\n", node, re.S)[0]))
        before = float(re.search(r"slots_capacity: AtomicU64::new\((\d+)\)", ledger)[1])
        for name in watching.collect.SWITCH_ENV.values():
            self.assertIn(f'"{name}"', config)

        def rehearsal(preset, first=None, slots=None):
            sim = quiet_rehearsal(preset)
            sim.cap = float(arms[preset.title()].replace("MAX_PEER_SLOTS", str(most))) if slots is None else slots
            if first is not None:
                sim.edits.append((lambda e, i: i == 0, slots_read(first)))
            return sim

        cases = [(preset, rehearsal(preset, first), []) for preset in ("balanced", "aggressive") for first in (None, before)]
        cases += [("balanced", rehearsal("balanced", slots=80), [
            "saw check_verdict: other_version", "saw other_version: slots 80, expected 128, intervals over the rate 0"])]
        cases += [("balanced", rehearsal("balanced"), ["saw check_verdict: settings_not_confirmed declared_switches"])]
        cases[-1][1].effective["utp"] = False
        for n, (preset, sim, want) in enumerate(cases):
            with self.subTest(n=n, preset=preset):
                root = write_run(self.tmp / f"rehearsal{n}", sim, leak1=None, leak2=None, host=False)
                with contextlib.redirect_stdout(io.StringIO()):
                    code = verdict.main([str(root), "--out", str(root / "verdict")])
                self.assertEqual(self.asked(code, root / "verdict"), (not want, want))
        (self.tmp / "verdict.json").write_text("")
        self.assertEqual(self.asked(4, self.tmp), (False, ["saw check_verdict: report_unreadable"]))

    def test_a_malformed_entry_is_refused(self):
        self.assertEqual(self.run_it(entry="somewhere/else"), (1, ["fail args_valid"]))
        self.assertEqual(self.run_it(preset="low"), (1, ["fail args_valid"]))

    def test_a_run_cut_off_is_cleaned_up_and_its_end_can_run_alone(self):
        process = subprocess.Popen(self.argv(), env=self.environment({"HANG": "1", "STOP": "stopped_by_hand"}),
                                   stdout=subprocess.PIPE, text=True, start_new_session=True)
        for line in process.stdout:  # ends with the process at the latest
            if line.strip() == "ok crawling":
                break
        os.killpg(process.pid, signal.SIGTERM)  # as systemd stops a unit
        rest = process.communicate(timeout=60)[0]
        self.assertEqual(process.returncode, 143)
        self.assertIn("ok guard_released", rest)
        self.assertCleanedUp()
        self.assertFalse((self.report / "verdict").exists())
        code, out = self.run_it("--end", VERDICT="4")
        self.assertEqual((code, out), (4, ["ok guard_released", "ok leak2", "PASS"]))


if __name__ == "__main__":
    unittest.main()
