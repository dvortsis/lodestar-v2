#!/usr/bin/env python3
"""release_ready.py: it runs release.yml's own steps, in a small repository
with an origin and a stand-in for GitHub, and never says READY for something
that isn't settled."""
import contextlib
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_ready as r  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
STEPS = f"""      - name: {r.ON_LINE}
        run: git merge-base --is-ancestor HEAD origin/main
      - name: where
        env:
          EVENT: ${{{{ github.event_name }}}}
        run: |
          [ "$GITHUB_REF $GITHUB_REF_NAME $EVENT" = "refs/tags/v1.0.0 v1.0.0 push" ]
          [ "$GITHUB_SHA" = "$(git rev-parse HEAD)" ]
          [ -f Cargo.toml ] && [ "$(git rev-parse --show-toplevel)" = "$(pwd -P)" ]
          [ "$SHARED" = yes ] && echo x >>"$GITHUB_OUTPUT"
      - name: bare
        run: '[ -z "${{GH_TOKEN:-}}${{LODESTAR_ANY:-}}" ]'
"""
FLOW = "name: Release\non: push\nenv:\n  SHARED: 'yes'\njobs:\n  package-gate:\n    runs-on: ubuntu-latest\n    steps:\n" \
       "      - uses: actions/checkout@x\n        with:\n          fetch-depth: 0\n"


def git(folder, *args):
    who = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}
    return subprocess.run(["git", *args], cwd=folder, env={**os.environ, **who}, check=True, capture_output=True,
                          text=True).stdout.strip()


