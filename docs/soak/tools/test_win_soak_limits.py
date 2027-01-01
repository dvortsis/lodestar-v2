"""X-win-soak-limits: the Windows soak's limits follow the build, and its dry run gives a verdict.

The PowerShell itself runs in CI's Windows job (test_cr0_collector.ps1). These tests hold its
numbers to the product's code, and the analyzer to the evidence it writes.
"""
import contextlib
import io
import json
from pathlib import Path
import re
import sys
import tempfile
import unittest
from unittest import mock

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path[:0] = [str(HERE), str(HERE / "linux")]
import analyze_cr0  # noqa: E402
import collect  # noqa: E402

HASH = "B" * 64


def prom(slots, preset_slots, escalate):
    out = ["lodestar_dht_peer_admitted_total 5"]
    if slots is not None:
        out.append(f"lodestar_dht_lookup_slots_capacity {slots}")
    for name, on in (("preset_slots", preset_slots), ("sample_backoff_escalate", escalate)):
        if on is not None:
            out.append(f'lodestar_dht_switch{{switch="{name}"}} {on}')
    return "\r\n".join(out) + "\r\n"  # as cr0-soak.ps1 writes them on Windows


class ProductNumbers(unittest.TestCase):
    """The table is written down three times; none may drift from the code."""

    def test_the_tools_have_the_products_slots_and_queue(self):
        node = (REPO / "crates/dht/src/node/mod.rs").read_text(encoding="utf-8")
        body = node.split("pub fn peer_slots(self)", 1)[1].split("\n    }\n", 1)[0]
        most = int(re.search(r"pub const MAX_PEER_SLOTS: usize = (\d+);", node)[1])
        slots = {name.lower(): most if value == "MAX_PEER_SLOTS" else int(value)
                 for name, value in re.findall(r"Intensity::(\w+) => (\w+),", body)}
        self.assertEqual(slots, analyze_cr0.PRESET_SLOTS)
        self.assertEqual(slots, collect.PRESET_SLOTS)
        sampler = (REPO / "crates/dht/src/node/sampler.rs").read_text(encoding="utf-8")
        queue = int(re.search(r"const MAX_FRONTIER: usize = ([\d_]+);", sampler)[1].replace("_", ""))
        self.assertEqual((queue, queue), (analyze_cr0.MAX_FRONTIER, collect.MAX_FRONTIER))
        shell = (HERE / "cr0-common.ps1").read_text(encoding="utf-8")
        table = re.search(r"\$SoakPresetSlots = @\{([^}]*)\}", shell)[1]
        self.assertEqual({k: int(v) for k, v in re.findall(r"(\w+) = (\d+)", table)}, slots)
        self.assertEqual(int(re.search(r"\$SoakMaxFrontier = (\d+)", shell)[1]), queue)
        self.assertEqual(int(re.search(r"\$SoakBaseSlots = (\d+)", shell)[1]), collect.BASE_SLOTS)
        self.assertEqual(analyze_cr0.BASE_SLOTS, collect.BASE_SLOTS)

    def test_the_collector_has_no_limit_of_its_own(self):
        text = (HERE / "cr0-soak.ps1").read_text(encoding="utf-8")
        self.assertIn("Get-SoakOverLimit $values $limits", text)
        self.assertNotRegex(text, r"-gt (32|20000)\b")

    def test_every_stop_reason_is_known_to_the_analyzer(self):
        text = (HERE / "cr0-soak.ps1").read_text(encoding="utf-8")
        reasons = set(re.findall(r"\$reason = '([a-zA-Z0-9_]+)'", text))
        self.assertIn("sampling_gap_voids_memory_window", reasons)
        self.assertLessEqual(reasons, analyze_cr0.STOP_REASONS)


    def test_the_report_has_the_collectors_limits(self):
        """One table for both: the rows test_cr0_collector.ps1 holds Get-SoakLimits to."""
        text = (HERE / "test_cr0_collector.ps1").read_text(encoding="utf-8")
        said = r"(\$null|\d+)"
        rows = re.findall(rf"@\({said}, {said}, {said}, (\d+), '[a-z ]+', (\d+), '[a-z ]+'\)", text)
        self.assertEqual(len(rows), 17)
        self.assertEqual(len(rows), len(set(row[:3] for row in rows)))
        for *build, lookups, queue in rows:
            build = [None if value == "$null" else int(value) for value in build]
            limits = analyze_cr0.sample_limits({"build": analyze_cr0.parse_build(prom(*build))}, "balanced")
            old = {name: analyze_cr0.BOUNDS[name][1] for name in ("peer_requests", "sample_frontier")}
            self.assertEqual({**old, **limits}, {"peer_requests": int(lookups), "sample_frontier": int(queue)}, build)


