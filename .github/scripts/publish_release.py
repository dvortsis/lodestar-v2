#!/usr/bin/env python3
"""Publish a draft release the owner started (docs/owner-decisions.md §2.130).

The owner pushes the version's tag and approves the release run in GitHub's
`release` environment. This puts the text of docs/releases/<tag>.md (from
main) into the draft that run made, and publishes it. The build runner alone
may pass --publish: this looks for its marker, and .claude/hooks/merge-guard.sh
lets only the runner run it that way. Without it, this only checks and prints
the text.

It refuses unless all of these hold:
- the tag is a final version (vX.Y.Z), and exactly one release has it: a draft;
- the owner's push of that tag started the release run, at the tag's commit;
- the image and the draft are finished, and no job but the update manifest is
  waiting, failed or cancelled;
- every file was uploaded by the release run, belongs to this version, and
  the checksums and their signature are there.
It never creates, deletes or replaces a release or a file, and never approves
anything.

Usage: python3 -I .github/scripts/publish_release.py vX.Y.Z [--publish]
"""

import json
import os
import re
import subprocess
import sys

REPO = "repos/dvortsis/lodestar-v2"
OWNER = "dvortsis"
BOT = "github-actions[bot]"
VERSION = re.compile(r"v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)")
MANIFEST_JOB = "update manifest"
NEEDED_JOBS = ("publish (amd64 + arm64)", "draft GitHub release")
SUMS = ("SHA256SUMS", "SHA256SUMS.minisig")
# The update manifest carries the text, 16 KiB at most (release.yml).
MAX_NOTES = 16 * 1024


class Refused(Exception):
    pass


def gh(path, *args, data=None):
    """`gh api`'s answer as text."""
    done = subprocess.run(["gh", "api", path, *args], input=data, capture_output=True, text=True, check=False)
    if done.returncode != 0:
        raise Refused(f"GitHub refused {path}: {done.stderr.strip()}")
    return done.stdout


def pages(api, path, key=None):
    """Every item of a paged list."""
    out, page = [], 1
    while True:
        got = json.loads(api(f"{path}{'&' if '?' in path else '?'}per_page=100&page={page}"))
        items = got[key] if key else got
        out += items
        if len(items) < 100:
            return out
        page += 1


def need(ok, why):
    if not ok:
        raise Refused(why)


def number(tag):
    return tuple(int(n) for n in VERSION.fullmatch(tag).groups())


def notes(text, tag):
    """The release text: the file without its front matter and its title."""
    m = re.match(r"---\r?\n.*?\n---\s+# ([^\n]*)\n\s*(.*)", text, re.S)
    need(m, f"docs/releases/{tag}.md doesn't start with front matter and a title.")
    title, body = m.group(1), m.group(2).strip()
    need(re.search(rf"(?<![\d.])v?{re.escape(tag[1:])}(?![\d.]*\d)", title), f"the text's title doesn't name {tag}.")
    need(body.startswith("## "), "the text doesn't start with a section.")
    need(len(body.encode()) <= MAX_NOTES, "the text is over 16 KiB.")
    return body


def check(api, tag):
    """The draft's id, its text, and whether it becomes the latest release."""
    need(VERSION.fullmatch(tag), "the version must look like v1.2.3.")
    releases = pages(api, f"{REPO}/releases")
    mine = [r for r in releases if r["tag_name"] == tag]
    need(len(mine) == 1, f"{len(mine)} releases have the tag {tag}, not one.")
    draft = mine[0]
    need(draft["draft"], f"{tag} is already published; nothing was changed.")
    need(not draft["prerelease"], f"{tag} is marked as a pre-release.")
    need(draft["name"] == f"Lodestar {tag[1:]}", f"the draft is called {draft['name']!r}.")
    need(draft["author"]["login"] == BOT, "the release run didn't make this draft.")

    commit = json.loads(api(f"{REPO}/commits/refs/tags/{tag}"))["sha"]
    runs = [r for r in pages(api, f"{REPO}/actions/workflows/release.yml/runs?event=push&head_sha={commit}",
                             "workflow_runs") if r["head_branch"] == tag]
    need(len(runs) == 1, f"{len(runs)} release runs were started by the push of {tag}, not one.")
    run = runs[0]
    need(run["head_sha"] == commit, "the release run's commit isn't the tag's.")
    need(run["actor"]["login"] == OWNER, "the owner didn't start this release run.")
    jobs = {j["name"]: j for j in pages(api, f"{REPO}/actions/runs/{run['id']}/jobs?filter=latest", "jobs")}
    for name in NEEDED_JOBS:
        need(jobs.get(name, {}).get("conclusion") == "success", f"the job {name!r} hasn't succeeded.")
    for name, job in jobs.items():
        need(name == MANIFEST_JOB or job["conclusion"] in ("success", "skipped"),
             f"the job {name!r} is {job['conclusion'] or job['status']}.")

    assets = pages(api, f"{REPO}/releases/{draft['id']}/assets")
    names = {a["name"] for a in assets}
    for a in assets:
        need(a["name"] in SUMS or a["name"].startswith(f"lodestar-{tag[1:]}-"), f"{a['name']} isn't a file of {tag}.")
        need(a["state"] == "uploaded" and a["size"] > 0, f"{a['name']} isn't fully uploaded.")
        need(a["uploader"]["login"] == BOT, f"the release run didn't upload {a['name']}.")
    for name in SUMS:
        need(name in names, f"{name} is missing.")
    files = {n for n in names if n not in SUMS and not n.endswith(".sha256")}
    need(files, "the draft has no packages.")
    for n in names - set(SUMS):
        need(n.endswith(".sha256") and n[:-len(".sha256")] in files or f"{n}.sha256" in names,
             f"{n} has no checksum file, or is one without its file.")

    text = api(f"{REPO}/contents/docs/releases/{tag}.md?ref=main", "-H", "Accept: application/vnd.github.raw+json")
    out = [r["tag_name"] for r in releases
           if not r["draft"] and not r["prerelease"] and VERSION.fullmatch(r["tag_name"])]
    return draft["id"], notes(text, tag), all(number(t) < number(tag) for t in out), len(assets)


def publish(api, tag, release, body, latest):
    data = json.dumps({"body": body, "draft": False, "prerelease": False, "make_latest": "true" if latest else "false"})
    got = json.loads(api(f"{REPO}/releases/{release}", "-X", "PATCH", "--input", "-", data=data))
    need(got["tag_name"] == tag and not got["draft"], f"GitHub answered, but {tag} isn't published.")
    need((got["body"] or "").replace("\r\n", "\n").strip() == body, f"{tag} is published, but its text differs.")
    if latest:
        need(json.loads(api(f"{REPO}/releases/latest"))["tag_name"] == tag,
             f"{tag} is published, but GitHub doesn't show it as the latest yet.")
    return got["html_url"]


def is_runner():
    home = os.environ.get("HOME", "")
    return bool(home) and os.path.isfile(os.path.join(home, ".lodestar-runner"))


def main(argv, api=gh):
    if len(argv) not in (1, 2) or argv[1:] not in ([], ["--publish"]):
        print(__doc__, file=sys.stderr)
        return 2
    tag = argv[0]
    try:
        need(len(argv) == 1 or is_runner(), "only the build runner publishes a release.")
        release, body, latest, count = check(api, tag)
        if len(argv) == 1:
            print(f"{body}\n\n{tag}: {count} files, ready to publish{' as the latest release' if latest else ''}.")
            return 0
        print(f"{tag} is published: {publish(api, tag, release, body, latest)}")
        return 0
    except Refused as e:
        print(f"Not published by this command, or not as planned: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
