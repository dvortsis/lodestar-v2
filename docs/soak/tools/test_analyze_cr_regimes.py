"""X-cr-latency-regimes: rule 4.3 judged by backlog regime (owner-decisions §2.115).

The clear regime (samples that never met a backlog) is the total less the backlog series
and must reach p95 <= 600 s; the backlog regime's own samples must reach p50 <= 120 s.
Unit cases build scrapes directly so each bound is hit exactly; segment cases write files
as the Linux collector does (test_analyze_cr's Sim), so the split runs through a real report.
"""

import contextlib
import io
import json
import math
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE / "linux"))
sys.path.insert(0, str(HERE / "fixtures" / "round1"))

import analyze_cr  # noqa: E402
import collect  # noqa: E402
import make_archive as mk  # noqa: E402
import test_analyze_cr as cr  # noqa: E402

EDGES = collect.LATENCY_EDGES
HIST, BHIST = "discovery_to_searchable_seconds", analyze_cr.BACKLOG_HIST


def histogram(latencies):
    return {e: sum(1 for x in latencies if e == "+Inf" or x <= float(e)) for e in EDGES}


def scrape(e, clear=(), backlog=(), clear_dropped=0, backlog_dropped=0, regimes=True, oldest=0.0, waiters=0,
           in_backlog=0, entered=0, backlog_time=0.0, override=None):
    """A scrape at elapsed `e` whose cumulative histograms hold these latencies (seconds)."""
    total, back = histogram(list(clear) + list(backlog)), histogram(backlog)
    snap = {HIST + "_bucket": {(("le", k),): v for k, v in total.items()},
            HIST + "_count": {(): total["+Inf"]},
            "discovery_to_searchable_dropped_total": {(): clear_dropped + backlog_dropped},
            "fetch_admission_waiters": {(): waiters}}
    if regimes:
        snap.update({BHIST + "_bucket": {(("le", k),): v for k, v in back.items()},
                     BHIST + "_count": {(): back["+Inf"]},
                     analyze_cr.BACKLOG_DROPPED: {(): backlog_dropped},
                     analyze_cr.OLDEST_WAIT: {(): oldest},
                     analyze_cr.BACKLOG_STATE: {(): in_backlog},
                     analyze_cr.BACKLOG_ENTERED: {(): entered},
                     analyze_cr.BACKLOG_TIME: {(): backlog_time}})
    for (name, le), value in (override or {}).items():
        if value is None:
            snap.pop(name, None)
        else:
            snap.setdefault(name, {})[(("le", le),) if le else ()] = value
    return {"e": e, "snap": snap}


def judge(clear=(), backlog=(), **kw):
    a, b = scrape(0.0), scrape(3600.0, clear, backlog, **kw)
    return analyze_cr.latency_regimes(a, b, [a, b])


