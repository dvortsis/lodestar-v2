#!/usr/bin/env python3
"""release_verify.py against a small made-up release, whole and with one fault each."""
import base64
import contextlib
import copy
import hashlib
import http.client
import io
import json
import re
import subprocess
import sys
import tempfile
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import publish_release as p  # noqa: E402
import release_verify as r  # noqa: E402

TAG, COMMIT, NOW = "v1.2.3", "c" * 40, 1_800_000_000
META = {"level": "fix", "security": False, "manual_steps": False, "min_from": "1.2.0", "migrates": True,
        "reindex": False, "reindex_bytes": 0}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def b64(o):
    return base64.b64encode(json.dumps(o).encode()).decode()


def index(word, platforms=r.PLATFORMS):
    """An image's index and what each platform's digest leads to."""
    ones = {f"sha256:{sha(f'{word} {n}'.encode())}": f"{word} {n}".encode() for n in platforms}
    entries = [{"digest": d, "platform": dict(zip(("os", "architecture"), n.split("/")))} for d, n in zip(ones, platforms)]
    return json.dumps({"manifests": entries}).encode(), ones


class World:
    """GitHub and ghcr.io holding v1.2.3 beside `others`. A test changes one thing."""

    def __init__(self, others=("v1.2.2", "v0.9.0")):
        self.files = {n: f"bytes of {n}".encode() for n in r.packages(TAG[1:])}
        self.sums = {n: sha(d) for n, d in self.files.items()}
        self.files |= {f"{n}.sha256": f"{h}  {n}\n".encode() for n, h in self.sums.items()}
        self.files[p.SUMS] = "".join(f"{h}  {n}\n" for n, h in sorted(self.sums.items())).encode()
        self.files[p.SIGNATURE] = f"Lodestar {TAG} {p.SUMS}".encode()
        self.release = {"tag_name": TAG, "name": "Lodestar 1.2.3", "draft": False, "prerelease": False, "id": 7,
                        "author": {"login": p.BOT}}
        self.releases = [self.release] + [{**self.release, "tag_name": t, "id": i + 100} for i, t in enumerate(others)]
        self.latest, self.uploader, self.meta, self.subject = TAG, p.BOT, dict(META), None
        self.index, ones = index("this")
        self.images = {"1.2.3": self.index, "1.2": self.index, "latest": self.index, **ones}
        self.statement = {"predicateType": "https://slsa.dev/provenance/v1", "predicate": {"buildDefinition": {
            "externalParameters": {"workflow": {"ref": f"refs/tags/{TAG}", "path": r.WORKFLOW,
                                                "repository": f"https://github.com/{p.REPOSITORY}"}},
            "resolvedDependencies": [{"digest": {"gitCommit": COMMIT}}]}}}
        base = f"https://github.com/{p.REPOSITORY}/releases/download/{TAG}/"
        kinds = [(t, "binary", n) for t, n in r.TARGETS.items()] + [("x86_64-pc-windows-msvc", k, n) for k, n in r.WINDOWS.items()]
        mine = {"version": "1.2.3", "date": 1, "notes": "", "withdrawn": False, **META,
                "artifacts": [{"target": t, "kind": k, "url": base + n.format(v="1.2.3"), "sha256": self.sums[n.format(v="1.2.3")],
                               "size": len(self.files[n.format(v="1.2.3")])}
                              for t, k, n in kinds]}
        self.lists = {c: {"type": "lodestar-manifest", "format": 1, "channel": c, "expires": NOW + 10 * 86400,
                          "releases": [copy.deepcopy(mine), {**mine, "version": "1.2.2"}]} for c in ("stable", "beta")}
        self.channel_files = [{"name": f"{c}.json", "id": c} for c in ("stable", "beta")]
        self.renewal, self.signed, self.root = None, [], ("root", "a test")
        self.keys = {"manifest": "release", "freshness": "freshness"}  # which key signed what

    def envelope(self, c):
        body = {"body": b64(self.lists[c]), "minisig": self.keys["manifest"]}
        renewal = self.renewal and {"body": b64(self.renewal), "minisig": self.keys["freshness"]}
        return json.dumps({"manifest": body, "freshness": renewal}).encode()

    def api(self, path, *args):
        path = path.removeprefix(p.REPO + "/")
        names = sorted(self.files)
        if path == f"commits/refs/tags/{TAG}":
            return json.dumps({"sha": COMMIT}).encode()
        if path.startswith("releases?"):
            return json.dumps(self.releases).encode()
        if path == "releases/latest":
            return json.dumps({"tag_name": self.latest}).encode()
        if path == "releases/tags/update-manifest":
            return b'{"id": 9}'
        if path.startswith("releases/9/assets"):
            return json.dumps(self.channel_files).encode()
        if path.startswith("releases/7/assets"):
            return json.dumps([{"name": n, "id": i, "size": 1, "state": "uploaded", "updated_at": "", "digest": None,
                                "uploader": {"login": self.uploader}} for i, n in enumerate(names)]).encode()
        if path.startswith("releases/assets/"):
            which = path.rsplit("/", 1)[1]
            return self.envelope(which) if which in self.lists else self.files[names[int(which)]]
        if path.startswith("contents/"):
            return json.dumps(self.meta).encode()
        if path.startswith("attestations/sha256:"):
            subject = [{"digest": {"sha256": self.subject or path.rsplit(":", 1)[1]}}]
            return json.dumps({"attestations": [{"bundle": {"dsseEnvelope": {
                "payload": b64({**self.statement, "subject": subject})}}}]}).encode()
        raise AssertionError(path)

    def verify(self, pub, data, signature):
        """A signature here is the key's name, or SHA256SUMS' trusted comment."""
        signature = signature.decode()
        if signature.startswith("Lodestar "):
            p.need(pub == r.PUB, "it doesn't verify.")
            return signature
        p.need(signature in pub.name, "it doesn't verify.")
        return ""

    def look(self):
        def signed(path, tag, commit, bundles, root):
            self.signed.append(path.name)

        def trust():
            if isinstance(self.root, Exception):
                raise self.root
            return self.root
        with tempfile.TemporaryDirectory() as tmp:
            return r.look(TAG, self.api, self.verify, self.images.get, trust, signed, NOW, Path(tmp))


