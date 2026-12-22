#!/usr/bin/env python3
"""The required checks pass on `success` and `skipped` only (X-ci-ok-allowlist).

ci-ok's logic is inline in ci.yml, so a run always uses its own workflow's copy and
needs no checkout. This file extracts it and runs it over recorded needs and jobs,
with a stand-in `gh`. It also covers the two other aggregate checks, web-ok and e2e-ok.
test_workflow_concurrency.py loads these tests, so ci.yml's changes job runs them on
every pull request.

Run: python3 -I .github/scripts/test_ci_ok.py
"""

import json
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORKFLOWS = HERE.parent / "workflows"
FIXTURES = HERE / "fixtures" / "ci_ok"
MAIN_PUSH = "github.event_name == 'push' && github.ref == 'refs/heads/main'"
# Words a need or a job has ended with, or could: only `success` and `skipped` pass.
BAD_WORDS = ("failure", "cancelled", "abandoned", "timed_out", "neutral", "action_required",
             "startup_failure", "stale", "Success", "a_word_nobody_has_seen", "")


def job(workflow, name):
    """A job's text, up to the next job or a comment block above it."""
    text = (WORKFLOWS / workflow).read_text(encoding="utf-8")
    return re.search(rf"^  {re.escape(name)}:\n(.*?)(?=^  \S|\Z)", text, re.M | re.S).group(1)


def scripts(body):
    """The job's `run: |` scripts, dedented, in order."""
    found = re.findall(r"^        run: \|\n((?:          .*\n|\n)+)", body, re.M)
    return ["\n".join(line[10:] for line in s.splitlines()) + "\n" for s in found]


def bash(code, env, path="/usr/bin:/bin"):
    r = subprocess.run(["bash", "-e", "-c", code], env={"PATH": path, **env}, capture_output=True, text=True)
    return r.returncode, r.stdout + r.stderr


