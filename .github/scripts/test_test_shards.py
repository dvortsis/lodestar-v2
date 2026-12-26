#!/usr/bin/env python3
"""Tests for test_shards.py and the `test` job's aggregation in ci-ok.

Run: python3 .github/scripts/test_test_shards.py
"""

import copy
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import test_shards  # noqa: E402

CI = HERE.parent / "workflows" / "ci.yml"


def target(name, kind, **extra):
    return {"name": name, "kind": [kind], **extra}


def meta(*packages):
    pkgs = [{"id": f"{n}#0", "name": n, "targets": ts} for n, ts in packages]
    return {"packages": pkgs, "workspace_members": [p["id"] for p in pkgs]}


def workspace():
    return meta(
        ("lodestar", [
            target("lodestar", "bin"),
            target("build-script-build", "custom-build"),
            *[target(n, "test") for n in test_shards.ROOT_STEP_TESTS],
            target("watch", "test"),
            target("alpha", "test"),
        ]),
        ("lodestar-log", [target("lodestar_log", "lib"), target("watch", "test"), target("beta", "test")]),
        ("lodestar-bench", [
            target("lodestar_bench", "lib"),
            target("dataset", "test"),
            target("mem-cheap", "example", test=False),
            target("search", "bench", test=False),
        ]),
    )


def names(args):
    return {a.removeprefix("--test=") for a in args if a.startswith("--test=")}