class BoundTests(unittest.TestCase):
    def test_clear_p95_passes_at_exactly_95_percent_within_600s(self):
        out = judge(clear=[600] * 95 + [1800] * 5)
        self.assertEqual(out["clear"]["verdict"], "pass")
        self.assertEqual(out["clear"]["quantile_seconds"], 600)
        self.assertEqual(out["backlog"]["verdict"], "no_samples")
        self.assertEqual(out["verdict"], "pass")

    def test_clear_p95_fails_one_sample_over(self):
        out = judge(clear=[600] * 94 + [601] * 6)
        self.assertEqual(out["clear"]["verdict"], "fail")
        self.assertEqual(out["clear"]["quantile_seconds"], 1800)
        self.assertEqual(out["verdict"], "fail")

    def test_clear_drops_are_charged_above_600s(self):
        self.assertEqual(judge(clear=[600] * 95 + [1800] * 4, clear_dropped=1)["clear"]["verdict"], "pass")
        out = judge(clear=[600] * 94 + [1800] * 5, clear_dropped=1)
        self.assertEqual((out["clear"]["verdict"], out["clear"]["dropped_delta"]), ("fail", 1))

    def test_backlog_p50_passes_at_exactly_half_within_120s(self):
        out = judge(backlog=[120] * 50 + [300] * 50)
        self.assertEqual(out["backlog"]["verdict"], "pass")
        self.assertEqual(out["backlog"]["quantile_seconds"], 120)
        self.assertEqual(out["clear"]["verdict"], "no_samples")
        self.assertEqual(out["verdict"], "pass")

    def test_backlog_p50_fails_one_sample_short(self):
        out = judge(backlog=[120] * 49 + [121] * 51)
        self.assertEqual(out["backlog"]["verdict"], "fail")
        self.assertEqual(out["backlog"]["quantile_seconds"], 300)
        self.assertEqual(out["verdict"], "fail")

    def test_backlog_drops_are_charged_above_120s(self):
        self.assertEqual(judge(backlog=[60] * 50 + [900] * 49, backlog_dropped=1)["backlog"]["verdict"], "pass")
        self.assertEqual(judge(backlog=[60] * 49 + [900] * 50, backlog_dropped=1)["backlog"]["verdict"], "fail")

    def test_a_slow_backlog_does_not_fail_the_clear_regime(self):
        """The split's point: the total p95 fails here, the clear one passes."""
        out = judge(clear=[30] * 100, backlog=[60] * 60 + [3600] * 40)
        self.assertEqual((out["clear"]["verdict"], out["backlog"]["verdict"], out["verdict"]), ("pass",) * 3)
        a, b = scrape(0.0), scrape(3600.0, [30] * 100, [60] * 60 + [3600] * 40)
        self.assertFalse(analyze_cr.latency(a, b)["passes_p95_600"])

    def test_either_regime_failing_fails_the_rule(self):
        self.assertEqual(judge(clear=[900] * 100, backlog=[30] * 100)["verdict"], "fail")
        self.assertEqual(judge(clear=[30] * 100, backlog=[300] * 100)["verdict"], "fail")


class CoverageTests(unittest.TestCase):
    def test_a_regime_below_98_percent_coverage_is_not_measured(self):
        out = judge(clear=[30] * 97, clear_dropped=3, backlog=[30] * 100)
        self.assertEqual(out["clear"]["verdict"], "not_measured")
        self.assertIsNone(out["clear"]["quantile_seconds"])
        self.assertEqual(out["backlog"]["verdict"], "pass")
        self.assertEqual(out["verdict"], "not_measured")
        out = judge(clear=[30] * 100, backlog=[30] * 97, backlog_dropped=3)
        self.assertEqual((out["backlog"]["verdict"], out["verdict"]), ("not_measured", "not_measured"))

    def test_exactly_98_percent_coverage_is_measured(self):
        out = judge(clear=[30] * 98, clear_dropped=2, backlog=[30] * 98, backlog_dropped=2)
        self.assertEqual((out["clear"]["coverage"], out["backlog"]["coverage"]), (0.98, 0.98))
        self.assertEqual((out["clear"]["verdict"], out["backlog"]["verdict"], out["verdict"]), ("pass",) * 3)

    def test_a_not_judged_block_without_a_reason_is_still_not_judged(self):
        g = analyze_cr.gate(comb({"verdict": "not_judged"}))
        self.assertEqual((g["gate"], g["reasons"]), ("not_judged", ["latency_regime_series_absent"]))

    def test_a_measured_miss_outranks_not_measured(self):
        out = judge(clear=[30] * 97, clear_dropped=3, backlog=[900] * 100)
        self.assertEqual(out["verdict"], "fail")

    def test_no_samples_in_either_regime_is_not_measured(self):
        out = judge()
        self.assertEqual((out["clear"]["verdict"], out["backlog"]["verdict"]), ("no_samples", "no_samples"))
        self.assertEqual(out["verdict"], "not_measured")

    def test_a_thin_regime_is_flagged_without_changing_its_verdict(self):
        out = judge(clear=[30] * 200, backlog=[30] * 99)
        self.assertTrue(out["backlog"]["thin"])
        self.assertFalse(out["clear"]["thin"])
        self.assertEqual((out["backlog"]["samples"], out["backlog"]["verdict"], out["verdict"]), (99, "pass", "pass"))
        self.assertFalse(judge(backlog=[30] * 99, backlog_dropped=1)["backlog"]["thin"])  # drops are samples
        self.assertFalse(judge(clear=[30] * 100)["backlog"]["thin"])  # no samples is no_samples, not thin


