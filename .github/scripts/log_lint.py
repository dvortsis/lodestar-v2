#!/usr/bin/env python3
"""The logging check (architecture §12.1, B-log1).

First-party code logs only through `log_event!`, whose fields are typed
and declared (the macro refuses undeclared fields and wrong kinds at
compile time). Every `crates/*/src/**/*.rs` file is checked, outside
tests. It refuses:

- plain `tracing` macros (`trace!` … `error!`, `event!`, span macros used
  as log lines, `warn !(` included) and the imports and renames that get
  around that rule (`use tracing::{warn, …}`, `use tracing as t`,
  `extern crate tracing as t`, a dependency renamed from `tracing`);
- `#[instrument]`, however it's spelled (`::tracing::instrument`, inside
  `cfg_attr`, imported under another name), without `skip_all`, or with
  `err` or `ret`, which record the error or the return value;
- any `%` / `?` error field (`%e`, `?err`, `error = %e`, `reason = %e`), by
  syntax, whatever the type: errors reach a line only through
  `lodestar_log::Error`;
- outside `crates/log`, a direct `lodestar_log::emit` (a call, a `use` of
  it or a glob import, through any name of the crate), and a
  `SetupToken` anywhere but the `token` field of a `log_event!` of the
  setup-token event and that event's declared fields.

NOT_YET_SWEPT names the files whose plain macros the follow-up sweep
(B-log1b) converts; the other rules apply to them already. It may only
shrink: a listed file that no longer has a plain macro, or no longer
exists, fails the check, so converting a file means taking it off.

Usage: python3 .github/scripts/log_lint.py [--base REF] [repo root]

`--base REF` also checks that NOT_YET_SWEPT and EXEMPT name nothing REF's
copy doesn't (CI passes the pull request's base branch), so neither can
grow in a pull request. A base whose copy can't be read fails the check.

Manifests are parsed with `tomllib`: every dependency table outside
dev-dependencies (`[target.<cfg>]` and inline tables included) is walked
for the `log` crate and a renamed `tracing`; one that doesn't parse fails.
"""

from __future__ import annotations

import ast
import re
import subprocess
import sys
import tomllib
from pathlib import Path

# Files whose plain `tracing` lines B-log1b converts (open PRs touched them
# when B-log1 ran). Remove a file when it's converted; never add one.
NOT_YET_SWEPT: list[str] = []

# Narrow, named exemptions: (path, rule) and why.
EXEMPT = {
    ("crates/log/src/dispatch.rs", "tracing"): "the fallback without a sink forwards to tracing",
}

MACRO_NAMES = r"trace|debug|info|warn|error|event|span|trace_span|debug_span|info_span|warn_span|error_span"
# Bare, or through any path with a `tracing` segment: `tracing::warn!`,
# `crate::tracing::warn!` (a re-export), `tracing::log::warn!`.
LOG_MACROS = re.compile(
    r"(?:(?<![\w:.])(?:::)?(?:\w+\s*::\s*)*?tracing\s*::\s*(?:\w+\s*::\s*)*?|(?<![\w:.]))"
    rf"({MACRO_NAMES})"
    r"\s*!\s*[(\[{]"
)
EXTERN_RENAME = re.compile(r"\bextern\s+crate\s+tracing\s+as\b")
# What a `use` may not reach through `tracing`: a macro, `instrument`,
# `log` (its `log` macros) or everything.
IMPORTED = set(MACRO_NAMES.split("|")) | {"instrument", "log", "*"}
# A raw identifier (`r#name`) is the same name.
USE_TOKEN = re.compile(r"::|[{},*]|(?:r#)?\w+")


def flatten(tokens: list[str], i: int = 0, prefix: tuple = ()) -> tuple[list[tuple[list[str], str | None]], int]:
    """A `use` tree's paths, each with its `as` name: `{tracing::{self as
    t, warn}}` is `[(["tracing"], "t"), (["tracing", "warn"], None)]`."""
    out, segs = [], list(prefix)
    tokens = [t.removeprefix("r#") for t in tokens]
    while i < len(tokens):
        t = tokens[i]
        if t == "::":
            i += 1
        elif t == "{":
            i += 1
            while i < len(tokens) and tokens[i] != "}":
                if tokens[i] == ",":
                    i += 1
                    continue
                sub, i = flatten(tokens, i, tuple(segs))
                out += sub
            return out, i + 1
        elif t in (",", "}"):
            break
        elif t == "as":
            return [(segs, tokens[i + 1] if i + 1 < len(tokens) else "_")], i + 2
        elif t == "self" and segs:
            i += 1
        else:
            segs.append(t)
            i += 1
    return [(segs, None)], i


