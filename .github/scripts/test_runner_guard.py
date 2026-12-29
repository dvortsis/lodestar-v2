#!/usr/bin/env python3
"""Tests for runner_guard.py (M8-PERF-3).

Run: python3 .github/scripts/test_runner_guard.py
"""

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

# Appended, not first: a module in this folder must never shadow the standard library here.
sys.path.append(str(Path(__file__).resolve().parent))
import runner_guard as g  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
REF_IF = g.REF_IF
GATE_RUN = "".join("          " + line + "\n" for line in g.GATE_RUN.splitlines())

BENCH_OK = f"""\
name: Bench 10M
on:
  schedule:
    - cron: "17 3 * * 1"
  push:
    branches: ["release/v[0-9]+.[0-9]+", "release/v[0-9]+.[0-9]+.[0-9]+"]
  workflow_dispatch:
    inputs:
      smoke_only:
        type: boolean
        default: false
      search_only:
        type: boolean
        default: false
permissions: {{}}
jobs:
  gate:
    runs-on: ubuntu-latest
    permissions:
      contents: read
    steps:
      - name: check the ref
        shell: bash
        env:
          REF: ${{{{ github.ref }}}}
          EVENT: ${{{{ github.event_name }}}}
        run: |
{GATE_RUN}  bench:
    needs: gate
    if: {REF_IF}
    runs-on: lodestar-bench-10m
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          persist-credentials: false
      - run: echo "$SMOKE"
        env:
          SMOKE: ${{{{ inputs.smoke_only }}}}
"""


def job(runs_on, extra=""):
    return f"name: x\non: push\npermissions: {{}}\njobs:\n  a:\n{extra}    runs-on: {runs_on}\n    steps: []\n"


class OtherWorkflows(unittest.TestCase):
    def bad(self, text, name="x.yml"):
        problems = g.check_workflow(name, text)
        self.assertTrue(problems, f"expected a problem in:\n{text}")
        return problems

    def ok(self, text, name="x.yml"):
        self.assertEqual(g.check_workflow(name, text), [])

    def test_hosted_images_pass(self):
        for ro in ["ubuntu-latest", "windows-latest", "macos-latest", "ubuntu-24.04", "macos-14", "[ubuntu-latest]"]:
            with self.subTest(ro=ro):
                self.ok(job(ro))

    def test_label_as_a_string(self):
        for ro in ["lodestar-bench-10m", "LODESTAR-Bench-10M", '"lodestar-bench-10m"']:
            with self.subTest(ro=ro):
                self.bad(job(ro))

    def test_label_in_a_list(self):
        self.bad(job("[self-hosted, lodestar-bench-10m]"))
        self.bad(job("[lodestar-bench-10m]"))
        self.bad(job("\n      - linux\n      - lodestar-bench-10m"))

    def test_label_in_a_group_or_labels_mapping(self):
        self.bad(job("\n      group: default\n      labels: [lodestar-bench-10m]"))
        self.bad(job("\n      labels: lodestar-bench-10m"))
        # A mapping is refused even without the label: groups are self-hosted or larger runners.
        self.bad(job("\n      group: bench"))

    def test_label_in_an_expression(self):
        self.bad(job("${{ 'lodestar-bench-10m' }}"))
        self.bad(job("${{ github.ref == 'refs/heads/main' && 'lodestar-bench-10m' || 'ubuntu-latest' }}"))

    def test_label_built_by_an_expression_without_its_text(self):
        for ro in ["${{ format('lodestar-bench-{0}', '10m') }}", "${{ inputs.runner }}", "${{ vars.RUNNER }}",
                   "${{ github.event.inputs.runner }}", "${{ fromJSON(needs.a.outputs.os) }}",
                   "${{ matrix.os == 'x' && 'y' || 'z' }}"]:
            with self.subTest(ro=ro):
                self.bad(job(ro))

    def test_label_as_a_matrix_value(self):
        strat = "    strategy:\n      matrix:\n        os: [ubuntu-latest, lodestar-bench-10m]\n"
        self.bad(job("${{ matrix.os }}", strat))
        strat = "    strategy:\n      matrix:\n        os: [ubuntu-latest]\n        include:\n          - os: lodestar-bench-10m\n"
        self.bad(job("${{ matrix.os }}", strat))

    def test_matrix_of_hosted_images_passes(self):
        strat = "    strategy:\n      matrix:\n        os: [ubuntu-latest, windows-latest]\n"
        self.ok(job("${{ matrix.os }}", strat))
        strat = "    strategy:\n      matrix:\n        os: [ubuntu-latest]\n        include:\n          - os: macos-latest\n"
        self.ok(job("${{ matrix.os }}", strat))

    def test_dynamic_or_missing_matrix_fails(self):
        self.bad(job("${{ matrix.os }}", "    strategy:\n      matrix: ${{ fromJSON(needs.a.outputs.m) }}\n"))
        self.bad(job("${{ matrix.os }}", "    strategy:\n      matrix:\n        os: ${{ fromJSON(needs.a.outputs.o) }}\n"))
        self.bad(job("${{ matrix.os }}"))
        self.bad(job("${{ matrix.os }}", "    strategy:\n      matrix:\n        os: ['${{ inputs.os }}']\n"))

    def test_no_dynamic_matrix_is_allowed_even_in_ci_yml(self):
        # ci.yml's test matrix was the one exception until X-ci-test-shard made it literal.
        for expr in ["${{ fromJSON(needs.changes.outputs.test_os) }}", "${{ fromJSON(inputs.os) }}"]:
            text = (f"name: x\non: push\npermissions: {{}}\njobs:\n  test:\n    strategy:\n      matrix:\n        os: {expr}\n"
                    "    runs-on: ${{ matrix.os }}\n    steps: []\n")
            for name in ["ci.yml", "other.yml"]:
                with self.subTest(expr=expr, name=name):
                    self.bad(text, name)

    def test_exclude_may_be_an_expression_because_it_only_removes(self):
        base = ("name: x\non: push\npermissions: {}\njobs:\n  test:\n    strategy:\n      matrix:\n"
                "        os: [ubuntu-latest, windows-latest, macos-latest]\n        shard: [a, b]\n{x}"
                "    runs-on: ${{ matrix.os }}\n    steps: []\n")
        for x in ["        exclude:\n          - os: ${{ !contains(fromJSON(needs.c.outputs.os), 'macos-latest') && 'macos-latest' || 'none' }}\n",
                  "        exclude: ${{ fromJSON(needs.c.outputs.drop) }}\n", ""]:
            with self.subTest(exclude=x):
                self.ok(base.replace("{x}", x), "ci.yml")

    def test_matrix_keys_match_without_case(self):
        base = ("name: x\non: push\npermissions: {}\njobs:\n  test:\n    strategy:\n      matrix:\n{m}"
                "    runs-on: ${{ matrix.os }}\n    steps: []\n")
        for m in ["        os: [ubuntu-latest]\n        include:\n          - OS: self-hosted\n",
                  "        os: [ubuntu-latest]\n        include:\n          - OS: ${{ format('a{0}', 'b') }}\n",
                  "        OS: ${{ fromJSON(needs.a.outputs.o) }}\n",
                  "        os: [ubuntu-latest]\n        OS: [self-hosted]\n",
                  "        os: [ubuntu-latest]\n        Include:\n          - os: self-hosted\n",
                  "        os: [ubuntu-latest]\n        include:\n          - os: macos-latest\n            Os: x\n"]:
            with self.subTest(m=m):
                self.bad(base.replace("{m}", m))
        self.ok(base.replace("{m}", "        OS: [ubuntu-latest]\n"))

    def test_a_strategy_expression_fails_cleanly(self):
        self.bad(job("${{ matrix.os }}", "    strategy: ${{ fromJSON(needs.a.outputs.s) }}\n"))

    def test_a_literal_matrix_still_checks_include(self):
        base = ("name: x\non: push\npermissions: {}\njobs:\n  test:\n    strategy:\n      matrix:\n"
                "        os: [ubuntu-latest]\n{inc}    runs-on: ${{ matrix.os }}\n    steps: []\n")
        for inc in ["        include:\n          - os: ${{ format('lodestar-bench-{0}', '10m') }}\n",
                    '        include:\n          - os: "lodestar\\x2dbench-10m"\n',
                    "        include:\n          - os: self-hosted\n",
                    "        include:\n          - os: ${{ needs.c.outputs.os }}\n",
                    "        include: ${{ fromJSON(needs.changes.outputs.inc) }}\n"]:
            with self.subTest(inc=inc):
                self.bad(base.replace("{inc}", inc), "ci.yml")
        self.ok(base.replace("{inc}", "        include:\n          - os: macos-latest\n"), "ci.yml")

    def test_an_escaped_label_is_caught(self):
        self.bad(job('"lodestar\\x2dbench-10m"'))
        self.bad("name: x\non: push\nenv:\n  R: \"LODESTAR\\u002dBENCH-10M\"\njobs:\n  a:\n    runs-on: ubuntu-latest\n"
                 "    steps: []\n")

    def test_self_hosted_without_the_label(self):
        self.bad(job("self-hosted"))
        self.bad(job("[self-hosted, linux, x64]"))
        self.bad(job("${{ matrix.os }}", "    strategy:\n      matrix:\n        os: [self-hosted]\n"))

    def test_unknown_runner_names_fail(self):
        for ro in ["linux", "x64", "bench", "ubuntu-latest-bench"]:
            with self.subTest(ro=ro):
                self.bad(job(ro))

    def test_label_anywhere_else_in_the_file(self):
        self.bad("name: x\non: push\n# lodestar-bench-10m\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps: []\n")
        self.bad("name: x\non: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    env:\n      R: lodestar-bench-10m\n"
                 "    steps: []\n")

    def test_label_on_a_pull_request_job(self):
        for event in ["pull_request", "pull_request_target", "[push, pull_request]",
                      "\n  pull_request_target:\n    types: [opened]"]:
            with self.subTest(event=event):
                text = f"name: x\non: {event}\njobs:\n  a:\n    runs-on: lodestar-bench-10m\n    steps: []\n"
                self.bad(text)

    def test_reusable_workflows(self):
        self.ok("name: x\non: push\npermissions: {}\njobs:\n  a:\n    uses: ./.github/workflows/y.yml\n")
        self.bad("name: x\non: push\npermissions: {}\njobs:\n  a:\n    uses: someone/repo/.github/workflows/y.yml@main\n")

    def test_a_file_that_does_not_parse_fails(self):
        self.bad("name: x\non: [push\n")
        self.bad("- just a list\n")


