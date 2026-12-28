#!/usr/bin/env python3
"""Decide which CI jobs a pull request needs, from the files it changes.

The nightly schedule and manual runs get everything. So does a push to main,
except the 60 s fuzz job, and except the heavy jobs when nothing they test has
changed since main's newest tested commit (`heavy`, by the pull request rules
below; ci.yml's `untested` job, X-ci-trim). A pull request gets:

- the Rust jobs (fmt, clippy, openapi drift, Linux and Windows tests) only if
  it touches Rust: a crate, bench/, fuzz/, a Cargo manifest or lockfile, the
  toolchain file, this workflow, web/src/lib/api/openapi.json (the drift
  job checks it), or one of the files listed in RUST_ALSO below (the
  companion templates, the Windows launcher, main.wxs, the packaging
  PowerShell scripts, the public keys, the docs that Rust tests read, the
  licence notices and the scripts the Rust jobs run). The user guide
  (`docs/user/`) is not on that list: the one Rust test that reads it runs in
  the small `rust-docs` job (`rust_docs` below), so a guide edit doesn't pay
  for the whole workspace's tests, and a PR that turns the Rust jobs on for
  another reason covers it already;
- never the macOS tests, which run nightly in macos-nightly.yml (X-ci-trim);
- a benchmark gate, the importer test or a fuzz target only if it touches a
  crate that job builds, following the workspace's path dependencies (the
  logging bench: `lodestar-log` or the binary's `logging/` runtime). The
  selected fuzz targets are listed in `fuzz` and packed into at most
  FUZZ_SHARDS jobs in `fuzz_shards` (X-ci-fuzz-pack);
- the soak tools' Python tests only if it touches `docs/soak/tools/` or a run
  sheet they read (RUN_SHEETS below), and the Windows collector's test only if it
  touches `docs/soak/tools/`;
- the Unraid template checks only if it touches `packaging/unraid/` (UNRAID below);
- the companion pin tool's tests only if it touches `tools/companion-pins/`, its
  workflow, the catalogue or the Rust constants the tool mirrors (COMPANION_PINS);
- the cloud infrastructure checks (Lambda tests, template rebuilds, Terraform
  fmt/validate, PowerShell parse) only if it touches `infra/`, any workflow
  file, the gluetun post-rules file, `docs/user/03-keep-lodestar-safe.md`,
  a file directly in `docs/operations/`, `docs/operations.md`, or what the fleet
  tests read: `crates/lodestar/src/config.rs` and `docs/soak/tools/` (INFRA below);
- the update-manifest round trip only if it touches the manifest builder,
  publish_release.py, their tests, install_minisign.sh, release.yml or
  `crates/update/`
  (UPDATE_MANIFEST below);
- the RustSec advisory check only if it touches Cargo.lock, fuzz/Cargo.lock,
  a Cargo.toml, deny.toml, this workflow or this file (ADVISORIES below). Main and the nightly always run it,
  so an advisory published against a crate already locked turns main red the
  next night;
- the Windows service smoke (X-win-service-smoke: the real service's update
  and rollback through the helper, about 35 minutes cold) only if it touches
  the Windows update or service code, what builds and dispatches it, the
  update crate, the store's snapshots, `packaging/windows/`, the smoke's own
  files or this workflow (WINDOWS_SMOKE below). A push to main is filtered the
  same way, from the push's `before` to its head. Each
  push to main gets a run of its own, which runs the smoke on its own diff
  (X-ci-main-concurrency); the nightly always runs it too. A manual run and the
  `full-ci` label always run it too;
- `web` and `e2e` for web.yml / e2e.yml (see WEB_INPUTS below). Those two
  workflows always run on a pull request and use these outputs to skip their
  heavy jobs, so their `web-ok` / `e2e-ok` aggregates can be required.

Prints `key=value` lines for $GITHUB_OUTPUT. Usage:
    ci_changes.py <event> <base-sha> <head-sha> [<labels as JSON>]
(on a push, <base-sha> is the push's `before` and <head-sha> its head).
    ci_changes.py heavy <tested-sha> <head-sha>
prints only `heavy`.
"""

