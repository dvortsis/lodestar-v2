#!/usr/bin/env python3
"""The workspace's unsafe-code check (docs/decisions/2026-11-30-X-sec-S8-42.md).

The workspace forbids `unsafe` (`[workspace.lints.rust] unsafe_code =
"forbid"` in the root Cargo.toml). This check fails when:

- the root's workspace lints don't forbid `unsafe_code`, or its
  `exclude` is anything but `fuzz`;
- the root's `members` or `exclude` isn't a list of relative paths or
  globs inside the repo, or a member resolves outside it;
- a manifest, config, lock or toolchain file isn't UTF-8 TOML;
- a workspace member (from the root's `members` globs, and every member
  `cargo metadata` reports) doesn't take the workspace lints (`[lints]
  workspace = true`), except the crates in EXCEPTIONS, whose lint tables
  must equal the workspace's with `unsafe_code` at `deny`;
- a manifest with a package is neither a member nor `fuzz/`;
- `fuzz/` (its own workspace) doesn't forbid `unsafe_code`, or its
  `[workspace]` table isn't empty;
- a member or `fuzz/` has a proc-macro target (however it's declared,
  `crate-type` included),
  a target whose source isn't a checked `.rs` file, or a package or
  target on an edition before 2021;
- a manifest has a `[project]` table or sets `cargo-features`, or patches or replaces
  dependencies; a lock file names a source other than crates.io, or
  gives a package BUILD_DEPENDENCIES names any source but crates.io; the
  repo holds anything under a folder named `target` (any letter case),
  or compiled code
  (COMPILED: crates, objects, libraries, executables; any letter case);
- a file is named `Cargo.toml` or `Cargo.lock` in another letter case;
- a Cargo config (any letter case; read as TOML, every key and string)
  sets anything but [build] (jobs, target, rustflags), [target.*]
  rustflags, [term], [cargo-new]
  and [future-incompat-report]; or names `unsafe_code` or
  `RUSTC_BOOTSTRAP`, or passes a flag that lowers or caps lints (`-A`,
  `-W`, `--allow`, `--warn`, `--force-warn`, `--cap-lints`, `-Z
  crate-attr`, split, joined with `=` or run together), names a crate,
  a search path or the sysroot (`--extern`, `-L`, `-l`, `--sysroot`)
  or passes a rustc argument file (`@...`); or its rustflags pass
  anything but the `-C` options CODEGEN_OPTIONS lists,
  `--cfg`, `--check-cfg`, `-D`/`--deny` and `-F`/`--forbid` with a
  value, `-g` and `-O` (a string is printable ASCII split on spaces; a
  list's items are single arguments of printable ASCII but space); or a
  manifest sets a profile's `rustflags` or `incremental`;
- a member or `fuzz/` has a build script and BUILD_SCRIPTS doesn't list
  it, a build-dependency (in any [target.*] too) isn't one
  BUILD_DEPENDENCIES lists by its own name and from crates.io (its entry
  sets only BUILD_DEPENDENCY_KEYS, also in the [workspace.dependencies]
  entry `workspace = true` takes), or a package sets `links`;
- a crate BUILD_SCRIPTS lists sets a `build` key other than `true` or
  `"build.rs"`, or a file BUILD_SCRIPT_FILES lists is missing or holds
  other bytes (CRLF read as LF);
- a `.rs` file, or any file in a crate BUILD_SCRIPTS lists, names a
  build-script line outside BUILD_DIRECTIVES that adds to what rustc
  links (LINK_DIRECTIVE);
- a file (but the docs/ files DOCS_DATA covers) sets an environment
  variable ENV_NAMES lists (or MSVC's LINK or CL, where it sets one),
  but for the settings ALLOWED_SETTING matches, or passes cargo a
  config, a target folder or rustc flags a config's rustflags couldn't,
  or, in a file that runs, picks cargo's toolchain or unstable options
  on its command line (`_env_line`); or puts the workspace, the working folder or a relative
  folder on PATH or in GITHUB_PATH (`_path_line`);
- a script, or a file under `.github/`, is UTF-16 or UTF-32; a file is
  named after a toolchain tool (TOOL_NAMED); or a file is compiled code
  by its name (COMPILED) or its first bytes (COMPILED_MAGIC);
- a scanned file has a `link` attribute (`link` named in any attribute,
  `cfg_attr` included, or `link(` with one of that attribute's keys
  anywhere);
- a toolchain file sets anything but a channel (`stable`, or a release
  from 1.74, the first that reads `[lints]`), components, targets and a
  profile;
- cargo runs (for `cargo metadata`) only once the checks above on the
  manifests, configs and toolchain files pass;
- a scanned file isn't UTF-8, starts with `#!` (after a byte order
  mark) not followed by `[` or with `---`, or has a `#![feature]`
  attribute, inside `cfg_attr` too (files are read as rustc reads them:
  line endings untouched, and the characters outside ASCII that rustc
  counts as whitespace read as spaces);
- a scanned file names `include` (the macro, or an identifier with that
  name) other than as a direct call (`include!`), or in a macro body or
  a macro call's arguments; or calls `include!` with anything but a
  plain string naming a checked `.rs` file (a file GENERATED_INCLUDES
  lists may also name a `.rs` file in OUT_DIR);
- a `#[path]` (or `cfg_attr` path) attribute sits in a macro body or a
  macro call's arguments, or isn't a plain string naming a checked `.rs`
  file;
- a `mod` in a macro body or a macro call's arguments isn't inline
  (`mod name {` or `mod $name {`);
- a `.rs` file (every file git tracks or would track) is in no
  workspace member and not in `fuzz/`, and NOT_BUILT doesn't list it;
- the repo holds a symlink or a submodule (the check reports it and
  stops there, before it reads any file);
- `extern` comes before anything but a function or `crate` naming a
  sysroot crate (SYSROOT_CRATES), so no file has an `extern` block;
- in an exception crate: `include` is named at all; a `#[path]` (any
  attribute's `path =`) isn't a plain string naming a checked `.rs` file
  in its own folder; a `mod` outside macros isn't `mod name;` or `mod
  name {`, or its file isn't a checked `.rs` file; git ignores a `.rs`
  file there; the manifest sets a target `path`; or it has a build
  script (a `build` key other than `false`, or a `build.rs` without
  `build = false`);
- a scanned file has `unsafe` (in any position: blocks, functions,
  impls, traits, extern blocks, `unsafe(...)` attributes) or a lint
  attribute that lowers `unsafe_code` (`allow`, `expect`, `warn`, inside
  `cfg_attr` too, or `unsafe_code` named anywhere outside a `forbid` or
  `deny` attribute) other than the reviewed counts in REVIEWED;
- any file lowers `unsafe_code` for a whole crate (`#![allow(...)]`);
- an `unsafe` keyword has no `// SAFETY:` comment directly above its
  line (attributes may sit between).

`forbid` and `deny` attributes are always fine. Comments, strings
(raw, byte and C strings included), char literals and raw identifiers
never count.

Usage: python3 -I .github/scripts/unsafe_policy.py [repo root]
       python3 -I .github/scripts/unsafe_policy.py --static-only [repo root]
       python3 -I .github/scripts/unsafe_policy.py --record MARKER [repo root]
       python3 -I .github/scripts/unsafe_policy.py --built MARKER [repo root]

With --static-only, cargo never runs: members come from the root
manifest alone (unsafe-policy-guard.yml runs main's copy this way on a
pull request's files). With --record, the check also writes to MARKER
the target and build directories, the workspace's package names (and
those with a build script) and a sha256 for
every file it listed (of the bytes it read, for each file it read). With
--built, run after a build, it reads the dep-info files newer than
MARKER: every file rustc read in the repo must be one the check scanned
and unchanged since, or not a `.rs` file; every file read for an
exception crate must be in that crate's folder and be a scanned `.rs`
file, or another scanned file that holds no site when read as Rust, and
each exception crate must have been built; every file another workspace
crate read under the target or build directory (what build scripts
wrote) must hold no site; each workspace build script's saved output,
whatever its age and in either of cargo's layouts, holds only
BUILD_DIRECTIVES among its `cargo:` lines, and its `rustc-env` lines set
only names BUILD_ENV matches; each workspace package with a build script
left an output; and a dep-info file, a file
it names or a build script's output that can't be read fails.
"""

import copy
import fnmatch
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path, PurePosixPath

if sys.version_info < (3, 11):
    sys.exit("unsafe_policy.py needs Python 3.11 or later (tomllib).")

import tomllib  # noqa: E402

POLICY = (
    "The workspace forbids unsafe code (root Cargo.toml [workspace.lints]); "
    "a reviewed site is added as docs/decisions/2026-11-30-X-sec-S8-42.md says."
)

# Reviewed sites: file -> how many `unsafe` keywords it has, each with one
# lint attribute that allows it and a `// SAFETY:` comment.
REVIEWED = {
    "crates/store/src/memstats.rs": 2,
    "crates/network-policy/src/iface.rs": 1,
    "crates/network-policy/src/host_model.rs": 1,
    "crates/winfs/src/windows.rs": 2,
}

# Members whose lint tables equal the workspace's, but with `unsafe_code`
# at `deny`, so a reviewed site can allow it.
EXCEPTIONS = {
    "crates/store",
    "crates/network-policy",
    "crates/winfs",
}

FUZZ = "fuzz"

