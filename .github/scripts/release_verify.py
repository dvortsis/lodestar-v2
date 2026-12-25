#!/usr/bin/env python3
"""Whether a published release is what its release run built, asked from outside.

  python3 .github/scripts/release_verify.py vX.Y.Z

Run it after the release run ended, or any time later. It only reads, and needs
`gh` and `minisign`. It looks at what a user gets:
- the release: published, by the release run, "latest" when it's the highest;
- its files: exactly the packages of this version, downloaded and compared with
  SHA256SUMS, whose signature by the release key was made for this tag;
- each package's build record (attestation): made by release.yml, from this tag
  and its commit;
- the images: :X.Y.Z, and :X.Y and :latest when this is the newest version of
  its line and of all, all one image, with a build record of its own;
- both update lists: signed by the release key, not expired, offering this
  version with these files and the tagged commit's metadata.

The last line is ALL FINE (exit 0), WRONG (1), or NOT ALL KNOWN (2) when nothing
is wrong but something couldn't be found out.
"""
import argparse
import base64
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import publish_release as p  # noqa: E402
import update_manifest as u  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
PUB = ROOT / "packaging/keys/lodestar-release.pub"
FRESHNESS = ROOT / "packaging/keys/lodestar-freshness.pub"
WORKFLOW = ".github/workflows/release.yml"
SIGSTORE = "https://raw.githubusercontent.com/sigstore/root-signing/main/targets/trusted_root.json"
OK, WRONG, UNKNOWN = "ok", "NO", "??"
TARGETS = {"x86_64-unknown-linux-musl": "lodestar-{v}-x86_64-linux-musl",
           "aarch64-unknown-linux-musl": "lodestar-{v}-aarch64-linux-musl"}
WINDOWS = {"msi": "lodestar-{v}-x86_64.msi", "portable": "lodestar-{v}-x86_64-windows-portable.zip"}


def packages(v):
    """What release.yml's package jobs make for version `v`."""
    linux = [t.format(v=v) for t in TARGETS.values()]
    return sorted([*linux, *(f"{n}.tar.gz" for n in linux), *(f"{n}.cdx.json" for n in linux),
                   *(t.format(v=v) for t in WINDOWS.values()), f"lodestar-{v}-x86_64-windows.cdx.json",
                   f"lodestar-{v}-web-ui.cdx.json"])


def newest(tag, published):
    """Whether `tag` is the highest of the published final versions, and of its own line."""
    mine, all_ = p.number(tag), [p.number(t) for t in published]
    return all(n <= mine for n in all_), all(n <= mine for n in all_ if n[:2] == mine[:2])


def check_release(api, tag):
    """The release, and the published final versions' tags."""
    r, highest = p.the_release(api, tag)
    p.need(not r["draft"], "it's still a draft.")
    if highest:
        latest = json.loads(api(f"{p.REPO}/releases/latest"))["tag_name"]
        p.need(latest == tag, f"GitHub calls {latest} the latest release, not {tag}.")
    return r


def check_files(api, verify, tag, release, folder):
    """Downloads every file into `folder` and compares it. The packages' SHA-256."""
    want = packages(tag[1:])
    assets = p.assets_of(api, release["id"])
    names = sorted(a[0] for a in assets)
    expected = sorted([*want, *(f"{n}.sha256" for n in want), p.SUMS, p.SIGNATURE])
    p.need(names == expected, f"missing: {sorted(set(expected) - set(names))}; not this version's: "
                              f"{sorted(set(names) - set(expected))}.")
    data = {}
    for name, asset, _, _, _, _, uploader in assets:
        p.need(uploader == p.BOT, f"the release run didn't upload {name}.")
        got = api(f"{p.REPO}/releases/assets/{asset}", "-H", "Accept: application/octet-stream")
        (folder / name).write_bytes(got)
        data[name] = hashlib.sha256(got).hexdigest() if name in want else got
    p.need(verify(PUB, data[p.SUMS], data[p.SIGNATURE]) == f"Lodestar {tag} {p.SUMS}",
           f"{p.SUMS} is signed, but not for {tag}.")
    sums = {}
    for line in data[p.SUMS].decode("ascii", errors="replace").splitlines():
        m = p.SUM_LINE.fullmatch(line)
        p.need(m and m[2] not in sums, f"{p.SUMS} has a line that isn't one checksum and one new file name.")
        sums[m[2]] = m[1]
    p.need(sorted(sums) == want, f"{p.SUMS} doesn't list exactly the packages.")
    for name in want:
        p.need(data[name] == sums[name], f"{name} isn't the file in {p.SUMS}.")
        own = data[f"{name}.sha256"].decode("ascii", errors="replace").split()
        p.need(own and own[0] == sums[name], f"{name}.sha256 names another checksum.")
    return sums


