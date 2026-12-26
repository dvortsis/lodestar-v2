#!/usr/bin/env python3
"""The release text, and publishing the draft release (docs/owner-decisions.md
§2.130). Only release.yml runs this, on a tag:

    publish_release.py text TAG --dir docs/releases
        Prints the text of docs/releases/<TAG>.md without its front matter and
        title, and refuses one that can't go into a release.
    publish_release.py publish TAG --dir docs/releases --files DIR --pub KEY
        Publishes the draft with this tag, on the owner's approval of the job.

TAG is a final version (vX.Y.Z). `publish` refuses unless all of these hold:
- this is the release run that the owner's push of the tag started, at the
  commit the tag names;
- exactly one release has the tag, and the release run made it: "Lodestar
  X.Y.Z", not a pre-release;
- its files are the ones this run built (DIR, one folder an artifact), each
  byte for byte the same and uploaded by the run, with SHA256SUMS, which lists
  exactly them, and its signature by KEY, made for this tag;
- the draft's text is the tagged commit's;
- neither a file, the draft nor the tag has changed between that check and the
  publishing.
A read that fails is tried again; the one write never is.
A release that's already published is checked the same way, but for its text,
and left as it is, so a re-run goes on from there. It never creates or deletes
a release, or changes a file, and changes nothing on a published release.
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPOSITORY = "dvortsis/lodestar-v2"
REPO = f"repos/{REPOSITORY}"
OWNER = "dvortsis"
BOT = "github-actions[bot]"
VERSION = re.compile(r"v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)")
SUMS, SIGNATURE = "SHA256SUMS", "SHA256SUMS.minisig"
SUM_LINE = re.compile(r"([0-9a-f]{64}) [ *]([A-Za-z0-9._-]+)")
DRAFT_JOB = "draft GitHub release"
# The update manifest carries the text, 16 KiB at most (update_manifest.py).
MAX_NOTES = 16 * 1024


class Refused(Exception):
    pass


def need(ok, why):
    if not ok:
        raise Refused(why)


def gh(path, *args, data=None):
    """`gh api`'s answer, as bytes."""
    try:
        done = subprocess.run(["gh", "api", path, *args], input=data, capture_output=True, check=False, timeout=120)
    except subprocess.TimeoutExpired:
        raise Refused(f"GitHub didn't answer {path} within 2 minutes.") from None
    if done.returncode != 0:
        raise Refused(f"GitHub refused {path}: {done.stderr.decode(errors='replace').strip()}")
    return done.stdout


def reading(api, sleep):
    """`api` for reads: tried again after any error. Many of them stand
    behind the owner's approval."""
    def read(path, *args):
        for wait in (2, 5, 10, None):
            try:
                return api(path, *args)
            except Refused:
                if wait is None:
                    raise
                sleep(wait)
    return read


def minisign(pub, sums, signature):
    """The signature's trusted comment, once it verifies against `pub`."""
    with tempfile.TemporaryDirectory() as tmp:
        m, x = Path(tmp) / SUMS, Path(tmp) / SIGNATURE
        m.write_bytes(sums)
        x.write_bytes(signature)
        done = subprocess.run(["minisign", "-V", "-Q", "-p", str(pub), "-m", str(m), "-x", str(x)],
                              capture_output=True, text=True, check=False)
    need(done.returncode == 0, f"{SIGNATURE} doesn't verify against {pub}.")
    return done.stdout.strip()


def pages(api, path):
    """Every item of a paged list."""
    out, page = [], 1
    while True:
        got = json.loads(api(f"{path}?per_page=100&page={page}"))
        out += got
        if len(got) < 100:
            return out
        page += 1


def number(tag):
    return tuple(int(n) for n in VERSION.fullmatch(tag).groups())


def final(tag):
    need(VERSION.fullmatch(tag), "the version must look like v1.2.3.")
    return tag