import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# Each fuzz target: the workspace packages it builds directly (fuzz/fuzz_targets/*.rs).
FUZZ = sorted(p.stem for p in (ROOT / "fuzz/fuzz_targets").glob("*.rs"))

# The fuzz job's matrix (X-ci-fuzz-pack): at most this many jobs, each running
# its targets in turn for 60 s apiece. One job per target spent about 3 minutes
# of setup per minute of fuzzing and filled the account's runners.
FUZZ_SHARDS = 6


def fuzz_shards(targets: list[str], shards: int = FUZZ_SHARDS) -> list[dict]:
    """`targets` split round-robin into at most `shards` groups, keeping their
    order, as the fuzz job's `matrix.include`: `[{"shard": "1", "targets": [...]}, ...]`.
    Every target is in exactly one group; no targets give no groups."""
    count = min(shards, len(targets))
    return [{"shard": str(i + 1), "targets": targets[i::count]} for i in range(count)]


# Paths that change how every Rust job builds: run all of them.
# Outside the crates but checked by a Rust job: the drift job regenerates these.
# The logging check runs in the lint job.
RUST_ALSO = re.compile(
    r"^web/src/lib/api/openapi\.json$|^web/licenses/"
    r"|^\.github/scripts/(test_)?licenses\.py$|^\.github/scripts/fixtures/licenses/"
    r"|^\.github/scripts/(test_)?log_lint\.py$"
    # Line endings on Windows, for files Rust tests read, and the lint job's own settings.
    r"|^(.*/)?\.gitattributes$|^\.?(clippy|rustfmt)\.toml$"
    # The unsafe-code check, also in the lint job: it reads every .rs file, so a
    # .rs file outside the crates (a new crate, loose evidence) runs it too.
    r"|^\.github/scripts/(test_)?unsafe_policy\.py$|^.*\.rs$"
    # It also reads Cargo configs, toolchain files and Cargo's own files in
    # any letter case, and its test reads the guard workflow that runs it.
    r"|(?i:^(.*/)?\.cargo/|^(.*/)?rust-toolchain(\.toml)?$|^(.*/)?cargo\.(toml|lock)$)"
    r"|^\.github/workflows/unsafe-policy-guard\.yml$"
    # The test job's shard split (X-ci-test-shard): its tests run on the lib shard.
    r"|^\.github/scripts/(test_)?test_shards\.py$"
    # rust.json embeds these notices; licenses.py --check runs with the Rust job.
    r"|^LICENSE$|^brand/LICENSE\.md$"
    # templates.rs checks this folder is exactly what the crate writes, and its embedded post-rules copy.
    r"|^packaging/companions/(gluetun-post-rules\.txt$|compose/|unraid/)"
    # Windows packaging that Rust reads: the portable launcher (portable.rs include_str!),
    # main.wxs and every packaging/**/*.ps1 (legal_facts.rs), and the public keys that
    # crates/update/src/keys.rs compares with its embedded copies.
    r"|^packaging/windows/(main\.wxs$|portable/Start Lodestar\.cmd$)"
    r"|^packaging/.*\.ps1$"
    r"|^packaging/keys/[^/]+\.pub$"
    # Docs that Rust tests and includes read: the metrics table (metrics.rs, serve.rs),
    # the query-language examples (doc_examples.rs), the legal notice (api/src/legal.rs,
    # legal_facts.rs) and the bitmagnet reader-role SQL (bitmagnet_check.rs). The user guide
    # (sources-plugins safety.rs) is not here: see RUST_DOCS_ONLY.
    r"|^docs/(metrics|query-language)\.md$"
    r"|^docs/legal/legal-notice\.md$"
    # Where shipped binaries are built (companions' gate.rs) and the portable README (config.rs).
    r"|^\.github/workflows/release\.yml$|^packaging/docker/Dockerfile$|^packaging/windows/portable/README\.txt$"
    r"|^docs/operations/imports/bitmagnet-restore/reader-role\.sql$"
)