def gets_around(segs: list[str], alias: str | None) -> bool:
    """A `use` path that renames or re-exports `tracing`, or imports its
    macros (from the crate root or a re-export: `crate::tracing::warn`)."""
    for k, seg in enumerate(segs):
        if seg == "tracing":
            break
        if seg not in ("crate", "self", "super"):
            return False
    else:
        return False
    rest = segs[k + 1 :]
    return not rest or rest[0] in IMPORTED
# `#[instrument]`, `#[tracing::instrument]`, `#[::tracing::instrument]`,
# `#[cfg_attr(…, instrument(…))]`.
INSTRUMENT = re.compile(r"(?:^|[\[(,\s:])(?:::)?(?:tracing\s*::\s*)?instrument\b")
INSTRUMENT_RECORDS = re.compile(r"(?:^|[(,\s])(?:err|ret)\b")
ERROR_FIELD = re.compile(
    r"(?:"
    # `error = %x`, `err = ?x`, `cause = %e`
    r"\b(?:error|err|cause|source)\s*=\s*[%?]"
    r"|"
    # `reason = %e`, `detail = ?err`: any name, an error's value
    r"\b\w+\s*=\s*[%?]\s*&?(?:e|err|error|\w+_err|\w+_error|err_\w+|error_\w+)\b"
    r"|"
    # `%e`, `?err`, `%error`, `?io_err`, `%e.kind()` as a bare field
    r"(?:^|[(,{])\s*[%?]\s*&?(?:e|err|error|\w+_err|\w+_error|err_\w+|error_\w+)\b"
    r")"
)


def strip(code: str) -> str:
    """`code` with comments, strings and char literals blanked (newlines
    kept, so line numbers stay right)."""
    out = []
    i, n = 0, len(code)
    while i < n:
        c = code[i]
        if code.startswith("//", i):
            j = code.find("\n", i)
            j = n if j < 0 else j
            out.append(" " * (j - i))
            i = j
        elif code.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if code.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif code.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            out.append(re.sub(r"[^\n]", " ", code[i:j]))
            i = j
        elif c == "r" and re.match(r'r#*"', code[i:]) and (i == 0 or not (code[i - 1].isalnum() or code[i - 1] == "_")):
            hashes = re.match(r"r(#*)\"", code[i:]).group(1)
            end = code.find('"' + hashes, i + 2 + len(hashes))
            j = n if end < 0 else end + 1 + len(hashes)
            out.append(re.sub(r"[^\n]", " ", code[i:j]))
            i = j
        elif c == '"':
            j = i + 1
            while j < n and code[j] != '"':
                j += 2 if code[j] == "\\" else 1
            j = min(j + 1, n)
            out.append(re.sub(r"[^\n]", " ", code[i:j]))
            i = j
        elif c == "'" and re.match(r"'(\\.|[^\\'\n])'", code[i:]):
            m = re.match(r"'(\\.|[^\\'\n])'", code[i:])
            out.append(" " * len(m.group(0)))
            i += len(m.group(0))
        else:
            out.append(c)
            i += 1
    return "".join(out)


def without_tests(code: str) -> str:
    """`code` (already stripped) with every `#[cfg(test)]` item blanked:
    the attribute, then the item up to its closing brace or semicolon."""
    out = list(code)
    for m in re.finditer(r"#\[\s*cfg\s*\(\s*test\s*\)\s*\]", code):
        j = m.end()
        depth = 0
        while j < len(code):
            ch = code[j]
            if ch == ";" and depth == 0:
                j += 1
                break
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    j += 1
                    break
            j += 1
        for k in range(m.start(), min(j, len(code))):
            if out[k] != "\n":
                out[k] = " "
    return "".join(out)