# Crates that may have a build script, each with why, and the crates any
# member's build script may depend on.
BUILD_SCRIPTS = {
    "crates/lodestar": "Embeds the web UI and the build details /system reports.",
}
# The files those build scripts are made of, each with the sha256 of its
# bytes (CRLF read as LF). Changing one changes this list too, so the
# guard, which runs main's copy, stays red until the change merges.
BUILD_SCRIPT_FILES = {
    "crates/lodestar/build.rs": "f64297a3a8b13f2d722ddc5b5950bfe50cd783e4ad9a79c676fc5197a76747ee",
    "crates/lodestar/src/web_build.rs": "9090b00b7f332a634442af6a079d35b7cd6552ed2a49fafad2222d8da78ce514",
}
BUILD_DEPENDENCIES = {"base64", "brotli", "flate2", "sha2"}
# The keys a build-dependency's entry may set: crates.io only (no path,
# git, registry or registry-index).
BUILD_DEPENDENCY_KEYS = {
    "version", "features", "default-features", "default_features", "optional", "workspace", "package",
}
# The `cargo:` and `cargo::` lines a workspace build script may print.
BUILD_DIRECTIVES = {
    "rerun-if-changed", "rerun-if-env-changed", "rustc-env", "rustc-cfg",
    "rustc-check-cfg", "warning", "error",
}
# The variables a `rustc-env` line may set.
BUILD_ENV = re.compile(r"LODESTAR_BUILD_[A-Z0-9_]+")
# Environment variables a file may not set (`_env_line`): every
# CARGO_* and RUSTUP_* variable but ENV_CARGO_OK, and those that set
# rustc's or rustdoc's flags, the compiler, a wrapper or a linker, or a C
# toolchain a build may use. The docs/ files DOCS_DATA covers aren't
# checked, and the settings ALLOWED_SETTING matches pass.
ENV_CARGO_OK = r"TERM_COLOR|BUILD_JOBS|PROFILE_(?:DEV|TEST|RELEASE)_DEBUG|PROFILE_RELEASE_STRIP"
ENV_NAMES = (
    r"_+CARGO_[A-Za-z0-9_]+|CARGO_(?!(?:" + ENV_CARGO_OK + r")(?![A-Za-z0-9_]))[A-Za-z0-9_]+|RUSTUP_[A-Za-z0-9_]+"
    r"|RUSTFLAGS|RUSTDOCFLAGS|RUSTC|RUSTDOC|RUSTC_LINKER|RUSTC_WRAPPER|RUSTC_WORKSPACE_WRAPPER"
    r"|RUSTC_BOOTSTRAP|COMPILER_PATH|LIBRARY_PATH|LD_PRELOAD|LD_AUDIT"
    r"|(?:TARGET_|HOST_)?(?:CC|CXX|AR|CFLAGS|CXXFLAGS|ARFLAGS|LDFLAGS|CPPFLAGS)(?:_[a-z0-9_.-]+)?"
)
_NAME = rb"[\"']?(?:" + ENV_NAMES.encode() + rb")[\"']?(?![A-Za-z0-9_])"
# Forms that name the variable through a call, a subscript, a Windows
# shell or a process.env field; matched in any letter case, as Windows
# reads names. Every checked file is held to these.
_QNAME = rb"[\"'](?:" + ENV_NAMES.encode() + rb")[\"']"
_PSITEM = rb"(?<![A-Za-z0-9_])(?:Set-Item|New-Item|Set-Content|Add-Content|si|ni)\s[^\n]*env:[\\/]?"
ENV_CALL = re.compile(
    rb"(?<![A-Za-z0-9_])(?:env|set_var|insert|putenv|setdefault|SetEnvironmentVariable|Add)\s*\(\s*"
    + _QNAME + rb"\s*,"
    rb"|(?<![A-Za-z0-9_])envs\s*\([^\n]*?" + _QNAME +
    rb"|\[\s*" + _QNAME + rb"\s*\]\s*\+?=(?![=>])"
    rb"|(?<![A-Za-z0-9_])env(?::[\\/]?|\.)" + _NAME + rb"\}?\s*\+?=(?![=>])"
    rb"|" + _PSITEM + _NAME +
    rb"|(?<![A-Za-z0-9_])setx\s+" + _NAME +
    rb"|(?<![A-Za-z0-9_])set\s+(?:/[aApP]\s+)?" + _NAME + rb"\s*\+?=",
    re.I,
)
# `export`, `declare`, `typeset`, `local` or `readonly` naming one, in
# any letter case (not in JavaScript or TypeScript, where `export` is a
# keyword), and in a Python file a dict key naming one, in any letter
# case (but the data keys `rustc` and `rustdoc`, in lower case).
_VALUE = rb"(?:=(?:'[^'\n]*'|\"[^\"\n]*\"|[^\s;'\"])*)?"
_SETTER = (
    rb"(?<![A-Za-z0-9_])(?:export|declare|typeset|local|readonly)(?:[ \t]+-[A-Za-z]+)*"
    rb"(?:[ \t]+[A-Za-z_][A-Za-z0-9_]*" + _VALUE + rb")*?[ \t]+"
)
ENV_EXPORT = re.compile(_SETTER + _NAME, re.I)
# A shell's assignment at the start of a command (a YAML `run:` value's
# included), in any letter case. Files a shell runs are held to it
# (SHELL_EXT, a Dockerfile, `#!`).
ENV_PREFIX = re.compile(
    rb"(?:^|[;&|(`{]|\$\(|(?<![A-Za-z0-9_])(?:env|RUN|then|do|else|exec|time|nohup)(?![A-Za-z0-9_-])"
    rb"|^[ \t]*(?:-[ \t]+)?run:)"
    rb"(?:[ \t]+-[A-Za-z-]+)*[ \t]*(?:[A-Za-z_][A-Za-z0-9_]*" + _VALUE + rb"[ \t]+)*"
    rb"(?:" + ENV_NAMES.encode() + rb")\+?=",
    re.I | re.M,
)
SHELL_EXT = (".sh", ".bash", ".zsh", ".yml", ".yaml", ".dockerfile")
ENV_PY_KEY = re.compile(rb"[\"'](?:" + ENV_NAMES.encode() + rb")[\"']\s*:", re.I)
# MSVC's LINK and CL (and _LINK_, _CL_), in their own case and only in
# forms that set them: export and the like, a Dockerfile's ENV or ARG,
# setx, set, PowerShell's env:, a subscript, a workflow's env key or a
# GITHUB_ENV line.
_MSVC = rb"[\"']?(?:LINK|CL|_LINK_|_CL_)[\"']?(?![A-Za-z0-9_])"
ENV_MSVC = re.compile(
    _SETTER + _MSVC
    + rb"|(?<![A-Za-z0-9_])(?:ENV|ARG|setenv|setx)[ \t]+" + _MSVC
    + rb"|(?<![A-Za-z0-9_])set[ \t]+(?:/[aApP][ \t]+)?" + _MSVC + rb"\s*\+?="
    + rb"|(?<![A-Za-z0-9_])env:[\\/]?" + _MSVC + rb"\}?\s*\+?=(?![=>])"
    + rb"|" + _PSITEM + _MSVC
    + rb"|\[\s*" + _MSVC + rb"\s*\]\s*\+?=(?![=>])"
    + rb"|(?<![A-Za-z0-9_])" + _MSVC + rb"<<"
)
ENV_MSVC_KEY = re.compile(rb"(?:^[ \t-]*|[{,][ \t]*)" + _MSVC + rb"\s*:", re.M)
ENV_MSVC_WORD = re.compile(rb"(?<![A-Za-z0-9_])(?:LINK|CL|_LINK_|_CL_)\s*=")
# Settings that pass: incremental builds turned off, a target folder
# under /tmp or under the repo's own target folder (which holds nothing,
# check_manifests), and a toolchain `_channel_ok` takes. `_env_line`
# blanks them before it looks.
_INCREMENTAL = rb"CARGO_INCREMENTAL|CARGO_BUILD_INCREMENTAL|CARGO_PROFILE_[A-Za-z0-9_]+_INCREMENTAL"
_STEP = rb"/(?!\.\.?(?![A-Za-z0-9._-]))[A-Za-z0-9._-]+"
_TMP = rb"/tmp(?:" + _STEP + rb")+"
ALLOWED_SETTING = re.compile(
    rb"(?<![A-Za-z0-9_])[\"']?(?:"
    rb"(?:" + _INCREMENTAL + rb")[\"']?[ \t]*(?:\][ \t]*)?[:=,][ \t]*[\"']?(?:0|false)[\"']?"
    rb"|CARGO_TARGET_DIR[\"']?[ \t]*(?:\][ \t]*)?[:=,][ \t]*"
    rb"(?:[\"']?(?:" + _TMP + rb"|(?:\./)?target(?:" + _STEP + rb")*)[\"']?"
    rb"|str\(repo[ \t]*/[ \t]*\"target\"[ \t]*/[ \t]*\"[a-z0-9-]+\"\))"
    rb"|RUSTUP_TOOLCHAIN[\"']?[ \t]*(?:\][ \t]*)?[:=,][ \t]*[\"']?(?P<channel>[A-Za-z0-9._-]+)[\"']?"
    rb")(?=[\s,;)}\]#]|$)",
    re.M,
)
# Files a shell, PowerShell, Python or Node may run. A UTF-16 or UTF-32
# file among them, or under `.github/`, fails (`_wide`).
SCRIPT_EXT = (
    ".sh", ".bash", ".zsh", ".ps1", ".psm1", ".psd1", ".py", ".pyw", ".cmd", ".bat",
    ".js", ".mjs", ".cjs", ".ts", ".mts", ".cts", ".yml", ".yaml", ".dockerfile",
)
JS_EXT = (".js", ".mjs", ".cjs", ".ts", ".mts", ".cts", ".svelte", ".jsx", ".tsx")
# Binary formats: a file with one of these extensions that holds a NUL
# byte is held to the any-case forms only. Every other file is held to
# every form.
BINARY_EXT = (
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico", ".bmp", ".avif", ".woff", ".woff2",
    ".ttf", ".otf", ".eot", ".zip", ".gz", ".tgz", ".xz", ".zst", ".bz2", ".7z", ".pdf",
    ".wasm", ".sqlite", ".db", ".mp3", ".mp4", ".webm", ".ogg", ".wav",
)
# Bare forms, in the names' own case: `NAME=` (not `==` or `=>`),
# `NAME:`, `["NAME"] =`, `export|ENV|ARG|setenv|set NAME`. Every text
# file but a `.rs` file (where both are Rust) is held to these.
ENV_SET = re.compile(
    rb"(?<![A-Za-z0-9_])" + _NAME + rb"\s*(?::|\+?=(?![=>])|\]\s*\+?=)"
    rb"|(?<![A-Za-z0-9_])(?:export|ENV|ARG|setenv|set)\s+" + _NAME
)
# A multi-line value written to GITHUB_ENV (`NAME<<EOF`), in any case.
ENV_HEREDOC = re.compile(rb"(?<![A-Za-z0-9_])" + _NAME + rb"<<", re.I)
# A workflow's env keys, in any letter case (a Windows runner reads them so).
ENV_KEY = re.compile(rb"(?:^[ \t-]*|[{,][ \t]*)" + _NAME + rb"\s*:", re.I | re.M)
# A cargo command line that passes `--config` (or `-Z config`) or
# `--target-dir`, and the flags after `--` on `cargo ... rustc|rustdoc`,
# which pass only what a config's rustflags may (`_flags_ok`). Quotes are
# taken out of each word first, as a shell would.
CMD_CARGO = re.compile(rb"(?<![A-Za-z0-9_])cargo(?![A-Za-z0-9_])(?:-[A-Za-z0-9_-]+)?(?:\.exe)?[\"']?\s[^\n]*", re.I)
CMD_CARGO_CONFIG = re.compile(rb"\s(?:--config(?![A-Za-z0-9_-])|--target-dir(?![A-Za-z0-9_-])|-Z\s*config)", re.I)
# A cargo command line that picks its own toolchain or turns on unstable
# options, in a file that runs. The fuzz runs' lines pass (cargo-fuzz
# needs a nightly toolchain): each (file, line) pair below, matched on the
# file and on the whole line as it reads with quotes taken out. The build
# line in each fuzz workflow, and fuzz/run-shard.sh's run line, whose
# target, corpus folders and libFuzzer options the script checks first.
CMD_CARGO_CHANNEL = re.compile(rb"^[^\s]+\s+\+|\s-Z")
CMD_CARGO_FUZZ = frozenset({
    (".github/workflows/ci.yml", b"cargo +nightly fuzz build --target x86_64-unknown-linux-gnu"),
    (".github/workflows/fuzz-nightly.yml", b"cargo +nightly fuzz build --target x86_64-unknown-linux-gnu"),
    (".github/workflows/gates-v1.yml", b"cargo +nightly fuzz build --target x86_64-unknown-linux-gnu"),
    ("fuzz/run-shard.sh",
     b"cargo +nightly fuzz run --target x86_64-unknown-linux-gnu $t ${corpus[@]} -- ${flags[@]} -max_total_time=$seconds; then"),
})
CMD_CARGO_PASS = re.compile(rb"(?<![A-Za-z0-9_-])(?:rustc|rustdoc)(?![A-Za-z0-9_-])[^\n]*?\s--(?:\s+([^\n]*)|$)", re.I)
# A line that writes to GITHUB_ENV or GITHUB_PATH and names a variable
# ENV_NAMES lists, in any letter case.
GITHUB_FILE = re.compile(rb"GITHUB_(?:ENV|PATH)", re.I)
ENV_WORD = re.compile(rb"(?<![A-Za-z0-9_])(?:" + ENV_NAMES.encode() + rb")(?![A-Za-z0-9_])", re.I)
# The docs/ files exempt from the environment check: text and data CI
# doesn't run. Scripts there (Python, PowerShell, shell, JS) are checked.
DOCS_DATA = {
    ".md", ".txt", ".csv", ".log", ".prom", ".json", ".jsonl", ".sql", ".png", ".svg",
    ".jpg", ".jpeg", ".gif", ".webp", ".zip",
}
# Text no `.rs` file, and no file in a crate BUILD_SCRIPTS lists, holds:
# the build-script lines that add to what rustc links.
LINK_DIRECTIVE = re.compile(rb"rustc[-_][a-z_-]*link|rustc[-_]flags", re.I)

# Files that may include! a Rust file their crate's build script writes
# to OUT_DIR (`include!(concat!(env!("OUT_DIR"), "/name.rs"))`). The
# after-build check reads what was written.
GENERATED_INCLUDES = {"crates/lodestar/src/web.rs"}

# `.rs` files in no crate that's built, each with why.
NOT_BUILT = {
    "docs/soak/evidence/2026-10-24-metadata-throughput/lookup-progress-probe.rs":
        "Soak evidence, kept as text and never built.",
    "docs/reviews/dht-survey-evidence/followup-regressions.rs":
        "Review evidence, kept as text and never built.",
    "docs/reviews/dht-survey-evidence/review-regressions.rs":
        "Review evidence, kept as text and never built.",
    "docs/code-review/evidence/bugbot-v0.5-2026-10-24/search-cache-cancellation.rs":
        "Review evidence, kept as text and never built.",
    "docs/code-review/evidence/bugbot-v0.5-2026-10-24/storage-regressions.rs":
        "Review evidence, kept as text and never built.",
}


# ---------------------------------------------------------------- lexer