class Repository(unittest.TestCase):
    """origin has main at 1.1.0, release/v1.0 and the tag v0.9.0; the clone is at release/v1.0."""

    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.origin, self.dir = Path(d.name, "origin"), Path(d.name, "clone")
        self.origin.mkdir()
        git(self.origin, "init", "-q", "-b", "main")
        self.commit(self.origin, "1.0.0")
        git(self.origin, "tag", "v0.9.0")
        git(self.origin, "branch", "release/v1.0")
        self.commit(self.origin, "1.1.0")
        git(d.name, "clone", "-q", str(self.origin), str(self.dir))
        git(self.dir, "checkout", "-q", "release/v1.0")
        self.sha = git(self.dir, "rev-parse", "HEAD")
        here = os.getcwd()
        self.addCleanup(os.chdir, here)
        os.chdir(self.dir)
        self.runs = [self.run_(f, i, "pull_request" if f == "e2e.yml" else "push") for i, f in enumerate(r.REQUIRED.values(), 1)]
        self.results = [self.result(n, i) for i, n in enumerate(r.REQUIRED, 1)]
        self.pulls = [{"number": 5, "state": "closed", "head": {"sha": self.sha}, "base": {"ref": "release/v1.0", "sha": self.sha}}]
        self.events = [{"event": "labeled"}, {"event": "base_ref_deleted"}]
        self.breaks = lambda cmd: False
        self.real = r.run

    def commit(self, folder, version, steps=STEPS):
        path = folder / r.WORKFLOW
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(FLOW + steps, encoding="utf-8")
        (folder / "Cargo.toml").write_text(f'[workspace.package]\nversion = "{version}"\n', encoding="utf-8")
        git(folder, "add", "-A")
        git(folder, "commit", "-q", "-m", version)

    def run_(self, file, suite, event="workflow_dispatch", status="completed", number=1):
        return {"path": f".github/workflows/{file}", "event": event, "status": status, "run_number": number,
                "check_suite_id": suite, "head_branch": "slice/x", "conclusion": "success",
                "head_repository": {"full_name": r.REPOSITORY}}

    def result(self, name, suite, conclusion="success"):
        return {"name": name, "conclusion": conclusion, "check_suite": {"id": suite}}

    def fake(self, *cmd, **kw):
        if self.breaks(cmd):
            return subprocess.CompletedProcess(cmd, 128, "", "no")  # as git does; 1 would be an answer
        if cmd[0] != "gh":
            return self.real(*cmd, **kw)
        page = int(cmd[2].rsplit("=", 1)[1])
        for word, key, items in (("actions/runs", "workflow_runs", self.runs), ("check-runs", "check_runs", self.results),
                                 ("pulls?", None, self.pulls), ("issues/5/events", None, self.events)):
            if word in cmd[2]:
                part = items[(page - 1) * 100:page * 100]
                return subprocess.CompletedProcess(cmd, 0, json.dumps(
                    {key: part, "total_count": len(items)} if key else part), "")
        raise AssertionError(cmd)

    def look(self, tag="v1.0.0", commit=None):
        with mock.patch.object(r, "run", self.fake), mock.patch.dict(os.environ, {"GH_TOKEN": "t", "LODESTAR_ANY": "x"}):
            return r.look(tag, commit or self.sha)

    def states(self, **kw):
        return {name: state for state, name, _ in self.look(**kw)}

    def code(self, results):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            code = r.show(results, "v1.0.0", "c")
        self.assertEqual("\nREADY" in out.getvalue(), code == 0)
        return code

    def test_ready(self):
        results = self.look()
        self.assertEqual(self.code(results), 0, results)
        self.assertEqual(results[1], (r.OK, r.ON_LINE, "For the owner's script: version v1.0.0, "
                                      f"commit {self.sha}, release/v1.0 now at {self.sha}"))
        self.assertEqual([n for _, n, _ in results], [
            "this clone is up to date", r.ON_LINE, "where", "bare", "main carries a higher version", "the tag is free",
            "check ci-ok", "check web-ok", "check e2e-ok", "check runner-guard"])
        self.assertEqual(git(self.dir, "worktree", "list").count("\n"), 0)

    def test_a_command_that_fails_is_never_ready(self):
        cases = {"ls-remote": lambda c: "ls-remote" in c, "for-each-ref": lambda c: "for-each-ref" in c,
                 "worktree": lambda c: "worktree" in c and "add" in c, "show": lambda c: "show" in c,
                 "ancestor": lambda c: "merge-base" in c, "runs": lambda c: "actions/runs" in c[-1],
                 "results": lambda c: "check-runs" in c[-1]}
        for name, self.breaks in cases.items():
            with self.subTest(name):
                self.assertNotEqual(self.code(self.look()), 0)
        self.breaks = cases["worktree"]
        self.assertEqual(self.states()["release.yml's own checks"], r.UNKNOWN)
        self.breaks = cases["ancestor"]
        self.assertEqual(self.states()["the commit is on main or a release line"], r.UNKNOWN)
        for name in ("runs", "results"):
            self.breaks = cases[name]
            self.assertEqual(self.states()["GitHub's checks on the commit"], r.UNKNOWN)

    def test_the_steps_run_in_the_commits_own_checkout(self):
        git(self.dir, "checkout", "-q", "main")
        self.assertEqual(self.code(self.look()), 0)

    def test_a_missing_program_is_a_line_not_a_crash(self):
        done = r.run("no-such-program-here")
        self.assertEqual((done.returncode, done.stderr), (127, "no-such-program-here isn't installed"))

    def test_a_commit_off_the_lines_is_not_run(self):
        self.commit(self.dir, "1.0.0", "      - name: mine\n        run: touch ../ran\n")
        self.sha = self.pulls[0]["head"]["sha"] = git(self.dir, "rev-parse", "HEAD")
        name = "the commit is on main or a release line"

        def off(want=r.REFUSED):
            states = self.states()
            self.assertEqual(states[name], want)
            self.assertNotIn("mine", states)
        off()  # its pull request is closed
        self.pulls[0]["state"] = "open"
        for ref in ("main", "slice/y", "release/v9.9"):  # ahead of it, no line, not on origin
            self.pulls[0]["base"]["ref"] = ref
            off()
        self.pulls[0]["base"]["ref"] = "release/v1.0"
        self.pulls[0]["head"]["sha"] = "f" * 40
        off()
        self.pulls[0]["head"]["sha"] = self.sha
        for run in self.runs:
            run["head_repository"] = {"full_name": "x/fork"}
        off()
        for word in ("actions/runs", "pulls?"):
            self.runs = [self.run_("e2e.yml", 3, "pull_request")]
            self.breaks = lambda c, word=word: word in c[-1]
            off(r.UNKNOWN)
        self.breaks = lambda c: False
        self.assertIn("mine", self.states())

    def test_a_pull_requests_head_is_ready_before_the_line_is_moved_to_it(self):
        line = self.sha
        git(self.dir, "commit", "-q", "--allow-empty", "-m", "the last one")
        self.sha = self.pulls[0]["head"]["sha"] = git(self.dir, "rev-parse", "HEAD")
        self.pulls[0]["state"] = "open"
        results = self.look()
        self.assertEqual(self.code(results), 0, results)
        self.assertEqual([(n, why) for s, n, why in results if s != r.OK],
                         [(r.ON_LINE, "only after release/v1.0 is moved to this commit, by fast-forward.\nFor the owner's script: "
                            f"version v1.0.0, commit {self.sha}, release/v1.0 now at {line}")])
        self.assertEqual(next(s for s, n, _ in results if n == r.ON_LINE), r.LATER)
        # The line has moved on by itself: a fast-forward isn't possible any more.
        git(self.origin, "checkout", "-q", "release/v1.0")
        self.commit(self.origin, "1.0.1")
        subprocess.run(r.FETCH, shell=True, check=True, capture_output=True)
        self.assertEqual(self.states()["the commit is on main or a release line"], r.REFUSED)
        self.assertEqual(self.states()["check e2e-ok"], r.UNKNOWN)

    def test_only_a_release_line_is_moved_to_a_pull_requests_head(self):
        git(self.origin, "branch", "slice/y", "main")
        git(self.dir, "checkout", "-q", "main")
        git(self.dir, "commit", "-q", "--allow-empty", "-m", "on top of main")
        self.sha = self.pulls[0]["head"]["sha"] = git(self.dir, "rev-parse", "HEAD")
        self.pulls[0]["state"] = "open"
        for ref, want in (("main", r.REFUSED), ("slice/y", r.REFUSED), ("release/v1.0", None)):
            self.pulls[0]["base"]["ref"] = ref
            self.assertEqual(self.states().get("the commit is on main or a release line"), want, ref)

    def test_another_refusal_stays_one_on_a_pull_requests_head(self):
        self.commit(self.dir, "1.0.0", STEPS + "      - name: mine\n        run: 'false'\n")
        self.sha = self.pulls[0]["head"]["sha"] = git(self.dir, "rev-parse", "HEAD")
        self.pulls[0]["state"] = "open"
        self.assertEqual(self.states()["mine"], r.REFUSED)
        self.assertEqual(self.code(self.look()), 1)

    def test_a_pull_request_whose_base_was_changed_doesnt_count(self):
        # GitHub names only the present base; the run may have tested a merge with the old one.
        self.assertEqual(self.states()["check e2e-ok"], r.OK)
        for event in ("base_ref_changed", "base_ref_force_pushed", "automatic_base_change_succeeded"):
            self.events = [{"event": "labeled"}] * 100 + [{"event": event}]
            self.assertEqual(self.states()["check e2e-ok"], r.UNKNOWN)
        self.events = []
        self.breaks = lambda c: "issues/5/events" in c[-1]
        self.assertEqual(self.states()["check e2e-ok"], r.UNKNOWN)

    def test_a_clone_behind_origin_settles_nothing(self):
        name = "this clone is up to date"
        for change in (lambda: git(self.origin, "tag", "v0.9.1"), lambda: self.commit(self.origin, "1.2.0"),
                       lambda: git(self.origin, "branch", "release/v0.9")):
            change()
            self.assertEqual(self.states()[name], r.UNKNOWN)
            self.assertNotEqual(self.code(self.look()), 0)
            subprocess.run(r.FETCH, shell=True, check=True, capture_output=True)
            self.assertEqual(self.states()[name], r.OK)
        git(self.dir, "tag", "v0.9.2")  # one origin doesn't have
        self.assertEqual(self.states()[name], r.UNKNOWN)

    def test_no_tags_at_all_isnt_a_free_tag(self):
        git(self.origin, "tag", "-d", "v0.9.0")
        self.assertEqual(self.states()["the tag is free"], r.UNKNOWN)

    def test_a_taken_tag(self):
        git(self.origin, "tag", "-a", "-m", "x", "v1.0.0")
        self.assertEqual(self.states()["the tag is free"], r.REFUSED)
        self.assertEqual(self.states(tag="v1.0.1")["the tag is free"], r.OK)

    def test_a_pull_requests_run_counts_only_when_it_tested_the_commit(self):
        self.runs[0] = self.run_("ci.yml", 1, "pull_request")
        self.assertEqual(self.states()["check ci-ok"], r.OK)
        self.pulls[0]["base"]["ref"] = "main"  # ahead of the commit: GitHub tested a merge
        self.assertEqual(self.states()["check ci-ok"], r.UNKNOWN)
        self.pulls[0]["base"] = {"ref": "gone", "sha": self.sha}  # its branch was deleted
        self.assertEqual(self.states()["check ci-ok"], r.OK)
        self.pulls[0]["head"]["sha"] = "f" * 40
        self.assertEqual(self.states()["check ci-ok"], r.UNKNOWN)
        self.pulls[0]["head"]["sha"] = self.sha
        self.breaks = lambda c: "pulls?" in c[-1]
        self.assertEqual(self.states()["check ci-ok"], r.UNKNOWN)

    def test_a_list_is_whole_or_nothing(self):
        self.results += [self.result(f"other {i}", 50) for i in range(120)]
        self.assertEqual(self.code(self.look()), 0)
        self.breaks = lambda c: "check-runs" in c[-1] and c[-1].endswith("page=2")
        self.assertEqual(self.states()["GitHub's checks on the commit"], r.UNKNOWN)

    def test_a_list_shorter_than_its_total_is_no_list(self):
        def answer(total):
            done = subprocess.CompletedProcess([], 0, json.dumps({"check_runs": [1, 2], "total_count": total}), "")
            with mock.patch.object(r, "run", lambda *a: done):
                return r.listed("x?", "check_runs")
        self.assertEqual(answer(2), [1, 2])
        self.assertIsNone(answer(3))


