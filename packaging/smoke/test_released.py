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
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import claims  # noqa: E402
import guide  # noqa: E402
import released  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
LIBRARIES = ROOT / "crates/lodestar/tests/fixtures"
ENTRIES = json.loads((ROOT / "packaging/smoke/released.json").read_text(encoding="utf-8"))
ROWS = released.rows_of(ENTRIES)


class Released(unittest.TestCase):
    def test_the_rows(self):
        self.assertTrue(ROWS)
        for r in ROWS:
            with self.subTest(r.get("version")):
                self.assertEqual(sorted(r), ["image", "library", "msi", "tarball", "version", "zip"])
                self.assertRegex(r["version"], r"\A\d+\.\d+\.\d+\Z")
                self.assertRegex(r["image"], r"\Asha256:[0-9a-f]{64}\Z")
                for file in ("msi", "tarball", "zip"):
                    self.assertRegex(r[file], r"\A[0-9a-f]{64}\Z")
                self.assertRegex(r["library"], r"\Av\d+\Z")
        for e in ENTRIES:
            if e not in ROWS:
                self.assertEqual(sorted(e), ["never_released", "version"])
                self.assertGreater(len(e["never_released"]), 10, "say why it was never released")
        versions = [released.number(e["version"]) for e in ENTRIES]
        self.assertEqual(versions, sorted(set(versions)), "one entry per version, oldest first")
        for key in ("image", "msi", "tarball", "zip", "library"):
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
            self.assertRegex(script, rf"(?m)^{r['library']}\) version={re.escape(r['version'])} sum={r['tarball']} ;;$")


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
        for versions, tag in ((["1.0.0"], "v0.6.0"), ([], "v0.6.0"), (["0.6.1"], "v0.6.1"), (["0.6.1"], "main")):
            with self.subTest(versions=versions, tag=tag), self.assertRaises(ValueError):
                self.starts(versions, tag)

    def test_a_version_never_released_is_no_start(self):
        rows, left_out = released.starts([{"version": "0.5.1"}, {"version": "0.5.2", "never_released": "why"}], "v0.6.0")
        self.assertEqual(([r["version"] for r in rows], left_out), (["0.5.1"], []))


class Forgotten(unittest.TestCase):
    """Every older final tag has an entry."""

    TAGS = ["update-manifest", "v0.5.1", "v0.5.1-rc.4", "v0.6.0", "v0.6.0-rc.1", "v0.6.1"]

    def forgotten(self, versions, tag, tags):
        return released.forgotten([{"version": v} for v in versions], tag, tags)

    def test_todays_tags_all_have_a_row(self):
        for tag in ("v0.6.2", "v0.7.0", "v1.0.0-rc.1", "v1.0.0"):
            self.assertEqual(released.forgotten(ENTRIES, tag, self.TAGS), [])

    def test_a_missing_row_is_named(self):
        have = ["0.5.1", "0.6.0", "0.6.1"]
        for tag, tags, want in (("v1.1.0", ["v1.0.0"], ["1.0.0"]), ("v0.6.3", ["v0.6.2"], ["0.6.2"]),
                                ("v1.1.0-rc.1", ["v1.0.0", "v0.10.0", "v0.9.0"], ["0.9.0", "0.10.0", "1.0.0"])):
            with self.subTest(tag):
                self.assertEqual(self.forgotten(have, tag, self.TAGS + tags), want)

    def test_newer_tags_the_tag_itself_and_pre_releases_need_none(self):
        have = ["0.5.1", "0.6.0", "0.6.1"]
        self.assertEqual(self.forgotten(have, "v0.6.2", self.TAGS + ["v0.6.2", "v1.0.0", "v0.6.2-rc.1"]), [])
        # A pre-release comes before the release of its number.
        self.assertEqual(self.forgotten(["0.5.1", "0.6.0"], "v0.6.1-rc.1", self.TAGS), [])

    def test_a_version_never_released_is_excused(self):
        entries = [{"version": "0.5.1"}, {"version": "0.6.0", "never_released": "why"}, {"version": "0.6.1"}]
        self.assertEqual(released.forgotten(entries, "v0.7.0", self.TAGS), [])

    def test_no_older_tag_means_they_werent_fetched(self):
        for tags in ([], ["v1.0.0"], ["v0.5.1-rc.1"]):
            with self.subTest(tags), self.assertRaises(ValueError):
                self.forgotten(["0.5.1"], "v0.7.0", tags)


