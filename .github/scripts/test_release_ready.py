#!/usr/bin/env python3
"""release_ready.py: it runs release.yml's own steps and never says READY for
something it couldn't find out."""
import contextlib
import io
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_ready as r  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]


def check(name, conclusion="success", status="completed", started="2026-12-25T10:00:00Z", slug="github-actions", id=1):
    return {"name": name, "conclusion": conclusion, "status": status, "started_at": started, "app": {"slug": slug}, "id": id}


ALL = [check(n) for n in r.REQUIRED]


class Workflow(unittest.TestCase):
    def steps(self):
        import yaml
        jobs = yaml.safe_load((ROOT / r.WORKFLOW).read_text(encoding="utf-8"))["jobs"]
        return [s for s in jobs[r.JOB]["steps"] if "run" in s]

    def test_every_step_of_the_first_job_is_known(self):
        # A new step in a form this doesn't know would make every answer NOT KNOWN: teach it here.
        for step in self.steps():
            with self.subTest(step.get("name")):
                self.assertIsNotNone(r.applies(step.get("if", ""), "v1.2.3"))
                self.assertIsNotNone(r.steps_env(step.get("env")))
                self.assertNotIn("${{", step["run"])

    def test_a_condition_or_a_value_it_doesnt_know_is_not_guessed(self):
        self.assertIsNone(r.applies("github.actor == 'x'", "v1.2.3"))
        self.assertIsNone(r.steps_env({"A": "${{ secrets.KEY }}"}))
        self.assertEqual(r.steps_env({"E": "${{ github.event_name }}", "B": "${{ github.event.pull_request.base.sha }}",
                                      "L": "${{ join(github.event.pull_request.labels.*.name, ',') }}", "N": 1}),
                         {"E": "push", "B": "", "L": "", "N": "1"})

    def test_a_candidate_needs_no_release_text(self):
        cond = "startsWith(github.ref, 'refs/tags/') && !contains(github.ref_name, '-')"
        self.assertTrue(r.applies(cond, "v1.0.0"))
        self.assertFalse(r.applies(cond, "v1.0.0-rc.1"))

    def gate(self, steps, tag="v1.2.3"):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d, r.WORKFLOW)
            path.parent.mkdir(parents=True)
            path.write_text("jobs:\n  package-gate:\n    steps:\n      - uses: actions/checkout@x\n" + steps, encoding="utf-8")
            return list(r.gate(Path(d), tag, "c" * 40))

    def test_it_goes_on_after_a_refusal_and_names_each(self):
        got = self.gate("      - name: one\n        run: |\n          echo '::error::first'\n          exit 1\n"
                        "      - name: two\n        run: 'true'\n"
                        "      - name: three\n        run: |\n          echo plain >&2\n          exit 3\n"
                        "      - name: four\n        if: github.actor == 'x'\n        run: 'true'\n")
        self.assertEqual([(s, n) for s, n, _ in got], [(r.REFUSED, "one"), (r.OK, "two"), (r.REFUSED, "three"),
                                                       (r.UNKNOWN, "four")])
        self.assertEqual((got[0][2], got[2][2]), ("first", "plain"))

    def test_the_steps_see_the_tag_to_come(self):
        got = self.gate("      - name: it\n        env:\n          EVENT: ${{ github.event_name }}\n        run: |\n"
                        "          [ \"$GITHUB_REF $GITHUB_REF_NAME $EVENT\" = 'refs/tags/v1.2.3 v1.2.3 push' ]\n"
                        "          echo x >>\"$GITHUB_OUTPUT\"\n          false | true\n"
                        "      - name: pipe\n        run: false | cat\n")
        self.assertEqual([s for s, _, _ in got], [r.REFUSED, r.REFUSED])  # pipefail, as on GitHub
        self.assertEqual(self.gate("      - name: it\n        run: '[ \"$GITHUB_REF\" = refs/tags/v1.2.3 ]'\n")[0][0], r.OK)


