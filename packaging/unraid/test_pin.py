#!/usr/bin/env python3
"""Tests for pin.py and the image-tag rules in validate.py (X-aud-unraid-pin).
Run: cd packaging/unraid && python3 -m unittest test_pin
"""
import contextlib
import io
import re
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

import pin
import validate

HERE = Path(__file__).parent
# A pinned template's tag and links, to put back to main's form without pin.py.
PINNED_TAG = re.compile(r"(<Repository>" + re.escape(validate.IMAGE) + r":)[0-9][^<]*(</Repository>)")
PINNED_REF = re.compile(r"/v[0-9][0-9A-Za-z.-]*/")


def main_form(text: str) -> str:
    """A template as main carries it (:latest, links to main), so these tests also pass on a
    release's commit, where the real templates are pinned."""
    return PINNED_REF.sub("/main/", PINNED_TAG.sub(r"\1latest\2", text))


def template(name: str) -> str:
    """The real template, in main's form."""
    return main_form((HERE / name).read_text(encoding="utf-8"))


def cargo(folder: Path, version: str) -> Path:
    path = folder / "Cargo.toml"
    path.write_text(f'[workspace.package]\nversion = "{version}"\nedition = "2024"\n', encoding="utf-8")
    return path


def run(folder: Path, release=None, cargo_toml=None) -> tuple[int, str]:
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        code = validate.main(folder, release=release, cargo=cargo_toml or validate.ROOT_CARGO)
    return code, out.getvalue()


