#!/usr/bin/env python3
"""Tests for publish_release.py (docs/owner-decisions.md §2.130), against a
made-up GitHub. Usage: python3 -I .github/scripts/test_publish_release.py"""

import contextlib
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

PATH = Path(__file__).resolve().parent / "publish_release.py"
SPEC = importlib.util.spec_from_file_location("publish_release", PATH)
pr = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(pr)

BOT = {"login": "github-actions[bot]"}
SHA = "a" * 40
TAG = "v1.2.3"
TEXT = "---\ntitle: x\n---\n\n# Lodestar v1.2.3\n\n## Summary\n\nUpdate today.\n"
BODY = "## Summary\n\nUpdate today."
ENV = {"GITHUB_ACTIONS": "true", "GITHUB_REPOSITORY": "dvortsis/lodestar-v2", "GITHUB_EVENT_NAME": "push",
       "GITHUB_REF": f"refs/tags/{TAG}", "GITHUB_ACTOR": "dvortsis", "GITHUB_SHA": SHA}
MSI, WEB = "lodestar-1.2.3-x86_64.msi", "lodestar-1.2.3-web-ui.cdx.json"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def package(name, data):
    return {name: data, f"{name}.sha256": f"{digest(data)}  {name}\n".encode()}


class FakeGitHub:
    """One draft with this run's files. `hooks` run before a call by its path."""

    def __init__(self):
        self.files = {**package(MSI, b"msi"), **package(WEB, b"{}")}
        self.release = {"id": 7, "tag_name": TAG, "name": "Lodestar 1.2.3", "draft": True, "prerelease": False,
                        "author": BOT, "body": BODY.replace("\n", "\r\n")}
        self.others = [{"tag_name": "v1.2.2", "draft": False, "prerelease": False},
                       {"tag_name": "v1.10.0", "draft": True, "prerelease": False},
                       {"tag_name": "v1.3.0-rc.1", "draft": False, "prerelease": True},
                       {"tag_name": "v1.4.0", "draft": False, "prerelease": True},
                       {"tag_name": "update-manifest", "draft": False, "prerelease": True}]
        self.sha, self.latest = SHA, None
        self.uploads = dict(self.files)
        self.uploads["SHA256SUMS"] = "".join(
            f"{digest(d)}  {n}\n" for n, d in sorted(self.files.items()) if not n.endswith(".sha256")).encode()
        self.uploads["SHA256SUMS.minisig"] = b"good"
        self.change = {}     # name -> fields of its asset
        self.writes, self.hooks, self.calls = [], [], []

    def assets(self):
        out = []
        for i, (name, data) in enumerate(self.uploads.items()):
            out.append({"name": name, "id": 100 + i, "size": len(data), "state": "uploaded", "uploader": BOT,
                        "updated_at": "2026-12-24T00:00:00Z", "digest": f"sha256:{digest(data)}"}
                       | self.change.get(name, {}))
        return out

    def __call__(self, path, *args, data=None):
        path = path.removeprefix(pr.REPO)
        self.calls.append(path)
        for when, do in self.hooks:
            if when(path, args):
                do(self)
        if "-X" in args:
            assert (path, args) == ("/releases/7", ("-X", "PATCH", "--input", "-")), (path, args)
            self.writes.append(json.loads(data))
            self.release.update(json.loads(data))
            if self.latest is None:
                self.latest = TAG if self.release["make_latest"] == "true" else "v9.9.9"
            return json.dumps(self.release).encode()
        if path == "/releases/latest":
            return json.dumps({"tag_name": self.latest}).encode()
        if path == "/releases/7":
            return json.dumps(self.release).encode()
        if path.startswith("/releases/7/assets?"):
            return json.dumps(self.assets()).encode()
        if m := re.fullmatch(r"/releases/assets/(\d+)", path):
            assert args == ("-H", "Accept: application/octet-stream"), args
            return list(self.uploads.values())[int(m[1]) - 100]
        if path.startswith("/releases?"):
            return json.dumps([*self.others, self.release]).encode()
        if path == f"/commits/refs/tags/{TAG}":
            return json.dumps({"sha": self.sha}).encode()
        raise pr.Refused(f"unexpected {path}")


def patching(path, args):
    return "-X" in args