class GitHub(unittest.TestCase):
    def states(self, answer):
        return {name.removeprefix("check "): state for state, name, _ in r.checks(answer)}

    def test_the_four_checks(self):
        self.assertEqual(set(self.states(ALL).values()), {r.OK})
        for bad in ("failure", "cancelled", "skipped", "timed_out", "neutral"):
            with self.subTest(bad):
                self.assertEqual(self.states(ALL[1:] + [check("ci-ok", bad)])["ci-ok"], r.REFUSED)

    def test_not_run_still_running_or_no_answer_is_unknown(self):
        self.assertEqual(self.states(ALL[1:])["ci-ok"], r.UNKNOWN)
        self.assertEqual(self.states(ALL[1:] + [check("ci-ok", None, "in_progress")])["ci-ok"], r.UNKNOWN)
        self.assertEqual(list(self.states(None).values()), [r.UNKNOWN])
        self.assertEqual(self.states(ALL[1:] + [check("ci-ok", slug="someone-else")])["ci-ok"], r.UNKNOWN)

    def test_the_newest_run_of_a_check_counts(self):
        old, new = "2026-12-25T10:00:00Z", "2026-12-25T11:00:00Z"
        for first, last, want in (("failure", "success", r.OK), ("success", "failure", r.REFUSED)):
            runs = [check("ci-ok", last, started=new, id=2), check("ci-ok", first, started=old)]
            with self.subTest(last):
                self.assertEqual(self.states(ALL[1:] + runs)["ci-ok"], want)

    def test_the_tag(self):
        listed = "a\trefs/tags/v1.2.3\nb\trefs/tags/v1.2.30\n"
        for tag, out, want in (("v1.2.3", listed, r.REFUSED), ("v1.2.4", listed, r.OK), ("v1.2", listed, r.OK),
                               ("v1.2.4", None, r.UNKNOWN)):
            with self.subTest(tag=tag, out=out):
                self.assertEqual([s for s, _, _ in r.free(tag, out)], [want])

    def test_main_is_ahead_of_the_release(self):
        cargo = '[workspace.package]\nversion = "%s"\n'
        for tag, main, want in (("v1.0.0", "1.1.0", r.OK), ("v1.0.0-rc.1", "1.1.0", r.OK), ("v0.6.2", "1.0.0", r.OK),
                                ("v1.9.0", "1.10.0", r.OK), ("v1.0.0", "1.0.0", r.REFUSED),
                                ("v1.0.0-rc.1", "1.0.0", r.REFUSED), ("v1.1.0", "1.0.0", r.REFUSED)):
            with self.subTest(tag=tag, main=main):
                self.assertEqual([s for s, _, _ in r.main_ahead(tag, cargo % main)], [want])
        for unreadable in (None, "", "[package]\n"):
            self.assertEqual([s for s, _, _ in r.main_ahead("v1.0.0", unreadable)], [r.UNKNOWN])


class Verdict(unittest.TestCase):
    def test_ready_only_when_all_is_known_and_fine(self):
        ok, no, unknown = (r.OK, "a", ""), (r.REFUSED, "b", "why"), (r.UNKNOWN, "c", "")
        for results, want in (([ok], 0), ([ok, unknown], 2), ([ok, no, unknown], 1), ([], 2)):
            with self.subTest(results), contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(r.show(results, "v1.2.3", "c"), want)
                self.assertEqual(out.getvalue().strip().splitlines()[-1].startswith("READY"), want == 0)

    def test_it_only_reads(self):
        # Everything it runs itself. `gh api` without a method or a field is a GET.
        text = Path(r.__file__).read_text(encoding="utf-8")
        self.assertEqual(set(re.findall(r'\brun\("([^"]+)", "([^"]+)"', text)),
                         {("bash", "--noprofile"), ("git", "rev-parse"), ("git", "worktree"), ("git", "show"),
                          ("git", "ls-remote"), ("gh", "api")})
        self.assertEqual(len(re.findall(r"\brun\(", text)), len(re.findall(r'\brun\("', text)) + 2)  # its definition, and subprocess.run in it
        self.assertEqual(re.findall(r'"gh", "api", (.*)\)\n', text),
                         ['f"repos/{REPOSITORY}/commits/{commit}/check-runs?per_page=100&page={page}"'])

    def test_a_malformed_tag_is_refused(self):
        for tag in ("1.2.3", "v1.2", "v1.2.3+x", "main"):
            done = subprocess.run([sys.executable, r.__file__, tag], capture_output=True, text=True)
            self.assertEqual(done.returncode, 2, done.stderr)


if __name__ == "__main__":
    unittest.main()
