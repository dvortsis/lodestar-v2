#!/usr/bin/env python3
"""runner-guard: only bench-10m.yml may use the dedicated benchmark runner.

M8-PERF-3, mitigation (c) of plan 2026-11-06-m8-hardening §5 OQ1 (owner,
docs/owner-decisions.md §2.47). The self-hosted runner carries one label,
LABEL. On a user-owned public repository GitHub can't restrict a runner to
one workflow, so any workflow that names the label can run on it. This
check fails when:

- a workflow other than bench-10m.yml names the label anywhere (any case,
  any form: a string, a list, a `group:`/`labels:` mapping, a matrix value,
  an expression, a comment), or a file under .github/ other than the guard
  itself does;
- a job in another workflow could reach a self-hosted runner: `runs-on`
  names `self-hosted`, uses a `group:`/`labels:` mapping, names anything but
  a GitHub-hosted image, or is an expression that isn't `matrix.<key>` over
  a literal matrix (`exclude:`, which can only remove entries, is the one
  part of a matrix that may be an expression);
- a module that would shadow the standard library (or PyYAML) sits where
  the changes job's Python, or this guard's, would import it first;
- a job calls a reusable workflow from another repository (its jobs pick
  their own runners, out of sight of this check);
- bench-10m.yml itself could run code from a pull request or a fork, or
  holds more than it needs (see check_bench), or its labelled job doesn't
  need the pinned hosted `gate` job that checks the exact ref (gate_problems;
  X-sec-S5-08-09);
- a step in any workflow uses an action that isn't pinned to a full commit
  SHA (a local `./` action and a `docker://` image pinned by digest are
  fine), or a workflow has no top-level `permissions:` mapping;
- a job other than release.yml's `publish` can hold `packages: write`, or a
  job other than release.yml's `publish` and `package-attest` can hold
  `attestations: write`, or another release.yml job `id-token: write`;
- release.yml's `package-attest` holds more than it needs, runs anything but
  the per-artifact download, check and attestation of the packages, can pass
  without attesting, or the draft release doesn't run only on its success
  (attest_problems, draft_problems);
- release.yml runs on an event it doesn't name, sets a workflow env other
  than its own or workflow defaults, merges the SBOM artifacts with others, or
  uploads more than the SBOMs from an SBOM job, lets another job download the
  SBOMs, or publishes an update manifest on any condition but MANIFEST_IF,
  which waits for the attestation's success (release_settings_problems);
- anything but release.yml's `update-manifest` can publish a release with
  publish_release.py, or that job does it in any way but PUBLISH_STEPS: a
  final version's tag only, checked first, without the signing key
  (publish_release_problems, release_caller_problems);
- release.yml's `publish` doesn't push by digest, check, attest and only
  then tag, in that order (publish_order_problems), or a tag's images don't
  wait for its draft release, which waits for every other job's success
  (PUBLISH_IF, DRAFT_IF, succeeded_before_draft), or a job or step there
  has continue-on-error;
- two release.yml jobs can wait for the owner's approval at the same time
  (approval_problems);
- release.yml or status-connector-deploy.yml loses one of the settings that
  keep publishing and deploying on the reviewed path (see release_problems
  and deploy_problems; X-sec-S5-05-07).

Known limit: under pull_request a PR controls its own workflows and its own
copy of this guard, so the guard is a tripwire, not a wall.

It is a detector, not a barrier: a pushed branch runs its workflows at the
same time as this check (OQ1). The barriers are the isolated, ephemeral
machine, the release-line ruleset and the fork-PR approval setting
(docs/operations/bench-runner.md).

Usage: python3 .github/scripts/runner_guard.py [ROOT]
Exit status 0 when clean, 1 with one line per problem.
"""

import hashlib
import importlib.machinery
import json
import re
import sys
from pathlib import Path

import yaml

LABEL = "lodestar-bench-10m"
BENCH = "bench-10m.yml"
# Files that must name the label: the bench workflow, the guard and its test.
NAMES_LABEL = {
    ".github/workflows/" + BENCH,
    ".github/scripts/runner_guard.py",
    ".github/scripts/test_runner_guard.py",
}
# GitHub-hosted images, by name. A self-hosted runner registered with
# --no-default-labels answers to none of these.
HOSTED = re.compile(r"^(ubuntu|windows|macos)-(latest|\d+(\.\d+)?(-arm)?|\d+-(large|xlarge|arm64))$")
MATRIX_REF = re.compile(r"^\$\{\{\s*matrix\.([\w-]+)\s*\}\}$")

BENCH_TRIGGERS = {"push", "schedule", "workflow_dispatch"}
BENCH_PUSH_BRANCHES = ["release/v[0-9]+.[0-9]+", "release/v[0-9]+.[0-9]+.[0-9]+"]
BENCH_INPUTS = {"smoke_only", "search_only"}
# A release line: release/v1.0 or release/v0.5.1, never release/v052-rc1.
_REL = ("(startsWith(github.ref, 'refs/heads/release/v') && contains(github.ref_name, '.') "
        "&& !contains(github.ref_name, '-'))")
REF_IF = (
    "(github.event_name == 'schedule' && github.ref == 'refs/heads/main') || "
    f"(github.event_name == 'push' && {_REL}) || "
    f"(github.event_name == 'workflow_dispatch' && (github.ref == 'refs/heads/main' || {_REL}))"
)
# The hosted job every job on the label needs: it checks the exact ref with
# GATE_REF (X-sec-S5-08-09). Its one step is pinned
# whole: GATE_RUN, run by bash with GATE_ENV.
GATE_JOB = "gate"
GATE_REF = r"^refs/heads/(main|release/v[0-9]+\.[0-9]+(\.[0-9]+)?)$"
GATE_ENV = {"REF": "${{ github.ref }}", "EVENT": "${{ github.event_name }}"}
GATE_RUN = f"""\
set -euo pipefail
if [[ ! "$REF" =~ {GATE_REF} ]]; then
  echo "::error::Bench 10M runs only on main or a release line (release/v1.0, release/v0.5.1)"
  exit 1
fi
case "$EVENT" in
  schedule) [[ "$REF" == refs/heads/main ]] || {{ echo "::error::A scheduled run is main's only"; exit 1; }} ;;
  push) [[ "$REF" != refs/heads/main ]] || {{ echo "::error::A push runs on a release line only"; exit 1; }} ;;
  workflow_dispatch) ;;
  *) echo "::error::Event $EVENT isn't one Bench 10M runs on"; exit 1 ;;
esac
echo "ref ok"
"""
PINNED = re.compile(r"^[\w.-]+/[\w.-]+(/[\w./-]+)?@[0-9a-f]{40}$")
DOCKER_PINNED = re.compile(r"^docker://[^@\s]+@sha256:[0-9a-f]{64}$")

RELEASE = "release.yml"
PUBLISH_JOB = "publish"
PUBLISH_ENV = "${{ startsWith(github.ref, 'refs/tags/v') && 'release' || 'nightly' }}"
# publish's condition, whitespace collapsed: tags and main only, never a pull
# request, and on a tag only once the draft release is made (X-release-publish-needs).
PUBLISH_IF = ("!cancelled() && needs.smoke.result == 'success' && needs.build-arm64.result == 'success' && "
              "needs.package-gate.result == 'success' && github.event_name != 'pull_request' && "
              "((startsWith(github.ref, 'refs/tags/v') && needs.package-release.result == 'success') || "
              "(github.ref == 'refs/heads/main' && needs.package-release.result == 'skipped'))")
PUBLISH_NEEDS = {"smoke", "build-arm64", "package-gate", "package-release"}
# The packages' provenance (X-aud-release-provenance): the one other release.yml
# job that may hold id-token and attestations write. It runs no repository
# code, only these actions and its own shell steps, for tags and main only.
ATTEST_JOB = "package-attest"
OIDC_JOBS = (PUBLISH_JOB, ATTEST_JOB)
ATTEST_PERMISSIONS = {"contents": "read", "id-token": "write", "attestations": "write"}
# The events release.yml runs on (RELEASE_TRIGGERS), named one by one: a new
# trigger such as pull_request_target or workflow_run is never let in by a
# `!= 'pull_request'` test.
RELEASE_TRIGGERS = {"push", "schedule", "workflow_dispatch", "pull_request"}
RELEASE_PUSH = {"tags": ["v*.*.*"]}
ATTEST_IF = ("needs.package-gate.outputs.run == 'true' && "
             "(github.event_name == 'push' || github.event_name == 'schedule' || "
             "github.event_name == 'workflow_dispatch') && "
             "(github.ref == 'refs/heads/main' || startsWith(github.ref, 'refs/tags/v'))")
