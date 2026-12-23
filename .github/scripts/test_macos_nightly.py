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
    jobs = [{"name": f"{t} (macos-latest, {s})", "conclusion": c, "runner_name": "GitHub Actions 7" if ran else "",
             "steps": [{"conclusion": "success"}, {"conclusion": "skipped"}] if ran else []}
            for t, s, (c, ran) in jobs]
    jobs.append({"name": "macOS result", "conclusion": None, "runner_name": "GitHub Actions 8"})
    return {"total_count": len(jobs), "jobs": jobs, **changes}


def night(**results):
    return {s: results.get(s.replace("-", "_"), OK) for s in SHARDS}


def run(code, answers, **env):
    """Runs `code` with a `gh` that answers from `answers` (the exact path: JSON; anything
    else fails) and logs each call's path, method and body. Returns (exit code, output, calls, step output, summary)."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        (tmp / "answers.json").write_text(json.dumps(answers))
        gh = tmp / "gh"
        gh.write_text(f'''#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
body = json.load(sys.stdin) if "--input" in args else None
with open({str(tmp / "calls")!r}, "a") as f:
    f.write(json.dumps([args[1], args[args.index("--method") + 1] if "--method" in args else "POST" if body else "GET", body]) + "\\n")
if body is None or args[1] == "repos/o/r/labels":
    answer = json.load(open({str(tmp / "answers.json")!r})).get(args[1].removeprefix("repos/o/r/"))
    if answer is None:
        sys.exit(1)
    print(json.dumps(answer))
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


JOBS = "actions/runs/{}/jobs?per_page=100"
RUNS = "actions/workflows/macos-nightly.yml/runs?{}branch=main&per_page=20"
ISSUES = "issues?labels=nightly-macos&state=open&per_page=100"


class Report(unittest.TestCase):
    def report(self, now, before=None, issues=(), newest=10, label=None, **env):
        nights = [{"id": 99, "run_number": 10}, {"id": 97, "run_number": 7}, {"id": 98, "run_number": 8}]
        manual = {"id": 96, "run_number": 9}  # on main since the night before
        answers = {JOBS.format(99): now, JOBS.format(98): before, "labels": label,
                   RUNS.format("event=schedule&"): {"workflow_runs": nights if before else nights[:1]},
                   RUNS.format(""): {"workflow_runs": [*nights, manual, {"id": 1, "run_number": newest}]},
                   ISSUES: None if issues is None else list(issues)}
        rc, out, calls, _, summary = run(last_script(job("report")), answers, **env)
        writes = [(method, path.removeprefix("repos/o/r/"), body) for path, method, body in calls if method != "GET"]
        self.assertEqual([w[1] for w in writes if w[1] == "labels"], ["labels"] * any(w[1] == "issues" for w in writes))
        return rc, out, [w for w in writes if w[1] != "labels"], summary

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
                self.assertEqual([w[:2] for w in writes], [("POST", "issues")])
                self.assertEqual(writes[0][2]["labels"], ["nightly-macos"])
                self.assertIn("Failed: tests-a.", writes[0][2]["body"])

    def test_one_open_issue_is_updated_and_a_pull_request_is_not_one(self):
        rc, _, writes, _ = self.report(listing(night(bins=FAILED)),
                                       issues=[{"number": 9}, {"number": 7}, {"number": 3, "pull_request": {}}])
        self.assertEqual((rc, [w[:2] for w in writes]), (1, [("POST", "issues/7/comments")]))

    def test_two_nights_without_a_result_open_the_issue(self):
        idle = listing(night(lib=IDLE), {"lib": IDLE})
        rc, _, writes, _ = self.report(idle, idle)
        self.assertEqual((rc, [w[:2] for w in writes]), (1, [("POST", "issues")]))
        self.assertIn("two nights running", writes[0][2]["body"])
        self.assertNotIn("Failed:", writes[0][2]["body"])
        # Another shard the night before, or its second try passing, isn't two nights.
        for before in (listing(night(bins=IDLE)), listing(night(lib=IDLE), {"lib": OK})):
            self.assertEqual(self.report(idle, before)[2], [])

    def test_a_night_before_that_cant_be_read_is_reported_as_that(self):
        idle = listing(night(lib=IDLE), {"lib": IDLE})
        rc, _, writes, _ = self.report(idle, listing(night(), total_count=99))
        self.assertEqual((rc, len(writes)), (1, 1))
        self.assertIn("the night before couldn't be read", writes[0][2]["body"])
        self.assertNotIn("two nights", writes[0][2]["body"])

    def test_a_manual_run_on_main_isnt_a_night(self):
        idle = listing(night(lib=IDLE), {"lib": IDLE})
        rc, _, writes, _ = self.report(idle, idle, EVENT="workflow_dispatch")
        self.assertEqual((rc, writes), (1, []))

    def test_a_failed_step_fails_a_job_that_says_success(self):
        for steps in ([{"conclusion": "success"}, {"conclusion": "failure"}], [{"conclusion": None}], []):
            now = listing(night())
            now["jobs"][0]["steps"] = steps
            rc, _, writes, summary = self.report(now)
            self.assertEqual((rc, len(writes)), (1, 1))
            self.assertIn("| lib | failed |", summary)

    def test_the_failure_is_said_even_when_the_issue_cant_be_reached(self):
        rc, out, writes, _ = self.report(listing(night(lib=FAILED)), issues=None)
        self.assertEqual((rc, writes), (1, []))
        self.assertIn("::error::macOS tests failed: lib", out)

    def test_an_older_run_doesnt_close_a_newer_ones_issue(self):
        rc, _, writes, _ = self.report(listing(night()), issues=[{"number": 7}], newest=11)
        self.assertEqual((rc, writes), (0, []))

    def test_the_issue_closes_only_when_all_four_pass(self):
        rc, _, writes, _ = self.report(listing(night()), issues=[{"number": 7}])
        self.assertEqual((rc, [w[:2] for w in writes]), (0, [("POST", "issues/7/comments"), ("PATCH", "issues/7")]))
        self.assertEqual(writes[1][2]["state"], "closed")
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
        rc, _, _, out, _ = run(last_script(job("unstarted")), {JOBS.format(99): now})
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
        ci = job("test", (WORKFLOWS / "ci.yml").read_text(encoding="utf-8"))
        examples = re.search(r"      - name: examples build\n.*\n.*\n", ci).group(0)
        profile = re.findall(r"^      CARGO_PROFILE_\w+: .*$", ci, re.M)
        self.assertEqual(len(profile), 2)
        for name in ("test", "again"):
            self.assertIn(examples, job(name) + "\n")
            self.assertEqual(re.findall(r"^      CARGO_PROFILE_\w+: .*$", job(name), re.M), profile)

    def test_it_starts_on_the_schedule_and_by_hand_only(self):
        block = re.search(r"^on:\n(.*?)^(?=\S)", TEXT, re.M | re.S).group(1)
        self.assertEqual(block, '  schedule:\n    - cron: "23 5 * * *"\n  workflow_dispatch:\n\n')

    def test_a_hung_shard_fails_its_step_before_the_jobs_limit(self):
        for name in ("test", "again"):
            step = re.search(r"      - name: cargo test --workspace .*\n((?:        .*\n)+)", job(name)).group(1)
            self.assertEqual(re.findall(r"^        timeout-minutes: (\d+)$", step, re.M), ["70"])
            self.assertEqual(re.findall(r"^    timeout-minutes: (\d+)$", job(name), re.M), ["80"])

    def test_the_jobs_are_wired_as_the_scripts_expect(self):
        def has(where, *lines):
            for line in lines:
                self.assertEqual(len(re.findall(rf"^ *{re.escape(line)}$", where, re.M)), 1, line)

        has(TEXT.split("\njobs:")[0], '- cron: "23 5 * * *"', "workflow_dispatch:",
            "group: macos-nightly-${{ github.event_name == 'schedule' && 'schedule' || github.ref }}",
            "cancel-in-progress: false")
        has(job("test"), "name: test (macos-latest, ${{ matrix.shard }})", "runs-on: macos-latest",
            "fail-fast: false", "timeout-minutes: 80")
        has(job("unstarted"), "needs: test", "if: always()", "shards: ${{ steps.s.outputs.shards }}", "- id: s",
            "JOBS: repos/${{ github.repository }}/actions/runs/${{ github.run_id }}/jobs?per_page=100")
        has(job("again"), "name: second try (macos-latest, ${{ matrix.shard }})", "needs: unstarted",
            "if: always() && needs.unstarted.result == 'success' && needs.unstarted.outputs.shards != '[]'",
            "include: ${{ fromJSON(needs.unstarted.outputs.shards) }}", "runs-on: macos-latest",
            "fail-fast: false", "timeout-minutes: 80")
        has(job("report"), "group: macos-nightly-issue-${{ github.ref == 'refs/heads/main' && 'main' || github.run_id }}",
            "cancel-in-progress: false", "REPO: ${{ github.repository }}", "RUN_ID: ${{ github.run_id }}",
            "RUN_NUMBER: ${{ github.run_number }}", "EVENT: ${{ github.event_name }}",
            "ON_MAIN: ${{ github.ref == 'refs/heads/main' }}", "SHA: ${{ github.sha }}")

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
        self.assertNotIn("continue-on-error:", job("report"))

    def test_ci_yml_runs_no_macos_job(self):
        self.assertNotIn("macos-latest", (WORKFLOWS / "ci.yml").read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