class Plan(unittest.TestCase):
    def test_every_test_target_runs_on_exactly_one_shard(self):
        p = test_shards.plan(workspace())
        seen = [n for s in test_shards.SHARDS for line in p[s] for n in names(line)]
        self.assertEqual(sorted(seen), sorted({"cli", "privdrop", "supervise", "worker_join", "watch", "alpha", "beta", "dataset"}))
        self.assertEqual(len(seen), len(set(seen)))

    def test_shard_lines(self):
        p = test_shards.plan(workspace())
        self.assertEqual(p["lib"], [["--lib"]])
        self.assertEqual(p["bins"], [["--bins", *[f"--test={n}" for n in test_shards.ROOT_STEP_TESTS]]])
        # Doc tests can't share an invocation with other target filters.
        self.assertIn(["--doc"], p["tests-a"])
        self.assertNotIn(["--doc"], p["tests-b"])
        for s in test_shards.SPLIT:
            self.assertTrue(any(names(line) for line in p[s]), s)

    def test_split_balances_by_weight_and_is_stable(self):
        # `watch` is in two packages: its weight is what both take together.
        with mock.patch.object(test_shards, "WEIGHTS", {"dataset": 90, "watch": 80}):
            p = test_shards.plan(workspace())
            self.assertEqual(names(p["tests-a"][0]), {"dataset"})
            self.assertEqual(names(p["tests-b"][0]), {"watch", "alpha", "beta"})
            shuffled = workspace()
            for pkg in shuffled["packages"]:
                pkg["targets"].reverse()
            shuffled["packages"].reverse()
            self.assertEqual(test_shards.plan(shuffled), p)

    def test_a_name_without_a_weight_counts_per_package(self):
        with mock.patch.object(test_shards, "WEIGHTS", {"dataset": 3}):
            p = test_shards.plan(workspace())
        self.assertEqual(names(p["tests-a"][0]), {"watch", "beta"})
        self.assertEqual(names(p["tests-b"][0]), {"dataset", "alpha"})

    def test_a_new_test_file_lands_on_a_shard(self):
        m = workspace()
        m["packages"][1]["targets"].append(target("brand_new", "test"))
        p = test_shards.plan(m)
        self.assertIn("brand_new", names(p["tests-a"][0]) | names(p["tests-b"][0]))

    def test_non_members_are_ignored(self):
        m = workspace()
        m["packages"].append({"id": "dep#1", "name": "dep", "targets": [target("odd", "bench", test=True)]})
        test_shards.plan(m)

    def test_uncovered_kinds_fail(self):
        cases = {
            "bench test": target("b", "bench", test=True),
            "example test": target("e", "example", test=True),
            "test off": target("t", "test", test=False),
            "bin test off": target("x", "bin", test=False),
            "unknown kind": target("u", "weird"),
            "odd name": target("a b", "test"),
        }
        for label, t in cases.items():
            with self.subTest(label):
                m = copy.deepcopy(workspace())
                m["packages"][0]["targets"].append(t)
                with self.assertRaises(test_shards.ShardError):
                    test_shards.plan(m)

    def test_a_lost_root_step_test_fails(self):
        m = workspace()
        m["packages"][0]["targets"] = [t for t in m["packages"][0]["targets"] if t["name"] != "privdrop"]
        with self.assertRaisesRegex(test_shards.ShardError, "privdrop"):
            test_shards.plan(m)

    def test_a_test_behind_an_off_feature_is_left_out(self):
        m = workspace()
        bench = m["packages"][2]
        bench["features"] = {"default": [], "dhat-heap": ["dep:dhat"]}
        bench["targets"].append(target("mmap_retention", "test", **{"required-features": ["dhat-heap"]}))
        p = test_shards.plan(m)
        self.assertNotIn("mmap_retention", {n for s in test_shards.SHARDS for line in p[s] for n in names(line)})

    def test_a_feature_the_workspace_may_turn_on_fails(self):
        def with_feature(change):
            m = workspace()
            bench = m["packages"][2]
            bench["features"] = {"default": [], "extra": [], "dhat-heap": []}
            bench["targets"].append(target("mmap_retention", "test", **{"required-features": ["dhat-heap"]}))
            change(m)
            return m

        def by_default(m):
            m["packages"][2]["features"]["default"] = ["extra"]
            m["packages"][2]["features"]["extra"] = ["dhat-heap"]

        def by_a_dependency(m):
            m["packages"][0]["dependencies"] = [{"name": "lodestar-bench", "features": ["dhat-heap"],
                                                 "uses_default_features": True}]

        def by_a_forward(m):
            m["packages"][1]["features"] = {"default": ["lodestar-bench?/dhat-heap"]}

        def by_a_shared_name(m):
            t = m["packages"][2]["targets"][-1]
            t["name"] = "beta"

        for change in (by_default, by_a_dependency, by_a_forward, by_a_shared_name):
            with self.subTest(change.__name__):
                with self.assertRaises(test_shards.ShardError):
                    test_shards.plan(with_feature(change))

    def test_lines_end_in_a_bare_newline(self):
        # Windows' Python would write \r\n, and bash would pass the \r to cargo.
        out = subprocess.run([sys.executable, "-c", "import sys; sys.path.insert(0, sys.argv[1]); import test_shards as t;"
                              "t.metadata = lambda: __import__('json').loads(sys.argv[2]); t.main(['x', 'tests-a'])",
                              str(HERE), __import__("json").dumps(workspace())], capture_output=True, check=True).stdout
        self.assertNotIn(b"\r", out)
        self.assertEqual(out.count(b"\n"), 2)

    def test_cli_rejects_unknown_shards(self):
        self.assertEqual(test_shards.main(["test_shards.py", "nope"]), 2)
        self.assertEqual(test_shards.main(["test_shards.py"]), 2)