class BenchWorkflow(unittest.TestCase):
    def problems(self, text):
        return g.check_workflow(g.BENCH, text)

    def test_the_reference_bench_workflow_passes(self):
        self.assertEqual(self.problems(BENCH_OK), [])

    def test_untrusted_triggers_fail(self):
        for event in ["pull_request", "pull_request_target", "workflow_run", "issue_comment", "pull_request_review",
                      "pull_request_review_comment", "discussion_comment", "repository_dispatch", "workflow_call",
                      "merge_group"]:
            with self.subTest(event=event):
                text = BENCH_OK.replace("on:\n", f"on:\n  {event}:\n", 1)
                self.assertTrue(any(repr(event) in p for p in self.problems(text)), self.problems(text))

    def test_on_as_a_string_or_list(self):
        self.assertTrue(self.problems(BENCH_OK.replace("on:\n", "on: pull_request\nx:\n", 1)))
        text = BENCH_OK.replace("on:\n  schedule:", "on: [push, pull_request]\nold:\n  schedule:", 1)
        self.assertTrue(self.problems(text))

    def test_push_only_to_release(self):
        old = '["release/v[0-9]+.[0-9]+", "release/v[0-9]+.[0-9]+.[0-9]+"]'
        for branches in ['["main"]', '["**"]', '["release/**"]', '["release/*"]', '["release/v*"]']:
            with self.subTest(branches=branches):
                self.assertTrue(self.problems(BENCH_OK.replace(old, branches)))
        text = BENCH_OK.replace(f"    branches: {old}", f"    branches: {old}\n    tags: [\"*\"]")
        self.assertTrue(self.problems(text))

    def test_push_matches_release_lines_only(self):
        def runs(branch):
            return any(g.filter_matches(p, branch) for p in g.BENCH_PUSH_BRANCHES)
        for branch in ["release/v1.0", "release/v0.5.1", "release/v10.12", "release/v1.0.3"]:
            with self.subTest(branch=branch):
                self.assertTrue(runs(branch))
        for branch in ["release/v052-rc1", "release/rc3-cut", "release/rc4-docs", "release/R-legal-status",
                       "release/v052-tokio-notice", "release/v1.0-docs", "release/v1.0/x", "release/v.1", "main",
                       "release/v1", "release/v1.0.3.4", "slice/release/v1.0"]:
            with self.subTest(branch=branch):
                self.assertFalse(runs(branch))

    def test_filter_syntax(self):
        self.assertTrue(g.filter_matches("feature/*", "feature/a"))
        self.assertFalse(g.filter_matches("feature/*", "feature/a/b"))
        self.assertTrue(g.filter_matches("feature/**", "feature/a/b"))
        self.assertTrue(g.filter_matches("v1.?", "v1."))
        self.assertTrue(g.filter_matches("v1.?", "v1"))
        self.assertFalse(g.filter_matches("v[0-9]+", "v"))
        self.assertTrue(g.filter_matches("v[0-9]+", "v123"))

    def test_dispatch_on_a_backport_branch_is_refused_by_the_if(self):
        # A rough evaluator for REF_IF's release clause, as GitHub reads it.
        def release_line(ref_name):
            return ref_name.startswith("release/v") and "." in ref_name and "-" not in ref_name
        self.assertIn("contains(github.ref_name, '.') && !contains(github.ref_name, '-')", g.REF_IF)
        for name in ["release/v1.0", "release/v0.5.1"]:
            self.assertTrue(release_line(name))
        for name in ["release/v052-rc1", "release/v052-tokio-notice", "release/v1.0-docs", "release/rc3-cut"]:
            self.assertFalse(release_line(name))

    def test_the_ref_if_splits_by_event(self):
        for part in ["github.event_name == 'schedule' && github.ref == 'refs/heads/main'",
                     "github.event_name == 'push' && (startsWith(github.ref, 'refs/heads/release/v')",
                     "github.event_name == 'workflow_dispatch'"]:
            self.assertIn(part, g.REF_IF)

    def test_dispatch_inputs(self):
        self.assertEqual(g.BENCH_INPUTS, {"smoke_only", "search_only"})
        self.assertEqual(self.problems(BENCH_OK), [])
        for kind in ("string", "boolean", "choice", "environment"):
            with self.subTest(kind=kind):
                text = BENCH_OK.replace("      smoke_only:", f"      ref:\n        type: {kind}\n      smoke_only:")
                self.assertTrue(self.problems(text))
        # Each of the two on its own, and with no type at all.
        for name in sorted(g.BENCH_INPUTS):
            for spec in ["        type: string\n", ""]:
                with self.subTest(name=name, spec=spec):
                    text = swap(BENCH_OK, f"      {name}:\n        type: boolean\n", f"      {name}:\n{spec}")
                    self.assertTrue(self.problems(text))

    def test_permissions(self):
        self.assertTrue(self.problems(BENCH_OK.replace("permissions: {}", "permissions: write-all")))
        self.assertTrue(self.problems(BENCH_OK.replace("permissions: {}\n", "")))
        self.assertTrue(self.problems(BENCH_OK.replace("contents: read", "contents: write")))
        self.assertTrue(self.problems(BENCH_OK.replace("contents: read", "contents: read\n      actions: write")))

    def test_secrets_and_vars(self):
        for ref in ["${{ secrets.TOKEN }}", "${{ secrets['TOKEN'] }}", "${{ vars.X }}", "${{ toJSON(secrets) }}",
                    "${{ toJSON(vars) }}", "${{ github.token }}", "${{ SECRETS.X }}",
                    "${{ github['token'] }}", '${{ github["token"] }}', "${{ toJSON(github) }}"]:
            with self.subTest(ref=ref):
                self.assertTrue(self.problems(BENCH_OK.replace("${{ inputs.smoke_only }}", ref)))

    def test_no_expression_inside_run(self):
        text = BENCH_OK.replace('run: echo "$SMOKE"', 'run: echo "${{ github.event.head_commit.message }}"')
        self.assertTrue(self.problems(text))

    def test_ref_check_on_the_labelled_job(self):
        self.assertTrue(self.problems(BENCH_OK.replace(f"    if: {REF_IF}\n", "")))
        self.assertTrue(self.problems(BENCH_OK.replace(f"if: {REF_IF}", "if: true")))

    def test_the_labelled_job_needs_the_gate(self):
        self.assertTrue(self.problems(BENCH_OK.replace("    needs: gate\n", "")))
        self.assertTrue(self.problems(BENCH_OK.replace("    needs: gate\n", "    needs: [gate, other]\n")))
        self.assertEqual(self.problems(BENCH_OK.replace("    needs: gate\n", "    needs: [gate]\n")), [])

    def test_the_gate_job_is_pinned(self):
        gate_end = BENCH_OK.index("  bench:\n")
        for name, text in {
            "no gate": BENCH_OK.replace(BENCH_OK[BENCH_OK.index("  gate:\n"):gate_end], ""),
            "a looser pattern": BENCH_OK.replace(r"release/v[0-9]+\.[0-9]+", "release/v.+", 1),
            "no anchor": BENCH_OK.replace(r"(\.[0-9]+)?)$ ]]", r"(\.[0-9]+)?) ]]", 1),
            "a skipped check": BENCH_OK.replace("set -euo pipefail\n", "set -euo pipefail\n          exit 0\n", 1),
            "an if": BENCH_OK.replace("  gate:\n    runs-on", "  gate:\n    if: false\n    runs-on"),
            "continue on error": BENCH_OK.replace("  gate:\n    runs-on", "  gate:\n    continue-on-error: true\n    runs-on"),
            "another shell": BENCH_OK.replace("        shell: bash\n", "        shell: sh\n", 1),
            "the ref inlined": BENCH_OK.replace("REF: ${{ github.ref }}", "REF: refs/heads/main"),
            "a second step": BENCH_OK.replace("    steps:\n      - name: check the ref",
                                              "    steps:\n      - run: echo hi\n      - name: check the ref"),
            "on the label": BENCH_OK.replace("  gate:\n    runs-on: ubuntu-latest", "  gate:\n    runs-on: lodestar-bench-10m"),
        }.items():
            with self.subTest(name):
                self.assertTrue(self.problems(text), text)

    def test_the_gate_admits_main_and_release_lines_only(self):
        """The pinned script, run by bash as the job runs it."""
        def gate(ref, event):
            env = dict(os.environ, REF=ref, EVENT=event)
            return subprocess.run(["bash", "-c", g.GATE_RUN], env=env, capture_output=True, text=True).returncode
        for ref, event in [("refs/heads/main", "schedule"), ("refs/heads/main", "workflow_dispatch"),
                           ("refs/heads/release/v1.0", "push"), ("refs/heads/release/v0.5.1", "push"),
                           ("refs/heads/release/v10.12", "workflow_dispatch")]:
            with self.subTest(ref=ref, event=event):
                self.assertEqual(gate(ref, event), 0)
        for ref, event in [("refs/heads/release/vx.y", "push"), ("refs/heads/release/vx.y", "workflow_dispatch"),
                           ("refs/heads/release/v1.0-docs", "push"), ("refs/heads/release/v1", "push"),
                           ("refs/heads/release/v1.0.3.4", "push"), ("refs/heads/release/v1.x", "push"),
                           ("refs/heads/release/v1.0\nrefs/heads/main", "push"), ("refs/heads/main\n", "schedule"),
                           ("refs/tags/v1.0", "push"), ("refs/heads/slice/release/v1.0", "push"),
                           ("refs/pull/1/merge", "workflow_dispatch"), ("refs/heads/release/v1.0", "schedule"),
                           ("refs/heads/main", "push"), ("refs/heads/main", "pull_request"), ("", "schedule")]:
            with self.subTest(ref=ref, event=event):
                self.assertEqual(gate(ref, event), 1)
        self.assertEqual(g.GATE_REF, r"^refs/heads/(main|release/v[0-9]+\.[0-9]+(\.[0-9]+)?)$")

    def test_runs_on_exactly_the_label(self):
        for ro in ["[self-hosted, lodestar-bench-10m]", "${{ 'lodestar-bench-10m' }}", "self-hosted"]:
            with self.subTest(ro=ro):
                self.assertTrue(self.problems(BENCH_OK.replace("runs-on: lodestar-bench-10m", f"runs-on: {ro}")))
        # A hosted helper job (a summary) is fine.
        self.assertEqual(self.problems(BENCH_OK.replace(
            "runs-on: lodestar-bench-10m", "runs-on: ubuntu-latest").replace(f"    if: {REF_IF}\n", "")), [])

    def test_pinned_actions_and_no_credentials(self):
        self.assertTrue(self.problems(BENCH_OK.replace(
            "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1", "actions/checkout@v4")))
        self.assertTrue(self.problems(BENCH_OK.replace("persist-credentials: false", "persist-credentials: true")))
        self.assertTrue(self.problems(BENCH_OK.replace(
            "        with:\n          persist-credentials: false\n", "")))

    def test_no_container_environment_or_reusable_call(self):
        for extra in ["    environment: bench\n", "    container: ubuntu:24.04\n", "    services:\n      db:\n        image: x\n"]:
            with self.subTest(extra=extra):
                self.assertTrue(self.problems(BENCH_OK.replace("    runs-on:", extra + "    runs-on:")))
        text = BENCH_OK + "  other:\n    uses: ./.github/workflows/ci.yml\n"
        self.assertTrue(self.problems(text))


class Repo(unittest.TestCase):
    def test_the_repository_is_clean(self):
        self.assertEqual(g.check(ROOT), [])

    def test_every_other_workflow_passes_one_by_one(self):
        # main's runs-on expressions (ci.yml's literal matrix.os with an
        # expression-driven exclude, companions-smoke's literal one) must not
        # trip the expression rule.
        names = sorted(p.name for p in (ROOT / ".github/workflows").iterdir() if p.suffix in {".yml", ".yaml"})
        self.assertIn("ci.yml", names)
        self.assertIn("companions-smoke.yml", names)
        for name in names:
            with self.subTest(workflow=name):
                text = (ROOT / ".github/workflows" / name).read_text(encoding="utf-8")
                self.assertEqual(g.check_workflow(name, text), [])

    def test_the_real_bench_workflow_runs_on_the_label(self):
        text = (ROOT / ".github/workflows" / g.BENCH).read_text(encoding="utf-8")
        self.assertIn(f"runs-on: {g.LABEL}", text)

    def tree(self, files):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        root = Path(d.name)
        for rel, body in files.items():
            (root / rel).parent.mkdir(parents=True, exist_ok=True)
            (root / rel).write_text(body, encoding="utf-8")
        return root

    def test_a_missing_bench_workflow_or_a_yaml_file_is_caught(self):
        root = self.tree({".github/workflows/a.yaml": job("lodestar-bench-10m")})
        problems = g.check(root)
        self.assertTrue(any("missing" in p for p in problems))
        self.assertTrue(any(p.startswith("a.yaml") for p in problems))

    def test_upper_case_suffixes_and_other_files_in_workflows_are_checked(self):
        root = self.tree({".github/workflows/bench-10m.yml": BENCH_OK,
                          ".github/workflows/X.YML": job("self-hosted"),
                          ".github/workflows/notes.txt": "lodestar-bench-10m\n"})
        problems = g.check(root)
        self.assertTrue(any(p.startswith("X.YML") for p in problems), problems)
        self.assertTrue(any(p.startswith(".github/workflows/notes.txt") for p in problems), problems)

    def test_a_module_shadowing_the_standard_library_is_caught(self):
        for rel in ["selectors.py", ".github/scripts/selectors.py", ".github/scripts/json.py",
                    ".github/scripts/yaml.py", ".github/scripts/re.cpython-313-x86_64-linux-gnu.so",
                    "argparse.py", "unittest/__init__.py", "docs/operations/imports/pilots/smoke/pathlib.py",
                    ".github/scripts/ast.pyc"]:
            with self.subTest(rel=rel):
                root = self.tree({".github/workflows/bench-10m.yml": BENCH_OK, rel: "x = 1\n"})
                self.assertTrue(any("shadows the module" in p for p in g.check(root)), g.check(root))
        # Not module-shaped, or not a standard name: fine.
        root = self.tree({".github/workflows/bench-10m.yml": BENCH_OK, "json.md": "x\n", "unittest/notes.txt": "x\n",
                          ".github/scripts/ci_changes.py": "x = 1\n", "docs/json/x.py": "x\n"})
        self.assertFalse(any("shadows" in p for p in g.check(root)), g.check(root))

    def test_an_undecodable_file_is_reported(self):
        root = self.tree({".github/workflows/bench-10m.yml": BENCH_OK})
        (root / ".github/notes.bin").write_bytes("lodestar-bench-10m".encode("utf-16"))
        self.assertTrue(any("isn't UTF-8" in p for p in g.check(root)), g.check(root))

    def test_a_script_naming_the_label_is_caught(self):
        root = self.tree({".github/workflows/bench-10m.yml": BENCH_OK,
                          ".github/scripts/print_os.py": 'print(\'["lodestar-bench-10m"]\')\n',
                          ".github/actions/x/action.yml": "runs:\n  using: composite\n"})
        self.assertEqual(g.check(root), [".github/scripts/print_os.py: names the bench runner's label 'lodestar-bench-10m'"])

    def test_local_actions_are_checked(self):
        action = "runs:\n  using: composite\n  steps:\n      - uses: {u}\n      - run: echo ok\n        shell: bash\n"
        root = self.tree({".github/workflows/bench-10m.yml": BENCH_OK,
                          ".github/actions/x/action.yml": action.format(u="actions/checkout@v4"),
                          ".github/actions/y/action.yaml": action.format(
                              u="actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"),
                          ".github/actions/z/action.yml": "runs:\n  using: composite\n  steps:\n"
                                                          "      - run: echo '${{ toJSON(secrets) }}'\n"})
        problems = g.check(root)
        self.assertTrue(any(p.startswith(".github/actions/x/action.yml") and "not pinned" in p for p in problems), problems)
        self.assertFalse(any(p.startswith(".github/actions/y/") for p in problems), problems)
        self.assertTrue(any(p.startswith(".github/actions/z/action.yml") and "computed" in p for p in problems), problems)

    def test_main_exit_status(self):
        root = self.tree({".github/workflows/bench-10m.yml": BENCH_OK})
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(g.main(["x", str(root)]), 0)
        self.assertIn("only bench-10m.yml", out.getvalue())
        (root / ".github/workflows/b.yml").write_text(job("self-hosted"), encoding="utf-8")
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(g.main(["x", str(root)]), 1)
        self.assertIn("b.yml: job a: runs-on names self-hosted", out.getvalue())


def real(name):
    return (ROOT / ".github/workflows" / name).read_text(encoding="utf-8")


def swap(text, old, new, count=1):
    assert text.count(old) == count, (old, text.count(old))
    return text.replace(old, new)