class NotJudgedTests(unittest.TestCase):
    def test_an_older_collection_is_not_judged_never_clear(self):
        """All its samples are fast, so reading the absent series as 0 would pass."""
        out = judge(clear=[30] * 100, regimes=False)
        self.assertEqual((out["verdict"], out["reason"]), ("not_judged", "latency_regime_series_absent"))
        self.assertIn(BHIST + "_count", out["absent"])
        self.assertNotIn("clear", out)

    def test_each_required_series_missing_alone_is_not_judged(self):
        for name in (BHIST + "_bucket", BHIST + "_count", analyze_cr.BACKLOG_DROPPED, analyze_cr.OLDEST_WAIT,
                     "fetch_admission_waiters"):
            with self.subTest(name=name):
                a = scrape(0.0)
                b = scrape(3600.0, [30] * 100, override={(name, None): None})
                out = analyze_cr.latency_regimes(a, b, [a, b])
                self.assertEqual(out["verdict"], "not_judged")
                self.assertEqual(out["absent"], [name])

    def test_a_missing_bucket_edge_is_not_judged(self):
        b = scrape(3600.0, [30] * 100)
        del b["snap"][BHIST + "_bucket"][(("le", "600"),)]
        a = scrape(0.0)
        self.assertEqual(analyze_cr.latency_regimes(a, b, [a, b])["verdict"], "not_judged")

    def test_series_missing_at_the_start_scrape_only_is_not_judged(self):
        a, b = scrape(0.0, regimes=False), scrape(3600.0, [30] * 100)
        out = analyze_cr.latency_regimes(a, b, [a, b])
        self.assertEqual((out["verdict"], out["reason"]), ("not_judged", "latency_regime_series_absent"))

    def test_the_context_series_alone_absent_still_judges(self):
        """Only the histogram, its drops, the size and the oldest wait are required; the backlog's
        state, entries and time are reported absent."""
        a = scrape(0.0)
        b = scrape(3600.0, [30] * 100, override={(analyze_cr.BACKLOG_TIME, None): None})
        out = analyze_cr.latency_regimes(a, b, [a, b])
        self.assertEqual(out["verdict"], "pass")
        self.assertEqual(out["context"]["absent"], [analyze_cr.BACKLOG_TIME])
        self.assertIsNone(out["context"]["time_share"])


class DataFaultTests(unittest.TestCase):
    def check_fault(self, out, field):
        self.assertEqual((out["verdict"], out["reason"]), ("not_judged", "latency_regime_data_fault"))
        self.assertIn(field, [f["field"] for f in out["faults"]])
        self.assertNotIn("clear", out)  # nothing judged, nothing clamped

    def test_backlog_count_above_the_total_is_a_fault(self):
        out = judge(clear=[30] * 10, override={(BHIST + "_count", None): 11})
        self.check_fault(out, "clear.count_delta")
        self.assertEqual([f["value"] for f in out["faults"] if f["field"] == "clear.count_delta"], [-1])

    def test_backlog_drops_above_the_total_drops_are_a_fault(self):
        out = judge(clear=[30] * 100, backlog_dropped=2,
                    override={("discovery_to_searchable_dropped_total", None): 1})
        self.check_fault(out, "clear.dropped_delta")

    def test_a_backlog_bucket_above_the_total_is_a_fault(self):
        out = judge(clear=[30] * 10, override={(BHIST + "_bucket", "30"): 11, (BHIST + "_bucket", "60"): 11,
                                               (BHIST + "_bucket", "120"): 11})
        self.check_fault(out, "clear.bucket_deltas.30")

    def test_clear_buckets_that_are_not_cumulative_are_a_fault(self):
        """Every value is non-negative, but the clear le=30 is under its le=10."""
        out = judge(clear=[5] * 5, override={**{(BHIST + "_bucket", e): 6 for e in EDGES if e not in ("1", "2", "5", "10")},
                                            (BHIST + "_count", None): 6,
                                            **{(HIST + "_bucket", e): 8 for e in EDGES
                                               if e not in ("1", "2", "5", "10")},
                                            (HIST + "_count", None): 8})
        self.check_fault(out, "clear.bucket_deltas.10")

    def test_a_falling_counter_is_a_fault(self):
        a = scrape(0.0, backlog=[30] * 10)
        b = scrape(3600.0, backlog=[30] * 10, override={(BHIST + "_count", None): 9,
                                                        **{(BHIST + "_bucket", e): 9 for e in EDGES}})
        self.check_fault(analyze_cr.latency_regimes(a, b, [a, b]), "backlog.count_delta")