def attributes(code: str):
    """Every `#[…]` / `#![…]` attribute: (start, text)."""
    for m in re.finditer(r"#!?\s*\[", code):
        depth, j = 0, m.end() - 1
        while j < len(code):
            if code[j] == "[":
                depth += 1
            elif code[j] == "]":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        yield m.start(), code[m.start() : j + 1]


def is_test_file(path: Path) -> bool:
    return path.name == "tests.rs" or path.name.endswith("_tests.rs") or "tests" in path.parts


def plain_macros(rel: str, clean: str) -> list[str]:
    line_of = lambda pos: clean.count("\n", 0, pos) + 1
    found = []
    for m in LOG_MACROS.finditer(clean):
        found.append(f"{rel}:{line_of(m.start())}: plain `{m.group(1)}!`: use `log_event!` with a catalogued event")
    for m in re.finditer(r"\buse\b", clean):
        end = clean.find(";", m.end())
        paths, _ = flatten(USE_TOKEN.findall(clean[m.end() : end if end >= 0 else len(clean)]))
        if any(gets_around(segs, alias) for segs, alias in paths):
            found.append(f"{rel}:{line_of(m.start())}: a `tracing` macro import: use `log_event!`")
    for m in EXTERN_RENAME.finditer(clean):
        found.append(f"{rel}:{line_of(m.start())}: a `tracing` macro import: use `log_event!`")
    return found


# The setup-token event: the path its `log_event!` names, and the file that
# declares it.
SECRET_EVENT = r"(?:crate|lodestar)\s*::\s*logging\s*::\s*events\s*::\s*AUTH_SETUP_TOKEN"
SECRET_DECLARED_IN = "crates/lodestar/src/logging/events.rs"
# The logging runtime, the one place outside the crate that builds a record.
RECORD_BUILT_IN = "crates/lodestar/src/logging/"


def call_span(clean: str, open_at: int) -> int:
    """Where the bracketed group opening at `open_at` ends."""
    depth = 0
    for j in range(open_at, len(clean)):
        if clean[j] in "([{":
            depth += 1
        elif clean[j] in ")]}":
            depth -= 1
            if depth == 0:
                return j
    return len(clean)


def top_level_args(clean: str, start: int, end: int) -> list[tuple[int, int]]:
    """The spans of the comma-separated arguments in `clean[start:end]`,
    commas inside brackets left alone."""
    spans, depth, at = [], 0, start
    for j in range(start, end):
        c = clean[j]
        if c in "([{":
            depth += 1
        elif c in ")]}":
            depth -= 1
        elif c == "," and depth == 0:
            spans.append((at, j))
            at = j + 1
    if clean[at:end].strip():
        spans.append((at, end))
    return spans


def use_statements(clean: str) -> list[tuple[int, int, list]]:
    """Each `use` statement's start, end and paths."""
    uses = []
    for m in re.finditer(r"\buse\b", clean):
        end = clean.find(";", m.end())
        end = end if end >= 0 else len(clean)
        paths, _ = flatten(USE_TOKEN.findall(clean[m.end() : end]))
        uses.append((m.start(), end, paths))
    return uses


def crate_names(clean: str, known: set[str] | None = None) -> set[str]:
    """The other names `lodestar_log` goes by in `clean`, given those `known`
    from elsewhere: `extern crate … as`, and `use` of the crate or of one of
    its names under another name, wherever in the file it stands."""
    names = set(known or ())
    names |= {m.group(1) for m in re.finditer(r"\bextern\s+crate\s+lodestar_log\s+as\s+(\w+)", clean)}
    uses = use_statements(clean)
    grew = True
    while grew:
        grew = False
        for _, _, paths in uses:
            for segs, alias in paths:
                segs = [s for s in segs if s != "::"]
                if alias and alias not in names and segs and segs[-1] in {"lodestar_log"} | names:
                    names.add(alias)
                    grew = True
    return names