def check_record(bundles, digest, tag, commit):
    """That one of a digest's build records states this workflow, tag and commit."""
    ref = f"refs/tags/{tag}"
    for a in bundles:
        try:
            s = json.loads(base64.b64decode(a["bundle"]["dsseEnvelope"]["payload"]))
            build = s["predicate"]["buildDefinition"]
            flow = build["externalParameters"]["workflow"]
            commits = [d["digest"].get("gitCommit") for d in build["resolvedDependencies"]]
            if (s["predicateType"] == "https://slsa.dev/provenance/v1"
                    and any(x["digest"].get("sha256") == digest for x in s["subject"])
                    and flow == {"ref": ref, "repository": f"https://github.com/{p.REPOSITORY}", "path": WORKFLOW}
                    and commits == [commit]):
                return
        except (KeyError, TypeError, ValueError):
            continue
    raise p.Refused(f"none of its {len(bundles)} build records states {WORKFLOW} at {ref}, commit {commit}.")


def records(api, digest):
    return json.loads(api(f"{p.REPO}/attestations/sha256:{digest}"))["attestations"]


def trusted_root(run=subprocess.run):
    """Sigstore's trust file and where it came from: through its own update
    servers, or, where a network blocks those, from its repository on GitHub."""
    done = run(["gh", "attestation", "trusted-root"], capture_output=True, text=True, check=False)
    if done.returncode == 0 and done.stdout.strip():
        return done.stdout, "Sigstore's own servers"
    with urllib.request.urlopen(SIGSTORE, timeout=60) as answer:
        return json.dumps(json.loads(answer.read())) + "\n", "Sigstore's repository on GitHub, not its own servers"


def signed_record(path, tag, commit, bundles, root, run=subprocess.run):
    """Refuses unless one of the records is signed, by this workflow at this
    tag and commit, for exactly this file."""
    with tempfile.TemporaryDirectory() as tmp:
        bundle, trust = Path(tmp, "bundle.jsonl"), Path(tmp, "root.jsonl")
        bundle.write_text("".join(json.dumps(a["bundle"]) + "\n" for a in bundles), encoding="utf-8")
        trust.write_text(root, encoding="utf-8")
        done = run(["gh", "attestation", "verify", str(path), "--bundle", str(bundle), "--repo", p.REPOSITORY,
                    "--custom-trusted-root", str(trust), "--source-ref", f"refs/tags/{tag}",
                    "--source-digest", commit, "--signer-workflow", f"{p.REPOSITORY}/{WORKFLOW}"],
                   capture_output=True, text=True, check=False)
    p.need(done.returncode == 0, f"{path.name}: its build record doesn't verify: {done.stderr.strip()[-300:]}")


def registry(tag):
    """What ghcr.io serves for an image tag (its index, whose SHA-256 is the
    image's digest), or None when there is none."""
    name, kinds = p.REPOSITORY, "application/vnd.oci.image.index.v1+json"
    try:
        with urllib.request.urlopen(f"https://ghcr.io/token?scope=repository:{name}:pull", timeout=60) as r:
            token = json.load(r)["token"]
        ask = urllib.request.Request(f"https://ghcr.io/v2/{name}/manifests/{tag}",
                                     headers={"Authorization": f"Bearer {token}", "Accept": kinds})
        with urllib.request.urlopen(ask, timeout=60) as r:
            return r.read()
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None
        raise OSError(f"ghcr.io answered {e.code}") from None


def check_images(ask, tag, highest, of_line):
    """The index of :X.Y.Z, once every tag that should be on it is."""
    v = tag[1:]
    image = ask(v)
    p.need(image, f"there's no image :{v}.")
    for other, wanted in ((v.rsplit(".", 1)[0], of_line), ("latest", highest)):
        got = ask(other)
        p.need((got == image) == wanted, f":{other} is {'another image' if wanted else 'this image, though a newer version is out'}.")
    return image


def check_list(raw, channel, verify, tag, sums, meta, highest, now):
    """An update list offers this version. Returns the days until it lapses."""
    env = u.strict_json(raw)
    body = base64.b64decode(env["manifest"]["body"], validate=True)
    verify(PUB, body, env["manifest"]["minisig"].encode())
    m = u.strict_json(body)
    p.need(m["type"] == "lodestar-manifest" and m["channel"] == channel, f"it isn't the {channel} list.")
    expires = m["expires"]
    if env.get("freshness"):
        # The weekly renewal, for exactly this list.
        renewal = base64.b64decode(env["freshness"]["body"], validate=True)
        verify(FRESHNESS, renewal, env["freshness"]["minisig"].encode())
        renewal = u.strict_json(renewal)
        p.need(renewal["manifest_sha256"] == hashlib.sha256(body).hexdigest(), "its renewal is for another list.")
        expires = max(expires, renewal["expires"])
    p.need(expires > now, "it has lapsed.")
    mine = [r for r in m["releases"] if r["version"] == tag[1:]]
    p.need(len(mine) == 1 and not mine[0]["withdrawn"], f"it doesn't offer {tag[1:]}.")
    if highest:
        top = max((r["version"] for r in m["releases"] if not r["withdrawn"]), key=u.version_key)
        p.need(top == tag[1:] or u.is_prerelease(top), f"it offers {top} as the newest.")
    for key, value in meta.items():
        p.need(mine[0].get(key) == value, f"it says {key} = {mine[0].get(key)!r}, the tagged commit {value!r}.")
    base = f"https://github.com/{p.REPOSITORY}/releases/download/{tag}/"
    want = {(t, "binary"): name.format(v=tag[1:]) for t, name in TARGETS.items()}
    want |= {("x86_64-pc-windows-msvc", kind): name.format(v=tag[1:]) for kind, name in WINDOWS.items()}
    got = {(a["target"], a["kind"]): (a["url"], a["sha256"]) for a in mine[0]["artifacts"]}
    p.need(got == {k: (base + n, sums[n]) for k, n in want.items()}, "its files aren't this release's.")
    return (expires - now) // 86400