class Checks(unittest.TestCase):
    def state(self, *runs):
        """ci-ok's state for (event, status, conclusion or None, number) runs."""
        all_, results = [], []
        for i, (event, status, conclusion, number) in enumerate(runs):
            all_.append({"path": ".github/workflows/ci.yml", "event": event, "status": status, "run_number": number,
                         "check_suite_id": i})
            if conclusion:
                results.append({"name": "ci-ok", "conclusion": conclusion, "check_suite": {"id": i}})
        return next(s for s, n, _ in r.checks(all_, results, True) if n == "check ci-ok")

    def test_every_result_of_a_run_counts(self):
        run = {"path": ".github/workflows/ci.yml", "event": "push", "status": "completed", "run_number": 1, "check_suite_id": 1}
        for ends, want in ((("success", "success"), r.OK), (("success", "failure"), r.UNKNOWN), (("failure", "failure"), r.REFUSED),
                           (("success", None), r.UNKNOWN)):
            results = [{"name": "ci-ok", "conclusion": e, "check_suite": {"id": 1}} for e in ends]
            self.assertEqual(next(s for s, n, _ in r.checks([run], results, True) if n == "check ci-ok"), want)

    def test_e2e_ok_comes_only_from_a_pull_request(self):
        def state(*runs):
            """For (event, the run's conclusion, e2e-ok's conclusion) runs."""
            all_ = [{"path": ".github/workflows/e2e.yml", "event": event, "status": "completed", "run_number": 1,
                     "check_suite_id": i, "conclusion": run} for i, (event, run, _) in enumerate(runs)]
            results = [{"name": "e2e-ok", "conclusion": end, "check_suite": {"id": i}} for i, (_, _, end) in enumerate(runs)]
            return next((s, why) for s, n, why in r.checks(all_, results, True) if n == "check e2e-ok")
        pull, night = ("pull_request", "success", "success"), ("schedule", "success", "skipped")
        self.assertEqual(state(pull)[0], r.OK)
        self.assertEqual(state(pull, night)[0], r.OK)
        self.assertEqual(state(pull, ("schedule", "failure", "skipped"))[0], r.UNKNOWN)
        self.assertEqual(state(("schedule", "failure", "skipped"))[0], r.REFUSED)
        for runs in ((), (night,)):
            got, why = state(*runs)
            self.assertEqual(got, r.UNKNOWN)
            self.assertIn("a new pull request against the release line", why)

    def test_one_run(self):
        self.assertEqual(self.state(("push", "completed", "success", 1)), r.OK)
        for bad in ("failure", "cancelled", "skipped", "timed_out", "neutral"):
            self.assertEqual(self.state(("push", "completed", bad, 1)), r.REFUSED)
        self.assertEqual(self.state(), r.UNKNOWN)
        self.assertEqual(self.state(("push", "completed", None, 1)), r.UNKNOWN)

    def test_a_run_still_going_settles_nothing(self):
        for status in ("queued", "in_progress", "waiting", "pending", "requested"):
            self.assertEqual(self.state(("push", "completed", "success", 1), ("schedule", status, None, 2)), r.UNKNOWN)
            # Also with a result already, and when a newer run of the event has ended.
            self.assertEqual(self.state(("push", status, "success", 1)), r.UNKNOWN)
            self.assertEqual(self.state(("push", status, None, 1), ("push", "completed", "success", 2)), r.UNKNOWN)

    def test_events_that_disagree_are_never_ok(self):
        for a, b in (("success", "failure"), ("failure", "success")):
            self.assertEqual(self.state(("push", "completed", a, 1), ("schedule", "completed", b, 2)), r.UNKNOWN)

    def test_the_newest_run_of_an_event_counts(self):
        for a, b, want in (("failure", "success", r.OK), ("success", "failure", r.REFUSED)):
            for runs in ([("push", "completed", a, 1), ("push", "completed", b, 2)],
                         [("push", "completed", b, 2), ("push", "completed", a, 1)]):
                self.assertEqual(self.state(*runs), want)

    def test_main_is_ahead_of_the_release(self):
        cargo = '[workspace.package]\nversion = "%s"\n'
        for tag, main, want in (("v1.0.0", "1.1.0", r.OK), ("v1.0.0-rc.1", "1.1.0", r.OK), ("v0.6.2", "1.0.0", r.OK),
                                ("v1.9.0", "1.10.0", r.OK), ("v1.0.0", "1.0.0", r.REFUSED),
                                ("v1.0.0-rc.1", "1.0.0", r.REFUSED), ("v1.1.0", "1.0.0", r.REFUSED)):
            with self.subTest(tag=tag, main=main):
                self.assertEqual([s for s, _, _ in r.main_ahead(tag, cargo % main)], [want])
        for unreadable in (None, "", "[package]\n"):
            self.assertEqual([s for s, _, _ in r.main_ahead("v1.0.0", unreadable)], [r.UNKNOWN])


