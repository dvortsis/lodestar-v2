#!/usr/bin/env python3
"""The macOS nightly reports each shard as it ended (X-ci-trim).

Its scripts are inline in macos-nightly.yml; this file extracts and runs them with
a stand-in `gh`. ci.yml's changes job runs it on every pull request.

Run: python3 -I .github/scripts/test_macos_nightly.py
"""

import json
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

WORKFLOWS = Path(__file__).resolve().parents[1] / "workflows"
TEXT = (WORKFLOWS / "macos-nightly.yml").read_text(encoding="utf-8")
SHARDS = ("lib", "bins", "tests-a", "tests-b")
OK, FAILED, IDLE = ("success", True), ("failure", True), ("cancelled", False)


def job(name, text=TEXT):
    return re.search(rf"^  {re.escape(name)}:\n(.*?)(?=^  \S|\Z)", text, re.M | re.S).group(1)


def last_script(body):
    found = re.findall(r"^        run: \|\n((?:          .*\n|\n)+)", body, re.M)[-1]
    return "\n".join(line[10:] for line in found.splitlines()) + "\n"


def listing(first, second=None, **changes):
    """The API's answer for a run: `first` and `second` map a shard to (conclusion, started)."""
    jobs = [("test", s, r) for s, r in first.items()] + [("second try", s, r) for s, r in (second or {}).items()]
    jobs = [{"name": f"{t} (macos-latest, {s})", "conclusion": c, "runner_name": "GitHub Actions 7" if ran else ""}
            for t, s, (c, ran) in jobs]
    jobs.append({"name": "macOS result", "conclusion": None, "runner_name": "GitHub Actions 8"})
    return {"total_count": len(jobs), "jobs": jobs, **changes}


def night(**results):
    return {s: results.get(s.replace("-", "_"), OK) for s in SHARDS}