# The job's keys: no continue-on-error, env, defaults, strategy, outputs,
# container, services or reusable workflow; a fixed runner and timeout.
ATTEST_JOB_KEYS = {"name", "needs", "if", "runs-on", "timeout-minutes", "permissions", "steps"}
ATTEST_TIMEOUT = 15
ATTEST_USES = ("actions/download-artifact@", "actions/attest-build-provenance@")
# One download-artifact commit for the jobs that attest and release the
# packages; the attestation action's commit is publish's own.
DOWNLOAD_ARTIFACT = "actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333"
# Each artifact in its own folder: no merge-multiple, so one job's artifact
# can't add or replace a file another job built.
DOWNLOAD_WITH = {"pattern": "package-{linux-*,windows,sbom-*}", "path": "dist"}
# Its one shell step, pinned whole like the bench gate's: it checks each
# artifact holds exactly its own files, each matching its checksum, and
# writes the list the attestation reads. Nothing it runs comes from the
# repository or an artifact, and no artifact's file name reaches a workflow
# command unfiltered.
ATTEST_RUN_ENV = {"VERSION": "${{ needs.package-gate.outputs.version }}",
                  "MSI_VERSION": "${{ needs.package-gate.outputs.msi_version }}"}
ATTEST_RUN = """\
set -euo pipefail
# The MSI's name has only MAJOR.MINOR.PATCH (build-msi.ps1).
v=lodestar-$VERSION
subjects=("package-linux-x86_64/$v-x86_64-linux-musl.tar.gz" "package-linux-x86_64/$v-x86_64-linux-musl"
          "package-linux-aarch64/$v-aarch64-linux-musl.tar.gz" "package-linux-aarch64/$v-aarch64-linux-musl"
          "package-windows/lodestar-$MSI_VERSION-x86_64.msi" "package-windows/$v-x86_64-windows-portable.zip"
          "package-sbom-rust/$v-x86_64-linux-musl.cdx.json" "package-sbom-rust/$v-aarch64-linux-musl.cdx.json"
          "package-sbom-rust/$v-x86_64-windows.cdx.json" "package-sbom-web/$v-web-ui.cdx.json")
want=$(for s in "${subjects[@]}"; do printf '%s/\\n%s\\n%s.sha256\\n' "${s%/*}" "$s" "$s"; done | LC_ALL=C sort -u)
got=$(find . -mindepth 1 \\( -type d -printf '%P/\\n' -o -printf '%P\\n' \\) | LC_ALL=C sort)
if [ "$got" != "$want" ] || [ "$(find . -mindepth 1 -printf x | wc -c)" -ne "$(printf '%s\\n' "$want" | wc -l)" ]; then
  # Names come from the artifacts: printed filtered, never in a workflow command.
  echo "::error::The artifacts don't hold exactly the release's files; the differences follow"
  diff <(printf '%s\\n' "$want") <(printf '%s\\n' "$got") | tr -cd '[:alnum:]._/<> \\n-' || true
  exit 1
fi
: >"$RUNNER_TEMP/subjects.sha256"
for s in "${subjects[@]}"; do
  sum=$(cd "${s%/*}" && sha256sum -- "${s##*/}")
  [ "$(tr -d '\\r' <"$s.sha256")" = "$sum" ] ||
    { echo "::error::A file doesn't match its checksum file; its name follows"; printf '%s\\n' "$s" | tr -cd '[:alnum:]._/-'; echo; exit 1; }
  printf '%s\\n' "$sum" >>"$RUNNER_TEMP/subjects.sha256"
done
cat "$RUNNER_TEMP/subjects.sha256"
"""
ATTEST_WITH = {"subject-checksums": "${{ runner.temp }}/subjects.sha256"}
# What it attests: every package job's files and the SBOMs.
ATTEST_NEEDS = {"package-gate", "package-web", "package-sbom", "package-linux", "package-windows"}
# The draft release: only once every build, test and the attestation
# succeeded, each by name (a skipped or cancelled job is no success), from
# per-artifact folders merged by DRAFT_MERGE_RUN, which refuses two files of
# one name.
DRAFT_JOB = "package-release"
DRAFT_WAITS = ("smoke", "build-arm64", "package-linux", "package-windows", "package-sbom", ATTEST_JOB)
DRAFT_IF = ("!cancelled() && github.event_name != 'pull_request' && startsWith(github.ref, 'refs/tags/v') && "
            "needs.package-gate.result == 'success' && needs.package-gate.outputs.run == 'true' && "
            + " && ".join(f"needs.{j}.result == 'success'" for j in DRAFT_WAITS))
# Every other job of release.yml has to succeed before the draft is made.
NOT_BEFORE_DRAFT = {"arm64-needed", "publish", "update-manifest", DRAFT_JOB}
# The environment a tag's jobs wait in for the owner's approval.
OWNER_ENV = "release"
WINDOWS_JOB = "package-windows"
WINDOWS_ENV = ("${{ startsWith(github.ref, 'refs/tags/v') && 'release' || "
               "(github.event_name != 'pull_request' && 'nightly' || '') }}")
DRAFT_DOWNLOAD_WITH = {"pattern": "package-{linux-*,windows,sbom-*}", "path": "artifacts"}
DRAFT_MERGE_RUN = """\
set -euo pipefail
mkdir dist
for f in artifacts/*/*; do
  b=${f##*/}
  if [ ! -f "$f" ] || [ -e "dist/$b" ]; then
    # Names come from the artifacts: printed filtered, never in a workflow command.
    echo "::error::An artifact holds a folder, or a file another artifact holds too; its name follows"
    printf '%s\\n' "$b" | tr -cd '[:alnum:]._-'; echo
    exit 1
  fi
  mv -- "$f" "dist/$b"
done
"""
# The update manifest: tags after the draft release, the nightly from main,
# both only once every package job and the attestation succeeded. Pinned
# whole, like DRAFT_IF: a prefix test let the same text pass nested inside
# an `(false || ...) || true` group (X-sbom-version).
MANIFEST_JOB = "update-manifest"
MANIFEST_IF = ("!cancelled() && github.event_name != 'pull_request' && "
               "needs.package-gate.outputs.run == 'true' && "
               "needs.package-linux.result == 'success' && needs.package-windows.result == 'success' && "
               "needs.package-attest.result == 'success' && "
               "((startsWith(github.ref, 'refs/tags/v') && needs.package-release.result == 'success' && "
               "needs.publish.result == 'success') || "
               "(github.ref == 'refs/heads/main' && needs.package-release.result == 'skipped'))")
# The same job publishes a final version's draft first (owner-decisions
# §2.130), by these two steps exactly, right before the manifest's own step:
# the run's files in a folder each, then publish_release.py, which compares
# the draft with them. Neither the nightly nor a pre-release runs them.
FINAL_TAG = "startsWith(github.ref, 'refs/tags/v') && !contains(github.ref_name, '-')"
PUBLISH_RUN = """\
set -euo pipefail
if [ "$HAS_RELEASE_KEY" != true ]; then
  echo "::error::RELEASE_SIGNING_KEY is not set in the release environment: $TAG would have no update manifest, so it isn't published (owner action)."
  exit 1
fi
python3 -I .github/scripts/update_manifest.py check-metadata --dir docs/releases -- "$TAG"
minisign_dir=$(bash .github/scripts/install_minisign.sh)
PATH=$minisign_dir:$PATH
python3 -I .github/scripts/publish_release.py publish --dir docs/releases --files artifacts \\
  --pub packaging/keys/lodestar-release.pub -- "$TAG" | tee -a "$GITHUB_STEP_SUMMARY"
"""
PUBLISH_STEPS = [
    {"name": "This run's files, the SBOMs included", "if": FINAL_TAG, "uses": DOWNLOAD_ARTIFACT,
     "with": DRAFT_DOWNLOAD_WITH},
    {"name": "Check the draft release and publish it", "if": FINAL_TAG,
     "env": {"GH_TOKEN": "${{ secrets.GITHUB_TOKEN }}",
             "HAS_RELEASE_KEY": "${{ secrets.RELEASE_SIGNING_KEY != '' }}",
             "TAG": "${{ needs.package-gate.outputs.tag }}"},
     "run": PUBLISH_RUN},
]
# The job's other three steps, which the nightly runs too: the checkout of the
# run's own commit, the packages, and the manifest, whose script is pinned by
# its SHA-256 (a change to it changes the pin, in the same reviewed diff).
MANIFEST_CHECKOUT = {
    "uses": "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
    "with": {"sparse-checkout": ".github/scripts\ncrates/update/keys\ndocs/releases\npackaging/keys\n",
             "persist-credentials": False}}
