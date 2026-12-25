#!/usr/bin/env python3
"""release_verify.py against a small made-up release, whole and with one fault each."""
import base64
import contextlib
import copy
import hashlib
import io
import json
import re
import sys
import tempfile
import unittest
from pathlib import Path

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
        self.latest, self.uploader, self.meta = TAG, p.BOT, dict(META)
        self.images = {"1.2.3": b"index", "1.2": b"index", "latest": b"index"}
        self.statement = {"predicateType": "https://slsa.dev/provenance/v1", "predicate": {"buildDefinition": {
            "externalParameters": {"workflow": {"ref": f"refs/tags/{TAG}", "path": r.WORKFLOW,
                                                "repository": f"https://github.com/{p.REPOSITORY}"}},
            "resolvedDependencies": [{"digest": {"gitCommit": COMMIT}}]}}}
        base = f"https://github.com/{p.REPOSITORY}/releases/download/{TAG}/"
        kinds = [(t, "binary", n) for t, n in r.TARGETS.items()] + [("x86_64-pc-windows-msvc", k, n) for k, n in r.WINDOWS.items()]
        mine = {"version": "1.2.3", "withdrawn": False, **META,
                "artifacts": [{"target": t, "kind": k, "url": base + n.format(v="1.2.3"), "sha256": self.sums[n.format(v="1.2.3")]}
                              for t, k, n in kinds]}
        self.lists = {c: {"type": "lodestar-manifest", "channel": c, "expires": NOW + 10 * 86400,
                          "releases": [copy.deepcopy(mine), {**mine, "version": "1.2.2"}]} for c in ("stable", "beta")}
        self.renewal, self.signed, self.root = None, [], ("root", "a test")

    def envelope(self, c):
        body = {"body": b64(self.lists[c]), "minisig": "release"}
        renewal = self.renewal and {"body": b64(self.renewal), "minisig": "freshness"}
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
            return json.dumps([{"name": "stable.json", "id": "stable"}, {"name": "beta.json", "id": "beta"}]).encode()
        if path.startswith("releases/7/assets"):
            return json.dumps([{"name": n, "id": i, "size": 1, "state": "uploaded", "updated_at": "", "digest": None,
                                "uploader": {"login": self.uploader}} for i, n in enumerate(names)]).encode()
        if path.startswith("releases/assets/"):
            which = path.rsplit("/", 1)[1]
            return self.envelope(which) if which in self.lists else self.files[names[int(which)]]
        if path.startswith("contents/"):
            return json.dumps(self.meta).encode()
        if path.startswith("attestations/sha256:"):
            subject = [{"digest": {"sha256": path.rsplit(":", 1)[1]}}]
            return json.dumps({"attestations": [{"bundle": {"dsseEnvelope": {
                "payload": b64({**self.statement, "subject": subject})}}}]}).encode()
        raise AssertionError(path)

    def verify(self, pub, data, signature):
        """A signature here is the key's name, or SHA256SUMS' trusted comment."""
        signature = signature.decode()
        if signature.startswith("Lodestar "):
            return signature
        p.need(signature in str(pub), "it doesn't verify.")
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
            ("made by someone else", release, lambda w: w.release.update(author={"login": "someone"})),
            ("a changed package", files, lambda w: w.files.update({msi: b"other"})),
            ("a missing file", files, lambda w: w.files.pop(msi)),
            ("a file too many", files, lambda w: w.files.update({"extra.exe": b"x"})),
            ("uploaded by hand", files, lambda w: setattr(w, "uploader", "dvortsis")),
            ("checksums signed for another tag", files, lambda w: files_(w, SIG=b"Lodestar v1.2.2 SHA256SUMS")),
            ("a wrong .sha256", files, lambda w: w.files.update({f"{msi}.sha256": b"0  x\n"})),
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
        w = World()
        w.statement["predicate"]["buildDefinition"]["resolvedDependencies"][0]["digest"]["gitCommit"] = "d" * 40
        self.assertEqual(failed(w.look()), {packages, image})

    def test_an_older_line_leaves_latest_alone(self):
        w = World(others=("v1.2.2", "v2.0.0"))
        w.latest, w.images["latest"] = "v2.0.0", b"newer"
        self.assertEqual({s for s, _, _ in w.look()}, {r.OK})
        w.images["latest"] = b"index"
        self.assertEqual(failed(w.look()), {"the images and their tags"})

    def test_a_renewed_list(self):
        w = World()
        for c in w.lists:
            w.lists[c]["expires"] = NOW - 5
        body = json.dumps(w.lists["stable"]).encode()
        w.renewal = {"manifest_sha256": sha(body), "expires": NOW + 86400}
        self.assertEqual(failed(w.look()), {"the beta update list"})  # the renewal is for the stable list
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
        w = World()
        w.root = OSError("blocked")
        states = {n: s for s, n, _ in w.look()}
        self.assertEqual(states["the packages' build records"], r.UNKNOWN)
        self.assertEqual(states["the image's build record"], r.UNKNOWN)
        self.assertEqual(w.signed, [])

    def test_the_last_line(self):
        ok, no, unknown = (r.OK, "a", ""), (r.WRONG, "b", "why"), (r.UNKNOWN, "c", "")
        for results, want in (([ok], 0), ([ok, unknown], 2), ([ok, unknown, no], 1), ([], 2)):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(r.show(results, TAG), want)
            self.assertEqual("ALL FINE" in out.getvalue(), want == 0)

    def test_it_only_reads(self):
        text = Path(r.__file__).read_text(encoding="utf-8")
        for word in ("-X", "--method", "data=", '"push"', '"upload"', "p.publish("):
            self.assertNotIn(word, text)
        self.assertEqual(set(re.findall(r'run\(\["(\w+)", "(\w+)", "([\w-]+)"', text)),
                         {("gh", "attestation", "trusted-root"), ("gh", "attestation", "verify")})


if __name__ == "__main__":
    unittest.main()