def secret_paths(rel: str, clean: str, known: set[str] | None = None) -> list[str]:
    """A direct `emit`, a hand-built `Record`, the crate passed around by
    name, and a `SetupToken` outside its allowed places, outside
    `crates/log`. `known`: the crate's names found in other files."""
    line_of = lambda pos: clean.count("\n", 0, pos) + 1
    found = []
    renames = sorted(crate_names(clean, known))
    # Names declared in this file: only these count when the crate's name
    # stands on its own, so a name declared elsewhere counts in paths only.
    local = set(crate_names(clean))
    # A name from another file brought in by `use` (without `as`) is
    # declared here too.
    for _, _, paths in use_statements(clean):
        for segs, alias in paths:
            segs = [x.removeprefix("r#") for x in segs if x != "::"]
            if not alias and len(segs) > 1 and segs[-1] in (known or ()):
                local.add(segs[-1])
    local = sorted(local)
    roots_set = {"lodestar_log"} | set(renames)
    uses = use_statements(clean)
    builds = rel.startswith(RECORD_BUILT_IN)
    for start, _, paths in uses:
        for segs, alias in paths:
            segs = [s.removeprefix("r#") for s in segs if s != "::"]
            at = next((i for i, x in enumerate(segs) if x in roots_set), None)
            if at is None:
                continue
            rest = segs[at + 1 :]
            if not rest:
                continue
            if rest[-1:] == ["emit"]:
                found.append(f"{rel}:{line_of(start)}: imports `lodestar_log::emit`: use `log_event!`")
            elif rest == ["*"]:
                found.append(f"{rel}:{line_of(start)}: a glob import of `lodestar_log` brings in `emit`: name what's used")
            elif rest[-1:] == ["SetupToken"] and alias:
                found.append(f"{rel}:{line_of(start)}: renames `SetupToken`: only `auth.setup_token` carries it")
            elif rest == ["Record"]:
                public = re.search(r"\bpub(?:\s*\([^)]*\))?\s*$", clean[max(0, start - 40) : start])
                if public or alias or not builds:
                    found.append(f"{rel}:{line_of(start)}: imports, renames or re-exports `lodestar_log::Record`: only the logging runtime builds one")
    uses = [(a, b) for a, b, _ in uses]
    in_use = lambda pos: any(a <= pos < b for a, b in uses)
    roots = "|".join(["lodestar_log"] + [re.escape(r) for r in renames])
    if not builds:
        # Outside the runtime, a `Record` of the crate only as a type with
        # its lifetime: not built, aliased, or handed to a macro.
        for m in re.finditer(rf"\b(?:{roots})\s*::\s*(?:r#)?Record\b(?!\s*<)", clean):
            # A reference to one, its lifetime elided, is a type too.
            if not in_use(m.start()) and not re.search(r"&\s*(?:'\w+\s+)?(?:::\s*)?$", clean[max(0, m.start() - 12) : m.start()]):
                found.append(f"{rel}:{line_of(m.start())}: `lodestar_log::Record` used but as a type: only the logging runtime builds one")
        for m in re.finditer(rf"\btype\s+\w+\s*(?:<[^>]*>)?\s*=[\s(]*(?:::\s*)?(?:{roots})\s*::\s*(?:r#)?Record\b", clean):
            found.append(f"{rel}:{line_of(m.start())}: a type standing for `lodestar_log::Record`: only the logging runtime builds one")
    # The crate named on its own (a macro argument, a value) or reached
    # through a macro's own name for a path.
    bare = "|".join(["lodestar_log"] + [re.escape(r) for r in local])
    for m in re.finditer(rf"(?<!\w)(?:{bare})\b(?!\s*::)", clean):
        if not in_use(m.start()) and not re.search(r"\bcrate\s+$", clean[max(0, m.start() - 40) : m.start()]):
            found.append(f"{rel}:{line_of(m.start())}: `lodestar_log` named on its own: name the item used")
    others = sorted(set(renames) - set(local))
    if others:
        for m in re.finditer(rf"::\s*(?:{'|'.join(map(re.escape, others))})\b(?!\s*::)", clean):
            if not in_use(m.start()):
                found.append(f"{rel}:{line_of(m.start())}: `lodestar_log` reached by path and handed on: name the item used")
    # The crate's root before a macro's own name for an item.
    for m in re.finditer(rf"\b(?:{roots})\s*::\s*\$\w+", clean):
        found.append(f"{rel}:{line_of(m.start())}: a macro's path through `lodestar_log`: name the item used")
    for m in re.finditer(r"(?:\$\w+|[)*])\s*::\s*\{?\s*(?:r#)?(?:emit|Record)\b", clean):
        found.append(f"{rel}:{line_of(m.start())}: a macro's path to `emit` or `Record`: use `log_event!`")
    roots = "|".join(["lodestar_log"] + [re.escape(r) for r in renames])
    for m in re.finditer(rf"\b(?:{roots})\s*::\s*(?:r#)?emit\b", clean):
        found.append(f"{rel}:{line_of(m.start())}: a direct `lodestar_log::emit`: use `log_event!`")
    # `SetupToken` anywhere but an import, the event's declaration, and a
    # `log_event!` of that event.
    allowed = list(uses)
    # In a `log_event!` of the setup-token event, the `token` field's value.
    for m in re.finditer(r"\blog_event\s*!\s*\(", clean):
        close = call_span(clean, m.end() - 1)
        args = top_level_args(clean, m.end(), close)
        if not args or not re.fullmatch(rf"\s*(?:::)?{SECRET_EVENT}\s*", clean[args[0][0] : args[0][1]]):
            continue
        for a, b in args[1:]:
            field = re.match(r"\s*token\s*=(?!=)", clean[a:b])
            if field:
                allowed.append((a + field.end(), b))
    # In the file that declares it, the setup-token event's declared fields.
    if rel == SECRET_DECLARED_IN:
        for m in re.finditer(r"\bAUTH_SETUP_TOKEN\s*\{", clean):
            block_end = call_span(clean, m.end() - 1)
            fields = re.compile(r"\bfields\s*:\s*\{").search(clean, m.end(), block_end)
            if fields:
                allowed.append((fields.end(), call_span(clean, fields.end() - 1)))
    for m in re.finditer(r"\bSetupToken\b", clean):
        if not any(a <= m.start() < b for a, b in allowed):
            found.append(f"{rel}:{line_of(m.start())}: a `SetupToken` outside `log_event!(AUTH_SETUP_TOKEN, token = …)`")
    return found