# The user guide. Its only Rust reader is the guide-wording assertion in
# crates/sources-plugins/tests/safety.rs, which the `rust-docs` job runs alone.
# test_ci_changes.py greps the Rust sources, so a second reader can't go unnoticed.
USER_GUIDE = re.compile(r"^docs/user/")

# Web and E2E applicability. Both workflows run on every pull request; these
# patterns decide whether their heavy jobs do. Files the web tests read from
# outside web/ are listed one by one (found by grepping web/ for `../crates`,
# `../docs`, `../brand`).
WEB_INPUTS = (
    r"web/"  # the app, its tests and web/src/lib/api/openapi.json (api:types is checked against it)
    r"|brand/source/"  # assets.ts builds the UI's brand assets from it
    r"|crates/lodestar/src/settings/golden/"  # settings/logs golden files the UI tests compare against
    r"|crates/lodestar/src/settings/preferences\.rs$|crates/search/src/query\.rs$"  # parsed by UI tests
    r"|docs/(design-tokens|themes)\.md$"  # UI tests read the token spec and the theme fixture
    r"|\.github/scripts/ci_changes\.py$"  # this file decides applicability
)
WEB = re.compile(rf"^({WEB_INPUTS}|\.github/workflows/web\.yml$)")
# E2E drives the built UI, so it needs everything web does, plus crates/api/:
# the API contract that openapi.json is generated from. Docs, other crates and
# unrelated workflows never apply.
E2E = re.compile(rf"^({WEB_INPUTS}|crates/api/|\.github/workflows/e2e\.yml$)")

# The cloud infrastructure job (X-cloud-infra): Lambda tests, template rebuilds,
# Terraform fmt/validate and a PowerShell parse check. Never touches a cloud.
# Every workflow file too (X-infra-filter-workflows): infra/fleet/tests/test_workflow.py
# reads every .github/workflows/*.yml and .yaml, and other fleet and operator
# tests read some by name, so a change to any workflow can break them, and a
# workflow added later is covered with no list to update. And the files
# directly in docs/operations/, where the fleet runbook that test_block.py
# reads lives. Its imports/ subfolder is not read by these tests, so it
# doesn't match.
# The rules file and the docs that quote it: the fleet tests that read them run in this job.
INFRA = re.compile(
    r"^(infra/"
    r"|packaging/companions/gluetun-post-rules\.txt$|docs/user/03-keep-lodestar-safe\.md$|docs/operations\.md$"
    # What infra/fleet/tests read: the crawler's switches and the soak collector
    # that names them (X-backoff-escalate-passthrough).
    r"|crates/lodestar/src/config\.rs$|docs/soak/tools/"
    r"|docs/operations/[^/]+$"
    r"|\.github/workflows/[^/]+\.ya?ml$)"
)
# The update manifest's builder, the workflow that signs with it, and the
# verifier it round-trips through.
UPDATE_MANIFEST = re.compile(
    r"^(\.github/scripts/((test_)?(update_manifest|publish_release)\.py|install_minisign\.sh)$|\.github/workflows/release\.yml$|crates/update/"
    r"|docs/releases/[^/]+\.update\.json$)"
)

# The pin tool (CMP-13), and what its tests read: the committed catalogue's
# layout and the Rust constants it mirrors.
COMPANION_PINS = re.compile(
    r"^(tools/companion-pins/|\.github/workflows/companion-pins\.yml$|crates/companions/data/catalogue\.json$"
    r"|crates/companions/src/catalogue\.rs$|crates/lodestar/src/update/check\.rs$)"
)