# Where a comment, literal or newline can start; everything else is skipped.
RUST_SPACE = {c: " " for c in (0x85, 0x200E, 0x200F, 0x2028, 0x2029)}
START = set("\n/\"'bcr")
NEXT = re.compile(r"[\n/\"'bcr]")
RAW_STRING = re.compile(r'(?:b|c)?r(#*)"')
RAW_IDENT = re.compile(r"r#[A-Za-z_][A-Za-z0-9_]*")


def _ident_char(c: str) -> bool:
    # Outside ASCII, a character in code rustc accepts is part of a name.
    return c.isalnum() or c == "_" or ord(c) > 127


def strip(src: str) -> tuple[str, set[int], set[int]]:
    """`src` with comments, string and char literals and raw identifiers
    replaced by spaces (newlines kept, so offsets and lines stay put).
    Also the 1-based lines a comment touches and the lines a literal
    touches."""
    out = list(src)
    comment_lines: set[int] = set()
    literal_lines: set[int] = set()
    n = len(src)
    i = 0
    line = 1

    # Where the last literal ended: the name characters straight after it
    # are its suffix, so no prefix or `r#` starts there.
    suffix_at = -1

    def blank(start: int, end: int, lines: set[int]) -> None:
        nonlocal line, suffix_at
        if lines is literal_lines:
            suffix_at = end
        lines.add(line)
        for k in range(start, end):
            if src[k] == "\n":
                line += 1
                lines.add(line)
            else:
                out[k] = " "

    def string_end(start: int) -> int:
        """`start` is just past an opening `"`; the index past the closing one."""
        k = start
        while k < n:
            if src[k] == "\\":
                k += 2
                continue
            if src[k] == '"':
                return k + 1
            k += 1
        return n

    while i < n:
        c = src[i]
        if c not in START:
            m = NEXT.search(src, i)
            i = m.start() if m else n
            continue
        if c == "\n":
            line += 1
            i += 1
            continue
        if src.startswith("//", i):
            end = src.find("\n", i)
            end = n if end < 0 else end
            blank(i, end, comment_lines)
            i = end
            continue
        if src.startswith("/*", i):
            depth = 0
            k = i
            while k < n:
                if src.startswith("/*", k):
                    depth += 1
                    k += 2
                elif src.startswith("*/", k):
                    depth -= 1
                    k += 2
                    if depth == 0:
                        break
                else:
                    k += 1
            blank(i, k, comment_lines)
            i = k
            continue
        if c in "bcr" and i != suffix_at and not (i > 0 and _ident_char(src[i - 1])):
            # Raw strings and raw identifiers: r"", r#""#, br"", cr"", r#ident.
            m = RAW_STRING.match(src, i)
            if m:
                hashes = m.group(1)
                close = '"' + hashes
                end = src.find(close, m.end())
                end = n if end < 0 else end + len(close)
                blank(i, end, literal_lines)
                i = end
                continue
            m = RAW_IDENT.match(src, i)
            if m:
                # A raw identifier is the name after `r#`, never the keyword:
                # `r#unsafe_code` is the lint, `r#unsafe` is not `unsafe`.
                out[i] = out[i + 1] = " "
                if src[i + 2 : m.end()] == "unsafe":
                    for k in range(i + 2, m.end()):
                        out[k] = "_"
                i = m.end()
                continue
            # Byte and C strings, byte chars.
            if src.startswith(('b"', 'c"'), i):
                end = string_end(i + 2)
                blank(i, end, literal_lines)
                i = end
                continue
            if src.startswith("b'", i):
                end = _char_end(src, i + 1)
                if end:
                    blank(i, end, literal_lines)
                    i = end
                    continue
        if c == '"':
            end = string_end(i + 1)
            blank(i, end, literal_lines)
            i = end
            continue
        if c == "'":
            end = _char_end(src, i)
            if end:
                blank(i, end, literal_lines)
                i = end
                continue
            # A lifetime or a label: keep it, name and all, as code (a raw
            # one, `'r#name`, is read as a raw identifier next).
            i += 1
            if not src.startswith("r#", i):
                while i < n and _ident_char(src[i]):
                    i += 1
            continue
        i += 1
    return "".join(out), comment_lines, literal_lines


def _char_end(src: str, i: int) -> int:
    """`src[i]` is `'`: the index past a char literal starting there, or 0
    when it's a lifetime or label (`'a`, `'static`, `'outer:`)."""
    n = len(src)
    if i + 1 >= n:
        return 0
    if src[i + 1] == "\\":
        k = i + 2
        if k < n and src[k] == "u" and k + 1 < n and src[k + 1] == "{":
            close = src.find("}", k)
            if close < 0:
                return 0
            k = close + 1
        else:
            k += 1
            if src[i + 2 : i + 3] == "x":
                k += 2
        return k + 1 if k < n and src[k] == "'" else 0
    if src[i + 1] != "\n" and i + 2 < n and src[i + 2] == "'":
        return i + 3
    return 0


# ---------------------------------------------------------------- sites

UNSAFE = re.compile(r"(?<![A-Za-z0-9_])unsafe(?![A-Za-z0-9_])")
LINT = re.compile(r"(?<![A-Za-z0-9_])unsafe_code(?![A-Za-z0-9_])")
INCLUDE = re.compile(r"(?<![A-Za-z0-9_])include(?![A-Za-z0-9_])")
PATH_KEY = re.compile(r"(?<![A-Za-z0-9_])path\s*=")
PATH_VALUE = re.compile(r'path\s*=\s*"([^"\\]*)"')
ATTR = re.compile(r"#\s*(!?)\s*\[")
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
DIRECT_CALL = re.compile(r"\s*!")
MACRO_RULES = re.compile(r"(?<![A-Za-z0-9_])macro_rules\s*!\s*[A-Za-z_][A-Za-z0-9_]*\s*([({\[])")
MOD_ITEM = re.compile(
    r"(?<![A-Za-z0-9_$])(?:pub\s*(?:\([^()]*\))?\s*)?mod(?![A-Za-z0-9_])"
    r"(?:\s+([A-Za-z_][A-Za-z0-9_]*)\s*([;{]))?"
)
CLOSE = {"(": ")", "{": "}", "[": "]"}
CALL = re.compile(r"(?<![A-Za-z0-9_])([A-Za-z_][A-Za-z0-9_]*)\s*!\s*([({\[])")
FEATURE = re.compile(r"(?<![A-Za-z0-9_])feature\s*\(")
MOD_KEYWORD = re.compile(r"(?<![A-Za-z0-9_$])mod(?![A-Za-z0-9_])")
INLINE_MOD = re.compile(r"\s+\$?[A-Za-z_][A-Za-z0-9_]*\s*\{")
LINK_IDENT = re.compile(r"(?<![A-Za-z0-9_])link(?![A-Za-z0-9_])")
# `link(` with one of the attribute's keys, anywhere (a macro may take it
# as tokens and put it in an attribute).
LINK_ARGS = re.compile(
    r"(?<![A-Za-z0-9_])link\s*\(\s*(?:name|kind|modifiers|cfg|wasm_import_module|import_name_type)\s*="
)
EXTERN = re.compile(r"(?<![A-Za-z0-9_])extern(?![A-Za-z0-9_])")
EXTERN_OK = re.compile(r"\s*(?:fn(?![A-Za-z0-9_])|crate\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:;|as(?![A-Za-z0-9_])))")
# The crates rustc's sysroot provides; `extern crate` names only these.
SYSROOT_CRATES = {"core", "alloc", "std", "proc_macro", "test"}
INCLUDE_LITERAL = re.compile(r'\s*"([^"\\]*)"\s*,?\s*')
INCLUDE_OUT_DIR = re.compile(
    r'\s*concat\s*!\s*\(\s*env\s*!\s*\(\s*"OUT_DIR"\s*\)\s*,\s*"/([A-Za-z0-9_.-]+\.rs)"\s*\)\s*,?\s*'
)


def _group_end(code: str, open_at: int) -> int:
    """The offset of the bracket closing the one at `open_at`."""
    open_, depth, k = code[open_at], 0, open_at
    while k < len(code):
        if code[k] == open_:
            depth += 1
        elif code[k] == CLOSE[open_]:
            depth -= 1
            if depth == 0:
                return k
        k += 1
    return k


def _attributes(code: str) -> list[tuple[int, int, bool]]:
    """Attribute spans in stripped code: (start, end, inner)."""
    spans = []
    for m in ATTR.finditer(code):
        depth = 0
        k = m.end() - 1
        while k < len(code):
            if code[k] == "[":
                depth += 1
            elif code[k] == "]":
                depth -= 1
                if depth == 0:
                    break
            k += 1
        spans.append((m.start(), min(k + 1, len(code)), m.group(1) == "!"))
    return spans


def _attr_name(code: str, start: int) -> str | None:
    """The first identifier inside the attribute starting at `start`."""
    m = IDENT.search(code, code.index("[", start) + 1)
    return m.group(0) if m else None


def _lowers(attr: str) -> bool:
    """Whether an attribute's text sets `unsafe_code` to a level below
    `deny`: its nearest enclosing call is anything but forbid or deny."""
    for m in LINT.finditer(attr):
        depth = 0
        k = m.start() - 1
        while k >= 0:
            if attr[k] == ")":
                depth += 1
            elif attr[k] == "(":
                if depth == 0:
                    break
                depth -= 1
            k -= 1
        names = IDENT.findall(attr[:k]) if k >= 0 else []
        if not names or names[-1] not in {"forbid", "deny"}:
            return True
    return False


