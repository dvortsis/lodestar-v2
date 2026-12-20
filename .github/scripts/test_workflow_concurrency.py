#!/usr/bin/env python3
"""ci.yml, web.yml and e2e.yml cancel superseded runs for pull requests only.

A push to main must not cancel the main run already in progress, or the slow
Windows and macOS jobs never finish there (docs/decisions/2026-11-12-X-ci-main-signal.md).
Each push to main gets a run of its own in ci.yml and web.yml, so every merge's drift
checks run; ci.yml's heavy jobs share one group per job across main pushes, so a newer
merge replaces only a pending one (docs/decisions/2026-12-20-X-ci-main-concurrency.md).

Run: python3 .github/scripts/test_workflow_concurrency.py
"""

import json
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

WORKFLOWS = Path(__file__).resolve().parents[1] / "workflows"
PR_ONLY = "${{ github.event_name == 'pull_request' }}"
MAIN_PUSH = "(github.event_name == 'push' && github.ref == 'refs/heads/main')"
MAIN_RUN = MAIN_PUSH + " && format('main-{0}', github.run_id)"
# The heavy jobs' group key: shared by main pushes only; any other event (the nightly
# and a dispatch on main included) gets a group of its own.
HEAVY_SCOPE = "${{ " + MAIN_PUSH + " && 'main' || github.run_id }}"
HEAVY = {
    "lint", "test", "fuzz", "importer", "search-latency", "relevance", "filter-budget",
    "log-bench", "mmap-retention", "windows-gc-stress", "soak-collector-windows",
}
# Drift and other checks that run on every merge: never in a shared group.
ALWAYS = {
    "changes", "openapi", "size-budget", "soak-tools", "unraid-templates", "companion-pins",
    "advisories", "infra", "update-manifest", "rust-docs", "windows-service-smoke", "ci-ok",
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

    def test_every_other_job_runs_on_every_merge(self):
        all_jobs = jobs((WORKFLOWS / "ci.yml").read_text())
        self.assertTrue(ALWAYS <= set(all_jobs), ALWAYS - set(all_jobs))
        for job in sorted(set(all_jobs) - HEAVY):
            with self.subTest(job=job):
                self.assertIsNone(job_concurrency(all_jobs[job]))

    def test_each_matrix_leg_has_a_group_of_its_own(self):
        all_jobs = jobs((WORKFLOWS / "ci.yml").read_text())
        for job, keys in (("test", ("matrix.os", "matrix.shard")), ("fuzz", ("matrix.shard",))):
            group, _ = job_concurrency(all_jobs[job])
            for key in keys:
                with self.subTest(job=job, key=key):
                    self.assertIn("${{ " + key + " }}", group)

    def test_web_has_no_shared_job_groups(self):
        for job, lines in jobs((WORKFLOWS / "web.yml").read_text()).items():
            with self.subTest(job=job):
                self.assertIsNone(job_concurrency(lines))



# ci-ok's check on every event but a push to main, as it has been since before
# X-ci-main-concurrency.
PR_CHECK = """echo "$RESULTS"
if echo "$RESULTS" | grep -Eq '"(failure|cancelled)"'; then
  echo "A required job failed or was cancelled."; exit 1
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

    def test_the_check_off_main_is_the_one_before(self):
        self.assertEqual(len(self.steps), 2)
        step = self.step("${{ !" + MAIN_PUSH + " }}")
        self.assertEqual(script(step), PR_CHECK)

    def test_the_main_push_check(self):
        step = self.step("${{ " + MAIN_PUSH[1:-1] + " }}")
        heavy = next(line for line in step if line.strip().startswith("HEAVY:"))
        self.assertEqual(set(heavy.split(":", 1)[1].split()), HEAVY)
        code = script(step)
        replaced = {"conclusion": "cancelled", "runner_name": None}
        blank = {"conclusion": "cancelled", "runner_name": ""}
        started = {"conclusion": "cancelled", "runner_name": "GitHub Actions 7"}
        done = {"conclusion": "success", "runner_name": "GitHub Actions 2"}

        def run(needs, newest=12, jobs=(replaced, blank, done)):
            """Runs the check with a stand-in `gh api PATH --jq FILTER` that applies the
            real filter to fixture JSON. Returns (exit code, output, gh's arguments)."""
            runs = {"workflow_runs": [] if newest is None else [{"run_number": newest}]}
            with tempfile.TemporaryDirectory() as tmp:
                tmp = Path(tmp)
                (tmp / "runs.json").write_text(json.dumps(runs))
                (tmp / "jobs.json").write_text(json.dumps({"jobs": list(jobs)}))
                gh = tmp / "gh"
                gh.write_text(
                    "#!/bin/bash\n"
                    f'printf "%s\\n" "$*" >> {tmp}/calls\n'
                    f'case "$2" in */jobs*) f={tmp}/jobs.json ;; *) f={tmp}/runs.json ;; esac\n'
                    '[ "$3" = --jq ] || exit 9\n'
                    'jq -r "$4" "$f"\n'
                )
                gh.chmod(0o755)
                env = {
                    "PATH": f"{tmp}:/usr/bin:/bin",
                    "RESULTS": json.dumps(list(needs.values())),
                    "NEEDS": json.dumps({k: {"result": r} for k, r in needs.items()}),
                    "HEAVY": " ".join(sorted(HEAVY)),
                    "REPO": "o/r",
                    "RUN_ID": "99",
                    "RUN_NUMBER": "10",
                }
                r = subprocess.run(["bash", "-e", "-c", code], env=env, capture_output=True, text=True)
                calls = (tmp / "calls").read_text() if (tmp / "calls").exists() else ""
                return r.returncode, r.stdout, calls

        ok = {"changes": "success", "openapi": "success"}
        self.assertEqual(run({**ok, "test": "skipped"})[0], 0)
        self.assertNotEqual(run({**ok, "test": "failure"})[0], 0)
        # A heavy job a newer merge replaced while pending passes, and the queries
        # ask for this workflow's newest main push run and this run's jobs.
        code_, out, calls = run({**ok, "test": "cancelled", "fuzz": "cancelled"})
        self.assertEqual(code_, 0, out)
        self.assertIn("api repos/o/r/actions/runs/99/jobs?per_page=100 --jq ", calls)
        self.assertIn(
            "api repos/o/r/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=1 --jq ",
            calls,
        )
        # An older run's job replaced this run's: it fails with the message the
        # runner's sweep re-runs on.
        code_, out, _ = run({**ok, "test": "cancelled"}, newest=10)
        self.assertNotEqual(code_, 0)
        self.assertIn("ci-ok: a heavy job was replaced by an older main run's job; re-run failed jobs\n", out)
        # No newest run to read.
        self.assertNotEqual(run({**ok, "test": "cancelled"}, newest=None)[0], 0)
        # A job that had started: it timed out, or was stopped by hand after it started.
        self.assertNotEqual(run({**ok, "test": "cancelled"}, jobs=(replaced, started))[0], 0)
        # No replaced job in the listing.
        self.assertNotEqual(run({**ok, "test": "cancelled"}, jobs=())[0], 0)
        self.assertNotEqual(run({**ok, "test": "cancelled"}, jobs=(done,))[0], 0)
        # Never a drift job.
        self.assertNotEqual(run({**ok, "windows-service-smoke": "cancelled"})[0], 0)
        self.assertNotEqual(run({**ok, "openapi": "cancelled"})[0], 0)


if __name__ == "__main__":
    unittest.main()
