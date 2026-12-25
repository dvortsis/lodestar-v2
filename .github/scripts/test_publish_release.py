#!/usr/bin/env python3
"""Tests for publish_release.py (docs/owner-decisions.md §2.130), against a
made-up GitHub. Usage: python3 -I .github/scripts/test_publish_release.py"""

import contextlib
import importlib.util
import io
import json
import os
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
TEXT = "---\ntitle: x\n---\n\n# Lodestar v1.2.3\n\n## Summary\n\nUpdate today.\n"


class FakeGitHub:
    def __init__(self):
        self.draft = {"id": 7, "tag_name": "v1.2.3", "name": "Lodestar 1.2.3", "draft": True, "prerelease": False,
                      "author": BOT, "body": "Draft.", "html_url": "https://example.com/r"}
        self.others = [{"tag_name": "v1.2.2", "draft": False, "prerelease": False},
                       {"tag_name": "v1.3.0-rc.1", "draft": True, "prerelease": True},
                       {"tag_name": "update-manifest", "draft": False, "prerelease": True}]
        self.runs = [{"id": 5, "head_branch": "v1.2.3", "head_sha": SHA, "actor": {"login": "dvortsis"}},
                     {"id": 4, "head_branch": "v1.2.3-rc.1", "head_sha": SHA, "actor": {"login": "dvortsis"}}]
        self.jobs = [{"name": "publish (amd64 + arm64)", "status": "completed", "conclusion": "success"},
                     {"name": "draft GitHub release", "status": "completed", "conclusion": "success"},
                     {"name": "arm64 needed", "status": "completed", "conclusion": "skipped"},
                     {"name": "update manifest", "status": "waiting", "conclusion": None}]
        self.assets = [{"name": n, "state": "uploaded", "size": 9, "uploader": BOT} for n in (
            "lodestar-1.2.3-x86_64.msi", "lodestar-1.2.3-x86_64.msi.sha256", "SHA256SUMS", "SHA256SUMS.minisig")]
        self.text = TEXT
        self.writes = []
        self.answer = {}

    def __call__(self, path, *args, data=None):
        if "-X" in args:
            self.writes.append((path, args, json.loads(data)))
            self.draft.update(json.loads(data))
            return json.dumps(self.draft | self.answer)
        path = path.removeprefix(pr.REPO)
        if path == "/releases/latest":
            return json.dumps(self.draft)
        if path.startswith("/releases/7/assets"):
            return json.dumps(self.assets)
        if path.startswith("/releases?"):
            return json.dumps([self.draft, *self.others])
        if path == "/commits/refs/tags/v1.2.3":
            return json.dumps({"sha": SHA})
        if path.startswith("/actions/workflows/release.yml/runs?event=push&head_sha=" + SHA):
            return json.dumps({"workflow_runs": self.runs})
        if path.startswith("/actions/runs/5/jobs?filter=latest"):
            return json.dumps({"jobs": self.jobs})
        if path == "/contents/docs/releases/v1.2.3.md?ref=main":
            return self.text
        raise pr.Refused(f"unexpected {path}")