# The RustSec advisory check (X-ci-advisories): what it reads (the lockfile and
# deny.toml), and what decides how it runs. fuzz/ is its own workspace with its
# own lockfile, and the same job checks it with --locked (X-fuzz-advisories).
# Any manifest applies too: a crate's dependency change can leave the main
# Cargo.lock as it was (a dev-dependency becoming a normal one) yet change
# what fuzz/Cargo.lock must hold, so the job's --locked run is what catches it.
ADVISORIES = re.compile(
    r"^(Cargo\.lock|fuzz/Cargo\.lock|deny\.toml|\.github/workflows/ci\.yml|\.github/scripts/ci_changes\.py"
    r"|Cargo\.toml|fuzz/Cargo\.toml|bench/Cargo\.toml|crates/[^/]+/Cargo\.toml)$"
)

# The Unraid templates and their validator. The validator and its tests live beside
# the templates, so one prefix covers all of them.
UNRAID = re.compile(r"^packaging/unraid/")

# The run sheets that testerbox follows by hand. The soak tools' tests read them and
# run some of their commands (X-run-sheet-guard). test_ci_changes.py greps those tests,
# so a sheet they start to read can't go unnoticed.
RUN_SHEETS = re.compile(
    r"^docs/operations/(crawler-qual/README|v1-testerbox/[^/]+|imports/pilots/recovery/README)\.md$"
)

# The Windows service smoke (X-win-service-smoke): what it installs and drives
# (the Windows service, its update helper and rollback, the update crate's
# verifier, the MSI), its own test, fixtures and failure dump, and what decides
# and runs it. Not Cargo.lock: a dependency bump runs it on main's next
# filtered push or the nightly.
WINDOWS_SMOKE = re.compile(
    r"^(crates/lodestar/src/update/|crates/lodestar/src/windows/|crates/lodestar/src/cli/update_helper\.rs$"
    # What builds it (build.rs embeds LODESTAR_VERSION, the smoke's versions) and
    # dispatches it (`update-helper` and the service), and the store snapshots the
    # helper lists and restores.
    r"|crates/lodestar/build\.rs$|crates/lodestar/src/cli/mod\.rs$|crates/lodestar/src/main\.rs$"
    # The binary's manifest, whose `cfg(windows)` dependencies (windows-service
    # among them) a bump changes alone; the data folder's `ensure`, which every
    # start runs; and lodestar-winfs, the helper's pinned-handle writes as
    # SYSTEM (X-win-smoke-paths).
    r"|crates/lodestar/Cargo\.toml$|crates/lodestar/src/data_dir\.rs$|crates/winfs/"
    r"|crates/store/src/snapshots(\.rs$|/)"
    r"|crates/update/|packaging/windows/"
    r"|crates/lodestar/tests/windows_service_smoke\.rs$|crates/lodestar/tests/fixtures/service-smoke/"
    r"|\.github/scripts/windows_service_smoke_dump\.ps1$"
    r"|\.github/workflows/ci\.yml$|\.github/scripts/ci_changes\.py$)"
)

EVERYTHING = re.compile(
    r"^(Cargo\.(toml|lock)|rust-toolchain(\.toml)?|\.cargo/|\.github/workflows/ci\.yml"
    r"|\.github/scripts/ci_changes\.py)"
)


def packages() -> dict[str, tuple[Path, set[str], set[str]]]:
    """Workspace packages: name -> (directory, path dependencies, path dev-dependencies)."""
    root = tomllib.loads((ROOT / "Cargo.toml").read_text())
    inherited = root.get("workspace", {}).get("dependencies", {})
    dirs = [d for d in (ROOT / "crates").iterdir() if (d / "Cargo.toml").is_file()]
    dirs += [ROOT / "bench", ROOT / "fuzz"]

    def path_deps(table: dict) -> set[str]:
        deps = set()
        for dep, spec in table.items():
            if not isinstance(spec, dict):
                continue
            if spec.get("workspace"):  # `foo.workspace = true`: the root says where it lives
                root_spec = inherited.get(dep)
                if isinstance(root_spec, dict) and "path" in root_spec:
                    deps.add(root_spec.get("package", dep))
            elif "path" in spec:
                deps.add(spec.get("package", dep))
        return deps

    found: dict[str, tuple[Path, set[str], set[str]]] = {}
    for d in dirs:
        manifest = tomllib.loads((d / "Cargo.toml").read_text())
        name = manifest["package"]["name"]
        tables = [manifest, *manifest.get("target", {}).values()]
        deps: set[str] = set()
        dev: set[str] = set()
        for t in tables:
            deps |= path_deps(t.get("dependencies", {})) | path_deps(t.get("build-dependencies", {}))
            dev |= path_deps(t.get("dev-dependencies", {}))
        found[name] = (d, deps, dev)
    return found


