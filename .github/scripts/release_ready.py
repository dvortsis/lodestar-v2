#!/usr/bin/env python3
"""Whether a commit is ready for a release tag, asked before the tag is made.

  python3 .github/scripts/release_ready.py vX.Y.Z[-rc.N] [COMMIT]

COMMIT is the one to be tagged (default: HEAD). It only reads: it never makes a
tag, a push or a release.

What a tag is refused for is written down once, in release.yml's first job
(package-gate). This runs that job's own steps, as they are in the commit to be
tagged, in a throwaway checkout of it, with the tag to come in place of the real
one. Unlike the job it goes on after a refusal, so one run names everything. A
commit must be on main or a release line, or be the head of an open pull request
that a release line can be moved to by fast-forward; no other is run at all.
Then it asks whether main has moved on to a higher version, whether the tag is
free, and whether the checks that a merge needs succeeded on this commit.

The last line is READY (exit 0), NOT READY (1), or NOT KNOWN (2) when nothing
was refused but something isn't settled.
"""
import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import urllib.parse
from pathlib import Path

REPOSITORY = "dvortsis/lodestar-v2"
WORKFLOW = ".github/workflows/release.yml"
JOB = "package-gate"
# What a merge into main and a release line need (CLAUDE.md, "Merging"), and the workflow each is in.
REQUIRED = {"ci-ok": "ci.yml", "web-ok": "web.yml", "e2e-ok": "e2e.yml", "runner-guard": "runner-guard.yml"}
PULL_REQUEST_ONLY = "e2e-ok"  # e2e.yml skips it for every other event
BASE_CHANGED = {"base_ref_changed", "base_ref_force_pushed", "automatic_base_change_succeeded"}
ON_LINE = "Tag is on main or a release line"  # package-gate's step
LINE = re.compile(r"refs/heads/(main|release/v\d+\.\d+(\.\d+)?)")
FETCH = ("git fetch --prune origin '+refs/heads/main:refs/remotes/origin/main' "
         "'+refs/heads/release/*:refs/remotes/origin/release/*' '+refs/tags/v*:refs/tags/v*'")
# The keys of release.yml this knows how to follow. Any other could change what a step does.
KNOWN = {"workflow": {"name", "on", True, "permissions", "concurrency", "env", "jobs"},
         "job": {"name", "runs-on", "timeout-minutes", "outputs", "steps"},
         "run step": {"name", "id", "if", "env", "run"}, "checkout": {"name", "uses", "with"}}
OK, REFUSED, UNKNOWN, LATER = "ok", "NO", "??", "--"


def run(*cmd, **kw):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", **kw)
    except FileNotFoundError:
        return subprocess.CompletedProcess(cmd, 127, "", f"{cmd[0]} isn't installed")


def ancestor(a, b):
    """Whether commit `a` is in the history of `b`; None when git can't tell."""
    return {0: True, 1: False}.get(run("git", "merge-base", "--is-ancestor", a, b).returncode)


# --- release.yml's own steps ---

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


def strange(kind, part):
    return sorted(str(k) for k in set(part) - KNOWN[kind])


def gate(folder, tag, commit):
    """package-gate's steps, run in `folder`: (state, name, detail) each."""
    try:
        import yaml
    except ImportError:
        yield UNKNOWN, "release.yml's own checks", "Python's yaml module is missing"
        return
    flow = yaml.safe_load((folder / WORKFLOW).read_text(encoding="utf-8"))
    job, shared = flow["jobs"][JOB], steps_env(flow.get("env"))
    odd = strange("workflow", flow) + strange("job", job)
    if odd or shared is None:
        yield UNKNOWN, "release.yml's own checks", f"this script doesn't know {odd or 'its env'} there: teach it"
        return
    with tempfile.TemporaryDirectory() as tmp:
        for i, step in enumerate(job["steps"]):
            name = step.get("name", f"step {i + 1}")
            if "uses" in step:
                plain = set(step.get("with") or {}) <= {"fetch-depth", "persist-credentials"}
                if strange("checkout", step) or not plain or not step["uses"].startswith("actions/checkout@"):
                    yield UNKNOWN, name, f"this script doesn't know what {step['uses']} does there: teach it"
                continue  # the checkout, which `folder` is
            wanted, env = applies(step.get("if", ""), tag), steps_env(step.get("env"))
            if strange("run step", step) or wanted is None or env is None or "${{" in step["run"]:
                yield UNKNOWN, name, "this script doesn't know how the step runs: teach it, or check by hand"
                continue
            if not wanted:
                continue
            # Nothing else of this session: no token, and no setting GitHub doesn't have either.
            env = {**{k: os.environ[k] for k in ("PATH", "HOME", "LANG", "LC_ALL") if k in os.environ}, **shared, **env,
                   "GITHUB_REF": f"refs/tags/{tag}", "GITHUB_REF_NAME": tag, "GITHUB_SHA": commit,
                   "GITHUB_EVENT_NAME": "push", "GITHUB_RUN_NUMBER": "0", "GITHUB_REPOSITORY": REPOSITORY,
                   "GITHUB_OUTPUT": str(Path(tmp, "output")), "GITHUB_STEP_SUMMARY": str(Path(tmp, "summary")),
                   "RUNNER_TEMP": tmp, "TMPDIR": tmp, "PYTHONDONTWRITEBYTECODE": "1"}
            # pipefail: stricter than GitHub, which runs these with -e alone.
            done = run("bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step["run"], cwd=folder, env=env)
            said = [ln.strip() for ln in (done.stderr + done.stdout).splitlines() if ln.strip()]
            errors = [ln.split("::error::", 1)[1] for ln in said if "::error::" in ln]
            if done.returncode == 0:
                yield OK, name, ""
            else:
                yield REFUSED, name, "\n".join(errors or said[-5:]) or f"exit {done.returncode}"


def own_checks(tag, commit):
    """gate() in a throwaway checkout of the commit."""
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp, "checkout")
        made = run("git", "worktree", "add", "--quiet", "--detach", str(folder), commit)
        if made.returncode:
            return [(UNKNOWN, "release.yml's own checks", f"the commit couldn't be checked out: {made.stderr.strip()}")]
        try:
            return list(gate(folder, tag, commit))
        finally:
            run("git", "worktree", "remove", "--force", str(folder))


