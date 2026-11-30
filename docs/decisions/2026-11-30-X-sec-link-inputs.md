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
- **No package sets `links`, and no manifest has a `[project]` table** (the older name for `[package]`).
- **No proc-macro crate, however it's declared:** `proc-macro = true`, either spelling, or `proc-macro` in `crate-type` (either spelling). The static check now covers `crate-type` too.
- **A build script prints only the `cargo:` lines `BUILD_DIRECTIVES` lists:** rerun-if-changed, rerun-if-env-changed, rustc-env, rustc-cfg, rustc-check-cfg, warning and error.
  - Statically, a `.rs` file, or any file in a crate `BUILD_SCRIPTS` lists, that names another kind of line `LINK_DIRECTIVE` matches fails.
  - After the build, `--built` reads each workspace build script's saved output and fails on any other `cargo:` or `cargo::` line, on a `rustc-env` line whose name `BUILD_ENV` doesn't match (`LODESTAR_BUILD_*`), or on output it can't read. The marker now also holds the workspace's package names.
- **Each workspace package with a build script leaves an output.** The marker also holds the names of the packages `cargo metadata` lists with a build script, and `--built` fails when one of them has no saved output. Every saved output counts, whatever its age, so a build that reuses a cached run is still checked. Cargo keeps it at `build/<package>-<hash>/output`, or at `build/<package>/<hash>/run/stdout` in its newer layout; `--built` reads both.
- **The marker names the build directory too.** It is the target directory unless `cargo metadata` gives another `build_directory`; `--built` reads dep-info and build-script output from both.
- **`--built` runs in ci.yml from the pull request's own copy of the check,** so it's defence in depth. The static checks, which `unsafe-policy-guard.yml` runs from main's copy, are the gate.

## Environment and source
- **No file sets an environment variable `ENV_NAMES` lists.** These are rustc's or rustdoc's flags, the compiler, wrappers, linkers, a C toolchain's tools and flags, `COMPILER_PATH`, `LIBRARY_PATH`, `LD_PRELOAD`, `CARGO_HOME`, `RUSTUP_HOME`, `RUSTC_BOOTSTRAP`, the target and build folders (`CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR`, `CARGO_BUILD_BUILD_DIR`) and incremental builds (`CARGO_INCREMENTAL`, `CARGO_BUILD_INCREMENTAL`, `CARGO_PROFILE_*_INCREMENTAL`). Findings give the line.
  - Two kinds of setting pass (`ALLOWED_SETTING`): turning incremental builds off (`0` or `false`), and a target folder under `/tmp` (with no `.` or `..` step) or `str(repo / "target" / "<name>")`, under the repo's own `target` folder, which holds nothing.
  - In any letter case, as Windows reads names: a call (`env`, `set_var`, `insert`, `putenv`, `setdefault`, `SetEnvironmentVariable`), a subscript assignment (`["NAME"] =`), `env:NAME =` or `env.NAME =`, PowerShell's `Set-Item`/`New-Item` on `env:NAME`, `setx NAME` and `set NAME=`; `export`, `declare` or `typeset NAME` (not in JavaScript or TypeScript, where `export` is a keyword); a dict key in a Python file (but `"rustc"` and `"rustdoc"` in lower case, which are data keys); and a workflow's env keys in `.yml` and `.yaml` files.
  - In the names' own case, in every text file but a `.rs` file: `NAME=` (not `==` or `=>`), `NAME:`, and `export|ENV|ARG|set|setenv NAME`.
  - MSVC's `LINK`, `CL`, `_LINK_` and `_CL_`, in their own case and only where something sets them: `export` and the like, `ENV`, `ARG`, `setenv`, `setx`, `set NAME=`, `env:NAME =`, `Set-Item` on `env:NAME`, a subscript assignment, a workflow's env key, and `NAME=` on a `GITHUB_ENV` line. As bare words they are left alone.
  - A line that writes to `GITHUB_ENV` or `GITHUB_PATH` and names one of the variables, in any case.
  - A cargo command line that passes `--config`, `-Z config` or `--target-dir` before any `--`, and the flags after `--` on `cargo ... rustc` or `cargo ... rustdoc`, which pass only what a config's `rustflags` may. Quotes are taken out of each word first, as a shell would. Lines a shell continues (`\` or `` ` ``), and the lines of a YAML block folded with `>`, are read as one.
  - Exempt: the check's own test file, and the files under `docs/` with an extension `DOCS_DATA` lists (Markdown, text and data). Scripts under `docs/` are checked. A file with a NUL byte is held to the any-case forms, not the bare ones, unless a shell, PowerShell, Python or Node could run it: a script extension, a `#!` first line, a Dockerfile, or any file under `.github/`.
- **No `link` attribute in a scanned file, in any edition.** This means `link` named in any attribute, `cfg_attr` included, or `link(` followed by one of that attribute's keys anywhere.
- **No `extern` block.** `extern` comes only before `fn` or `crate` naming a sysroot crate, so a block (`extern "C" {`, `extern {`) fails wherever the keyword appears, macros included. The repo has none.
- **Nothing under a folder named `target`,** in any letter case, is in the repo.
- **No submodules.** Like a symlink, a submodule stops the check before it reads any file.

## Gate and tripwires
- **The gate is the static checks on manifests, configs, toolchain files, build scripts and Rust source,** run from main's copy by `unsafe-policy-guard.yml`.
- **The environment check and the `LINK_DIRECTIVE` text check are tripwires, not a gate.** They catch the plain forms; required review of `.github/` and the check's files, an owner decision under way, is the backstop.