def closure(
    pkgs: dict[str, tuple[Path, set[str], set[str]]], roots: set[str], tested: bool = False
) -> set[str]:
    """`roots` and every workspace package they build, transitively. With
    `tested`, the roots' own dev-dependencies too (`cargo test -p` builds
    those, but never a dependency's dev-dependencies)."""
    start = set(roots)
    if tested:
        for r in roots:
            if r in pkgs:
                start |= pkgs[r][2]
    seen, todo = set(), list(start)
    while todo:
        name = todo.pop()
        if name in seen or name not in pkgs:
            continue
        seen.add(name)
        todo.extend(pkgs[name][1])
    return seen


def fuzz_roots(target: str) -> set[str]:
    source = (ROOT / "fuzz/fuzz_targets" / f"{target}.rs").read_text()
    return {m.replace("_", "-") for m in re.findall(r"\blodestar_[a-z_]+", source)}


def parse_changed(raw: str) -> list[str]:
    """The changed paths from `git diff --name-only -z`: split on NUL, never on spaces."""
    return [f for f in raw.split("\0") if f]


def diff(base: str, head: str) -> list[str]:
    return parse_changed(
        subprocess.run(
            # --no-renames: a file moved out of a crate must list its old path too.
            # -z: NUL-separated and unquoted, so a path with a space stays one path.
            ["git", "diff", "--no-renames", "--name-only", "-z", f"{base}...{head}"],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )


def push_changes(base: str, head: str) -> list[str] | None:
    """What main changed from `base` to `head`, or None if this can't tell (no
    `base`, a new branch's zero SHA, a commit missing from the clone, a `base`
    that isn't in the head's history)."""
    if not base or not head or set(base) == {"0"}:
        return None
    try:
        subprocess.run(["git", "merge-base", "--is-ancestor", base, head], cwd=ROOT, check=True, capture_output=True)
        return diff(base, head)
    except subprocess.CalledProcessError:
        return None


# The outputs that select ci.yml's heavy jobs on a pull request. A push to main
# for which none is "true" skips all of them (`heavy`, X-ci-trim).
HEAVY_OUTPUTS = ("rust", "bench", "filter", "importer", "log_bench", "mmap_retention", "soak_collector")


def main() -> None:
    event, base, head = sys.argv[1], sys.argv[2], sys.argv[3]
    if event == "heavy":
        # ci.yml's `untested` job: <base-sha> is the newest tested commit of main.
        changed = push_changes(base, head)
        heavy = changed is None or "true" in (select(changed)[k] for k in HEAVY_OUTPUTS)
        emit({"heavy": str(heavy).lower()})
        return
    try:
        labels = {str(l).lower() for l in json.loads(sys.argv[4]) or []} if len(sys.argv) > 4 else set()
    except (ValueError, TypeError):
        labels = set()
    out: dict[str, str] = {}

    if event != "pull_request" or "full-ci" in labels:
        out.update(
            rust="true",
            rust_docs="true",
            bench="true",
            filter="true",
            importer="true",
            log_bench="true",
            mmap_retention="true",
            soak_tools="true",
            soak_collector="true",
            companion_pins="true",
            infra="true",
            unraid="true",
            update_manifest="true",
            advisories="true",
            web="true",
            e2e="true",
        )
        out["fuzz"] = json.dumps(FUZZ)
        out["fuzz_shards"] = json.dumps(fuzz_shards(FUZZ))
        out["test_os"] = json.dumps(["ubuntu-latest", "windows-latest"])
        # A push to main that can't be told apart (None) runs it.
        pushed = push_changes(base, head) if event == "push" else None
        out["windows_smoke"] = str(pushed is None or any(WINDOWS_SMOKE.match(f) for f in pushed)).lower()
        emit(out)
        return

    emit(select(diff(base, head)))


def select(changed: list[str]) -> dict[str, str]:
    """The outputs a pull request with these changed files gets."""
    out: dict[str, str] = {}
    out["web"] = str(any(WEB.match(f) for f in changed)).lower()
    out["e2e"] = str(any(E2E.match(f) for f in changed)).lower()

    pkgs = packages()
    everything = any(EVERYTHING.match(f) for f in changed)
    touched: set[str] = set()
    for f in changed:
        path = ROOT / f
        for name, (d, _, _) in pkgs.items():
            if path == d or d in path.parents:
                touched.add(name)

    def needs(roots: set[str], tested: bool = False) -> bool:
        return everything or bool(closure(pkgs, roots, tested) & touched)

    rust = everything or bool(touched) or any(RUST_ALSO.match(f) for f in changed)
    out["rust"] = str(rust).lower()
    # The user guide's one Rust reader runs on its own, unless the full Rust jobs already do.
    out["rust_docs"] = str(not rust and any(USER_GUIDE.match(f) for f in changed)).lower()
    out["test_os"] = json.dumps(["ubuntu-latest", "windows-latest"] if rust else [])
    out["bench"] = str(needs({"lodestar-bench"})).lower()
    out["filter"] = str(needs({"lodestar-filter"}, tested=True)).lower()
    out["importer"] = str(needs({"lodestar-sources-importers"}, tested=True)).lower()
    # The logging hot-path bench: the log crate, or the binary's runtime.
    out["log_bench"] = str(
        needs({"lodestar-log"})
        or any(
            f.startswith("crates/lodestar/src/logging/") or f == "crates/lodestar/src/settings/logging.rs"
            for f in changed
        )
    ).lower()
    collector = everything or any(f.startswith("docs/soak/tools/") for f in changed)
    out["soak_collector"] = str(collector).lower()
    # A run sheet needs the Python tests only: not the Windows job, nor main's heavy jobs.
    out["soak_tools"] = str(collector or any(RUN_SHEETS.match(f) for f in changed)).lower()
    out["companion_pins"] = str(everything or any(COMPANION_PINS.match(f) for f in changed)).lower()
    out["unraid"] = str(everything or any(UNRAID.match(f) for f in changed)).lower()
    out["infra"] = str(everything or any(INFRA.match(f) for f in changed)).lower()
    out["update_manifest"] = str(everything or any(UPDATE_MANIFEST.match(f) for f in changed)).lower()
    out["advisories"] = str(any(ADVISORIES.match(f) for f in changed)).lower()
    out["windows_smoke"] = str(any(WINDOWS_SMOKE.match(f) for f in changed)).lower()
    # The mmap-cache retention test (X-mmap-cache-prune): the bench crate
    # that holds it, or anything it builds (the search crate among them).
    out["mmap_retention"] = str(needs({"lodestar-bench"}, tested=True)).lower()
    # A change under fuzz/ (a target, the harness, its lockfile) runs them all.
    fuzz_all = "lodestar-fuzz" in touched
    fuzz = [t for t in FUZZ if fuzz_all or needs(fuzz_roots(t))]
    out["fuzz"] = json.dumps(fuzz)
    out["fuzz_shards"] = json.dumps(fuzz_shards(fuzz))
    return out


def emit(out: dict[str, str]) -> None:
    for key, value in out.items():
        print(f"{key}={value}")


if __name__ == "__main__":
    main()