MANIFEST_DOWNLOAD = {"uses": DOWNLOAD_ARTIFACT,
                     "with": {"pattern": "package-{linux-*,windows}", "merge-multiple": True, "path": "built"}}
MANIFEST_STEP = {"name": "Sign and publish the manifest", "env": {
                  "GH_TOKEN": '${{ secrets.GITHUB_TOKEN }}',
                  "RELEASE_SIGNING_KEY": "${{ startsWith(github.ref, 'refs/tags/v') && secrets.RELEASE_SIGNING_KEY || '' }}",
                  "RELEASE_SIGNING_KEY_PASSWORD": "${{ startsWith(github.ref, 'refs/tags/v') && secrets.RELEASE_SIGNING_KEY_PASSWORD || '' }}",
                  "NIGHTLY_SIGNING_KEY": "${{ !startsWith(github.ref, 'refs/tags/v') && secrets.NIGHTLY_SIGNING_KEY || '' }}",
                  "TAG": '${{ needs.package-gate.outputs.tag }}',
                  "VERSION": '${{ needs.package-gate.outputs.version }}',
                  "MSI_VERSION": '${{ needs.package-gate.outputs.msi_version }}',
                  "REPO": '${{ github.repository }}',
}}
MANIFEST_RUN_SHA256 = "84df4295661efb04e7be43fa555773e259f6baacdc85a0b72b9b8dfefa3efa2b"
MANIFEST_ENV = "${{ startsWith(github.ref, 'refs/tags/v') && 'release' || 'nightly' }}"
# The publishing program, in a step's text (its tests' name aside, and the
# pattern for both in package-gate's list of paths), and the one form of it
# that the other jobs may run: it only prints the text.
PUBLISH_CALL = re.compile(r"(?<!test_)(?<!\(test_\)\?)publish_release")
TEXT_CALL = re.compile(r"python3 -I \.github/scripts/publish_release\.py text --dir docs/releases -- ")
# The one download in release.yml that may merge artifacts into one folder:
# the update manifest's, of the build jobs' own packages, never the SBOMs.
MERGE_PATTERNS = {"package-{linux-*,windows}"}
# The SBOM jobs upload only the SBOMs and their checksums.
SBOM_UPLOADS = {"package-sbom": {"name": "package-sbom-rust", "path": "dist/*.cdx.json*"},
                "package-web": {"name": "package-sbom-web", "path": "sbom/*.cdx.json*"}}
# release.yml's own env and no workflow defaults: a job's effective shell and
# environment (BASH_ENV, INPUT_*) can't be set from the top of the file.
RELEASE_ENV = {"IMAGE": "ghcr.io/dvortsis/lodestar-v2"}
# The two guards that may let a pull request reuse its cached copy of a tool.
TOOL_SHORTCUT_GUARDS = ('[ "$EVENT" = pull_request ] && ', "$env:EVENT -eq 'pull_request' -and ")
# Reading every secret at once, or one by a computed name.
DYNAMIC_SECRETS = re.compile(r"\btoJSON\s*\(\s*secrets\s*\)|\bsecrets\s*\[", re.I)
PR_ONLY = "github.event_name == 'pull_request'"
# A shared-cache input that's set on pull requests and empty everywhere else.
PR_ONLY_VALUE = re.compile(r"^\$\{\{ github\.event_name == 'pull_request' && '[^']+' \|\| '' \}\}$")
# Status functions that let a job run after a job it needs failed or was skipped.
STATUS_FN = re.compile(r"\b(always|cancelled|failure)\s*\(")
# release.yml jobs that build nothing and so needn't wait for package-gate.
RELEASE_UNGATED = {"package-gate", "arm64-needed"}
DEPLOY = "status-connector-deploy.yml"
DEPLOY_IF = "github.ref == 'refs/heads/main'"
DEPLOY_SECRETS = ("CLOUDFLARE_API_TOKEN", "CLOUDFLARE_ACCOUNT_ID")
DEPLOY_ENV = "status-connector-deploy"


def filter_matches(pattern, branch):
    """GitHub's workflow branch-filter syntax: `*` (no `/`), `**`, `?` and `+`
    (zero-or-one and one-or-more of the previous character) and `[...]`."""
    out, i = [], 0
    while i < len(pattern):
        c = pattern[i]
        if pattern.startswith("**", i):
            out.append(".*")
            i += 2
            continue
        if c == "*":
            out.append("[^/]*")
        elif c in "?+":
            out.append(c)
        elif c == "[":
            j = pattern.index("]", i)
            out.append(pattern[i:j + 1])
            i = j + 1
            continue
        else:
            out.append(re.escape(c))
        i += 1
    return re.fullmatch("".join(out), branch) is not None


def triggers(wf):
    """The workflow's `on:` as {event: config}. PyYAML reads `on` as True."""
    on = wf.get("on", wf.get(True))
    if isinstance(on, str):
        return {on: None}
    if isinstance(on, list):
        return {e: None for e in on}
    if isinstance(on, dict):
        return on
    return {}


def runs_on_problems(name, job_id, job):
    """Problems with one job's runs-on, in a workflow other than the bench's."""
    where = f"{name}: job {job_id}"
    if "uses" in job:
        uses = str(job["uses"])
        if not uses.startswith("./"):
            return [f"{where} calls a reusable workflow from elsewhere ({uses}); its runner can't be checked"]
        return []
    if "runs-on" not in job:
        return [f"{where} has no runs-on"]
    ro = job["runs-on"]
    if isinstance(ro, dict):
        return [f"{where} uses a runs-on group/labels mapping; only GitHub-hosted images are allowed"]
    values = ro if isinstance(ro, list) else [ro]
    out = []
    for v in values:
        if not isinstance(v, str):
            out.append(f"{where}: runs-on value {v!r} is not a string")
            continue
        out.extend(f"{where}: {p}" for p in label_value_problems(name, job_id, job, v.strip()))
    return out


def label_value_problems(name, job_id, job, value):
    if value.lower() == "self-hosted":
        return ["runs-on names self-hosted"]
    if "${{" not in value:
        return [] if HOSTED.match(value) else [f"runs-on {value!r} is not a GitHub-hosted image"]
    m = MATRIX_REF.match(value)
    if not m:
        return [f"runs-on {value!r} is an expression other than matrix.<key>"]
    key = m.group(1)
    strategy = job.get("strategy") or {}
    if not isinstance(strategy, dict):
        return [f"runs-on {value!r}: the strategy is not a mapping ({strategy!r})"]
    matrix = strategy.get("matrix")
    if isinstance(matrix, str):
        return [f"runs-on {value!r}: the matrix is an expression ({matrix})"]
    if not isinstance(matrix, dict):
        return [f"runs-on {value!r}: the job has no matrix"]
    # Expression contexts ignore case, so `OS:` could feed `matrix.os`: match
    # keys case-insensitively, and refuse keys that differ only in case.
    folded = [str(k).casefold() for k in matrix]
    if len(folded) != len(set(folded)):
        return [f"runs-on {value!r}: matrix keys differ only in case"]
    key = key.casefold()
    raw = next((v for k, v in matrix.items() if str(k).casefold() == key), None)
    if any(str(k).casefold() in ("include", "exclude") and k not in ("include", "exclude") for k in matrix):
        return [f"runs-on {value!r}: matrix include/exclude must be spelled in lower case"]
    candidates = []
    # `exclude` may be driven by expressions (ci.yml's test job drops the
    # operating systems a change doesn't need that way): it can only remove
    # entries, so it's never read here. Everything that adds one is.
    if isinstance(raw, str) and "${{" in raw:
        return [f"runs-on {value!r}: matrix.{key} is an expression ({raw.strip()})"]
    elif isinstance(raw, list):
        candidates.extend(raw)
    elif raw is not None:
        return [f"runs-on {value!r}: matrix.{key} is not a list ({raw!r})"]
    include = matrix.get("include")
    if include is not None and not isinstance(include, list):
        return [f"runs-on {value!r}: matrix.include is not a list ({include!r})"]
    for entry in include or []:
        if not isinstance(entry, dict):
            return [f"runs-on {value!r}: a matrix.include entry is not a mapping ({entry!r})"]
        hits = [v for k, v in entry.items() if str(k).casefold() == key]
        if len(hits) > 1:
            return [f"runs-on {value!r}: a matrix.include entry has keys that differ only in case"]
        candidates.extend(hits)
    if not candidates:
        return [f"runs-on {value!r}: matrix.{key} has no values"]
    out = []
    for c in candidates:
        for v in c if isinstance(c, list) else [c]:
            if not isinstance(v, str):
                out.append(f"runs-on {value!r}: matrix value {v!r} is not a string")
            elif v.strip().lower() == "self-hosted":
                out.append(f"runs-on {value!r}: matrix value names self-hosted")
            elif not HOSTED.match(v.strip()):
                out.append(f"runs-on {value!r}: matrix value {v!r} is not a GitHub-hosted image")
    return out