def scan(src: str) -> dict:
    """The unsafe-code sites in one Rust source: lines of `unsafe`
    keywords, of attributes lowering `unsafe_code`, of crate-level ones,
    and of `unsafe` keywords with no `// SAFETY:` comment above."""
    if src.startswith("\ufeff"):
        src = " " + src[1:]  # rustc skips a byte order mark
    # The characters outside ASCII that rustc reads as whitespace, as spaces.
    src = src.translate(RUST_SPACE)
    # rustc drops a first line starting `#!` unless an attribute follows.
    shebang = src.lstrip(" ").startswith("#!") and not re.match(r" ?#![ \t\n\r\x0b\x0c]*\[", src)
    # A `---` block at the top (frontmatter) isn't read as Rust either.
    shebang = shebang or src.lstrip().startswith("---")
    code, comment_lines, literal_lines = strip(src)
    starts = [0]
    for k, ch in enumerate(code):
        if ch == "\n":
            starts.append(k + 1)

    def line_of(offset: int) -> int:
        lo, hi = 0, len(starts) - 1
        while lo < hi:
            mid = (lo + hi + 1) // 2
            if starts[mid] <= offset:
                lo = mid
            else:
                hi = mid - 1
        return lo + 1

    raw = src.split("\n")
    lines = code.split("\n")
    in_attr = [False] * len(code)
    lowering, crate_level, features = [], [], []
    for start, end, inner in _attributes(code):
        for k in range(start, end):
            in_attr[k] = True
        name = _attr_name(code, start)
        if inner and (name == "feature" or (name == "cfg_attr" and FEATURE.search(code, start, end))):
            features.append(line_of(start))
        if _lowers(code[start:end]):
            lowering.append(line_of(start))
            if inner:
                crate_level.append(line_of(start))

    def kind(no: int) -> str:
        """`blank`, `comment`, `attr` or `code` for a 1-based line."""
        text = lines[no - 1]
        offset = starts[no - 1]
        chars = [k for k, ch in enumerate(text) if not ch.isspace()]
        if no in literal_lines or (chars and not all(in_attr[offset + k] for k in chars)):
            return "code"
        if chars:
            return "attr"
        if no in comment_lines:
            return "comment"
        return "blank"

    for m in LINT.finditer(code):
        if not in_attr[m.start()]:
            # Named outside an attribute (a macro's argument, say): it can
            # reach an `allow`, so it counts as lowering.
            lowering.append(line_of(m.start()))
    lowering.sort()

    keywords, unexplained = [], []
    for m in UNSAFE.finditer(code):
        no = line_of(m.start())
        keywords.append(no)
        above = no - 1
        while above >= 1 and kind(above) == "attr":
            above -= 1
        safety = False
        while above >= 1 and kind(above) == "comment":
            if re.match(r"\s*//\s*SAFETY:", raw[above - 1]):
                safety = True
            above -= 1
        if not safety:
            unexplained.append(no)
    includes = [line_of(m.start()) for m in INCLUDE.finditer(code)]
    # Macro bodies, and the arguments of every macro call: tokens there
    # reach the code only through an expansion.
    bodies = [(m.end(), _group_end(code, m.end() - 1)) for m in MACRO_RULES.finditer(code)]
    calls = [
        (m.end(), _group_end(code, m.end() - 1))
        for m in CALL.finditer(code)
        if m.group(1) != "macro_rules"
    ]
    expanded = bodies + calls

    def inside(pos: int, spans) -> bool:
        return any(a <= pos < b for a, b in spans)

    forwarded = [
        line_of(m.start())
        for m in INCLUDE.finditer(code)
        if not DIRECT_CALL.match(code, m.end()) or inside(m.start(), expanded)
    ]
    attr_spans = _attributes(code)
    attr_ends = {end: start for start, end, _ in attr_spans}
    macro_paths = sorted(
        line_of(key.start())
        for start, end, _ in attr_spans
        if _attr_name(code, start) in {"path", "cfg_attr"}
        for key in PATH_KEY.finditer(code, start, end)
        if inside(key.start(), expanded)
    )
    # In a macro body or a macro call's arguments a module is inline
    # (`mod name {` or `mod $name {`), never loaded from a file.
    macro_mods = [
        line_of(m.start())
        for m in MOD_KEYWORD.finditer(code)
        if inside(m.start(), expanded) and not INLINE_MOD.match(code, m.end())
    ]
    # Each direct include! call: (line, "literal" or "out_dir" or None, value).
    include_args = []
    for m in INCLUDE.finditer(code):
        bang = DIRECT_CALL.match(code, m.end())
        if not bang or inside(m.start(), expanded):
            continue
        k = bang.end()
        while k < len(code) and code[k].isspace():
            k += 1
        form, value = None, None
        if k < len(code) and code[k] in CLOSE:
            arg = src[k + 1 : _group_end(code, k)]
            lit, gen = INCLUDE_LITERAL.fullmatch(arg), INCLUDE_OUT_DIR.fullmatch(arg)
            if lit:
                form, value = "literal", lit.group(1)
            elif gen:
                form, value = "out_dir", gen.group(1)
        include_args.append((line_of(m.start()), form, value))
    # `extern` other than before a function or `crate` naming a
    # sysroot crate (an ABI string is blank in `code`).
    externs = []
    for m in EXTERN.finditer(code):
        rest = EXTERN_OK.match(code, m.end())
        if not rest or (rest.group(1) is not None and rest.group(1) not in SYSROOT_CRATES):
            externs.append(line_of(m.start()))

    def has_path(pos: int) -> bool:
        """Whether the attributes directly before `pos` set a path."""
        while True:
            k = pos
            while k > 0 and code[k - 1].isspace():
                k -= 1
            if k not in attr_ends:
                return False
            if PATH_KEY.search(code, attr_ends[k], k):
                return True
            pos = attr_ends[k]

    # `mod` items: (line, enclosing inline modules, name or None for any
    # other form, `;` or `{`, whether a path attribute maps it). A path-mapped inline
    # module's children are marked with None in the chain.
    mods = []
    stack: list[tuple[int, str | None]] = []
    depth = 0
    events = sorted(
        [(k, ch) for k, ch in enumerate(code) if ch in "{}"]
        + [(m.start(), m) for m in MOD_ITEM.finditer(code)],
        key=lambda e: e[0],
    )
    skip_brace = set()
    for pos, ev in events:
        if isinstance(ev, str):
            if pos in skip_brace:
                continue
            if ev == "{":
                depth += 1
            else:
                depth -= 1
                if stack and stack[-1][0] == depth:
                    stack.pop()
            continue
        if inside(pos, expanded):
            continue  # macro_mods covers it
        name, end = ev.group(1), ev.group(2)
        mapped = has_path(pos)
        chain = [n for _, n in stack]
        mods.append((line_of(pos), chain, name, end, mapped))
        if end == "{":
            brace = ev.end() - 1
            skip_brace.add(brace)
            stack.append((depth, None if mapped else name))
            depth += 1
    # A `link` attribute: `link` named in any attribute, or `link(` with
    # one of its keys anywhere.
    links = [line_of(start) for start, end, _ in _attributes(code) if LINK_IDENT.search(code, start, end)]
    links += [line_of(m.start()) for m in LINK_ARGS.finditer(code)]
    # `path =` in any attribute, and in `path` and `cfg_attr` attributes:
    # (line, the plain string after it or None for any other form).
    paths, path_attrs = [], []
    for start, end, _ in _attributes(code):
        for key in PATH_KEY.finditer(code, start, end):
            value = PATH_VALUE.match(src, key.start())
            entry = (line_of(key.start()), value.group(1) if value else None)
            paths.append(entry)
            if _attr_name(code, start) in {"path", "cfg_attr"}:
                path_attrs.append(entry)
    return {
        "unsafe": keywords,
        "lowering": lowering,
        "crate_level": crate_level,
        "unexplained": unexplained,
        "includes": includes,
        "paths": paths,
        "path_attrs": path_attrs,
        "include_args": include_args,
        "shebang": shebang,
        "features": features,
        "forwarded": forwarded,
        "mods": mods,
        "macro_paths": macro_paths,
        "macro_mods": macro_mods,
        "externs": externs,
        "links": sorted(set(links)),
    }


# ---------------------------------------------------------------- manifests


def _level(value) -> str | None:
    if isinstance(value, dict):
        value = value.get("level")
    return value if isinstance(value, str) else None


def _inside(pattern: object) -> bool:
    """Whether a member or exclude pattern names paths in the repo only: a
    non-empty relative path or glob, with no `..` segment and no `\\`."""
    if not isinstance(pattern, str) or not pattern or "\\" in pattern or "\0" in pattern:
        return False
    path = PurePosixPath(pattern)
    return not path.is_absolute() and ".." not in path.parts


def _expand(root: Path, patterns: list[str]) -> tuple[set[str], list[str]]:
    found, findings = set(), []
    top = root.resolve()
    for pattern in patterns:
        for d in root.glob(pattern):
            if not d.resolve().is_relative_to(top):
                findings.append("Cargo.toml: a workspace member resolves outside the repo. " + POLICY)
                return found, findings
            if (d / "Cargo.toml").is_file():
                found.add(d.relative_to(root).as_posix())
    return found, findings