def check_source(rel: str, code: str, swept: bool = True, known: set[str] | None = None) -> list[str]:
    """Every finding in one file's source, as `path:line: message`.
    `swept`: the plain-macro rules apply (the file isn't in NOT_YET_SWEPT)."""
    findings = []
    clean = without_tests(strip(code))
    line_of = lambda pos: clean.count("\n", 0, pos) + 1
    if swept and (rel, "tracing") not in EXEMPT:
        findings.extend(plain_macros(rel, clean))
    for start, attr in attributes(clean):
        if not INSTRUMENT.search(attr[attr.index("[") + 1 :]):
            continue
        if "skip_all" not in attr:
            findings.append(f"{rel}:{line_of(start)}: `#[instrument]` without `skip_all` records every argument")
        if INSTRUMENT_RECORDS.search(attr[attr.index("[") + 1 :]):
            findings.append(f"{rel}:{line_of(start)}: `#[instrument(err)]` / `ret` records an error or a return value")
    for m in ERROR_FIELD.finditer(clean):
        findings.append(f"{rel}:{line_of(m.start())}: an untyped error field: use `lodestar_log::Error`")
    if not rel.startswith("crates/log/"):
        findings.extend(secret_paths(rel, clean, known))
    return findings


# The dependency tables a manifest can hold outside dev-dependencies, at
# the top or under `[target.<cfg>]` (Cargo also takes the underscored
# spellings).
DEP_TABLES = ("dependencies", "build-dependencies", "build_dependencies")
DEV_TABLES = ("dev-dependencies", "dev_dependencies")


def manifest_paths(root: Path) -> list[Path]:
    """Every first-party manifest: the crates and the bench (linked into
    `serve --fixture`)."""
    return sorted(root.glob("crates/*/Cargo.toml")) + sorted(root.glob("bench/Cargo.toml"))