def walk_strings(node):
    """Every string in a parsed YAML tree, keys included."""
    if isinstance(node, dict):
        for k, v in node.items():
            yield from walk_strings(k)
            yield from walk_strings(v)
    elif isinstance(node, list):
        for v in node:
            yield from walk_strings(v)
    elif isinstance(node, str):
        yield node


def check_bench(wf, text):
    """bench-10m.yml: trusted refs only, nothing to steal, nothing unpinned."""
    name = BENCH
    out = []
    on = triggers(wf)
    for event in on:
        if event not in BENCH_TRIGGERS:
            out.append(f"{name}: trigger {event!r} is not allowed (only {', '.join(sorted(BENCH_TRIGGERS))})")
    if "push" in on:
        push = on["push"] or {}
        if not isinstance(push, dict) or set(push) != {"branches"} or push.get("branches") != BENCH_PUSH_BRANCHES:
            out.append(f"{name}: push must be exactly branches: {BENCH_PUSH_BRANCHES}")
    if "workflow_dispatch" in on:
        wd = on["workflow_dispatch"] or {}
        inputs = (wd.get("inputs") or {}) if isinstance(wd, dict) else {}
        extra = set(inputs) - BENCH_INPUTS
        if extra:
            out.append(f"{name}: workflow_dispatch inputs {sorted(extra)} are not allowed")
        for key, spec in inputs.items():
            if key in BENCH_INPUTS and (not isinstance(spec, dict) or spec.get("type") != "boolean"):
                out.append(f"{name}: input {key} must be a boolean")
    if wf.get("permissions") != {}:
        out.append(f"{name}: top-level permissions must be {{}}")
    if "env" in wf:
        out.append(f"{name}: no top-level env (each job states its own)")
    for s in walk_strings(wf):
        for expr in re.findall(r"\$\{\{(.*?)\}\}", s, re.S):
            if re.search(r"\b(secrets|vars)\b|\bgithub\s*(\.\s*token\b|\[\s*['\"]token['\"]\s*\])"
                         r"|\btoJSON\s*\(\s*github\s*\)", expr, re.I):
                out.append(f"{name}: an expression reads secrets, vars or the token ({expr.strip()[:60]!r})")
    if re.search(r"secrets\s*:\s*inherit", text):
        out.append(f"{name}: secrets: inherit")
    jobs = wf.get("jobs") or {}
    if not jobs:
        out.append(f"{name}: no jobs")
    for job_id, job in jobs.items():
        where = f"{name}: job {job_id}"
        if not isinstance(job, dict):
            out.append(f"{where} is not a mapping")
            continue
        if "uses" in job:
            out.append(f"{where} calls a reusable workflow")
            continue
        ro = job.get("runs-on")
        if ro != LABEL and not (isinstance(ro, str) and HOSTED.match(ro)):
            out.append(f"{where}: runs-on must be exactly {LABEL!r} or a GitHub-hosted image, not {ro!r}")
        if ro == LABEL and str(job.get("if", "")).strip() != REF_IF:
            out.append(f"{where}: needs if: {REF_IF}")
        if ro == LABEL and job.get("needs") not in (GATE_JOB, [GATE_JOB]):
            out.append(f"{where}: needs must be exactly {GATE_JOB!r}")
        perms = job.get("permissions")
        if perms != {"contents": "read"}:
            out.append(f"{where}: permissions must be exactly contents: read, not {perms!r}")
        if "environment" in job or "services" in job or "container" in job:
            out.append(f"{where}: no environment, services or container")
        for step in job.get("steps") or []:
            if isinstance(step, dict) and "${{" in str(step.get("run", "")):
                out.append(f"{where}: an expression inside run: (pass it through env:)")
            uses = step.get("uses") if isinstance(step, dict) else None
            if uses is None:
                continue
            if not PINNED.match(str(uses)):
                out.append(f"{where}: {uses} is not pinned to a commit SHA")
            if str(uses).startswith("actions/checkout@"):
                if (step.get("with") or {}).get("persist-credentials") is not False:
                    out.append(f"{where}: actions/checkout needs persist-credentials: false")
    out += gate_problems(jobs if isinstance(jobs, dict) else {})
    return out


def gate_problems(jobs):
    """bench-10m.yml's gate job: hosted, unconditional, and its one step exactly
    GATE_RUN by bash with GATE_ENV (X-sec-S5-08-09)."""
    where = f"{BENCH}: job {GATE_JOB}"
    gate = jobs.get(GATE_JOB)
    if not isinstance(gate, dict):
        return [f"{BENCH}: no {GATE_JOB!r} job (it checks the exact ref before the labelled job)"]
    out = []
    if not (isinstance(gate.get("runs-on"), str) and HOSTED.match(gate["runs-on"])):
        out.append(f"{where}: runs-on must be a GitHub-hosted image")
    for key in ("if", "needs", "continue-on-error", "strategy", "defaults", "env"):
        if key in gate:
            out.append(f"{where}: no {key}")
    steps = gate.get("steps")
    step = steps[0] if isinstance(steps, list) and len(steps) == 1 and isinstance(steps[0], dict) else None
    if step is None:
        return out + [f"{where}: exactly one step"]
    if set(step) - {"name", "shell", "env", "run"}:
        out.append(f"{where}: the step holds only name, shell, env and run")
    if step.get("shell") != "bash" or step.get("env") != GATE_ENV or step.get("run") != GATE_RUN:
        out.append(f"{where}: the step must be exactly runner_guard.GATE_RUN, by bash, with GATE_ENV")
    return out


def jobs_of(wf):
    jobs = wf.get("jobs") or {}
    return {k: v for k, v in jobs.items() if isinstance(v, dict)} if isinstance(jobs, dict) else {}


def steps_of(job):
    steps = job.get("steps") or []
    return [s for s in steps if isinstance(s, dict)] if isinstance(steps, list) else []


def pin_problems(name, wf):
    """Every step's action is pinned to a commit (or is local, or an image by digest)."""
    out = []
    for job_id, job in jobs_of(wf).items():
        for step in steps_of(job):
            uses = step.get("uses")
            if uses is None:
                continue
            uses = str(uses).strip()
            if uses.startswith("./") or PINNED.match(uses) or DOCKER_PINNED.match(uses):
                continue
            out.append(f"{name}: job {job_id}: {uses} is not pinned to a full commit SHA")
    return out


def grants_write(perms, scope):
    if isinstance(perms, str):
        return perms.strip().lower() == "write-all"
    if isinstance(perms, dict):
        return any(str(k).strip().lower() == scope and str(v).strip().lower() == "write" for k, v in perms.items())
    return False


def grants_packages_write(perms):
    return grants_write(perms, "packages")


def permission_problems(name, wf):
    """A top-level permissions mapping (so the repository default never
    applies), `packages: write` only in release.yml's publish job, and
    `attestations: write` (and in release.yml `id-token: write`) only in its
    publish and package-attest jobs."""
    out = []
    oidc = f"{PUBLISH_JOB} and {ATTEST_JOB}"
    top = wf.get("permissions")
    if not isinstance(top, dict):
        out.append(f"{name}: needs a top-level permissions mapping, not {top!r}")
    elif grants_packages_write(top):
        out.append(f"{name}: packages: write at the top level; only {RELEASE} job {PUBLISH_JOB} may hold it")
    elif grants_write(top, "attestations"):
        out.append(f"{name}: attestations: write at the top level; only {RELEASE} jobs {oidc} may hold it")
    elif name == RELEASE and grants_write(top, "id-token"):
        out.append(f"{name}: id-token: write at the top level; only jobs {oidc} may hold it")
    for job_id, job in jobs_of(wf).items():
        perms = job.get("permissions")
        publish = (name, job_id) == (RELEASE, PUBLISH_JOB)
        attests = name == RELEASE and job_id in OIDC_JOBS
        if grants_packages_write(perms) and not publish:
            out.append(f"{name}: job {job_id}: packages: write; only {RELEASE} job {PUBLISH_JOB} may hold it")
        if grants_write(perms, "attestations") and not attests:
            out.append(f"{name}: job {job_id}: attestations: write; only {RELEASE} jobs {oidc} may hold it")
        if name == RELEASE and grants_write(perms, "id-token") and not attests:
            out.append(f"{name}: job {job_id}: id-token: write; only jobs {oidc} may hold it")
    return out