class BenchRuns(unittest.TestCase):
    """The real bench-10m.yml's scripts, run by bash as the job runs them, on
    tools that only record how they were called."""

    LINE = "format=1 generator=1 seed=1 torrents=10000000 store_schema=30 sha256=aa"
    SEARCH = "search-bench on the kept library (10M)"

    def setUp(self):
        self.workflow = g.yaml.safe_load(real("bench-10m.yml"))
        self.steps = {s["name"]: s for s in self.workflow["jobs"]["bench"]["steps"] if "name" in s}
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        (self.root / "reports").mkdir()
        (self.root / "target/release").mkdir(parents=True)
        self.dataset = self.root / "disk/dataset-10m"
        (self.dataset / "index/v10-t2").mkdir(parents=True)
        self.digest = self.root / "10m.digest"
        self.digest.write_text(self.LINE + "\n", encoding="utf-8")
        self.tool("search-bench", "")
        self.tool("size-report", "")
        self.tool("dataset-digest", "exit 0")

    def tool(self, name, body):
        path = self.root / "target/release" / name
        path.write_text(f'#!/bin/bash\necho "{name} $*" >> calls\n{body}\n', encoding="utf-8")
        path.chmod(0o755)

    def run_step(self, name, **env):
        env = {"PATH": os.environ["PATH"], "DATASET": str(self.dataset), "DIGEST": "10m.digest",
               "TORRENTS": "10000000", "SMOKE_ONLY": "false", "SEARCH_ONLY": "false", "GITHUB_SHA": "a" * 40,
               "GITHUB_REF_NAME": "main", "GITHUB_STEP_SUMMARY": str(self.root / "summary.md"),
               "GITHUB_OUTPUT": str(self.root / "output"), **env}
        # How the steps before it ended, where the step reads that.
        for key, value in self.steps[name].get("env", {}).items():
            self.assertRegex(value, r"^\$\{\{ steps\.\w+\.outcome \}\}$")
            env.setdefault(key, "success")
        return subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", self.steps[name]["run"]],
                              cwd=self.root, env=env, capture_output=True, text=True)

    def calls(self):
        path = self.root / "calls"
        return path.read_text(encoding="utf-8").splitlines() if path.exists() else []

    def summary(self, **env):
        (self.root / "summary.md").unlink(missing_ok=True)
        run = self.run_step("summary", **env)
        return run.returncode, (self.root / "summary.md").read_text(encoding="utf-8")

    def report(self, name, verdict="pass", rows=()):
        (self.root / "reports" / name).write_text(json.dumps(
            {"tool": "t", "mode": "default", "verdict": verdict, "rows": list(rows)}), encoding="utf-8")

    FULL = ("smoke-size", "smoke-search", "smoke-ingest", "size", "size-low", "search", "search-low", "ingest")

    def full_run(self):
        for name in self.FULL:
            self.report(name + ".json")

    def test_the_summary_reads_how_the_steps_ended(self):
        """Each outcome it reads is a step of this job: an id that isn't one is always empty."""
        ids = {s.get("id") for s in self.steps.values()}
        env = self.steps["summary"]["env"]
        self.assertEqual({v.split(".")[1] for v in env.values()}, ids - {None})
        run = self.steps["summary"]["run"]
        for key in env:
            self.assertIn(f'"{key}"', run)

    def test_the_inputs_are_the_guards(self):
        on = g.triggers(self.workflow)
        self.assertEqual(set(on["workflow_dispatch"]["inputs"]), g.BENCH_INPUTS)
        env = self.workflow["jobs"]["bench"]["env"]
        self.assertEqual(env["SEARCH_ONLY"], "${{ inputs.search_only }}")

    def test_a_search_only_run_skips_every_other_measurement(self):
        self.assertEqual(self.steps[self.SEARCH]["if"], "env.SEARCH_ONLY == 'true'")
        runs = {name for name, s in self.steps.items() if "env.SEARCH_ONLY != 'true'" not in str(s.get("if", ""))}
        # The digest step waits for the size step, which it skips.
        self.assertIn("steps.size.outputs.library == 'finished'", self.steps["dataset digest"]["if"])
        self.assertEqual(self.steps["size-report (10M)"]["id"], "size")
        self.assertEqual(runs, {"machine", "build", self.SEARCH, "dataset digest", "summary", "upload reports"})

    def test_both_boxes_are_refused_before_anything_runs(self):
        run = self.run_step("machine", SMOKE_ONLY="true", SEARCH_ONLY="true")
        self.assertEqual(run.returncode, 1)
        self.assertIn("not both", run.stdout)

    def test_search_only_measures_the_committed_library(self):
        run = self.run_step(self.SEARCH, SEARCH_ONLY="true")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(self.calls(), [
            f"dataset-digest --dataset {self.dataset} --torrents 10000000 --expect 10m.digest",
            f"search-bench --dataset {self.dataset} --torrents 10000000 --built-only --json reports/search.json"])

    def test_search_only_stops_at_any_other_library_and_touches_nothing(self):
        """1: another line, or a library to rebuild. 2: a folder the tool never deletes."""
        for status in (1, 2):
            with self.subTest(status=status):
                (self.root / "calls").unlink(missing_ok=True)
                self.tool("dataset-digest", f"exit {status}")
                run = self.run_step(self.SEARCH, SEARCH_ONLY="true")
                self.assertEqual(run.returncode, 1)
                self.assertIn("::error::The kept library doesn't match 10m.digest", run.stdout)
                self.assertEqual([c.split()[0] for c in self.calls()], ["dataset-digest"])
                self.assertTrue((self.dataset / "index/v10-t2").is_dir())
        (self.root / "calls").unlink()
        self.digest.unlink()
        run = self.run_step(self.SEARCH, SEARCH_ONLY="true")
        self.assertEqual(run.returncode, 1)
        self.assertIn("There's no 10m.digest", run.stdout)
        self.assertEqual(self.calls(), [])

    def test_an_index_format_change_keeps_the_library_and_asks_for_the_new_line(self):
        # size-report finds no index in its format and makes one, as `build_until` does.
        self.tool("size-report", 'if [ -d "$2/index/v10-t2" ]; then mv "$2/index/v10-t2" "$2/index/v11-t2"; fi')
        (self.dataset / "bench.db").write_text("kept", encoding="utf-8")
        # Only an index folder's name reaches the summary.
        (self.dataset / "index/<b>x").mkdir()
        run = self.run_step("size-report (10M)")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertTrue((self.dataset / "bench.db").exists(), "the library was built again")
        self.assertFalse((self.root / "reports/dataset-rebuilt.txt").exists())
        new = self.LINE.replace("aa", "bb")
        (self.root / "reports/dataset-digest.txt").write_text(new + "\n", encoding="utf-8")
        _, text = self.summary()
        self.assertIn("### Commit this line as `10m.digest`", text)
        self.assertIn(f"```text\n{new}\n```", text)
        self.assertIn("the index format changed (v10-t2 -> v11-t2)", text)
        self.assertNotIn("<b>", text)
        # Once it's committed, the next run keeps everything and asks for nothing.
        self.digest.write_text(new + "\n", encoding="utf-8")
        (self.root / "reports/dataset-reindexed.txt").unlink()
        self.assertEqual(self.run_step("size-report (10M)").returncode, 0)
        self.assertFalse((self.root / "reports/dataset-reindexed.txt").exists())
        _, text = self.summary()
        self.assertIn("There's nothing to commit", text)
        self.assertNotIn("Commit this line", text)

    def test_a_finished_library_gets_its_line_whatever_fails_later(self):
        self.tool("size-report", "exit 1")
        self.assertEqual(self.run_step("size-report (10M)").returncode, 1)
        self.assertFalse((self.root / "output").exists())
        self.tool("size-report", "")
        self.assertEqual(self.run_step("size-report (10M)").returncode, 0)
        self.assertEqual((self.root / "output").read_text(encoding="utf-8"), "library=finished\n")

    def test_low_resource_mode_never_stops_the_parts_that_gate(self):
        """owner-decisions §2.107, item 69."""
        for step, tool in [("size-report (10M)", "size-report"), ("search-bench (10M)", "search-bench")]:
            with self.subTest(step=step):
                self.tool(tool, '[[ "$*" != *--low-resource* ]]')
                run = self.run_step(step)
                self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
                self.assertIn(f"::warning::{tool} stopped in low-resource mode", run.stdout)
                # As shipped, it does stop them.
                self.tool(tool, '[[ "$*" == *--low-resource* ]]')
                self.assertEqual(self.run_step(step).returncode, 1)

    def test_a_library_that_does_not_match_is_built_again(self):
        self.tool("dataset-digest", "exit 1")
        self.tool("size-report", 'mkdir -p "$2/index/v10-t2"')
        (self.dataset / "bench.db").write_text("old", encoding="utf-8")
        run = self.run_step("size-report (10M)")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertFalse((self.dataset / "bench.db").exists())
        (self.root / "reports/dataset-digest.txt").write_text(self.LINE.replace("aa", "cc"), encoding="utf-8")
        _, text = self.summary()
        self.assertIn("This run built the library again", text)
        self.assertIn("Commit this line", text)

    def test_the_summary_of_a_search_only_run(self):
        rows = [{"id": "search.api.regex.p95", "status": "pass", "note": "3 of 300 queries were cut short"},
                {"id": "rss.steady.max", "status": "fail", "value": 1646.7},
                {"id": "rss.steady.median", "status": "reported", "value": 1640.5},
                {"id": "rss.steady.max.files.store", "status": "reported", "value": 210.0}]
        self.report("search.json", "incomplete", rows)
        code, text = self.summary(SEARCH_ONLY="true")
        self.assertEqual(code, 0, text)
        self.assertNotIn("missing", text)
        self.assertIn("- search.json: search.api.regex.p95: 3 of 300 queries were cut short", text)
        self.assertIn("| All of it (VmRSS) | 1640 | 1647 |", text)
        self.assertIn("| - the store | ? | 210 |", text)
        self.assertNotIn("gate 1.0 all passed", text)
        self.assertIn("doesn't replace a full run", text)
        # A failing one fails the run, and so does one that wrote nothing.
        self.report("search.json", "fail", rows)
        self.assertEqual(self.summary(SEARCH_ONLY="true")[0], 1)
        (self.root / "reports/search.json").unlink()
        code, text = self.summary(SEARCH_ONLY="true", KEPT_STEP="failure")
        self.assertEqual(code, 1)
        self.assertIn("| search.json |  | **missing** | not written |", text)

    def test_a_search_only_run_that_measured_nothing_failed_and_says_why(self):
        """What search-bench writes when the index has another format: one row, `run`, in an
        `incomplete` report."""
        why = ("the dataset couldn't be opened: the dataset at /bench/dataset-10m has no index in this build's format: "
               "run size-report on it first, which builds what's missing")
        self.report("search.json", "incomplete", [{"id": "run", "status": "unmeasured", "reason": why}])
        # The step's own exit status isn't needed to tell.
        for outcome in ("failure", "success"):
            with self.subTest(outcome=outcome):
                code, text = self.summary(SEARCH_ONLY="true", KEPT_STEP=outcome)
                self.assertEqual(code, 1)
                self.assertTrue(text.startswith("## Bench 10M: FAILED: the search part's rows did not all pass\n"), text)
                self.assertIn(f"- **search.json**: it stopped: `{why}`", text)
                self.assertIn(f"| search.json | t default | **stopped** | `{why}` |", text)
                self.assertNotIn("**incomplete**", text)
        # A reason is shown as text, whatever it holds.
        self.report("search.json", "incomplete", [{"id": "run", "status": "unmeasured", "reason": "a`<b>|\nc" * 100}])
        _, text = self.summary(SEARCH_ONLY="true")
        [row] = [x for x in text.splitlines() if x.startswith("| search.json")]
        self.assertEqual((row.count("`"), row.count("|")), (2, 5))

    def test_a_full_run_that_stopped_in_the_middle_failed(self):
        self.full_run()
        self.report("search.json", "incomplete", [{"id": "search.regex.p95", "status": "pass"},
                                                  {"id": "run", "status": "unmeasured", "reason": "the run stopped: x"}])
        code, text = self.summary(SEARCH_STEP="failure", WORKER_STEP="skipped")
        self.assertEqual(code, 1)
        self.assertIn("- **search.json**: it stopped: `the run stopped: x`", text)
        self.assertIn("- **worker memory**: its step didn't run", text)

    def test_the_first_line_says_whether_what_gates_1_0_passed(self):
        def first(**env):
            code, text = self.summary(**env)
            return code, text.splitlines()[0], text
        self.full_run()
        passed = "## Bench 10M: the rows that gate 1.0 all passed"
        self.assertEqual(first()[:2], (0, passed))
        # Low-resource mode and the smoke verdicts are shown, whatever they are.
        self.report("smoke-size.json", "fail", [{"id": "size.x", "status": "fail"}])
        self.report("size-low.json", "fail", [{"id": "size.store", "status": "fail"}])
        self.report("search-low.json", "incomplete", [{"id": "run", "status": "unmeasured", "reason": "x"}])
        code, line, text = first()
        self.assertEqual((code, line), (0, passed), text)
        self.assertIn("| size-low.json | t default | **fail** (reported only) | size.store |", text)
        self.assertIn("| search-low.json | t default | **stopped** (reported only) | `x` |", text)
        self.assertIn("| smoke-size.json | t default | **fail** (not gated) | size.x |", text)
        (self.root / "reports/search-low.json").unlink()
        code, line, text = first()
        self.assertEqual((code, line), (0, passed), text)
        self.assertIn("| search-low.json |  | **missing** (reported only) | not written |", text)
        # A row without a figure is named there, not passed over.
        self.report("search.json", "incomplete", [{"id": "nrt.ingest.max", "status": "unmeasured", "reason": "starved"}])
        code, line, text = first()
        self.assertEqual((code, line), (0, "## Bench 10M: no failure, but 1 of the rows that gate 1.0 have no figure"))
        self.assertIn("- search.json, no figure: nrt.ingest.max", text)
        # Each part that gates turns it red, and is named.
        failed = "## Bench 10M: FAILED: the rows that gate 1.0 did not all pass"
        self.report("search.json", "fail", [{"id": "search.regex.p95", "status": "fail"}])
        code, line, text = first()
        self.assertEqual((code, line), (1, failed))
        self.assertIn("- **search.json**: search.regex.p95", text)
        self.report("search.json")
        self.report("ingest.json", "incomplete", [{"id": "ingest.rate", "status": "unmeasured"}])
        code, line, text = first(INGEST_STEP="failure")
        self.assertEqual((code, line), (1, failed))
        self.assertIn("- **ingest.json**: has to say pass: ingest.rate", text)
        self.report("ingest.json")
        for step, name in [("SIZE_STEP", "size.json"), ("SEARCH_STEP", "search.json"), ("WORKER_STEP", "worker memory"),
                           ("INGEST_STEP", "ingest.json")]:
            with self.subTest(step=step):
                code, line, text = first(**{step: "failure"})
                self.assertEqual((code, line), (1, failed))
                self.assertIn(f"- **{name}**: its step ended as failure", text)
        # The line for the library isn't a row that gates, but losing it is said.
        code, line, text = first(DIGEST_STEP="failure")
        self.assertEqual((code, line), (0, passed))
        self.assertIn("digest line couldn't be made", text)

    def test_a_smoke_run_gates_nothing_but_has_to_run(self):
        for name in self.FULL[:3]:
            self.report(name + ".json", "fail" if name == "smoke-size" else "pass")
        skipped = dict.fromkeys(self.steps["summary"]["env"], "skipped")
        code, text = self.summary(SMOKE_ONLY="true", **skipped)
        self.assertEqual(code, 0, text)
        self.assertTrue(text.startswith("## Bench 10M: the tools run\n"), text)
        self.assertIn("nothing here gates 1.0", text)
        (self.root / "reports/smoke-ingest.json").unlink()
        code, text = self.summary(SMOKE_ONLY="true", **skipped)
        self.assertEqual(code, 1)
        self.assertIn("- **smoke-ingest.json**: not written", text)
        self.assertIn("| smoke-ingest.json |  | **missing** | not written |", text)

    def test_the_memory_table_names_the_figure_the_limit_is_held_to(self):
        """The limit is on Lodestar's own memory (owner-decisions §2.146); the summary follows `RSS_HELD` in search-bench.rs."""
        most = {"id": "rss.steady.max", "status": "pass", "value": 900.0}
        both = {"id": "rss.steady.own-and-shared", "status": "reported", "value": 455.0}
        for held, label in [(most, "All of it (VmRSS)"), (both, "Its own and shared together, highest of any reading")]:
            with self.subTest(label=label):
                rows = [{**x, "budget": 999.999999 if x is held else None} for x in (most, both)]
                self.report("search.json", "pass", rows)
                _, text = self.summary(SEARCH_ONLY="true")
                self.assertIn("| Its own and shared together, highest of any reading | | 455 |", text)
                self.assertEqual(text.count("The limit, "), 1)
                self.assertIn(f'The limit, 1000 MB, is held to the row "{label}".', text)

    def test_a_full_run_still_needs_every_report_that_gates(self):
        self.full_run()
        self.assertEqual(self.summary()[0], 0)
        for name in self.FULL:
            with self.subTest(name=name):
                (self.root / f"reports/{name}.json").unlink()
                self.assertEqual(self.summary()[0], 0 if name.endswith("-low") else 1)
                self.report(name + ".json")


class Pinning(unittest.TestCase):
    STEP = "name: x\non: push\npermissions: {{}}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {u}\n"

    def test_tags_and_branches_fail(self):
        for u in ["actions/checkout@v4", "dtolnay/rust-toolchain@stable", "Swatinem/rust-cache@v2",
                  "actions/checkout@3d3c42e", "actions/checkout", "docker://alpine:3.20",
                  "actions/checkout@3D3C42E5AAC5BA805825DA76410C181273BA90B1"]:
            with self.subTest(uses=u):
                self.assertTrue(any("not pinned" in p for p in g.check_workflow("x.yml", self.STEP.format(u=u))))

    def test_commits_local_actions_and_image_digests_pass(self):
        for u in ["actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
                  "github/codeql-action/init@3d3c42e5aac5ba805825da76410c181273ba90b1",
                  "./.github/actions/x", "docker://alpine@sha256:" + "a" * 64]:
            with self.subTest(uses=u):
                self.assertEqual(g.check_workflow("x.yml", self.STEP.format(u=u)), [])

    def test_every_real_workflow_is_checked(self):
        # ci.yml and web.yml were the last with tags; one unpinned step in any file fails.
        for name in ["ci.yml", "web.yml", "release.yml", "status-connector.yml"]:
            with self.subTest(workflow=name):
                text = real(name)
                pin = "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"
                self.assertIn(pin, text)
                bad = text.replace(pin, "actions/checkout@v4", 1)
                self.assertTrue(any("not pinned" in p for p in g.check_workflow(name, bad)))