def said(results, part):
    return next(detail for state, name, detail in results if name == part and state == r.WRONG)


def failed(results):
    return {name for state, name, _ in results if state == r.WRONG}


class Look(unittest.TestCase):
    def test_a_whole_release_is_fine(self):
        w = World()
        results = w.look()
        self.assertEqual({s for s, _, _ in results}, {r.OK}, results)
        self.assertEqual(sorted(w.signed), sorted([*r.packages("1.2.3"), "image-index.json"]))

    def test_each_fault_is_found_where_it_is(self):
        release, files, images = "the release", "the files and their signed checksums", "the images and their tags"
        stable = "the stable update list"
        packages, image = "the packages' build records", "the image's build record"
        msi = "lodestar-1.2.3-x86_64.msi"

        def files_(w, **change):
            w.files.update({k.replace("SUMS", p.SUMS).replace("SIG", p.SIGNATURE): v for k, v in change.items()})
        faults = [
            ("a draft", release, lambda w: w.release.update(draft=True)),
            ("another release is the latest", release, lambda w: setattr(w, "latest", "v1.2.2")),
            ("still the latest, though a newer one is out", release,
             lambda w: w.releases.append({**w.release, "tag_name": "v2.0.0", "id": 200})),
            ("made by someone else", release, lambda w: w.release.update(author={"login": "someone"})),
            ("a changed package", files, lambda w: w.files.update({msi: b"other"})),
            ("a missing file", files, lambda w: w.files.pop(msi)),
            ("a file too many", files, lambda w: w.files.update({"extra.exe": b"x"})),
            ("uploaded by hand", files, lambda w: setattr(w, "uploader", "dvortsis")),
            ("checksums signed for another tag", files, lambda w: files_(w, SIG=b"Lodestar v1.2.2 SHA256SUMS")),
            ("a wrong .sha256", files, lambda w: w.files.update({f"{msi}.sha256": b"0" * 64 + f"  {msi}\n".encode()})),
            ("a .sha256 for another name", files, lambda w: w.files.update({f"{msi}.sha256": f"{w.sums[msi]}  x.msi\n".encode()})),
            ("a package not in SHA256SUMS", files, lambda w: files_(w, SUMS=w.files[p.SUMS].split(b"\n", 1)[1])),
            ("no image", images, lambda w: w.images.pop("1.2.3")),
            (":latest left behind", images, lambda w: w.images.update(latest=b"old")),
            (":1.2 left behind", images, lambda w: w.images.update({"1.2": b"old"})),
            ("a lapsed list", stable, lambda w: w.lists["stable"].update(expires=NOW - 1)),
            ("not offered", stable, lambda w: w.lists["stable"]["releases"].pop(0)),
            ("withdrawn", stable, lambda w: w.lists["stable"]["releases"][0].update(withdrawn=True)),
            ("other metadata", stable, lambda w: w.lists["stable"]["releases"][0].update(migrates=False)),
            ("another file's checksum", stable,
             lambda w: w.lists["stable"]["releases"][0]["artifacts"][0].update(sha256="0" * 64)),
            ("another file's address", stable,
             lambda w: w.lists["stable"]["releases"][0]["artifacts"][0].update(url="https://github.com/x/y")),
            ("a wrong size", stable, lambda w: w.lists["stable"]["releases"][0]["artifacts"][0].update(size=1)),
            ("a second file for one target, first", stable, lambda w: w.lists["stable"]["releases"][0]["artifacts"].insert(
                0, {**w.lists["stable"]["releases"][0]["artifacts"][0], "sha256": "0" * 64})),
            ("another type", stable, lambda w: w.lists["stable"].update(type="lodestar-key")),
            ("another format", stable, lambda w: w.lists["stable"].update(format=2)),
            ("a candidate on stable", stable,
             lambda w: w.lists["stable"]["releases"].append({**w.lists["stable"]["releases"][1], "version": "1.3.0-rc.1"})),
            ("the list signed by the freshness key", stable, lambda w: w.keys.update(manifest="freshness")),
            ("the other channel's list", stable, lambda w: w.lists["stable"].update(channel="beta")),
        ]
        for why, part, change in faults:
            with self.subTest(why):
                w = World()
                change(w)
                self.assertIn(part, failed(w.look()))
        for key, value in (("ref", "refs/heads/main"), ("path", ".github/workflows/other.yml"), ("repository", "https://github.com/x/y")):
            with self.subTest(key):
                w = World()
                w.statement["predicate"]["buildDefinition"]["externalParameters"]["workflow"][key] = value
                self.assertEqual(failed(w.look()), {packages, image})
        for change in (lambda w: w.statement["predicate"]["buildDefinition"]["resolvedDependencies"][0]["digest"].update(gitCommit="d" * 40),
                       lambda w: w.statement.update(predicateType="https://cyclonedx.org/bom"),
                       lambda w: setattr(w, "subject", "e" * 64)):  # a record for another file
            w = World()
            change(w)
            self.assertEqual(failed(w.look()), {packages, image})

    def test_each_refusal_says_what_is_wrong(self):
        """These would also fail further on, with a reason that doesn't help."""
        files, images, stable = "the files and their signed checksums", "the images and their tags", "the stable update list"

        def sums(change):
            return lambda w: w.files.update({p.SUMS: change(w.files[p.SUMS])})

        def newer(w):
            w.lists["stable"]["releases"].append({**w.lists["stable"]["releases"][0], "version": "1.3.0"})
        for part, change, words in (
                (files, sums(lambda t: t + b"not a checksum\n"), "isn't one checksum and one new file name"),
                (files, sums(lambda t: t + t.split(b"\n", 1)[0] + b"\n"), "isn't one checksum and one new file name"),
                (files, sums(lambda t: t.split(b"\n", 1)[1]), "doesn't list exactly the packages"),
                (images, lambda w: w.images.pop("1.2.3"), "no image :1.2.3"),
                (stable, lambda w: w.lists["stable"]["releases"].pop(0), "doesn't offer 1.2.3"),
                (stable, lambda w: w.lists["stable"]["releases"][0].update(withdrawn=True), "doesn't offer 1.2.3"),
                (stable, newer, "offers 1.3.0 as the newest"),
                (stable, lambda w: w.channel_files.pop(0), "has 0 files stable.json"),
                (stable, lambda w: w.channel_files.append({"name": "stable.json", "id": "beta"}), "has 2 files stable.json")):
            with self.subTest(words):
                w = World()
                change(w)
                self.assertIn(words, said(w.look(), part))

    def test_a_record_gh_refuses(self):
        def gh(code):
            return lambda *a, **k: subprocess.CompletedProcess(a, code, "", "no matching signature")
        r.signed_record(Path("x"), TAG, COMMIT, [{"bundle": {}}], "root", run=gh(0))
        with self.assertRaisesRegex(p.Refused, "x: its build record doesn't verify: no matching signature"):
            r.signed_record(Path("x"), TAG, COMMIT, [{"bundle": {}}], "root", run=gh(1))

    def test_what_gh_is_asked_to_verify(self):
        asked = []

        def run(cmd, **kw):
            asked.append(cmd)
            values = dict(zip(cmd[4::2], cmd[5::2]))
            self.assertEqual(Path(values.pop("--bundle")).read_text(), '{"a": 1}\n{"b": 2}\n')
            self.assertEqual(Path(values.pop("--custom-trusted-root")).read_text(), "root")
            self.assertEqual(values, {
                "--repo": "dvortsis/lodestar-v2", "--source-ref": f"refs/tags/{TAG}", "--source-digest": COMMIT,
                "--signer-workflow": "dvortsis/lodestar-v2/.github/workflows/release.yml"})
            return subprocess.CompletedProcess(cmd, 0, "", "")
        r.signed_record(Path("x"), TAG, COMMIT, [{"bundle": {"a": 1}}, {"bundle": {"b": 2}}], "root", run=run)
        self.assertEqual([c[:4] for c in asked], [["gh", "attestation", "verify", "x"]])

    def test_an_older_line_leaves_latest_alone(self):
        w = World(others=("v1.2.2", "v2.0.0"))
        w.latest, w.images["latest"] = "v2.0.0", index("newer")[0]
        self.assertEqual({s for s, _, _ in w.look()}, {r.OK})
        w.images["latest"] = w.index
        self.assertEqual(failed(w.look()), {"the images and their tags"})

    def test_a_renewed_list(self):
        w = World()
        for c in w.lists:
            w.lists[c]["expires"] = NOW - 5
        body = json.dumps(w.lists["stable"]).encode()
        w.renewal = {"manifest_sha256": sha(body), "expires": NOW + 86400}
        self.assertEqual(failed(w.look()), {"the beta update list"})  # the renewal is for the stable list
        w.keys["freshness"] = "release"
        self.assertIn("the stable update list", failed(w.look()))
        w.keys["freshness"] = "freshness"
        self.assertNotIn("the stable update list", failed(w.look()))
        w.renewal["expires"] = NOW - 1
        self.assertIn("the stable update list", failed(w.look()))

    def test_no_answer_is_not_known_and_nothing_rests_on_it(self):
        for error in (p.Refused("GitHub didn't answer x within 2 minutes."), p.Refused("GitHub refused x: 503")):
            w = World()

            def api(path, *args, inner=w.api):
                if "releases/7/assets" in path:
                    raise error
                return inner(path, *args)
            w.api = api
            states = {n: s for s, n, _ in w.look()}
            self.assertEqual({n for n, s in states.items() if s != r.OK},
                             {"the files and their signed checksums", "the packages' build records",
                              "the stable update list", "the beta update list"})
            self.assertNotIn(r.WRONG, states.values())

    def test_without_a_trust_file_the_records_are_not_known(self):
        for error in (OSError("blocked"), ValueError("no JSON"), http.client.IncompleteRead(b""), p.Refused("another file")):
            w = World()
            w.root = error
            states = {n: s for s, n, _ in w.look()}
            self.assertEqual(states["the packages' build records"], r.UNKNOWN)
            self.assertEqual(states["the image's build record"], r.UNKNOWN)
            self.assertEqual(states["Sigstore's trust file"], r.UNKNOWN)
            self.assertEqual(w.signed, [])

    def test_an_image_for_both_platforms(self):
        part = "the images and their tags"
        for platforms in ((), ("linux/amd64",), ("linux/arm64",), ("linux/amd64", "windows/arm64")):
            w = World()
            only, ones = index("this", platforms)
            w.images = {"1.2.3": only, "1.2": only, "latest": only, **ones}
            self.assertIn("has no image for linux/", said(w.look(), part))
        w = World()
        gone = next(k for k in w.images if k.startswith("sha256:"))
        for change in (lambda: w.images.update({gone: b"other"}), lambda: w.images.pop(gone)):
            change()
            self.assertIn("isn't there", said(w.look(), part))

    def test_a_registry_that_doesnt_answer_is_not_known(self):
        for error in (OSError("ghcr.io answered 503"), http.client.IncompleteRead(b"half")):
            w = World()
            w.images = mock.Mock(get=mock.Mock(side_effect=error))
            states = {n: s for s, n, _ in w.look()}
            self.assertEqual(states["the images and their tags"], r.UNKNOWN)
            self.assertNotIn(r.WRONG, states.values())

    def test_there_is_none_is_an_answer(self):
        for path, part in ((f"commits/refs/tags/{TAG}", "the tag"), ("attestations/", "the packages' build records"),
                           ("releases/tags/update-manifest", "the stable update list"), ("contents/", "the tagged commit's metadata")):
            for code, want in ((404, r.WRONG), (422, r.WRONG), (403, r.UNKNOWN), (502, r.UNKNOWN)):
                w = World()

                def api(asked, *args, inner=w.api):
                    if path in asked:
                        raise p.Refused(f"GitHub refused {asked}: gh: x (HTTP {code})")
                    return inner(asked, *args)
                w.api = api
                state, why = next((s, why) for s, n, why in w.look() if n == part)
                self.assertEqual(state, want, (path, code))
                self.assertEqual("Wait a few and run this again" in why, code == 404)

    def test_the_registry(self):
        kinds = []

        def web(answer):
            def urlopen(ask, timeout):
                if isinstance(ask, str):
                    return io.BytesIO(b'{"token": "t"}')
                kinds.append((ask.full_url.rsplit("/", 1)[1], ask.get_header("Accept")))
                if isinstance(answer, int):
                    raise urllib.error.HTTPError(ask.full_url, answer, "", {}, io.BytesIO())
                return io.BytesIO(answer)
            return mock.patch.object(urllib.request, "urlopen", urlopen)
        with web(b"index"):
            self.assertEqual(r.registry("1.2.3"), b"index")
        with web(404):
            self.assertIsNone(r.registry("1.2.3"))
        with web(503), self.assertRaisesRegex(OSError, "ghcr.io answered 503"):
            r.registry("1.2.3")  # not known, rather than "no image"
        with web(b"one"):
            self.assertEqual(r.registry("sha256:ab"), b"one")
        self.assertEqual(sorted(set(kinds)), [("1.2.3", r.INDEX), ("sha256:ab", r.IMAGE)])

    def test_where_the_trust_file_comes_from(self):
        def gh(code, out):
            return lambda *a, **k: subprocess.CompletedProcess(a, code, out, "the servers' check failed")
        self.assertEqual(r.trusted_root(gh(0, "{}\n")), ("{}\n", "Sigstore's own servers"))
        for run in (gh(1, "{}\n"), gh(0, "")):
            with mock.patch.object(urllib.request, "urlopen", lambda *a, **k: io.BytesIO(b'{"a": 1}')):
                with mock.patch.object(r, "SIGSTORE_SHA256", sha(b'{"a": 1}')):
                    root, source = r.trusted_root(run)
                self.assertEqual(root, '{"a": 1}\n')
                for words in ("weaker", "the servers' check failed"):
                    self.assertIn(words, source)
                with self.assertRaisesRegex(p.Refused, "the servers' check failed.* isn't the one this script knows"):
                    r.trusted_root(run)

    def test_the_command(self):
        def run(tag, results):
            with mock.patch.object(sys, "argv", ["x", tag]), mock.patch.object(r, "look", lambda t, *a: results), \
                    contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                return r.main()
        self.assertEqual(run(TAG, [(r.OK, "a", "")]), 0)
        self.assertEqual(run(TAG, [(r.WRONG, "a", "")]), 1)
        for tag in ("1.2.3", "v1.2", "v1.2.3-rc.1"):
            with self.assertRaises(SystemExit):
                run(tag, [])

    def test_the_last_line(self):
        ok, no, unknown = (r.OK, "a", ""), (r.WRONG, "b", "why"), (r.UNKNOWN, "c", "")
        for results, want in (([ok], 0), ([ok, unknown], 2), ([ok, unknown, no], 1), ([], 2)):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(r.show(results, TAG), want)
            self.assertEqual("ALL FINE" in out.getvalue(), want == 0)
        with contextlib.redirect_stdout(io.StringIO()) as out:
            r.show([(r.WRONG, "a", "one\ntwo")], TAG)
        self.assertEqual(out.getvalue(), f"NO  a\n      one\n      two\n\nWRONG: {TAG}\n")

    def test_it_only_reads(self):
        text = Path(r.__file__).read_text(encoding="utf-8")
        for word in ("-X", "--method", "data=", '"push"', '"upload"', "p.publish("):
            self.assertNotIn(word, text)
        self.assertEqual(set(re.findall(r'run\(\["(\w+)", "(\w+)", "([\w-]+)"', text)),
                         {("gh", "attestation", "trusted-root"), ("gh", "attestation", "verify")})


if __name__ == "__main__":
    unittest.main()
