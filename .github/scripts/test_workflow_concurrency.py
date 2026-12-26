#!/usr/bin/env python3
"""ci.yml, web.yml and e2e.yml cancel superseded runs for pull requests only.

A push to main must not cancel the main run already in progress, or the slow
Windows jobs never finish there (docs/decisions/2026-11-12-X-ci-main-signal.md).
Each push to main gets a run of its own in ci.yml and web.yml, so every merge's drift
checks run; ci.yml's heavy jobs share one group per job across main pushes, so a newer
merge replaces only a pending one (docs/decisions/2026-12-20-X-ci-main-concurrency.md).

Run: python3 .github/scripts/test_workflow_concurrency.py
"""

import re
import unittest
from pathlib import Path

import test_ci_ok
from test_ci_ok import CiOkScriptTest, E2eShardsTest, OtherAggregatesTest, PinTest, UntestedTest  # noqa: F401 (run here, in every changes job)

WORKFLOWS = Path(__file__).resolve().parents[1] / "workflows"
PR_ONLY = "${{ github.event_name == 'pull_request' }}"
MAIN_PUSH = "(github.event_name == 'push' && github.ref == 'refs/heads/main')"
MAIN_RUN = MAIN_PUSH + " && format('main-{0}', github.run_id)"
# The heavy jobs' group key: shared by main pushes only; any other event (the nightly
# and a dispatch on main included) gets a group of its own.
# One that won't run stays out of the shared group, so it can't replace a waiting one.
HEAVY_SCOPE = "${{ " + MAIN_PUSH + " && needs.untested.outputs.heavy != 'false' && 'main' || github.run_id }}"
# When a heavy job runs: on a push to main unless `untested` said "false" (so also when
# it failed or said nothing); on any other event, where `untested` is skipped, as its own
# output of `changes` says.
HEAVY_IF = re.compile(
    r"^    if: " + re.escape("${{ !cancelled() && (github.event_name == 'push' && needs.untested.outputs.heavy != 'false' "
                             "|| github.event_name != 'push' && needs.changes.result == 'success' && ")
    + r"needs\.changes\.outputs\.(\w+) (== 'true'|!= '\[\]')\) \}\}$", re.M)
# The one list is ci-ok's HEAVY in ci.yml; the tests below hold the jobs to it.
HEAVY = set(re.search(r"^          HEAVY: (.*)$", (WORKFLOWS / "ci.yml").read_text(), re.M).group(1).split())
# Drift and other checks, and the fuzz job (never on a push): never in a shared group.
ALWAYS = {
    "changes", "untested", "unsafe-policy", "openapi", "size-budget", "soak-tools", "unraid-templates", "companion-pins",
    "advisories", "infra", "update-manifest", "rust-docs", "windows-service-smoke", "ci-ok", "fuzz",
}


def top_level_concurrency(text):
    """Return the lines of the top-level `concurrency:` block (no indent)."""
    lines = text.splitlines()
    for i, line in enumerate(lines):
        if line.rstrip() == "concurrency:":
            block = []
            for nxt in lines[i + 1 :]:
                if nxt.strip() and not nxt.startswith(" "):
                    break
                block.append(nxt)
            return block
    return None


class CheckoutTriesTests(unittest.TestCase):
    """The `changes` jobs try a stalled checkout once more (X-ci-steady)."""

    TRIES = re.compile(
        r"      - id: checkout\n"
        r"        uses: (actions/checkout@[0-9a-f]{40} # v\S+)\n"
        r"        timeout-minutes: 2\n"
        r"        continue-on-error: true\n"
        r"        with:\n          fetch-depth: 0\n"
        r"      - name: Checkout, second try\n"
        r"        if: steps\.checkout\.outcome != 'success'\n"
        r"        uses: \1\n"
        r"        timeout-minutes: 2\n"
        r"        with:\n          fetch-depth: 0\n")

    def test_a_failed_checkout_is_tried_once_more_and_fails_the_job_then(self):
        for name, least in (("ci.yml", 8), ("web.yml", 5), ("e2e.yml", 5)):
            with self.subTest(name):
                text = (WORKFLOWS / name).read_text(encoding="utf-8")
                job = re.search(r"^  changes:\n((?:    .*\n|\s*\n|  #.*\n)+)", text, re.M).group(1)
                self.assertEqual(job.count("uses: actions/checkout@"), 2)
                self.assertRegex(job, self.TRIES)
                # Both tries fit in the job's own limit, with room for its other steps.
                limit = re.search(r"^    timeout-minutes: (\d+)$", job, re.M)
                self.assertIsNotNone(limit)
                self.assertGreaterEqual(int(limit.group(1)), least)