# --- origin ---

def refs(text):
    """`git ls-remote`'s or for-each-ref's lines as {ref: object}."""
    pairs = (ln.split() for ln in text.splitlines() if ln.strip() and not ln.endswith("^{}"))
    return {name: sha for sha, name in pairs}


def current(origin, here):
    """That this clone's main, release lines and version tags are origin's now."""
    def relevant(all_):
        return {n: s for n, s in all_.items() if LINE.fullmatch(n) or n.startswith("refs/tags/v")}
    theirs, ours = relevant(origin), relevant(here)
    if "refs/heads/main" not in theirs or not any(n.startswith("refs/tags/v") for n in theirs):
        yield UNKNOWN, "this clone is up to date", "origin didn't name main and the version tags"
        return
    differ = sorted(n for n in theirs.keys() | ours.keys() if theirs.get(n) != ours.get(n))
    if differ:
        yield UNKNOWN, "this clone is up to date", f"{', '.join(differ[:5])} differ from origin's. Run this first:\n{FETCH}"
    else:
        yield OK, "this clone is up to date", ""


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


# --- GitHub's checks ---

def listed(path, key):
    """Every item of a list GitHub hands out in pages, or None: no part of one counts."""
    out = []
    for page in range(1, 21):
        done = run("gh", "api", f"repos/{REPOSITORY}/{path}per_page=100&page={page}")
        try:
            answer = json.loads(done.stdout) if done.returncode == 0 else None
            got = answer if key is None else answer[key]
            total = None if key is None else answer["total_count"]
        except (ValueError, KeyError, TypeError):
            return None
        if not isinstance(got, list):
            return None
        out += got
        if len(got) < 100:
            return out if total in (None, len(out)) else None
    return None


def checks(runs, results, tests_commit):
    """The required checks of a commit. `runs`: its workflow runs; `results`:
    its check runs; `tests_commit`: whether a pull request's run tested the
    commit itself and not a merge with something else. None: no answer."""
    if runs is None or results is None:
        yield UNKNOWN, "GitHub's checks on the commit", "GitHub didn't answer (gh api): look at the commit's page"
        return
    for name, file in REQUIRED.items():
        title, latest = f"check {name}", {}
        mine = [r for r in runs if r["path"].split("@")[0] == f".github/workflows/{file}"]
        for r in mine:
            if r["event"] not in latest or r["run_number"] > latest[r["event"]]["run_number"]:
                latest[r["event"]] = r
        if any(r["status"] != "completed" for r in mine):
            yield UNKNOWN, title, "a run of it is still going"
            continue
        if "pull_request" in latest and not tests_commit:
            del latest["pull_request"]
            why = "its pull request's run may have tested a merge, not this commit"
        else:
            why = "no pull request's run on this commit" if name == PULL_REQUEST_ONLY else "it never ran on this commit"
        ends = {}
        for event, r in latest.items():
            if name == PULL_REQUEST_ONLY and event != "pull_request":
                ends[event] = {str(r["conclusion"])}
            else:
                ends[event] = {str(c["conclusion"]) for c in results if c["name"] == name
                               and c["check_suite"]["id"] == r["check_suite_id"]} or {"no result"}
        said = set().union(*ends.values())
        if said - {"success"}:
            yield (UNKNOWN if said & {"success", "no result"} else REFUSED, title,
                   ", ".join(f"{event}: {' and '.join(sorted(end))}" for event, end in sorted(ends.items())))
        elif not ends or (name == PULL_REQUEST_ONLY and "pull_request" not in ends):
            yield UNKNOWN, title, f"{why}: it needs a new pull request against the release line, with a new commit that has the whole line in it"
        else:
            yield OK, title, ""


