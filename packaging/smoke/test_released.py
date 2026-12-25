#!/usr/bin/env python3
"""released.json's rows, and the library each of them names, are whole.

A file that .gitignore leaves out is there for whoever made the library and
missing for everyone else, so this asks git which files are committed.

  python3 -I packaging/smoke/test_released.py
"""
import hashlib
import json
import re
import subprocess
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import released  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
LIBRARIES = ROOT / "crates/lodestar/tests/fixtures"
ROWS = json.loads((ROOT / "packaging/smoke/released.json").read_text(encoding="utf-8"))


class Released(unittest.TestCase):
    def test_the_rows(self):
        self.assertTrue(ROWS)
        for r in ROWS:
            with self.subTest(r.get("version")):
                self.assertEqual(sorted(r), ["image", "library", "msi", "version"])
                self.assertRegex(r["version"], r"\A\d+\.\d+\.\d+\Z")
                self.assertRegex(r["image"], r"\Asha256:[0-9a-f]{64}\Z")
                self.assertRegex(r["msi"], r"\A[0-9a-f]{64}\Z")
                self.assertRegex(r["library"], r"\Av\d+\Z")
        versions = [tuple(map(int, r["version"].split("."))) for r in ROWS]
        self.assertEqual(versions, sorted(set(versions)), "one row per version, oldest first")
        for key in ("image", "msi", "library"):
            self.assertEqual(len({r[key] for r in ROWS}), len(ROWS), f"two rows share one {key}")

    def test_each_library_is_committed_whole(self):
        for r in ROWS:
            folder = LIBRARIES / r["library"]
            data = folder / "data"
            with self.subTest(r["library"]):
                listed = {}
                for line in (folder / "SHA256SUMS").read_text(encoding="ascii").splitlines():
                    want, name = line.split("  ", 1)
                    listed[name.removeprefix("./")] = want
                out = subprocess.run(["git", "-C", str(data), "ls-files", "-z", "."],
                                     check=True, capture_output=True, text=True).stdout
                self.assertEqual(sorted(listed), sorted(filter(None, out.split("\0"))),
                                 "SHA256SUMS and git don't hold the same files: is one of them ignored?")
                for name, want in listed.items():
                    self.assertEqual(hashlib.sha256((data / name).read_bytes()).hexdigest(), want, name)

    def test_the_script_makes_each_library(self):
        script = (LIBRARIES / "make-library.sh").read_text(encoding="utf-8")
        for r in ROWS:
            self.assertRegex(script, rf"(?m)^{r['library']}\) version={re.escape(r['version'])} sum=[0-9a-f]{{64}} ;;$")


class Starts(unittest.TestCase):
    """Which released versions a build is updated from."""

    def starts(self, versions, tag):
        rows, left_out = released.starts([{"version": v} for v in versions], tag)
        return [r["version"] for r in rows], left_out

    def test_a_build_without_a_tag_is_newer_than_all(self):
        self.assertEqual(self.starts(["0.5.1", "1.0.0"], ""), (["0.5.1", "1.0.0"], []))

    def test_a_patch_for_an_older_line_leaves_newer_ones_out(self):
        self.assertEqual(self.starts(["0.5.1", "0.6.1", "0.10.0", "1.0.0"], "v0.6.2"),
                         (["0.5.1", "0.6.1"], ["0.10.0", "1.0.0"]))

    def test_a_release_candidate(self):
        self.assertEqual(self.starts(["0.6.0", "0.6.1"], "v1.0.0-rc.1"), (["0.6.0", "0.6.1"], []))
        # Older than the release of the same number.
        self.assertEqual(self.starts(["0.6.0", "0.6.1"], "v0.6.1-rc.1"), (["0.6.0"], ["0.6.1"]))

    def test_no_version_to_start_from_fails(self):
        for versions, tag in ((["1.0.0"], "v0.6.0"), ([], "v0.6.0"), (["0.6.1"], "v0.6.1"),
                              # Its own line's last release has no row yet.
                              (["0.5.1", "0.6.1"], "v0.7.1"), (["0.6.1"], "main")):
            with self.subTest(versions=versions, tag=tag), self.assertRaises(ValueError):
                self.starts(versions, tag)


if __name__ == "__main__":
    unittest.main()