class Case(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.notes = self.tmp / "notes"
        self.notes.mkdir()
        (self.notes / f"{TAG}.md").write_text(TEXT, encoding="utf-8")
        self.reset()

    def reset(self):
        self.hub, self.env, self.comment, self.waits = FakeGitHub(), dict(ENV), f"Lodestar {TAG} SHA256SUMS", []
        self.artifacts = self.tmp / "artifacts"
        shutil.rmtree(self.artifacts, ignore_errors=True)
        for name, data in self.hub.files.items():
            folder = self.artifacts / ("package-windows" if "msi" in name else "package-sbom-web")
            folder.mkdir(parents=True, exist_ok=True)
            (folder / name).write_bytes(data)

    def verify(self, pub, sums, signature):
        self.assertEqual(str(pub), "key.pub")
        pr.need(signature == b"good", "it doesn't verify.")
        return self.comment

    def run_it(self, *argv):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            code = pr.main(list(argv), self.hub, self.verify, self.env, self.waits.append)
        return code, out.getvalue()

    def go(self, tag=TAG):
        return self.run_it("publish", "--dir", str(self.notes), "--files", str(self.artifacts), "--pub", "key.pub",
                           "--", tag)

    def refused(self, why, tag=TAG, writes=0):
        code, out = self.go(tag)
        self.assertEqual(code, 1, out)
        self.assertIn(why, out)
        self.assertEqual(len(self.hub.writes), writes)
        return out


class Publish(Case):
    def test_publishes_the_checked_draft(self):
        # Neither a draft nor a pre-release of a higher version keeps it from being the latest.
        code, out = self.go()
        self.assertEqual((code, out), (0, f"{TAG} is published, as the latest release.\n"))
        # Its text, name and files aren't sent: only that it's published.
        self.assertEqual(self.hub.writes, [{"draft": False, "prerelease": False, "make_latest": "true"}])

    def test_every_file_is_read_before_anything_is_written(self):
        seen = []
        self.hub.hooks.append((patching, lambda h: seen.extend(h.calls)))
        self.go()
        for i in range(len(self.hub.uploads)):
            self.assertIn(f"/releases/assets/{100 + i}", seen)

    def test_an_older_line_doesnt_become_the_latest(self):
        self.hub.others.append({"tag_name": "v1.10.1", "draft": False, "prerelease": False})
        code, out = self.go()
        self.assertEqual(code, 0, out)
        self.assertIn("A higher version stays the latest", out)
        self.assertEqual(self.hub.writes[0]["make_latest"], "false")

    def test_only_the_owners_release_run_of_this_tag(self):
        for key, value in (("GITHUB_ACTIONS", "false"), ("GITHUB_REPOSITORY", "a/b"), ("GITHUB_REF", "refs/tags/v1.2.4"),
                           ("GITHUB_REF", "refs/heads/v1.2.3"), ("GITHUB_EVENT_NAME", "workflow_dispatch")):
            with self.subTest(key=key, value=value):
                self.reset()
                self.env[key] = value
                self.refused("only the release run")
        self.reset()
        self.env["GITHUB_ACTOR"] = "someone"
        self.refused("the owner didn't start")
        self.reset()
        self.env.clear()
        self.refused("only the release run")
        self.assertEqual(self.hub.calls, [])

    def test_the_tag(self):
        for tag in ("v1.2.3-rc.1", "1.2.3", "v1.2", "v01.2.3", "v1.2.3\n", "update-manifest", "v1.2.3+x"):
            with self.subTest(tag):
                self.refused("must look like", tag)
        self.hub.sha = "b" * 40
        self.refused("doesn't name this run's commit")

    def test_the_release(self):
        for key, value, why in (("prerelease", True, "pre-release"), ("name", "Lodestar 1.2.3-rc.1", "isn't called"),
                                ("author", {"login": "dvortsis"}, "didn't make"), ("tag_name", "v1.2.4", "0 releases")):
            with self.subTest(key):
                self.reset()
                self.hub.release[key] = value
                self.refused(why)
        self.reset()
        self.hub.others.append(dict(self.hub.release))
        self.refused("2 releases")

    def test_a_text_edited_by_hand_is_left_and_named(self):
        for body in ("## Summary\n\nUpdate now.", "", None):
            with self.subTest(body):
                self.reset()
                self.hub.release["body"] = body
                out = self.refused("it was edited")
                self.assertIn("re-run the job 'draft GitHub release'", out)
                self.assertIn("each asks for the owner's approval again", out)
                self.assertEqual(self.hub.release["body"], body)

    def test_the_files_are_this_runs(self):
        def drop(name):
            return lambda: self.hub.uploads.pop(name)

        def put(name, data):
            return lambda: self.hub.uploads.update({name: data})

        def asset(name, **fields):
            return lambda: self.hub.change.update({name: fields})

        sums = self.hub.uploads["SHA256SUMS"]
        for what, do, why in (
                ("missing", drop(MSI), "aren't this run's"), ("no checksum file", drop(f"{MSI}.sha256"), "aren't this run's"),
                ("no list", drop("SHA256SUMS"), "aren't this run's"),
                ("unsigned", drop("SHA256SUMS.minisig"), "aren't this run's"),
                ("one more", put("lodestar-1.2.3-extra.zip", b"x"), "['lodestar-1.2.3-extra.zip']. Look at how"),
                ("one more, what to do", put("lodestar-1.2.3-extra.zip", b"x"), "delete them from it on GitHub"),
                ("missing, what to do", drop(MSI), "re-run the job 'draft GitHub release'"),
                ("another file", put(MSI, b"evil"), f"{MSI} isn't the file this run built"),
                ("another checksum file", put(f"{WEB}.sha256", b"x"), "isn't the file this run built"),
                ("half uploaded", asset(MSI, state="starter"), "isn't fully uploaded"),
                ("empty", asset(MSI, size=0), "isn't fully uploaded"),
                ("by someone", asset(MSI, uploader={"login": "dvortsis"}), "didn't upload"),
                ("a line less", put("SHA256SUMS", sums.split(b"\n", 1)[1]), "doesn't list exactly"),
                ("a line twice", put("SHA256SUMS", sums + sums.split(b"\n", 1)[0] + b"\n"), "doesn't list exactly"),
                ("another sum", put("SHA256SUMS", sums.replace(sums[:4], b"0000", 1)), "doesn't list exactly"),
                ("no list at all", put("SHA256SUMS", b"hello\n"), "isn't a checksum"),
                ("not text", put("SHA256SUMS", b"\xff\n"), "isn't a checksum"),
                ("a bad signature", put("SHA256SUMS.minisig", b"bad"), "doesn't verify")):
            with self.subTest(what):
                self.reset()
                do()
                self.refused(why)
        self.reset()
        self.comment = "Lodestar v1.2.2 SHA256SUMS"
        self.refused("signed, but not for v1.2.3")

    def test_a_file_named_like_a_workflow_command_stays_text(self):
        self.hub.uploads["x\n::add-mask::y"] = b"x"
        out = self.refused("aren't this run's")
        self.assertEqual(len(out.splitlines()), 1)

    def test_what_github_says_cant_start_a_workflow_command(self):
        def broken(path, *args, data=None):
            raise pr.Refused("no\r\n::add-mask::x\x1b[2J é")

        self.hub = broken
        code, out = self.go()
        self.assertEqual((code, out), (1, "::error::no??::add-mask::x?[2J ?\n"))

    def test_this_runs_files(self):
        def link():
            (self.artifacts / "package-windows" / "x").symlink_to(self.artifacts / "package-windows" / MSI)

        for what, do, why in (
                ("a loose file", lambda: (self.artifacts / "x").write_bytes(b"x"), "holds something else"),
                ("a folder", lambda: (self.artifacts / "package-windows" / "x").mkdir(), "other than files"),
                ("a link", link, "other than files"),
                ("one name twice", lambda: (self.artifacts / "package-sbom-web" / MSI).write_bytes(b"msi"), "one name"),
                ("its own list", lambda: (self.artifacts / "package-windows" / "SHA256SUMS").write_bytes(b"x"), "one name"),
                ("nothing", lambda: [shutil.rmtree(p) for p in self.artifacts.iterdir()], "no packages")):
            with self.subTest(what):
                self.reset()
                do()
                self.refused(why)
                self.assertEqual(self.hub.calls, [])

    def test_a_change_during_the_check(self):
        sums_read = (lambda path, args: path.startswith("/releases/assets/"))
        for do, why in ((lambda h: h.change.update({MSI: {"id": 999}}), "a file on the draft changed"),
                        (lambda h: h.change.update({MSI: {"updated_at": "later"}}), "a file on the draft changed"),
                        (lambda h: h.change.update({MSI: {"digest": "sha256:0"}}), "a file on the draft changed"),
                        (lambda h: h.release.update(body="x"), "the draft changed"),
                        (lambda h: h.release.update(draft=False), "the draft changed"),
                        (lambda h: h.release.update(tag_name="v1.2.4"), "the draft changed")):
            self.reset()
            self.hub.hooks.append((sums_read, do))
            self.refused(why)
        # The tag is asked for again last, right before the write.
        self.reset()
        self.hub.hooks.append((sums_read, lambda h: setattr(h, "sha", "b" * 40)))
        self.refused("doesn't name this run's commit")
        self.reset()
        self.hub.hooks.append((patching, lambda h: self.assertEqual(h.calls[-2], f"/commits/refs/tags/{TAG}")))
        self.assertEqual(self.go()[0], 0)

    def test_a_change_at_the_moment_of_publishing_is_reported(self):
        for do in (lambda h: h.change.update({MSI: {"digest": "sha256:0"}}), lambda h: h.release.update(body="x")):
            self.reset()
            self.hub.hooks.append((patching, do))
            self.refused("compare it with this run", writes=1)

    def test_a_lost_answer(self):
        real = self.hub

        class Lossy:
            """The write arrives, or not; its answer never does."""
            def __init__(self, arrives):
                self.arrives = arrives

            def __call__(self, path, *args, data=None):
                if "-X" in args:
                    if self.arrives:
                        real(path, *args, data=data)
                    raise pr.Refused("the connection was cut")
                return real(path, *args, data=data)

        self.hub = Lossy(True)
        self.assertEqual(self.go()[0], 0)
        self.assertEqual(len(real.writes), 1)
        self.reset()
        real = self.hub
        self.hub = Lossy(False)
        code, out = self.go()
        self.assertEqual((code, real.writes), (1, []), out)
        self.assertIn("the connection was cut", out)

    def flaky(self, fails, when=lambda path, args: "-X" not in args):
        """The made-up GitHub, whose calls that match fail `fails` times each."""
        real, seen = self.hub, {}

        def api(path, *args, data=None):
            if when(path, args):
                seen[path] = seen.get(path, 0) + 1
                if seen[path] <= fails:
                    raise pr.Refused("unexpected EOF")
            return real(path, *args, data=data)

        self.hub = api
        return real

    def test_a_read_is_tried_again(self):
        real = self.flaky(3, lambda path, args: "-X" not in args and "latest" not in path)
        code, out = self.go()
        self.assertEqual((code, len(real.writes)), (0, 1), out)
        self.assertEqual(self.waits[:3], [2, 5, 10])
        self.reset()
        real = self.flaky(4)
        self.assertEqual((self.go()[0], real.writes), (1, []))

    def test_the_write_is_never_tried_again(self):
        tries = []
        self.flaky(9, lambda path, args: "-X" in args and not tries.append(path))
        code, out = self.go()
        self.assertEqual((code, len(tries)), (1, 1))
        self.assertIn("unexpected EOF", out)
        self.assertIn("is still a draft: re-run this job", out)

    def test_no_answer_after_the_write(self):
        real = self.hub
        self.flaky(9, lambda path, args: "-X" not in args and bool(real.writes) and "latest" not in path)
        code, out = self.go()
        self.assertEqual((code, len(real.writes)), (1, 1))
        self.assertIn("may already be published: re-run this job", out)
        # Not knowing whether it's the latest yet doesn't fail the job.
        self.reset()
        self.flaky(9, lambda path, args: "latest" in path)
        code, out = self.go()
        self.assertEqual(code, 0, out)
        self.assertIn("look at the releases page", out)

    def test_github_answers_but_it_stays_a_draft(self):
        self.hub.hooks.append((lambda path, args: path == "/releases/7", lambda h: h.release.update(draft=True)))
        self.refused("still a draft", writes=1)
        self.assertEqual(self.waits, [0, 2, 5])

    def test_latest_shows_late_or_not_yet(self):
        self.hub.latest = "v1.2.2"
        self.hub.hooks.append((lambda p, a: p == "/releases/latest" and h_calls(self.hub) == 3,
                               lambda h: setattr(h, "latest", TAG)))
        self.assertIn("as the latest release", self.go()[1])
        self.reset()
        self.hub.latest = "v1.2.2"
        code, out = self.go()
        self.assertEqual(code, 0)
        self.assertIn("doesn't show it as the latest release yet", out)

    def test_a_rerun_after_publishing_changes_nothing(self):
        self.go()
        self.hub.writes.clear()
        self.assertEqual(self.go(), (0, f"{TAG} was already published, with this run's files; nothing was changed.\n"))
        # A text corrected on GitHub since is left alone; other files aren't accepted.
        self.hub.release["body"] = "corrected"
        self.assertEqual(self.go()[0], 0)
        self.assertEqual((self.hub.writes, self.hub.release["body"]), ([], "corrected"))
        self.hub.uploads[MSI] = b"evil"
        self.refused("isn't the file this run built")

    def test_the_file_list_is_read_to_its_end(self):
        asked = []

        def api(path):
            asked.append(path)
            return json.dumps([0] * (100 if path.endswith("page=1") else 3))

        self.assertEqual(len(pr.pages(api, "x")), 103)
        self.assertEqual(asked, ["x?per_page=100&page=1", "x?per_page=100&page=2"])


def h_calls(hub):
    return hub.calls.count("/releases/latest")


class Text(Case):
    def text(self, tag=TAG):
        return self.run_it("text", "--dir", str(self.notes), "--", tag)

    def test_prints_the_text(self):
        self.assertEqual(self.text(), (0, BODY + "\n"))
        self.assertEqual(self.hub.calls, [])

    def test_refuses_a_text_that_cant_go_out(self):
        path = self.notes / f"{TAG}.md"
        for text, why in ((TEXT.replace("---\n", "", 1), "front matter"), (TEXT.replace("v1.2.3", "v1.2.30"), "title"),
                          (TEXT.replace("v1.2.3", "v11.2.3"), "title"), (TEXT.replace("## Summary", "Hello"), "section"),
                          (TEXT + "é" * pr.MAX_NOTES, "16 KiB"), ("", "front matter")):
            with self.subTest(why):
                path.write_text(text, encoding="utf-8")
                code, out = self.text()
                self.assertEqual(code, 1)
                self.assertIn(why, out)
                self.refused(why)
        path.write_bytes(TEXT.encode() + b"\xff")
        self.assertIn("UTF-8", self.text()[1])
        path.unlink()
        self.assertIn("the tagged commit needs it", self.text()[1])
        self.assertIn("must look like", self.text("v1.2.3-rc.1")[1])

    def test_other_arguments_are_refused(self):
        for argv in ([], [TAG], [TAG, "--publish"], ["publish", TAG], ["text", TAG]):
            with self.subTest(argv), self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                pr.main(argv, self.hub, self.verify, self.env)
        self.assertEqual(self.hub.calls, [])


class Gh(unittest.TestCase):
    """The call to `gh` itself."""

    def test_its_answer_its_refusal_and_its_silence(self):
        with mock.patch.object(pr.subprocess, "run") as run:
            run.return_value = subprocess.CompletedProcess([], 0, b"yes", b"")
            self.assertEqual(pr.gh("x", "-X", "PATCH", data=b"d"), b"yes")
            self.assertEqual((run.call_args.args[0], run.call_args.kwargs["input"], run.call_args.kwargs["timeout"]),
                             (["gh", "api", "x", "-X", "PATCH"], b"d", 120))
            run.return_value = subprocess.CompletedProcess([], 1, b"", b"no\n")
            with self.assertRaisesRegex(pr.Refused, "^GitHub refused x: no$"):
                pr.gh("x")
            run.side_effect = subprocess.TimeoutExpired([], 120)
            with self.assertRaisesRegex(pr.Refused, "didn't answer x within 2 minutes"):
                pr.gh("x")


# ci.yml sets REQUIRE_MINISIGN where it installs minisign: there these must run.
@unittest.skipUnless(shutil.which("minisign") or os.environ.get("REQUIRE_MINISIGN"), "minisign isn't installed")
class Minisign(Case):
    """The signature check with the real minisign and a throwaway key."""

    def test_the_real_program(self):
        pub, key, other = self.tmp / "a.pub", self.tmp / "a.key", self.tmp / "b.pub"
        for p, k in ((pub, key), (other, self.tmp / "b.key")):
            subprocess.run(["minisign", "-G", "-W", "-f", "-p", p, "-s", k], check=True, capture_output=True)
        sums, sig = self.tmp / "SHA256SUMS", self.tmp / "SHA256SUMS.minisig"
        sums.write_bytes(b"x\n")
        subprocess.run(["minisign", "-S", "-s", key, "-t", self.comment, "-m", sums, "-x", sig], check=True,
                       capture_output=True)
        self.assertEqual(pr.minisign(pub, b"x\n", sig.read_bytes()), self.comment)
        for args in ((other, b"x\n", sig.read_bytes()), (pub, b"y\n", sig.read_bytes()),
                     (pub, b"x\n", sig.read_bytes().replace(b"v1.2.3", b"v1.2.4")), (pub, b"x\n", b"")):
            with self.assertRaises(pr.Refused):
                pr.minisign(*args)


if __name__ == "__main__":
    unittest.main()