def run(code, answers, **env):
    """Runs `code` with a `gh` that answers from `answers` (path prefix: JSON) and logs
    each call and its body. Returns (exit code, output, calls, step output, summary)."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        (tmp / "answers.json").write_text(json.dumps(answers))
        gh = tmp / "gh"
        gh.write_text(f'''#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
body = json.load(sys.stdin) if "--input" in args else None
with open({str(tmp / "calls")!r}, "a") as f:
    f.write(json.dumps([args[1], "--method" in args and args[args.index("--method") + 1], body]) + "\\n")
if body is None:
    found = [v for k, v in json.load(open({str(tmp / "answers.json")!r})).items() if args[1].startswith("repos/o/r/" + k)]
    if not found or found[0] is None:
        sys.exit(1)
    print(json.dumps(found[0]))
''')
        gh.chmod(0o755)
        for f in ("out", "summary", "calls"):
            (tmp / f).touch()
        r = subprocess.run(["bash", "-e", "-c", code], capture_output=True, text=True, env={
            "PATH": f"{tmp}:/usr/local/bin:/usr/bin:/bin", "REPO": "o/r", "RUN_ID": "99", "RUN_NUMBER": "10",
            "JOBS": "repos/o/r/actions/runs/99/jobs?per_page=100", "RETRY_SECONDS": "0", "EVENT": "schedule",
            "ON_MAIN": "true", "SHA": "abc", "RUN_URL": "https://x/99",
            "GITHUB_OUTPUT": str(tmp / "out"), "GITHUB_STEP_SUMMARY": str(tmp / "summary"), **env})
        calls = [json.loads(line) for line in (tmp / "calls").read_text().splitlines()]
        return r.returncode, r.stdout + r.stderr, calls, (tmp / "out").read_text(), (tmp / "summary").read_text()


class Report(unittest.TestCase):
    def report(self, now, before=None, issues=(), **env):
        answers = {"actions/runs/99/": now, "actions/runs/98/": before,
                   "actions/workflows/": {"workflow_runs": [{"id": 99, "run_number": 10}, {"id": 97, "run_number": 8},
                                                            {"id": 98, "run_number": 9}] if before else
                                          [{"id": 99, "run_number": 10}]},
                   "issues?": list(issues)}
        rc, out, calls, _, summary = run(last_script(job("report")), answers, **env)
        return rc, out, [(path.split("repos/o/r/")[1], body) for path, _, body in calls if body], summary

    def test_four_passes_are_green_and_leave_no_issue(self):
        rc, out, writes, summary = self.report(listing(night()))
        self.assertEqual((rc, writes), (0, []), out)
        self.assertEqual(summary.count("| passed |"), 4)

    def test_a_shard_without_a_machine_is_not_run_and_never_green(self):
        for second in (None, {"lib": IDLE}):
            rc, out, writes, summary = self.report(listing(night(lib=IDLE), second), listing(night()))
            self.assertEqual((rc, writes), (1, []), out)
            self.assertIn("| lib | not run |", summary)
            self.assertIn("not run, no machine: lib", out)

    def test_a_second_try_counts(self):
        self.assertEqual(self.report(listing(night(lib=IDLE), {"lib": OK}))[0], 0)
        rc, _, writes, summary = self.report(listing(night(lib=IDLE), {"lib": FAILED}))
        self.assertEqual((rc, len(writes)), (1, 1))
        self.assertIn("| lib | failed |", summary)

    def test_anything_but_success_with_a_machine_is_a_failure(self):
        for word in ("failure", "cancelled", "timed_out", "abandoned", "skipped", "a_new_word", ""):
            with self.subTest(word):
                rc, _, writes, _ = self.report(listing(night(tests_a=(word, True))))
                self.assertEqual(rc, 1)
                self.assertEqual([w[0] for w in writes], ["issues"])
                self.assertEqual(writes[0][1]["labels"], ["nightly-macos"])
                self.assertIn("Failed: tests-a.", writes[0][1]["body"])

    def test_one_open_issue_is_updated_and_a_pull_request_is_not_one(self):
        rc, _, writes, _ = self.report(listing(night(bins=FAILED)),
                                       issues=[{"number": 9}, {"number": 7}, {"number": 3, "pull_request": {}}])
        self.assertEqual((rc, [w[0] for w in writes]), (1, ["issues/7/comments"]))

    def test_two_nights_without_a_result_open_the_issue(self):
        idle = listing(night(lib=IDLE), {"lib": IDLE})
        rc, _, writes, _ = self.report(idle, idle)
        self.assertEqual((rc, [w[0] for w in writes]), (1, ["issues"]))
        self.assertIn("two nights running", writes[0][1]["body"])
        self.assertNotIn("Failed:", writes[0][1]["body"])
        # Another shard the night before, or its second try passing, isn't two nights.
        for before in (listing(night(bins=IDLE)), listing(night(lib=IDLE), {"lib": OK})):
            self.assertEqual(self.report(idle, before)[2], [])

    def test_a_night_before_that_cant_be_read_is_reported(self):
        idle = listing(night(lib=IDLE), {"lib": IDLE})
        rc, _, writes, _ = self.report(idle, listing(night(), total_count=99))
        self.assertEqual((rc, len(writes)), (1, 1))

    def test_the_issue_closes_only_when_all_four_pass(self):
        rc, _, writes, _ = self.report(listing(night()), issues=[{"number": 7}])
        self.assertEqual((rc, [w[0] for w in writes]), (0, ["issues/7/comments", "issues/7"]))
        self.assertEqual(writes[1][1]["state"], "closed")
        self.assertEqual(self.report(listing(night(lib=IDLE)), listing(night()), issues=[{"number": 7}])[2], [])

    def test_a_run_off_main_leaves_the_issue_alone(self):
        for now, want in ((listing(night(lib=FAILED)), 1), (listing(night()), 0)):
            rc, _, writes, _ = self.report(now, issues=[{"number": 7}], ON_MAIN="false", EVENT="workflow_dispatch")
            self.assertEqual((rc, writes), (want, []))

    def test_jobs_that_cant_be_read_fail(self):
        missing = listing({s: OK for s in SHARDS[1:]})
        for now in (None, missing, listing(night(), total_count=99), listing(night(lib=(None, True)))):
            self.assertEqual(self.report(now)[0], 1)


class SecondTry(unittest.TestCase):
    def shards(self, now):
        rc, _, _, out, _ = run(last_script(job("unstarted")), {"actions/runs/99/": now})
        return rc, out

    def test_only_shards_without_a_machine_are_tried_again(self):
        self.assertEqual(self.shards(listing(night(lib=IDLE, bins=FAILED, tests_a=("cancelled", True)))),
                         (0, 'shards=[{"shard":"lib"}]\n'))
        self.assertEqual(self.shards(listing(night())), (0, "shards=[]\n"))

    def test_an_incomplete_listing_fails(self):
        for now in (None, listing(night(), total_count=99), listing(night(lib=(None, False))), listing({"lib": IDLE})):
            self.assertEqual(self.shards(now), (1, ""))


class Workflow(unittest.TestCase):
    def test_both_tries_run_ci_ymls_script_over_every_shard(self):
        import sys
        sys.path.insert(0, str(Path(__file__).resolve().parent))
        import test_shards
        self.assertEqual(SHARDS, test_shards.SHARDS)
        self.assertIn(f"shard: [{', '.join(SHARDS)}]", job("test"))
        want = re.search(r"if: runner\.os != 'Windows'\n(        shell: bash\n.*?exit \"\$rc\"\n)",
                         job("test", (WORKFLOWS / "ci.yml").read_text(encoding="utf-8")), re.S).group(1)
        steps = [job(name).split("    steps:\n", 1)[1].rstrip() for name in ("test", "again")]
        self.assertEqual(steps[0], steps[1])
        self.assertIn(want, steps[0])

    def test_only_the_report_job_can_write_and_it_checks_nothing_out(self):
        self.assertRegex(TEXT, r"\npermissions:\n  contents: read\n\n")
        self.assertEqual(TEXT.count(": write"), 1)
        report = job("report")
        self.assertIn("    permissions:\n      actions: read\n      issues: write\n", report)
        self.assertNotIn("uses:", report)
        self.assertNotIn("${{", last_script(report))

    def test_the_report_always_runs_and_alone_decides(self):
        self.assertIn("    needs: [test, unstarted, again]\n    if: always()\n", job("report"))
        for name in ("test", "again"):
            self.assertIn("    continue-on-error: true\n", job(name))
        self.assertNotIn("continue-on-error", job("report"))

    def test_ci_yml_runs_no_macos_job(self):
        self.assertNotIn("macos-latest", (WORKFLOWS / "ci.yml").read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
