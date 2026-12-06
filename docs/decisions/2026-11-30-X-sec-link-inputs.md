# X-sec-link-inputs decisions (#1251)

Guard coverage follow-up (held). The detail stays held until a release ships the fix (`docs/security/v1/README.md` §5), so this file says only what the code does. It adds to `2026-11-30-X-sec-S8-42.md` and `2026-11-30-X-sec-S8-42b.md`, and supersedes them where they differ. Owns: `.github/scripts/**` and this file. Architecture §13, §16.

## Cargo configs

- **A config's `rustflags` pass only listed flags.** Under `[build]` and each `[target.*]`, a flag is one of: a `-C` option that `CODEGEN_OPTIONS` lists (`-C name=v`, `-Cname=v`, `--codegen name=v` and `--codegen=name=v` all read the same, with `_` read as `-`); `--cfg`, `--check-cfg`, `-D`/`--deny` or `-F`/`--forbid` with a value; or `-g` or `-O`. Anything else fails, including a value with no flag before it. A string holds only printable ASCII and is split on spaces; in a list, each item is one argument of printable ASCII with no space.
- **`[build]` keeps jobs, target and rustflags.** `rustdocflags`, `target-dir` and `incremental` are no longer allowed, and `incremental` is no longer a listed `-C` option.
- The tables a config may set are unchanged. Tests now also show that `[host]`, `[profile.*]` and any `[target.*]` key but `rustflags` fail.

## Build scripts

- **Only the crates `BUILD_SCRIPTS` lists have a build script** (on main: `crates/lodestar`). A `build.rs` elsewhere needs `build = false`. Adding a crate to the list works like adding a reviewed site: the guard, which runs main's copy, stays red until the change merges.
- **A listed crate's build script is the files `BUILD_SCRIPT_FILES` pins.** The crate's `build` key, if set, is `true` or `"build.rs"`, and each pinned file (on main: `crates/lodestar/build.rs` and `crates/lodestar/src/web_build.rs`) must hold the bytes whose sha256 the list gives, with CRLF read as LF. A change to either file updates its hash in the same PR, and the guard stays red until that PR merges.
- **A build script depends only on the crates `BUILD_DEPENDENCIES` lists** (on main: base64, brotli, flate2 and sha2), each by its own name and from crates.io: an entry sets only the keys `BUILD_DEPENDENCY_KEYS` lists (no path, git, registry or registry-index). This covers `[build-dependencies]`, `[build_dependencies]` and each `[target.*]` form, and the `[workspace.dependencies]` entry that `workspace = true` takes. In every Cargo.lock, a package with one of those names comes from crates.io.
- **No package sets `links`, and no manifest has a `[project]` table** (the older name for `[package]`) **or sets `cargo-features`.**
- **No proc-macro crate, however it's declared:** `proc-macro = true`, either spelling, or `proc-macro` in `crate-type` (either spelling). The static check now covers `crate-type` too.
- **A build script prints only the `cargo:` lines `BUILD_DIRECTIVES` lists:** rerun-if-changed, rerun-if-env-changed, rustc-env, rustc-cfg, rustc-check-cfg, warning and error.
  - Statically, a `.rs` file, or any file in a crate `BUILD_SCRIPTS` lists, that names another kind of line `LINK_DIRECTIVE` matches fails.
  - After the build, `--built` reads each workspace build script's saved output and fails on any other `cargo:` or `cargo::` line, on a `rustc-env` line whose name `BUILD_ENV` doesn't match (`LODESTAR_BUILD_*`), or on output it can't read. The marker now also holds the workspace's package names.
- **Each workspace package with a build script leaves an output.** The marker also holds the names of the packages `cargo metadata` lists with a build script, and `--built` fails when one of them has no saved output, has an output but no build-script dep-info, or had its build script built after the marker and left no output since. Every saved output counts, whatever its age, so a build that reuses a cached run is still checked. Cargo keeps it at `build/<package>-<hash>/output`, or at `build/<package>/<hash>/run/stdout` in its newer layout; `--built` reads both.
- **The marker names the build directory too.** It is the target directory unless `cargo metadata` gives another `build_directory`; `--built` reads dep-info and build-script output from both.
- **`--built` runs in ci.yml from the pull request's own copy of the check,** so it's defence in depth. The static checks, which `unsafe-policy-guard.yml` runs from main's copy, are the gate.

## Environment and source

- **No file sets a cargo or rustup setting, or rustc's or rustdoc's flags, compiler, wrapper or linker, or a C toolchain, through the environment** (`ENV_NAMES`; `ALLOWED_SETTING` keeps the settings the repo uses, a toolchain setting only for a channel a toolchain file may name), **and no cargo command line passes a config, a target folder or rustc flags beyond what a config's `rustflags` may.** Findings give the line.
- **In a file that runs, a cargo command line doesn't pick its toolchain (`+<toolchain>`) or pass `-Z`.** The fuzz job's two lines in ci.yml, which need a nightly toolchain for cargo-fuzz, pass as they read there (`CMD_CARGO_FUZZ`).
- **No file puts the workspace, the working folder or a relative folder on `PATH` or in `GITHUB_PATH`.**
- **Scripts and the files under `.github/` are UTF-8.**
- **No file is named after a toolchain tool** (`TOOL_NAMED`), **and compiled code is found by its first bytes as well as its name** (`COMPILED_MAGIC`).
- **No `link` attribute in a scanned file, in any edition.** This means `link` named in any attribute, `cfg_attr` included, or `link(` followed by one of that attribute's keys anywhere.
- **No `extern` block.** `extern` comes only before `fn` or `crate` naming a sysroot crate, so a block (`extern "C" {`, `extern {`) fails wherever the keyword appears, macros included. The repo has none.
- **Nothing under a folder named `target`,** in any letter case, is in the repo.
- **No submodules.** Like a symlink, a submodule stops the check before it reads any file.

## Gate and tripwires

- **The gate is the static checks on manifests, configs, toolchain files, build scripts and Rust source,** run from main's copy by `unsafe-policy-guard.yml`.
- **The environment check and the `LINK_DIRECTIVE` text check are tripwires, not a gate.** Required review of `.github/` and the check's files, an owner decision under way, is the backstop.
