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
import unittest
from pathlib import Path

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


if __name__ == "__main__":
    unittest.main()