class Workflow(unittest.TestCase):
    def test_everything_in_the_first_job_is_known(self):
        # Something new there, in a form this doesn't know, would make every answer NOT KNOWN: teach it.
        import yaml
        flow = yaml.safe_load((ROOT / r.WORKFLOW).read_text(encoding="utf-8"))
        job = flow["jobs"][r.JOB]
        self.assertEqual(r.strange("workflow", flow) + r.strange("job", job), [])
        self.assertIsNotNone(r.steps_env(flow.get("env")))
        for step in job["steps"]:
            with self.subTest(step.get("name", step.get("uses"))):
                self.assertEqual(r.strange("checkout" if "uses" in step else "run step", step), [])
                if "uses" in step:
                    self.assertTrue(step["uses"].startswith("actions/checkout@"))
                    continue
                self.assertIsNotNone(r.applies(step.get("if", ""), "v1.2.3"))
                self.assertIsNotNone(r.steps_env(step.get("env")))
                self.assertNotIn("${{", step["run"])

    def test_what_it_says_of_the_workflows_holds(self):
        import yaml
        steps = yaml.safe_load((ROOT / r.WORKFLOW).read_text(encoding="utf-8"))["jobs"][r.JOB]["steps"]
        self.assertIn(r.ON_LINE, [s.get("name") for s in steps])
        for name, file in r.REQUIRED.items():
            jobs = yaml.safe_load((ROOT / ".github/workflows" / file).read_text(encoding="utf-8"))["jobs"].values()
            cond = next(str(j.get("if", "")) for j in jobs if j.get("name") == name)
            self.assertEqual("github.event_name == 'pull_request'" in cond, name == r.PULL_REQUEST_ONLY, name)

    def gate(self, steps, top="", job="", tag="v1.2.3"):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d, r.WORKFLOW)
            path.parent.mkdir(parents=True)
            path.write_text(f"{top}jobs:\n  package-gate:\n{job}    steps:\n{steps}", encoding="utf-8")
            return [(s, n, why) for s, n, why in r.gate(Path(d), tag, "c" * 40)]

    def test_what_it_doesnt_know_is_not_known(self):
        plain = "      - name: it\n        run: 'true'\n"
        self.assertEqual([s for s, _, _ in self.gate(plain)], [r.OK])
        for change in ({"top": "defaults:\n  run:\n    shell: sh\n"}, {"top": "env:\n  A: ${{ secrets.A }}\n"},
                       {"job": "    if: false\n"}, {"job": "    env:\n      A: b\n"}, {"job": "    needs: x\n"},
                       {"job": "    defaults: {}\n"}, {"job": "    container: x\n"}):
            with self.subTest(change):
                self.assertEqual([s for s, _, _ in self.gate(plain, **change)], [r.UNKNOWN])
        for line in ("if: github.actor == 'x'", "env: {A: '${{ secrets.A }}'}", "working-directory: x", "shell: sh",
                     "continue-on-error: true", "timeout-minutes: 1"):
            with self.subTest(line):
                self.assertEqual([s for s, _, _ in self.gate(f"{plain}        {line}\n")], [r.UNKNOWN])
        for step in ("      - name: it\n        run: echo ${{ github.sha }}\n", "      - uses: x/y@z\n",
                     "      - uses: actions/checkout@x\n        with: {ref: main}\n",
                     "      - uses: actions/checkout@x\n        if: false\n"):
            with self.subTest(step):
                self.assertEqual([s for s, _, _ in self.gate(step)], [r.UNKNOWN])

    def test_it_goes_on_after_a_refusal_and_names_each(self):
        got = self.gate("      - name: one\n        run: |\n          echo '::error::first'\n          exit 1\n"
                        "      - name: two\n        run: 'true'\n"
                        "      - name: three\n        run: |\n          echo plain >&2\n          exit 3\n"
                        "      - name: pipe\n        run: false | cat\n")
        self.assertEqual([(s, n) for s, n, _ in got], [(r.REFUSED, "one"), (r.OK, "two"), (r.REFUSED, "three"),
                                                       (r.REFUSED, "pipe")])
        self.assertEqual((got[0][2], got[2][2]), ("first", "plain"))

    def test_a_candidate_needs_no_release_text(self):
        step = ("      - name: text\n        if: startsWith(github.ref, 'refs/tags/') && !contains(github.ref_name, '-')\n"
                "        run: 'false'\n")
        self.assertEqual([s for s, _, _ in self.gate(step)], [r.REFUSED])
        self.assertEqual(self.gate(step, tag="v1.0.0-rc.1"), [])