def look(tag, api, verify, ask, trust, signed, now, folder):
    """(state, name, detail) for each part. A part that rests on one that
    failed is unknown, not fine."""
    results, got = [], {}

    def part(name, needs, f):
        if not all(n in got for n in needs):
            results.append((UNKNOWN, name, "not looked at: it rests on a part above"))
            return
        try:
            got[name] = f()
            detail = got[name] if isinstance(got[name], str) and " " in got[name] else ""
            results.append((OK, name, detail))
        except p.Refused as e:
            # What GitHub didn't answer isn't known; the rest is a finding.
            state = UNKNOWN if str(e).startswith(("GitHub didn't answer", "GitHub refused")) else WRONG
            results.append((state, name, str(e)))
        except OSError as e:
            results.append((UNKNOWN, name, f"no answer: {e}"))
        except (KeyError, TypeError, ValueError, u.Refused) as e:
            results.append((WRONG, name, f"it can't be read: {e}"))

    def published():
        return [r["tag_name"] for r in p.pages(api, f"{p.REPO}/releases")
                if not r["draft"] and not r["prerelease"] and p.VERSION.fullmatch(r["tag_name"])]

    def tagged(path):
        return api(f"{p.REPO}/contents/{path}?ref=refs/tags/{tag}", "-H", "Accept: application/vnd.github.raw+json")

    def meta():
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp, "meta.json")
            path.write_bytes(tagged(f"docs/releases/{tag}.update.json"))
            return u.load_metadata(path, tag[1:])

    def all_records(paths):
        root, source = got["trust"]
        for path in paths:
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            found = records(api, digest)
            check_record(found, digest, tag, got["the tag"])
            signed(path, tag, got["the tag"], found, root)
        return f"signatures checked with the trust file from {source}"

    def image():
        index = check_images(ask, tag, *newest(tag, got["published versions"]))
        path = folder / "image-index.json"
        path.write_bytes(index)
        return path

    part("the tag", [], lambda: json.loads(api(f"{p.REPO}/commits/refs/tags/{tag}"))["sha"])
    part("the release", [], lambda: check_release(api, tag))
    part("published versions", [], published)
    part("the files and their signed checksums", ["the release"], lambda: check_files(api, verify, tag, got["the release"], folder))
    sums, images = "the files and their signed checksums", "the images and their tags"
    part(images, ["published versions"], image)
    try:
        got["trust"] = trust()
    except (OSError, ValueError) as e:
        results.append((UNKNOWN, "Sigstore's trust file", f"it can't be fetched, so the build records aren't checked: {e}"))
    part("the packages' build records", ["the tag", sums, "trust"],
         lambda: all_records([folder / n for n in sorted(got[sums])]))
    part("the image's build record", ["the tag", images, "trust"], lambda: all_records([got[images]]))
    part("the tagged commit's metadata", [], meta)
    for channel in ("stable", "beta"):
        def one(channel=channel):
            raw = api_download(api, channel)
            days = check_list(raw, channel, verify, tag, got[sums], got["the tagged commit's metadata"],
                              newest(tag, got["published versions"])[0], now)
            return f"good for {days} more days"
        part(f"the {channel} update list", [sums, "the tagged commit's metadata", "published versions"], one)
    return results


def api_download(api, channel):
    """The list as clients get it: the asset of the rolling release."""
    release = json.loads(api(f"{p.REPO}/releases/tags/update-manifest"))
    ids = [a["id"] for a in p.pages(api, f"{p.REPO}/releases/{release['id']}/assets") if a["name"] == f"{channel}.json"]
    p.need(len(ids) == 1, f"the update-manifest release has {len(ids)} files {channel}.json.")
    return api(f"{p.REPO}/releases/assets/{ids[0]}", "-H", "Accept: application/octet-stream")


def show(results, tag):
    for state, name, detail in results:
        print(f"{state}  {name}")
        if detail:
            print(f"      {detail}")
    states = {s for s, _, _ in results}
    word, code = (("WRONG", 1) if WRONG in states else ("NOT ALL KNOWN", 2) if UNKNOWN in states or not results
                  else ("ALL FINE", 0))
    print(f"\n{word}: {tag}")
    return code


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("tag")
    tag = a.parse_args().tag
    if not re.fullmatch(p.VERSION, tag):
        a.error("a final version, vX.Y.Z")
    with tempfile.TemporaryDirectory() as tmp:
        return show(look(tag, p.reading(p.gh, time.sleep), p.minisign, registry, trusted_root, signed_record,
                         int(time.time()), Path(tmp)), tag)


if __name__ == "__main__":
    sys.exit(main())
