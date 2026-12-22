"""X-cr-qual-sheet: the qualification run's verdict (cr_qual/verdict.py), on made-up data.

`RunBase` writes a whole 24 h run as qual.sh, watch.py and collect.py leave it, from
test_analyze_cr's simulation, so files, analyzer and verdict run together. `RuleBase` starts
from one such run's evidence and changes single values, so a line can be hit exactly.
"""

import contextlib
import copy
import hashlib
import io
import json
import re
import shutil
import sys
import tempfile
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
import verdict  # noqa: E402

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

    def write(self, root, extra_seconds=120):
        self.edits.append((lambda e, i: True, self.add_egress))
        root = super().write(root, extra_seconds)
        rows = [json.loads(l) for l in (root / "samples.jsonl").read_text().splitlines()]
        if (root / "result.json").exists():
            result = json.loads((root / "result.json").read_text())
            ended = datetime.fromisoformat(rows[-1]["time"].replace("Z", "+00:00")) + timedelta(seconds=30)
            result.update(process_identity=rows[0]["process_identity"], ended=ended.isoformat(), finalization_complete=True)
            (root / "result.json").write_text(json.dumps({**result, **self.result_extra}))
        run = json.loads((root / "run.json").read_text())
        run.update(process_identity=rows[0]["process_identity"], started=START, network={"gluetun_network_parent": True})
        run["settings"]["intensity"] = self.preset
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


def write_run(root, sim=None, watch=None, qual=None, leak1=LEAK_OK, leak2=LEAK_OK, retest=None, host=True, end=None):
    root = Path(root)
    root.mkdir(parents=True)
    sim = sim or Sim()
    sim.write(root / "run")
    doc = {"schema": 1, "kind": "cr_qual_run", "preset": sim.preset, "commit": cr.COMMIT,
           "image_id": "sha256:" + IMAGE, "fresh_folder": True, "entry_id": "G-cr-qual-1", "tools_commit": "c" * 40,
           "notice_version": 3, "written_utc": "2026-11-03T05:50:00Z", **(qual or {})}
    (root / "qual.json").write_text(json.dumps(doc))
    (root / "watch.json").write_text(json.dumps({**WATCH, **(watch or {})}))
    logs = {n: t for n, t in (("leak1.log", leak1), ("leak2.log", leak2), ("leak2-retest.log", retest)) if t is not None}
    for name, text in logs.items():
        (root / name).write_text(text)
    (root / "end.json").write_text(json.dumps({
        "schema": 1, "entry_id": "G-cr-qual-1", "stopped_utc": END, "exit_code": 0, "oom_killed": False,
        "leak_logs": {n: hashlib.sha256(t.encode()).hexdigest() for n, t in logs.items()}, **(end or {})}))
    if host:
        t0, lines = cr.T0 + timedelta(minutes=50), [{"kind": "header", "vcpus": 4}]
        lines += [{"utc": (t0 + timedelta(seconds=10 * i)).isoformat().replace("+00:00", "Z"), "cpu": 0.9 if i % 10 == 0 else 0.4,
                   "steal": 0.0, "disk_write_ms": 3.0, "disk_inflight": 0} for i in range(9200)]
        (root / "host.jsonl").write_text("".join(json.dumps(x) + "\n" for x in lines))
    return root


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
        report = self.judged(sim)
        self.assertEqual((report["verdict"], report["notes"]), ("PASS", ["first_reading_late"]))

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
            (self.tmp / "activity.jsonl").write_text(json.dumps({"category": category, "elapsed_seconds": rows[-1]["e"] - ago}))
            self.assertEqual(verdict.outage_noted(self.tmp, rows), want)

    def test_a_malformed_end_record_is_unusable(self):
        for change in ({"schema": 2}, {"exit_code": "0"}, {"exit_code": True}, {"oom_killed": None}, {"leak_logs": []},
                       {"leak_logs": {"other.log": "0"}}, {"stopped_utc": "now"}):
            with self.subTest(change=change):
                self.assertIn("end_record_unusable", self.changed("end.json", lambda d, c=change: d.update(c))["invalid"])

    def test_failed_health_checks_are_noted_with_their_share(self):
        report = self.changed("run/samples.jsonl", lambda rows: [x.update(health=503) for x in rows[700:702]])
        self.assertEqual((report["verdict"], report["notes"][0], report["health_checks"]["failed"]),
                         ("PASS", "health_checks_failed", 2))
        self.assertIn(f"Health checks failed: 2 of {report['health_checks']['readings']} (0.1", verdict.markdown(report))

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
        self.assertGreater(len(fields), 50)
        table = (HERE.parents[2] / "docs/decisions/2026-12-22-X-cr-qual-sheet.md").read_text()
        self.assertEqual({f for f in fields if f"`{f}`" not in table}, set())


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

    def test_an_hour_without_a_reading_gives_no_verdict_and_a_retry_counts(self):
        sim = Sim()
        sim.egress = lambda k: {"read": "failed"} if k == 5 else {"read": "ok", "hash": EXIT}
        self.assertEqual(self.judged(sim)["invalid"], ["exit_not_checked"])
        t = datetime(2026, 1, 1, tzinfo=timezone.utc)
        row = lambda s, **kw: {"utc": t + timedelta(seconds=s), "row": kw}
        good, bad = {"read": "ok", "hash": EXIT}, {"read": "failed"}
        self.assertEqual(verdict.exit_problems([row(0, boundary=[0], egress=bad), row(60, egress=good)], UPLINK), [])
        self.assertEqual(verdict.exit_problems([row(0, boundary=[0], egress=bad), row(90, egress=good)], UPLINK), [])
        self.assertEqual(verdict.exit_problems([row(0, boundary=[0], egress=bad), row(91, egress=good)], UPLINK),
                         ["exit_not_checked"])
        self.assertEqual(verdict.exit_problems([row(0, egress=good), row(60, boundary=[0], egress=bad)], UPLINK),
                         ["exit_not_checked"])  # a reading before the hour doesn't cover it
        self.assertEqual(verdict.exit_problems([row(0, boundary=[0], egress=good)], None), ["exit_not_checked"])
        retries = [dict(good, utc="2026-01-01T00:00:40Z")]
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
        for code in (0, 137, 143, None):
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
        self.assertEqual(verdict.problems({"x": 123456789012}), ["x"])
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


if __name__ == "__main__":
    unittest.main()