class Verdict(unittest.TestCase):
    def test_ready_only_when_all_is_known_and_fine(self):
        ok, no, unknown = (r.OK, "a", ""), (r.REFUSED, "b", "why"), (r.UNKNOWN, "c", "")
        later = (r.LATER, "d", "")
        for results, want in (([ok], 0), ([ok, later], 0), ([later, unknown], 2), ([later, no], 1), ([ok, unknown], 2),
                              ([ok, no, unknown], 1), ([], 2)):
            with self.subTest(results), contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(r.show(results, "v1.2.3", "c"), want)
                last = out.getvalue().strip().splitlines()[-1]
                self.assertEqual(last.startswith("READY"), want == 0)
                self.assertEqual("once the line is moved" in last, results == [ok, later])

    def test_it_only_reads(self):
        # Everything it runs itself. `gh api` without a method or a field is a GET.
        text = Path(r.__file__).read_text(encoding="utf-8")
        self.assertEqual(set(re.findall(r'\brun\("([^"]+)", "([^"]+)"', text)),
                         {("bash", "--noprofile"), ("git", "merge-base"), ("git", "rev-parse"), ("git", "worktree"),
                          ("git", "show"), ("git", "ls-remote"), ("git", "for-each-ref"), ("gh", "api")})
        self.assertEqual(len(re.findall(r"\brun\(", text)), len(re.findall(r'\brun\("', text)) + 2)  # its definition, and subprocess.run in it
        self.assertEqual(re.findall(r'"gh", "api", (.*)\)\n', text), ['f"repos/{REPOSITORY}/{path}per_page=100&page={page}"'])

    def test_a_malformed_tag_is_refused(self):
        for tag in ("1.2.3", "v1.2", "v1.2.3+x", "main"):
            done = subprocess.run([sys.executable, r.__file__, tag], capture_output=True, text=True)
            self.assertEqual(done.returncode, 2, done.stderr)


if __name__ == "__main__":
    unittest.main()