def members(root: Path) -> tuple[set[str], dict, list[str]]:
    """The workspace's members (relative paths), its lints table, and any
    findings about the root manifest. Member and exclude patterns are
    relative paths or globs inside the repo; nothing outside it is read."""
    try:
        manifest = tomllib.loads(_text(root / "Cargo.toml"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError):
        return set(), {}, ["Cargo.toml: not readable as UTF-8 TOML. " + POLICY]
    workspace = manifest.get("workspace", {})
    patterns = workspace.get("members", []) if isinstance(workspace, dict) else None
    exclude = workspace.get("exclude", []) if isinstance(workspace, dict) else None
    if not all(
        isinstance(v, list) and all(_inside(p) for p in v) for v in (patterns, exclude)
    ):
        return set(), {}, [
            "Cargo.toml: [workspace] members and exclude are lists of relative paths or "
            "globs inside the repo (no absolute path, no `..`, no `\\`). " + POLICY
        ]
    found, findings = _expand(root, patterns)
    excluded = set(exclude)
    found = {
        m for m in found if not any(m == e or fnmatch.fnmatch(m, e) for e in excluded)
    }
    if workspace.get("exclude", []) != [FUZZ]:
        findings.append(f'Cargo.toml: [workspace] exclude must be ["{FUZZ}"]. ' + POLICY)
    lints = workspace.get("lints", {})
    if _level(lints.get("rust", {}).get("unsafe_code")) != "forbid":
        findings.append(
            'Cargo.toml: [workspace.lints.rust] must set unsafe_code = "forbid". ' + POLICY
        )
    return found, lints, findings


def _toml(path: Path) -> dict | None:
    """A manifest's table, or None when it isn't UTF-8 TOML."""
    try:
        return tomllib.loads(_text(path))
    except ValueError:
        return None


def _has_build_script(root: Path, name: str, manifest: dict) -> bool:
    package = manifest.get("package", {})
    build = package.get("build", None) if isinstance(package, dict) else True
    return build is not False and (build is not None or (root / name / "build.rs").exists())


def _build_dependencies_ok(manifest: dict, inherited: object) -> bool:
    """Whether every build-dependency table, [target.*] ones included,
    names only BUILD_DEPENDENCIES, each by its own name, also where it
    takes its entry from `inherited` (the [workspace.dependencies] that
    `workspace = true` reads)."""
    if not isinstance(inherited, dict):
        return False
    tables = [manifest]
    target = manifest.get("target", {})
    if not isinstance(target, dict) or not all(isinstance(t, dict) for t in target.values()):
        return False
    tables += target.values()
    for table in tables:
        for key in ("build-dependencies", "build_dependencies"):
            deps = table.get(key, {})
            if not isinstance(deps, dict):
                return False
            for dep, spec in deps.items():
                specs = [spec]
                if isinstance(spec, dict) and spec.get("workspace") is not None:
                    specs.append(inherited.get(dep))
                for one in specs:
                    if not isinstance(one, (str, dict)):
                        return False
                    if isinstance(one, dict) and (
                        one.get("package", dep) != dep or set(one) - BUILD_DEPENDENCY_KEYS
                    ):
                        return False
                if dep not in BUILD_DEPENDENCIES:
                    return False
    return True


def _build_scripts_pinned(root: Path, crates: set[str]) -> list[str]:
    """Each crate BUILD_SCRIPTS lists builds its script from build.rs, and
    each file BUILD_SCRIPT_FILES lists holds the bytes it names."""
    findings = []
    for name in sorted(BUILD_SCRIPTS):
        manifest = _toml(root / name / "Cargo.toml") if name in crates else None
        if manifest is None:
            continue  # not a member, or the loop over every manifest reports it
        package = manifest.get("package", {})
        build = package.get("build", True) if isinstance(package, dict) else None
        if build is not True and build != "build.rs":
            findings.append(
                f"{name}/Cargo.toml: its build script is build.rs (no other `build` value). " + POLICY
            )
    for rel, digest in sorted(BUILD_SCRIPT_FILES.items()):
        path = root / rel
        got = hashlib.sha256(_bytes(path).replace(b"\r\n", b"\n")).hexdigest() if path.is_file() else None
        if got != digest:
            findings.append(
                f"{rel}: a build script's file holds the bytes BUILD_SCRIPT_FILES names; a change "
                "updates the list too. " + POLICY
            )
    return findings


def check_manifests(root: Path, crates: set[str], lints: dict, listed: dict) -> list[str]:
    findings = []
    for name in sorted(EXCEPTIONS - crates):
        findings.append(f"{name}: listed as an exception but not a workspace member.")
    expected = copy.deepcopy(lints)
    expected.setdefault("rust", {})["unsafe_code"] = "deny"
    for name in sorted(crates):
        manifest = _toml(root / name / "Cargo.toml")
        if manifest is None:
            continue  # the loop over every manifest below reports it
        got = manifest.get("lints")
        if name in EXCEPTIONS:
            if got != expected:
                findings.append(
                    f"{name}/Cargo.toml: its [lints] must equal the workspace's, with "
                    f'unsafe_code = "deny". ' + POLICY
                )
            targets = [manifest.get("lib", {})]
            for section in ("bin", "test", "bench", "example"):
                targets += manifest.get(section, [])
            if _has_build_script(root, name, manifest) or any("path" in t for t in targets):
                findings.append(
                    f"{name}/Cargo.toml: an exception crate builds only the files cargo finds "
                    "itself (no target `path`, no build script: a build.rs needs "
                    "`build = false`). " + POLICY
                )
        elif got != {"workspace": True}:
            findings.append(f"{name}/Cargo.toml: needs [lints] workspace = true and nothing else. " + POLICY)
    findings += _build_scripts_pinned(root, crates)
    for name in sorted(crates | {FUZZ}):
        path = root / name / "Cargo.toml"
        if path.is_file():
            manifest = _toml(path) or {}
            owner = manifest if name == FUZZ else _toml(root / "Cargo.toml") or {}
            workspace = owner.get("workspace", {})
            inherited = workspace.get("dependencies", {}) if isinstance(workspace, dict) else None
            lib = manifest.get("lib", {})
            kinds = [lib.get(k, []) for k in ("crate-type", "crate_type")] if isinstance(lib, dict) else [None]
            if (
                not all(isinstance(k, list) for k in kinds)
                or any("proc-macro" in k for k in kinds)
                or lib.get("proc-macro")
                or lib.get("proc_macro")
            ):
                findings.append(f"{name}/Cargo.toml: the workspace has no proc-macro crates. " + POLICY)
            if _has_build_script(root, name, manifest) and name not in BUILD_SCRIPTS:
                findings.append(
                    f"{name}/Cargo.toml: only the crates BUILD_SCRIPTS lists have a build script "
                    "(a build.rs needs `build = false`). " + POLICY
                )
            if not _build_dependencies_ok(manifest, inherited):
                findings.append(
                    f"{name}/Cargo.toml: a build script depends only on "
                    f"{', '.join(sorted(BUILD_DEPENDENCIES))}, by those names, from crates.io. " + POLICY
                )
            package = manifest.get("package", {})
            if not isinstance(package, dict) or "links" in package:
                findings.append(f"{name}/Cargo.toml: a package sets no `links` key. " + POLICY)
    fuzz = root / FUZZ / "Cargo.toml"
    if fuzz.is_file():
        manifest = _toml(fuzz) or {}
        level = _level(manifest.get("lints", {}).get("rust", {}).get("unsafe_code"))
        if level != "forbid":
            findings.append(f'{FUZZ}/Cargo.toml: [lints.rust] must set unsafe_code = "forbid". ' + POLICY)
    for rel in listed["configs"]:
        try:
            text = _text(root / rel)
            config = tomllib.loads(text)
        except ValueError:
            findings.append(f"{rel}: not readable as TOML. " + POLICY)
            continue
        if _config_lowers(config) or "unsafe_code" in text.replace("-", "_"):
            findings.append(
                f"{rel}: a Cargo config sets only [build] (jobs, target, rustflags), "
                "[target.*] rustflags, [term], "
                "[cargo-new] and [future-incompat-report], and can't name unsafe_code, lower "
                "or cap lints, name a crate or search path, pass a rustc argument file or name "
                "RUSTC_BOOTSTRAP; its flags are -C options CODEGEN_OPTIONS lists, --cfg, "
                "--check-cfg, -D, -F, -g and -O. "
                + POLICY
            )
    for rel in listed["manifests"]:
        try:
            manifest = tomllib.loads(_text(root / rel))
        except ValueError:  # not UTF-8, or not TOML
            findings.append(f"{rel}: not readable as TOML. " + POLICY)
            continue
        for name, profile in manifest.get("profile", {}).items():
            if isinstance(profile, dict) and _has_rustflags(profile):
                findings.append(f"{rel}: profile {name} can't set rustflags or incremental. " + POLICY)
        folder = rel.rpartition("/")[0]
        if "package" in manifest and folder not in crates | {FUZZ}:
            findings.append(
                f"{rel}: every package is a workspace member (or {FUZZ}/), so it takes the "
                "workspace's lints. " + POLICY
            )
        if "project" in manifest:
            findings.append(f"{rel}: a manifest names its package in [package], not [project]. " + POLICY)
        if "cargo-features" in manifest:
            findings.append(f"{rel}: a manifest sets no cargo-features. " + POLICY)
        if {"patch", "replace"} & set(manifest):
            findings.append(f"{rel}: a manifest can't patch or replace dependencies. " + POLICY)
        if folder == FUZZ and manifest.get("workspace", {}) != {}:
            findings.append(f"{rel}: {FUZZ}/'s [workspace] table stays empty. " + POLICY)
    for rel in listed["locks"]:
        try:
            lock = tomllib.loads(_text(root / rel))
        except ValueError:
            findings.append(f"{rel}: not readable as TOML. " + POLICY)
            continue
        for pkg in lock.get("package", []):
            source = pkg.get("source")
            if pkg.get("name") in BUILD_DEPENDENCIES and source not in LOCK_SOURCES:
                findings.append(
                    f"{rel}: {pkg.get('name')} comes from {source or 'the workspace'}; a build "
                    "script's dependencies come from crates.io. " + POLICY
                )
            elif source is not None and source not in LOCK_SOURCES:
                findings.append(
                    f"{rel}: {pkg.get('name')} comes from {source}; dependencies come from "
                    "crates.io or the workspace. " + POLICY
                )
    for rel in listed["all"]:
        if "target" in rel.lower().split("/")[:-1]:
            findings.append(f"{rel}: the repo holds nothing under a folder named target. " + POLICY)
        if COMPILED.search(rel) or _head(root / rel).startswith(COMPILED_MAGIC):
            findings.append(f"{rel}: the repo holds no compiled code (crates, objects, libraries). " + POLICY)
        name = rel.rpartition("/")[2]
        if TOOL_NAMED.fullmatch(name):
            findings.append(f"{rel}: no file in the repo is named after a toolchain tool. " + POLICY)
        if name.lower() in {"cargo.toml", "cargo.lock"} and name not in {"Cargo.toml", "Cargo.lock"}:
            findings.append(f"{rel}: Cargo's files are named Cargo.toml and Cargo.lock. " + POLICY)
    return findings


# Compiled code, in any letter case: Rust crates, objects, static and
# shared libraries, executables, debug databases, LLVM bitcode and IR.
COMPILED = re.compile(r"\.(rlib|rmeta|a|o|obj|lib|so|dll|dylib|exe|pdb|bc|ll)$|\.so(\.\d+)+$", re.I)
# And by its first bytes: ELF, PE, Mach-O (either order, and universal)
# and `ar` archives.
COMPILED_MAGIC = (
    b"\x7fELF", b"MZ", b"!<arch>", b"\xfe\xed\xfa\xce", b"\xfe\xed\xfa\xcf",
    b"\xce\xfa\xed\xfe", b"\xcf\xfa\xed\xfe", b"\xca\xfe\xba\xbe", b"\xbe\xba\xfe\xca",
)
# A file named as a toolchain tool, in any letter case, bare or as a
# Windows or PowerShell script or executable.
TOOL_NAMED = re.compile(
    r"(?:cc|c\+\+|gcc|g\+\+|clang|clang\+\+|cl|ld|lld|ld\.lld|ld\.bfd|ld\.gold|lld-link|link|mold"
    r"|rust-lld|rustc|rustdoc|cargo|rustup|git|ar|as|collect2|sh|bash)(?:\.(?:exe|cmd|bat|ps1|com))?",
    re.I,
)


def _head(path: Path) -> bytes:
    """The first bytes of a file, or none when it can't be read."""
    try:
        with path.open("rb") as f:
            return f.read(8)
    except OSError:
        return b""


LOCK_SOURCES = {
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
}


# rustc flags that lower or cap lints, split from their value or run
# together with it; underscores read as hyphens.
LINT_FLAGS = ("-a", "-w", "--allow", "--warn", "--force-warn", "--cap-lints")
# rustc flags that name a crate or the sysroot; `-L` and `-l` (a search
# path, a library: lower-cased, the two read the same) are caught as a
# prefix.
CRATE_FLAGS = ("--extern", "--sysroot")


def _strings(value) -> list[str]:
    """Every key and string in a parsed TOML value."""
    if isinstance(value, str):
        return [value]
    if isinstance(value, dict):
        return [s for k, v in value.items() for s in [k, *_strings(v)]]
    if isinstance(value, list):
        return [s for v in value for s in _strings(v)]
    return []


# What a Cargo config may set: these tables, these keys under [build], and
# only rustflags under each [target.<triple or cfg>].
CONFIG_TABLES = {"build", "target", "term", "cargo-new", "future-incompat-report"}
BUILD_KEYS = {"jobs", "target", "rustflags"}


# The -C options a config's flags may set, and the other flags they may
# pass: `-C name` or `-Cname`, with `_` read as `-`.
CODEGEN_OPTIONS = {
    "opt-level", "debuginfo", "target-cpu", "target-feature", "codegen-units",
    "overflow-checks", "debug-assertions", "force-frame-pointers",
    "force-unwind-tables", "strip", "split-debuginfo", "symbol-mangling-version",
    "panic", "relocation-model", "code-model", "embed-bitcode", "lto",
}
VALUE_FLAGS = {"--cfg", "--check-cfg", "-D", "--deny", "-F", "--forbid"}
BARE_FLAGS = {"-g", "-O"}


def _flags_ok(value) -> bool:
    """Whether a config's rustflags (a string of printable ASCII split on
    spaces, or a list of single arguments of printable ASCII other than
    space) pass only CODEGEN_OPTIONS
    and VALUE_FLAGS with a value, or BARE_FLAGS."""
    if isinstance(value, str) and all(" " <= c <= "~" for c in value):
        args = value.split(" ")
        args = [a for a in args if a]
    elif isinstance(value, list) and all(
        isinstance(a, str) and all("!" <= c <= "~" for c in a) for a in value
    ):
        args = list(value)
    else:
        return False
    i = 0
    while i < len(args):
        arg = args[i]
        if arg in ("-C", "--codegen"):
            if i + 1 == len(args):
                return False
            option, i = args[i + 1], i + 2
        elif arg.startswith("--codegen="):
            option, i = arg.removeprefix("--codegen="), i + 1
        elif arg.startswith("-C"):
            option, i = arg[2:], i + 1
        elif arg in VALUE_FLAGS:
            if i + 1 == len(args):
                return False
            i += 2
            continue
        elif arg in BARE_FLAGS or any(
            arg.startswith(f + "=") or (len(f) == 2 and arg.startswith(f) and len(arg) > 2)
            for f in VALUE_FLAGS
        ):
            i += 1
            continue
        else:
            return False  # another flag, or a value with no flag before it
        if option.partition("=")[0].replace("_", "-") not in CODEGEN_OPTIONS:
            return False
    return True


def _config_lowers(config: dict) -> bool:
    build = config.get("build", {})
    if not isinstance(build, dict) or set(build) - BUILD_KEYS or set(config) - CONFIG_TABLES:
        return True
    target = config.get("target", {})
    if not isinstance(target, dict) or any(
        not isinstance(t, dict) or set(t) - {"rustflags"} for t in target.values()
    ):
        return True
    flags = [build["rustflags"]] if "rustflags" in build else []
    flags += [t["rustflags"] for t in target.values() if "rustflags" in t]
    if not all(_flags_ok(f) for f in flags):
        return True
    for text in _strings(config):
        norm = text.lower().replace("_", "-")
        if any(word in norm for word in ("unsafe-code", "cap-lints", "crate-attr", "rustc-bootstrap")):
            return True
        for token in re.split(r"[\s\"'\[\]]+", norm):
            if token.startswith("@"):
                return True  # a rustc argument file
            if any(token == f or (token.startswith(f) and not f.startswith("--")) for f in LINT_FLAGS):
                return True
            if any(token.startswith(f + "=") for f in LINT_FLAGS):
                return True
            if token.startswith("-l") or any(token == f or token.startswith(f + "=") for f in CRATE_FLAGS):
                return True
    return False


def _has_rustflags(table: dict) -> bool:
    """Whether a profile table, at any depth, sets rustflags or
    incremental."""
    return bool({"rustflags", "incremental"} & set(table)) or any(
        isinstance(v, dict) and _has_rustflags(v) for v in table.values()
    )


# ---------------------------------------------------------------- files


def listing(root: Path) -> dict[str, list[str]]:
    """The files git tracks or would track under `root` (.gitignore
    applies, so build output is left out): all of them, the `.rs` files,
    the Cargo configs, the toolchain files and the manifests, as sorted
    relative paths, and the `.rs` files git ignores in the exception
    crates."""
    out = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    files = sorted(
        f for f in set(out.split("\0")) if f and ((root / f).exists() or (root / f).is_symlink())
    )
    ignored = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--others", "--ignored", "--exclude-standard",
         "--", *sorted(EXCEPTIONS)],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return {
        "ignored_rust": sorted(f for f in ignored.split("\0") if f.endswith(".rs")),
        "all": files,
        "rust": [f for f in files if f.endswith(".rs")],
        "configs": [f for f in files if re.search(r"(^|/)\.cargo/config(\.toml)?$", f, re.I)],
        "toolchains": [f for f in files if re.search(r"(^|/)rust-toolchain(\.toml)?$", f, re.I)],
        "manifests": [f for f in files if f == "Cargo.toml" or f.endswith("/Cargo.toml")],
        "locks": [f for f in files if f == "Cargo.lock" or f.endswith("/Cargo.lock")],
    }


MOD_RS_DIRS = {"src/bin", "tests", "benches", "examples"}