class RealWorkspace(unittest.TestCase):
    """The split of this repository's own workspace, from `cargo metadata` (CI runs this on
    the lib shard, so a new test file is placed or the job fails)."""

    def test_every_test_target_is_in_exactly_one_shard(self):
        m = test_shards.metadata()
        members = set(m["workspace_members"])
        expected = sorted({t["name"] for p in m["packages"] if p["id"] in members for t in p["targets"]
                           if t["kind"] == ["test"] and not t.get("required-features")})
        p = test_shards.plan(m)
        placed = [n for s in test_shards.SHARDS for line in p[s] for n in sorted(names(line))]
        self.assertGreater(len(expected), 200)
        self.assertEqual(sorted(placed), expected)  # none missing, none twice, none unknown
        flags = [a for s in test_shards.SHARDS for line in p[s] for a in line if not a.startswith("--test=")]
        self.assertEqual(sorted(flags), ["--bins", "--doc", "--lib"])  # each once


    def test_every_feature_gated_test_runs_in_its_own_ci_step(self):
        # No shard names a test behind required-features (plain cargo test skips
        # it); some other ci.yml step must run it with those features on, as on
        # main (mmap_retention: the mmap-retention job).
        m = test_shards.metadata()
        members = set(m["workspace_members"])
        gated = [(p["name"], t["name"], t["required-features"]) for p in m["packages"] if p["id"] in members
                 for t in p["targets"] if t["kind"] == ["test"] and t.get("required-features")]
        self.assertTrue(gated)
        ci = CI.read_text()
        for pkg, name, feats in gated:
            with self.subTest(name):
                pattern = (rf"cargo test [^\n]*-p {re.escape(pkg)} [^\n]*--features {re.escape(','.join(feats))}"
                           rf" [^\n]*--test {re.escape(name)}(\s|$)")
                self.assertRegex(ci, pattern)