def attest_problems(jobs):
    """release.yml's package-attest holds exactly contents read, id-token and
    attestations write; runs for tags and main only, on the events release.yml
    names; attests after every package job; can't be skipped or made to pass
    (only ATTEST_JOB_KEYS, a fixed runner and timeout); and runs no repository
    or artifact code: exactly three steps, the per-artifact download, the
    pinned subject list (ATTEST_RUN) and the attestation of that list by
    publish's own action commit, none skippable, with no step env but the
    list's. The draft release needs its success (draft_problems)."""
    name, job = RELEASE, jobs.get(ATTEST_JOB)
    where = f"{name}: job {ATTEST_JOB}"
    if job is None:
        return [f"{name}: needs the {ATTEST_JOB} job (the packages' build provenance)"] + draft_problems(jobs)
    out = []
    perms = job.get("permissions")
    norm = ({str(k).strip().lower(): str(v).strip().lower() for k, v in perms.items()}
            if isinstance(perms, dict) else perms)
    if norm != ATTEST_PERMISSIONS:
        out.append(f"{where}: permissions must be exactly {ATTEST_PERMISSIONS}, not {perms!r}")
    if " ".join(str(job.get("if", "")).split()) != ATTEST_IF:
        out.append(f"{where} needs if: {ATTEST_IF}")
    missing = ATTEST_NEEDS - set(needs_of(job))
    if missing:
        out.append(f"{where} needs {sorted(missing)}, so it attests every package and SBOM")
    for key in ("container", "services", "uses"):
        if key in job:
            out.append(f"{where}: no {key}: it runs only its own steps on a hosted runner")
    if "secrets." in str(job) or "env" in job or "defaults" in job:
        out.append(f"{where}: no secret, job env or defaults: its three steps say all it runs")
    extra = set(job) - ATTEST_JOB_KEYS - {"container", "services", "uses", "env", "defaults"}
    if extra:
        out.append(f"{where}: no {sorted(extra)}: it holds only {sorted(ATTEST_JOB_KEYS)}, so nothing "
                   "lets it pass without attesting (continue-on-error) or changes how it runs")
    if job.get("runs-on") != "ubuntu-latest":
        out.append(f"{where}: runs-on must be ubuntu-latest")
    timeout = job.get("timeout-minutes")
    if type(timeout) is not int or timeout != ATTEST_TIMEOUT:
        out.append(f"{where}: timeout-minutes must be {ATTEST_TIMEOUT}, not {timeout!r}")
    steps = steps_of(job)
    for i, step in enumerate(steps):
        uses = str(step.get("uses", "")).strip()
        if "uses" in step and not uses.startswith(ATTEST_USES):
            out.append(f"{where}: step {i} uses {uses}; only {' and '.join(ATTEST_USES)} may run here")
        if "if" in step or "continue-on-error" in step:
            out.append(f"{where}: step {i} has an if or continue-on-error; every step always runs")
    # Exactly: download the artifacts, the pinned subject list, the attestation.
    kinds = ["download" if str(st.get("uses", "")).startswith(ATTEST_USES[0]) else
             "attest" if str(st.get("uses", "")).startswith(ATTEST_USES[1]) else
             "run" if "run" in st else "other" for st in steps]
    if kinds != ["download", "run", "attest"]:
        out.append(f"{where}: needs exactly three steps, download-artifact, the subject list and "
                   f"attest-build-provenance, in that order, not {kinds}")
        return out + draft_problems(jobs)
    download, listing, attest = steps
    if set(download) - {"name", "uses", "with"} or set(attest) - {"name", "uses", "with"}:
        out.append(f"{where}: the download and the attestation hold only name, uses and with (no env, id "
                   "or timeout)")
    if str(download.get("uses", "")).strip() != DOWNLOAD_ARTIFACT:
        out.append(f"{where}: the download must use {DOWNLOAD_ARTIFACT}")
    publish_attest = next((str(st.get("uses", "")).strip() for st in steps_of(jobs.get(PUBLISH_JOB) or {})
                           if str(st.get("uses", "")).startswith(ATTEST_USES[1])), None)
    if publish_attest is None or str(attest.get("uses", "")).strip() != publish_attest:
        out.append(f"{where}: the attestation must use the same commit as {PUBLISH_JOB}'s ({publish_attest})")
    if (download.get("with") or {}) != DOWNLOAD_WITH:
        out.append(f"{where}: the download needs with: {DOWNLOAD_WITH} (each artifact in its own folder)")
    if (str(listing.get("run", "")).rstrip() != ATTEST_RUN.rstrip()
            or listing.get("working-directory") != "dist" or (listing.get("env") or {}) != ATTEST_RUN_ENV
            or set(listing) - {"name", "run", "working-directory", "env"}):
        out.append(f"{where}: the subject list step must be runner_guard.ATTEST_RUN exactly, in dist, "
                   f"with env {ATTEST_RUN_ENV} and no shell")
    if (attest.get("with") or {}) != ATTEST_WITH:
        out.append(f"{where}: the attestation needs with: {ATTEST_WITH} (the checked subject list) and nothing else")
    return out + draft_problems(jobs)


def draft_problems(jobs):
    """A draft release holds only attested files, of a version whose Docker
    smoke and arm64 build passed too: package-release needs package-attest
    and DRAFT_WAITS' other jobs, runs only on the success of each (DRAFT_IF),
    and takes each artifact into its own folder before DRAFT_MERGE_RUN puts
    them in one, refusing two files of one name."""
    where = f"{RELEASE}: job {DRAFT_JOB}"
    job = jobs.get(DRAFT_JOB)
    if job is None:
        return [f"{RELEASE}: needs the {DRAFT_JOB} job"]
    out = []
    if ATTEST_JOB not in needs_of(job):
        out.append(f"{RELEASE}: job {DRAFT_JOB} needs {ATTEST_JOB}: a draft release holds only attested files")
    held = succeeded_before_draft(jobs)
    for job_id in jobs:
        if job_id not in NOT_BEFORE_DRAFT and job_id not in held:
            out.append(f"{RELEASE}: the draft release doesn't wait for job {job_id} to succeed: put it before a job "
                       "of DRAFT_WAITS, or into DRAFT_WAITS and the draft's needs and if. A job that never runs on a "
                       "tag goes into NOT_BEFORE_DRAFT instead: waiting for it, the draft would be skipped")
    missing = {"package-gate", *DRAFT_WAITS} - set(needs_of(job))
    if missing:
        out.append(f"{where} needs {sorted(missing)}: a draft is made once everything is built and tested")
    if " ".join(str(job.get("if", "")).split()) != DRAFT_IF:
        out.append(f"{where} needs if: {DRAFT_IF}")
    steps = steps_of(job)
    downloads = [i for i, st in enumerate(steps) if str(st.get("uses", "")).startswith(ATTEST_USES[0])]
    if len(downloads) != 1:
        return out + [f"{where}: needs exactly one download-artifact step"]
    i = downloads[0]
    download, merge = steps[i], steps[i + 1] if i + 1 < len(steps) else {}
    if str(download.get("uses", "")).strip() != DOWNLOAD_ARTIFACT or (download.get("with") or {}) != DRAFT_DOWNLOAD_WITH:
        out.append(f"{where}: the download must use {DOWNLOAD_ARTIFACT} with: {DRAFT_DOWNLOAD_WITH} "
                   "(each artifact in its own folder)")
    if (str(merge.get("run", "")).rstrip() != DRAFT_MERGE_RUN.rstrip() or set(merge) - {"name", "run"}
            or set(download) - {"uses", "with", "name"}):
        out.append(f"{where}: the step after the download must be runner_guard.DRAFT_MERGE_RUN exactly "
                   "(one folder, no two files of one name)")
    return out