class Permissions(unittest.TestCase):
    def wf(self, top="permissions: {}\n", job=""):
        return f"name: x\non: push\n{top}jobs:\n  a:\n    runs-on: ubuntu-latest\n{job}    steps: []\n"

    def test_a_top_level_mapping_is_required(self):
        for top in ["", "permissions: write-all\n", "permissions: read-all\n"]:
            with self.subTest(top=top):
                self.assertTrue(g.check_workflow("x.yml", self.wf(top)))
        self.assertEqual(g.check_workflow("x.yml", self.wf("permissions:\n  contents: read\n")), [])

    def test_packages_write_only_in_the_publish_job(self):
        grant = "    permissions:\n      contents: read\n      packages: write\n"
        for name, job_id in [("x.yml", "a"), ("release.yml", "a"), ("x.yml", "publish")]:
            text = self.wf(job=grant).replace("  a:\n", f"  {job_id}:\n")
            with self.subTest(name=name, job=job_id):
                self.assertTrue(any("packages: write" in p for p in g.check_workflow(name, text)))
        self.assertTrue(any("packages: write" in p for p in g.check_workflow(
            "x.yml", self.wf(job="    permissions: write-all\n"))))
        self.assertTrue(any("packages: write" in p for p in g.check_workflow(
            "x.yml", self.wf("permissions:\n  Packages: Write\n"))))
        # The real publish job keeps it.
        self.assertIn("      packages: write\n", real("release.yml"))
        self.assertEqual(g.check_workflow("release.yml", real("release.yml")), [])

    def test_attestations_and_id_token_write_only_in_publish_and_package_attest(self):
        for scope in ("attestations", "id-token"):
            grant = f"    permissions:\n      contents: read\n      {scope}: write\n"
            with self.subTest(scope=scope):
                text = self.wf(job=grant)
                self.assertTrue(any(f"{scope}: write" in p for p in g.check_workflow("release.yml", text)))
                self.assertTrue(any(f"{scope}: write" in p for p in g.check_workflow(
                    "release.yml", self.wf(f"permissions:\n  {scope}: write\n"))))
                for job_id in ("publish", "package-attest"):
                    holder = text.replace("  a:\n", f"  {job_id}:\n")
                    self.assertFalse(any(f"{scope}: write" in p for p in g.check_workflow("release.yml", holder)))
                # A job of that name in another workflow holds nothing.
                other = text.replace("  a:\n", "  package-attest:\n")
                if scope == "attestations":
                    self.assertTrue(any(f"{scope}: write" in p for p in g.check_workflow("x.yml", other)))
        # attestations anywhere else; id-token only within release.yml.
        att = "    permissions:\n      attestations: write\n"
        self.assertTrue(any("attestations: write" in p for p in g.check_workflow("x.yml", self.wf(job=att))))
        oidc = "    permissions:\n      id-token: write\n"
        self.assertFalse(any("id-token" in p for p in g.check_workflow("x.yml", self.wf(job=oidc))))
        self.assertTrue(any("attestations: write" in p for p in g.check_workflow(
            "x.yml", self.wf(job="    permissions: write-all\n"))))
        self.assertIn("      attestations: write\n", real("release.yml"))

    def test_secrets_read_all_at_once_or_by_a_computed_name(self):
        for expr in ["${{ toJSON(secrets) }}", "${{ tojson( secrets ) }}", "${{ secrets[format('A{0}', 'B')] }}",
                     "${{ secrets['X'] }}"]:
            with self.subTest(expr=expr):
                text = self.wf(job=f"    env:\n      ALL: \"{expr}\"\n")
                self.assertTrue(any("computed name" in p for p in g.check_workflow("x.yml", text)))
        self.assertEqual(g.check_workflow("x.yml", self.wf(job="    env:\n      T: ${{ secrets.X }}\n")), [])

    def test_only_the_deploy_workflow_names_the_cloudflare_secrets(self):
        text = self.wf(job="    env:\n      T: ${{ secrets.CLOUDFLARE_API_TOKEN }}\n")
        self.assertTrue(any("Cloudflare" in p for p in g.check_workflow("x.yml", text)))


class Release(unittest.TestCase):
    def problems(self, text):
        return g.check_workflow("release.yml", text)

    def test_the_real_file_passes(self):
        self.assertEqual(self.problems(real("release.yml")), [])

    def test_publish_runs_in_its_environment(self):
        text = real("release.yml")
        env = f"    environment: {g.PUBLISH_ENV}\n    permissions:\n      contents: read\n      packages: write\n"
        self.assertTrue(self.problems(swap(text, env, env.replace(g.PUBLISH_ENV, "release"))))
        self.assertTrue(self.problems(swap(text, env, env.replace(f"    environment: {g.PUBLISH_ENV}\n", ""))))

    def test_publish_runs_for_tags_and_main_only(self):
        text = real("release.yml")
        tag = "      ((startsWith(github.ref, 'refs/tags/v') && needs.package-release.result == 'success') ||\n"
        main = "       (github.ref == 'refs/heads/main' && needs.package-release.result == 'skipped'))\n"
        cond = tag + main
        for new in ["      true\n", "      (startsWith(github.ref, 'refs/tags/') || true)\n",
                    # As it was: a tag's images without its draft release.
                    "      (startsWith(github.ref, 'refs/tags/v') || github.ref == 'refs/heads/main')\n",
                    tag.replace("== 'success'", "!= 'failure'") + main,
                    tag.replace("== 'success'", "!= 'skipped'") + main,
                    tag + main.replace("github.ref == 'refs/heads/main'", "startsWith(github.ref, 'refs/heads/')"),
                    # Without the ref a tag whose draft was skipped would pass.
                    tag + main.replace("github.ref == 'refs/heads/main' && ", "")]:
            with self.subTest(new=new):
                self.assertTrue(any("needs if" in p for p in self.problems(swap(text, cond, new))))
        whole = text[text.index("  publish:\n"):]
        old_if = whole[whole.index("    if: >-\n"):whole.index("    runs-on:")]
        self.assertTrue(self.problems(swap(text, old_if, "    if: true\n")))
        # Reflowing the same condition is fine.
        self.assertEqual(self.problems(swap(text, cond, cond.replace(" &&", "\n        &&"))), [])

    def test_publish_tags_only_the_checked_and_attested_digest(self):
        text = real("release.yml")
        whole = text[text.index("  publish:\n"):text.index("  package-gate:\n")]
        def steps(name):
            i = whole.index(f"      - name: {name}\n")
            ends = [k for k in (whole.find(m, i + 1) for m in ("\n      - ", "\n      # ", "\n\n  # ")) if k != -1]
            return whole[i:min(ends, default=len(whole) - 1) + 1]
        tag, check, attest = steps("Tag the checked digest"), steps("Check the pushed amd64 image"), \
            steps("Attest the pushed digest")
        both = steps("Pushed image has both platforms")
        lines = steps("Which moving tags this version takes")
        for moved in (tag, check, attest, both, lines):
            with self.subTest(step=moved.splitlines()[0]):
                # The same step moved to just after the build: out of order.
                self.assertIn(moved, text)
                cut = text.replace(moved, "", 1)
                anchor = "      # Pushed by digest with no tag"
                self.assertTrue(any("in that order" in p for p in self.problems(
                    cut.replace(anchor, moved + anchor, 1))))
                self.assertTrue(any("in that order" in p for p in self.problems(cut)))
        outputs = "          outputs: type=image,name=${{ env.IMAGE }},push-by-digest=true,name-canonical=true,push=true\n"
        self.assertIn(outputs, text)
        for new in ["          push: true\n          tags: ${{ steps.meta.outputs.tags }}\n",
                    outputs + "          tags: ${{ steps.meta.outputs.tags }}\n",
                    outputs.replace("push-by-digest=true,", "")]:
            with self.subTest(new=new):
                self.assertTrue(any("by digest" in p for p in self.problems(swap(text, outputs, new))))
        # A step of the sequence that can be skipped, or a digest from anywhere else.
        self.assertTrue(any("continue-on-error" in p for p in self.problems(swap(
            text, "      - name: Attest the pushed digest\n",
            "      - name: Attest the pushed digest\n        continue-on-error: true\n"))))
        self.assertTrue(any("take the digest" in p for p in self.problems(swap(
            text, "          subject-digest: ${{ steps.build.outputs.digest }}\n",
            "          subject-digest: ${{ steps.other.outputs.digest }}\n"))))
        self.assertTrue(any("take the digest" in p for p in self.problems(swap(
            text, "          DIGEST: ${{ steps.build.outputs.digest }}\n          TAGS:",
            "          DIGEST: ${{ steps.other.outputs.digest }}\n          TAGS:"))))
        # The tags come from the `tags` step, and the check takes the platform check's amd64 digest.
        self.assertTrue(any("needs env TAGS" in p for p in self.problems(swap(
            text, "          TAGS: ${{ steps.tags.outputs.tags }}\n", "          TAGS: ${{ steps.meta.outputs.tags }}\n"))))
        self.assertTrue(any("needs env AMD64" in p for p in self.problems(swap(
            text, "          AMD64: ${{ steps.platforms.outputs.amd64 }}\n", "          AMD64: ${{ inputs.x }}\n"))))
        # The moving tags decided at the start of the job, ahead of the build: out of order.
        tags_meta = whole[whole.index("      - name: Tags\n"):whole.index("      # The tags from `Tags`")]
        moved = lines + tags_meta
        self.assertIn(moved, text)
        cut = text.replace(moved, "", 1)
        anchor = "      # Pushed by digest with no tag"
        self.assertTrue(any("in that order" in p for p in self.problems(cut.replace(anchor, moved + anchor, 1))))

    def test_publish_builds_without_a_cache(self):
        text = real("release.yml")
        self.assertTrue(self.problems(swap(text, "          no-cache: true\n", "")))
        self.assertTrue(self.problems(swap(text, "          no-cache: true\n",
                                           "          no-cache: true\n          cache-from: type=gha,scope=amd64\n")))

    def test_shared_caches_only_on_pull_requests(self):
        text = real("release.yml")
        self.assertTrue(self.problems(swap(text, f"        if: {g.PR_ONLY}\n        with:\n          key: package-windows",
                                           "        if: ${{ !startsWith(github.ref, 'refs/tags/') }}\n        with:\n          key: package-windows")))
        old = "          cache-from: ${{ github.event_name == 'pull_request' && 'type=gha,scope=amd64' || '' }}\n"
        self.assertTrue(self.problems(swap(text, old, "          cache-from: type=gha,scope=amd64\n")))

    def test_shared_caches_only_on_pull_requests_everywhere(self):
        text = real("release.yml")
        # rust-cache in package-linux too.
        self.assertTrue(self.problems(swap(text, f"        if: {g.PR_ONLY}\n        with:\n          key: package-${{{{ matrix.target }}}}",
                                           "        with:\n          key: package-${{ matrix.target }}")))
        # cache-to, and a value that's set on both sides of the expression.
        old = "          cache-to: ${{ github.event_name == 'pull_request' && 'type=gha,scope=amd64,mode=max' || '' }}\n"
        self.assertTrue(self.problems(swap(text, old, "          cache-to: type=gha,scope=amd64,mode=max\n")))
        old = "${{ github.event_name == 'pull_request' && 'type=gha,scope=amd64' || '' }}"
        self.assertTrue(self.problems(swap(
            text, old, "${{ github.event_name == 'pull_request' && 'type=gha,scope=amd64' || 'type=gha,scope=amd64' }}")))
        # The web build's npm cache, and setup-node's package-manager cache.
        self.assertTrue(self.problems(swap(text, "          cache: ${{ github.event_name == 'pull_request' && 'npm' || '' }}\n",
                                           "          cache: npm\n")))
        pm = "          package-manager-cache: ${{ github.event_name == 'pull_request' }}\n"
        for new in ["", "          package-manager-cache: true\n"]:
            with self.subTest(package_manager_cache=new):
                self.assertTrue(self.problems(swap(text, pm, new)))

    def test_a_job_after_package_gate_needs_its_success(self):
        text = real("release.yml")
        old = "    name: packages (Rust SBOM)\n    needs: package-gate\n    if: needs.package-gate.outputs.run == 'true'\n"
        for fn in ["always() && ", "!cancelled() && ", "failure() || "]:
            with self.subTest(fn=fn):
                self.assertTrue(any("status function" in p for p in self.problems(
                    swap(text, old, old.replace("    if: needs.package-gate.outputs.run == 'true'",
                                                f"    if: \"{fn}needs.package-gate.outputs.run == 'true'\"")))))
        # publish keeps !cancelled() because it names the success of gated jobs it needs.
        old = ("      needs.smoke.result == 'success' && needs.build-arm64.result == 'success' &&\n"
               "      needs.package-gate.result == 'success' &&\n"
               "      github.event_name != 'pull_request' &&\n"
               "      ((startsWith(github.ref, 'refs/tags/v') && needs.package-release.result == 'success') ||\n")
        self.assertTrue(any("status function" in p for p in self.problems(swap(text, old, ""))))

    def test_the_tag_check_comes_first_with_full_history(self):
        text = real("release.yml")
        gate = text[text.index("  package-gate:\n"):]
        self.assertTrue(self.problems(swap(text, gate, gate.replace(
            "          fetch-depth: 0\n          persist-credentials: false\n",
            "          persist-credentials: false\n", 1))))
        # Moved after the Gate step: no longer first.
        step = gate[gate.index("      # A tag publishes only"):gate.index("      - name: Gate\n")]
        gate_step = gate[gate.index("      - name: Gate\n"):gate.index("      - name: Version\n")]
        moved = gate.replace(step + gate_step, gate_step + step, 1)
        self.assertNotEqual(moved, gate)
        self.assertTrue(any("first step" in p for p in self.problems(swap(text, gate, moved))))

    def test_tool_installs_rebuild_outside_pull_requests(self):
        text = real("release.yml")
        for tool in ("cargo-zigbuild@0.24.0", "cargo-cyclonedx@0.5.10"):
            with self.subTest(tool=tool):
                self.assertTrue(self.problems(swap(text, f"cargo install --locked --force {tool}",
                                                   f"cargo install --locked {tool}")))
        self.assertTrue(self.problems(swap(text, "if ($env:EVENT -eq 'pull_request' -and ", "if (")))
        # The guard's sense matters, not only that it names pull_request.
        for tool in ("zigbuild", "cyclonedx"):
            line = f'[ "$EVENT" = pull_request ] && cargo {tool} --version'
            with self.subTest(tool=tool):
                self.assertTrue(self.problems(swap(text, line, line.replace(" = ", " != ", 1))))
        self.assertTrue(self.problems(swap(text, "$env:EVENT -eq 'pull_request' -and ", "$env:EVENT -ne 'pull_request' -and ")))

    def test_the_tag_check_stays_in_package_gate(self):
        text = real("release.yml")
        self.assertTrue(self.problems(swap(text, "git merge-base --is-ancestor HEAD", "true ||")))
        self.assertTrue(self.problems(swap(text, "  smoke:\n    name: smoke (linux/amd64)\n    needs: package-gate\n",
                                           "  smoke:\n    name: smoke (linux/amd64)\n")))


