#!/usr/bin/env python3
"""Tests for the scripts release.yml runs (X-release-paths): sbom_version.py's
answer to input that isn't an SBOM, and that release.yml runs on a pull
request that changes any script it calls.

What sbom_version.py does to a real SBOM is tested with release.yml's own step
in test_runner_guard.py (SbomVersion). Run by release.yml's package-gate, and by
hand: python3 -I .github/scripts/test_sbom_version.py
"""

import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
RELEASE = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")


class NotAnSbom(unittest.TestCase):
    def test_each_gives_one_line_and_leaves_the_file(self):
        deep = 200_000
        cases = {
            "[]": "not a JSON object",
            "null": "not a JSON object",
            '"text"': "not a JSON object",
            '{"metadata": []}': "metadata is not an object",
            '{"metadata": "x"}': "metadata is not an object",
            '{"metadata": {"component": ["x"]}}': "metadata.component is not an object",
            '{"a":' * deep + "1" + "}" * deep: "nests too deeply",
            "[" * deep + "]" * deep: "nests too deeply",
            '{"metadata": {"component": {"version": "1", "purl": 5}}}': "not the shape of an SBOM",
            '{"metadata": {"component": {}}, "components": 5}': "not the shape of an SBOM",
            "{": "Expecting property name",
        }
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "x.cdx.json"
            for text, want in cases.items():
                for mode in ["set", "check"]:
                    with self.subTest(mode=mode, text=text[:40]):
                        path.write_text(text, encoding="utf-8")
                        r = subprocess.run([sys.executable, "-I", str(HERE / "sbom_version.py"), mode, "1.2.3", str(path)],
                                           capture_output=True, text=True, timeout=60)
                        self.assertEqual((r.returncode, r.stderr), (1, ""))
                        self.assertEqual(len(r.stdout.splitlines()), 1, r.stdout[:500])
                        self.assertIn(f"{path}: {want}", r.stdout)
                        self.assertEqual(path.read_text(encoding="utf-8"), text)
                        self.assertEqual([p.name for p in Path(d).iterdir()], ["x.cdx.json"])

    def test_one_bad_file_does_not_hide_the_next(self):
        with tempfile.TemporaryDirectory() as d:
            for name in ["a", "b"]:
                (Path(d) / name).write_text("[]", encoding="utf-8")
            r = subprocess.run([sys.executable, "-I", str(HERE / "sbom_version.py"), "check", "1.2.3",
                                str(Path(d) / "a"), str(Path(d) / "b")], capture_output=True, text=True, timeout=60)
            self.assertEqual((r.returncode, len(r.stdout.splitlines())), (1, 2))


class ReleaseWorkflow(unittest.TestCase):
    def test_a_change_to_any_script_it_runs_runs_it(self):
        head, jobs = RELEASE.split("\njobs:\n", 1)
        paths = set(re.findall(r'^      - "([^"]+)"$', head.split("\n    paths:\n", 1)[1], re.M))
        # package-gate's own filter, as grep -E reads it.
        gate = re.search(r"grep -Eq '(\^\(packaging/[^']*)'", jobs)
        self.assertIsNotNone(gate)
        called = set(re.findall(r"\.github/scripts/[\w-]+\.py", re.sub(r"(?m)^\s*#.*$", "", jobs)))
        self.assertLessEqual({".github/scripts/sbom_version.py", ".github/scripts/update_manifest.py"}, called)
        for script in sorted(called):
            with self.subTest(script=script):
                self.assertTrue((ROOT / script).is_file())
                self.assertIn(script, paths)
                self.assertRegex(script, gate[1])

    def test_a_tag_checks_the_unraid_pin_before_anything_is_built(self):
        gate = RELEASE.split("\n  package-gate:\n", 1)[1]
        gate = re.split(r"\n  [a-z][a-z-]*:\n", gate, maxsplit=1)[0]
        self.assertRegex(gate, r"if: startsWith\(github\.ref, 'refs/tags/'\)\n"
                               r"        run: python3 packaging/unraid/validate\.py --release \"\$GITHUB_REF_NAME\"\n")

    def test_the_pin_check_refuses_this_tree_unless_it_is_pinned(self):
        """The command that step runs: main's templates pull :latest, so a tag on them is refused."""
        version = re.search(r'(?m)^version *= *"([^"]+)"', (ROOT / "Cargo.toml").read_text(encoding="utf-8"))[1]
        pinned = f"lodestar-v2:{version}<" in (ROOT / "packaging/unraid/lodestar.xml").read_text(encoding="utf-8")
        r = subprocess.run([sys.executable, str(ROOT / "packaging/unraid/validate.py"), "--release", f"v{version}"],
                           capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode == 0, pinned, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