class ContextTests(unittest.TestCase):
    def test_the_backlogs_share_size_and_oldest_wait_are_reported(self):
        a = scrape(0.0, entered=1, backlog_time=100.0, waiters=10, oldest=5.0)
        mid = scrape(1800.0, [30] * 10, [60] * 5, waiters=900, oldest=700.0, in_backlog=1, entered=2,
                     backlog_time=900.0)
        b = scrape(3600.0, [30] * 30, [60] * 10, waiters=200, oldest=40.0, entered=3, backlog_time=1000.0)
        out = analyze_cr.latency_regimes(a, b, [a, mid, b])
        c = out["context"]
        self.assertEqual(c["time_share"], 900.0 / 3600.0)
        self.assertEqual(c["backlog_seconds"], 900.0)
        self.assertEqual(c["entered"], 2)
        self.assertEqual(c["sample_share"], 10 / 40)
        self.assertEqual(c["waiters"], {"max": 900, "mean": 370, "end": 200})
        self.assertEqual(c["oldest_wait_seconds"], {"max": 700.0, "end": 40.0})
        self.assertEqual((c["in_backlog_at_end"], c["absent"]), (0, []))


class RegimeSim(cr.Sim):
    """A segment whose binary renders the backlog split: `backlog_share` of the counted
    samples (and of the drops) met a backlog, at `backlog_latency`; the rest at `latency`."""

    def __init__(self, backlog_share=0.0, backlog_latency=60, regimes=True, **kw):
        super().__init__(**kw)
        self.backlog_share, self.backlog_latency, self.regimes = backlog_share, backlog_latency, regimes

    def snapshot(self, e, row):
        lines = [l for l in super().snapshot(e, row)
                 if not l.startswith(("lodestar_discovery_to_searchable_seconds_bucket", "lodestar_fetch_admission_waiters "))]
        s = math.floor(self.searchable(e))
        dropped = math.floor(s * self.dropped_share)
        count = math.floor((s - dropped) * self.count_share)
        back, back_dropped = math.floor(count * self.backlog_share), math.floor(dropped * self.backlog_share)
        clear = count - back
        add = lambda name, value, labels="": lines.append(f"lodestar_{name}{labels} {int(value)}")
        for edge in EDGES:
            ok = lambda lat: edge == "+Inf" or float(edge) >= lat
            add(HIST + "_bucket", (clear if ok(self.latency) else 0) + (back if ok(self.backlog_latency) else 0),
                f'{{le="{edge}"}}')
            if self.regimes:
                add(BHIST + "_bucket", back if ok(self.backlog_latency) else 0, f'{{le="{edge}"}}')
        busy = self.backlog_share > 0
        add("fetch_admission_waiters", 500 if busy else 0)
        if self.regimes:
            add(BHIST + "_count", back)
            add(BHIST + "_sum", back * self.backlog_latency)
            add(analyze_cr.BACKLOG_DROPPED, back_dropped)
            add(analyze_cr.OLDEST_WAIT, 300 if busy else 0)
            add(analyze_cr.BACKLOG_STATE, int(busy))
            add(analyze_cr.BACKLOG_ENTERED, 1 if busy else 0)
            add(analyze_cr.BACKLOG_TIME, e * self.backlog_share)
        return lines