class PackageAttest(unittest.TestCase):
    """release.yml's package-attest: the packages' build provenance
    (X-aud-release-provenance)."""

    def problems(self, text):
        return g.check_workflow("release.yml", text)

    def job(self, text):
        return text[text.index("  package-attest:\n"):text.index("  # Tags only: attach everything")]

    def edit(self, old, new):
        text = real("release.yml")
        job = self.job(text)
        return swap(text, job, swap(job, old, new))

    def test_the_real_job_passes_and_the_draft_needs_it(self):
        text = real("release.yml")
        self.assertEqual(self.problems(text), [])
        needs = ("    needs: [package-gate, smoke, build-arm64, package-linux, package-windows, package-sbom, "
                 "package-attest]\n")
        self.assertTrue(any("package-release needs package-attest" in p for p in self.problems(
            swap(text, needs, needs.replace(", package-attest", "")))))
        self.assertTrue(any("needs the package-attest job" in p for p in self.problems(
            swap(text, self.job(text), ""))))

    def test_exactly_its_three_permissions(self):
        perms = "    permissions:\n      contents: read\n      id-token: write\n      attestations: write\n"
        for new in ["    permissions:\n      contents: write\n      id-token: write\n      attestations: write\n",
                    perms + "      packages: read\n",
                    "    permissions:\n      id-token: write\n      attestations: write\n",
                    "    permissions: write-all\n", ""]:
            with self.subTest(new=new):
                self.assertTrue(any("permissions must be exactly" in p for p in self.problems(self.edit(perms, new))))
        # Case and order don't matter.
        self.assertEqual(self.problems(self.edit(perms, "    permissions:\n      Attestations: Write\n"
                                                        "      contents: read\n      ID-Token: write\n")), [])

    def test_tags_and_main_only(self):
        cond = "      (github.ref == 'refs/heads/main' || startsWith(github.ref, 'refs/tags/v'))\n"
        for new in ["      true\n", "      (github.ref == 'refs/heads/main' || startsWith(github.ref, 'refs/heads/'))\n"]:
            with self.subTest(new=new):
                self.assertTrue(any("needs if" in p for p in self.problems(self.edit(cond, new))))
        # The events by name: a test that only leaves out pull requests lets
        # pull_request_target and workflow_run in.
        events = ("      (github.event_name == 'push' || github.event_name == 'schedule' || "
                  "github.event_name == 'workflow_dispatch') &&\n")
        for new in ["      github.event_name != 'pull_request' &&\n",
                    events.replace("'schedule'", "'workflow_run'")]:
            with self.subTest(new=new):
                self.assertTrue(any("needs if" in p for p in self.problems(self.edit(events, new))))

    def test_release_runs_only_on_its_own_events(self):
        text = real("release.yml")
        anchor = "  workflow_dispatch:\n  pull_request:\n"
        for extra in ["  pull_request_target:\n", "  workflow_run:\n    workflows: [CI]\n", "  release:\n"]:
            with self.subTest(extra=extra):
                self.assertTrue(any("triggers must be exactly" in p for p in self.problems(
                    swap(text, anchor, extra + anchor))))
        self.assertTrue(any("triggers must be exactly" in p for p in self.problems(
            swap(text, anchor, "  pull_request:\n"))))
        tags = '  push:\n    tags: ["v*.*.*"]\n'
        for new in ['  push:\n    tags: ["v*.*.*"]\n    branches: [main]\n', '  push:\n    tags: ["*"]\n', "  push:\n"]:
            with self.subTest(new=new):
                self.assertTrue(any("push must be exactly" in p for p in self.problems(swap(text, tags, new))))

    def test_no_workflow_env_or_defaults_reach_it(self):
        text = real("release.yml")
        env = "env:\n  IMAGE: ghcr.io/dvortsis/lodestar-v2\n"
        for new in [env + "  BASH_ENV: ./x.sh\n", env + "  INPUT_PUSH-TO-REGISTRY: 'true'\n", "",
                    "env:\n  IMAGE: ghcr.io/someone/else\n"]:
            with self.subTest(new=new):
                self.assertTrue(any("workflow env must be exactly" in p for p in self.problems(swap(text, env, new))))
        self.assertTrue(any("no workflow defaults" in p for p in self.problems(
            swap(text, env, env + "defaults:\n  run:\n    shell: bash --rcfile ./x {0}\n"))))

    def test_it_cannot_pass_without_attesting(self):
        timeout = "    timeout-minutes: 15\n"
        for extra in ["    continue-on-error: true\n", "    continue-on-error: ${{ true }}\n",
                      "    strategy:\n      fail-fast: false\n      matrix:\n        x: [1]\n",
                      "    outputs:\n      x: y\n", "    environment: release\n"]:
            with self.subTest(extra=extra):
                self.assertTrue(any("holds only" in p for p in self.problems(self.edit(timeout, timeout + extra))))
        for new in ["    timeout-minutes: 0\n", "    timeout-minutes: ${{ 1 }}\n", "    timeout-minutes: 360\n", ""]:
            with self.subTest(new=new):
                self.assertTrue(any("timeout-minutes must be" in p for p in self.problems(self.edit(timeout, new))))
        self.assertTrue(any("runs-on must be ubuntu-latest" in p for p in self.problems(self.edit(
            "    runs-on: ubuntu-latest\n    timeout-minutes: 15\n    permissions:\n      contents: read\n      id-token",
            "    runs-on: ubuntu-24.04\n    timeout-minutes: 15\n    permissions:\n      contents: read\n      id-token"))))

    def test_the_draft_runs_only_once_the_attestation_succeeded(self):
        text = real("release.yml")
        sbom = "      needs.package-sbom.result == 'success'"
        cond = sbom + " &&\n      needs.package-attest.result == 'success'\n"
        for new in [sbom + "\n",
                    sbom + " &&\n      needs.package-attest.result != 'failure'\n",
                    sbom + " &&\n      needs.package-attest.result == 'success' || !cancelled()\n"]:
            with self.subTest(new=new):
                self.assertTrue(any("package-release needs if" in p for p in self.problems(swap(text, cond, new))))
        head = "    if: >-\n      !cancelled() &&\n      github.event_name != 'pull_request' &&\n      startsWith("
        self.assertTrue(any("package-release needs if" in p for p in self.problems(
            swap(text, head, head.replace("!cancelled()", "always()")))))

    def test_no_step_env_or_other_actions_commit(self):
        dl = "          pattern: package-{linux-*,windows,sbom-*}\n          path: dist\n"
        att = "          subject-checksums: ${{ runner.temp }}/subjects.sha256\n"
        for old, extra in [(dl, "        env:\n          INPUT_PATH: /\n"),
                           (att, "        env:\n          INPUT_PUSH-TO-REGISTRY: 'true'\n"),
                           (att, "        env:\n          INPUT_SUBJECT-PATH: dist/*\n"),
                           (att, "        timeout-minutes: 1\n"), (att, "        id: x\n")]:
            with self.subTest(old=old, extra=extra):
                self.assertTrue(any("hold only name, uses and with" in p for p in self.problems(
                    self.edit(old, old + extra))))
        dl_uses = "actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333"
        at_uses = "actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8"
        self.assertTrue(any("the download must use" in p for p in self.problems(
            self.edit(dl_uses, "actions/download-artifact@" + "b" * 40))))
        self.assertTrue(any("same commit as publish" in p for p in self.problems(
            self.edit(at_uses, "actions/attest-build-provenance@" + "c" * 40))))

    def test_each_artifact_in_its_own_folder(self):
        dl = "          pattern: package-{linux-*,windows,sbom-*}\n          path: dist\n"
        self.assertTrue(any("each artifact in its own folder" in p for p in self.problems(
            self.edit(dl, dl.replace("          path:", "          merge-multiple: true\n          path:")))))
        text = real("release.yml")
        draft = text[text.index("  package-release:\n"):text.index("  # ======", text.index("  package-release:\n"))]
        art = "          pattern: package-{linux-*,windows,sbom-*}\n          path: artifacts\n"
        merged = "          pattern: package-{linux-*,windows,sbom-*}\n          merge-multiple: true\n          path: dist\n"
        found = self.problems(swap(text, draft, swap(draft, art, merged)))
        self.assertTrue(any("package-release: the download must use" in p for p in found), found)
        self.assertTrue(any("merges artifacts" in p for p in found), found)
        # The merge into one folder is pinned whole: it refuses two files of one name.
        check = '            if [ ! -f "$f" ] || [ -e "dist/$b" ]; then\n'
        for new in ['            if [ ! -f "$f" ]; then\n', '            if false; then\n']:
            with self.subTest(new=new):
                self.assertTrue(any("DRAFT_MERGE_RUN exactly" in p for p in self.problems(
                    swap(text, draft, swap(draft, check, new)))))
        # The update manifest's download may merge only the build jobs' packages.
        manifest = "          pattern: package-{linux-*,windows}\n          merge-multiple: true\n"
        self.assertTrue(any("merges artifacts" in p for p in self.problems(
            swap(text, manifest, manifest.replace("windows}", "windows,sbom-*}")))))

    def test_only_the_attesting_and_draft_jobs_take_the_sboms(self):
        text = real("release.yml")
        manifest = "          pattern: package-{linux-*,windows}\n          merge-multiple: true\n          path: built\n"
        extra = ("      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2\n"
                 "        with:\n          name: package-sbom-rust\n          path: built\n\n")
        self.assertIn(manifest, text)
        self.assertTrue(any("only package-attest and package-release download the SBOM" in p for p in self.problems(
            swap(text, manifest, manifest + "\n" + extra))))

    def test_the_update_manifest_waits_for_the_attestation(self):
        text = real("release.yml")
        cond = "      needs.package-attest.result == 'success' &&\n"
        needs = "    needs: [package-gate, publish, package-linux, package-windows, package-attest, package-release]\n"
        for old, new in [(cond, ""), (needs, needs.replace(" package-attest,", ""))]:
            with self.subTest(old=old):
                self.assertTrue(any("update-manifest needs package-attest" in p for p in self.problems(
                    swap(text, old, new))))

    def test_the_publishing_steps_are_pinned(self):
        text = real("release.yml")
        job = text[text.index("  update-manifest:\n"):]
        final = "        if: startsWith(github.ref, 'refs/tags/v') && !contains(github.ref_name, '-')\n"
        needs = "    needs: [package-gate, publish, package-linux, package-windows, package-attest, package-release]\n"
        exactly = "must be runner_guard.PUBLISH_STEPS exactly"
        first = "must be runner_guard.MANIFEST_CHECKOUT and MANIFEST_DOWNLOAD exactly"
        for old, new, why in [
                (needs, needs.replace(" publish,", ""), "it publishes the release"),
                (needs, needs.replace(", package-release]", "]"), "it publishes the release"),
                (" && needs.publish.result == 'success'", "", "with if:"),
                ("    environment: ${{ startsWith(github.ref, 'refs/tags/v') && 'release' || 'nightly' }}\n",
                 "    environment: nightly\n", "needs environment"),
                ("    permissions:\n      contents: write\n",
                 "    permissions:\n      contents: write\n      actions: read\n", "contents: write only"),
                ("    timeout-minutes: 20\n", "    timeout-minutes: 20\n    env:\n      BASH_ENV: x\n", "no job env"),
                ("      - name: Check the draft release and publish it\n" + final,
                 "      - name: Check the draft release and publish it\n", exactly),
                ("          HAS_RELEASE_KEY: ${{ secrets.RELEASE_SIGNING_KEY != '' }}\n",
                 "          HAS_RELEASE_KEY: ${{ secrets.RELEASE_SIGNING_KEY }}\n", exactly),
                ("--files artifacts", "--files built", exactly),
                ("packaging/keys/lodestar-release.pub -- ", "/tmp/other.pub -- ", exactly),
                ("          pattern: package-{linux-*,windows,sbom-*}\n", "          pattern: package-*\n", exactly),
                ("      - name: Sign and publish the manifest\n",
                 "      - name: Sign and publish the manifest\n        if: startsWith(github.ref, 'refs/tags/v')\n",
                 "the nightly runs it"),
                ("          persist-credentials: false\n", "          persist-credentials: false\n          ref: main\n", first),
                ("          persist-credentials: false\n", "", first),
                ("            docs/releases\n", "            docs\n", first),
                ("          path: built\n", "          path: artifacts\n", first),
                ("      - name: Sign and publish the manifest\n",
                 "      - run: 'true'\n      - name: Sign and publish the manifest\n", "has five steps, not 6"),
                ("          rm -f \"$work/signing.key\"\n", "", "set MANIFEST_RUN_SHA256"),
                ("          MSI_VERSION: ${{ needs.package-gate.outputs.msi_version }}\n", "",
                 "must be runner_guard.MANIFEST_STEP exactly")]:
            with self.subTest(old=old, new=new):
                found = self.problems(swap(text, job, swap(job, old, new)))
                self.assertTrue(any(why in p for p in found), found)

    def test_nothing_else_publishes_a_release(self):
        text = real("release.yml")
        call = ("python3 -I .github/scripts/publish_release.py publish --dir docs/releases --files artifacts "
                "--pub packaging/keys/lodestar-release.pub -- v1.2.3")
        only = "only release.yml job update-manifest publishes a release"
        printing = "python3 -I .github/scripts/publish_release.py text --dir docs/releases -- "
        self.assertEqual(text.count(printing), 2)
        for old in ('        run: ' + printing + '"$GITHUB_REF_NAME"\n',):
            self.assertTrue(any(only in p for p in self.problems(swap(text, old, f"        run: {call}\n"))))
        build = "      - name: Build the web UI\n"
        for run in (call, printing + "v1.2.3", "cp .github/scripts/publish_release.py /tmp/x.py"):
            with self.subTest(run=run):
                self.assertTrue(any(only in p for p in self.problems(
                    swap(text, build, f"      - name: Extra\n        run: {run}\n" + build))))
        other = f"on: push\npermissions: {{}}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {call}\n"
        self.assertTrue(any(only in p for p in g.check_workflow("other.yml", other)))

    def test_the_nightly_runs_the_manifest_steps_it_ran_before(self):
        import yaml
        steps = yaml.safe_load(real("release.yml"))["jobs"]["update-manifest"]["steps"]
        self.assertEqual([s.get("name", s.get("uses", "").split("@")[0]) for s in steps if "if" not in s],
                         ["actions/checkout", "actions/download-artifact", "Sign and publish the manifest"])
        self.assertEqual({s["if"] for s in steps if "if" in s}, {g.FINAL_TAG})

    def test_the_update_manifest_if_is_pinned_whole(self):
        import yaml
        text = real("release.yml")
        cond = text[text.index("  update-manifest:\n"):]
        cond = cond[cond.index("    if: >-\n"):cond.index("    runs-on: ")]

        def edit(*pairs):
            new = cond
            for old, repl in pairs:
                new = swap(new, old, repl)
            return swap(text, cond, new)

        self.assertEqual(g.MANIFEST_IF, " ".join(yaml.safe_load(text)["jobs"]["update-manifest"]["if"].split()))
        attest = "      needs.package-attest.result == 'success' &&\n"
        tail = "       (github.ref == 'refs/heads/main' && needs.package-release.result == 'skipped'))\n"
        # X-sbom-version: the attestation's success, still written as before,
        # nested in an `(false || ...) || true` group that is always true.
        nested = edit(("      needs.package-gate.outputs.run == 'true' &&\n",
                       "      ((false || needs.package-gate.outputs.run == 'true' &&\n"),
                      (tail, tail.rstrip("\n") + ") || true)\n"))
        self.assertIn(attest, nested)
        for label, bad in [("nested", nested),
                           ("or-true", edit((tail, tail.rstrip("\n") + " ||\n      true\n"))),
                           ("always", edit(("      !cancelled() &&\n", "      always() &&\n"))),
                           ("pull requests", edit(("      github.event_name != 'pull_request' &&\n", "")))]:
            with self.subTest(label):
                self.assertTrue(any("update-manifest needs package-attest to succeed, with if:" in p
                                    for p in self.problems(bad)))
        # Folding the same condition onto other lines changes nothing.
        self.assertEqual(self.problems(edit((attest, "      needs.package-attest.result ==\n        'success' &&\n"))),
                         [])

    def test_the_sbom_jobs_upload_only_sboms(self):
        text = real("release.yml")
        for old, new in [("          path: dist/*.cdx.json*\n", "          path: dist/*\n"),
                         ("          path: sbom/*.cdx.json*\n", "          path: sbom/*\n"),
                         ("          path: dist/*.cdx.json*\n", "          path: |\n            dist/*.cdx.json*\n"
                                                                "            dist/*.msi\n")]:
            with self.subTest(new=new):
                self.assertTrue(any("path: " in p and "only" in p for p in self.problems(swap(text, old, new))))

    def test_it_attests_after_every_package_job(self):
        needs = "    needs: [package-gate, package-web, package-sbom, package-linux, package-windows]\n"
        for gone in ("package-web, ", "package-sbom, ", "package-linux, ", ", package-windows"):
            with self.subTest(gone=gone):
                self.assertTrue(any("attests every package" in p for p in self.problems(
                    self.edit(needs, needs.replace(gone, "")))))

    def test_it_runs_no_repository_code(self):
        anchor = "      - uses: actions/download-artifact@"
        for step in ["      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1\n",
                     "      - uses: actions/github-script@" + "a" * 40 + "\n",
                     "      - uses: ./.github/actions/x\n"]:
            with self.subTest(step=step):
                found = self.problems(self.edit(anchor, step + anchor))
                self.assertTrue(any("may run here" in p for p in found), found)
                self.assertTrue(any("exactly three steps" in p for p in found), found)
        timeout = "    timeout-minutes: 15\n"
        for extra in ["    container: node:22\n", "    services:\n      x:\n        image: y\n"]:
            with self.subTest(extra=extra):
                self.assertTrue(any("runs only its own steps" in p for p in self.problems(
                    self.edit(timeout, timeout + extra))))
        for extra in ["    env:\n      X: y\n", "    defaults:\n      run:\n        shell: sh\n"]:
            with self.subTest(extra=extra):
                self.assertTrue(any("job env or defaults" in p for p in self.problems(
                    self.edit(timeout, timeout + extra))))
        msi = "          MSI_VERSION: ${{ needs.package-gate.outputs.msi_version }}\n"
        self.assertTrue(any("no secret" in p for p in self.problems(self.edit(
            msi, msi + "          T: ${{ secrets.X }}\n"))))
        # A second shell step (one that runs a downloaded binary, say) is refused.
        name = "      - name: Attest the packages and SBOMs\n"
        run = "      - run: ./lodestar-$VERSION-x86_64-linux-musl --version\n        working-directory: dist\n"
        self.assertTrue(any("exactly three steps" in p for p in self.problems(self.edit(name, run + name))))

    def test_the_subject_list_step_is_pinned_whole(self):
        text = real("release.yml")
        self.assertIn("".join("          " + ln + "\n" if ln else "\n" for ln in g.ATTEST_RUN.splitlines()), text)
        last = '          cat "$RUNNER_TEMP/subjects.sha256"\n'
        for new in [last + "          ./lodestar-$VERSION-x86_64-linux-musl --version\n",
                    '          sha256sum -- * >"$RUNNER_TEMP/subjects.sha256"\n' + last,
                    ""]:
            with self.subTest(new=new):
                self.assertTrue(any("ATTEST_RUN exactly" in p for p in self.problems(self.edit(last, new))))
        for old, new in [("        working-directory: dist\n", ""),
                         ("        working-directory: dist\n", "        working-directory: dist\n        shell: sh\n"),
                         ("          VERSION: ${{ needs.package-gate.outputs.version }}\n",
                          "          VERSION: ${{ github.ref_name }}\n")]:
            with self.subTest(old=old, new=new):
                self.assertTrue(any("ATTEST_RUN exactly" in p for p in self.problems(self.edit(old, new))))
        self.assertTrue(any("download needs" in p for p in self.problems(self.edit(
            "          pattern: package-{linux-*,windows,sbom-*}\n", "          pattern: '*'\n"))))

    def test_one_attestation_of_the_checked_list_that_always_runs(self):
        attest = "          subject-checksums: ${{ runner.temp }}/subjects.sha256\n"
        for new in ["          subject-path: dist/*\n", attest + "          push-to-registry: true\n",
                    "          subject-checksums: dist/lodestar-1.2.3.sha256\n"]:
            with self.subTest(new=new):
                self.assertTrue(any("the checked subject list" in p for p in self.problems(self.edit(attest, new))))
        name = "      - name: Attest the packages and SBOMs\n"
        for extra in ["        continue-on-error: true\n", "        if: false\n"]:
            with self.subTest(extra=extra):
                self.assertTrue(any("always runs" in p for p in self.problems(self.edit(name, name + extra))))
        text = real("release.yml")
        job = self.job(text)
        step = job[job.index(name):]
        for new_job in (job.replace(step, ""), job + step.replace(name, "      - name: again\n")):
            with self.subTest(attestations=new_job.count("attest-build-provenance@")):
                self.assertTrue(any("exactly three steps" in p for p in self.problems(swap(text, job, new_job))))