def needs_of(job):
    n = job.get("needs") or []
    return [n] if isinstance(n, str) else [str(x) for x in n] if isinstance(n, list) else []


def succeeded_before_draft(jobs):
    """The jobs whose success the draft release rests on: those DRAFT_IF
    names, and what each of them needs in turn. A job with a status function
    in its `if` rests only on the needs whose success it names."""
    held, todo = set(), [j for j in ("package-gate", *DRAFT_WAITS) if j in needs_of(jobs.get(DRAFT_JOB) or {})]
    while todo:
        job_id = todo.pop()
        if job_id in held:
            continue
        held.add(job_id)
        job = jobs.get(job_id) or {}
        cond = str(job.get("if", ""))
        todo += [d for d in needs_of(job) if not STATUS_FN.search(cond)
                 or re.search(rf"needs\.{re.escape(d)}\.result\s*==\s*'success'", cond)]
    return held


def approval_problems(jobs):
    """One approval covers every job that waits in the environment at that
    moment, so of any two jobs that use the owner's on a tag, one must need
    the other, directly or through others: then no two ever wait together.
    Only a plain name other than `release` (GitHub ignores its case) counts
    as another environment: any expression counts as the owner's."""
    def above(job_id):
        seen, todo = set(), needs_of(jobs.get(job_id) or {})
        while todo:
            d = todo.pop()
            if d not in seen:
                seen.add(d)
                todo += needs_of(jobs.get(d) or {})
        return seen
    out, waiting = [], []
    for job_id, job in jobs.items():
        env = job.get("environment")
        env = str(env.get("name", "")) if isinstance(env, dict) else str(env or "")
        if not isinstance(job_id, str):
            out.append(f"{RELEASE}: a job's id reads as {job_id!r} (yes, no, on, off, a number): two of them could "
                       "read as one, so use another name")
        if "uses" in job:
            out.append(f"{RELEASE}: job {job_id} calls another workflow, whose jobs could wait for the owner unseen")
        if "${{" not in env and env.strip().casefold() != OWNER_ENV:
            continue
        waiting.append(job_id)
        if "strategy" in job:
            out.append(f"{RELEASE}: job {job_id} waits for the owner, so it can't have a strategy: its copies would "
                       "wait together")
    for i, a in enumerate(waiting):
        for b in waiting[i + 1:]:
            if a not in above(b) and b not in above(a):
                out.append(f"{RELEASE}: jobs {a} and {b} can wait for the owner at the same time, and one approval "
                           "would start both: one must need the other")
    return out


def release_problems(wf):
    """The image and package jobs: a tag builds only a commit on a reviewed
    line, publishing runs in its environment and from scratch, and no tag,
    nightly or manual run restores a shared cache."""
    name, out, jobs = RELEASE, [], jobs_of(wf)
    gate = jobs.get("package-gate")
    publish = jobs.get(PUBLISH_JOB)
    if gate is None or publish is None:
        return [f"{name}: needs the package-gate and {PUBLISH_JOB} jobs"]
    # The tag check: in package-gate, on tags, before anything is built.
    gate_steps = steps_of(gate)
    tag_steps = [i for i, s in enumerate(gate_steps)
                 if str(s.get("if", "")).strip() == "startsWith(github.ref, 'refs/tags/')"
                 and "git merge-base --is-ancestor HEAD" in str(s.get("run", ""))]
    if tag_steps != [1]:
        out.append(f"{name}: package-gate's first step after checkout, on tags, checks the tag's commit is on "
                   "main or a release line")
    checkout = next((s for s in steps_of(gate) if str(s.get("uses", "")).startswith("actions/checkout@")), {})
    if str((checkout.get("with") or {}).get("fetch-depth")) != "0":
        out.append(f"{name}: package-gate's checkout needs fetch-depth: 0 (the tag check reads main and the release lines)")
    # Every job that builds waits for package-gate.
    def reaches_gate(job_id, seen=()):
        if job_id in seen or job_id not in jobs:
            return False
        deps = needs_of(jobs[job_id])
        return "package-gate" in deps or any(reaches_gate(d, seen + (job_id,)) for d in deps)
    # A job whose `if` uses a status function runs even when a job it needs
    # failed, so it must name the success of a need that is itself gated.
    def gated_success(job_id, seen=()):
        if job_id == "package-gate":
            return True
        if job_id in seen or job_id not in jobs:
            return False
        job = jobs[job_id]
        cond = str(job.get("if", ""))
        deps = needs_of(job)
        if not STATUS_FN.search(cond):
            return any(gated_success(d, seen + (job_id,)) for d in deps)
        return any(re.search(rf"needs\.{re.escape(d)}\.result\s*==\s*'success'", cond)
                   and gated_success(d, seen + (job_id,)) for d in deps)
    for job_id in jobs:
        if job_id in RELEASE_UNGATED:
            continue
        if not reaches_gate(job_id):
            out.append(f"{name}: job {job_id} doesn't need package-gate")
        elif not gated_success(job_id):
            out.append(f"{name}: job {job_id} can run when package-gate didn't succeed (its if uses a status "
                       "function without the success of a gated job it needs)")
    # Publishing: tags and main only, in its environment, with no cache.
    if " ".join(str(publish.get("if", "")).split()) != PUBLISH_IF:
        out.append(f"{name}: job {PUBLISH_JOB} needs if: {PUBLISH_IF}")
    missing = PUBLISH_NEEDS - set(needs_of(publish))
    if missing:
        out.append(f"{name}: job {PUBLISH_JOB} needs {sorted(missing)}: a tag's images wait for its draft release")
    if str(publish.get("environment", "")).strip() != PUBLISH_ENV:
        out.append(f"{name}: job {PUBLISH_JOB} needs environment: {PUBLISH_ENV}")
    # A job that may fail and still count as a success would undo the conditions.
    for job_id, job in jobs.items():
        if any("continue-on-error" in part for part in (job, *steps_of(job))):
            out.append(f"{name}: job {job_id} can't have continue-on-error, nor can its steps: the draft and the "
                       "images rest on every job's success")
    for job_id, want in ((WINDOWS_JOB, WINDOWS_ENV), (DRAFT_JOB, OWNER_ENV)):
        if str((jobs.get(job_id) or {}).get("environment", "")).strip() != want:
            out.append(f"{name}: job {job_id} needs environment: {want}")
    for step in steps_of(publish):
        if str(step.get("uses", "")).startswith("docker/build-push-action@"):
            w = step.get("with") or {}
            if "cache-from" in w or "cache-to" in w or w.get("no-cache") is not True:
                out.append(f"{name}: job {PUBLISH_JOB} builds with no-cache: true and no cache-from or cache-to")
    out += publish_order_problems(publish)
    out += approval_problems(jobs)
    out += attest_problems(jobs)
    out += release_settings_problems(wf, jobs)
    out += publish_release_problems(jobs)
    # Shared caches on pull requests only, everywhere else in the file.
    for job_id, job in jobs.items():
        for step in steps_of(job):
            uses = str(step.get("uses", ""))
            if uses.startswith("Swatinem/rust-cache@") and str(step.get("if", "")).strip() != PR_ONLY:
                out.append(f"{name}: job {job_id}: rust-cache needs if: {PR_ONLY}")
            if uses.startswith("docker/build-push-action@") and job_id != PUBLISH_JOB:
                w = step.get("with") or {}
                for key in ("cache-from", "cache-to"):
                    if key in w and not PR_ONLY_VALUE.match(str(w[key]).strip()):
                        out.append(f"{name}: job {job_id}: {key} must be on pull requests only")
            if uses.startswith("actions/setup-node@"):
                w = step.get("with") or {}
                if "cache" in w and not PR_ONLY_VALUE.match(str(w["cache"]).strip()):
                    out.append(f"{name}: job {job_id}: setup-node's cache must be on pull requests only")
                if str(w.get("package-manager-cache", "")).strip() != "${{ " + PR_ONLY + " }}":
                    out.append(f"{name}: job {job_id}: setup-node needs package-manager-cache: ${{{{ {PR_ONLY} }}}}")
            run = str(step.get("run", ""))
            if re.search(r"\bcargo\s+install\b", run):
                env = step.get("env") or {}
                # Each line that looks for a cached copy starts with a pull-request guard.
                shortcuts = [ln for ln in run.splitlines() if "--version" in ln and "cargo install" not in ln]
                if ("--locked --force" not in run or str(env.get("EVENT", "")).strip() != "${{ github.event_name }}"
                        or not all(any(g in ln for g in TOOL_SHORTCUT_GUARDS) for ln in shortcuts)):
                    out.append(f"{name}: job {job_id}: a tool install must use cargo install --locked --force, "
                               "and may reuse a cached copy only on pull requests (EVENT)")
    return out