class Claims(unittest.TestCase):
    """migrates and reindex say what the update test saw."""

    SEEN = [("0.5.1", True, True), ("0.6.0", True, False), ("0.6.1", False, False)]

    def wrong(self, migrates, reindex, min_from, seen=None):
        meta = {"migrates": migrates, "reindex": reindex, "min_from": min_from}
        return [w.split('"')[1] if '"' in w else w for w in claims.wrong(meta, self.SEEN if seen is None else seen)]

    def test_only_versions_that_may_update_directly_count(self):
        self.assertEqual(self.wrong(True, True, None), [])
        self.assertEqual(self.wrong(True, True, "0.5.1"), [])
        self.assertEqual(self.wrong(True, False, "0.6.0"), [])
        self.assertEqual(self.wrong(False, False, "0.6.1"), [])

    def test_each_wrong_claim_is_named(self):
        self.assertEqual(self.wrong(False, True, None), ["migrates"])
        self.assertEqual(self.wrong(True, False, None), ["reindex"])
        self.assertEqual(self.wrong(True, True, "0.6.1"), ["migrates", "reindex"])

    def test_nothing_to_compare_with_is_no_pass(self):
        for args in ((True, True, "0.7.0"), (False, False, None, [])):
            self.assertEqual(len(self.wrong(*args)), 1)

    def test_min_from_may_be_left_out(self):
        self.assertEqual(claims.wrong({"migrates": True, "reindex": True}, self.SEEN), [])

    def test_the_command(self):
        with tempfile.TemporaryDirectory() as d:
            root, did = Path(d), Path(d, "did.txt")
            (root / "docs/releases").mkdir(parents=True)
            (root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.0.0"\n', encoding="utf-8")

            def run(*tag, lines="0.6.1 yes yes\n"):
                did.write_text(lines, encoding="utf-8")
                with redirect_stdout(StringIO()), redirect_stderr(StringIO()) as err:
                    return claims.main(["claims.py", str(did), *tag], root), err.getvalue()
            self.assertEqual(run(), (0, ""))  # no metadata yet
            with self.assertRaises(FileNotFoundError):
                run("v1.0.0")
            path = root / "docs/releases/v1.0.0.update.json"
            path.write_text('{"migrates": true, "reindex": true}', encoding="utf-8")
            for tag in ((), ("v1.0.0",), ("v1.0.0-rc.1",)):
                self.assertEqual(run(*tag), (0, ""))
                code, said = run(*tag, lines="0.6.1 yes no\n")
                self.assertEqual(code, 1)
                self.assertIn('::error::v1.0.0.update.json: "reindex" is true', said)
            for lines in ("0.6.1 yes\n", "0.6.1 yes maybe\n"):
                with self.assertRaises(SystemExit):
                    run(lines=lines)

    def test_both_update_tests_end_with_it(self):
        """Their last lines, unconditional: `set -e` and Assert make its refusal theirs."""
        def end(name, n):
            return (ROOT / "packaging/smoke" / name).read_text(encoding="utf-8").splitlines()[-n:]
        self.assertEqual(end("upgrade.sh", 1), ['python3 -I "$root/packaging/smoke/claims.py" "$did" ${2:+"$2"}'])
        self.assertIn("\nset -euo pipefail\n", (ROOT / "packaging/smoke/upgrade.sh").read_text(encoding="utf-8"))
        self.assertEqual(end("upgrade.ps1", 3), [
            "Set-Content -Path $file -Value $did -Encoding ascii",
            "& $py.Source -I (Join-Path $PSScriptRoot 'claims.py') $file @(if ($Tag) { $Tag })",
            """Assert ($LASTEXITCODE -eq 0) "the release's metadata doesn't say what the update does\""""])

    def test_what_both_note(self):
        """A saved copy means a changed format; other index folders mean a rebuilt index."""
        sh, ps1 = ((ROOT / "packaging/smoke" / n).read_text(encoding="utf-8") for n in ("upgrade.sh", "upgrade.ps1"))
        self.assertIn('echo "$version $([ -n "$copy" ] && echo yes || echo no) '
                      '$([ "$(indexes)" = "$index" ] && echo no || echo yes)" >>"$did"', sh)
        self.assertIn('$did += "$v $(if ($saved.Count) { \'yes\' } else { \'no\' }) '
                      '$(if ((Get-Indexes) -eq $index) { \'no\' } else { \'yes\' })"', ps1)

    def test_the_releases_out_there(self):
        # 0.6.1's update as the real programs did it (format 26 to 27, one index throughout).
        meta = json.loads((ROOT / "docs/releases/v0.6.1.update.json").read_text(encoding="utf-8"))
        self.assertEqual(claims.wrong(meta, [("0.5.1", True, True), ("0.6.0", True, False)]), [])


class Forms(unittest.TestCase):
    """The Linux service and the portable ZIP, updated from the newest released version."""

    def text(self, name):
        return (ROOT / name).read_text(encoding="utf-8")

    def test_the_release_checks_run_all_four(self):
        steps = self.text(".github/workflows/release.yml")
        for call in ('packaging/smoke/upgrade.sh lodestar:smoke "$TAG"', "packaging/smoke/upgrade.ps1 -Msi $msi",
                     'packaging/smoke/upgrade-service.sh dist/lodestar-$VERSION-${{ matrix.arch }}-linux-musl.tar.gz "$TAG"',
                     'packaging/smoke/upgrade-portable.ps1 -Zip "$PWD/dist/lodestar-$($env:VERSION)-x86_64-windows-portable.zip" '
                     "-Tag $env:TAG"):
            self.assertEqual(steps.count(call), 1, call)

    def test_each_step_runs(self):
        """Neither may be switched off, and only the arm64 tarball, which can't run there, is left out."""
        steps = re.split(r"\n      - ", self.text(".github/workflows/release.yml"))
        for script, conditions in (("upgrade-service.sh", ["matrix.smoke"]), ("upgrade-portable.ps1", [])):
            step = [s for s in steps if f"packaging/smoke/{script}" in s]
            self.assertEqual(len(step), 1, script)
            self.assertEqual(re.findall(r"(?m)^ *if: *(.*)$", step[0]), conditions, script)
            self.assertNotIn("continue-on-error", step[0])

    def test_the_newest_version_is_the_start(self):
        self.assertIn('$(tail -n 1 <<<"$rows")', self.text("packaging/smoke/upgrade-service.sh"))
        self.assertIn("$r = @(Get-Released $Tag)[-1]\n", self.text("packaging/smoke/upgrade-portable.ps1"))

    def test_the_columns_each_script_reads(self):
        row = dict(ROWS[-1])
        with redirect_stdout(StringIO()) as out, mock.patch.object(sys, "argv", ["released.py"]):
            self.assertEqual(released.main(), 0)
        last = out.getvalue().splitlines()[-1].split(" ")
        self.assertEqual(last, [row[k] for k in ("version", "library", "image", "msi", "tarball", "zip")])
        self.assertIn('read -r version library _ _ sum _ <<<"$(tail -n 1 <<<"$rows")"', self.text("packaging/smoke/upgrade-service.sh"))
        self.assertIn("while read -r version library digest _ <&3", self.text("packaging/smoke/upgrade.sh"))
        self.assertIn("$version, $library, $image, $msi, $tarball, $zip = $line -split ' '", self.text("packaging/smoke/shared.ps1"))

    def test_the_guides_commands(self):
        """The service test types what the guide says; a changed guide needs a changed test."""
        guide = self.text("docs/user/04-install-on-windows-and-linux.md")
        test = self.text("packaging/smoke/upgrade-service.sh")
        for command in ("install -m 0755 lodestar /usr/local/bin/lodestar",
                        "install -m 0644 lodestar.service /etc/systemd/system/lodestar.service",
                        "systemctl daemon-reload", "systemctl enable --now lodestar"):
            self.assertIn(f"    sudo {command}\n", guide)
            self.assertIn(f"  as_root {command}", test)
        guide = self.text("docs/user/03-keep-lodestar-safe.md")
        self.assertIn("then run `sudo systemctl restart lodestar`", guide)
        self.assertRegex(test, r'  install_from "\$new" .*\n.*own program"\n  uncounted\n  as_root systemctl restart lodestar \|\| die ')
        self.assertIn("**Windows portable ZIP:** replace everything in its folder except `data`, then start it.", guide)

    def test_the_guides_copy_and_way_back(self):
        """The service test runs these two blocks as they stand on the page."""
        page = self.text("docs/user/03-keep-lodestar-safe.md")
        self.assertIn("sudo systemctl stop lodestar", guide.block(page, "copy"))
        self.assertIn("sudo systemctl stop lodestar", guide.block(page, "back"))
        self.assertNotEqual(guide.block(page, "copy"), guide.block(page, "back"))
        for change in (("COPY=", "FOLDER="), ("/mnt/backup/", "/mnt/disk/"), ("Copy finished", "Done")):
            with self.subTest(change), self.assertRaises(ValueError):
                guide.block(page.replace(*change), "copy")
        third = page + "\n```bash\nCOPY=1\n```\n"
        with self.assertRaises(ValueError):
            guide.block(third, "back")

    def test_the_portable_copy_is_never_killed(self):
        for name in ("upgrade-portable.ps1", "shared.ps1"):
            self.assertNotRegex(self.text(f"packaging/smoke/{name}"), r"(?i)stop-process|taskkill|\.kill\(")
        helper = self.text("packaging/smoke/portable.py")
        self.assertEqual(helper.count("TerminateProcess(launcher"), 1)
        self.assertEqual(len(re.findall(r"TerminateProcess\(", helper)), 1)


if __name__ == "__main__":
    unittest.main()
