#!/usr/bin/env python3
"""set_version.py, on the repository's own files and on small ones."""
import re
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import set_version as s  # noqa: E402

LOCK = '''version = 4

[[package]]
name = "lodestar"
version = "1.0.0"
dependencies = [
 "lodestar-api",
]

[[package]]
name = "lodestar-api"
version = "1.0.0"

[[package]]
name = "lodestar-fuzz"
version = "0.0.0"

[[package]]
name = "lodestar-elsewhere"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "other"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
'''


class Repository(unittest.TestCase):
    def test_every_file_changes_and_nothing_else_in_it(self):
        new, old = s.changes(s.ROOT, "98.7.6")
        self.assertEqual(set(new), {"Cargo.toml", *s.LOCKS, s.OPENAPI})
        for name, text in new.items():
            was = (s.ROOT / name).read_text(encoding="utf-8").splitlines()
            changed = [(a, b) for a, b in zip(was, text.splitlines(), strict=True) if a != b]
            self.assertTrue(changed, name)
            for a, b in changed:
                self.assertEqual(a.replace(old, "98.7.6"), b, name)
        self.assertEqual(new["Cargo.toml"].count("98.7.6"), 1)
        self.assertEqual(new[s.OPENAPI].count("98.7.6"), 1)

    def test_both_lock_files_agree_with_cargo_toml(self):
        # Each of our crates takes the workspace's version, so one left behind shows here.
        _, version = s.workspace((s.ROOT / "Cargo.toml").read_text(encoding="utf-8"), "0.0.1")
        for name in s.LOCKS:
            text = (s.ROOT / name).read_text(encoding="utf-8")
            ours = [b for b in text.split("[[package]]")[1:]
                    if re.search(r'^name = "lodestar', b, re.M) and "\nsource = " not in b and "-fuzz" not in b]
            self.assertTrue(ours)
            for block in ours:
                self.assertIn(f'\nversion = "{version}"\n', block, name)

    def test_the_version_it_already_has_changes_nothing(self):
        _, now = s.changes(s.ROOT, "98.7.6")
        self.assertEqual(s.changes(s.ROOT, now)[0], {})


class Parts(unittest.TestCase):
    def test_only_our_own_crates(self):
        text, count = s.lock(LOCK, "1.0.0", "1.1.0")
        self.assertEqual(count, 2)
        self.assertEqual(text.count('version = "1.1.0"'), 2)
        self.assertEqual(text.count('version = "1.0.0"'), 2)
        self.assertEqual(text.count('version = "0.0.0"'), 1)

    def test_cargo_toml_needs_its_workspace_version(self):
        for text in ("", '[dependencies]\nversion = "1"\n'):
            with self.assertRaises(s.Refused):
                s.workspace(text, "1.0.0")

    def test_a_lock_file_or_an_api_file_at_another_version_is_refused(self):
        for name, old, new in (("fuzz/Cargo.lock", 'version = "1.0.0"', 'version = "0.9.0"'),
                               (s.OPENAPI, '"version": "1.0.0"', '"version": "0.9.0"')):
            with self.subTest(name), tempfile.TemporaryDirectory() as d:
                for file, text in (("Cargo.toml", '[workspace.package]\nversion = "1.0.0"\n'), ("Cargo.lock", LOCK),
                                   ("fuzz/Cargo.lock", LOCK), (s.OPENAPI, '{"info": {"version": "1.0.0"}, "paths": {}}')):
                    p = Path(d, file)
                    p.parent.mkdir(parents=True, exist_ok=True)
                    p.write_text(text.replace(old, new) if file == name else text, encoding="utf-8")
                with self.assertRaisesRegex(s.Refused, name):
                    s.changes(Path(d), "1.1.0")

    def test_a_long_line_shows_the_place_it_means(self):
        with tempfile.TemporaryDirectory() as d:
            for top in s.READ:
                p = Path(d, top)
                (p.parent if p.suffix else p).mkdir(parents=True, exist_ok=True)
                if p.suffix:
                    p.write_text("", encoding="utf-8")
            Path(d, "README.md").write_text("x" * 300 + " v0.6.1 here and 0.6.1", encoding="utf-8")
            found = list(s.mentions(Path(d), "0.6.1"))
        self.assertEqual(len(found), 2)
        self.assertIn("v0.6.1 here", found[0])

    def test_the_lines_that_name_a_version(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            for top in s.READ:
                p = root / top
                if p.suffix:
                    p.parent.mkdir(parents=True, exist_ok=True)
                    p.write_text("nothing\n", encoding="utf-8")
                else:
                    p.mkdir(parents=True)
            (root / "README.md").write_text("v0.6.1 is out\n10.6.1\n0.6.10\n0.6.1.2\nuse `:0.6.1`.\nends 0.6.1.\n",
                                            encoding="utf-8")
            (root / "docs/user/revisions.md").write_text("0.6.1\n", encoding="utf-8")
            self.assertEqual([m.split(":")[1] for m in s.mentions(root, "0.6.1")], ["1", "5", "6"])


if __name__ == "__main__":
    unittest.main()
