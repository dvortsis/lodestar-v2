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


def bash(code, env, path="/usr/bin:/bin", shell="bash"):
    r = subprocess.run([shell, "-e", "-c", code], env={"PATH": path, **env}, capture_output=True, text=True)
    return r.returncode, r.stdout + r.stderr


def run_check(code, needs, jobs, *, main_push=True, newest=12, per_page=100, broken=(), hidden=0, late=0,
              newer=None, heavy_output=None, event=None, outputs=(), ref=None):
    """Runs ci-ok's jobs check. `jobs` are (name, conclusion, started). `per_page` is how
    many jobs the stand-in puts on a page; `broken` maps `jobs` or `runs` to what gh
    prints instead (None: gh fails); `hidden` jobs are counted but never listed; the
    first `late` listings show every job without a conclusion. `newer` maps main run
    numbers to (status, jobs as (name, conclusion, status, started)); by default run
    `newest` ran every one of `jobs`. `outputs` are what `changes` said, over a default
    that selected each job but the skipped ones. `heavy_output` is what `untested` said. Returns (exit code,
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
        idle = {out for n, out in selects(code).items() if needs.get(n) == "skipped"}
        chosen = {out: "true" if out not in idle else "[]" if out in ("test_os", "fuzz") else "false"
                  for out in selects(code).values()}
        # The legs a matrix ran are the ones it was asked for, unless `outputs` says otherwise.
        if chosen.get("test_os") == "true":
            chosen["test_os"] = json.dumps(sorted({m[1] for n, _, _ in jobs if (m := re.match(r"test \((\S+), ", n))}))
        shards = [m[1] for n, _, _ in jobs if (m := re.fullmatch(r"fuzz \(shard (\d+)\)", n))]
        chosen["fuzz_shards"] = json.dumps([{"shard": s, "targets": []} for s in shards])
        said = {"changes": {**chosen, **dict(outputs)}, "untested": {"heavy": heavy_output} if heavy_output else {}}
        env = {
            "EVENT": event or ("push" if main_push else "pull_request"),
            "REF": ref or ("refs/heads/main" if main_push else "refs/pull/1/merge"),
            "MAIN_PUSH": "true" if main_push else "false",
            "NEEDS": json.dumps({k: {"result": r, "outputs": said.get(k, {})}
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


def selects(code):
    """ci-ok's SELECTS, or nothing for the recorded old check."""
    block = re.search(r"^SELECTS = (\{.*?^\})", code, re.M | re.S)
    return json.loads(re.sub(r",\n\}", "\n}", block.group(1))) if block else {}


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
                    "api repos/o/r/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=100",
                    "api repos/o/r/actions/runs/1012/jobs?per_page=100&page=1"])
                # The runner's sweep re-runs on the first message, so a job that never got
                # a runner has one of its own.
                why = {"cancelled": "ci-ok: a heavy job was replaced by an older main run's job; re-run failed jobs\n",
                       "abandoned": "ci-ok: a heavy job never got a runner, and no newer main run covers it\n"}
                for newest in (10, 9):
                    self.fails(self.check(word, ends, newest=newest), why[word])
                self.fails(self.check(word, ends, newest=None), "the newer main runs couldn't be read")
                self.fails(self.check(word, ends, main_push=False), f"test ended as {word}")

    def test_a_newer_run_must_have_the_same_job_waiting_running_or_finished(self):
        ends = {WIN: ("cancelled", False)}
        skipped = [("test (${{ matrix.os }}, ${{ matrix.shard }})", "skipped", "completed", False)]
        for job, covers in (((WIN, None, "queued", False), True), ((WIN, None, "pending", False), True),
                            ((WIN, None, "in_progress", True), True), ((WIN, "success", "completed", True), True),
                            ((WIN, "failure", "completed", True), True),  # that run is red itself
                            ((WIN, "cancelled", "completed", True), False),  # stopped before it finished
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
        self.assertEqual(sum("event=push" in c for c in self.fails(got, "no newer main run has")[2]), 6)

    def test_an_older_failed_heavy_job_is_never_excused_by_a_newer_merge_that_skipped_it(self):
        skipped = {12: ("completed", [("test (${{ matrix.os }}, ${{ matrix.shard }})", "skipped", "completed", False)])}
        for newer in (skipped, None):  # nor by one that ran it
            for word in ("failure", "cancelled", "abandoned", "success"):
                self.fails(self.check(word, {WIN: ("failure", True)}, newer=newer), "failure")
                self.fails(self.check(word, {WIN: ("failure", True), LIN: ("cancelled", False)}, newer=newer), "failure")

    def test_heavy_jobs_skip_on_main_only_when_the_lookup_said_so(self):
        line = "ci-ok: heavy jobs skipped, nothing they test changed; this run says nothing about them"
        names = [n for n in heavy().split() if n in self.needs]
        shown = {"test": "test ("}
        block = json.loads(re.sub(r",\n\}", "\n}", re.search(r"^NAMES = (\{.*?^\})", self.code, re.M | re.S).group(1)))
        jobs = [(n, "skipped", False) if any(n.startswith(shown.get(h, block[h])) for h in names) else (n, c, s)
                for n, c, s in self.jobs]
        needs = {**self.needs, **dict.fromkeys(names, "skipped"), "untested": "success"}
        jobs.append(("what main hasn't tested", "success", True))
        got = self.passes(run_check(self.code, needs, jobs, heavy_output="false"))
        self.assertIn(line, got[1])
        for said in (None, "true", "nonsense"):
            self.fails(run_check(self.code, needs, jobs, heavy_output=said), "was skipped, but this push to main has to run it")
        for name in names:
            self.fails(self.check(needs={name: "skipped"}), f"{name} was skipped, but")
        # Off main, a pull request skips what it doesn't need.
        self.assertNotIn(line, self.passes(run_check(self.code, needs, jobs, main_push=False, heavy_output="true"))[1])

    def skipped(self, *needs, **kw):
        """The check when these needs, and their jobs, were skipped."""
        block = json.loads(re.sub(r",\n\}", "\n}", re.search(r"^NAMES = (\{.*?^\})", self.code, re.M | re.S).group(1)))
        shown = tuple(block[n].rstrip("*") for n in needs)
        jobs = [(n, "skipped", False) if n.startswith(shown) else (n, c, s) for n, c, s in self.jobs]
        return run_check(self.code, {**self.needs, **dict.fromkeys(needs, "skipped")}, jobs, **{"main_push": False, **kw})

    def test_a_pull_request_with_rust_changes_fails_when_a_heavy_job_was_skipped(self):
        rust = {"rust": "true", "test_os": '["ubuntu-latest", "windows-latest"]'}
        everything = {**{out: "true" for out in selects(self.code).values()}, **rust}
        names = [n for n in heavy().split() if n in self.needs]
        for name in names:
            output = selects(self.code)[name]
            self.fails(self.skipped(name, outputs={output: everything[output]}), f"{name} was skipped, but the changes job selected it")
        # The trap itself: every job after `changes` skipped, and each need reads green.
        self.fails(self.skipped(*selects(self.code), outputs=everything), "lint was skipped, but the changes job selected it (rust)")
        self.fails(self.skipped("test", outputs=rust), "test was skipped, but the changes job selected it (test_os)")

    def test_any_job_changes_selected_fails_when_skipped(self):
        for name, output in selects(self.code).items():
            for said in ("true", None, "", "nonsense", "false" if output in ("test_os", "fuzz") else "[]"):
                with self.subTest(job=name, said=said):
                    self.fails(self.skipped(name, outputs={output: said}), f"{name} was skipped, but the changes job selected it ({output})")

    def test_jobs_changes_didnt_select_may_be_skipped(self):
        self.passes(self.skipped(*selects(self.code)))
        # The smoke refuses release branches and tags, and nothing else.
        for ref in ("refs/heads/release/1.0", "refs/tags/v1.0.0"):
            self.passes(self.skipped("windows-service-smoke", event="workflow_dispatch", ref=ref, outputs={"windows_smoke": "true"}))
        for event, ref in (("schedule", "refs/heads/main"), ("workflow_dispatch", "refs/heads/main"),
                           ("workflow_dispatch", "refs/heads/feat"), ("pull_request", "refs/pull/1/merge")):
            self.fails(self.skipped("windows-service-smoke", event=event, ref=ref, outputs={"windows_smoke": "true"}), "windows-service-smoke was skipped")
        self.passes(self.skipped("fuzz", event="schedule", outputs={"fuzz": "true"}))
        self.fails(self.skipped("fuzz", event="workflow_dispatch", outputs={"fuzz": "true"}), "fuzz was skipped")

    def test_a_push_to_main_may_skip_only_fuzz_and_what_it_didnt_need(self):
        yes = {**{out: "true" for out in selects(self.code).values()}, "test_os": '["ubuntu-latest", "windows-latest"]'}
        push = {"main_push": True, "heavy_output": "true"}
        green = [n for n in selects(self.code) if self.needs[n] == "skipped"]
        self.needs.update(dict.fromkeys(green, "success"))
        self.jobs = [(n, "success", True) for n, _, _ in self.jobs]
        self.passes(self.skipped("fuzz", outputs=yes, **push))
        self.passes(self.skipped("fuzz", "windows-service-smoke", outputs={**yes, "windows_smoke": "false"}, **push))
        for name in set(selects(self.code)) - set(heavy().split()) - {"fuzz"}:
            with self.subTest(job=name):
                self.fails(self.skipped("fuzz", name, outputs=yes, **push), f"{name} was skipped, but the changes job selected it")

    def test_a_missing_matrix_leg_fails(self):
        both, six = '["ubuntu-latest", "windows-latest"]', json.dumps([{"shard": str(i + 1), "targets": []} for i in range(6)])
        jobs = [j for j in self.jobs if not j[0].startswith(("test (", "fuzz ("))]
        tests = [(f"test ({o}, {s})", "success", True) for o in json.loads(both) for s in ("lib", "bins", "tests-a", "tests-b")]
        fuzz = [(f"fuzz (shard {i + 1})", "success", True) for i in range(6)]
        for main_push in (False, True):
            check = lambda legs: run_check(self.code, self.needs, [*jobs, *legs], main_push=main_push,  # noqa: E731, B023
                                           outputs={"test_os": both, "fuzz_shards": six})
            self.passes(check(tests + fuzz))
            for i, leg in enumerate(tests + fuzz):
                got = self.fails(check([x for x in tests + fuzz if x != leg]), "this run's jobs couldn't be read")
                self.assertIn(f"not listed: {leg[0]}\n", got[1])
                if main_push and i:
                    break  # each leg above, one here
            self.fails(check([t for t in tests if "ubuntu" in t[0]] + fuzz), "windows-latest, bins")
        # What `changes` said can't be read.
        for bad in ({"fuzz_shards": ""}, {"fuzz_shards": "x"}, {"test_os": "x"}):
            self.fails(self.check(main_push=False, outputs=bad), "couldn't be read")

    def test_the_shards_are_the_matrixs(self):
        shards = re.search(r"^SHARDS = \((.*)\)$", self.code, re.M).group(1).replace('"', "")
        self.assertIn(f"        shard: [{shards}]\n", job("ci.yml", "test"))
        self.assertIn("          REF: ${{ github.ref }}\n", self.body)

    def test_the_selecting_outputs_match_each_jobs_condition(self):
        text = (WORKFLOWS / "ci.yml").read_text(encoding="utf-8")
        ids = re.findall(r"^  ([a-z][\w-]*):\n    name:", text, re.M)
        want = {}
        for i in ids:
            when = re.search(r"^    if: (.*\n(?:      .*\n)*)", job("ci.yml", i), re.M)
            if found := re.search(r"needs\.changes\.outputs\.(\w+)", when.group(1) if when else ""):
                want[i] = found.group(1)
        needs = re.search(r"needs: \[(.*?)\]", self.body).group(1).split(", ")
        self.assertEqual(selects(self.code), {i: out for i, out in want.items() if i in needs})
        self.assertIn("          EVENT: ${{ github.event_name }}\n", self.body)

    def test_a_job_that_always_runs_must_not_be_skipped(self):
        for name in ("changes", "unsafe-policy"):
            for main_push in (False, True):
                jobs = [*self.jobs, ("unsafe-code check", "success", True)]
                needs = {**self.needs, "unsafe-policy": "success"}
                self.passes(run_check(self.code, needs, jobs, main_push=main_push))
                self.fails(run_check(self.code, {**needs, name: "skipped"}, jobs, main_push=main_push), f"{name} was skipped, but it always runs")

    def test_a_failed_changes_job_fails_the_check(self):
        self.fails(self.check(needs={"changes": "failure"}), "changes ended as failure")
        self.fails(self.check(needs={"untested": "failure"}), "untested ended as failure")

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


class UntestedTest(unittest.TestCase):
    """The commit a push to main is compared with: `untested`'s lookup (X-ci-trim)."""

    def setUp(self):
        self.code = scripts(job("ci.yml", "untested"))[0]
        block = re.search(r"^JOBS = \{\n(.*?)^\}", self.code, re.M | re.S).group(1)
        self.names = [json.loads(line.strip().rstrip(",")) for line in block.splitlines()]

    def run_of(self, **changes):
        """A run's jobs: every heavy one passed, but `changes` ("test" is one Windows shard)."""
        ends = {WIN if k == "test" else k: v for k, v in changes.items()}
        jobs = [{"name": n, "status": "completed", "conclusion": "success", "runner_name": "GitHub Actions 1", **ends.get(n, {})}
                for n in self.names if ends.get(n) != "absent"]
        return {"total_count": len(jobs), "jobs": jobs}

    def lookup(self, runs, listed=None):
        """What the job hands on. `runs` maps run numbers to their jobs' listing (None: gh fails)."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            # This run (50) and a later one are listed too, and never count.
            numbers = [*runs, 50, 51]
            (tmp / "runs").write_text(json.dumps({"workflow_runs": [
                {"id": 1000 + n, "run_number": n, "head_sha": f"{n:040x}"} for n in numbers]}) if listed is None else listed)
            for n, jobs in {**runs, 50: self.run_of(), 51: self.run_of()}.items():
                if jobs is not None:
                    (tmp / f"jobs-{1000 + n}").write_text(json.dumps(jobs))
            (tmp / "gh").write_text(f"#!/bin/bash\ncd {tmp}; echo \"$2\" >> calls\n"
                                    'case "$2" in */jobs\\?per_page=100) id=${2#*/runs/}; cat "jobs-${id%%/*}" ;;\n'
                                    '"repos/o/r/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=100") cat runs ;; *) exit 1 ;; esac\n')
            (tmp / "gh").chmod(0o755)
            (tmp / "out").touch()
            rc, out = bash(self.code, {"REPO": "o/r", "RUN_NUMBER": "50", "RETRY_SECONDS": "0", "GITHUB_OUTPUT": str(tmp / "out")},
                           f"{tmp}:/usr/bin:/bin")
            self.assertEqual(rc, 0, out)
            got = (tmp / "out").read_text()
            self.assertEqual("::warning::" in out, not got)
            return int(got.removeprefix("sha="), 16) if got else None

    LIGHT = {"total_count": 1, "jobs": [{"name": "test (${{ matrix.os }}, ${{ matrix.shard }})", "status": "completed",
                                        "conclusion": "skipped", "runner_name": ""}]}
    EMPTY = {"total_count": 1, "jobs": [{"name": "changes", "status": "completed", "conclusion": "cancelled", "runner_name": ""}]}

    def test_the_newest_older_run_that_passed_everything(self):
        self.assertEqual(self.lookup({49: self.run_of(), 48: self.run_of()}), 49)

    def test_a_run_cancelled_before_changes_doesnt_count(self):
        self.assertEqual(self.lookup({49: self.EMPTY, 48: self.run_of()}), 48)

    def test_a_run_cancelled_halfway_through_a_heavy_job_doesnt_count(self):
        self.assertEqual(self.lookup({49: self.run_of(test={"conclusion": "cancelled"}), 48: self.run_of()}), 48)

    def test_a_waiting_heavy_job_doesnt_count(self):
        for status in ("queued", "pending", "waiting"):
            now = self.run_of(test={"status": status, "conclusion": None, "runner_name": ""})
            self.assertEqual(self.lookup({49: now, 48: self.run_of()}), 48)
        # Nor does one still being given a machine.
        now = self.run_of(test={"status": "in_progress", "conclusion": None, "runner_name": ""})
        self.assertEqual(self.lookup({49: now, 48: self.run_of()}), 48)

    def test_a_running_heavy_job_counts(self):
        self.assertEqual(self.lookup({49: self.run_of(test={"status": "in_progress", "conclusion": None}), 48: self.run_of()}), 49)

    def test_a_failed_heavy_job_doesnt_count(self):
        for word in ("failure", "timed_out", "skipped", "abandoned", "neutral", "a_new_word"):
            for name in ("test", "filter budget (§20.8)"):
                self.assertEqual(self.lookup({49: self.run_of(**{name: {"conclusion": word}}), 48: self.run_of()}), 48, word)

    def test_two_docs_merges_in_a_row_after_a_cancelled_rust_merge(self):
        self.assertEqual(self.lookup({49: self.LIGHT, 48: self.LIGHT, 47: self.EMPTY, 46: self.run_of()}), 46)

    def test_a_run_missing_a_heavy_job_doesnt_count(self):
        self.assertEqual(self.lookup({49: self.run_of(test="absent"), 48: self.run_of()}), 48)

    def test_an_api_error_finds_nothing(self):
        # Not even an older run that would do: the unread one says why it can't be trusted.
        self.assertIsNone(self.lookup({49: None, 48: self.run_of()}))
        for text in ("", "not json", "[]", "null", '{"message": "Server Error"}', '{"workflow_runs": [{}]}', '{"workflow_runs": []}'):
            self.assertIsNone(self.lookup({49: self.run_of()}, listed=text), text)
        self.assertIsNone(self.lookup({49: {"message": "Server Error"}, 48: self.run_of()}))

    def test_a_page_that_ends_early_finds_nothing(self):
        self.assertIsNone(self.lookup({49: {**self.run_of(), "total_count": 101}, 48: self.run_of()}))

    def test_it_looks_back_twenty_runs_and_no_further(self):
        self.assertEqual(self.lookup({**{n: self.EMPTY for n in range(31, 50)}, 30: self.run_of()}), 30)
        self.assertIsNone(self.lookup({**{n: self.EMPTY for n in range(30, 50)}, 29: self.run_of()}))

    def test_its_names_are_the_heavy_jobs(self):
        want = []
        for name in heavy().split():
            shown = re.search(r"^    name: (.*)$", job("ci.yml", name), re.M).group(1)
            if name == "test":
                lists = {k: re.search(rf"^        {k}: \[(.*)\]$", job("ci.yml", name), re.M).group(1).split(", ") for k in ("os", "shard")}
                want += [shown.replace("${{ matrix.os }}", o).replace("${{ matrix.shard }}", s) for o in lists["os"] for s in lists["shard"]]
            else:
                want.append(shown)
        self.assertEqual(sorted(self.names), sorted(want))

    def test_only_a_push_to_main_has_the_job_and_its_token(self):
        body = job("ci.yml", "untested")
        self.assertIn("    if: " + MAIN_PUSH + "\n", body)
        self.assertIn("    permissions:\n      actions: read\n      contents: read\n", body)
        self.assertNotIn("needs:", body)
        # The token is on the first step alone, and the checkout doesn't keep one.
        self.assertEqual(body.count("github.token"), 1)
        self.assertLess(body.index("github.token"), body.index("uses:"))
        self.assertEqual(body.count("uses:"), 1)
        self.assertIn("persist-credentials: false", body)
        self.assertIn('BASE: ${{ steps.base.outputs.sha }}\n          HEAD: ${{ github.sha }}\n', body)
        self.assertIn('ci_changes.py heavy "$BASE" "$HEAD" | tee -a "$GITHUB_OUTPUT"', body)
        self.assertNotIn("actions: read", job("ci.yml", "changes"))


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
        # Skipped passes only on a pull request the browser tests don't apply to.
        for need in ("E2E", "LIGHTHOUSE"):
            with self.subTest(need=need):
                self.assertNotEqual(bash(code, {**self.E2E, need: "skipped"})[0], 0)

    def test_e2e_ok_needs_every_browser_job(self):
        body = job("e2e.yml", "e2e-ok")
        self.assertIn("    needs: [changes, e2e, fixture, commit-baselines, lighthouse]\n", body)
        self.assertIn("    if: always() && github.event_name == 'pull_request'\n", body)
        self.assertIn("          E2E: ${{ needs.e2e.result }}\n", body)


class E2eShardsTest(unittest.TestCase):
    """The browser tests' parts are the whole suite, and pictures are made in one job
    (docs/decisions/2026-12-25-X-ci-e2e-shards.md)."""

    BODY = job("e2e.yml", "e2e")

    def parts(self):
        """(when regenerating, otherwise): the matrix's two lists."""
        m = re.search(r"^        shard: \$\{\{ fromJSON\(\(needs\.changes\.outputs\.marker == 'true' \|\| inputs\.update_snapshots\) "
                      r"&& '(\[.*?\])' \|\| '(\[.*?\])'\) \}\}$", self.BODY, re.M)
        return json.loads(m.group(1)), json.loads(m.group(2))

    def play(self, shard, shards, marker=False, dispatch="", ends=0):
        """The Playwright step with a stand-in `npx` that `ends` so: (exit code, what it was called with)."""
        code = next(s for s in scripts(self.BODY) if "playwright test" in s)
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            (tmp / "e2e").mkdir()
            if marker:
                (tmp / "e2e" / ".update-snapshots").touch()
            npx = tmp / "npx"
            npx.write_text(f'#!/bin/sh\necho "$E2E_ALL_THEMES|$*" >> {tmp}/calls\nexit {ends}\n')
            npx.chmod(0o755)
            env = {"SHARD": str(shard), "SHARDS": str(shards), "UPDATE_SNAPSHOTS": dispatch,
                   "GITHUB_ENV": str(tmp / "env"), "GITHUB_OUTPUT": str(tmp / "out")}
            # `sh`, as a container's step without a `shell:` runs.
            rc, _ = bash(f"cd {tmp}\n{code}", env, path=f"{tmp}:/usr/bin:/bin", shell="sh")
            calls = tmp / "calls"
            return rc, calls.read_text().splitlines() if calls.exists() else []

    def test_the_parts_together_are_the_whole_suite(self):
        _, parts = self.parts()
        self.assertGreater(len(parts), 1)
        self.assertEqual(parts, list(range(1, len(parts) + 1)))
        # Each part is `n` of as many as there are jobs, so no list can leave one out.
        self.assertIn("          SHARD: ${{ matrix.shard }}\n          SHARDS: ${{ strategy.job-total }}\n", self.BODY)
        for n in parts:
            self.assertEqual(self.play(n, len(parts)), (0, [f"|playwright test --shard={n}/{len(parts)}"]))
        # A second key would raise the total, and leave out the parts nobody runs.
        matrix = re.search(r"^      matrix:\n((?:        .*\n)+)", self.BODY, re.M).group(1)
        keys = [line for line in matrix.splitlines() if re.match(r" {8}[^ #]", line)]
        self.assertEqual([k.split(":")[0].strip() for k in keys], ["shard"])

    def test_a_failed_part_fails_its_job(self):
        self.assertNotEqual(self.play(1, 3, ends=1)[0], 0)
        self.assertNotEqual(self.play(1, 1, marker=True, ends=1)[0], 0)
        step = re.search(r"^      - name: Playwright\n(.*?)(?=^      - |\Z)", self.BODY, re.M | re.S).group(1)
        self.assertNotRegex(step, r"(?m)^        if:")
        self.assertNotIn("continue-on-error", job("e2e.yml", "e2e-ok"))

    def test_every_part_runs_to_its_end_and_has_its_own_report(self):
        self.assertIn("      fail-fast: false\n", self.BODY)
        self.assertNotIn("continue-on-error", self.BODY)
        self.assertIn("          name: playwright-report-${{ matrix.shard }}\n", self.BODY)

    def test_pictures_are_made_in_one_job(self):
        self.assertEqual(self.parts()[0], [1])
        for how in ({"marker": True}, {"dispatch": "true"}):
            with self.subTest(**how):
                self.assertEqual(self.play(1, 1, **how), (0, ["1|playwright test --update-snapshots"]))
                rc, calls = self.play(1, 3, **how)
                self.assertNotEqual(rc, 0)
                self.assertEqual(calls, [])


class PinTest(unittest.TestCase):
    # ci-ok's needs, and each time limit (docs/decisions/2026-12-22-X-ci-ok-allowlist.md).
    NEEDS = ("changes, untested, unsafe-policy, lint, openapi, test, size-budget, search-latency, relevance, importer, fuzz, log-bench, "
             "mmap-retention, windows-gc-stress, windows-service-smoke, soak-tools, soak-collector-windows, "
             "unraid-templates, companion-pins, update-manifest, infra, advisories, rust-docs")
    LIMITS = {"test": "${{ matrix.os == 'windows-latest' && 120 || 60 }}",
              "lint": "30", "importer": "30", "log-bench": "30", "mmap-retention": "30", "relevance": "20",
              "filter-budget": "20", "soak-collector-windows": "10", "ci-ok": "15"}

    def test_ci_ok_keeps_its_needs_and_its_retries(self):
        body = job("ci.yml", "ci-ok")
        self.assertIn(f"    needs: [{self.NEEDS}]\n", body)
        self.assertIn('          RETRY_SECONDS: "10"\n', body)

    def test_the_unsafe_code_check_runs_on_everything(self):
        body = job("ci.yml", "unsafe-policy")
        self.assertNotRegex(body, r"(?m)^    (if|needs|continue-on-error):")
        self.assertIn("      - run: python3 -I .github/scripts/unsafe_policy.py --static-only\n", body)
        self.assertNotRegex(body, r"(?m)^        (if|continue-on-error):")
        self.assertIn("unsafe_policy.py --record", job("ci.yml", "lint"))  # the full one stays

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