class PublishRelease(unittest.TestCase):
    def setUp(self):
        self.hub = FakeGitHub()
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.marker = Path(tmp.name) / ".lodestar-runner"
        self.marker.touch()
        home = mock.patch.dict(os.environ, {"HOME": tmp.name})
        home.start()
        self.addCleanup(home.stop)

    def run_it(self, *argv):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            code = pr.main(list(argv), self.hub)
        return code, out.getvalue()

    def refused(self, why, *argv):
        code, out = self.run_it(*(argv or ("v1.2.3", "--publish")))
        self.assertEqual(code, 1, out)
        self.assertIn(why, out)
        self.assertEqual(self.hub.writes, [])

    def test_publishes_the_checked_draft_with_mains_text(self):
        code, out = self.run_it("v1.2.3", "--publish")
        self.assertEqual(code, 0, out)
        path, args, data = self.hub.writes[0]
        self.assertEqual(len(self.hub.writes), 1)
        self.assertEqual((path, args[:2]), (pr.REPO + "/releases/7", ("-X", "PATCH")))
        self.assertEqual(data, {"body": "## Summary\n\nUpdate today.", "draft": False, "prerelease": False,
                                "make_latest": "true"})

    def test_without_publish_it_only_checks(self):
        code, out = self.run_it("v1.2.3")
        self.assertEqual((code, self.hub.writes), (0, []))
        self.assertIn("ready to publish as the latest release", out)

    def test_only_the_runner_publishes(self):
        self.marker.unlink()
        self.refused("only the build runner")
        self.assertEqual(self.run_it("v1.2.3")[0], 0)
        del os.environ["HOME"]
        self.refused("only the build runner")

    def test_what_github_answers_is_checked(self):
        for answer, why in (({"tag_name": "v1.2.4"}, "isn't published"), ({"draft": True}, "isn't published"),
                            ({"body": "Draft."}, "its text differs")):
            with self.subTest(answer):
                self.hub = FakeGitHub()
                self.hub.answer = answer
                code, out = self.run_it("v1.2.3", "--publish")
                self.assertEqual(code, 1, out)
                self.assertIn(why, out)

    def test_an_older_line_doesnt_become_the_latest(self):
        self.hub.others.append({"tag_name": "v1.10.0", "draft": False, "prerelease": False})
        code, out = self.run_it("v1.2.3", "--publish")
        self.assertEqual(code, 0, out)
        self.assertEqual(self.hub.writes[0][2]["make_latest"], "false")

    def test_other_arguments_are_refused(self):
        for argv in ([], ["v1.2.3", "--force"], ["v1.2.3", "--publish", "x"]):
            self.assertEqual(self.run_it(*argv)[0], 2)
        for tag in ("v1.2.3-rc.1", "1.2.3", "v1.2", "v01.2.3", "v1.2.3\n", "update-manifest"):
            self.refused("must look like", tag, "--publish")

    def test_the_draft_itself(self):
        for key, value, why in (("draft", False, "already published"), ("prerelease", True, "pre-release"),
                                ("name", "Lodestar 1.2.3-rc.1", "is called"),
                                ("author", {"login": "dvortsis"}, "didn't make this draft"),
                                ("tag_name", "v1.2.4", "0 releases")):
            with self.subTest(key):
                self.hub = FakeGitHub()
                self.hub.draft[key] = value
                self.refused(why)

    def test_two_releases_with_the_tag(self):
        self.hub.others.append(dict(self.hub.draft))
        self.refused("2 releases")

    def test_the_run(self):
        self.hub.runs[0]["actor"] = {"login": "someone"}
        self.refused("the owner didn't start")
        self.hub.runs[0] = {"id": 5, "head_branch": "v1.2.3", "head_sha": "b" * 40, "actor": {"login": "dvortsis"}}
        self.refused("isn't the tag's")
        self.hub.runs.append(dict(self.hub.runs[0]))
        self.refused("2 release runs")
        self.hub.runs = [self.hub.runs[1]]
        self.refused("0 release runs")

    def test_the_jobs(self):
        for k, (status, conclusion) in ((0, ("waiting", None)), (1, ("completed", "failure")),
                                        (2, ("completed", "cancelled")), (2, ("in_progress", None))):
            with self.subTest(k=k, status=status):
                self.hub = FakeGitHub()
                self.hub.jobs[k].update(status=status, conclusion=conclusion)
                self.refused("the job")
        self.hub = FakeGitHub()
        del self.hub.jobs[0]
        self.refused("publish (amd64 + arm64)")

    def test_the_files(self):
        for k, change, why in ((0, {"name": "lodestar-1.2.3-rc.1.msi"}, "has no checksum file"),
                               (0, {"name": "lodestar-1.2.2-x86_64.msi"}, "isn't a file of"),
                               (0, {"state": "starter"}, "fully uploaded"), (0, {"size": 0}, "fully uploaded"),
                               (0, {"uploader": {"login": "dvortsis"}}, "didn't upload")):
            with self.subTest(change):
                self.hub = FakeGitHub()
                self.hub.assets[k].update(change)
                self.refused(why)
        for k, why in ((0, "no packages"), (1, "has no checksum file"), (2, "SHA256SUMS is missing"),
                       (3, "SHA256SUMS.minisig is missing")):
            with self.subTest(k):
                self.hub = FakeGitHub()
                del self.hub.assets[k]
                self.refused(why)

    def test_the_text(self):
        for text, why in ((TEXT.replace("---\n", "", 1), "front matter"), (TEXT.replace("v1.2.3", "v1.2.30"), "title"),
                          (TEXT.replace("v1.2.3", "v11.2.3"), "title"), (TEXT.replace("## Summary", "Hello"), "section"),
                          (TEXT + "é" * pr.MAX_NOTES, "16 KiB")):
            with self.subTest(why):
                self.hub.text = text
                self.refused(why)

    def test_the_file_list_is_read_to_its_end(self):
        asked = []

        def api(path):
            asked.append(path)
            return json.dumps([0] * (100 if path.endswith("page=1") else 3))

        self.assertEqual(len(pr.pages(api, "x")), 103)
        self.assertEqual(asked, ["x?per_page=100&page=1", "x?per_page=100&page=2"])


if __name__ == "__main__":
    unittest.main()