def tested_itself(commit, pulls, origin):
    """Whether every pull request with this head has a base that the commit
    holds already: then the merge GitHub tested is the commit. GitHub names only
    the present base, so one whose base was ever changed doesn't count."""
    def same_base(number):
        events = listed(f"issues/{number}/events?", None)
        return events is not None and not any(e["event"] in BASE_CHANGED for e in events)
    mine = [p for p in pulls or [] if p["head"]["sha"] == commit]
    return bool(mine) and all(
        ancestor(origin.get(f"refs/heads/{p['base']['ref']}", p["base"]["sha"]), commit) and same_base(p["number"])
        for p in mine)


def line_to_move(commit, pulls, origin):
    """The release line an open pull request with this head is against, when
    the line can be moved to the commit by fast-forward; else None."""
    for p in pulls or []:
        ref = f"refs/heads/{p['base']['ref']}"
        if (p["head"]["sha"] == commit and p["state"] == "open" and LINE.fullmatch(ref)
                and p["base"]["ref"] != "main" and ref in origin and ancestor(origin[ref], commit)):
            return p["base"]["ref"]
    return None


def look(tag, commit):
    """Every result, in the order it's shown."""
    asked = run("git", "ls-remote", "origin")
    origin = refs(asked.stdout) if asked.returncode == 0 else {}
    here = run("git", "for-each-ref", "--format=%(objectname) %(refname)", "refs/remotes/origin/", "refs/tags/")
    ours = {n.replace("refs/remotes/origin/", "refs/heads/"): s for n, s in refs(here.stdout).items()}
    out = list(current(origin, ours))
    runs = listed(f"actions/runs?head_sha={commit}&", "workflow_runs")
    if runs is not None:  # a fork's runs say nothing about this repository's branches
        runs = [r for r in runs if (r["head_repository"] or {}).get("full_name") == REPOSITORY]
    # By the runs' branches: a commit's own list leaves out a closed pull request.
    pulls = None if runs is None else []
    for branch in sorted({r["head_branch"] for r in runs or [] if r["event"] == "pull_request"}):
        found = listed(f"pulls?state=all&head={REPOSITORY.split('/')[0]}:{urllib.parse.quote(branch)}&", None)
        pulls = None if found is None or pulls is None else pulls + found
    lines = [ancestor(commit, sha) for name, sha in origin.items() if LINE.fullmatch(name)]
    def values(line):
        return f"For the owner's script: version {tag}, commit {commit}, {line} now at {origin[f'refs/heads/{line}']}"
    if True in lines:
        on = [n for n, there in zip((n for n in origin if LINE.fullmatch(n)), lines) if there and n != "refs/heads/main"]
        said = "\n".join(values(n.removeprefix("refs/heads/")) for n in on)
        out += [(s, n, said if n == ON_LINE and s == OK else why) for s, n, why in own_checks(tag, commit)]
    elif lines and None not in lines and (line := line_to_move(commit, pulls, origin)):
        for state, name, detail in own_checks(tag, commit):
            if name == ON_LINE and state == REFUSED:
                state, detail = LATER, f"only after {line} is moved to this commit, by fast-forward.\n{values(line)}"
            out.append((state, name, detail))
    elif lines and None not in lines and pulls is not None:
        out.append((REFUSED, "the commit is on main or a release line", "it's on neither, and no open pull request's "
                    "checks were run on it that a release line can be moved to. So nothing of it was run"))
    else:
        out.append((UNKNOWN, "the commit is on main or a release line", f"git or GitHub can't tell. Run this first:\n{FETCH}"))
    cargo = run("git", "show", "refs/remotes/origin/main:Cargo.toml")
    out += main_ahead(tag, cargo.stdout if cargo.returncode == 0 else None)
    if not any(n.startswith("refs/tags/v") for n in origin):
        out.append((UNKNOWN, "the tag is free", "origin didn't name its tags"))
    elif f"refs/tags/{tag}" in origin:
        out.append((REFUSED, "the tag is free", f"{tag} exists already. A tag is never moved: take the next version"))
    else:
        out.append((OK, "the tag is free", ""))
    out += checks(runs, listed(f"commits/{commit}/check-runs?", "check_runs"), tested_itself(commit, pulls, origin))
    return out


def show(results, tag, commit):
    for state, name, detail in results:
        print(f"{state}  {name}")
        for line in detail.splitlines():
            print(f"      {line}")
    states = {state for state, _, _ in results}
    word, code = (("NOT READY", 1) if REFUSED in states else ("NOT KNOWN", 2) if UNKNOWN in states or not results
                  else ("READY, once the line is moved" if LATER in states else "READY", 0))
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
        p.error(f"no commit {args.commit} here. Run this first:\n{FETCH}")
    commit = found.stdout.strip()
    return show(look(args.tag, commit), args.tag, commit)


if __name__ == "__main__":
    sys.exit(main())