def _mod_resolves(root, crate, rel, chain, name, end, checked) -> bool:
    """Whether a `mod` item in `rel` is `mod name {` (no file), or `mod
    name;` loading a checked file, with no file it could load instead that
    the check didn't see. Any other form, or a child of a path-mapped
    inline module, doesn't resolve."""
    if name is None or None in chain:
        return False
    if end == "{":
        return True
    path = root / rel
    inner = Path(rel).relative_to(crate).as_posix()
    if path.name in {"lib.rs", "main.rs", "mod.rs"} or inner == "build.rs" or (
        Path(inner).parent.as_posix() in MOD_RS_DIRS
    ):
        base = path.parent
    else:
        base = path.parent / path.stem
    for part in chain:
        base = base / part
    candidates = [(base / f"{name}.rs").resolve(), (base / name / "mod.rs").resolve()]
    if any(c.exists() and c not in checked for c in candidates):
        return False
    return any(c in checked for c in candidates)


def _checked(root: Path, listed: dict) -> set[Path]:
    """The `.rs` files the check scans, resolved."""
    return {
        (root / r).resolve()
        for r in listed["rust"]
        if r not in NOT_BUILT and not (root / r).is_symlink()
    }


def _crate_of(root: Path, rel: str, cache: dict[Path, bool]) -> str | None:
    """The nearest folder above `rel` with a Cargo.toml that has a package."""
    d = (root / rel).parent
    while True:
        if d not in cache:
            manifest = d / "Cargo.toml"
            try:
                cache[d] = manifest.is_file() and "package" in tomllib.loads(_text(manifest))
            except ValueError:
                cache[d] = False
        if cache[d]:
            return d.relative_to(root).as_posix() if d != root else "."
        if d == root:
            return None
        d = d.parent


def metadata(root: Path, manifest: str) -> tuple[dict | None, str | None]:
    """`cargo metadata --no-deps` for one manifest (no build, no network),
    or the reason it failed."""
    try:
        out = subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline",
             "--manifest-path", str(root / manifest)],
            capture_output=True,
            text=True,
            cwd=root,
        )
    except OSError as e:
        return None, str(e)
    if out.returncode != 0:
        lines = out.stderr.strip().splitlines()
        return None, lines[-1].strip() if lines else f"exit {out.returncode}"
    return json.loads(out.stdout), None


def check_packages(root: Path, listed: dict, checked: set[Path]) -> tuple[set[str], list[str]]:
    """What cargo itself builds, for the root workspace and fuzz/: its
    members (path dependencies under the root included), no proc-macro
    target, and every target's source a checked `.rs` file."""
    crates, findings = set(), []
    for manifest, label in (("Cargo.toml", "the workspace"), (f"{FUZZ}/Cargo.toml", FUZZ)):
        if not (root / manifest).is_file():
            continue
        meta, why = metadata(root, manifest)
        if meta is None:
            findings.append(f"{manifest}: cargo metadata failed for {label} ({why}). " + POLICY)
            continue
        ids = set(meta["workspace_members"])
        for pkg in meta["packages"]:
            if pkg["id"] not in ids:
                continue
            folder = Path(pkg["manifest_path"]).resolve().parent
            try:
                rel = folder.relative_to(root.resolve()).as_posix()
            except ValueError:
                findings.append(f"{pkg['manifest_path']}: a package outside the repo. " + POLICY)
                continue
            if manifest == "Cargo.toml":
                crates.add(rel)
            editions = [pkg.get("edition")] + [t.get("edition") for t in pkg["targets"]]
            if any(not str(e).isdigit() or int(e) < 2021 for e in editions):
                findings.append(
                    f"{rel}/Cargo.toml: every package and target uses edition 2021 or later. " + POLICY
                )
            for target in pkg["targets"]:
                kinds = set(target.get("kind", [])) | set(target.get("crate_types", []))
                if "proc-macro" in kinds:
                    findings.append(f"{rel}/Cargo.toml: the workspace has no proc-macro crates. " + POLICY)
                if Path(target["src_path"]).resolve() not in checked:
                    findings.append(
                        f"{rel}/Cargo.toml: target {target['name']} builds "
                        f"{target['src_path']}, which isn't a checked .rs file. " + POLICY
                    )
    return crates, findings


TOOLCHAIN_KEYS = {"channel", "components", "targets", "profile"}
RELEASE = re.compile(r"(\d+)\.(\d+)(\.\d+)?")
# The first release that reads a manifest's [lints] table.
FIRST_LINTS = (1, 74)


def _channel_ok(channel: str) -> bool:
    """`stable`, or a release number from FIRST_LINTS on."""
    m = RELEASE.fullmatch(channel)
    return channel == "stable" or (m is not None and (int(m[1]), int(m[2])) >= FIRST_LINTS)


def check_toolchains(root: Path, listed: dict) -> list[str]:
    """A toolchain file names a channel, components, targets and a
    profile, and nothing else (no compiler path)."""
    findings = []
    for rel in listed["toolchains"]:
        try:
            text = _text(root / rel)
        except UnicodeDecodeError:
            findings.append(f"{rel}: not UTF-8. " + POLICY)
            continue
        if rel.lower().endswith(".toml") or text.lstrip().startswith("["):
            try:
                table = tomllib.loads(text)
            except tomllib.TOMLDecodeError:
                findings.append(f"{rel}: not readable as TOML. " + POLICY)
                continue
            toolchain = table.get("toolchain", {})
            if (
                set(table) - {"toolchain"}
                or not isinstance(toolchain, dict)
                or set(toolchain) - TOOLCHAIN_KEYS
                or not _channel_ok(str(toolchain.get("channel", "stable")))
            ):
                findings.append(
                    f"{rel}: a toolchain file sets only channel (stable, or release "
                    f"{FIRST_LINTS[0]}.{FIRST_LINTS[1]} or later), components, targets and "
                    "profile. " + POLICY
                )
        elif not _channel_ok(text.strip()):
            findings.append(
                f"{rel}: a toolchain file names only a channel (stable, or release "
                f"{FIRST_LINTS[0]}.{FIRST_LINTS[1]} or later). " + POLICY
            )
    return findings


# Byte order marks of the UTF-16 and UTF-32 encodings, longest first.
WIDE_BOMS = (
    (b"\x00\x00\xfe\xff", "utf-32-be"), (b"\xff\xfe\x00\x00", "utf-32-le"),
    (b"\xfe\xff", "utf-16-be"), (b"\xff\xfe", "utf-16-le"),
)


def _wide(data: bytes) -> str | None:
    """The encoding a UTF-16 or UTF-32 byte order mark at the start of
    `data` names, or None."""
    return next((enc for bom, enc in WIDE_BOMS if data.startswith(bom)), None)


def _narrow(data: bytes) -> bytes:
    """`data` as UTF-8 when it starts with a UTF-16 or UTF-32 byte order
    mark (what can't be decoded is replaced), else unchanged."""
    enc = _wide(data)
    return data.decode(enc, errors="replace").encode("utf-8") if enc else data


def _shell(low: str, data: bytes) -> bool:
    """Whether a shell runs the file: SHELL_EXT, a Dockerfile, or a `#!`
    line naming a shell."""
    first = data.split(b"\n", 1)[0]
    return (
        low.endswith(SHELL_EXT) or low.rsplit("/", 1)[-1].startswith("dockerfile")
        or (first.startswith(b"#!") and re.search(rb"sh\b", first) is not None)
    )


def _yaml_join(data: bytes) -> bytes:
    """A YAML file with each scalar's continuation lines read as one: a
    plain or quoted value's, or a block folded with `>`, whose lines are
    more indented than the key or the `-` they follow. A literal block's
    (`|`) lines stay apart."""
    lines = data.split(b"\n")
    joined = bytearray(data)
    starts, offset = [], 0
    for line in lines:
        starts.append(offset)
        offset += len(line) + 1
    i = 0
    while i < len(lines):
        head = YAML_HEAD.match(lines[i])
        i += 1
        if not head:
            continue
        base = len(head.group(1)) + (len(head.group(2)) if head.group(3) else max(len(head.group(2)) - 2, 0))
        value = head.group(4).strip()
        literal = value.startswith(b"|")
        if not value or (value.startswith(b"#") and not literal):
            continue
        last = None if value.startswith((b">", b"|")) else i - 1
        while i < len(lines):
            line = lines[i]
            if line.strip() and len(line) - len(line.lstrip(b" \t")) <= base:
                break
            if not literal and line.strip() and last is not None:
                joined[starts[last] + len(lines[last])] = 0x20
            last = i if line.strip() else None
            i += 1
    return bytes(joined)


# A YAML line: its indent, its `- ` marks, a key if it has one, and the
# value after it.
YAML_HEAD = re.compile(rb"^([ \t]*)((?:-[ \t]+)*)((?:\"[^\"\n]*\"|'[^'\n]*'|[^\s#\"'][^:#\n]*?)[ \t]*:(?:[ \t]+|$))?(.*?)\r?$")


def _blank_allowed(m: re.Match) -> bytes:
    """An ALLOWED_SETTING match as spaces, but a toolchain setting whose
    channel `_channel_ok` refuses, kept."""
    channel = m.group("channel")
    if channel is not None and not _channel_ok(channel.decode("latin-1")):
        return m.group(0)
    return b" " * len(m.group(0))


def _env_line(rel: str, data: bytes) -> int | None:
    """The first line of `data` that sets a variable ENV_NAMES lists or
    passes cargo a config, a target folder or rustc flags (the forms
    above), or None. A UTF-16 or UTF-32 file is read as UTF-8 first."""
    data = _narrow(data)
    data = ALLOWED_SETTING.sub(_blank_allowed, data)
    low = rel.lower()
    yaml = low.endswith((".yml", ".yaml"))
    hits = [m.start() for m in ENV_CALL.finditer(data)]
    if not rel.endswith(".rs"):
        if b"\0" not in data or not low.endswith(BINARY_EXT):
            hits += [m.start() for m in ENV_SET.finditer(data)]
            hits += [m.start() for m in ENV_MSVC.finditer(data)]
            hits += [m.start() for m in ENV_HEREDOC.finditer(data)]
            if not low.endswith(JS_EXT):
                hits += [m.start() for m in ENV_EXPORT.finditer(data)]
        if _shell(low, data):
            hits += [m.start() for m in ENV_PREFIX.finditer(data)]
        if low.endswith((".py", ".pyw")):
            hits += [
                m.start() for m in ENV_PY_KEY.finditer(data)
                if m.group(0)[1:].split(m.group(0)[:1])[0] not in (b"rustc", b"rustdoc")
            ]
        if yaml:
            hits += [m.start() for m in ENV_KEY.finditer(data)]
            hits += [m.start() for m in ENV_MSVC_KEY.finditer(data)]
        joined = _yaml_join(data) if yaml else data
        # Lines joined where a shell continues them (`\` or PowerShell's `).
        joined = re.sub(rb"[\\`][ \t]*\r?\n", lambda m: b" " * len(m.group(0)), joined)
        runs = rel.startswith(".github/") or low.endswith(SCRIPT_EXT) or _shell(low, data)
        offset = 0
        for line in joined.split(b"\n"):
            if GITHUB_FILE.search(line) and (ENV_WORD.search(line) or ENV_MSVC_WORD.search(line)):
                hits.append(offset)
            # Quotes and escapes out, as a shell reads the words.
            words = re.sub(rb"\$'|[\"'\\]", b"", line)
            for cargo in CMD_CARGO.finditer(words):
                args = cargo.group(0)
                passed = CMD_CARGO_PASS.search(args)
                own = re.split(rb"\s--(?:\s|$)", args)[0]
                fuzz = (rel, args.rstrip()) in CMD_CARGO_FUZZ
                if CMD_CARGO_CONFIG.search(own) or (runs and not fuzz and CMD_CARGO_CHANNEL.search(own)) or (
                    passed and passed.group(1) is not None and not _flags_ok(passed.group(1).decode("latin-1").strip())
                ):
                    hits.append(offset)
            offset += len(line) + 1
    return data.count(b"\n", 0, min(hits)) + 1 if hits else None