class TagLine(unittest.TestCase):
    """A tag's jobs form one line: Windows package, draft release, images,
    release and update manifest (X-release-publish-needs)."""

    # What the draft release waits for.
    DRAFT_WAITS = ("package-gate", "smoke", "build-arm64", "package-linux", "package-windows", "package-sbom",
                   "package-attest")
    NOT_DONE = ("failure", "cancelled", "skipped")

    @classmethod
    def setUpClass(cls):
        import yaml
        cls.text = real("release.yml")
        cls.jobs = yaml.safe_load(cls.text)["jobs"]

    def problems(self, text):
        return g.check_workflow("release.yml", text)

    def runs(self, job, ref, event="push", cancelled=False, **results):
        """Whether GitHub would start `job`, from the file's own condition:
        every job it needs succeeded but for `results` (`_` for `-`). A
        result that the condition asks for without needing the job is empty,
        as on GitHub."""
        needs = {j: "success" for j in g.needs_of(self.jobs[job])}
        for name, result in results.items():
            self.assertIn(name.replace("_", "-"), needs)
            needs[name.replace("_", "-")] = result
        cond = " ".join(self.jobs[job]["if"].split())
        for old, new in (("!cancelled()", str(not cancelled)), ("&&", " and "), ("||", " or "),
                         ("github.event_name", repr(event)), ("github.ref", repr(ref)),
                         ("needs.package-gate.outputs.run", "'true'")):
            cond = cond.replace(old, new)
        cond = re.sub(r"needs\.([a-z0-9-]+)\.result", lambda m: repr(needs.get(m[1], "")), cond)
        cond = re.sub(r"startsWith\(('[^']*'), ('[^']*')\)", r"\1.startswith(\2)", cond)
        # Nothing but the words above may be left, or this isn't what GitHub sees.
        self.assertNotIn("\\", cond)
        left = re.sub(r"'[^']*'|\.startswith\(|\b(and|or|True|False)\b|==|!=|[() ]", "", cond)
        self.assertEqual(left, "", cond)
        return eval(cond, {"__builtins__": {}})  # noqa: S307 - the repo's own condition, checked just above

    def test_the_draft_runs_only_when_every_job_before_it_succeeded(self):
        for ref in ("refs/tags/v0.7.0", "refs/tags/v0.7.0-rc.1"):
            self.assertTrue(self.runs("package-release", ref))
            self.assertFalse(self.runs("package-release", ref, cancelled=True))
            for name in self.DRAFT_WAITS:
                for result in self.NOT_DONE:
                    with self.subTest(ref=ref, job=name, result=result):
                        self.assertFalse(self.runs("package-release", ref, **{name.replace("-", "_"): result}))
        self.assertFalse(self.runs("package-release", "refs/heads/main", "schedule"))
        self.assertFalse(self.runs("package-release", "refs/pull/1/merge", "pull_request"))

    def test_a_tags_images_run_only_when_its_draft_succeeded(self):
        # A pre-release takes the same line. That it moves neither :latest nor
        # :X.Y is test_update_manifest.py's test_a_pre_release_takes_neither.
        for ref in ("refs/tags/v0.7.0", "refs/tags/v0.7.0-rc.1"):
            self.assertTrue(self.runs("publish", ref))
            self.assertFalse(self.runs("publish", ref, cancelled=True))
            for name in ("package-release", "smoke", "build-arm64", "package-gate"):
                for result in self.NOT_DONE:
                    with self.subTest(ref=ref, job=name, result=result):
                        self.assertFalse(self.runs("publish", ref, **{name.replace("-", "_"): result}))

    def test_the_nightlys_images_run_without_a_draft(self):
        for event in ("schedule", "workflow_dispatch"):
            self.assertTrue(self.runs("publish", "refs/heads/main", event, package_release="skipped"))
            for name in ("smoke", "build_arm64", "package_gate"):
                for result in self.NOT_DONE:
                    with self.subTest(event=event, job=name, result=result):
                        self.assertFalse(self.runs("publish", "refs/heads/main", event, package_release="skipped",
                                                   **{name: result}))
        for ref, event in (("refs/pull/1/merge", "pull_request"), ("refs/heads/other", "workflow_dispatch")):
            for draft in ("success", "skipped"):
                self.assertFalse(self.runs("publish", ref, event, package_release=draft))

    def test_the_draft_names_and_needs_each_job(self):
        needs = "    needs: [package-gate, smoke, build-arm64, package-linux, package-windows, package-sbom, " \
                "package-attest]\n"
        for name in self.DRAFT_WAITS:
            with self.subTest(job=name):
                fewer = [j for j in self.DRAFT_WAITS if j != name]
                self.assertTrue(any("package-release needs" in p and name in p for p in self.problems(
                    swap(self.text, needs, f"    needs: [{', '.join(fewer)}]\n"))))
        start = self.text.index("  package-release:\n")
        draft = self.text[start:self.text.index("    runs-on:", start)]
        for name in self.DRAFT_WAITS:
            line = f"      needs.{name}.result == 'success'"
            for new in (line.replace("== 'success'", "!= 'failure'"), line.replace("== 'success'", "!= 'cancelled'"),
                        line.replace("== 'success'", "!= 'skipped'"), "      true"):
                with self.subTest(job=name, new=new):
                    self.assertTrue(any("package-release needs if" in p for p in self.problems(
                        swap(self.text, draft, swap(draft, line, new)))))

    def test_the_images_need_the_draft(self):
        needs = "    needs: [smoke, build-arm64, package-gate, package-release]\n"
        found = self.problems(swap(self.text, needs, needs.replace(", package-release", "")))
        self.assertTrue(any("job publish needs ['package-release']" in p for p in found), found)
        # Then the images and the draft would wait for the owner together.
        self.assertTrue(any("at the same time" in p for p in found), found)

    def test_the_package_and_draft_jobs_keep_their_environment(self):
        for job, env in ((g.WINDOWS_JOB, g.WINDOWS_ENV), (g.DRAFT_JOB, g.OWNER_ENV)):
            start = self.text.index(f"  {job}:\n")
            head = self.text[start:self.text.index("    steps:\n", start)]
            for new in ("", "    environment: nightly\n"):
                with self.subTest(job=job, new=new):
                    self.assertTrue(any(f"job {job} needs environment" in p for p in self.problems(
                        swap(self.text, head, swap(head, f"    environment: {env}\n", new)))))

    def test_the_draft_waits_for_every_other_job(self):
        def with_job(needs, cond="", text=self.text):
            return text.rstrip("\n") + (f"\n\n  new-test:\n    needs: {needs}\n{cond}    runs-on: ubuntu-latest\n"
                                        "    steps:\n      - run: 'true'\n")
        wanted = "doesn't wait for job new-test to succeed"
        new = with_job("package-gate")
        self.assertTrue(any(wanted in p for p in self.problems(new)))
        # Needed by the draft, but its success isn't in the condition: a failure wouldn't stop it.
        needs = "    needs: [package-gate, smoke, build-arm64, package-linux, "
        self.assertTrue(any(wanted in p for p in self.problems(swap(new, needs, needs + "new-test, "))))
        # Needed by a job whose own condition doesn't name it.
        arm = "    needs: [arm64-needed, package-gate]\n"
        self.assertTrue(any(wanted in p for p in self.problems(
            swap(new, arm, arm.replace("package-gate", "package-gate, new-test")))))
        # Needed by a job that runs only when everything before it succeeded.
        linux = "  package-linux:\n    name: tarball (${{ matrix.arch }})\n    needs: [package-gate, package-web]\n"
        self.assertFalse(any(wanted in p for p in self.problems(
            swap(new, linux, linux.replace("package-web", "package-web, new-test")))))

    def test_no_job_or_step_may_continue_on_error(self):
        for job in self.jobs:
            start = self.text.index(f"\n  {job}:\n")
            step = self.text.index("\n      - ", start) + 1
            line = self.text[step:self.text.index("\n", step) + 1]
            bad = self.text[:step] + "      - continue-on-error: true\n        " + line[8:] + self.text[step + len(line):]
            with self.subTest(job=job, line=line):
                self.assertTrue(any(f"job {job} can't have continue-on-error" in p for p in self.problems(bad)))
        # package-web is waited for only through the package jobs.
        self.assertNotIn("package-web", self.DRAFT_WAITS)
        for job in self.jobs:
            for value in ("true", "${{ true }}"):
                with self.subTest(job=job, value=value):
                    found = self.problems(swap(self.text, f"\n  {job}:\n",
                                               f"\n  {job}:\n    continue-on-error: {value}\n"))
                    self.assertTrue(any(f"job {job} can't have continue-on-error" in p for p in found), found)

    def test_a_job_id_that_yaml_reads_as_something_else_fails(self):
        # Both ids read as True, and the second hides the first.
        extra = ("\n  yes:\n    environment: release\n    runs-on: ubuntu-latest\n    steps: []\n"
                 "  on:\n    needs: package-gate\n    runs-on: ubuntu-latest\n    steps: []\n")
        found = self.problems(self.text.rstrip("\n") + "\n" + extra)
        self.assertTrue(any("a job's id reads as True" in p for p in found), found)

    def test_no_two_jobs_wait_for_the_owner_together(self):
        def jobs(**envs):
            return {name: {"environment": env, "needs": needs} for name, (env, needs) in envs.items()}
        tag = "${{ startsWith(github.ref, 'refs/tags/v') && 'release' || 'nightly' }}"
        for env in ("release", "Release", " release ", tag, {"name": "release"}, {"name": tag}, "${{ vars.ENV }}",
                    tag.replace("'release'", "'Release'"), "${{ format('rel{0}', 'ease') }}", "rel${{ 'ease' }}",
                    "${{ vars.ENV || 'nightly' }}", "${{ 'nightly' }}"):
            with self.subTest(env=env):
                self.assertTrue(g.approval_problems(jobs(a=(env, []), b=("release", []))))
                self.assertTrue(g.approval_problems(jobs(a=(env, "c"), b=("release", "c"), c=("", []))))
                self.assertEqual(g.approval_problems(jobs(a=(env, []), b=("release", "a"))), [])
                self.assertEqual(g.approval_problems(jobs(a=(env, []), c=("", ["a"]), b=("release", ["c"]))), [])
        self.assertEqual(g.approval_problems(jobs(a=("nightly", []), b=("release", []))), [])
        self.assertTrue(any("strategy" in p for p in g.approval_problems(
            {"a": {"environment": "release", "strategy": {"matrix": {"x": [1, 2]}}}})))
        self.assertTrue(any("calls another workflow" in p for p in g.approval_problems(
            {"a": {"uses": "./.github/workflows/x.yml"}})))
        # Jobs that need each other in a ring never start; the walk must end.
        self.assertEqual(g.approval_problems(jobs(a=("release", "b"), b=("release", "a"))), [])


