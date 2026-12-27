#!/usr/bin/env python3
"""Tests for gates_v1.py and .github/workflows/gates-v1.yml.

Run: python3 -I .github/scripts/test_gates_v1.py
"""

import importlib.util
import inspect
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
import unittest.mock
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / ".github/scripts/gates_v1.py"
spec = importlib.util.spec_from_file_location("gates_v1", SCRIPT)
gates = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gates)

WORKFLOW = (ROOT / ".github/workflows/gates-v1.yml").read_text()
# A stand-in chaos test: fails on the seeds it's told to ($ONCE: only the first
# time), prints what a real failure would, and logs each call.
CHAOS = """#!/bin/bash
echo "$LODESTAR_CHAOS_SEEDS $*" >> "$CALLS"
echo "PLANTED-OUTPUT"
seed=${LODESTAR_CHAOS_SEEDS%%..*}
case " $BAD " in *" $seed "*) echo "PLANTED-OUTPUT" >&2; exit 101;; esac
case " $ONCE " in *" $seed "*) [ "$(grep -c "^$seed\.\." "$CALLS")" -gt 1 ] || { echo "PLANTED-ONCE"; exit 101; };; esac
case " $NONE " in *" $seed "*) echo "test result: ok. 0 passed; 0 failed"; exit 0;; esac
echo "test result: ok. 1 passed; 0 failed"
"""