class PinnedTemplates(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        for name in validate.TEMPLATES:
            (self.dir / name).write_text(template(name), encoding="utf-8")

    def tearDown(self):
        self.tmp.cleanup()

    def text(self, name: str) -> str:
        return (self.dir / name).read_text(encoding="utf-8")

    def test_the_real_templates_are_mains_form_or_pinned_to_cargo_tomls_version(self):
        version = validate.workspace_version(validate.ROOT_CARGO)
        for name in validate.TEMPLATES:
            text = (HERE / name).read_text(encoding="utf-8")
            tag = validate.image_tag(ET.fromstring(text))
            refs = {m.group(2) for m in validate.REPO_LINK.finditer(text)}
            if tag == "latest":
                self.assertEqual(refs, {"main"}, name)
            else:
                # A release's commit: pinned to Cargo.toml's version (a candidate's pre-release
                # part aside), with every link on that tag.
                self.assertTrue(validate.is_version(tag or ""), (name, tag))
                self.assertEqual(tag.split("-", 1)[0], version, name)
                self.assertEqual(refs, {f"v{tag}"}, name)
            self.assertEqual(main_form(text), template(name), name)
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(validate.main(HERE), 0, out.getvalue())

    def test_the_checks_pass_on_a_pinned_tree(self):
        toml = cargo(self.dir, "0.6.0")
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(pin.main([], folder=self.dir, cargo=toml), 0, out.getvalue())
        for name in validate.TEMPLATES:
            self.assertIn(f"{name}: ok", out.getvalue())
            self.assertEqual(validate.check(self.dir / name, validate.TEMPLATES[name]), [], name)
        code, out = run(self.dir, "v0.6.0", toml)
        self.assertEqual(code, 0, out)
        self.assertIn("release v0.6.0: ok", out)

    def test_unpin_puts_a_pinned_tree_back_to_mains_form(self):
        pin.pin(self.dir, "1.0.0-rc.1")
        self.assertNotEqual(self.text("lodestar.xml"), template("lodestar.xml"))
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(pin.main(["--unpin"], folder=self.dir, cargo=self.dir / "missing.toml"), 0,
                             out.getvalue())
        for name in validate.TEMPLATES:
            self.assertEqual(self.text(name), template(name), name)
        # Unpinning main's form changes nothing.
        pin.unpin(self.dir)
        for name in validate.TEMPLATES:
            self.assertEqual(self.text(name), template(name), name)

    def test_unpin_writes_nothing_when_one_template_cannot_be_unpinned(self):
        pin.pin(self.dir, "1.0.0")
        before = {n: self.text(n) for n in validate.TEMPLATES}
        broken = before["lodestar-worker.xml"].replace(f"{validate.IMAGE}:1.0.0", "example.org/other:1.0.0")
        (self.dir / "lodestar-worker.xml").write_text(broken, encoding="utf-8")
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(pin.main(["--unpin"], folder=self.dir), 1)
        self.assertEqual(self.text("lodestar.xml"), before["lodestar.xml"])

    def test_pin_refuses_other_arguments(self):
        for argv in (["--unpin", "1.0.0"], ["--pin"], ["1.0.0", "1.0.1"], ["-1.0.0"]):
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(pin.main(argv, folder=self.dir), 2, argv)

    def test_a_pin_below_a_templates_minimum_is_refused(self):
        # The worker template needs v0.6 or newer (TEMPLATES "requires").
        for version in ("0.5.1", "0.5.99-rc.1"):
            pin.pin(self.dir, version)
            errors = validate.check(self.dir / "lodestar-worker.xml", validate.TEMPLATES["lodestar-worker.xml"])
            self.assertIn(f"pins {version}, but this template needs Lodestar v0.6 or newer (TEMPLATES 'requires'); "
                          "pin a release that has it, or change the template", errors)
            self.assertEqual(validate.check(self.dir / "lodestar.xml", validate.TEMPLATES["lodestar.xml"]), [])
            code, out = run(self.dir, f"v{version}", cargo(self.dir, "0.5.1" if "rc" not in version else "0.5.99"))
            self.assertEqual(code, 1, out)
            self.assertIn("lodestar-worker.xml: FAIL", out)
        # Its minimum, a candidate of it, and anything newer are fine.
        for version in ("0.6.0-rc.1", "0.6.0", "0.6.3", "1.0.0"):
            pin.pin(self.dir, version)
            self.assertEqual(
                validate.check(self.dir / "lodestar-worker.xml", validate.TEMPLATES["lodestar-worker.xml"]), [],
                version)

    def test_a_templates_minimum_must_be_vmajor_minor(self):
        self.assertEqual(validate.minimum({"requires": "v0.6"}), (0, 6, 0))
        self.assertIsNone(validate.minimum({}))
        for bad in ("0.6", "v0.6+", "v0.6.0", "v06", "v0.06"):
            with self.assertRaises(ValueError, msg=bad):
                validate.minimum({"requires": bad})

    def test_versions_are_strict_semver_as_release_yml_checks_them(self):
        for good in ("0.6.0", "1.0.0-rc.1", "1.0.0-rc.10", "1.0.0-0", "1.0.0-alpha-1.x"):
            self.assertTrue(validate.is_version(good), good)
        for bad in ("1.0", "01.0.0", "1.0.0-", "1.0.0-rc..1", "1.0.0-.rc", "1.0.0-rc.", "1.0.0-01",
                    "1.0.0-rc.01", "1.0.0+build", "1.0.0\n", "1.0.0-r\u00e9", "1.0.\u0661", "latest",
                    "1.0.0-" + "a" * 64):
            self.assertFalse(validate.is_version(bad), bad)

    def test_pin_sets_the_image_tag_and_every_link_to_the_release(self):
        pin.pin(self.dir, "1.0.0")
        for name in validate.TEMPLATES:
            text = self.text(name)
            self.assertIn(f"<Repository>{validate.IMAGE}:1.0.0</Repository>", text, name)
            self.assertNotIn(":latest", text, name)
            self.assertNotIn("/main/", text, name)
            self.assertIn(f"<TemplateURL>https://github.com/dvortsis/lodestar-v2/raw/v1.0.0/packaging/unraid/"
                          f"{name}</TemplateURL>", text, name)
            self.assertIn("<Icon>https://raw.githubusercontent.com/dvortsis/lodestar-v2/v1.0.0/packaging/icons/"
                          "lodestar-256.png</Icon>", text, name)
            # Only the tag and the links change.
            unpinned = text.replace(":1.0.0<", ":latest<").replace("/v1.0.0/", "/main/")
            self.assertEqual(unpinned, template(name), name)
        self.assertIn("/blob/v1.0.0/docs/operations.md", self.text("lodestar.xml"))
        code, out = run(self.dir, "v1.0.0", cargo(self.dir, "1.0.0"))
        self.assertEqual(code, 0, out)
        self.assertIn("release v1.0.0: ok", out)

    def test_pin_defaults_to_cargo_tomls_version_and_validates(self):
        toml = cargo(self.dir, "1.2.3")
        with contextlib.redirect_stdout(io.StringIO()) as out:
            code = pin.main([], folder=self.dir, cargo=toml)
        self.assertEqual(code, 0, out.getvalue())
        self.assertIn(f"{validate.IMAGE}:1.2.3<", self.text("lodestar-worker.xml"))

    def test_a_pinned_release_branch_can_be_pinned_again(self):
        pin.pin(self.dir, "v1.0.0")
        pin.pin(self.dir, "1.0.1")
        self.assertEqual(run(self.dir, "v1.0.1", cargo(self.dir, "1.0.1"))[0], 0)
        self.assertNotIn("1.0.0", self.text("lodestar.xml"))

    def test_pin_refuses_a_bad_version_and_writes_nothing(self):
        before = {n: self.text(n) for n in validate.TEMPLATES}
        for bad in ("latest", "1.0", "01.0.0", "1.0.0-", "nightly", "1.0.0 "):
            with self.assertRaises(ValueError, msg=bad):
                pin.pin(self.dir, bad)
        self.assertEqual({n: self.text(n) for n in validate.TEMPLATES}, before)

    def test_pin_writes_nothing_when_one_template_cannot_be_pinned(self):
        before = {n: self.text(n) for n in validate.TEMPLATES}
        broken = before["lodestar-worker.xml"].replace(f"{validate.IMAGE}:latest", "example.org/other:latest")
        (self.dir / "lodestar-worker.xml").write_text(broken, encoding="utf-8")
        with self.assertRaises(ValueError):
            pin.pin(self.dir, "1.0.0")
        self.assertEqual(self.text("lodestar.xml"), before["lodestar.xml"])
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(pin.main(["1.0.0"], folder=self.dir, cargo=cargo(self.dir, "1.0.0")), 1)

    def test_a_release_refuses_templates_that_pull_latest(self):
        code, out = run(self.dir, "v1.0.0", cargo(self.dir, "1.0.0"))
        self.assertEqual(code, 1)
        for name in validate.TEMPLATES:
            self.assertIn(f"{name}: pulls {validate.IMAGE}:latest, but release v1.0.0 must pin 1.0.0", out)
        self.assertIn("release v1.0.0: FAIL", out)

    def test_a_release_refuses_templates_pinned_to_another_release(self):
        pin.pin(self.dir, "1.0.0")
        code, out = run(self.dir, "v1.0.1", cargo(self.dir, "1.0.0"))
        self.assertEqual(code, 1)
        self.assertIn("lodestar.xml: pulls ghcr.io/dvortsis/lodestar-v2:1.0.0, but release v1.0.1 must pin 1.0.1",
                      out)

    def test_a_release_candidate_may_ship_its_own_or_its_final_version(self):
        toml = cargo(self.dir, "1.0.0")
        for pinned in ("1.0.0", "1.0.0-rc.1"):
            pin.pin(self.dir, pinned)
            self.assertEqual(run(self.dir, "v1.0.0-rc.1", toml)[0], 0, pinned)
        pin.pin(self.dir, "1.0.0-rc.2")
        self.assertEqual(run(self.dir, "v1.0.0-rc.1", toml)[0], 1)
        # The final tag needs the final version, not a candidate's.
        pin.pin(self.dir, "1.0.0-rc.1")
        self.assertEqual(run(self.dir, "v1.0.0", toml)[0], 1)

    def test_a_release_with_a_template_that_fails_its_checks_fails(self):
        pin.pin(self.dir, "1.0.0")
        text = self.text("lodestar.xml").replace("--stop-timeout=60", "")
        (self.dir / "lodestar.xml").write_text(text, encoding="utf-8")
        code, out = run(self.dir, "v1.0.0", cargo(self.dir, "1.0.0"))
        self.assertEqual(code, 1)
        self.assertIn("release v1.0.0: FAIL", out)

    def test_a_bad_release_argument_is_refused(self):
        pin.pin(self.dir, "1.0.0")
        for bad in ("1.0.0", "v1.0", "vlatest", ""):
            code, out = run(self.dir, bad, cargo(self.dir, "1.0.0"))
            self.assertEqual(code, 1, bad)
            self.assertIn("is not vMAJOR.MINOR.PATCH[-prerelease]", out, bad)

    def test_a_pin_must_match_cargo_tomls_version(self):
        pin.pin(self.dir, "1.0.0")
        code, out = run(self.dir, None, cargo(self.dir, "0.5.0"))
        self.assertEqual(code, 1)
        self.assertIn("the templates pin 1.0.0, but Cargo.toml's version is 0.5.0", out)
        code, out = run(self.dir, None, self.dir / "missing.toml")
        self.assertEqual(code, 1)
        self.assertIn("no version was found in missing.toml", out)
        # Main's :latest doesn't depend on it.
        pin.unpin(self.dir)
        self.assertEqual(run(self.dir, None, self.dir / "missing.toml")[0], 0)

    def test_templates_pinned_to_different_versions_are_refused(self):
        pin.pin(self.dir, "1.0.0")
        (self.dir / "lodestar-worker.xml").write_text(template("lodestar-worker.xml"), encoding="utf-8")
        code, out = run(self.dir, None, cargo(self.dir, "1.0.0"))
        self.assertEqual(code, 1)
        self.assertIn("the templates pull different image tags", out)

    def test_a_link_left_on_main_in_a_pinned_template_is_refused(self):
        pin.pin(self.dir, "1.0.0")
        text = self.text("lodestar.xml").replace("/blob/v1.0.0/docs/", "/blob/main/docs/")
        self.assertNotEqual(text, self.text("lodestar.xml"))
        errors = validate.check(self.write("lodestar.xml", text), validate.TEMPLATES["lodestar.xml"])
        self.assertIn("links 'main', but the image tag is '1.0.0': every link into the repository must use "
                      "'v1.0.0'", errors[0])

    def test_a_pinned_link_in_a_main_template_is_refused(self):
        icon = "raw.githubusercontent.com/dvortsis/lodestar-v2/"
        text = self.text("lodestar-gluetun.xml").replace(icon + "main/", icon + "v0.5.1/")
        errors = validate.check(self.write("lodestar-gluetun.xml", text), validate.TEMPLATES["lodestar-gluetun.xml"])
        self.assertTrue(any("links 'v0.5.1', but the image tag is 'latest'" in e for e in errors), errors)

    def test_template_url_must_be_the_templates_own_file(self):
        text = self.text("lodestar-gluetun.xml").replace("packaging/unraid/lodestar-gluetun.xml</TemplateURL>",
                                                         "packaging/unraid/lodestar.xml</TemplateURL>")
        errors = validate.check(self.write("lodestar-gluetun.xml", text), validate.TEMPLATES["lodestar-gluetun.xml"])
        self.assertIn("<TemplateURL> must be https://github.com/dvortsis/lodestar-v2/raw/main/packaging/unraid/"
                      "lodestar-gluetun.xml", errors)

    def test_other_image_tags_are_refused(self):
        for repo in (f"{validate.IMAGE}:nightly", f"{validate.IMAGE}:1.0", f"{validate.IMAGE}",
                     f"{validate.IMAGE}:1.0.0@sha256:00", "example.org/lodestar:1.0.0"):
            text = re.sub(r"<Repository>[^<]*</Repository>", f"<Repository>{repo}</Repository>",
                          self.text("lodestar.xml"))
            errors = validate.check(self.write("lodestar.xml", text), validate.TEMPLATES["lodestar.xml"])
            self.assertTrue(any(e.startswith("<Repository> must be") for e in errors), (repo, errors))

    def write(self, name: str, text: str) -> Path:
        path = self.dir / name
        path.write_text(text, encoding="utf-8")
        return path


if __name__ == "__main__":
    unittest.main()