class AttestSubjects(unittest.TestCase):
    """Runs package-attest's own subject-list step, and package-release's
    merge into one folder, against throwaway artifacts."""

    # A pre-release: the MSI's name has only MAJOR.MINOR.PATCH.
    ARTIFACTS = {
        "package-linux-x86_64": ["lodestar-1.2.3-rc.1-x86_64-linux-musl.tar.gz", "lodestar-1.2.3-rc.1-x86_64-linux-musl"],
        "package-linux-aarch64": ["lodestar-1.2.3-rc.1-aarch64-linux-musl.tar.gz",
                                  "lodestar-1.2.3-rc.1-aarch64-linux-musl"],
        "package-windows": ["lodestar-1.2.3-x86_64.msi", "lodestar-1.2.3-rc.1-x86_64-windows-portable.zip"],
        "package-sbom-rust": ["lodestar-1.2.3-rc.1-x86_64-linux-musl.cdx.json",
                              "lodestar-1.2.3-rc.1-aarch64-linux-musl.cdx.json",
                              "lodestar-1.2.3-rc.1-x86_64-windows.cdx.json"],
        "package-sbom-web": ["lodestar-1.2.3-rc.1-web-ui.cdx.json"],
    }
    KINDS = [f for files in ARTIFACTS.values() for f in files]

    def setUp(self):
        import shutil
        import yaml
        for tool in ("sha256sum", "find", "diff"):
            if not shutil.which(tool):
                self.skipTest(f"needs {tool}")
        jobs = yaml.safe_load(real("release.yml"))["jobs"]
        self.script = next(s["run"] for s in jobs["package-attest"]["steps"] if s.get("name") == "The files to attest")
        self.assertEqual(self.script.rstrip(), g.ATTEST_RUN.rstrip())
        self.merge = next(s["run"] for s in jobs["package-release"]["steps"]
                          if s.get("name") == "The release's files in one folder")
        self.assertEqual(self.merge.rstrip(), g.DRAFT_MERGE_RUN.rstrip())
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.tmp = Path(d.name)
        self.dist = self.tmp / "dist"
        self.dist.mkdir()

    def put(self, artifact, name, checksum=True, crlf=False):
        folder = self.dist / artifact
        folder.mkdir(exist_ok=True)
        (folder / name).write_text(name)
        if checksum:
            sp = subprocess.run(["sha256sum", "--", name], cwd=folder, check=True, capture_output=True, text=True)
            line = sp.stdout.replace("\n", "\r\n") if crlf else sp.stdout
            (folder / (name + ".sha256")).write_bytes(line.encode())

    def put_all(self, skip=None):
        for artifact, files in self.ARTIFACTS.items():
            for name in files:
                if name != skip:
                    # The Windows job writes its checksum files with CRLF.
                    self.put(artifact, name, crlf=artifact == "package-windows")

    def bash(self, script, cwd):
        env = {"RUNNER_TEMP": str(self.tmp), "PATH": "/usr/local/bin:/usr/bin:/bin", "HOME": str(self.tmp),
               "VERSION": "1.2.3-rc.1", "MSI_VERSION": "1.2.3"}
        return subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", script],
                              cwd=cwd, env=env, capture_output=True, text=True)

    def run_step(self):
        return self.bash(self.script, self.dist)

    def subjects(self):
        return sorted(line.split("  ", 1)[1] for line in (self.tmp / "subjects.sha256").read_text().splitlines())

    def test_every_package_and_sbom_is_a_subject(self):
        self.put_all()
        done = self.run_step()
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertEqual(self.subjects(), sorted(self.KINDS))

    def test_a_file_that_is_not_a_known_package_fails(self):
        for artifact, extra in [("package-windows", "lodestar-1.2.3-x86_64.wixpdb"),
                                ("package-windows", "lodestar-1.2.3-rc.1-x86_64.msi"),
                                ("package-linux-x86_64", "lodestar-1.2.3-x86_64-linux-musl.tar.gz"),
                                ("package-sbom-rust", ".hidden")]:
            with self.subTest(extra=extra):
                import shutil
                shutil.rmtree(self.dist)
                self.dist.mkdir()
                self.put_all()
                self.put(artifact, extra)
                self.assertNotEqual(self.run_step().returncode, 0)

    def test_one_artifact_cannot_hold_another_artifacts_file(self):
        # The SBOM job leaving a file named like a release binary, with its
        # own checksum: it would replace the real one if the artifacts were
        # merged. In its own folder it's a file the SBOM artifact can't hold.
        import shutil
        for artifact, name in [("package-sbom-rust", "lodestar-1.2.3-rc.1-x86_64-linux-musl"),
                               ("package-sbom-web", "lodestar-1.2.3-x86_64.msi"),
                               ("package-linux-x86_64", "lodestar-1.2.3-rc.1-aarch64-linux-musl")]:
            with self.subTest(artifact=artifact, name=name):
                shutil.rmtree(self.dist)
                self.dist.mkdir()
                self.put_all()
                self.put(artifact, name)
                self.assertNotEqual(self.run_step().returncode, 0)
        # The file in the wrong artifact and missing from its own.
        shutil.rmtree(self.dist)
        self.dist.mkdir()
        self.put_all(skip="lodestar-1.2.3-rc.1-x86_64-linux-musl")
        self.put("package-sbom-rust", "lodestar-1.2.3-rc.1-x86_64-linux-musl")
        self.assertNotEqual(self.run_step().returncode, 0)

    def test_an_extra_artifact_or_folder_fails(self):
        import shutil
        for artifact, name in [("package-linux-riscv64", "x"), ("package-sbom-rust/sub", "x"),
                               ("package-windows/lodestar-1.2.3-x86_64.msi.d", "x")]:
            with self.subTest(artifact=artifact):
                shutil.rmtree(self.dist)
                self.dist.mkdir()
                self.put_all()
                (self.dist / artifact).mkdir(parents=True)
                (self.dist / artifact / name).write_text("x")
                self.assertNotEqual(self.run_step().returncode, 0)
        # A name with a line break can't make the listing look right.
        shutil.rmtree(self.dist)
        self.dist.mkdir()
        self.put_all(skip="lodestar-1.2.3-rc.1-web-ui.cdx.json")
        web = self.dist / "package-sbom-web"
        web.mkdir()
        (web / "lodestar-1.2.3-rc.1-web-ui.cdx.json\nlodestar-1.2.3-rc.1-web-ui.cdx.json.sha256").write_text("x")
        self.assertNotEqual(self.run_step().returncode, 0)

    def test_each_missing_file_fails(self):
        import shutil
        for gone in self.KINDS + [k + ".sha256" for k in self.KINDS]:
            with self.subTest(gone=gone):
                shutil.rmtree(self.dist)
                self.dist.mkdir()
                self.put_all()
                next(self.dist.glob("*/" + gone)).unlink()
                self.assertNotEqual(self.run_step().returncode, 0)

    def test_a_wrong_checksum_fails(self):
        self.put_all()
        target = self.dist / "package-linux-x86_64" / self.KINDS[0]
        target.write_text("changed")
        self.assertNotEqual(self.run_step().returncode, 0)
        target.write_text(self.KINDS[0])
        # A checksum file that checks a different file of the same artifact.
        other = self.dist / "package-linux-x86_64" / (self.KINDS[1] + ".sha256")
        (self.dist / "package-linux-x86_64" / (self.KINDS[0] + ".sha256")).write_bytes(other.read_bytes())
        self.assertNotEqual(self.run_step().returncode, 0)

    def test_an_artifacts_file_name_never_reaches_a_workflow_command(self):
        # Issue a workflow command through a file's name: it's printed with
        # everything but letters, digits and ._/<>- dropped.
        for evil in ["::warning::x", "%0A::add-mask::y", "a\n::error::b"]:
            with self.subTest(evil=evil):
                import shutil
                shutil.rmtree(self.dist)
                self.dist.mkdir()
                self.put_all()
                (self.dist / "package-sbom-web" / evil.replace("/", "")).write_text("x")
                done = self.run_step()
                self.assertNotEqual(done.returncode, 0)
                lines = (done.stdout + done.stderr).splitlines()
                self.assertEqual([ln for ln in lines if "::" in ln],
                                 ["::error::The artifacts don't hold exactly the release's files; "
                                  "the differences follow"], lines)

    def test_the_draft_merges_into_one_folder_refusing_two_files_of_one_name(self):
        (self.tmp / "dist").rmdir()
        art = self.tmp / "artifacts"
        self.dist = art
        art.mkdir()
        self.put_all()
        done = self.bash(self.merge, self.tmp)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        merged = sorted(f.name for f in (self.tmp / "dist").iterdir())
        self.assertEqual(merged, sorted(self.KINDS + [k + ".sha256" for k in self.KINDS]))
        # The same name in two artifacts, or a folder in one, fails, and the name is printed filtered.
        import shutil
        for artifact, name in [("package-sbom-rust", "lodestar-1.2.3-rc.1-x86_64-linux-musl"),
                               ("package-sbom-web", "lodestar-1.2.3-x86_64.msi.sha256")]:
            with self.subTest(name=name):
                shutil.rmtree(art)
                shutil.rmtree(self.tmp / "dist")
                art.mkdir()
                self.put_all()
                (art / artifact / name).write_text("x")
                done = self.bash(self.merge, self.tmp)
                self.assertNotEqual(done.returncode, 0)
                self.assertIn("another artifact holds too", done.stdout)
                self.assertIn("\n" + name + "\n", done.stdout)
        shutil.rmtree(art)
        shutil.rmtree(self.tmp / "dist")
        art.mkdir()
        self.put_all()
        (art / "package-windows" / "::warning::sub").mkdir()
        done = self.bash(self.merge, self.tmp)
        self.assertNotEqual(done.returncode, 0)
        self.assertEqual([ln for ln in done.stdout.splitlines() if "::" in ln][1:], [], done.stdout)