# Forms that set PATH, and the value each sets (`_path_line`): in a file
# a shell runs or a YAML file, `PATH=` with or without `export` and the
# like, and a Dockerfile's `ENV PATH`; in any file, PowerShell's and
# cmd's forms in any letter case, and a subscript, a key or a field
# naming PATH.
PATH_SHELL = re.compile(
    rb"(?:(?<![A-Za-z0-9_$.\[\"'{:-])PATH\+?=(?![=>])|(?<![A-Za-z0-9_])(?:ENV|ARG)[ \t]+PATH[ \t]+)(.*)"
)
PATH_ANY = re.compile(
    rb"(?:(?<![A-Za-z0-9_])(?:\$env:[\\/]?|\$\{env:)PATH\}?[ \t]*\+?=(?![=>])"
    rb"|(?<![A-Za-z0-9_])(?:Set-Item|New-Item|Set-Content|Add-Content|si|ni)\s[^\n]*env:[\\/]?PATH"
    rb"(?![A-Za-z0-9_])(?:[^\n]*?-Value)?[ \t]+"
    rb"|(?<![A-Za-z0-9_])(?:setx[ \t]+PATH[ \t]+|set[ \t]+(?:/[aApP][ \t]+)?PATH[ \t]*\+?=))(.*)",
    re.I,
)
PATH_FIELD = re.compile(
    rb"(?:\[[ \t]*[\"']PATH[\"'][ \t]*\][ \t]*\+?=(?![=>])|[\"']PATH[\"'][ \t]*:[ \t]*"
    rb"|(?<![A-Za-z0-9_])env\.PATH[ \t]*\+?=(?![=>]))[ \t]*(.*)"
)
PATH_YAML = re.compile(rb"^[ \t-]*[\"']?(?:PATH|Path)[\"']?[ \t]*:[ \t]+(.*)", re.M)
# A line that writes to GITHUB_PATH.
PATH_WRITE = re.compile(rb"GITHUB_PATH", re.I)
PATH_WRITER = re.compile(rb">|(?<![A-Za-z0-9_-])(?:Out-File|Add-Content|Set-Content|ac|tee)(?![A-Za-z0-9_-])", re.I)
# A value that names the workspace or the working folder.
PATH_HERE = re.compile(
    rb"GITHUB_WORKSPACE|github\.workspace|\$\{?PWD\b|env:PWD\b|\$\(\s*pwd\s*\)|`\s*pwd\s*`|%CD%"
    rb"|Get-Location|\$PSScriptRoot|getcwd|process\.cwd|Path\.cwd|realpath|readlink|abspath"
    rb"|Resolve-Path|dirname|BASH_SOURCE|\$\{?0(?![0-9])|&&\s*pwd\b",
    re.I,
)
# A PATH value: quoted, or a shell word.
PATH_WORD = re.compile(
    rb"[fFrRbBuU]?\"((?:[^\"\\\n]|\\.)*)\"|[fFrRbBuU]?'([^'\n]*)'"
    rb"|((?:\$\{\{[^}\n]*\}\}|\$\([^)\n]*\)|`[^`\n]*`|[^\s;&|)'\"])+)"
)
# A path component that isn't relative: a root, a variable or a drive.
PATH_ROOTED = re.compile(rb"[/$~%\\{]|[A-Za-z][:|]")


def _path_bad(value: bytes) -> bool:
    """Whether a PATH value names the workspace or the working folder,
    has an empty component, or has a relative one."""
    if PATH_HERE.search(value):
        return True
    sep = b";" if b";" in value else b":"
    if sep == b":":
        # Drive letters and `${{ }}` aren't separators.
        value = re.sub(rb"(?<![A-Za-z0-9_])([A-Za-z]):(?=[\\/])", rb"\1|", value)
        value = re.sub(rb"\$\{\{[^}]*\}\}", lambda m: m.group(0).replace(b":", b"|"), value)
    parts = value.split(sep)
    if len(parts) > 1 and any(not p.strip() for p in parts):
        return True
    return any(p.strip() and not PATH_ROOTED.match(p.strip()) for p in parts)


def _path_line(rel: str, data: bytes) -> int | None:
    """The first line of `data` that sets PATH, or writes to GITHUB_PATH,
    to a value naming the workspace or the working folder, or with an
    empty or relative component, or None. A value counts when it's quoted
    or, in a file a shell runs, a shell word; on a GITHUB_PATH line, every
    quoted string and each word `echo` or `printf` writes."""
    data = _narrow(data)
    low = rel.lower()
    shell = _shell(low, data)
    words = shell or low.endswith((".yml", ".yaml", ".cmd", ".bat"))
    forms = [PATH_ANY, PATH_FIELD] + ([PATH_SHELL] if shell or low.endswith((".yml", ".yaml")) else [])
    forms += [PATH_YAML] if low.endswith((".yml", ".yaml")) else []
    offset = 0
    for line in data.split(b"\n"):
        bad = False
        for m in (m for form in forms for m in form.finditer(line)):
            rest = m.group(1).lstrip(b" \t")
            v = PATH_WORD.match(rest)
            if v and (v.group(3) is None or words) and not (
                v.group(3) is not None and re.match(rb"[\[(]", rest)
            ):
                value = next(g for g in v.groups() if g is not None)
                if v.group(3) is not None and low.endswith((".cmd", ".bat")):
                    value = rest.split(b"&")[0].strip()  # cmd splits only at &
                bad = bad or _path_bad(value)
        if PATH_WRITE.search(line) and PATH_WRITER.search(line):
            if PATH_HERE.search(line):
                bad = True
            for q in re.finditer(rb"\"((?:[^\"\\\n]|\\.)*)\"|'([^'\n]*)'", line):
                text = next(g for g in q.groups() if g is not None)
                if text.strip() and not PATH_WRITE.search(text) and not PATH_ROOTED.match(text.strip()):
                    bad = True
            echo = re.search(rb"(?<![A-Za-z0-9_-])(?:echo|printf)((?:[ \t]+[^\s>|;&]+)*)", line)
            if echo:
                for w in (w for w in echo.group(1).split() if not w.startswith(b"-")):
                    w = w.strip(b"\"'")
                    if not PATH_ROOTED.match(w or b"."):
                        bad = True
        if bad:
            return data.count(b"\n", 0, offset) + 1
        offset += len(line) + 1
    return None


def check(root: Path, static_only: bool = False) -> list[str]:
    """The checks above. With `static_only`, cargo never runs: members come
    from the root manifest alone."""
    _READ.clear()
    _LAST.clear()
    listed = listing(root)
    _LAST.update(root=root, listed=list(listed["all"]))
    # Nothing is read through a symlink: with one, the check stops here.
    links = [rel for rel in listed["all"] if (root / rel).is_symlink()]
    folders = [rel for rel in listed["all"] if not (root / rel).is_symlink() and (root / rel).is_dir()]
    if links or folders:
        return [
            f"{rel}: the repo holds no symlinks; Cargo and rustc read what one points at. "
            + POLICY
            for rel in links
        ] + [
            f"{rel}: the repo holds no submodules; the check can't read what one holds. " + POLICY
            for rel in folders
        ]
    checked = _checked(root, listed)
    globbed, lints, findings = members(root)
    # Cargo runs only once the manifests, configs and toolchain files pass.
    findings += check_manifests(root, globbed, lints, listed) + check_toolchains(root, listed)
    crates = set(globbed)
    if findings and not static_only:
        findings.append("cargo metadata wasn't run; fix the findings above first.")
    elif not static_only:
        cargo_crates, more = check_packages(root, listed, checked)
        crates |= cargo_crates
        findings += more + check_manifests(root, crates, lints, listed)
    for rel, why in sorted(NOT_BUILT.items()):
        if not why.strip():
            findings.append(f"{rel}: NOT_BUILT needs a reason.")
        if not (root / rel).is_file():
            findings.append(f"{rel}: listed in NOT_BUILT but missing.")
    for rel in sorted(REVIEWED):
        if not (root / rel).is_file():
            findings.append(f"{rel}: has reviewed unsafe sites but is missing. " + POLICY)
    built = crates | {FUZZ}
    for rel in listed["ignored_rust"]:
        if any(rel.startswith(e + "/") for e in EXCEPTIONS):
            findings.append(f"{rel}: a .rs file git ignores, in an exception crate. " + POLICY)
    cache: dict[Path, bool] = {}
    for rel in listed["all"]:
        data = _bytes(root / rel)
        in_script_crate = any(rel.startswith(c + "/") for c in BUILD_SCRIPTS)
        hit = LINK_DIRECTIVE.search(data) if rel.endswith(".rs") or in_script_crate else None
        if hit:
            findings.append(
                f"{rel}:{data.count(b'\n', 0, hit.start()) + 1}: a build script prints only "
                f"{', '.join(sorted(BUILD_DIRECTIVES))}, and this file names another kind of "
                "`cargo:` line. " + POLICY
            )
        low = rel.lower()
        if _wide(data) and (rel.startswith(".github/") or low.endswith(SCRIPT_EXT)):
            findings.append(f"{rel}: scripts, and the files under .github/, are UTF-8. " + POLICY)
        docs_data = rel.startswith("docs/") and low.endswith(tuple(DOCS_DATA))
        no = None if docs_data else _env_line(rel, data)
        if no is not None:
            findings.append(
                f"{rel}:{no}: no file sets rustc's or rustdoc's flags, compiler, wrapper or linker, "
                "a C toolchain, or a cargo or rustup setting, through the environment (ENV_NAMES), "
                "or passes cargo a config, a target folder or rustc flags beyond what a config's "
                "rustflags may. " + POLICY
            )
        no = None if docs_data or rel.endswith(".rs") else _path_line(rel, data)
        if no is not None:
            findings.append(
                f"{rel}:{no}: no file puts the workspace, the working folder or a relative folder "
                "on PATH, or writes one to GITHUB_PATH. " + POLICY
            )
    for rel in listed["rust"]:
        if (root / rel).is_symlink():
            continue
        crate = _crate_of(root, rel, cache)
        if crate not in built:
            if rel not in NOT_BUILT:
                findings.append(
                    f"{rel}: in no workspace member and not in {FUZZ}/, so its lints aren't "
                    "checked; make its crate a member or list it in NOT_BUILT with why."
                )
            continue
        try:
            sites = scan(_source(root / rel))
        except UnicodeDecodeError:
            findings.append(f"{rel}: not UTF-8, so rustc can't read it. " + POLICY)
            continue
        if sites["shebang"]:
            findings.append(
                f"{rel}:1: a Rust file can't start with `#!` unless an attribute (`#![`) "
                "follows, or with `---`. " + POLICY
            )
        for no in sites["features"]:
            findings.append(f"{rel}:{no}: the workspace builds on stable Rust, with no #![feature]. " + POLICY)
        for no in sites["externs"]:
            findings.append(
                f"{rel}:{no}: `extern` comes only before a function or `crate` naming "
                f"a sysroot crate ({', '.join(sorted(SYSROOT_CRATES))}), with no `extern` block. " + POLICY
            )
        for no in sites["links"]:
            findings.append(f"{rel}:{no}: no `link` attribute adds a native library. " + POLICY)
        for no in sites["crate_level"]:
            findings.append(f"{rel}:{no}: a crate-level attribute lowers unsafe_code. " + POLICY)
        want = REVIEWED.get(rel, 0)
        for key, what in (("unsafe", "`unsafe` keywords"), ("lowering", "attributes lowering unsafe_code")):
            got = len(sites[key])
            if got != want:
                where = ", ".join(str(no) for no in sites[key]) or "none"
                findings.append(
                    f"{rel}: {got} {what} (lines {where}), {want} reviewed. " + POLICY
                )
        for no in sites["unexplained"]:
            findings.append(f"{rel}:{no}: `unsafe` with no // SAFETY: comment directly above. " + POLICY)
        for no in sites["forwarded"]:
            findings.append(
                f"{rel}:{no}: `include` (the macro, or an identifier with that name) is named "
                "only as a direct call (include!), never in a macro body or a macro call's "
                "arguments. " + POLICY
            )
        for no in sites["macro_paths"]:
            findings.append(
                f"{rel}:{no}: a #[path] attribute can't sit in a macro body or a macro call's "
                "arguments. " + POLICY
            )
        for no in sites["macro_mods"]:
            findings.append(
                f"{rel}:{no}: a `mod` in a macro body or a macro call's arguments must be "
                "inline (`mod name {` or `mod $name {`). " + POLICY
            )
        here = (root / rel).parent
        for no, form, value in sites["include_args"]:
            if form == "literal" and (here / value).resolve() in checked:
                continue
            if form == "out_dir" and rel in GENERATED_INCLUDES:
                continue
            findings.append(
                f"{rel}:{no}: include! takes a plain string naming a checked .rs file (or, in "
                "a file GENERATED_INCLUDES lists, a .rs file in OUT_DIR). " + POLICY
            )
        if crate not in EXCEPTIONS:
            for no, target in sites["path_attrs"]:
                if target is None or (here / target).resolve() not in checked:
                    findings.append(
                        f"{rel}:{no}: a #[path] must be a plain string naming a checked .rs "
                        "file. " + POLICY
                    )
        if crate in EXCEPTIONS:
            for no in sites["includes"]:
                findings.append(
                    f"{rel}:{no}: an exception crate can't name include (the macro, or an "
                    "identifier with that name; rename it). " + POLICY
                )
            folder = (root / crate).resolve()
            for no, chain, name, end, mapped in sites["mods"]:
                if mapped:
                    continue  # its #[path] is checked below
                if not _mod_resolves(root, crate, rel, chain, name, end, checked):
                    findings.append(
                        f"{rel}:{no}: an exception crate's `mod` must be `mod name;` or "
                        "`mod name {` and resolve to a checked .rs file. " + POLICY
                    )
            for no, target in sites["paths"]:
                resolved = ((root / rel).parent / target).resolve() if target is not None else None
                if resolved is None or folder not in resolved.parents or resolved not in checked:
                    findings.append(
                        f"{rel}:{no}: an exception crate's #[path] must be a plain string naming "
                        "a checked .rs file in its own folder. " + POLICY
                    )
    return findings