class SegmentTests(cr.Base):
    def test_a_run_that_is_all_clear(self):
        report = self.run_sim(RegimeSim(latency=25))
        self.assertValid(report)
        reg = report["latency_regimes"]
        self.assertEqual((reg["verdict"], reg["clear"]["verdict"], reg["backlog"]["verdict"]),
                         ("pass", "pass", "no_samples"))
        self.assertEqual(reg["clear"]["quantile_seconds"], 30)
        self.assertEqual((reg["context"]["time_share"], reg["context"]["sample_share"]), (0.0, 0.0))

    def test_a_run_that_is_all_backlog(self):
        report = self.run_sim(RegimeSim(backlog_share=1.0, backlog_latency=100))
        self.assertValid(report)
        reg = report["latency_regimes"]
        self.assertEqual((reg["verdict"], reg["clear"]["verdict"], reg["backlog"]["verdict"]),
                         ("pass", "no_samples", "pass"))
        self.assertEqual(reg["backlog"]["quantile_seconds"], 120)
        self.assertEqual(reg["context"]["sample_share"], 1.0)
        self.assertAlmostEqual(reg["context"]["time_share"], 1.0, places=6)
        self.assertEqual(reg["context"]["oldest_wait_seconds"]["max"], 300)
        failing = self.run_sim(RegimeSim(backlog_share=1.0, backlog_latency=150))["latency_regimes"]
        self.assertEqual((failing["verdict"], failing["backlog"]["quantile_seconds"]), ("fail", 300))

    def test_a_mixed_run(self):
        """A slow backlog fails the total p95 but meets its own p50; the clear regime passes."""
        report = self.run_sim(RegimeSim(latency=25, backlog_share=0.3, backlog_latency=100))
        self.assertValid(report)
        reg = report["latency_regimes"]
        self.assertEqual((reg["verdict"], reg["clear"]["verdict"], reg["backlog"]["verdict"]), ("pass",) * 3)
        self.assertAlmostEqual(reg["context"]["sample_share"], 0.3, delta=0.01)
        slow = self.run_sim(RegimeSim(latency=900, backlog_share=0.3, backlog_latency=100))["latency_regimes"]
        self.assertEqual((slow["verdict"], slow["clear"]["verdict"], slow["backlog"]["verdict"]),
                         ("fail", "fail", "pass"))

    def test_an_older_collection_is_not_judged_and_the_segment_stays_valid(self):
        report = self.run_sim(RegimeSim(latency=25, regimes=False))
        self.assertValid(report)  # rule 6.10 doesn't require the split
        self.assertTrue(report["latency"]["passes_p95_600"])
        reg = report["latency_regimes"]
        self.assertEqual((reg["verdict"], reg["reason"]), ("not_judged", "latency_regime_series_absent"))
        self.assertIn("## Latency by backlog regime", analyze_cr.markdown(report))

    def test_the_markdown_reports_both_regimes(self):
        text = analyze_cr.markdown(self.run_sim(RegimeSim(latency=25, backlog_share=0.3, backlog_latency=100)))
        self.assertIn("- Clear: pass; p95 30 s (bound 600 s)", text)
        self.assertIn("- Backlog: pass; p50 120 s (bound 120 s)", text)


def comb(regimes, mean=120.0, latency_ok=True):
    return {"kind": "comb", "rehearsal": False, "window_hours": 24, "verdict": "valid",
            "numerator": {"window": {"mean_net_per_min": mean}, "hourly": [{"net_per_min": mean}] * 24},
            "latency": {"measured": True, "passes_p95_600": latency_ok, "p95_seconds": 300, "coverage": 0.99},
            **({"latency_regimes": regimes} if regimes is not None else {})}


