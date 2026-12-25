#!/usr/bin/env python3
"""Whether a commit is ready for a release tag, asked before the tag is made.

  python3 .github/scripts/release_ready.py vX.Y.Z[-rc.N] [COMMIT]

COMMIT is the one to be tagged (default: HEAD). Run `git fetch --tags origin`
first. It only reads: it never makes a tag, a push or a release.

What a tag is refused for is written down once, in release.yml's first job
(package-gate). This runs that job's own steps, as they are in the commit to be
tagged, in a throwaway checkout of it, with the tag to come in place of the real
one. Unlike the job it goes on after a refusal, so one run names everything.
Then it asks whether main has moved on to a higher version, and GitHub whether
the tag is free and whether the checks that a merge needs succeeded on the
commit.

The last line is READY (exit 0), NOT READY (1), or NOT KNOWN (2) when nothing
was refused but something couldn't be found out.
"""
import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

REPOSITORY = "dvortsis/lodestar-v2"
WORKFLOW = ".github/workflows/release.yml"
JOB = "package-gate"
# What a merge into main and a release line need (CLAUDE.md, "Merging").
REQUIRED = ("ci-ok", "web-ok", "e2e-ok", "runner-guard")
OK, REFUSED, UNKNOWN = "ok", "NO", "??"


def run(*cmd, **kw):
    return subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", **kw)


def applies(cond, tag):
    """Whether a step of package-gate runs for `tag`; None for a condition
    this doesn't know, which is then reported and never guessed."""
    cond = " ".join(str(cond).split())
    known = {
        "": True,
        "startsWith(github.ref, 'refs/tags/')": True,
        "startsWith(github.ref, 'refs/tags/') && !contains(github.ref_name, '-')": "-" not in tag,
        # The Gate step says `true` for every tag.
        "steps.gate.outputs.run == 'true'": True,
    }
    return known.get(cond)


def steps_env(env):
    """A step's `env` for the push of a tag; None if it needs something else.
    Outside a pull request, github.event.pull_request.* is empty."""
    out = {}
    for key, value in (env or {}).items():
        value = str(value)
        if value == "${{ github.event_name }}":
            value = "push"
        elif re.fullmatch(r"\$\{\{ (join\()?github\.event\.pull_request\.[a-z.*]+(, ',')?\)? \}\}", value):
            value = ""
        elif "${{" in value:
            return None
        out[key] = value
    return out