def run_check(code, needs, jobs, *, main_push=True, newest=12, per_page=100, broken=(), hidden=0, late=0,
              newer=None, heavy_output=None):
    """Runs ci-ok's jobs check. `jobs` are (name, conclusion, started). `per_page` is how
    many jobs the stand-in puts on a page; `broken` maps `jobs` or `runs` to what gh
    prints instead (None: gh fails); `hidden` jobs are counted but never listed; the
    first `late` listings show every job without a conclusion. `newer` maps main run
    numbers to (status, jobs as (name, conclusion, status, started)); by default run
    `newest` ran every one of `jobs`. `heavy_output` is what `changes` said. Returns (exit code,
    output, the paths gh was asked for)."""
    broken = dict(broken)
    listed = [{"id": i, "name": n, "conclusion": c, "runner_name": "GitHub Actions 7" if s else ("", None)[i % 2]}
              for i, (n, c, s) in enumerate(jobs)]
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        pages = max(1, -(-len(listed) // per_page))
        for p in range(1, pages + 2):
            part = listed[(p - 1) * per_page : p * per_page]
            answer = {"total_count": len(listed) + hidden, "jobs": part}
            (tmp / f"jobs-{p}").write_text(json.dumps(answer))
            unfinished = [{**j, "conclusion": None} for j in part]
            (tmp / f"late-{p}").write_text(json.dumps({**answer, "jobs": unfinished}))
        if newer is None:
            newer = {} if newest is None else {newest: ("completed", [(n, "success", "completed", True) for n, _, _ in jobs])}
        runs = [{"id": 1000 + n, "run_number": n, "status": status} for n, (status, _) in newer.items()]
        for n, (_, theirs) in newer.items():
            theirs = [{"id": i, "name": name, "conclusion": c, "status": st, "runner_name": "GitHub Actions 8" if ran else ""}
                      for i, (name, c, st, ran) in enumerate(theirs)]
            (tmp / f"newer-{1000 + n}").write_text(json.dumps({"total_count": len(theirs), "jobs": theirs}))
        (tmp / "runs").write_text(json.dumps({"workflow_runs": runs}))
        for kind, text in broken.items():
            for f in [tmp / "runs"] if kind == "runs" else tmp.glob("jobs-*"):
                f.unlink() if text is None else f.write_text(text)
        gh = tmp / "gh"
        gh.write_text(
            "#!/bin/bash\n"
            f'cd {tmp}; echo "$*" >> calls\n'
            f'kind=jobs; [ "$(wc -l < calls)" -gt {late} ] || kind=late\n'
            'case "$2" in */runs/1???/jobs\\?*) id=${2#*/runs/}; cat "newer-${id%%/*}" ;; */jobs\\?*) cat "$kind-${2##*&page=}" ;; *) cat runs ;; esac\n'
        )
        gh.chmod(0o755)
        env = {
            "MAIN_PUSH": "true" if main_push else "false",
            "NEEDS": json.dumps({k: {"result": r, "outputs": {"heavy": heavy_output} if k == "changes" and heavy_output else {}}
                                 for k, r in needs.items()}),
            "RESULTS": json.dumps(list(needs.values())),
            "HEAVY": heavy(),
            "RETRY_SECONDS": "0",
            "REPO": "o/r",
            "RUN_ID": "99",
            "RUN_NUMBER": "10",
        }
        rc, out = bash(code, env, f"{tmp}:/usr/bin:/bin")
        calls = (tmp / "calls").read_text().splitlines() if (tmp / "calls").exists() else []
        return rc, out, calls


def heavy():
    return re.search(r"^          HEAVY: (.*)$", job("ci.yml", "ci-ok"), re.M).group(1)


def fixture(name):
    data = json.loads((FIXTURES / f"{name}.json").read_text(encoding="utf-8"))
    return data["needs"], [(j["name"], j["conclusion"], j["started"]) for j in data["jobs"]]


WIN, MAC, LIN = "test (windows-latest, lib)", "test (macos-latest, lib)", "test (ubuntu-latest, lib)"


class CiOkScriptTest(unittest.TestCase):
    def setUp(self):
        self.body = job("ci.yml", "ci-ok")
        self.allow, self.code = scripts(self.body)
        # A green run, from a recorded one: every need, and every job by its real name.
        needs, jobs = fixture("main_push_failed_windows_shard")
        self.needs = {**needs, "test": "success"}
        self.jobs = [(n, "success" if c in ("failure", "cancelled") else c, True) for n, c, _ in jobs]

    def check(self, test="success", ends=(), needs=(), **kw):
        """The check over the green run with `test`'s need and some jobs changed."""
        ends = dict(ends)
        jobs = [(n, *ends.pop(n, (c, s))) for n, c, s in self.jobs]
        self.assertFalse(ends, "no such job")
        return run_check(self.code, {**self.needs, "test": test, **dict(needs)}, jobs, **kw)

    def passes(self, got):
        self.assertEqual(got[0], 0, got[1])
        return got

    def fails(self, got, why):
        self.assertEqual(got[0], 1, got[1])
        self.assertIn(why, got[1])
        self.assertNotIn("Traceback", got[1])
        return got

    def test_the_allow_list_step(self):
        def run(results):
            return bash(self.allow, {"RESULTS": results})[0]

        self.assertEqual(run('["success", "skipped", "success"]'), 0)
        for word in BAD_WORDS:
            with self.subTest(word=word):
                self.assertNotEqual(run(json.dumps(["success", word, "skipped"])), 0)
        for text in ("", "[]", "null", "not json", '["success", null]', '"success"'):
            with self.subTest(text=text):
                self.assertNotEqual(run(text), 0)

    def test_the_jobs_step_runs_on_every_event(self):
        steps = re.findall(r"^      - (.*)$", self.body, re.M)
        self.assertEqual(steps, ["if: ${{ !(" + MAIN_PUSH + ") }}", "env:"])
        self.assertIn("          MAIN_PUSH: ${{ " + MAIN_PUSH + " }}\n", self.body)
        self.assertIn("    if: always()\n", self.body)
        self.assertNotIn("continue-on-error", self.body)

    def test_names_lists_every_job_of_the_workflow(self):
        text = (WORKFLOWS / "ci.yml").read_text(encoding="utf-8")
        text = text[text.index("\njobs:\n") :]
        ids = re.findall(r"^  ([A-Za-z0-9_-]+):\s*$", text, re.M)
        named = re.findall(r"^  ([A-Za-z0-9_-]+):\n    name: (.*)$", text, re.M)
        self.assertEqual([i for i, _ in named], ids)
        block = re.search(r"^NAMES = (\{.*?^\})", self.code, re.M | re.S).group(1)
        names = json.loads(re.sub(r",\n\}", "\n}", block))
        self.assertEqual(names, {i: re.sub(r"\$\{\{.*", "*", n) for i, n in named})

    def test_all_green_and_skipped(self):
        for main_push in (True, False):
            with self.subTest(main_push=main_push):
                _, out, calls = self.passes(self.check(main_push=main_push))
                self.assertIn(f"{len(self.jobs)} jobs read", out)
                self.assertEqual(calls, ["api repos/o/r/actions/runs/99/jobs?per_page=100&page=1"])

    def test_a_skipped_matrix_keeps_its_unexpanded_name(self):
        for job_id, prefix, name in (("test", "test (", "test (${{ matrix.os }}, ${{ matrix.shard }})"),
                                     ("fuzz", "fuzz (", "fuzz (shard ${{ matrix.shard }})")):
            jobs = [j for j in self.jobs if not j[0].startswith(prefix)] + [(name, "skipped", False)]
            self.passes(run_check(self.code, {**self.needs, job_id: "skipped"}, jobs, main_push=False))

    def test_the_two_recorded_runs_fail_now_and_passed_before(self):
        old = (FIXTURES / "old_main_push_check.sh").read_text(encoding="utf-8")
        for name in ("main_push_failed_macos_shard", "main_push_failed_windows_shard"):
            with self.subTest(run=name):
                needs, jobs = fixture(name)
                self.assertEqual(needs["test"], "abandoned")
                self.assertEqual(run_check(old, needs, jobs)[0], 0)
                self.fails(run_check(self.code, needs, jobs), "ended as failure")

    def test_any_other_word_for_a_need_fails(self):
        for word in BAD_WORDS:
            with self.subTest(word=word):
                self.fails(self.check(word, main_push=False), f"test ended as {word}")
                self.fails(self.check(needs={"openapi": word}), f"openapi ended as {word}")
                if word not in ("cancelled", "abandoned"):
                    self.fails(self.check(word), f"test ended as {word}")

    def test_a_job_that_ended_badly_fails_whatever_its_need_says(self):
        for word in BAD_WORDS:
            for main_push in (True, False):
                with self.subTest(word=word, main_push=main_push):
                    self.fails(self.check(ends={WIN: (word, True)}, main_push=main_push), WIN)
                    self.fails(self.check(ends={"infra": (word, False)}, main_push=main_push), "infra")

    def test_a_failed_shard_beside_replaced_ones_fails(self):
        for word in ("cancelled", "abandoned", "failure", "success"):
            with self.subTest(need=word):
                self.fails(self.check(word, {WIN: ("failure", True), MAC: ("cancelled", False)}), "failure")

    def test_replaced_heavy_jobs_pass_only_with_a_newer_main_run(self):
        ends = {WIN: ("cancelled", False), MAC: ("cancelled", False)}
        for word in ("cancelled", "abandoned"):
            with self.subTest(need=word):
                calls = self.passes(self.check(word, ends))[2]
                self.assertEqual(calls[1:], [
                    "api repos/o/r/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=20",
                    "api repos/o/r/actions/runs/1012/jobs?per_page=100&page=1"])
                # The runner's sweep re-runs on the first message, so a job that never got
                # a runner has one of its own.
                why = {"cancelled": "ci-ok: a heavy job was replaced by an older main run's job; re-run failed jobs\n",
                       "abandoned": "ci-ok: a heavy job never got a runner, and no newer main run covers it\n"}
                for newest in (10, 9):
                    self.fails(self.check(word, ends, newest=newest), why[word])
                self.fails(self.check(word, ends, newest=None), "the newer main runs couldn't be read")
                self.fails(self.check(word, ends, main_push=False), f"test ended as {word}")

    def test_a_newer_run_must_have_the_same_job_waiting_running_or_ended_after_it_started(self):
        ends = {WIN: ("cancelled", False)}
        skipped = [("test (${{ matrix.os }}, ${{ matrix.shard }})", "skipped", "completed", False)]
        for job, covers in (((WIN, None, "queued", False), True), ((WIN, None, "pending", False), True),
                            ((WIN, None, "in_progress", True), True), ((WIN, "success", "completed", True), True),
                            ((WIN, "failure", "completed", True), True),  # that run is red itself
                            ((WIN, "cancelled", "completed", False), False), ((WIN, "skipped", "completed", False), False),
                            (("test (windows-latest, bins)", "success", "completed", True), False)):
            with self.subTest(job=job):
                got = self.check("cancelled", ends, newer={12: ("completed", [job])})
                self.passes(got) if covers else self.fails(got, "no newer main run has: " + WIN)
        # The newest skipped it, and the one before it ran it.
        ran = ("completed", [(WIN, "success", "completed", True)])
        self.passes(self.check("cancelled", ends, newer={13: ("completed", skipped), 12: ran}))
        # One that ran it, but isn't newer.
        for word, why in (("cancelled", "re-run failed jobs"), ("abandoned", "no newer main run covers it")):
            self.fails(self.check(word, ends, newer={13: ("completed", skipped), 10: ran, 9: ran}), why)

    def test_a_newer_run_still_choosing_its_jobs_is_asked_again_then_fails(self):
        got = self.check("cancelled", {WIN: ("cancelled", False)}, newer={12: ("in_progress", [("changes", None, "in_progress", True)])})
        self.assertEqual(sum("per_page=20" in c for c in self.fails(got, "no newer main run has")[2]), 6)

    def test_an_older_failed_heavy_job_is_never_excused_by_a_newer_merge_that_skipped_it(self):
        skipped = {12: ("completed", [("test (${{ matrix.os }}, ${{ matrix.shard }})", "skipped", "completed", False)])}
        for newer in (skipped, None):  # nor by one that ran it
            for word in ("failure", "cancelled", "abandoned", "success"):
                self.fails(self.check(word, {WIN: ("failure", True)}, newer=newer), "failure")
                self.fails(self.check(word, {WIN: ("failure", True), LIN: ("cancelled", False)}, newer=newer), "failure")

    def test_heavy_jobs_skip_on_main_only_when_changes_said_so(self):
        line = "ci-ok: heavy jobs skipped, nothing they test changed; this run says nothing about them"
        names = [n for n in heavy().split() if n in self.needs]
        shown = {"test": "test ("}
        block = json.loads(re.sub(r",\n\}", "\n}", re.search(r"^NAMES = (\{.*?^\})", self.code, re.M | re.S).group(1)))
        jobs = [(n, "skipped", False) if any(n.startswith(shown.get(h, block[h])) for h in names) else (n, c, s)
                for n, c, s in self.jobs]
        needs = {**self.needs, **dict.fromkeys(names, "skipped")}
        got = self.passes(run_check(self.code, needs, jobs, heavy_output="false"))
        self.assertIn(line, got[1])
        for said in (None, "true", "nonsense"):
            self.fails(run_check(self.code, needs, jobs, heavy_output=said), "was skipped, but this push to main has to run it")
        for name in names:
            self.fails(self.check(needs={name: "skipped"}), f"{name} was skipped, but")
        # Off main, a pull request skips what it doesn't need.
        self.assertNotIn(line, self.passes(run_check(self.code, needs, jobs, main_push=False, heavy_output="true"))[1])

    def test_a_failed_changes_job_fails_the_check(self):
        self.fails(self.check(needs={"changes": "failure"}), "changes ended as failure")

    def test_only_cancelled_and_abandoned_can_be_excused(self):
        # A heavy need, with only an unstarted cancelled job and a newer main run.
        for word in BAD_WORDS:
            if word not in ("cancelled", "abandoned"):
                with self.subTest(need=word):
                    self.fails(self.check(word, {WIN: ("cancelled", False)}), f"test ended as {word}\n")

    def test_a_replaced_job_must_be_heavy_unstarted_and_its_needs_own(self):
        gone, stopped = ("cancelled", False), ("cancelled", True)
        self.fails(self.check("cancelled", {WIN: gone, MAC: stopped}), "after it started")
        # Another need's replaced job is no proof for this one.
        self.fails(self.check("cancelled", {"fmt + clippy": gone}), "every job of it started")
        self.fails(self.check("abandoned"), "every job of it started")
        self.fails(self.check("cancelled", {WIN: gone, "openapi.json drift": gone}), "openapi.json drift")
        # A started, cancelled job outside ci-ok's needs rules the exception out, as before.
        self.fails(self.check("cancelled", {WIN: gone, "filter budget (§20.8)": stopped}), "after it started")

    def test_a_job_outside_the_needs_doesnt_block(self):
        self.passes(self.check(ends={"filter budget (§20.8)": ("failure", True)}))
        self.passes(run_check(self.code, self.needs, [*self.jobs, ("ci-ok", None, True)]))

    def test_more_than_one_page_of_jobs(self):
        jobs = sorted(self.jobs, key=lambda j: j[0] == WIN)  # the changed job comes last
        calls = self.passes(run_check(self.code, self.needs, jobs, per_page=15))[2]
        self.assertEqual([c.rsplit("=", 1)[1] for c in calls], ["1", "2", "3"])
        jobs[-1] = (WIN, "failure", True)
        self.fails(run_check(self.code, self.needs, jobs, per_page=15), WIN)

    def test_what_cant_be_read_fails(self):
        why = "this run's jobs couldn't be read"
        for text in (None, "", "not json", "null", "[]", "{}", '{"message": "Server Error"}',
                     '{"total_count": 1, "jobs": null}', '{"total_count": 1, "jobs": [{}]}',
                     '{"total_count": 0, "jobs": []}'):
            with self.subTest(jobs=text):
                calls = self.fails(self.check(broken={"jobs": text}), why)[2]
                self.assertEqual(len(calls), 6)
        self.fails(self.check(hidden=1), why)
        ends = {WIN: ("cancelled", False)}
        for text in (None, "not json", "[]", '{"workflow_runs": [{}]}'):
            with self.subTest(runs=text):
                self.fails(self.check("cancelled", ends, broken={"runs": text}), "the newer main runs couldn't be read")
        # A need with no job listed, and a job this file doesn't know.
        self.fails(run_check(self.code, self.needs, [j for j in self.jobs if j[0] != "infra"]), why)
        self.fails(run_check(self.code, self.needs, [*self.jobs, ("new", "success", True)]), "isn't in NAMES: add its id and name to NAMES")
        self.fails(run_check(self.code, {}, self.jobs), "no needs to check")

    def test_a_listing_that_trails_is_read_again(self):
        self.assertEqual(len(self.passes(self.check(late=2))[2]), 3)
        self.fails(self.check(late=9), "this run's jobs couldn't be read")


class OtherAggregatesTest(unittest.TestCase):
    WEB = {"CHANGES": "success", "APPLIES": "true", "WEB": "success"}
    E2E = {"CHANGES": "success", "APPLIES": "true", "E2E": "success", "UPDATED": "", "BASELINES": "skipped",
           "LIGHTHOUSE": "success", "FIXTURE": "skipped", "FIXTURE_UPDATED": ""}

    def check_words(self, code, green, needs):
        idle = {**green, "APPLIES": "false", **{n: "skipped" for n in needs if n != "CHANGES"}}
        for env in (green, idle):
            rc, out = bash(code, env)
            self.assertEqual(rc, 0, out)
            for need in needs:
                for word in BAD_WORDS:
                    with self.subTest(need=need, word=word, applies=env["APPLIES"]):
                        self.assertNotEqual(bash(code, {**env, need: word})[0], 0)

    def test_web_ok(self):
        self.check_words(*scripts(job("web.yml", "web-ok")), self.WEB, ("CHANGES", "WEB"))

    def test_e2e_ok(self):
        (code,) = scripts(job("e2e.yml", "e2e-ok"))
        self.check_words(code, self.E2E, ("CHANGES", "E2E", "BASELINES", "LIGHTHOUSE", "FIXTURE"))
        self.assertEqual(bash(code, {**self.E2E, "FIXTURE": "success"})[0], 0)


class PinTest(unittest.TestCase):
    # ci-ok's needs, and each time limit (docs/decisions/2026-12-22-X-ci-ok-allowlist.md).
    NEEDS = ("changes, lint, openapi, test, size-budget, search-latency, relevance, importer, fuzz, log-bench, "
             "mmap-retention, windows-gc-stress, windows-service-smoke, soak-tools, soak-collector-windows, "
             "unraid-templates, companion-pins, update-manifest, infra, advisories, rust-docs")
    LIMITS = {"test": "${{ matrix.os == 'windows-latest' && 120 || 60 }}",
              "lint": "30", "importer": "30", "log-bench": "30", "mmap-retention": "30", "relevance": "20",
              "filter-budget": "20", "soak-collector-windows": "10", "ci-ok": "15"}

    def test_ci_ok_keeps_its_needs_and_its_retries(self):
        body = job("ci.yml", "ci-ok")
        self.assertIn(f"    needs: [{self.NEEDS}]\n", body)
        self.assertIn('          RETRY_SECONDS: "10"\n', body)

    def test_the_time_limits(self):
        for name, limit in self.LIMITS.items():
            with self.subTest(job=name):
                self.assertIn(f"    timeout-minutes: {limit}\n", job("ci.yml", name))

    def test_every_heavy_job_has_a_time_limit(self):
        for name in heavy().split():
            with self.subTest(job=name):
                self.assertRegex(job("ci.yml", name), r"(?m)^    timeout-minutes: \S")


if __name__ == "__main__":
    unittest.main()