def publish_release_problems(jobs):
    """update-manifest publishes a final version's draft only by PUBLISH_STEPS,
    once the image job (`publish`) succeeded too, in the owner's environment.
    All five steps are pinned; the other three are the nightly's as well."""
    where, job = f"{RELEASE}: job {MANIFEST_JOB}", jobs.get(MANIFEST_JOB) or {}
    out, steps = [], steps_of(job)
    if not {PUBLISH_JOB, DRAFT_JOB} <= set(needs_of(job)):
        out.append(f"{where} needs {PUBLISH_JOB} and {DRAFT_JOB}: it publishes the release")
    if str(job.get("environment", "")).strip() != MANIFEST_ENV:
        out.append(f"{where} needs environment: {MANIFEST_ENV}")
    if job.get("permissions") != {"contents": "write"}:
        out.append(f"{where} needs permissions: contents: write only")
    if set(job) & {"env", "defaults", "container", "services", "continue-on-error"}:
        out.append(f"{where}: no job env, defaults, container, services or continue-on-error")
    if len(steps) != 5:
        out.append(f"{where} has five steps, not {len(steps)}")
    if steps[:2] != [MANIFEST_CHECKOUT, MANIFEST_DOWNLOAD]:
        out.append(f"{where}: its first two steps must be runner_guard.MANIFEST_CHECKOUT and MANIFEST_DOWNLOAD exactly")
    if steps[2:4] != PUBLISH_STEPS:
        out.append(f"{where}: its third and fourth steps must be runner_guard.PUBLISH_STEPS exactly")
    last = dict(steps[-1]) if steps else {}
    run = hashlib.sha256(str(last.pop("run", "")).encode()).hexdigest()
    if last != MANIFEST_STEP:
        out.append(f"{where}: its last step must be runner_guard.MANIFEST_STEP exactly (no if: the nightly runs it)")
    if run != MANIFEST_RUN_SHA256:
        out.append(f"{where}: its last step's script changed: once reviewed, set MANIFEST_RUN_SHA256 to {run}")
    return out


def release_caller_problems(name, wf):
    """Only PUBLISH_STEPS run publish_release.py; release.yml's package-gate
    and package-release may print the text with it (TEXT_CALL)."""
    out = []
    for job_id, job in jobs_of(wf).items():
        for step in steps_of(job):
            if name == RELEASE and job_id == MANIFEST_JOB and step == PUBLISH_STEPS[1]:
                continue
            rest = json.dumps({k: v for k, v in step.items() if k != "run"}) + str(step.get("run", ""))
            if name == RELEASE and job_id in ("package-gate", DRAFT_JOB):
                rest = TEXT_CALL.sub("", rest)
            if PUBLISH_CALL.search(rest):
                out.append(f"{name}: job {job_id}: only {RELEASE} job {MANIFEST_JOB} publishes a release, "
                           "by runner_guard.PUBLISH_STEPS")
    return out


def release_settings_problems(wf, jobs):
    """release.yml's triggers (RELEASE_TRIGGERS, push for tags only), its
    workflow env (RELEASE_ENV) and no workflow defaults, downloads that merge
    artifacts only for MERGE_PATTERNS, SBOM uploads of the SBOMs only, and
    the update manifest's whole condition (MANIFEST_IF)."""
    name, out = RELEASE, []
    on = triggers(wf)
    if set(on) != RELEASE_TRIGGERS:
        out.append(f"{name}: triggers must be exactly {sorted(RELEASE_TRIGGERS)}, not {sorted(map(str, on))}")
    if on.get("push") != RELEASE_PUSH:
        out.append(f"{name}: push must be exactly {RELEASE_PUSH}")
    if wf.get("env") != RELEASE_ENV:
        out.append(f"{name}: the workflow env must be exactly {RELEASE_ENV}")
    if "defaults" in wf:
        out.append(f"{name}: no workflow defaults (a job's shell is its own)")
    for job_id, job in jobs.items():
        for step in steps_of(job):
            w = step.get("with") or {}
            if not str(step.get("uses", "")).startswith(ATTEST_USES[0]):
                continue
            if "merge-multiple" in w and w.get("pattern") not in MERGE_PATTERNS:
                out.append(f"{name}: job {job_id}: a download that merges artifacts takes only "
                           f"{sorted(MERGE_PATTERNS)} (never the SBOMs)")
            # A download by name unpacks straight into its path, beside
            # whatever else is there: only the two pinned jobs and the pinned
            # publishing step take the SBOMs.
            if job_id not in (ATTEST_JOB, DRAFT_JOB) and step != PUBLISH_STEPS[0] and "sbom" in (str(w.get("name", "")) + str(w.get("pattern", ""))).lower():
                out.append(f"{name}: job {job_id}: only {ATTEST_JOB} and {DRAFT_JOB} download the SBOM artifacts")
    # The update manifest publishes the packages only once they're attested.
    manifest = jobs.get(MANIFEST_JOB) or {}
    if ATTEST_JOB not in needs_of(manifest):
        out.append(f"{name}: job {MANIFEST_JOB} needs {ATTEST_JOB} (a manifest lists only attested files)")
    if " ".join(str(manifest.get("if", "")).split()) != MANIFEST_IF:
        out.append(f"{name}: job {MANIFEST_JOB} needs {ATTEST_JOB} to succeed, with if: {MANIFEST_IF} "
                   "(a manifest lists only attested files)")
    for job_id, want in SBOM_UPLOADS.items():
        ups = [st.get("with") or {} for st in steps_of(jobs.get(job_id) or {})
               if str(st.get("uses", "")).startswith("actions/upload-artifact@")
               and str((st.get("with") or {}).get("name", "")) == want["name"]]
        if len(ups) != 1 or str(ups[0].get("path", "")).strip() != want["path"]:
            out.append(f"{name}: job {job_id} uploads {want['name']} once, with path: {want['path']} only")
    return out


def publish_order_problems(publish):
    """The image is pushed by digest with no tag, and tagged only after the
    pushed image's checks and its attestation, with the moving tags decided
    after the attestation."""
    name, out = RELEASE, []
    steps = steps_of(publish)
    def index(pred):
        return next((i for i, st in enumerate(steps) if pred(st)), None)
    builds = [i for i, st in enumerate(steps) if str(st.get("uses", "")).startswith("docker/build-push-action@")]
    build = builds[0] if len(builds) == 1 else None
    platforms = index(lambda st: "imagetools inspect --raw" in str(st.get("run", ""))
                      and ".platform.architecture" in str(st.get("run", "")))
    check = index(lambda st: "flow.py search" in str(st.get("run", "")))
    attest = index(lambda st: str(st.get("uses", "")).startswith("actions/attest-build-provenance@"))
    lines = index(lambda st: "image-tags" in str(st.get("run", "")))
    tags = index(lambda st: str(st.get("uses", "")).startswith("docker/metadata-action@")
                 and str(st.get("id", "")) == "tags")
    tag = index(lambda st: "imagetools create" in str(st.get("run", "")))
    if build is not None:
        w = steps[build].get("with") or {}
        if "tags" in w or w.get("push") is not None or "push-by-digest=true" not in str(w.get("outputs", "")):
            out.append(f"{name}: job {PUBLISH_JOB} pushes by digest only (outputs push-by-digest=true, no tags or push)")
    order = [build, platforms, check, attest, lines, tags, tag]
    if None in order or order != sorted(order):
        out.append(f"{name}: job {PUBLISH_JOB} builds and pushes by digest (one build step), checks both "
                   "platforms, checks the pushed amd64 image, attests the digest, decides the moving tags "
                   "(image-tags, then the `tags` metadata step), then tags it, in that order")
        return out
    for i in order:
        if "if" in steps[i] or "continue-on-error" in steps[i]:
            out.append(f"{name}: job {PUBLISH_JOB}: step {i} of the publish sequence has an if or continue-on-error")
    digest = "${{ steps.build.outputs.digest }}"
    if str(steps[build].get("id", "")) != "build":
        out.append(f"{name}: job {PUBLISH_JOB}: the build step needs id: build")
    for i, where in ((platforms, "env"), (attest, "with"), (tag, "env")):
        if digest not in [str(v).strip() for v in (steps[i].get(where) or {}).values()]:
            out.append(f"{name}: job {PUBLISH_JOB}: step {i} must take the digest from {digest}")
    wants = ((check, "AMD64", "${{ steps.platforms.outputs.amd64 }}"),
             (tag, "TAGS", "${{ steps.tags.outputs.tags }}"))
    for i, key, value in wants:
        if str((steps[i].get("env") or {}).get(key, "")).strip() != value:
            out.append(f"{name}: job {PUBLISH_JOB}: step {i} needs env {key}: {value}")
    if str(steps[platforms].get("id", "")) != "platforms":
        out.append(f"{name}: job {PUBLISH_JOB}: the platform check needs id: platforms")
    return out