class SbomVersion(unittest.TestCase):
    """Runs release.yml's own SBOM version step, with sbom_version.py, on
    sample SBOMs shaped like cargo-cyclonedx's and `npm sbom`'s
    (X-sbom-version)."""

    STEP = "The SBOMs name the release version"
    ROOT_REF = "path+file:///src/crates/lodestar#0.5.0"
    # cargo-cyclonedx 0.5.10: the crate at its Cargo.toml version, its binary
    # targets nested in it, and a third-party crate at that same version.
    RUST = {
        "bomFormat": "CycloneDX", "specVersion": "1.5", "version": 1,
        "metadata": {
            "timestamp": "2026-12-20T00:00:00.000000000Z",
            "tools": [{"vendor": "CycloneDX", "name": "cargo-cyclonedx", "version": "0.5.10"}],
            "component": {
                "type": "application", "bom-ref": ROOT_REF, "name": "lodestar", "version": "0.5.0",
                "purl": "pkg:cargo/lodestar@0.5.0?download_url=file://.",
                "components": [
                    {"type": "application", "bom-ref": ROOT_REF + " bin-target-0", "name": "lodestar",
                     "version": "0.5.0", "purl": "pkg:cargo/lodestar@0.5.0?download_url=file://.#src/main.rs"},
                    {"type": "application", "bom-ref": ROOT_REF + " bin-target-1", "name": "openapi",
                     "version": "0.5.0", "purl": "pkg:cargo/lodestar@0.5.0?download_url=file://.#src/bin/openapi.rs"},
                ],
            },
            "properties": [{"name": "cdx:rustc:sbom:target:triple", "value": "x86_64-unknown-linux-musl"}],
        },
        "components": [
            {"type": "library", "bom-ref": "path+file:///src/crates/store#0.5.0", "name": "lodestar-store",
             "version": "0.5.0", "purl": "pkg:cargo/lodestar-store@0.5.0?download_url=file://../store"},
            {"type": "library", "bom-ref": "registry+https://github.com/rust-lang/crates.io-index#oddity@0.5.0",
             "name": "oddity", "version": "0.5.0", "purl": "pkg:cargo/oddity@0.5.0"},
        ],
        "dependencies": [
            {"ref": ROOT_REF, "dependsOn": ["path+file:///src/crates/store#0.5.0",
                                            "registry+https://github.com/rust-lang/crates.io-index#oddity@0.5.0"]},
            {"ref": "path+file:///src/crates/store#0.5.0",
             "dependsOn": ["registry+https://github.com/rust-lang/crates.io-index#oddity@0.5.0"]},
            {"ref": "registry+https://github.com/rust-lang/crates.io-index#oddity@0.5.0", "dependsOn": []},
        ],
    }
    # npm sbom: the package's `0.0.0`, and another package at 0.0.0 and one
    # whose version ends in it (130.0.0).
    WEB = {
        "$schema": "http://cyclonedx.org/schema/bom-1.5.schema.json", "bomFormat": "CycloneDX",
        "specVersion": "1.5", "serialNumber": "urn:uuid:00000000-0000-4000-8000-000000000000", "version": 1,
        "metadata": {
            "timestamp": "2026-12-20T00:00:00.000Z",
            "component": {"bom-ref": "lodestar-web@0.0.0", "type": "application", "name": "web",
                          "version": "0.0.0", "purl": "pkg:npm/lodestar-web@0.0.0"},
        },
        "components": [
            {"bom-ref": "binaryen@130.0.0", "type": "library", "name": "binaryen", "version": "130.0.0",
             "purl": "pkg:npm/binaryen@130.0.0"},
            {"bom-ref": "zero@0.0.0", "type": "library", "name": "zero", "version": "0.0.0",
             "purl": "pkg:npm/zero@0.0.0"},
        ],
        "dependencies": [
            {"ref": "lodestar-web@0.0.0", "dependsOn": ["binaryen@130.0.0", "zero@0.0.0"]},
            {"ref": "binaryen@130.0.0", "dependsOn": ["zero@0.0.0"]},
            {"ref": "zero@0.0.0", "dependsOn": []},
        ],
    }

    def setUp(self):
        import shutil
        import yaml
        for tool in ("sha256sum", "bash"):
            if not shutil.which(tool):
                self.skipTest(f"needs {tool}")
        self.jobs = yaml.safe_load(real("release.yml"))["jobs"]
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.tmp = Path(d.name)
        (self.tmp / ".github/scripts").mkdir(parents=True)
        shutil.copy(Path(__file__).resolve().parent / "sbom_version.py", self.tmp / ".github/scripts")

    def step(self, job_id):
        steps = self.jobs[job_id]["steps"]
        i = next(i for i, s in enumerate(steps) if s.get("name") == self.STEP)
        return i, steps

    def put(self, folder, files):
        (self.tmp / folder).mkdir()
        for name, bom in files.items():
            # Each tool's own layout: two-space JSON; npm ends in a newline.
            text = json.dumps(bom, indent=2, ensure_ascii=False) + ("\n" if name.endswith("web-ui.cdx.json") else "")
            (self.tmp / folder / name).write_text(text, encoding="utf-8")

    def run_step(self, job_id, version):
        i, steps = self.step(job_id)
        st = steps[i]
        env = {"PATH": "/usr/local/bin:/usr/bin:/bin", "HOME": str(self.tmp), "VERSION": version}
        return subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", st["run"]],
                              cwd=self.tmp / st["working-directory"], env=env, capture_output=True, text=True)

    def load(self, folder, name):
        return json.loads((self.tmp / folder / name).read_text(encoding="utf-8"))

    def test_both_sbom_jobs_run_the_same_step_before_their_upload(self):
        texts = set()
        for job_id, folder in [("package-sbom", "dist"), ("package-web", "sbom")]:
            with self.subTest(job_id):
                i, steps = self.step(job_id)
                st = steps[i]
                self.assertEqual(st["working-directory"], folder)
                self.assertEqual(st["env"], {"VERSION": "${{ needs.package-gate.outputs.version }}"})
                self.assertEqual(set(st), {"name", "working-directory", "env", "run"})
                self.assertIn("sbom_version.py check", st["run"])
                texts.add(st["run"])
                # Generated before it, uploaded after it, checksummed only by it.
                self.assertTrue(any("cyclonedx" in str(s.get("run", "")) or "npm sbom" in str(s.get("run", ""))
                                    for s in steps[:i]))
                up = [j for j, s in enumerate(steps) if str(s.get("uses", "")).startswith("actions/upload-artifact@")
                      and "sbom" in str((s.get("with") or {}).get("name", ""))]
                self.assertEqual(len(up), 1)
                self.assertGreater(up[0], i)
                self.assertEqual([s.get("name") for s in steps if "sha256sum" in str(s.get("run", ""))], [self.STEP])
        self.assertEqual(len(texts), 1)

    def test_the_rust_sboms_name_a_pre_release(self):
        names = [f"lodestar-0.5.0-rc.1-{p}.cdx.json" for p in ("x86_64-linux-musl", "x86_64-windows")]
        self.put("dist", {n: self.RUST for n in names})
        done = self.run_step("package-sbom", "0.5.0-rc.1")
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        for name in names:
            bom = self.load("dist", name)
            top = bom["metadata"]["component"]
            new_ref = "path+file:///src/crates/lodestar#0.5.0-rc.1"
            self.assertEqual((top["version"], top["bom-ref"], top["purl"]),
                             ("0.5.0-rc.1", new_ref, "pkg:cargo/lodestar@0.5.0-rc.1?download_url=file://."))
            self.assertEqual([(c["version"], c["bom-ref"], c["purl"]) for c in top["components"]],
                             [("0.5.0-rc.1", new_ref + " bin-target-0",
                               "pkg:cargo/lodestar@0.5.0-rc.1?download_url=file://.#src/main.rs"),
                              ("0.5.0-rc.1", new_ref + " bin-target-1",
                               "pkg:cargo/lodestar@0.5.0-rc.1?download_url=file://.#src/bin/openapi.rs")])
            # The packages and the dependency graph are the same, but the
            # crate's own reference; the other crates at 0.5.0 stay at 0.5.0.
            self.assertEqual(bom["components"], self.RUST["components"])
            want = json.loads(json.dumps(self.RUST["dependencies"]).replace(f'"{self.ROOT_REF}"', f'"{new_ref}"'))
            self.assertEqual(bom["dependencies"], want)
            self.assertEqual({k: v for k, v in bom.items() if k not in ("metadata", "dependencies")},
                             {k: v for k, v in self.RUST.items() if k not in ("metadata", "dependencies")})
            self.assertEqual({k: v for k, v in bom["metadata"].items() if k != "component"},
                             {k: v for k, v in self.RUST["metadata"].items() if k != "component"})
            # Its checksum file is of the file as it ships.
            sp = subprocess.run(["sha256sum", "-c", name + ".sha256"], cwd=self.tmp / "dist",
                                capture_output=True, text=True)
            self.assertEqual(sp.returncode, 0, sp.stdout + sp.stderr)
            self.assertFalse((self.tmp / "dist" / name).read_text().endswith("\n"))

    def test_the_web_sbom_names_a_nightly(self):
        name = "lodestar-0.5.0-nightly.20261221.7-web-ui.cdx.json"
        self.put("sbom", {name: self.WEB})
        done = self.run_step("package-web", "0.5.0-nightly.20261221.7")
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        bom = self.load("sbom", name)
        v = "0.5.0-nightly.20261221.7"
        top = bom["metadata"]["component"]
        self.assertEqual((top["version"], top["bom-ref"], top["purl"], top["name"]),
                         (v, f"lodestar-web@{v}", f"pkg:npm/lodestar-web@{v}", "web"))
        self.assertEqual(bom["components"], self.WEB["components"])
        self.assertEqual(bom["dependencies"], [{"ref": f"lodestar-web@{v}", "dependsOn": ["binaryen@130.0.0", "zero@0.0.0"]}]
                         + self.WEB["dependencies"][1:])
        self.assertEqual(bom["serialNumber"], self.WEB["serialNumber"])
        self.assertTrue((self.tmp / "sbom" / name).read_text().endswith("}\n"))
        self.assertTrue((self.tmp / "sbom" / (name + ".sha256")).exists())

    def test_the_same_input_gives_the_same_bytes_and_a_release_is_unchanged(self):
        self.put("dist", {"a.cdx.json": self.RUST})
        first = (self.tmp / "dist/a.cdx.json").read_bytes()
        # A release: the Cargo.toml version is the release version.
        self.assertEqual(self.run_step("package-sbom", "0.5.0").returncode, 0)
        self.assertEqual((self.tmp / "dist/a.cdx.json").read_bytes(), first)
        outs = []
        for _ in range(2):
            (self.tmp / "dist/a.cdx.json").write_bytes(first)
            self.assertEqual(self.run_step("package-sbom", "0.5.0-dev.3.g0abc123").returncode, 0)
            outs.append((self.tmp / "dist/a.cdx.json").read_bytes())
        self.assertEqual(outs[0], outs[1])
        # Only the version's own lines changed.
        changed = [b for a, b in zip(first.decode().splitlines(), outs[0].decode().splitlines(), strict=True) if a != b]
        self.assertEqual(len(first.decode().splitlines()), len(outs[0].decode().splitlines()))
        self.assertEqual(len(changed), 10, changed)
        self.assertTrue(all("0.5.0-dev.3.g0abc123" in ln for ln in changed), changed)

    def test_the_step_fails_unless_the_sbom_names_the_version(self):
        import shutil
        import sbom_version as sv
        for label, version in [("build metadata", "0.5.0+abc"), ("leading zero", "0.5.0-rc.01"),
                               ("not semver", "nightly"), ("empty", "")]:
            with self.subTest(label):
                self.put("dist", {"a.cdx.json": self.RUST})
                done = self.run_step("package-sbom", version)
                self.assertNotEqual(done.returncode, 0)
                self.assertFalse((self.tmp / "dist/a.cdx.json.sha256").exists())
                shutil.rmtree(self.tmp / "dist")
        # A tool output this doesn't recognise is refused, never half rewritten.
        top = self.RUST["metadata"]["component"]
        for label, change in [("purl without the version", {"purl": "pkg:cargo/lodestar?download_url=file://."}),
                              ("purl at another version", {"purl": "pkg:cargo/lodestar@0.4.0"}),
                              ("bom-ref without the version", {"bom-ref": "lodestar"}),
                              ("no version", {"version": None})]:
            with self.subTest(label):
                bom = json.loads(json.dumps(self.RUST))
                bom["metadata"]["component"].update(change)
                with self.assertRaises(sv.Problem):
                    sv.set_version(bom, "0.5.0-rc.1")
        # The check, on its own: a file left at another version fails it.
        bom = json.loads(json.dumps(self.RUST))
        self.assertEqual(len(sv.version_problems(bom, "0.5.0-rc.1")), 5)
        good = sv.set_version(bom, "0.5.0-rc.1")
        self.assertEqual(sv.version_problems(good, "0.5.0-rc.1"), [])
        self.assertEqual(top["version"], "0.5.0")  # the sample itself is untouched
        for label, edit in [("version", lambda b: b["metadata"]["component"].update(version="0.5.0")),
                            ("purl", lambda b: b["metadata"]["component"].update(purl="pkg:cargo/lodestar@0.5.0")),
                            ("bom-ref", lambda b: b["metadata"]["component"].update(
                                {"bom-ref": "path+file:///src/crates/lodestar#0.5.0"})),
                            ("binary target", lambda b: b["metadata"]["component"]["components"][0].update(
                                version="0.5.0")),
                            ("binary target's bom-ref", lambda b: b["metadata"]["component"]["components"][1].update(
                                {"bom-ref": self.ROOT_REF + " bin-target-1"})),
                            ("dangling reference", lambda b: b["dependencies"][0].update(ref=self.ROOT_REF)),
                            ("dangling composition", lambda b: b.update(
                                compositions=[{"aggregate": "complete", "assemblies": [self.ROOT_REF]}]))]:
            with self.subTest(label):
                b = json.loads(json.dumps(good))
                edit(b)
                self.assertTrue(sv.version_problems(b, "0.5.0-rc.1"))
        # A version the regex substitution would read as a group reference.
        self.assertEqual(len(sv.version_problems(good, "0.5.0-rc.1\\1")), 1)
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(sv.main(["x", "check", "0.5.0-rc.1", str(self.tmp / "missing.cdx.json")]), 1)
        self.assertIn("missing.cdx.json", out.getvalue())
        # A file it can't write back is left exactly as it was.
        bad = self.tmp / "bad.cdx.json"
        bad.write_bytes(json.dumps(self.WEB).replace('"name": "zero"', '"name": "\\ud83d"').encode())
        before = bad.read_bytes()
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(sv.main(["x", "set", "0.5.0-rc.1", str(bad)]), 1)
        self.assertEqual(bad.read_bytes(), before)
        self.assertEqual(sorted(f.name for f in self.tmp.iterdir() if f.is_file()), ["bad.cdx.json"])


class TagOnAReviewedLine(unittest.TestCase):
    """Runs release.yml's own tag-check step against throwaway repositories."""

    def setUp(self):
        import shutil
        import subprocess
        import yaml
        if not shutil.which("git"):
            self.skipTest("needs git")
        gate = yaml.safe_load(real("release.yml"))["jobs"]["package-gate"]
        self.script = next(s["run"] for s in gate["steps"] if "--is-ancestor" in str(s.get("run", "")))
        self.sp = subprocess
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.dir = Path(d.name)

    def git(self, *args):
        env = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t",
               "GIT_COMMITTER_EMAIL": "t@t", "HOME": str(self.dir), "PATH": "/usr/local/bin:/usr/bin:/bin"}
        return self.sp.run(["git", *args], cwd=self.dir, env=env, check=True, capture_output=True,
                           text=True).stdout.strip()

    def commit(self, msg):
        self.git("commit", "-q", "--allow-empty", "-m", msg)
        return self.git("rev-parse", "HEAD")

    def run_step(self, head, remotes):
        for ref in self.git("for-each-ref", "--format=%(refname)", "refs/remotes/").split():
            self.git("update-ref", "-d", ref)
        for branch, sha in remotes.items():
            self.git("update-ref", f"refs/remotes/origin/{branch}", sha)
        self.git("checkout", "-q", "--detach", head)
        env = {"GITHUB_REF_NAME": "v1.2.3", "GITHUB_SHA": head, "PATH": "/usr/local/bin:/usr/bin:/bin",
               "HOME": str(self.dir)}
        return self.sp.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", self.script],
                           cwd=self.dir, env=env, capture_output=True, text=True).returncode

    def test_only_commits_on_main_or_a_release_line_pass(self):
        self.git("init", "-q", "-b", "work")
        base = self.commit("base")
        on_main = self.commit("on main")
        self.git("checkout", "-q", "-b", "side", base)
        side = self.commit("unreviewed")
        self.assertEqual(self.run_step(on_main, {"main": on_main}), 0)
        self.assertEqual(self.run_step(base, {"main": on_main}), 0)
        self.assertNotEqual(self.run_step(side, {"main": on_main}), 0)
        # A release line counts; other branches under release/ and elsewhere don't.
        self.assertEqual(self.run_step(side, {"main": on_main, "release/v0.5.1": side}), 0)
        self.assertEqual(self.run_step(side, {"main": on_main, "release/v1.0": side}), 0)
        for branch in ["release/v052-rc1", "release/v0.5.1-hotfix", "release/rc4-cut", "slice/x", "mainline"]:
            with self.subTest(branch=branch):
                self.assertNotEqual(self.run_step(side, {"main": on_main, branch: side}), 0)
        # No origin/main at all: refused.
        self.assertNotEqual(self.run_step(on_main, {"release/v0.5.1": on_main}), 0)


class Deploy(unittest.TestCase):
    def problems(self, text):
        return g.check_workflow("status-connector-deploy.yml", text)

    def test_the_real_file_passes(self):
        self.assertEqual(self.problems(real("status-connector-deploy.yml")), [])

    def test_each_setting_is_required(self):
        text = real("status-connector-deploy.yml")
        for old, new in [
            (f"    if: {g.DEPLOY_IF}\n", ""),
            (f"    if: {g.DEPLOY_IF}\n", "    if: true\n"),
            ("        with:\n          persist-credentials: false\n", ""),
            ("npm ci --ignore-scripts", "npm ci"),
            ("  workflow_dispatch:\n", "  workflow_dispatch:\n  pull_request:\n"),
            ("    branches: [main]\n", "    branches: [main, 'slice/**']\n"),
            ("      - run: npm test\n",
             "      - run: npm test\n        env:\n          T: ${{ secrets.CLOUDFLARE_API_TOKEN }}\n"),
            ("      - run: npm test\n", "      - run: echo ${{ secrets.OTHER }} && npm test\n"),
            ("    branches: [main]\n", "    branches: [main]\n    tags: ['v*']\n"),
            ("    environment: status-connector-deploy\n", ""),
            ("    env:\n      # Only whether", "    env:\n      T: ${{ secrets.CLOUDFLARE_API_TOKEN }}\n      # Only whether"),
            ("permissions:\n  contents: read\n",
             "permissions:\n  contents: read\nenv:\n  T: ${{ secrets.CLOUDFLARE_ACCOUNT_ID }}\n"),
        ]:
            with self.subTest(old=old, new=new):
                self.assertTrue(self.problems(swap(text, old, new)))


if __name__ == "__main__":
    unittest.main()