def notes(folder, tag):
    """The release text: the file without its front matter and its title."""
    path = Path(folder) / f"{final(tag)}.md"
    need(path.is_file(), f"there is no {path}; the tagged commit needs it.")
    try:
        text = path.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        raise Refused(f"{path} isn't UTF-8 text.") from None
    m = re.match(r"---\n.*?\n---\s+# ([^\n]*)\n\s*(.*)", text, re.S)
    need(m, f"{path} doesn't start with front matter and a title.")
    title, body = m.group(1), m.group(2).strip()
    need(re.search(rf"(?<![\d.])v?{re.escape(tag[1:])}(?![\d.]*\d)", title), f"{path}'s title doesn't name {tag}.")
    need(body.startswith("## "), f"{path} doesn't go on with a section after its title.")
    need(len(body.encode()) <= MAX_NOTES, f"{path}'s text is over 16 KiB.")
    return body


def same_text(a, b):
    return (a or "").replace("\r\n", "\n").strip() == b


def built(folder):
    """Name to SHA-256 of the files this run built: DIR/<artifact>/<file>."""
    out = {}
    for artifact in sorted(Path(folder).iterdir()):
        need(artifact.is_dir() and not artifact.is_symlink(), "the artifacts' folder holds something else.")
        for f in sorted(artifact.iterdir()):
            need(f.is_file() and not f.is_symlink(), "an artifact holds something other than files.")
            need(f.name not in out and f.name not in (SUMS, SIGNATURE), "two artifacts hold a file of one name.")
            out[f.name] = hashlib.sha256(f.read_bytes()).hexdigest()
    need(any(not n.endswith(".sha256") for n in out), "this run has no packages.")
    return out


def check_tag(api, tag, sha):
    need(json.loads(api(f"{REPO}/commits/refs/tags/{tag}"))["sha"] == sha, f"{tag} doesn't name this run's commit.")


def the_release(api, tag):
    """The one release with this tag, and whether it's the highest version."""
    releases = pages(api, f"{REPO}/releases")
    mine = [r for r in releases if r["tag_name"] == tag]
    need(len(mine) == 1, f"{len(mine)} releases have the tag {tag}, not one.")
    r = mine[0]
    need(r["author"]["login"] == BOT, f"the release run didn't make the release {tag}.")
    need(not r["prerelease"], f"{tag} is marked as a pre-release.")
    need(r["name"] == f"Lodestar {tag[1:]}", f"the release isn't called Lodestar {tag[1:]}.")
    out = [o["tag_name"] for o in releases
           if o is not r and not o["draft"] and not o["prerelease"] and VERSION.fullmatch(o["tag_name"])]
    return r, all(number(t) < number(tag) for t in out)


def assets_of(api, release):
    """What identifies each file on the release: any change to one shows."""
    return sorted((a["name"], a["id"], a["size"], a["state"], a["updated_at"], a.get("digest"), a["uploader"]["login"])
                  for a in pages(api, f"{REPO}/releases/{release}/assets"))


def check_files(api, verify, tag, assets, files, pub):
    """The release's files are this run's, listed and signed for this tag."""
    names = [a[0] for a in assets]
    want = sorted([*files, SUMS, SIGNATURE])
    missing, extra = sorted(set(want) - set(names)), sorted(set(names) - set(want))
    need(not extra, f"the release holds files that aren't this run's: {extra}. Look at how they got there; if the "
                    "release is still a draft, delete them from it on GitHub, then re-run this job.")
    need(names == want, f"the release's files aren't this run's: {missing} missing, or one is there twice. If it's "
                        f"still a draft, re-run the job {DRAFT_JOB!r}, which uploads them again.")
    held = {}
    for name, asset, size, state, _, _, uploader in assets:
        need(state == "uploaded" and size > 0, f"{name} isn't fully uploaded.")
        need(uploader == BOT, f"the release run didn't upload {name}.")
        data = api(f"{REPO}/releases/assets/{asset}", "-H", "Accept: application/octet-stream")
        if name in (SUMS, SIGNATURE):
            held[name] = data
        else:
            need(hashlib.sha256(data).hexdigest() == files[name], f"{name} isn't the file this run built.")
    lines = held[SUMS].decode("ascii", errors="replace").splitlines()
    listed = [SUM_LINE.fullmatch(line) for line in lines]
    need(all(listed), f"{SUMS} has a line that isn't a checksum and a file name.")
    packages = {n: h for n, h in files.items() if not n.endswith(".sha256")}
    need(len(listed) == len(packages) and {m[2]: m[1] for m in listed} == packages,
         f"{SUMS} doesn't list exactly this run's packages with their checksums.")
    need(verify(pub, held[SUMS], held[SIGNATURE]) == f"Lodestar {tag} {SUMS}", f"{SUMS} is signed, but not for {tag}.")