class LoadedTests(unittest.TestCase):
    def test_every_test_of_test_ci_ok_runs_here(self):
        # No workflow runs that file itself, so a class left out of the import never runs in CI.
        cases = {n for n, c in vars(test_ci_ok).items() if isinstance(c, type) and issubclass(c, unittest.TestCase)}
        self.assertTrue(cases)
        self.assertEqual({n for n in cases if globals().get(n) is not getattr(test_ci_ok, n)}, set())


class ConcurrencyTest(unittest.TestCase):
    def test_pull_request_only_cancellation(self):
        for name in ("ci.yml", "web.yml", "e2e.yml"):
            with self.subTest(workflow=name):
                block = top_level_concurrency((WORKFLOWS / name).read_text())
                self.assertIsNotNone(block, "no top-level concurrency block")
                values = [
                    m.group(1).strip()
                    for line in block
                    if (m := re.match(r"\s+cancel-in-progress:\s*(.+)$", line))
                ]
                self.assertEqual(values, [PR_ONLY])
                self.assertTrue(any(re.match(r"\s+group:", line) for line in block))


def jobs(text):
    """Each job's lines under `jobs:`, by id."""
    out, cur = {}, None
    in_jobs = False
    for line in text.splitlines():
        if line.rstrip() == "jobs:":
            in_jobs = True
            continue
        if not in_jobs:
            continue
        if line.strip() and not line.startswith(" "):
            break
        m = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if m:
            cur = m.group(1)
            out[cur] = []
        elif cur:
            out[cur].append(line)
    return out


def job_concurrency(lines):
    """A job's `concurrency:` block as (group, cancel-in-progress), or None."""
    for i, line in enumerate(lines):
        if line.rstrip() == "    concurrency:":
            group = cancel = None
            for nxt in lines[i + 1 :]:
                if not nxt.startswith("      "):
                    break
                if m := re.match(r"\s+group:\s*(.+)$", nxt):
                    group = m.group(1).strip()
                if m := re.match(r"\s+cancel-in-progress:\s*(.+)$", nxt):
                    cancel = m.group(1).strip()
            return group, cancel
    return None


def evaluate(expression, heavy, changes, event="push", wanted=False):
    """A GitHub expression of `&&`, `||`, `==` and `!=` (both languages give the deciding
    operand, and `and` binds before `or`). `wanted`: `changes` selects the job."""
    values = {"needs.untested.outputs.heavy": heavy, "needs.changes.result": changes, "github.event_name": event,
              "github.ref": "refs/heads/main", "github.run_id": "run"}
    text = re.sub(r"needs\.changes\.outputs\.\w+ (== 'true'|!= '\[\]')", str(wanted), expression)
    for name, value in values.items():
        text = text.replace(name, repr(value))
    text = text.replace("!cancelled()", "True")
    return eval(text.replace("&&", "and").replace("||", "or"), {"__builtins__": {}})