def deploy_problems(wf):
    """The status connector deploys from main only, installs without package
    scripts, keeps no git credential, and reads its secrets in one step."""
    name, out = DEPLOY, []
    on = triggers(wf)
    push = on.get("push") if isinstance(on.get("push"), dict) else {}
    if set(on) != {"push", "workflow_dispatch"} or push.get("branches") != ["main"] or "tags" in push:
        out.append(f"{name}: triggers must be push to main and workflow_dispatch only")
    def names_secret(value):
        return any(sec in str(value) for sec in DEPLOY_SECRETS)

    def only_existence_checks(value):
        # `secrets.X != ''` says whether a secret is set, not what it is.
        rest = re.sub(r"secrets\.(" + "|".join(DEPLOY_SECRETS) + r")\s*!=\s*''", "", str(value))
        return not names_secret(rest)
    if names_secret(wf.get("env", "")):
        out.append(f"{name}: the workflow's env names a Cloudflare secret")
    for job_id, job in jobs_of(wf).items():
        where = f"{name}: job {job_id}"
        if str(job.get("if", "")).strip() != DEPLOY_IF:
            out.append(f"{where}: needs if: {DEPLOY_IF}")
        if job.get("environment") != DEPLOY_ENV:
            out.append(f"{where}: needs environment: {DEPLOY_ENV}")
        env = job.get("env") or {}
        if not isinstance(env, dict) or not all(only_existence_checks(v) for v in env.values()):
            out.append(f"{where}: the job's env may only check whether the Cloudflare secrets are set")
        for i, step in enumerate(steps_of(job)):
            uses, run = str(step.get("uses", "")), str(step.get("run", ""))
            if uses.startswith("actions/checkout@") and (step.get("with") or {}).get("persist-credentials") is not False:
                out.append(f"{where}: actions/checkout needs persist-credentials: false")
            if re.search(r"\bnpm\s+(ci|install|i)\b", run) and "--ignore-scripts" not in run:
                out.append(f"{where}: npm installs need --ignore-scripts")
            if names_secret(step.get("env", "")) and "wrangler deploy" not in run:
                out.append(f"{where}: step {i} reads the Cloudflare secrets but isn't the deploy")
            if "secrets." in run or "secrets." in str(step.get("with", "")):
                out.append(f"{where}: step {i} reads a secret outside env:")
    return out


def check_workflow(name, text):
    """Problems in one workflow file, given its name (no folder) and text."""
    try:
        wf = yaml.safe_load(text)
    except yaml.YAMLError as e:
        return [f"{name}: does not parse ({str(e).splitlines()[0]})"]
    if not isinstance(wf, dict):
        return [f"{name}: is not a workflow mapping"]
    out = pin_problems(name, wf) + permission_problems(name, wf) + release_caller_problems(name, wf)
    if DYNAMIC_SECRETS.search(text) or any(DYNAMIC_SECRETS.search(v) for v in walk_strings(wf)):
        out.append(f"{name}: reads secrets all at once or by a computed name (toJSON(secrets), secrets[...])")
    if name == RELEASE:
        out += release_problems(wf)
    if name == DEPLOY:
        out += deploy_problems(wf)
    elif any(sec in text for sec in DEPLOY_SECRETS):
        out.append(f"{name}: names a Cloudflare deploy secret; only {DEPLOY} may")
    if name == BENCH:
        return [p for p in check_bench(wf, text) if p not in out] + out
    # The raw text catches comments; the parsed strings catch YAML escapes
    # ("lodestar\x2dbench-10m") that the raw text hides.
    if LABEL in text.lower() or any(LABEL in v.lower() for v in walk_strings(wf)):
        out.append(f"{name}: names the bench runner's label {LABEL!r}; only {BENCH} may")
    jobs = wf.get("jobs") or {}
    if not isinstance(jobs, dict):
        return out + [f"{name}: jobs is not a mapping"]
    for job_id, job in jobs.items():
        if isinstance(job, dict):
            out.extend(runs_on_problems(name, job_id, job))
    return out


# Folders a CI Python process puts first on its import path: the repository
# root (python3 -m unittest discover), the script folder (ci_changes.py, this
# guard) and the import smoke tests' folder (their discover -s).
SHADOW_DIRS = (".", ".github/scripts", "docs/operations/imports/pilots/smoke")
SHADOW_NAMES = frozenset(sys.stdlib_module_names) | {"yaml", "_yaml"}
IMPORT_SUFFIXES = tuple(importlib.machinery.all_suffixes()) + (".pyw", ".pyd")


def shadow_problems(root):
    """A module named like the standard library's (or PyYAML) in a folder
    that's first on a CI import path loads in place of the real one."""
    out = []
    for d in SHADOW_DIRS:
        folder = Path(root) / d
        if not folder.is_dir():
            continue
        for entry in sorted(folder.iterdir()):
            top = entry.name.split(".")[0]
            if top not in SHADOW_NAMES:
                continue
            module = entry.is_file() and entry.name.endswith(IMPORT_SUFFIXES)
            package = entry.is_dir() and (entry / "__init__.py").exists()
            if module or package:
                rel = entry.relative_to(root).as_posix()
                out.append(f"{rel}: shadows the module {top!r} for CI's Python")
    return out


def action_problems(root):
    """Local composite actions (.github/actions/**/action.y*ml): their steps
    are pinned like a workflow's, and they read no secrets dynamically."""
    out = []
    folder = Path(root) / ".github" / "actions"
    if not folder.is_dir():
        return out
    for path in sorted(p for p in folder.rglob("*") if p.is_file() and p.name.lower() in ("action.yml", "action.yaml")):
        rel = path.relative_to(root).as_posix()
        try:
            text = path.read_text(encoding="utf-8")
            action = yaml.safe_load(text)
        except (UnicodeDecodeError, yaml.YAMLError) as e:
            out.append(f"{rel}: can't be read ({str(e).splitlines()[0]})")
            continue
        runs = action.get("runs") if isinstance(action, dict) else None
        steps = runs.get("steps") if isinstance(runs, dict) else None
        out.extend(p.replace("job runs", "steps", 1) for p in pin_problems(rel, {"jobs": {"runs": {"steps": steps}}}))
        if DYNAMIC_SECRETS.search(text):
            out.append(f"{rel}: reads secrets all at once or by a computed name")
    return out


def check(root):
    root = Path(root)
    out = shadow_problems(root) + action_problems(root)
    wf_dir = root / ".github" / "workflows"
    names = sorted(p.name for p in wf_dir.iterdir() if p.is_file() and p.suffix.lower() in {".yml", ".yaml"})
    if BENCH not in names:
        out.append(f"{BENCH} is missing")
    for name in names:
        out.extend(check_workflow(name, (wf_dir / name).read_text(encoding="utf-8")))
    # The rest of .github/ (scripts, actions, fixtures, any other file in
    # workflows/) mustn't name it either: a script that prints a matrix could
    # feed it to a runs-on.
    for path in sorted((root / ".github").rglob("*")):
        rel = path.relative_to(root).as_posix()
        if (not path.is_file() or rel in NAMES_LABEL or "__pycache__" in path.parts
                or (path.parent == wf_dir and path.name in names)):
            continue
        try:
            body = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            out.append(f"{rel}: isn't UTF-8 text, so it can't be checked for the label")
            continue
        if LABEL in body.lower():
            out.append(f"{rel}: names the bench runner's label {LABEL!r}")
    return out


def main(argv):
    root = argv[1] if len(argv) > 1 else Path(__file__).resolve().parents[2]
    problems = check(root)
    for p in problems:
        print(f"runner-guard: {p}")
    if problems:
        print(f"runner-guard: {len(problems)} problem(s). See docs/operations/bench-runner.md.")
        return 1
    print("runner-guard: only bench-10m.yml can reach the bench runner; every action is pinned; "
          "publishing and deploying stay on the reviewed path.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