def _dep_files(text: str) -> tuple[list[str], list[str]]:
    """The outputs and the sources a rustc dep-info file lists."""
    outputs, sources = [], []
    for line in text.splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        left, sep, right = line.partition(": ")
        if not sep and line.endswith(":"):
            left, right = line[:-1], ""
        paths = [p.replace("\\ ", " ") for p in re.split(r"(?<!\\) ", right) if p]
        if right:
            outputs.append(left)
            sources += paths
        else:
            sources.append(left.replace("\\ ", " "))
    return outputs, sources


# The root and the files the last check() listed, and the sha256 of each
# file it read, by path ("" when two reads of one file differed). record()
# writes these to the marker.
_LAST: dict = {}
_READ: dict[Path, str] = {}


def _bytes(path: Path) -> bytes:
    data = path.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if _READ.setdefault(path, digest) != digest:
        _READ[path] = ""
    return data


def _source(path: Path) -> str:
    """A file's text as rustc reads it: UTF-8, line endings untouched."""
    return _bytes(path).decode("utf-8")


def _text(path: Path) -> str:
    """A file's text as read_text gives it (UTF-8, universal newlines)."""
    return _bytes(path).decode("utf-8").replace("\r\n", "\n").replace("\r", "\n")


def _no_sites(path: Path) -> bool:
    """Whether a data file a build read holds no `unsafe` and nothing
    naming `unsafe_code`, read as Rust (a file that isn't UTF-8 can't be
    Rust source)."""
    try:
        text = _source(path)
    except UnicodeDecodeError:
        return True
    except OSError:
        return False  # unreadable: fails closed
    sites = scan(text)
    return not sites["unsafe"] and not sites["lowering"]


def _digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_built(root: Path, marker: Path) -> list[str]:
    """After a build, from the dep-info files newer than `marker` (which
    the check before the build wrote, with the target and build
    directories and the sha256 of every file it listed):

    - every file rustc read in the repo, outside those directories,
      is one the check scanned and is unchanged since, or isn't a `.rs`
      file;
    - every file rustc read for an exception crate is in that crate's
      folder and is a scanned `.rs` file, or another scanned file that
      holds no site when read as Rust (the manifests clippy tracks are
      fine), and each exception crate was built;
    - each file another workspace crate read from those directories
      (what a build script wrote) holds no site;
    - the workspace build scripts' saved outputs pass _build_outputs;
    - a dep-info file or a file it names that can't be read fails."""
    findings = []
    try:
        saved = json.loads(marker.read_text(encoding="utf-8"))
        target = Path(saved["target_directory"]).resolve()
        build = Path(saved["build_directory"]).resolve()
        scanned = {str(k): str(v) for k, v in saved["files"].items()}
        packages = {str(p) for p in saved["packages"]}
        scripts = {str(p) for p in saved["build_scripts"]}
        since = marker.stat().st_mtime
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return [f"{marker}: not a marker the check before the build wrote. " + POLICY]
    top = root.resolve()
    checked = {
        (top / r).resolve() for r in scanned if r.endswith(".rs") and r not in NOT_BUILT
    }
    # Other scanned files, which a crate may read as data.
    data = {(top / r).resolve() for r in scanned if not r.endswith(".rs")}
    folders = {e: (top / e).resolve() for e in EXCEPTIONS}
    seen, compared = set(), set()
    outs = (target, build)
    deps = {d for o in outs if o.is_dir() for d in o.rglob("*.d")}
    for dep in sorted(deps):
        try:
            if dep.stat().st_mtime < since:
                continue
            _, sources = _dep_files(dep.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError):
            findings.append(f"{dep}: a dep-info file that can't be read. " + POLICY)
            continue
        sources = list(dict.fromkeys(sources))
        resolved = [(root / s).resolve() for s in sources]
        in_repo = [
            top in r.parents and all(o not in r.parents and r != o for o in outs) for r in resolved
        ]
        if not any(in_repo):
            continue  # a dependency from outside the workspace
        for src, r, inside_repo in zip(sources, resolved, in_repo):
            if not inside_repo or r in compared:
                continue
            compared.add(r)
            rel = r.relative_to(top).as_posix()
            if rel not in scanned:
                continue  # a .rs file is caught below; other files are data
            try:
                same = _digest(r) == scanned[rel]
            except OSError:
                same = False
            if not same:
                findings.append(
                    f"{src}: a crate read this file, and it changed (or can't be read) since "
                    f"the check before the build ({dep.name}). " + POLICY
                )
        # rustc lists the crate's root file first.
        first = next((r for r in resolved if r.suffix.lower() == ".rs"), None)
        owners = {e for e, f in folders.items() if first is not None and f in first.parents}
        for crate in sorted(owners):
            seen.add(crate)
            folder = folders[crate]
            for src, r in zip(sources, resolved):
                if r in (folder / "Cargo.toml", top / "Cargo.toml"):
                    continue  # the manifests clippy tracks
                if folder in r.parents and (r in checked or (r in data and _no_sites(r))):
                    continue
                findings.append(
                    f"{crate}: its build read {src}, which isn't a checked file in its "
                    f"folder ({dep.name}). " + POLICY
                )
        if owners:
            continue
        for src, r, inside_repo in zip(sources, resolved, in_repo):
            if any(o in r.parents for o in outs) and not _no_sites(r):
                findings.append(
                    f"{src}: a build wrote this file and a crate read it, and it holds "
                    f"`unsafe`, names unsafe_code or can't be read ({dep.name}). " + POLICY
                )
            elif inside_repo and r.suffix.lower() == ".rs" and r not in checked:
                findings.append(
                    f"{src}: a crate read this .rs file, which the check didn't scan "
                    f"({dep.name}). " + POLICY
                )
    findings += _build_outputs(build, packages, scripts, since)
    for crate in sorted(EXCEPTIONS - seen):
        findings.append(
            f"{crate}: no dep-info for it was found after the build; run this after "
            "building it. " + POLICY
        )
    return findings


def _build_outputs(build: Path, packages: set[str], scripts: set[str], since: float = 0) -> list[str]:
    """Each workspace build script's saved output, whatever its age, holds
    only BUILD_DIRECTIVES among its `cargo:` lines, with `rustc-env`
    setting only names BUILD_ENV matches, and can be read; each package in
    `scripts` (those with a build script) has at least one and its build
    script's dep-info, and an output newer than `since` when that dep-info
    is newer (cargo runs a build script it has just built). Cargo keeps the output at
    `build/<package>-<hash>/output` or, in its newer layout, at
    `build/<package>/<hash>/run/stdout`, and the build script's dep-info
    at `build/<package>-<hash>/build_script_build-<hash>.d` or
    `build/<package>/<hash>/out/build_script_build.d`, under any profile
    or target in the build directory."""
    findings = []
    seen, fresh, rebuilt, built = set(), set(), set(), set()
    outputs = []
    for top in ("*", "*/*"):
        for dep in build.glob(f"{top}/build/*/build_script_build*.d"):
            m = re.fullmatch(r"(.+)-[0-9a-f]{16}", dep.parent.name)
            if m:
                built.add(m[1])
                if _mtime(dep) >= since:
                    rebuilt.add(m[1])
        for dep in build.glob(f"{top}/build/*/*/out/build_script_build*.d"):
            if re.fullmatch(r"[0-9a-f]{16}", dep.parent.parent.name):
                built.add(dep.parent.parent.parent.name)
                if _mtime(dep) >= since:
                    rebuilt.add(dep.parent.parent.parent.name)
        for out in build.glob(f"{top}/build/*/output"):
            m = re.fullmatch(r"(.+)-[0-9a-f]{16}", out.parent.name)
            outputs.append((out, m[1] if m else None))
        for out in build.glob(f"{top}/build/*/*/run/stdout"):
            m = re.fullmatch(r"[0-9a-f]{16}", out.parent.parent.name)
            outputs.append((out, out.parent.parent.parent.name if m else None))
    for out, name in sorted(set(outputs)):
        if name not in packages:
            continue  # a dependency's build script
        seen.add(name)
        if _mtime(out) >= since:
            fresh.add(name)
        try:
            lines = out.read_bytes().decode("utf-8").splitlines()
        except (OSError, UnicodeDecodeError):
            findings.append(f"{out}: a workspace build script's output that can't be read. " + POLICY)
            continue
        for line in lines:
            line = line.strip()
            if not line.startswith("cargo:"):
                continue
            body = line.removeprefix("cargo::") if line.startswith("cargo::") else line.removeprefix("cargo:")
            key, _, value = body.partition("=")
            key = key.strip()
            if key not in BUILD_DIRECTIVES or (
                key == "rustc-env" and not BUILD_ENV.fullmatch(value.partition("=")[0])
            ):
                findings.append(
                    f"{out}: a workspace build script prints only "
                    f"{', '.join(sorted(BUILD_DIRECTIVES))} lines, and sets only "
                    "LODESTAR_BUILD_* variables. " + POLICY
                )
                break
    for name in sorted(scripts - seen):
        findings.append(f"{name}: has a build script but left no output under {build}. " + POLICY)
    for name in sorted((seen & scripts) - built):
        findings.append(f"{name}: has a build script output but no build script dep-info under {build}. " + POLICY)
    for name in sorted((rebuilt & scripts & seen) - fresh):
        findings.append(
            f"{name}: its build script was built after the check before the build, and left no "
            f"output since under {build}. " + POLICY
        )
    return findings


def _mtime(path: Path) -> float:
    """A file's modification time, or 0 when it can't be read."""
    try:
        return path.stat().st_mtime
    except OSError:
        return 0.0


def record(root: Path, marker: Path) -> list[str]:
    """After check(), write the target and build directories (the build
    directory is the target directory unless cargo says otherwise), the
    workspace's package names and those with a build script, and the
    sha256 of every file check() listed to `marker`, for the after-build check: for a file
    check() read, the sha256 of the bytes it read; for any other, of its
    bytes now."""
    if _LAST.get("root") != root:
        return ["record() runs right after check() of the same tree. " + POLICY]
    meta, why = metadata(root, "Cargo.toml")
    if meta is None:
        return [f"Cargo.toml: cargo metadata failed ({why}). " + POLICY]
    files = {}
    for rel in _LAST["listed"]:
        read = _READ.get(root / rel)
        files[rel] = read if read is not None else _digest(root / rel)
    marker.write_text(
        json.dumps({
            "target_directory": meta["target_directory"],
            "build_directory": meta.get("build_directory") or meta["target_directory"],
            "packages": sorted({p["name"] for p in meta["packages"]}),
            "build_scripts": sorted({
                p["name"] for p in meta["packages"]
                if any("custom-build" in t.get("kind", []) for t in p.get("targets", []))
            }),
            "files": files,
        }),
        encoding="utf-8",
    )
    return []


def main(argv: list[str]) -> int:
    args = argv[1:]
    mode, marker = None, None
    if args[:1] in (["--built"], ["--record"]):
        mode, marker = args[0], Path(args[1])
        args = args[2:]
    elif args[:1] == ["--static-only"]:
        mode = args.pop(0)
    root = Path(args[0]) if args else Path(__file__).resolve().parents[2]
    if mode == "--built":
        findings = check_built(root, marker)
    else:
        findings = check(root, static_only=mode == "--static-only")
        if mode == "--record" and not findings:
            findings = record(root, marker)
    for f in findings:
        print(f"::error::{f}")
    if findings:
        return 1
    print("unsafe-code policy: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