def gate(folder, tag, commit):
    """package-gate's steps, run in `folder`: (state, name, detail) each."""
    import yaml  # here, so that the tests of the rest need nothing
    jobs = yaml.safe_load((folder / WORKFLOW).read_text(encoding="utf-8"))["jobs"]
    with tempfile.TemporaryDirectory() as tmp:
        for i, step in enumerate(jobs[JOB]["steps"]):
            if "run" not in step:
                continue  # the checkout, which `folder` is
            name = step.get("name", f"step {i + 1}")
            wanted, env = applies(step.get("if", ""), tag), steps_env(step.get("env"))
            if wanted is False:
                continue
            if wanted is None or env is None or "${{" in step["run"]:
                yield UNKNOWN, name, "this script doesn't know how the step runs: teach it, or check by hand"
                continue
            env = {**os.environ, **env, "GITHUB_REF": f"refs/tags/{tag}", "GITHUB_REF_NAME": tag, "GITHUB_SHA": commit,
                   "GITHUB_EVENT_NAME": "push", "GITHUB_RUN_NUMBER": "0", "GITHUB_REPOSITORY": REPOSITORY,
                   "GITHUB_OUTPUT": str(Path(tmp, "output")), "GITHUB_STEP_SUMMARY": str(Path(tmp, "summary")),
                   "RUNNER_TEMP": tmp, "PYTHONDONTWRITEBYTECODE": "1"}
            done = run("bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step["run"], cwd=folder, env=env)
            said = [ln.replace("::error::", "").strip() for ln in (done.stderr + done.stdout).splitlines() if ln.strip()]
            errors = [ln.split("::error::", 1)[1] for ln in (done.stderr + done.stdout).splitlines() if "::error::" in ln]
            if done.returncode == 0:
                yield OK, name, ""
            else:
                yield REFUSED, name, "\n".join(errors or said[-5:]) or f"exit {done.returncode}"


def checks(answer):
    """The required checks of a commit, from GitHub's list of its check runs.
    A name can be there several times: the newest counts. None: no answer."""
    if answer is None:
        yield UNKNOWN, "GitHub's checks on the commit", "GitHub didn't answer (gh api): look at the commit's page"
        return
    for name in REQUIRED:
        runs = [c for c in answer if c.get("name") == name and (c.get("app") or {}).get("slug") == "github-actions"]
        if not runs:
            yield UNKNOWN, f"check {name}", "it never ran on this commit"
            continue
        newest = max(runs, key=lambda c: (c.get("started_at") or "", c.get("id") or 0))
        if newest.get("status") != "completed":
            yield UNKNOWN, f"check {name}", f"it's still {newest.get('status')}"
        elif newest.get("conclusion") != "success":
            yield REFUSED, f"check {name}", f"it ended with {newest.get('conclusion')}"
        else:
            yield OK, f"check {name}", ""


def check_runs(commit):
    """Every check run on the commit, or None."""
    out = []
    for page in range(1, 21):
        done = run("gh", "api", f"repos/{REPOSITORY}/commits/{commit}/check-runs?per_page=100&page={page}")
        try:
            runs = json.loads(done.stdout)["check_runs"] if done.returncode == 0 else None
        except (ValueError, KeyError, TypeError):
            runs = None
        if runs is None:
            return None
        out += runs
        if len(runs) < 100:
            return out
    return None


def main_ahead(tag, cargo):
    """Whether main's version is above the release's: otherwise a nightly, made
    from main after the release line left it, counts as older than this release
    and is offered it. `cargo`: main's Cargo.toml, or None."""
    name = "main carries a higher version"
    m = re.search(r'^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"', cargo or "", re.M)
    if not m:
        yield UNKNOWN, name, "origin/main's Cargo.toml has no version that can be read"
        return
    main = tuple(int(n) for n in m.groups())
    release = tuple(int(n) for n in tag[1:].split("-")[0].split("."))
    if main > release:
        yield OK, name, ""
    else:
        yield REFUSED, name, (f"main is at {'.'.join(m.groups())}. Set the next version there first "
                              "(.github/scripts/set_version.py), by a pull request")


def free(tag, listed):
    """Whether the tag is still free, from `git ls-remote --tags origin`; None: no answer."""
    if listed is None:
        yield UNKNOWN, "the tag is free", "origin didn't answer"
    elif any(ln.split("\t")[-1] in (f"refs/tags/{tag}", f"refs/tags/{tag}^{{}}") for ln in listed.splitlines()):
        yield REFUSED, "the tag is free", f"{tag} exists already. A tag is never moved: take the next version"
    else:
        yield OK, "the tag is free", ""


def verdict(results):
    states = {state for state, _, _ in results}
    return ("NOT READY", 1) if REFUSED in states else ("NOT KNOWN", 2) if UNKNOWN in states or not results else ("READY", 0)


def show(results, tag, commit):
    for state, name, detail in results:
        print(f"{state}  {name}")
        for line in detail.splitlines():
            print(f"      {line}")
    word, code = verdict(results)
    print(f"\n{word}: {tag} on {commit}")
    return code


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("tag")
    p.add_argument("commit", nargs="?", default="HEAD")
    args = p.parse_args()
    if not re.fullmatch(r"v\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?", args.tag):
        p.error(f"{args.tag} isn't vX.Y.Z or vX.Y.Z-rc.N")
    found = run("git", "rev-parse", "--verify", "--quiet", "--end-of-options", f"{args.commit}^{{commit}}")
    if found.returncode:
        p.error(f"no commit {args.commit} here: git fetch --tags origin")
    commit, results = found.stdout.strip(), []
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp, "checkout")
        made = run("git", "worktree", "add", "--quiet", "--detach", str(folder), commit)
        if made.returncode:
            print(made.stderr, file=sys.stderr)
            results.append((UNKNOWN, "release.yml's own checks", "the commit couldn't be checked out"))
        else:
            try:
                results += gate(folder, args.tag, commit)
            finally:
                run("git", "worktree", "remove", "--force", str(folder))
    cargo = run("git", "show", "refs/remotes/origin/main:Cargo.toml")
    results += main_ahead(args.tag, cargo.stdout if cargo.returncode == 0 else None)
    listed = run("git", "ls-remote", "--tags", "origin")
    results += free(args.tag, listed.stdout if listed.returncode == 0 else None)
    results += checks(check_runs(commit))
    return show(results, args.tag, commit)


if __name__ == "__main__":
    sys.exit(main())