class Scratch(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.results = gates.Results(self.tmp / "r.json")
        out = unittest.mock.patch("sys.stdout", new=open(self.tmp / "said", "w"))
        out.start()
        self.addCleanup(lambda: (sys.stdout.close(), out.stop()))

    def said(self):
        sys.stdout.flush()
        return (self.tmp / "said").read_text()

    def saved(self):
        return json.loads((self.tmp / "r.json").read_text())


class Chaos(Scratch):
    TEST = "long_seeds_fleet"

    @classmethod
    def setUpClass(cls):
        """A key pair of the test's own, not the one in fuzz/findings.pem."""
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.key, cls.cert = Path(tmp.name) / "key", Path(tmp.name) / "cert"
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=test", "-days", "2",
                        "-keyout", str(cls.key), "-out", str(cls.cert)], check=True, capture_output=True)

    def setUp(self):
        super().setUp()
        cert = unittest.mock.patch.object(gates, "CERT", str(self.cert))
        cert.start()
        self.addCleanup(cert.stop)

    def opened(self, seed):
        """What was kept of `seed`'s runs, opened as fuzz/README.md says."""
        return subprocess.run(["openssl", "cms", "-decrypt", "-binary", "-inform", "PEM", "-inkey", str(self.key),
                               "-in", str(self.tmp / f"{self.TEST}-{seed}.pem")],
                              check=True, capture_output=True).stdout.decode()

    def kept(self):
        return sorted(p.name for p in self.tmp.glob("*.pem"))

    def run_chaos(self, bad="", none="", seconds=3, binary=None, once="", **least):
        """One test, whose clock moves a second a look, from week 1. A failing
        seed's own look costs the others one."""
        exe = self.tmp / "exe"
        exe.write_text(CHAOS)
        exe.chmod(0o755)
        calls = self.tmp / "calls"
        calls.write_text("")
        ticks = iter(range(10_000))
        with (unittest.mock.patch.object(gates, "CHAOS", [("chaos_fleet", self.TEST)]),
              unittest.mock.patch.object(gates, "binary", binary or (lambda _: str(exe))),
              unittest.mock.patch.dict(os.environ, {"CALLS": str(calls), "BAD": bad, "NONE": none, "ONCE": once})):
            gates.chaos(self.results, seconds=seconds, now=7 * 86400 + 5, clock=lambda: next(ticks),
                        **{"least": 1, **least})
        return self.saved()[f"chaos: {self.TEST}"], calls.read_text().splitlines()

    def test_it_runs_one_seed_at_a_time_until_the_time_is_up(self):
        got, calls = self.run_chaos()
        self.assertEqual(calls, [f"{s}..{s + 1} --ignored --exact {self.TEST}" for s in range(10_000, 10_003)])
        self.assertEqual(got, {"state": "passed", "detail": "seeds 10000..10003", "attempt": 1})

    def test_a_failure_names_its_seeds_and_none_of_the_output(self):
        # The test's own error output would go straight to the job's log.
        kept = os.dup(2)
        try:
            with open(self.tmp / "errors", "w") as f:
                os.dup2(f.fileno(), 2)
                got, calls = self.run_chaos(bad="10001", seconds=4)
        finally:
            os.dup2(kept, 2)
            os.close(kept)
        self.assertEqual(got, {"state": "failed", "detail": "seeds 10000..10003, failing: 10001 (3 of 3 again)", "attempt": 1})
        self.assertNotIn("PLANTED", self.said() + (self.tmp / "errors").read_text())
        # Nor in any file the job uploads.
        self.assertEqual(self.kept(), [f"{self.TEST}-10001.pem"])
        for path in (self.tmp / "r.json", self.tmp / f"{self.TEST}-10001.pem"):
            self.assertNotIn("PLANTED", path.read_text())
        self.assertEqual([c.split("..")[0] for c in calls], ["10000", *["10001"] * 4, "10002"])

    def test_the_key_opens_what_every_run_of_a_failing_seed_printed(self):
        self.run_chaos(bad="10001", seconds=4)
        text = self.opened(10001)
        self.assertEqual(text.count("PLANTED-OUTPUT"), 8)  # both its outputs, four times
        self.assertIn(f"=== {self.TEST}, seed 10001, the first run ===", text)
        self.assertIn(f"=== {self.TEST}, seed 10001, run again, 3 of 3 ===", text)
        self.assertEqual(text.count("(exit 101)"), 4)

    def test_a_seed_that_passes_when_run_again_has_still_failed(self):
        got, calls = self.run_chaos(once="10001", seconds=4)
        self.assertEqual(got, {"state": "failed", "detail": "seeds 10000..10003, failing: 10001 (0 of 3 again)", "attempt": 1})
        self.assertEqual(self.opened(10001).count("PLANTED-ONCE"), 1)

    def test_running_seeds_again_has_a_time_of_its_own(self):
        """It takes none of the other seeds', and seeds that hang can't take the job's."""
        seeds = " ".join(str(s) for s in range(10_000, 10_100))
        with unittest.mock.patch.object(gates, "AGAIN_SECONDS", 7):
            got, calls = self.run_chaos(bad=seeds, seconds=50)
        self.assertEqual(got["detail"], "seeds 10000..10005, failing: 10000 (3 of 3 again), 10001 (2 of 2 again), "
                         "10002 (no time to run it again), 10003 (no time to run it again), 10004 (no time to run it again)")
        self.assertEqual((len(calls), len(self.kept())), (10, gates.MAX_FAILING))
        minutes = int(re.search(r"(?s)\n  checks:.*?timeout-minutes: (\d+)", WORKFLOW).group(1))
        # Half an hour for the builds, the relevance sets and a last seed that hangs.
        self.assertGreaterEqual(minutes, (len(gates.CHAOS) * gates.CHAOS_SECONDS + gates.AGAIN_SECONDS) // 60 + 30)

    def test_what_cant_be_encrypted_is_kept_nowhere(self):
        partial = self.tmp / "openssl"  # ends early and says it's fine, as on a full disk
        partial.write_text("#!/bin/bash\ncat > /dev/null; echo '-----BEGIN CMS-----'\n")
        partial.chmod(0o755)
        for env, cert in (({}, str(self.tmp / "none")), ({"PATH": f"{self.tmp}:{os.environ['PATH']}"}, str(self.cert)),
                          ({"PATH": "/nonexistent"}, str(self.cert))):
            with unittest.mock.patch.dict(os.environ, env), unittest.mock.patch.object(gates, "CERT", cert):
                self.assertEqual(gates.failed_seed("/bin/false", self.TEST, 7, b"PLANTED", self.tmp, lambda: 1),
                                 "7 (3 of 3 again)")
            self.assertEqual(self.kept(), [])
        said = self.said()
        self.assertEqual(said.count(f"::error::The output of {self.TEST} on seed 7 couldn't be encrypted"), 3)
        self.assertNotIn("PLANTED", said)

    def test_it_stops_after_enough_failing_seeds(self):
        got, calls = self.run_chaos(bad=" ".join(str(s) for s in range(10_000, 10_100)), seconds=50)
        self.assertEqual((got["state"], len(calls)), ("failed", gates.MAX_FAILING * (1 + gates.AGAIN)))

    def test_too_few_seeds_dont_pass(self):
        got, calls = self.run_chaos(least=4)
        self.assertEqual((got["state"], len(calls)), ("failed", 3))
        self.assertFalse(self.results.passed())
        self.assertEqual(self.run_chaos(least=3)[0]["state"], "passed")
        self.assertTrue(self.results.passed())
        # As the job runs it.
        self.assertEqual(inspect.signature(gates.chaos).parameters["least"].default, 20)

    def test_a_test_that_ran_nothing_or_didnt_build_or_hung_fails(self):
        self.assertEqual(self.run_chaos(none="10000")[0]["state"], "failed")
        self.assertEqual(self.run_chaos(binary=lambda _: None)[0]["state"], "failed")
        slow = self.tmp / "slow"
        slow.write_text("#!/bin/bash\necho PLANTED\nexec sleep 60\n")
        slow.chmod(0o755)
        with unittest.mock.patch.object(gates, "SEED_TIMEOUT", 2):
            ok, output = gates.run_seed(str(slow), self.TEST, 1)
        self.assertFalse(ok)
        self.assertEqual(output, b"PLANTED\n\n(stopped: it ran out of time)\n")

    def test_no_week_repeats_anothers_seeds(self):
        week = 7 * 86400
        self.assertEqual(gates.first_seed(week * 9 - 1) + 10_000, gates.first_seed(week * 9))
        # Even the fastest test can't use up a week's seeds.
        self.assertLess(gates.CHAOS_SECONDS / 0.1, 10_000)

    def test_every_long_seed_test_in_the_tree_is_listed(self):
        tests = ROOT / "crates/crawler-sim/tests"
        # Every ignored test of a file that reads the seeds, however it's written.
        found = [(p.stem, name) for p in sorted(tests.glob("*.rs"))
                 if "LODESTAR_CHAOS_SEEDS" in p.read_text()
                 for name in re.findall(r"#\[ignore[^\]]*\](?:\s*#\[[^\]]*\])*\s*(?:async )?fn (\w+)", p.read_text())]
        self.assertEqual(sorted(found), sorted(gates.CHAOS))
        named = [(p.stem, name) for p in sorted(tests.glob("*.rs"))
                 for name in re.findall(r"fn (long_seeds_\w+)", p.read_text())]
        self.assertEqual(sorted(named), sorted(gates.CHAOS))


class Fuzz(Scratch):
    def run_fuzz(self, script, names=("bencode", "krpc"), took=gates.FUZZ_SECONDS):
        """`took`: the seconds each target's run seems to take."""
        clock = iter(range(0, 1000 * took, took))
        root = self.tmp / "root"
        (root / "fuzz/fuzz_targets").mkdir(parents=True, exist_ok=True)
        for t in ("bencode", "krpc"):
            (root / f"fuzz/fuzz_targets/{t}.rs").write_text("")
        (root / "fuzz/run-shard.sh").write_text(script)
        with (unittest.mock.patch.object(gates, "ROOT", root),
              unittest.mock.patch.dict(os.environ, {"RUNNER_TEMP": str(self.tmp)})):
            gates.fuzz(self.results, list(names), clock=lambda: next(clock))
        return {k: v["state"] for k, v in self.saved().items()}

    PASSES = 'echo "passed=$(jq -r ".[0]" <<<"$TARGETS")" >> "$GITHUB_OUTPUT"; echo any_failed=false >> "$GITHUB_OUTPUT"\n'

    def test_each_target_runs_alone_for_its_time(self):
        log = self.tmp / "log"
        got = self.run_fuzz(f'echo "$TARGETS $FUZZ_SECONDS" >> {log}\n' + self.PASSES)
        self.assertEqual(got, {"fuzz: bencode": "passed", "fuzz: krpc": "passed"})
        self.assertEqual(log.read_text().splitlines(), ['["bencode"] 1800', '["krpc"] 1800'])

    def test_only_a_run_that_says_it_passed_has(self):
        self.assertEqual(set(self.run_fuzz("echo any_failed=true >> $GITHUB_OUTPUT\n").values()), {"failed"})
        self.assertEqual(set(self.run_fuzz("exit 0\n").values()), {"failed"})
        self.assertEqual(set(self.run_fuzz(self.PASSES + "exit 1\n").values()), {"failed"})
        # One target's pass isn't the next one's.
        first = 'test "$TARGETS" = \'["bencode"]\' || exit 0\n' + self.PASSES
        self.assertEqual(self.run_fuzz(first), {"fuzz: bencode": "passed", "fuzz: krpc": "failed"})

    def test_a_run_that_ended_early_hasnt_passed(self):
        self.assertEqual(set(self.run_fuzz(self.PASSES, took=gates.FUZZ_SECONDS - 1).values()), {"failed"})
        self.assertIn("ended after 1799 s of 1800", self.said())

    def test_an_odd_target_list_is_refused(self):
        for names in ([], ["nope"], ["../x"]):
            with self.assertRaises(SystemExit):
                self.run_fuzz(self.PASSES, names)

    def test_the_shards_hold_every_target_once_and_end_in_time(self):
        self.assertGreater(len(gates.targets()), 50)
        with unittest.mock.patch.object(gates, "ROOT", self.tmp), self.assertRaises(SystemExit):
            gates.plan("workflow_dispatch")
        shards = gates.shards(gates.targets())
        self.assertEqual(sorted(t for s in shards for t in s["targets"]), gates.targets())
        minutes = int(re.search(r"(?s)\n  fuzz:.*?timeout-minutes: (\d+)", WORKFLOW).group(1))
        self.assertLess(minutes, 360)
        for s in shards:
            # Ten minutes a target for its build and any slow inputs.
            self.assertLessEqual(len(s["targets"]) * (gates.FUZZ_SECONDS // 60 + 10), minutes)


class Relevance(Scratch):
    def test_each_set_is_gated(self):
        calls = []

        def run(args, **_):
            calls.append(args)
            return subprocess.CompletedProcess(args, 1 if "--dir" in args else 0)

        with unittest.mock.patch.object(subprocess, "run", run):
            gates.relevance(self.results)
        self.assertTrue(all(c[-1] == "--gate" for c in calls))
        self.assertEqual({k: v["state"] for k, v in self.saved().items()},
                         {"relevance: synthetic": "passed", "relevance: real names": "failed"})


class Summary(unittest.TestCase):
    def full(self, event="schedule"):
        return {i: {"state": "passed", "detail": ""} for i in gates.plan(event)}

    def summary(self, found, event="schedule", **jobs):
        jobs = {"plan": "success", "checks": "success",
                "fuzz": "success" if event == "workflow_dispatch" else "skipped", **jobs}
        return gates.summary(event, found, jobs, "abc123", "main", "2")

    def test_a_job_that_didnt_succeed_doesnt_pass_on_earlier_results(self):
        for event in ("schedule", "workflow_dispatch"):
            for job in ("plan", "checks", "fuzz"):
                for result in ("failure", "cancelled", "skipped", ""):
                    if (event, job, result) == ("schedule", "fuzz", "skipped"):
                        continue
                    text, ok = self.summary(self.full(event), event, **{job: result})
                    self.assertFalse(ok, (event, job, result))
                    self.assertIn("NOT passed", text)
                    self.assertIn(f"{job}: {result or 'unknown'}", text)

    def test_only_every_planned_item_passing_passes(self):
        for event in ("schedule", "workflow_dispatch"):
            text, ok = self.summary(self.full(event), event)
            self.assertTrue(ok)
            self.assertIn(": passed\n", text)
            self.assertIn("Commit `abc123`, ref `main`, attempt 2.", text)
            for item in gates.plan(event):
                for state, shown in [("failed", "**failed**"), ("running", "**cut short**"), (None, "**not run**"),
                                     ("odd", "**unreadable**")]:
                    found = self.full(event)
                    if state is None:
                        del found[item]
                    else:
                        found[item]["state"] = state
                    text, ok = self.summary(found, event)
                    self.assertFalse(ok, (item, state))
                    self.assertIn("NOT passed", text)
                    self.assertIn(f"| {item} | {shown} |", text)

    def test_nothing_at_all_reads_as_not_run(self):
        text, ok = self.summary({})
        self.assertFalse(ok)
        self.assertEqual(text.count("**not run**"), len(gates.plan("schedule")))

    def test_a_weekly_run_says_it_isnt_the_candidates(self):
        self.assertIn("## Weekly long checks, without fuzzing: passed\n", self.summary(self.full())[0])
        text = self.summary(self.full("workflow_dispatch"), "workflow_dispatch")[0]
        self.assertIn("## 1.0 long checks: passed\n", text)
        self.assertEqual(text.count("| fuzz: "), len(gates.targets()))
        # A weekly run's results don't pass a manual one.
        self.assertFalse(self.summary(self.full(), "workflow_dispatch")[1])

    def test_the_command_reads_every_file_and_exits_by_the_verdict(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            items = list(self.full().items())
            for name, part in [("a", items[:3]), ("b", items[3:])]:
                (tmp / name).mkdir()
                (tmp / name / "r.json").write_text(json.dumps({i: {**r, "attempt": 1} for i, r in part}))

            def run():
                return subprocess.run([sys.executable, "-I", str(SCRIPT), "summary", str(tmp)], text=True,
                                      capture_output=True, env={"GITHUB_EVENT_NAME": "schedule", "GITHUB_SHA": "abc",
                                                                "GITHUB_REF_NAME": "main", "GITHUB_RUN_ATTEMPT": "1",
                                                                "PLAN": "success", "CHECKS": "success", "FUZZ": "skipped",
                                                                "GITHUB_STEP_SUMMARY": str(tmp / "s.md")})

            self.assertEqual(run().returncode, 0)
            self.assertIn("without fuzzing: passed", (tmp / "s.md").read_text())
            for broken in ("{", "[]", "3"):
                (tmp / "b/r.json").write_text(broken)
                r = run()
                self.assertEqual(r.returncode, 1, broken)
                self.assertIn("**not run**", r.stdout)
                self.assertIn("couldn't be read: b/r.json", r.stdout)
            # Even one whose items all have a result elsewhere: it may hold a failure.
            (tmp / "c.json").write_text(json.dumps({i: {**r, "attempt": 2} for i, r in items}))
            self.assertEqual(run().returncode, 1)
            (tmp / "b/r.json").unlink()
            self.assertEqual(run().returncode, 0)

    def verdict(self, *attempts):
        """The same whatever order the files are read in."""
        first, last = (self.verdict_in(order, attempts) for order in (1, -1))
        self.assertEqual(first, last, attempts)
        return first

    def verdict_in(self, order, attempts):
        """The verdict on one item, from its state in each attempt (None: no
        result), every other item having passed at once."""
        item = gates.plan("workflow_dispatch")[-1]
        with tempfile.TemporaryDirectory() as tmp:
            for n, state in enumerate(attempts, 1):
                results = {i: r for i, r in self.full("workflow_dispatch").items() if i != item} if n == 1 else {}
                if state:
                    results[item] = {"state": state, "detail": f"ran {n}"}
                (Path(tmp) / f"{5 + order * n}.json").write_text(
                    json.dumps({i: {**r, "attempt": n} for i, r in results.items()}))
            found, unread = gates.read(tmp)
        self.assertEqual(unread, [])
        text, ok = self.summary(found, "workflow_dispatch")
        row = next((line for line in text.splitlines() if line.startswith(f"| {item} |")))
        return ok, row.split(" | ", 1)[1], "Start a new run" in text

    def test_running_a_job_again_never_takes_back_a_failure(self):
        for attempts, detail in [(("failed", "passed"), "attempt 1: ran 1"),
                                 (("passed", "failed", "passed"), "attempt 2: ran 2"),
                                 (("failed", "running"), "attempt 1: ran 1"),
                                 (("failed", None, None), "attempt 1: ran 1")]:
            self.assertEqual(self.verdict(*attempts), (False, f"**failed** | {detail} |", True), attempts)

    def test_running_a_job_again_makes_good_what_didnt_finish(self):
        for before in ("running", None):
            self.assertEqual(self.verdict(before, "passed"), (True, "passed | ran 2 |", False), before)
        self.assertEqual(self.verdict("passed", "running")[:2], (False, "**cut short** | ran 2 |"))


class Exits(Scratch):
    def test_each_job_fails_when_an_item_does(self):
        with unittest.mock.patch.dict(os.environ, {"TARGETS": '["krpc"]'}):
            for command in ("chaos", "relevance", "fuzz"):
                for states, code in [(["passed", "passed"], 0), (["passed", "failed"], 1), (["running"], 1), ([], 1)]:
                    def run(results, *_, states=states):
                        for i, state in enumerate(states):
                            results.set(f"item {i}", state)

                    with unittest.mock.patch.object(gates, command, run):
                        self.assertEqual(gates.main(["", command, str(self.tmp / "e.json")]), code, (command, states))


class Workflow(unittest.TestCase):
    def test_it_starts_weekly_or_by_hand_and_holds_nothing(self):
        on = re.search(r"(?ms)^on:\n(.*?)^\S", WORKFLOW).group(1)
        self.assertEqual(on.split(), ["schedule:", "-", "cron:", '"23', "17", "*", "*", '6"', "workflow_dispatch:"])
        self.assertEqual(re.findall(r"(?m)^ *permissions:.*\n.*\n", WORKFLOW), ["permissions:\n  contents: read\n"])
        self.assertNotIn("secrets.", WORKFLOW)
        checkouts = WORKFLOW.count("actions/checkout@")
        self.assertEqual(WORKFLOW.count("          persist-credentials: false\n"), checkouts)
        # Caches are read, never saved.
        self.assertNotRegex(WORKFLOW, r"actions/cache(/save)?@")
        self.assertEqual(WORKFLOW.count("Swatinem/rust-cache@"), WORKFLOW.count('          save-if: "false"\n'))

    def test_a_stopped_job_still_uploads_what_it_did(self):
        job = WORKFLOW.split("\n  checks:\n")[1].split("\n  fuzz:\n")[0]
        relevance, upload = job.split("gates_v1.py relevance")
        self.assertIn("      - if: ${{ !cancelled() }}\n        run: python3 -I ", relevance)
        self.assertIn("      - if: always()\n        uses: actions/upload-artifact@", upload)
        fuzz = WORKFLOW.split("\n  fuzz:\n")[1].split("\n  summary:\n")[0].split("gates_v1.py fuzz")[1]
        self.assertEqual(re.findall(r"(?m)^      - (.*)\n        uses: (\S+)@", fuzz),
                         [("if: always()", "actions/upload-artifact")] * 2)

    def test_every_attempt_keeps_its_results(self):
        names = re.findall(r"          name: (gates-results-.*)\n          path: \$\{\{ runner.temp \}\}/results\n", WORKFLOW)
        self.assertEqual(names, ["gates-results-checks-attempt-${{ github.run_attempt }}",
                                 "gates-results-fuzz-${{ matrix.shard }}-attempt-${{ github.run_attempt }}"])
        self.assertNotIn("overwrite", WORKFLOW)
        self.assertIn("          pattern: gates-results-*\n", WORKFLOW)

    def test_only_a_run_by_hand_fuzzes(self):
        job = WORKFLOW.split("\n  fuzz:\n")[1].split("\n    steps:\n")[0]
        self.assertEqual(re.findall(r"(?m)^    if: (.*)$", job), ["github.event_name == 'workflow_dispatch'"])

    def test_no_expression_reaches_a_command(self):
        for run in re.findall(r"(?m)^ *(?:- )?run: (.*(?:\n {10,}.*)*)", WORKFLOW):
            self.assertNotIn("${{", run)

    def test_the_summary_always_runs_after_everything(self):
        job = WORKFLOW.split("\n  summary:\n")[1]
        self.assertIn("    needs: [plan, checks, fuzz]\n    if: always()\n", job)
        step = job.split("      - if: always()\n")[1]
        self.assertIn("run: python3 -I .github/scripts/gates_v1.py summary", step)
        for name in ("plan", "checks", "fuzz"):
            self.assertIn(f"          {name.upper()}: ${{{{ needs.{name}.result }}}}\n", step)
        # Three fuzz machines beside the one for chaos and relevance.
        self.assertIn("      max-parallel: 3\n", WORKFLOW)


if __name__ == "__main__":
    unittest.main()