def publish(api, verify, tag, folder, files, pub, env, sleep=time.sleep):
    """Publishes the checked draft. What happened, in a sentence."""
    final(tag)
    need(env.get("GITHUB_ACTIONS") == "true" and env.get("GITHUB_REPOSITORY") == REPOSITORY
         and env.get("GITHUB_EVENT_NAME") == "push" and env.get("GITHUB_REF") == f"refs/tags/{tag}",
         f"only the release run of {tag} publishes it.")
    need(env.get("GITHUB_ACTOR") == OWNER, "the owner didn't start this release run.")
    body, files = notes(folder, tag), built(files)
    read = reading(api, sleep)
    check_tag(read, tag, env.get("GITHUB_SHA"))
    release, latest = the_release(read, tag)
    where = f"{REPO}/releases/{release['id']}"
    if release["draft"]:
        need(same_text(release["body"], body),
             f"the draft's text isn't docs/releases/{tag}.md's: it was edited. To put the tagged text back, "
             f"re-run the job {DRAFT_JOB!r} (its page, Re-run job). GitHub then runs that job, the images' and "
             "this one again, and each asks for the owner's approval again.")
    before = assets_of(read, release["id"])
    check_files(read, verify, tag, before, files, pub)
    if not release["draft"]:
        return f"{tag} was already published, with this run's files; nothing was changed."

    need(assets_of(read, release["id"]) == before, "a file on the draft changed during the check; nothing was published.")
    now = json.loads(read(where))
    need(now["draft"] and now["tag_name"] == tag and same_text(now["body"], body),
         "the draft changed during the check; nothing was published.")
    check_tag(read, tag, env.get("GITHUB_SHA"))
    data = json.dumps({"draft": False, "prerelease": False, "make_latest": "true" if latest else "false"})
    lost = None
    try:
        api(where, "-X", "PATCH", "--input", "-", data=data.encode())
    except Refused as e:
        lost = e
    # What GitHub holds decides, not its answer, which can get lost.
    try:
        for wait in (0, 2, 5):
            sleep(wait)
            now = json.loads(read(where))
            if not now["draft"]:
                break
        after = assets_of(read, release["id"])
    except Refused as e:
        raise Refused(f"{e} {tag} may already be published: re-run this job, which looks and goes on from there.") from e
    need(not now["draft"], f"{lost or 'GitHub answered, but nothing changed.'} {tag} is still a draft: re-run this job.")
    need(now["tag_name"] == tag and same_text(now["body"], body) and after == before,
         f"{tag} is published, but it changed at that moment: compare it with this run before anything else.")
    if not latest:
        return f"{tag} is published. A higher version stays the latest release."
    try:
        for wait in (0, 2, 5, 10):
            sleep(wait)
            if json.loads(api(f"{REPO}/releases/latest"))["tag_name"] == tag:
                return f"{tag} is published, as the latest release."
    except Refused:
        pass  # It's out; only this question went unanswered.
    return f"{tag} is published. GitHub doesn't show it as the latest release yet: look at the releases page."


def main(argv, api=gh, verify=minisign, env=os.environ, sleep=time.sleep):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="do", required=True)
    for name in ("text", "publish"):
        c = sub.add_parser(name)
        c.add_argument("tag")
        c.add_argument("--dir", required=True)
        if name == "publish":
            c.add_argument("--files", required=True)
            c.add_argument("--pub", required=True)
    a = p.parse_args(argv)
    try:
        if a.do == "text":
            print(notes(a.dir, a.tag))
        else:
            print(publish(api, verify, a.tag, a.dir, a.files, a.pub, env, sleep))
        return 0
    except Refused as e:
        # One plain line: a name from GitHub can't start a workflow command.
        why = re.sub(r"[^\x20-\x7e]", "?", str(e))
        print(f"::error::{why}" if env.get("GITHUB_ACTIONS") == "true" else f"Refused: {why}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