class GateTests(unittest.TestCase):
    def test_the_gate_reads_the_regimes(self):
        ok = judge(clear=[30] * 100, backlog=[60] * 100)
        g = analyze_cr.gate(comb(ok, latency_ok=False))  # the total p95 is no longer the test
        self.assertEqual((g["gate"], g["latency_rule"]), ("pass", "pass"))
        self.assertEqual((g["clear_p95_seconds"], g["backlog_p50_seconds"]), (30, 60))
        self.assertNotIn("p95", g)
        self.assertEqual(analyze_cr.gate(comb(ok, mean=99.0))["gate"], "fail")
        miss = judge(clear=[30] * 100, backlog=[300] * 100)
        self.assertEqual(analyze_cr.gate(comb(miss))["gate"], "fail")
        unmeasured = judge(clear=[30] * 90, clear_dropped=10)
        self.assertEqual(analyze_cr.gate(comb(unmeasured))["gate"], "fail")

    def test_an_older_report_or_collection_is_not_judged(self):
        for regimes, reason in ((None, "latency_regime_series_absent"),
                                (judge(clear=[30] * 100, regimes=False), "latency_regime_series_absent"),
                                (judge(clear=[30] * 10, override={(BHIST + "_count", None): 11}),
                                 "latency_regime_data_fault")):
            with self.subTest(reason=reason):
                g = analyze_cr.gate(comb(regimes))
                self.assertEqual((g["gate"], g["latency_rule"], g["reasons"]), ("not_judged", "not_judged", [reason]))

    def test_the_total_rule_is_round_ones(self):
        g = analyze_cr.gate(comb(None), rule="total")
        self.assertEqual((g["gate"], g["p95"], g["reasons"]), ("pass", "pass", []))
        self.assertNotIn("latency_rule", g)
        with self.assertRaises(ValueError):
            analyze_cr.gate(comb(None), rule="p99")

    def test_the_gate_command_takes_the_rule(self):
        """Historical runs are judged by `gate --rule total` (revised path to 100 §8 item 8)."""
        with tempfile.TemporaryDirectory() as tmp:
            old = Path(tmp) / "old.json"
            old.write_text(json.dumps(comb(None)))
            new = Path(tmp) / "new.json"
            new.write_text(json.dumps(comb(judge(clear=[30] * 100, backlog=[60] * 100), latency_ok=False)))
            for path, argv, want in ((old, ["--rule", "total"], ("pass", "p95")), (old, [], ("not_judged", "latency_rule")),
                                     (new, [], ("pass", "latency_rule")), (new, ["--rule", "total"], ("fail", "p95"))):
                with self.subTest(path=path.name, argv=argv):
                    out = io.StringIO()
                    with contextlib.redirect_stdout(out):
                        self.assertEqual(analyze_cr.main(["gate", str(path), *argv]), 0)
                    g = json.loads(out.getvalue())
                    self.assertEqual(g["gate"], want[0])
                    self.assertIn(want[1], g)
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                analyze_cr.main(["gate", str(old), "--rule", "p99"])

    def test_round_one_is_judged_as_it_was_run_and_later_rounds_by_regime(self):
        miss = judge(clear=[30] * 100, backlog=[300] * 100)
        one = analyze_cr.crawler_tests(comb(miss), 1)
        self.assertEqual((one["p95"], one["passes"]), ("pass", True))
        self.assertNotIn("latency_rule", one)
        two = analyze_cr.crawler_tests(comb(miss), 2)
        self.assertEqual((two["latency_rule"], two["passes"], two["backlog_p50_seconds"]), ("fail", False, 300))
        self.assertEqual(analyze_cr.crawler_tests(comb(None), 2)["latency_rule"], "not_judged")


def as_round(value, n):
    """make_archive's round-1 archive restated as round `n` (every "round": 1 becomes n)."""
    if isinstance(value, dict):
        return {k: (n if k == "round" and x == 1 else as_round(x, n)) for k, x in value.items()}
    if isinstance(value, list):
        return [as_round(x, n) for x in value]
    return value


class JudgeDayTests(unittest.TestCase):
    def reasons(self, a):
        decl = a["declaration"]
        day = a["days"][0]
        return {cand: analyze_cr.judge_day(cand, decl["attempts"][0], decl, day, True)
                for cand in day["reports"]}

    def test_a_later_rounds_day_without_the_split_is_not_judged(self):
        for cand, day in self.reasons(as_round(mk.archive("L3"), 2)).items():
            with self.subTest(cand=cand):
                self.assertEqual(day["status"], "not_judged")
                self.assertIn("latency_regime_series_absent", day["reasons"])
                self.assertEqual(day["tests"]["latency_rule"], "not_judged")

    def test_a_later_rounds_day_with_the_split_is_judged_by_it(self):
        a = as_round(mk.archive("L3"), 2)
        for r in a["days"][0]["reports"].values():
            r["latency_regimes"] = judge(clear=[30] * 100, backlog=[300] * 100)
        for cand, day in self.reasons(a).items():
            with self.subTest(cand=cand):
                self.assertNotIn("latency_regime_series_absent", day["reasons"])
                self.assertEqual((day["tests"]["latency_rule"], day["tests"]["passes"]), ("fail", False))

    def test_round_one_days_never_read_the_split(self):
        for cand, day in self.reasons(mk.archive("L3")).items():
            with self.subTest(cand=cand):
                self.assertNotIn("latency_regime_series_absent", day["reasons"])
                self.assertIn("p95", day["tests"])
                self.assertNotIn("latency_rule", day["tests"])


if __name__ == "__main__":
    unittest.main()