class Evidence(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "run"
        (self.root / "metrics").mkdir(parents=True)

    def write(self, builds, *, rehearsal=True, reason="baseline_window_complete", upgrade=True, **values):
        """A finished run as cr0-soak.ps1 leaves it: two warm-up samples, the rest measured."""
        (self.root / "run.json").write_text(json.dumps({
            "commit": "a" * 40, "service_image_sha256": HASH, "common_sha256": HASH,
            "settings": {"service_mode": True, "intensity": "balanced", "leg": "main",
                         "rehearsal": rehearsal, "baseline_hours": 300 / 3600}}), encoding="utf-8")
        rows = []
        for i, build in enumerate(builds):
            v = {"start_time_seconds": 1000, "torrents": 500 + i, "dht_sample_suppression_seconds": 0,
                 "dht_sample_cooling": 10, "dht_sample_inflight": 1, "dht_sample_frontier": 40000,
                 "dht_peer_active": 100, "dht_peer_queued": 28, "dht_peer_admitted_total": 5,
                 "dht_outstanding": 900, "fetch_lookups": 128, "dht_lookups_completed_total": 10 * i, **values}
            rows.append({"schema_version": 2, "sequence": i, "elapsed_seconds": 5 + 15.5 * i,
                         "phase": "warmup" if i < 2 else "baseline", "process_id": 7, "process_identity": "7:9",
                         "health": 200, "metrics_ok": True, "working_set_bytes": 2 * 2**30,
                         "private_bytes": 400 * 2**20, "service_pid": 7, "service_start_ticks": 9,
                         "image_sha256": HASH, "values": v})
            (self.root / "metrics" / f"{i:05d}.prom").write_text(prom(*build), encoding="utf-8", newline="")
        (self.root / "samples.jsonl").write_text("".join(json.dumps(r) + "\r\n" for r in rows), encoding="utf-8")
        (self.root / "disk.jsonl").write_text(json.dumps(
            {"elapsed_seconds": 1, "volumes": [{"free_bytes": 60 * 2**30}], "read_failures": 0}) + "\n", encoding="utf-8")
        (self.root / "result.json").write_text(json.dumps(
            {"schema_version": 2, "reason": reason, "samples": len(rows), "service_detached": True,
             "finalization_complete": True, "publication_failures": []}), encoding="utf-8")
        if upgrade:
            (self.root / "lifecycle.json").write_text(json.dumps({"upgrade": {
                "from_version": "0.6.1", "to_version": "1.0.0", "service_running": True, "service_restarted": True,
                "image_matches_installed": True, "from_image_sha256": "A" * 64, "to_image_sha256": HASH,
                "data_present": True, "torrents_before": 500, "torrents_after": 500}}), encoding="utf-8")

    def bounds(self):
        return analyze_cr0.analyze(self.root)["phases"]["baseline"]["bounds"]

    def failed(self):
        return [name for name, passed, _ in analyze_cr0.dry_run_checks(self.root) if not passed]

    def cli(self):
        out = io.StringIO()
        with mock.patch.object(sys, "argv", ["analyze_cr0.py", str(self.root), "--dry-run"]), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            code = analyze_cr0.main()
        return code, out.getvalue()

    CRCOMB = [(0, 1, 1)] * 2 + [(128, 1, 1)] * 21
    TODAY = [(0, 0, 0)] * 2 + [(32, 0, 0)] * 21

    def test_the_report_holds_each_build_to_its_own_limits(self):
        self.write(self.CRCOMB)
        b = self.bounds()
        self.assertEqual((b["peer_requests"]["limit"], b["sample_frontier"]["limit"]), (128, 40000))
        self.assertEqual((b["peer_requests"]["over_capacity_samples"], b["sample_frontier"]["over_capacity_samples"]), (0, 0))
        self.assertEqual(b["peer_requests"]["at_capacity_samples"], 21)
        self.write(self.TODAY)  # the same readings, from a build with the old limits
        b = self.bounds()
        self.assertEqual((b["peer_requests"]["limit"], b["sample_frontier"]["limit"]), (32, 20000))
        self.assertEqual((b["peer_requests"]["over_capacity_samples"], b["sample_frontier"]["over_capacity_samples"]), (21, 21))

    def test_a_zero_or_missing_gauge_is_no_limit(self):
        for build in ((0, 1, 1), (None, 1, 1)):
            self.write([build] * 23)
            self.assertEqual(self.bounds()["peer_requests"]["limit"], 128, build)
        self.write([(None, None, None)] * 23)  # older than the gauges: the limits it had
        self.assertEqual((self.bounds()["peer_requests"]["limit"], self.bounds()["sample_frontier"]["limit"]), (32, 20000))

    def test_a_sample_without_its_snapshot_has_the_limits_of_the_nearest(self):
        for lose in (Path.unlink, lambda p: p.write_bytes(b"\xff\xfe\xfa")):  # missing, and unreadable
            self.write(self.CRCOMB)
            for i in (9, 22):
                lose(self.root / "metrics" / f"{i:05d}.prom")
            b = self.bounds()
            self.assertEqual((b["peer_requests"]["limit"], b["sample_frontier"]["limit"]), (128, 40000))
            self.assertEqual((b["peer_requests"]["over_capacity_samples"], b["sample_frontier"]["over_capacity_samples"]), (0, 0))
            self.assertEqual(self.failed(), ["metrics", "limits_known"])  # still named, and nothing counts as said

    def test_a_snapshot_is_never_lent_to_another_process(self):
        self.write(self.CRCOMB)
        lines = (self.root / "samples.jsonl").read_text(encoding="utf-8").splitlines()
        row = json.loads(lines[22])
        row["process_identity"] = "7:10"
        (self.root / "samples.jsonl").write_text("\n".join([*lines[:22], json.dumps(row)]) + "\n", encoding="utf-8")
        (self.root / "metrics" / "00022.prom").unlink()
        bound = self.bounds()["peer_requests"]
        self.assertEqual((bound["limit"], bound["over_capacity_samples"]), (128, 1))  # held to 32, as before

    def test_the_nearest_snapshot_counts_not_the_first(self):
        rows = [{"process_id": 7, "values": {"start_time_seconds": 1}, "elapsed_seconds": t, **said}
                for t, said in ((0, {"build": {"preset_slots": 0}}), (60, {}), (90, {"build": {"preset_slots": 1}}),
                                (120, {"build": {}}))]
        analyze_cr0.lend_builds(rows)
        self.assertEqual(rows[1]["near_build"], {"preset_slots": 1})
        self.assertNotIn("near_build", rows[3])  # read, and older than the gauges: that's an answer

    def test_a_wrong_slot_count_is_held_to_the_presets_and_named(self):
        for gauge, active in ((5000, 4000), (256, 256)):  # a fault, and Aggressive's numbers
            self.write([(gauge, 1, 1)] * 23, dht_peer_active=active, dht_peer_queued=0)
            bound = self.bounds()["peer_requests"]
            self.assertEqual((bound["limit"], bound["over_capacity_samples"]), (128, 21), gauge)
            report = analyze_cr0.analyze(self.root)
            self.assertEqual(report["other_lookup_slots"], [[gauge, 128, 23]])
            self.assertIn(f"the build says {gauge}, and its preset has 128", analyze_cr0.markdown(report))
            self.assertEqual(self.failed(), ["balanced", "under_limits"])
        self.write([(5000, 0, 0)] * 23, dht_peer_active=32, dht_peer_queued=0, dht_sample_frontier=20000)
        self.assertEqual(self.bounds()["peer_requests"]["limit"], 32)
        self.assertEqual(self.failed(), ["balanced"])
        for sound in (self.CRCOMB, self.TODAY, [(None, None, None)] * 23):
            self.write(sound)
            report = analyze_cr0.analyze(self.root)
            self.assertEqual(report["other_lookup_slots"], [])
            self.assertNotIn("Lookup slots", analyze_cr0.markdown(report))

    def test_a_sound_dry_run_passes_before_and_after_the_new_defaults(self):
        self.write(self.CRCOMB)
        code, text = self.cli()
        self.assertEqual(code, 0, text)
        self.assertIn("DRY RUN PASSED", text)
        self.assertIn("ok   limits_known: 128 lookups, 40000 waiting nodes", text)
        self.write(self.TODAY, dht_peer_active=32, dht_peer_queued=0, dht_sample_frontier=20000)
        code, text = self.cli()
        self.assertEqual(code, 0, text)
        self.assertIn("ok   limits_known: 32 lookups, 20000 waiting nodes", text)

    def test_a_dry_run_names_what_is_wrong(self):
        self.write(self.CRCOMB, dht_sample_frontier=40001)
        self.assertEqual(self.failed(), ["under_limits"])
        self.write([(256, 1, 1)] * 23)
        self.assertEqual(self.failed(), ["balanced"])
        self.write([(0, 1, 1)] * 23)  # the DHT never started
        self.assertEqual(self.failed(), ["limits_known"])
        self.write(self.CRCOMB, dht_lookups_completed_total=3)
        self.assertEqual(self.failed(), ["crawling"])
        self.write(self.CRCOMB, reason="three_consecutive_metrics_failures")
        self.assertEqual(self.failed(), ["window", "service_restart"])
        self.write(self.CRCOMB, upgrade=False)
        (self.root / "lifecycle.json").unlink()
        self.assertEqual(self.failed(), ["upgrade"])
        code, text = self.cli()
        self.assertEqual(code, 1)
        self.assertIn("DRY RUN FAILED: upgrade.", text)

    def test_a_stop_before_the_window_still_gives_a_verdict(self):
        self.write(self.CRCOMB[:2], reason="three_consecutive_capacity_violations")
        self.assertIn("window", self.failed())
        self.write([])
        self.assertIn("limits_known", self.failed())

    def test_a_dry_run_is_never_gate_evidence_and_a_real_run_is_no_dry_run(self):
        self.write(self.CRCOMB)
        report = analyze_cr0.analyze(self.root)
        self.assertIs(report["run"]["gate_evidence"], False)
        self.assertIn("rehearsal", report["run"]["gate_evidence_reasons"])
        self.assertIsNone(report["memory_fit"]["meets_bar"])
        self.write(self.CRCOMB, rehearsal=False)
        code, text = self.cli()
        self.assertEqual(code, 2)
        self.assertIn("isn't a dry run", text)


if __name__ == "__main__":
    unittest.main()