def workspace_deps(root: Path) -> tuple[dict, list[str]]:
    """The root manifest's `[workspace.dependencies]`, for `x.workspace =
    true` entries, and any problem reading it."""
    p = root / "Cargo.toml"
    if not p.is_file():
        return {}, []
    try:
        doc = tomllib.loads(p.read_text(encoding="utf-8"))
    except (tomllib.TOMLDecodeError, UnicodeDecodeError) as e:
        return {}, [f"Cargo.toml: doesn't parse ({e}): the logging check can't read it"]
    deps = doc.get("workspace", {}).get("dependencies", {})
    return (deps if isinstance(deps, dict) else {}), []


def dep_tables(doc: dict) -> list[tuple[str, dict]]:
    """Every non-dev dependency table in a parsed manifest, named as a
    finding shows it: `[dependencies]`, `[target.'cfg(…)'.build-dependencies]`."""
    out = []
    for name in DEP_TABLES:
        if isinstance(doc.get(name), dict):
            out.append((name, doc[name]))
    targets = doc.get("target", {})
    if isinstance(targets, dict):
        for cfg, table in targets.items():
            if not isinstance(table, dict):
                continue
            for name in DEP_TABLES:
                if isinstance(table.get(name), dict):
                    out.append((f"target.'{cfg}'.{name}", table[name]))
    return out


def package_of(name: str, spec, workspace: dict) -> str:
    """The crate a dependency entry really names: its `package`, or the
    workspace entry's for `x.workspace = true`, else its key."""
    if isinstance(spec, dict):
        if isinstance(spec.get("package"), str):
            return spec["package"]
        if spec.get("workspace") is True:
            return package_of(name, workspace.get(name), {})
    return name


def manifests(root: Path) -> list[str]:
    """A dependency on the `log` crate (its macros are another way round
    `log_event!`), or one renamed from `tracing`, in any first-party
    manifest's dependency tables, `[target.<cfg>]` ones and inline tables
    included. Dev-dependencies serve tests only. A manifest that doesn't
    parse is a finding: the check fails closed."""
    workspace, out = workspace_deps(root)
    for p in manifest_paths(root):
        rel = p.relative_to(root).as_posix()
        try:
            doc = tomllib.loads(p.read_text(encoding="utf-8"))
        except (tomllib.TOMLDecodeError, UnicodeDecodeError) as e:
            out.append(f"{rel}: doesn't parse ({e}): the logging check can't read it")
            continue
        for table, deps in dep_tables(doc):
            for name, spec in deps.items():
                package = package_of(name, spec, workspace)
                if package == "log":
                    out.append(f"{rel}: [{table}] {name}: the `log` crate: use `log_event!`")
                elif package == "tracing" and name != "tracing":
                    out.append(f"{rel}: [{table}] {name}: `tracing` renamed: use `log_event!`")
                elif package == "lodestar-log" and name != "lodestar-log":
                    out.append(f"{rel}: [{table}] {name}: `lodestar-log` renamed: use its own name")
    return out


def sources(root: Path) -> list[Path]:
    return sorted(
        p
        for p in root.glob("crates/*/src/**/*.rs")
        if not is_test_file(p.relative_to(root))
    )


def run(root: Path, not_yet: list[str] = NOT_YET_SWEPT) -> list[str]:
    problems = manifests(root)
    listed = set(not_yet)
    for entry in not_yet:
        p = root / entry
        if not p.is_file():
            problems.append(f"{entry}: in NOT_YET_SWEPT but missing: take it off the list")
        elif not plain_macros(entry, without_tests(strip(p.read_text(encoding="utf-8")))):
            problems.append(f"{entry}: in NOT_YET_SWEPT but has no plain macro left: take it off the list")
    # The crate's other names in any file count in every file: one may be
    # declared in one module and used from another.
    texts = {p.relative_to(root).as_posix(): p.read_text(encoding="utf-8") for p in sources(root)}
    cleaned = {rel: without_tests(strip(code)) for rel, code in texts.items() if not rel.startswith("crates/log/")}
    known: set[str] = set()
    grew = True
    while grew:
        before = len(known)
        for clean in cleaned.values():
            known |= crate_names(clean, known)
        grew = len(known) > before
    for rel, code in texts.items():
        problems.extend(check_source(rel, code, swept=rel not in listed, known=known))
    return problems