class MainPushTest(unittest.TestCase):
    def test_each_main_push_gets_its_own_run(self):
        for name in ("ci.yml", "web.yml"):
            with self.subTest(workflow=name):
                block = "\n".join(top_level_concurrency((WORKFLOWS / name).read_text()))
                self.assertIn(MAIN_RUN, block)

    def test_the_nightly_keeps_its_own_group(self):
        block = "\n".join(top_level_concurrency((WORKFLOWS / "ci.yml").read_text()))
        self.assertIn("github.event_name == 'schedule' && 'nightly'", block)

    def test_heavy_jobs_share_a_group_on_main_pushes_only_and_never_cancel(self):
        all_jobs = jobs((WORKFLOWS / "ci.yml").read_text())
        self.assertTrue(HEAVY <= set(all_jobs), HEAVY - set(all_jobs))
        for job in sorted(HEAVY):
            with self.subTest(job=job):
                got = job_concurrency(all_jobs[job])
                self.assertIsNotNone(got, "no job concurrency")
                group, cancel = got
                self.assertEqual(cancel, "false")
                self.assertTrue(group.startswith("${{ github.workflow }}-heavy-" + job), group)
                self.assertTrue(group.endswith("-" + HEAVY_SCOPE), group)

    def test_a_heavy_job_that_wont_run_never_joins_the_shared_group(self):
        # Its group and its `if:` ask the same question of `changes`.
        all_jobs = jobs((WORKFLOWS / "ci.yml").read_text())
        for job in sorted(HEAVY):
            with self.subTest(job=job):
                self.assertIn("needs.untested.outputs.heavy != 'false' && 'main'", job_concurrency(all_jobs[job])[0])
                self.assertRegex("\n".join(all_jobs[job]), HEAVY_IF)
                self.assertIn("    needs: [changes, untested]", all_jobs[job])
        self.assertIn("      heavy: ${{ steps.d.outputs.heavy }}", all_jobs["untested"])

    def test_no_job_without_a_status_function_follows_the_lookup_job(self):
        # `untested` is skipped off main, and a skip carries down the whole chain: one job
        # more between it and the rest would skip every pull request's tests, all green.
        all_jobs = jobs((WORKFLOWS / "ci.yml").read_text())
        after = {job for job, lines in all_jobs.items() if any(re.match(r"    needs:.*\buntested\b", line) for line in lines)}
        self.assertEqual(after, HEAVY | {"ci-ok"})
        self.assertFalse([line for line in all_jobs["changes"] if line.startswith(("    needs:", "    if:"))])
        self.assertIn("    if: always()", all_jobs["ci-ok"])
        for job, lines in all_jobs.items():
            needs = next((line for line in lines if line.startswith("    needs:")), "")
            if job != "ci-ok":  # nothing follows a heavy job either
                self.assertFalse(set(re.findall(r"[\w-]+", needs)) & HEAVY, job)

    def test_heavy_jobs_run_and_join_the_group_when_the_lookup_or_changes_fails_or_gives_no_answer(self):
        # GitHub's `!cancelled()` holds after a failed need, and a missing output is ''.
        # Both expressions, worked out for a push to main and for a pull request.
        for job, lines in jobs((WORKFLOWS / "ci.yml").read_text()).items():
            if job not in HEAVY:
                continue
            when = HEAVY_IF.search("\n".join(lines)).group(0).split("${{ ")[1].removesuffix(" }}")
            for changes, wanted, runs in (("success", True, True), ("success", False, False), ("failure", True, False)):
                got = evaluate(when, "", changes, "pull_request", wanted)
                self.assertEqual(bool(got), runs, (job, changes, wanted))
            group = job_concurrency(lines)[0].rsplit("${{ ", 1)[1].removesuffix(" }}")
            for heavy, changes, runs in (("", "failure", True), ("", "success", True), ("true", "success", True), ("false", "success", False)):
                with self.subTest(job=job, heavy=heavy, changes=changes):
                    self.assertEqual(bool(evaluate(when, heavy, changes)), runs)
                    self.assertEqual(evaluate(group, heavy, changes), "main" if runs else "run")

    def test_the_heavy_list_is_every_job_with_a_shared_group(self):
        # A new heavy job without its name in HEAVY fails here.
        shared = {j for j, lines in jobs((WORKFLOWS / "ci.yml").read_text()).items()
                  if job_concurrency(lines) or j != "untested" and any("outputs.heavy" in line for line in lines)}
        self.assertEqual(shared, HEAVY)

    def test_heavy_is_decided_by_every_output_that_selects_a_heavy_job(self):
        source = (WORKFLOWS.parent / "scripts/ci_changes.py").read_text()
        decided = set(re.findall(r'"(\w+)"', re.search(r"^HEAVY_OUTPUTS = \((.*?)\)", source, re.M | re.S).group(1)))
        all_jobs = jobs((WORKFLOWS / "ci.yml").read_text())
        used = {HEAVY_IF.search("\n".join(all_jobs[j])).group(1) for j in HEAVY}
        # test_os is set exactly when rust is (ci_changes.select).
        self.assertEqual(used - {"test_os"}, decided)

    def test_the_60_s_fuzz_job_never_runs_on_a_push(self):
        fuzz = "\n".join(jobs((WORKFLOWS / "ci.yml").read_text())["fuzz"])
        self.assertIn("    if: needs.changes.outputs.fuzz != '[]' && github.event_name != 'schedule' && github.event_name != 'push'\n", fuzz)

    def test_every_other_job_runs_on_every_merge(self):
        all_jobs = jobs((WORKFLOWS / "ci.yml").read_text())
        self.assertTrue(ALWAYS <= set(all_jobs), ALWAYS - set(all_jobs))
        for job in sorted(set(all_jobs) - HEAVY):
            with self.subTest(job=job):
                self.assertIsNone(job_concurrency(all_jobs[job]))

    def test_each_matrix_leg_has_a_group_of_its_own(self):
        all_jobs = jobs((WORKFLOWS / "ci.yml").read_text())
        for job, keys in (("test", ("matrix.os", "matrix.shard")),):
            group, _ = job_concurrency(all_jobs[job])
            for key in keys:
                with self.subTest(job=job, key=key):
                    self.assertIn("${{ " + key + " }}", group)

    def test_web_has_no_shared_job_groups(self):
        for job, lines in jobs((WORKFLOWS / "web.yml").read_text()).items():
            with self.subTest(job=job):
                self.assertIsNone(job_concurrency(lines))


