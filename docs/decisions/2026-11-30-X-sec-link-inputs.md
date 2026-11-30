# X-sec-link-inputs decisions (PR pending)

Guard coverage follow-up (held). The detail stays held until a release ships the fix (`docs/security/v1/README.md` §5), so this file says only what the code does. It adds to `2026-11-30-X-sec-S8-42.md` and `2026-11-30-X-sec-S8-42b.md`, and supersedes them where they differ. Owns: `.github/scripts/**` and this file. Architecture §13, §16.

## Cargo configs
- **A config's `rustflags` pass only listed flags.** Under `[build]` and each `[target.*]`, a flag is one of: a `-C` option that `CODEGEN_OPTIONS` lists (`-C name=v`, `-Cname=v`, `--codegen name=v` and `--codegen=name=v` all read the same, with `_` read as `-`); `--cfg`, `--check-cfg`, `-D`/`--deny` or `-F`/`--forbid` with a value; or `-g` or `-O`. Anything else fails, including a value with no flag before it. A string holds only printable ASCII and is split on spaces; in a list, each item is one argument of printable ASCII with no space.
- **`[build] rustdocflags` is no longer allowed.** `[build]` keeps jobs, target, target-dir, incremental and rustflags.
- The tables a config may set are unchanged. Tests now also show that `[host]`, `[profile.*]` and any `[target.*]` key but `rustflags` fail.

## Build scripts
- **Only the crates `BUILD_SCRIPTS` lists have a build script** (on main: `crates/lodestar`). A `build.rs` elsewhere needs `build = false`. Adding a crate to the list works like adding a reviewed site: the guard, which runs main's copy, stays red until the change merges.
- **A listed crate's build script is the files `BUILD_SCRIPT_FILES` pins.** The crate's `build` key, if set, is `true` or `"build.rs"`, and each pinned file (on main: `crates/lodestar/build.rs` and `crates/lodestar/src/web_build.rs`) must hold the bytes whose sha256 the list gives, with CRLF read as LF. A change to either file updates its hash in the same PR, and the guard stays red until that PR merges.
- **A build script depends only on the crates `BUILD_DEPENDENCIES` lists** (on main: base64, brotli, flate2 and sha2), each by its own name. This covers `[build-dependencies]`, `[build_dependencies]` and each `[target.*]` form, and the `[workspace.dependencies]` entry that `workspace = true` takes.
- **No package sets `links`.**
- **A build script prints only the `cargo:` lines `BUILD_DIRECTIVES` lists:** rerun-if-changed, rerun-if-env-changed, rustc-env, rustc-cfg, rustc-check-cfg, warning and error.
  - Statically, a `.rs` file, or any file in a crate `BUILD_SCRIPTS` lists, that names another kind of line `LINK_DIRECTIVE` matches fails.
  - After the build, `--built` reads each workspace build script's saved output and fails on any other `cargo:` or `cargo::` line, on a `rustc-env` line whose name `BUILD_ENV` doesn't match (`LODESTAR_BUILD_*`), or on output it can't read. The marker now also holds the workspace's package names.
- **`--built` runs in ci.yml from the pull request's own copy of the check,** so it's defence in depth. The static checks, which `unsafe-policy-guard.yml` runs from main's copy, are the gate.

## Environment and source
- **No file sets an environment variable `ENV_NAMES` lists.** These are rustc's or rustdoc's flags, the compiler, wrappers, linkers and a C toolchain's tools and flags. The forms checked are `NAME=` (not `==` or `=>`), `NAME:`, `export|ENV|ARG|set|setenv NAME`, `["NAME"] =` and `env|set_var|insert("NAME",`; a `.rs` file is held to the last form only. A C toolchain name may end in a lowercase target triple (`CC_x86_64_unknown_linux_gnu`). `docs/` and the check's own test file are exempt, and so are files with a NUL byte. Findings give the line.
- **No `link` attribute in a scanned file, in any edition.** This means `link` named in any attribute, `cfg_attr` included, or `link(` followed by one of that attribute's keys anywhere.
- **No `extern` block.** `extern` comes only before `fn` or `crate` naming a sysroot crate, so a block (`extern "C" {`, `extern {`) fails wherever the keyword appears, macros included. The repo has none.
- **No submodules.** Like a symlink, a submodule stops the check before it reads any file.