def assigned(source: str, name: str):
    """The literal assigned to `name` at the top of a copy of this script,
    or None when there's no such assignment."""
    for node in ast.parse(source).body:
        if (
            isinstance(node, ast.Assign)
            and any(isinstance(t, ast.Name) and t.id == name for t in node.targets)
        ):
            return ast.literal_eval(node.value)
        # `NAME: list[str] = []`, as an empty list is best written.
        if (
            isinstance(node, ast.AnnAssign)
            and isinstance(node.target, ast.Name)
            and node.target.id == name
            and node.value is not None
        ):
            return ast.literal_eval(node.value)
    return None


def listed_in(source: str) -> list[str] | None:
    """The NOT_YET_SWEPT list in a copy of this script, or None."""
    value = assigned(source, "NOT_YET_SWEPT")
    return None if value is None else list(value)


def exempt_in(source: str) -> set | None:
    """The EXEMPT keys in a copy of this script, or None."""
    value = assigned(source, "EXEMPT")
    return None if not isinstance(value, dict) else set(value)


def grown(base: list[str] | None, now: list[str]) -> list[str]:
    """Entries `now` adds to `base`'s list (none when base has no list)."""
    if base is None:
        return []
    return [f"{e}: added to NOT_YET_SWEPT: the list may only shrink" for e in now if e not in base]


def grown_exempt(base: set | None, now: dict) -> list[str]:
    """Exemptions `now` adds to `base`'s (none when base has no script)."""
    if base is None:
        return []
    return [
        f"{path} ({rule}): added to EXEMPT: exemptions may only shrink"
        for path, rule in sorted(now)
        if (path, rule) not in base
    ]


class BaseUnreadable(Exception):
    """The base has the script, but its lists can't be read."""


def against_base(source: str | None, not_yet: list[str], exempt: dict) -> list[str]:
    """What the lists add to the base's copy of this script (`source`,
    None when the base has none). Fails closed: a copy whose lists can't
    be read is a finding, never a pass."""
    if source is None:
        return []
    try:
        base_not_yet = listed_in(source)
        base_exempt = exempt_in(source)
    except (SyntaxError, ValueError, TypeError) as e:
        return [f"--base: the base's log_lint.py can't be read ({e}): the lists can't be compared"]
    problems = []
    if base_not_yet is None:
        problems.append("--base: the base's log_lint.py has no readable NOT_YET_SWEPT list")
    if base_exempt is None:
        problems.append("--base: the base's log_lint.py has no readable EXEMPT table")
    problems += grown(base_not_yet, not_yet)
    problems += grown_exempt(base_exempt, exempt)
    return problems


def base_source(root: Path, ref: str) -> str | None:
    """The base's copy of this script, or None when it has none. A ref
    that doesn't resolve fails the check rather than passing it."""
    if subprocess.run(
        ["git", "-C", str(root), "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}"],
        capture_output=True,
    ).returncode != 0:
        raise BaseUnreadable(f"--base {ref}: no such commit")
    path = f"{ref}:.github/scripts/log_lint.py"
    if subprocess.run(["git", "-C", str(root), "cat-file", "-e", path], capture_output=True).returncode != 0:
        # No such file at the base yet: nothing to compare with.
        return None
    shown = subprocess.run(["git", "-C", str(root), "show", path], capture_output=True, text=True)
    if shown.returncode != 0:
        raise BaseUnreadable(f"--base {ref}: its log_lint.py can't be read")
    return shown.stdout


def main() -> int:
    args = sys.argv[1:]
    base = None
    if args[:1] == ["--base"]:
        base, args = args[1], args[2:]
    root = Path(args[0]) if args else Path(__file__).resolve().parents[2]
    problems = run(root)
    if base is not None:
        try:
            problems.extend(against_base(base_source(root, base), NOT_YET_SWEPT, EXEMPT))
        except BaseUnreadable as e:
            problems.append(str(e))
    for p in problems:
        print(p)
    if problems:
        print(f"log_lint: {len(problems)} problem(s)")
        return 1
    n = len(sources(root))
    print(f"log_lint: ok ({n} files, {len(NOT_YET_SWEPT)} not yet swept)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