# ci-ok's allow-list on every event but a push to main (X-ci-ok-allowlist).
PR_CHECK = """echo "$RESULTS"
if ! jq -e 'length > 0 and all(.[]; . == "success" or . == "skipped")' <<<"$RESULTS" >/dev/null; then
  echo "A required job didn't end as success or skipped."; exit 1
fi"""


def steps(lines):
    """A job's steps, each as its lines (the `- ` item and what's under it)."""
    out = []
    for line in lines:
        if line.startswith("      - "):
            out.append([line])
        elif out and (line.startswith("        ") or not line.strip()):
            out[-1].append(line)
    return out


def script(step):
    """A step's `run: |` script, dedented."""
    i = next(i for i, line in enumerate(step) if line.strip() == "run: |")
    return "\n".join(line[10:] for line in step[i + 1 :]).strip("\n")


class CiOkTest(unittest.TestCase):
    def setUp(self):
        self.body = jobs((WORKFLOWS / "ci.yml").read_text())["ci-ok"]
        self.steps = steps(self.body)

    def step(self, when):
        return next(s for s in self.steps if s[0].strip() == "- if: " + when)

    def test_it_reads_the_actions_api_only(self):
        text = "\n".join(self.body)
        self.assertIn("    permissions:\n      actions: read\n    needs:", text)

    def test_the_allow_list_off_main(self):
        self.assertEqual(len(self.steps), 2)
        step = self.step("${{ !" + MAIN_PUSH + " }}")
        self.assertEqual(script(step), PR_CHECK)

    def test_the_main_push_check(self):
        # The step every event runs (test_ci_ok.py has the rest of its cases).
        step = self.steps[1]
        self.assertEqual(step[0].strip(), "- env:")
        self.assertIn("          MAIN_PUSH: ${{ " + MAIN_PUSH[1:-1] + " }}", step)
        heavy = next(line for line in step if line.strip().startswith("HEAVY:"))
        self.assertEqual(set(heavy.split(":", 1)[1].split()), HEAVY)
        code = script(step)
        names = {"changes": "changes", "openapi": "openapi.json drift", "test": "test (windows-latest, lib)",
                 "lint": "fmt + clippy", "windows-service-smoke": "windows service smoke (X-win-service-smoke)"}

        def legs(need):
            return [names[need].replace("lib", shard) for shard in ("lib", "bins", "tests-a", "tests-b")] if need == "test" else [names[need]]

        def run(needs, newest=12, started=False, jobs=None):
            """The check, with each need's one job ended as the need says."""
            if jobs is None:
                jobs = [(name, r, started or r == "success") for k, r in needs.items() for name in legs(k)]
            return test_ci_ok.run_check(code, needs, jobs, newest=newest)

        ok = {"changes": "success", "openapi": "success"}
        self.assertNotEqual(run({**ok, "test": "failure"})[0], 0)
        # A heavy job a newer merge replaced while pending passes, and the queries
        # ask for this workflow's newest main push run and this run's jobs.
        code_, out, calls = run({**ok, "test": "cancelled", "lint": "cancelled"})
        self.assertEqual(code_, 0, out)
        self.assertEqual(calls, [
            "api repos/o/r/actions/runs/99/jobs?per_page=100&page=1",
            "api repos/o/r/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=100",
            "api repos/o/r/actions/runs/1012/jobs?per_page=100&page=1",
        ])
        # An older run's job replaced this run's: it fails with the message the
        # runner's sweep re-runs on.
        code_, out, _ = run({**ok, "test": "cancelled"}, newest=10)
        self.assertNotEqual(code_, 0)
        self.assertIn("ci-ok: a heavy job was replaced by an older main run's job; re-run failed jobs\n", out)
        # No newest run to read.
        self.assertNotEqual(run({**ok, "test": "cancelled"}, newest=None)[0], 0)
        # A job that had started: it timed out, or was stopped by hand after it started.
        self.assertNotEqual(run({**ok, "test": "cancelled"}, started=True)[0], 0)
        # No replaced job in the listing.
        self.assertNotEqual(run({**ok, "test": "cancelled"}, jobs=())[0], 0)
        done = [(n, "success", True) for need in names for n in legs(need)]
        self.assertNotEqual(run({**ok, "test": "cancelled"}, jobs=done)[0], 0)
        # Never a drift job.
        self.assertNotEqual(run({**ok, "windows-service-smoke": "cancelled"})[0], 0)
        self.assertNotEqual(run({**ok, "openapi": "cancelled"})[0], 0)


if __name__ == "__main__":
    unittest.main()