class Workflow(unittest.TestCase):
    """ci.yml's `test` job and ci-ok agree with the script (stdlib only: no YAML parser)."""

    def setUp(self):
        self.text = CI.read_text()

    def job(self, name):
        m = re.search(rf"^  {re.escape(name)}:\n(.*?)(?=^  [a-z][a-z0-9_-]*:\n|\Z)", self.text, re.M | re.S)
        self.assertIsNotNone(m, name)
        return m.group(1)

    def test_matrix_is_literal_and_lists_every_shard(self):
        body = self.job("test")
        for line in ("os: [ubuntu-latest, windows-latest]",
                     f"shard: [{', '.join(test_shards.SHARDS)}]",
                     "runs-on: ${{ matrix.os }}", "fail-fast: false"):
            self.assertTrue(line in body, line)

    def test_exclude_drops_exactly_the_operating_systems_changes_left_out(self):
        body = self.job("test")
        oses = ["ubuntu-latest", "windows-latest"]
        block = re.search(r"\n        exclude:\n((?:          .*\n)+)", body)
        self.assertIsNotNone(block, "no exclude block")
        want = "".join(f"          - os: ${{{{ !contains(fromJSON(needs.changes.outputs.test_os "
                       f"|| '[\"ubuntu-latest\", \"windows-latest\"]'), '{o}') "
                       f"&& '{o}' || 'none' }}}}\n" for o in oses)
        self.assertEqual(block.group(1), want)

    def test_every_os_ci_changes_can_pick_is_in_the_literal_list(self):
        source = (HERE / "ci_changes.py").read_text()
        lines = [line for line in source.splitlines() if 'out["test_os"]' in line]
        self.assertTrue(lines)
        picked = set()
        for line in lines:
            picked |= set(re.findall(r'"([a-z]+-latest)"', line))
        self.assertEqual(picked, {"ubuntu-latest", "windows-latest"})

    def test_windows_runs_cargo_from_pwsh_not_git_bash(self):
        # Git bash makes the user the default owner of new folders, which the
        # Windows ACL tests refuse as not private.
        body = self.job("test")
        self.assertTrue("if: runner.os != 'Windows'\n        shell: bash\n" in body)
        self.assertTrue("if: runner.os == 'Windows'\n        shell: pwsh\n" in body)
        self.assertEqual(body.count("python .github/scripts/test_shards.py"), 1)
        self.assertEqual(body.count('"$py" .github/scripts/test_shards.py'), 1)

    def test_windows_temp_folder_moves_before_the_tests_or_not_at_all(self):
        # The tests' own checks are only as good as the folder they run in:
        # NTFS, the default folder's access rules and its 8.3 spelling.
        body = self.job("test")
        m = re.search(r"\n      - name: temp folder on the D drive\n(.*?)(?=\n      (?:- |# ))", body, re.S)
        self.assertIsNotNone(m)
        step = m.group(1)
        self.assertTrue(step.startswith("        if: runner.os == 'Windows'\n        shell: pwsh\n"))
        self.assertLess(m.start(), body.index("python .github/scripts/test_shards.py"))
        # TEMP is written once, after every check, inside the try whose catch warns.
        write = step.index('"TEMP=$new", "TMP=$new"')
        self.assertEqual(step.count("GITHUB_ENV"), 1)
        # Whole lines: a check that no longer throws would let the tests move anyway.
        for line in ("$ErrorActionPreference = 'Stop'",
                     """if ($format -ne 'NTFS') { throw "D: is $format, not NTFS" }""",
                     'if ($free -lt 40) { throw "D: has $free GB free" }',
                     """$short = $old.Contains('~')""",
                     'if ($LASTEXITCODE -ne 0) { throw "fsutil exited $LASTEXITCODE" }',
                     "$acl.SetAccessRuleProtection($true, $false)",
                     "foreach ($r in Get-Rules $old) {",
                     "$want = Format-Rules $old",
                     "$got = Format-Rules $new",
                     """if (-not $want -or $got -cne $want) { throw "access rules differ: '$got', not '$want'" }""",
                     """if (-not $new.Contains('~')) { throw "no short name for $new" }"""):
            self.assertEqual(len(re.findall(rf"^ *{re.escape(line)}$", step[:write], re.M)), 1, line)
        self.assertLess(write, step.index("} catch {"))
        self.assertIn("$old = $env:TMP\n", step)
        self.assertIn("::warning::", step[step.index("} catch {"):])

    def test_linux_frees_disk_only_when_short(self):
        body = self.job("test")
        script = re.search(r"- name: free disk space\n.*?run: \|\n(.*?)(?=\n      \S)", body, re.S).group(1)
        script = "\n".join(line[10:] for line in script.splitlines())

        def removed(df):
            with tempfile.TemporaryDirectory() as d:
                log = Path(d) / "log"
                for name, text in (("df", df), ("sudo", f'echo "$@" >> "{log}"')):
                    (Path(d) / name).write_text(f"#!/bin/sh\n{text}\n")
                    (Path(d) / name).chmod(0o755)
                r = subprocess.run(["bash", "-e", "-c", script], env={"PATH": f"{d}:/usr/bin:/bin"},
                                   capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, r.stderr)
                return log.exists()

        self.assertFalse(removed("printf 'Avail\\n  86G\\n'"))
        self.assertFalse(removed("printf 'Avail\\n  60G\\n'"))
        self.assertTrue(removed("printf 'Avail\\n  59G\\n'"))
        self.assertTrue(removed("echo nothing"))
        self.assertTrue(removed("exit 1"))

    def test_the_bins_shard_builds_the_examples(self):
        body = self.job("test")
        self.assertTrue("if: ${{ !cancelled() && matrix.shard == 'bins' }}\n"
                        "        run: cargo build --workspace --examples --profile test" in body)

    def test_ci_ok_needs_test_and_fails_on_a_failed_or_cancelled_shard(self):
        body = self.job("ci-ok")
        needs = re.search(r"needs: \[(.*?)\]", body).group(1).split(", ")
        self.assertIn("test", needs)
        # The first step's script: up to the next step (X-ci-main-concurrency).
        script = re.search(r"run: \|\n(.*?)(?=\n      \S|\Z)", body, re.S).group(1)
        script = "\n".join(line[10:] for line in script.splitlines())

        def run(results):
            return subprocess.run(["bash", "-e", "-c", script], env={"RESULTS": results, "PATH": "/usr/bin:/bin"},
                                  capture_output=True, text=True).returncode

        # needs.test.result is the matrix's aggregate: one failed or cancelled
        # shard makes it "failure" or "cancelled".
        self.assertNotEqual(run('["success", "failure", "success"]'), 0)
        self.assertNotEqual(run('["success", "cancelled"]'), 0)
        self.assertEqual(run('["success", "skipped", "success"]'), 0)


if __name__ == "__main__":
    unittest.main()
