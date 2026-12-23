#!/usr/bin/env python3
"""Tests for unsafe_policy.py: the lexer, what counts as a site, the
SAFETY rule, and the whole check on fixture trees and on this repo.
Run: python3 -I .github/scripts/test_unsafe_policy.py"""

import contextlib
import hashlib
import io
import json
import os
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest import mock
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import unsafe_policy  # noqa: E402

# The sha256 of "fn main() {}\n", the fixture build script.
MAIN_RS = hashlib.sha256(b"fn main() {}\n").hexdigest()

SITE = """\
// SAFETY: the call reads nothing the caller owns.
#[allow(unsafe_code)]
let v = unsafe { f() };
"""


def pieces(text):
    """A fixture written with `@` between the parts of a name or a word
    the environment check reads, so this file doesn't hold the forms it
    tests; the `@`s are taken out here."""
    return text.replace(b"@", b"") if isinstance(text, bytes) else text.replace("@", "")


def scan(src: str) -> dict:
    return unsafe_policy.scan(textwrap.dedent(src))


class Lexer(unittest.TestCase):
    """The keyword inside each construct doesn't count; a real site on
    the lines after it still does."""

    CONSTRUCTS = {
        "nested block comment": "/* outer /* unsafe { } */ still unsafe */",
        "line comment": "// unsafe { }",
        "doc comment": "/// unsafe fn f() {}",
        "string": 'let s = "unsafe";',
        "escaped quotes": 'let s = "a \\"unsafe\\" b \\\\";',
        "raw string": 'let s = r"unsafe";',
        "raw string with hashes": 'let s = r##"unsafe "# unsafe"##;',
        "byte string": 'let s = b"unsafe";',
        "raw byte string": 'let s = br#"unsafe"#;',
        "C string": 'let s = c"unsafe";',
        "raw C string": 'let s = cr#"unsafe"#;',
        "multi-line string": 'let s = "first\nunsafe { }\nlast";',
        "char holding a quote": "let q = '\"'; let s = \"unsafe\";",
        "escaped chars": "let a = '\\''; let b = b'\\''; let c = '\\u{1F600}'; let d = '\\x41';",
        "lifetimes and labels": (
            "fn f<'a>(x: &'a str) -> &'static str { 'outer: loop { break 'outer; } x }"
        ),
        "raw identifier": "let r#unsafe = 1;",
        "raw identifier in a path": "r#unsafe::f();",
    }

    def test_constructs_hide_the_keyword_and_keep_the_real_site(self):
        for name, construct in self.CONSTRUCTS.items():
            with self.subTest(name):
                src = construct + "\n" + SITE
                real = src.count("\n")
                got = unsafe_policy.scan(src)
                self.assertEqual(got["unsafe"], [real])
                self.assertEqual(got["lowering"], [real - 1])
                self.assertEqual(got["unexplained"], [])

    def test_constructs_alone_have_no_site(self):
        for name, construct in self.CONSTRUCTS.items():
            with self.subTest(name):
                got = unsafe_policy.scan(construct + "\n")
                self.assertEqual(got["unsafe"], [])
                self.assertEqual(got["lowering"], [])


    def test_names_straight_after_a_literal_are_its_suffix(self):
        for src in ['"x"r#unsafe {}', "'a'r#unsafe {}", 'r#"x"#r#unsafe {}', 'b"x"r#unsafe {}',
                    "1a\u0301r#unsafe {}", 'ign!("x"r#"a"); unsafe {} ign!("b"#);']:
            with self.subTest(src):
                self.assertEqual(scan(src)["unsafe"], [1])
        for src in ["'r: { break 'r\"\\\"\"; }\nunsafe {}\n// \"", "'br: loop { break 'br\"x\"; } unsafe {}",
                    "'cr: loop {} unsafe {}", "fn f<'r#a>(x: &'r#a u8) {} unsafe {}"]:
            with self.subTest(src):
                self.assertEqual(len(scan(src)["unsafe"]), 1)
        for src in ['x("a", r#unsafe)', 'let s = r"unsafe";', 'f(b"unsafe", c"unsafe")']:
            with self.subTest(src):
                self.assertEqual(scan(src)["unsafe"], [])


class Sites(unittest.TestCase):
    def test_unsafe_counts_in_every_position(self):
        for src in [
            "unsafe fn f() {}",
            "unsafe impl Send for X {}",
            "unsafe trait T {}",
            'unsafe extern "C" {}',
            "#[unsafe(no_mangle)]\nfn f() {}",
            "fn f() { let x = unsafe { g() }; }",
            "pub(crate) unsafe fn f() {}",
        ]:
            with self.subTest(src):
                self.assertEqual(len(scan(src)["unsafe"]), 1)

    def test_forbid_and_deny_never_count(self):
        for src in [
            "#![forbid(unsafe_code)]",
            "#[deny(unsafe_code)]",
            "#[cfg_attr(test, deny(unsafe_code))]",
            "#[deny(unused, unsafe_code)]",
        ]:
            with self.subTest(src):
                got = scan(src)
                self.assertEqual(got["lowering"], [])
                self.assertEqual(got["crate_level"], [])

    def test_lowering_attributes_count(self):
        for src in [
            "#[allow(unsafe_code)]",
            "#[expect(unsafe_code)]",
            "#[warn(unsafe_code)]",
            "#[allow(unused, unsafe_code)]",
            "#[cfg_attr(windows, allow(unsafe_code))]",
            "#[ allow ( unsafe_code ) ]",
            "#[allow(\n    unsafe_code,\n)]",
            "#[allow(r#unsafe_code)]",
        ]:
            with self.subTest(src):
                got = scan(src)
                self.assertEqual(got["lowering"], [1])
                self.assertEqual(got["crate_level"], [])

    def test_the_lint_named_outside_an_attribute_counts(self):
        got = scan(
            """\
            macro_rules! lint { ($l:ident) => { #[allow($l)] fn f() {} }; }
            lint!(unsafe_code);
            """
        )
        self.assertEqual(got["lowering"], [2])

    def test_crate_level_lowering_is_flagged(self):
        for src in [
            "#![allow(unsafe_code)]",
            "#![cfg_attr(unix, expect(unsafe_code))]",
            "#![allow(r#unsafe_code)]",
        ]:
            with self.subTest(src):
                self.assertEqual(scan(src)["crate_level"], [1])


class Safety(unittest.TestCase):
    def unexplained(self, src: str) -> list[int]:
        return scan(src)["unexplained"]

    def test_comment_directly_above_with_attributes_between(self):
        self.assertEqual(self.unexplained(SITE), [])
        self.assertEqual(
            self.unexplained(
                """\
                // SAFETY: as above.
                // More on why.
                #[allow(unsafe_code)]
                #[inline]
                unsafe fn f() {}
                """
            ),
            [],
        )

    def test_safety_line_may_follow_other_comment_lines(self):
        self.assertEqual(
            self.unexplained(
                """\
                // Reads the counter.
                // SAFETY: no pointer is passed.
                #[allow(unsafe_code)]
                let v = unsafe { f() };
                """
            ),
            [],
        )

    def test_an_unrelated_earlier_comment_does_not_count(self):
        for src in [
            "// SAFETY: for something else.\n\n#[allow(unsafe_code)]\nlet v = unsafe { f() };\n",
            "// SAFETY: for something else.\nlet a = 1;\n#[allow(unsafe_code)]\nlet v = unsafe { f() };\n",
            "// Unrelated.\n#[allow(unsafe_code)]\nlet v = unsafe { f() };\n",
            "#[allow(unsafe_code)]\nlet v = unsafe { f() };\n",
            "let v = unsafe { f() }; // SAFETY: trailing.\n",
        ]:
            with self.subTest(src):
                self.assertEqual(self.unexplained(src), [src.rstrip("\n").count("\n") + 1])

    def test_only_a_line_comment_counts(self):
        for src in [
            "/* SAFETY: block. */\nlet v = unsafe { f() };\n",
            'let s = "\n// SAFETY: in a string.\n";\nlet v = unsafe { f() };\n',
        ]:
            with self.subTest(src):
                self.assertEqual(len(self.unexplained(src)), 1)


def write(root: Path, rel: str, text: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(textwrap.dedent(text))


WORKSPACE_LINTS = """\
[workspace.lints.rust]
unsafe_code = "forbid"
missing_debug_implementations = "warn"

[workspace.lints.clippy]
dbg_macro = "warn"
"""

EXCEPTION_LINTS = """\
[lints.rust]
unsafe_code = "deny"
missing_debug_implementations = "warn"

[lints.clippy]
dbg_macro = "warn"
"""


def package(name: str, lints: str = "[lints]\nworkspace = true\n") -> str:
    return f'[package]\nname = "{name}"\nversion = "0.0.0"\nedition = "2024"\n\n{lints}'


def sites(count: int) -> str:
    body = "".join(
        f"pub fn f{i}() -> i32 {{\n" + textwrap.indent(SITE, "    ") + "    v\n}\n\n"
        for i in range(count)
    )
    return body


def clean_tree(root: Path) -> None:
    """A tree that passes: members, the exceptions with their reviewed
    sites, fuzz/, and the files NOT_BUILT lists, in a git work tree."""
    subprocess.run(["git", "init", "-q", str(root)], check=True)
    write(root, ".gitignore", "/target\n/fuzz/target\n/node_modules/\n")
    write(
        root,
        "Cargo.toml",
        '[workspace]\nmembers = ["crates/*", "bench"]\nexclude = ["fuzz"]\n\n' + WORKSPACE_LINTS,
    )
    write(root, "crates/a/Cargo.toml", package("a"))
    write(root, "crates/a/src/lib.rs", "pub fn a() -> &'static str { \"unsafe\" }\n")
    write(root, "crates/a/build.rs", "fn main() {}\n")
    write(root, "bench/Cargo.toml", package("bench"))
    write(root, "bench/src/lib.rs", "")
    for crate in unsafe_policy.EXCEPTIONS:
        write(root, f"{crate}/Cargo.toml", package(crate.rsplit("/", 1)[1], EXCEPTION_LINTS))
        write(root, f"{crate}/src/lib.rs", "")
    for rel, count in unsafe_policy.REVIEWED.items():
        write(root, rel, sites(count))
    write(
        root,
        "fuzz/Cargo.toml",
        package("fuzz", '[lints.rust]\nunsafe_code = "forbid"\n')
        + '\n[[bin]]\nname = "t"\npath = "fuzz_targets/t.rs"\n',
    )
    write(root, "fuzz/fuzz_targets/t.rs", "fn main() {}\n")
    for rel in unsafe_policy.NOT_BUILT:
        write(root, rel, "unsafe fn evidence() {}\n")


class Tree(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        # The tree's crates/a has a build script.
        self.enterContext(mock.patch.dict(unsafe_policy.BUILD_SCRIPTS, {"crates/a": "test"}, clear=True))
        self.enterContext(mock.patch.dict(unsafe_policy.BUILD_SCRIPT_FILES, {"crates/a/build.rs": MAIN_RS}, clear=True))
        clean_tree(self.root)

    def tearDown(self):
        self.tmp.cleanup()

    def findings(self) -> list[str]:
        return unsafe_policy.check(self.root)

    def assertFails(self, needle: str):
        got = self.findings()
        self.assertTrue(any(needle in f for f in got), got)

    def test_reviewed_sites_and_exceptions_are_exactly_these(self):
        self.assertEqual(
            unsafe_policy.REVIEWED,
            {
                "crates/store/src/memstats.rs": 2,
                "crates/network-policy/src/iface.rs": 1,
                "crates/network-policy/src/host_model.rs": 1,
                "crates/winfs/src/windows.rs": 2,
            },
        )
        self.assertEqual(
            unsafe_policy.EXCEPTIONS, {"crates/store", "crates/network-policy", "crates/winfs"}
        )

    def test_clean_tree_passes(self):
        self.assertEqual(self.findings(), [])

    def test_ignored_build_output_is_not_scanned(self):
        write(self.root, "target/debug/build/x.rs", "unsafe fn f() {}\n")
        write(self.root, "fuzz/target/x.rs", "unsafe fn f() {}\n")
        write(self.root, "node_modules/p/x.rs", "unsafe fn f() {}\n")
        self.assertEqual(self.findings(), [])

    def test_a_folder_named_like_build_output_inside_a_crate_is_scanned(self):
        for rel in ["crates/store/src/target/mod.rs", "crates/a/src/node_modules/x.rs"]:
            with self.subTest(rel):
                clean_tree(self.root)
                write(self.root, rel, sites(1))
                self.assertFails(f"{rel}: 1 `unsafe` keywords")
                (self.root / rel).unlink()

    def test_a_symlink_anywhere_stops_the_check_before_anything_is_read(self):
        calls = []
        self.enterContext(mock.patch.object(unsafe_policy, "metadata", lambda *a: calls.append(a)))
        self.enterContext(mock.patch.object(unsafe_policy, "members", lambda *a: calls.append(a)))
        for link, target in [("crates/a/src/docs", "../../../docs"), (".cargo", "tools/cfg")]:
            with self.subTest(link):
                clean_tree(self.root)
                write(self.root, "tools/cfg/config.toml", "[term]\nverbose = true\n")
                os.symlink(target, self.root / link)
                try:
                    for static_only in (False, True):
                        got = unsafe_policy.check(self.root, static_only)
                        self.assertEqual(len(got), 1, got)
                        self.assertIn(f"{link}: the repo holds no symlinks", got[0])
                finally:
                    (self.root / link).unlink()
        self.assertEqual(calls, [])

    def test_an_extra_site_fails(self):
        write(self.root, "crates/a/src/lib.rs", sites(1))
        self.assertFails("crates/a/src/lib.rs: 1 `unsafe` keywords")

    def test_an_extra_site_in_a_reviewed_file_fails(self):
        write(self.root, "crates/store/src/memstats.rs", sites(3))
        self.assertFails("crates/store/src/memstats.rs: 3 `unsafe` keywords")

    def test_unsafe_in_build_scripts_and_fuzz_targets_fails(self):
        for rel in ["crates/a/build.rs", "fuzz/fuzz_targets/t.rs", "bench/src/lib.rs"]:
            with self.subTest(rel):
                clean_tree(self.root)
                write(self.root, rel, sites(1))
                self.assertFails(f"{rel}: 1 `unsafe` keywords")

    def test_a_missing_site_fails(self):
        write(self.root, "crates/winfs/src/windows.rs", sites(1))
        self.assertFails("crates/winfs/src/windows.rs: 1 `unsafe` keywords")

    def test_a_missing_reviewed_file_fails(self):
        (self.root / "crates/network-policy/src/iface.rs").unlink()
        self.assertFails("crates/network-policy/src/iface.rs: has reviewed unsafe sites but is missing")

    def test_a_missing_safety_comment_fails(self):
        write(self.root, "crates/store/src/memstats.rs", sites(2).replace("// SAFETY:", "// Why:", 1))
        self.assertFails("`unsafe` with no // SAFETY: comment")

    def test_an_unsafe_without_its_attribute_fails(self):
        write(self.root, "crates/store/src/memstats.rs", sites(2).replace("#[allow(unsafe_code)]", "", 1))
        self.assertFails("crates/store/src/memstats.rs: 1 attributes lowering unsafe_code")

    def test_crate_level_lowering_fails_even_in_a_reviewed_file(self):
        text = "#![allow(unsafe_code)]\n" + sites(1).replace("#[allow(unsafe_code)]\n", "")
        write(self.root, "crates/network-policy/src/iface.rs", text)
        self.assertFails("crates/network-policy/src/iface.rs:1: a crate-level attribute lowers unsafe_code")

    def test_a_crate_without_lints_fails(self):
        write(self.root, "crates/b/Cargo.toml", '[package]\nname = "b"\nversion = "0.0.0"\n')
        write(self.root, "crates/b/src/lib.rs", "")
        self.assertFails("crates/b/Cargo.toml: needs [lints] workspace = true")

    def test_a_crate_with_its_own_lints_fails(self):
        write(self.root, "crates/a/Cargo.toml", package("a", '[lints.rust]\nunsafe_code = "forbid"\n'))
        self.assertFails("crates/a/Cargo.toml: needs [lints] workspace = true")

    def test_a_loosened_exception_fails(self):
        for lints in [
            EXCEPTION_LINTS.replace('unsafe_code = "deny"', 'unsafe_code = "allow"'),
            EXCEPTION_LINTS.replace('unsafe_code = "deny"', 'unsafe_code = "warn"'),
            EXCEPTION_LINTS.replace('dbg_macro = "warn"', 'dbg_macro = "allow"'),
            EXCEPTION_LINTS.replace('missing_debug_implementations = "warn"\n', ""),
            "[lints]\nworkspace = true\n",
        ]:
            with self.subTest(lints):
                write(self.root, "crates/store/Cargo.toml", package("store", lints))
                self.assertFails("crates/store/Cargo.toml: its [lints] must equal the workspace's")

    def test_an_exception_that_is_not_a_member_fails(self):
        manifest = self.root / "Cargo.toml"
        manifest.write_text(
            manifest.read_text().replace('exclude = ["fuzz"]', 'exclude = ["fuzz", "crates/winfs"]')
        )
        self.assertFails("crates/winfs: listed as an exception but not a workspace member")

    def test_fuzz_without_lints_fails(self):
        write(self.root, "fuzz/Cargo.toml", package("fuzz", ""))
        self.assertFails('fuzz/Cargo.toml: [lints.rust] must set unsafe_code = "forbid"')

    def test_fuzz_at_deny_fails(self):
        write(self.root, "fuzz/Cargo.toml", package("fuzz", '[lints.rust]\nunsafe_code = "deny"\n'))
        self.assertFails('fuzz/Cargo.toml: [lints.rust] must set unsafe_code = "forbid"')

    def test_root_that_does_not_forbid_fails(self):
        manifest = self.root / "Cargo.toml"
        manifest.write_text(manifest.read_text().replace('unsafe_code = "forbid"', 'unsafe_code = "deny"'))
        self.assertFails('Cargo.toml: [workspace.lints.rust] must set unsafe_code = "forbid"')

    def test_a_crate_outside_the_workspace_fails(self):
        write(self.root, "tools/x/Cargo.toml", '[package]\nname = "x"\nversion = "0.0.0"\n')
        write(self.root, "tools/x/src/main.rs", "fn main() {}\n")
        self.assertFails("tools/x/src/main.rs: in no workspace member")

    def test_an_excluded_member_is_outside_the_workspace(self):
        write(self.root, "crates/old/Cargo.toml", package("old"))
        write(self.root, "crates/old/src/lib.rs", "")
        manifest = self.root / "Cargo.toml"
        manifest.write_text(
            manifest.read_text().replace('exclude = ["fuzz"]', 'exclude = ["fuzz", "crates/old"]')
        )
        self.assertFails("crates/old/src/lib.rs: in no workspace member")

    def test_a_loose_rust_file_fails_unless_listed(self):
        write(self.root, "docs/new-evidence.rs", "fn main() {}\n")
        self.assertFails("docs/new-evidence.rs: in no workspace member")

    def test_a_listed_file_that_is_gone_fails(self):
        rel = next(iter(unsafe_policy.NOT_BUILT))
        (self.root / rel).unlink()
        self.assertFails(f"{rel}: listed in NOT_BUILT but missing")

    def test_a_cargo_config_that_lowers_lints_fails(self):
        for text in [
            '[build]\nrustflags = ["-A", "unsafe_code"]\n',
            '[build]\nrustflags = ["-Aunsafe-code"]\n',
            '[build]\nrustflags = ["--cap-lints", "warn"]\n',
            '[build]\nrustc-wrapper = "w"\n',
            '[build]\nrustc = "r"\n',
            '[build]\nrustflags = ["-A", "unsafe_code", "--cap-lints=allow"]\n',
            '[build]\nrustflags = ["--allow=warnings"]\n',
            '[build]\nrustflags = "-W unsafe-code"\n',
            '[build]\nrustflags = ["--force-warn", "x"]\n',
            '[target.x86_64-unknown-linux-gnu]\nrustflags = ["--cap-lints", "warn"]\n',
            "[target.'cfg(all())']\nrustflags = [\"-Awarnings\"]\n",
            "[alias]\nclippy = \"check --config build.rustflags=['--cap-lints=allow']\"\n",
            '[env]\nRUSTFLAGS = "--cap-lints allow"\n',
            '[env]\nRUSTC_BOOTSTRAP = "1"\n',
            '[env.RUSTC_BOOTSTRAP]\nvalue = "1"\n',
            '[unstable]\nbuild-std = ["std"]\n',
            '[build]\nrustflags = ["-Zcrate-attr=allow(x)"]\n',
            'include = "other.toml"\n',
            'paths = ["../x"]\n',
            '[build\n',
            '[build]\nrustflags = ["-A", "warnings"]\n',
            '[build]\nrustflags = ["--allow", "warnings"]\n',
            '[build]\nrustflags = ["-W", "x"]\n',
            '[build]\nrustflags = ["@lints.args"]\n',
            '[build]\nrustc-workspace-wrapper = "w"\n',
            '[alias]\nclippy = ["test", "--no-run", "--config", "build.rustc-wrapper=\'w\'"]\n',
            '[alias]\nb = "build"\n',
            '[build]\ndep-info-basedir = "x"\n',
            '[registries.x]\nindex = "sparse+https://x"\n',
            '[target.x86_64-unknown-linux-gnu]\nlinker = "tools/ld"\n',
            '[target.x86_64-unknown-linux-gnu]\nrunner = "tools/run"\n',
            '[target.x86_64-unknown-linux-gnu.z]\nrustc-cfg = ["x"]\n',
            '[net]\nretry = 3\n',
            '[http]\ntimeout = 30\n',
            '[build]\nrustflags = ["--extern", "x=target/libx.rlib"]\n',
            '[build]\nrustflags = ["--extern=x"]\n',
            '[build]\nrustflags = ["-L", "dependency=target"]\n',
            '[build]\nrustflags = ["-Ldependency=target"]\n',
            '[build]\nrustflags = ["-lstatic=x"]\n',
            '[build]\nrustflags = "--sysroot /opt/x"\n',
            '[build]\nrustdocflags = ["--cfg", "x"]\n',
            '[host]\nrustflags = ["--cfg", "x"]\n',
            '[build]\nincremental = true\n',
            '[build]\ntarget-dir = "out"\n',
            '[build]\nrustflags = ["-C", "incremental=out"]\n',
            '[host]\nlinker = "tools/ld"\n',
            '[profile.dev]\nrustflags = ["--cfg", "x"]\n',
            '[target.x86_64-unknown-linux-gnu]\nrustflags = []\nlinker = "ld"\n',
            '[target.x86_64-unknown-linux-gnu]\nar = "ar"\n',
            '[target.x86_64-unknown-linux-gnu.x]\nrustc-link-lib = ["x"]\n',
            '[credential-alias]\nx = "y"\n',
        ]:
            for rel in [".cargo/config.toml", "fuzz/.cargo/config", ".Cargo/CONFIG.TOML"]:
                with self.subTest(rel=rel, text=text):
                    clean_tree(self.root)
                    for old in [".cargo/config.toml", "fuzz/.cargo/config", ".Cargo/CONFIG.TOML"]:
                        (self.root / old).unlink(missing_ok=True)
                    write(self.root, rel, text)
                    got = self.findings()
                    self.assertTrue(
                        any(f.startswith(f"{rel}: a Cargo config sets only") or
                            f.startswith(f"{rel}: not readable as TOML") for f in got),
                        got,
                    )

    def test_a_cargo_config_with_ordinary_flags_passes(self):
        write(
            self.root,
            ".cargo/config.toml",
            '[build]\nrustflags = ["-C", "target-cpu=native", "-Copt_level=3", "-D", "warnings", "-g"]\n'
            'jobs = 4\n'
            '[target.x86_64-pc-windows-msvc]\nrustflags = ["-C", "target-feature=+crt-static", "--cfg=x"]\n'
            '[target.aarch64-unknown-linux-gnu]\nrustflags = "--cfg docsrs --codegen=lto -Dwarnings --deny=x '
            '--check-cfg cfg(x) -O --codegen opt-level=2 -C panic=abort --forbid=y -Fz"\n'
            '[term]\ncolor = "always"\n',
        )
        self.assertEqual(self.findings(), [])

    def test_config_flags_pass_only_listed_codegen_options_and_flags(self):
        for flags in [
            '["-C", "linker=tools/ld"]',
            '["-Clinker=tools/ld"]',
            '"--codegen linker=tools/ld"',
            '["--codegen=linker=tools/ld"]',
            '["-C", "linker-flavor=ld"]',
            '["-Clinker_flavor=ld"]',
            '["-C", "linker-plugin-lto"]',
            '["-C", "link-arg=x"]',
            '["-Clink-args=x y"]',
            '"-C link-arg=x"',
            '["-C", "link-self-contained=y"]',
            '["-C", "prefer-dynamic"]',
            '["-C", "codegen-backend=x"]',
            '["-C", "llvm-args=x"]',
            '["-C", "LTO"]',
            '["-C"]',
            '["-Zx"]',
            '["-Z", "x"]',
            '["--print", "x"]',
            '["--emit=obj"]',
            '["libx.a"]',
            '["--cfg"]',
            '["-C link-arg=x"]',
            '["-C", "opt-level=3 -Clinker=x"]',
            '["-C", 1]',
            '"-Copt-level=3\\u001c-Clinker=x"',
            '"-Copt-level=3\\t-Clinker=x"',
            '"-O\\u00a0-Clinker=x"',
            '["-Copt-level=3\\u001f"]',
            '["-O", ""]',
            '["-C opt-level=3"]',
            "3",
            '{ x = "y" }',
        ]:
            for table in ["[build]\nrustflags", "[target.'cfg(all())']\nrustflags", "[target.x]\nrustflags"]:
                with self.subTest(flags=flags, table=table):
                    write(self.root, ".cargo/config.toml", f"{table} = {flags}\n")
                    self.assertFails(".cargo/config.toml: a Cargo config sets only")

    def test_extern_crate_names_only_sysroot_crates(self):
        rel = "crates/a/src/lib.rs"
        write(
            self.root,
            rel,
            '#[macro_use]\nextern crate alloc;\nextern crate std as s;\nextern crate r#core;\n'
            'pub extern "C" fn g() {}\nextern fn h() {}\ntype F = extern "C" fn();\n'
            'const S: &str = "extern crate x;";\n// extern crate x;\n',
        )
        self.assertEqual(self.findings(), [])
        for text in [
            "extern crate x;\n",
            "extern crate x as y;\n",
            "extern crate self as y;\n",
            "extern crate r#x;\n",
            "extern  /* c */ crate x;\n",
            "macro_rules! m { ($c:tt) => { extern $c x; } }\n",
            "macro_rules! m { ($x:ident) => { extern crate $x; } }\n",
            'extern "C" {\n    fn f();\n}\n',
            "extern {}\n",
            "pub extern \"system\" { }\n",
            "macro_rules! m { ($b:block) => { extern $b } }\n",
            "m!(extern);\n",
        ]:
            with self.subTest(text):
                write(self.root, rel, text)
                self.assertFails(f"{rel}:1: `extern` comes only before a function or `crate` naming a sysroot crate")

    def test_compiled_code_and_miscased_cargo_files_fail(self):
        for rel in ["vendor/libx.a", "x.O", "bin/x.so.1", "w/x.DLL", "x.dylib", "x.exe", "x.lib", "x.obj", "x.bc", "x.PDB", "x.LL", "x.RLIB"]:
            with self.subTest(rel):
                clean_tree(self.root)
                write(self.root, rel, "")
                self.assertFails(f"{rel}: the repo holds no compiled code")
                self.assertFails("cargo metadata wasn't run")
                (self.root / rel).unlink()
        for rel in ["cargo.toml", "crates/a/CARGO.TOML", "fuzz/cargo.lock"]:
            with self.subTest(rel):
                clean_tree(self.root)
                write(self.root, rel, "")
                self.assertFails(f"{rel}: Cargo's files are named Cargo.toml and Cargo.lock")
                (self.root / rel).unlink()
        clean_tree(self.root)
        write(self.root, "docs/x.lib.md", "")
        self.assertEqual(self.findings(), [])

    def test_workspace_members_stay_inside_the_repo(self):
        expanded = []
        real = unsafe_policy._expand
        self.enterContext(
            mock.patch.object(unsafe_policy, "_expand", lambda *a: expanded.append(a) or real(*a))
        )
        bad = [
            'members = ["../x"]',
            'members = ["/etc"]',
            'members = ["crates/../../x"]',
            'members = ["**/.."]',
            'members = [""]',
            'members = ["crates\\\\x"]',
            "members = [1]",
            'members = "crates/*"',
            'members = ["crates/*"]\nexclude = ["../fuzz"]',
        ]
        for line in bad:
            with self.subTest(line):
                clean_tree(self.root)
                write(self.root, "Cargo.toml", f"[workspace]\n{line}\n\n" + WORKSPACE_LINTS)
                for static_only in (False, True):
                    got = unsafe_policy.check(self.root, static_only)
                    self.assertTrue(
                        any("Cargo.toml: [workspace] members and exclude are lists" in f for f in got), got
                    )
                self.assertEqual(expanded, [])
        clean_tree(self.root)
        outside = tempfile.TemporaryDirectory()
        self.addCleanup(outside.cleanup)
        write(Path(outside.name), "Cargo.toml", package("o"))
        os.symlink(outside.name, self.root / "crates/o")
        _, findings = real(self.root, ["crates/*"])
        self.assertEqual(findings, ["Cargo.toml: a workspace member resolves outside the repo. " + unsafe_policy.POLICY])

    def test_a_cargo_file_that_isnt_utf8_toml_is_a_finding(self):
        for rel, data in [
            ("Cargo.toml", b"\xff[workspace]\n"),
            ("Cargo.toml", b"[workspace\n"),
            ("crates/a/Cargo.toml", b"\xff"),
            ("fuzz/Cargo.toml", b"[package"),
            ("rust-toolchain", b"\xff"),
            (".cargo/config.toml", b"\xff"),
        ]:
            with self.subTest(rel=rel, data=data):
                clean_tree(self.root)
                (self.root / rel).parent.mkdir(parents=True, exist_ok=True)
                (self.root / rel).write_bytes(data)
                for static_only in (False, True):
                    got = unsafe_policy.check(self.root, static_only)
                    self.assertTrue(any(f.startswith(rel + ":") for f in got), got)

    def test_only_listed_crates_have_a_build_script(self):
        lines = [
            ("bench/build.rs", "fn main() {}\n", None),
            ("bench/tools/b.rs", "fn main() {}\n", 'build = "tools/b.rs"'),
            ("bench/src/lib.rs", "", "build = true"),
            ("fuzz/build.rs", "fn main() {}\n", None),
        ]
        for rel, text, key in lines:
            with self.subTest(rel=rel, key=key):
                clean_tree(self.root)
                write(self.root, rel, text)
                name = rel.split("/")[0]
                if key:
                    path = self.root / name / "Cargo.toml"
                    path.write_text(path.read_text().replace("edition =", f"{key}\nedition =", 1))
                for static_only in (False, True):
                    got = unsafe_policy.check(self.root, static_only)
                    self.assertTrue(any(f.startswith(f"{name}/Cargo.toml: only the crates BUILD_SCRIPTS") for f in got), got)
                (self.root / rel).unlink()
        clean_tree(self.root)
        write(self.root, "bench/build.rs", "fn main() {}\n")
        path = self.root / "bench/Cargo.toml"
        path.write_text(path.read_text().replace("edition =", "build = false\nedition =", 1))
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_build_dependencies_are_listed_ones_by_their_own_names(self):
        for extra in [
            '[build-dependencies]\ncc = "1"\n',
            '[build_dependencies]\ncc = "1"\n',
            '[build-dependencies]\nsha2 = { package = "cc", version = "1" }\n',
            "[target.'cfg(unix)'.build-dependencies]\ncc = \"1\"\n",
            "[target.'cfg(unix)'.build_dependencies]\npkg-config = \"1\"\n",
            '[build-dependencies]\ncc = { workspace = true }\n',
            '[build-dependencies]\nsha2 = { workspace = true }\n',
            '[build-dependencies]\nsha2 = { workspace = true, features = ["x"] }\n',
            "build-dependencies = 1\n",
            "target = 1\n",
        ]:
            for name in ["crates/a", "fuzz"]:
                with self.subTest(extra=extra, name=name):
                    clean_tree(self.root)
                    path = self.root / name / "Cargo.toml"
                    top = not extra.startswith("[")  # a key before the first table
                    path.write_text(extra + path.read_text() if top else path.read_text() + "\n" + extra)
                    got = unsafe_policy.check(self.root, True)
                    self.assertTrue(any(f.startswith(f"{name}/Cargo.toml: a build script depends only on") for f in got), got)
        clean_tree(self.root)
        path = self.root / "crates/a/Cargo.toml"
        path.write_text(path.read_text() + '\n[build-dependencies]\nsha2 = "0.11"\nflate2 = { version = "1", package = "flate2" }\n')
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_inherited_build_dependencies_keep_their_own_names(self):
        crate = self.root / "crates/a/Cargo.toml"
        root = self.root / "Cargo.toml"
        for inherited in [
            'sha2 = { package = "cc", version = "1" }\n',
            "brotli = \"1\"\n",
            "sha2 = 1\n",
        ]:
            with self.subTest(inherited):
                clean_tree(self.root)
                root.write_text(root.read_text() + "\n[workspace.dependencies]\n" + inherited)
                crate.write_text(crate.read_text() + '\n[build-dependencies]\nsha2 = { workspace = true }\n')
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith("crates/a/Cargo.toml: a build script depends only on") for f in got), got)
        clean_tree(self.root)
        root.write_text(root.read_text().replace("[workspace]\n", "[workspace]\ndependencies = 1\n", 1))
        crate.write_text(crate.read_text() + '\n[build-dependencies]\nsha2 = "1"\n')
        got = unsafe_policy.check(self.root, True)
        self.assertTrue(any(f.startswith("crates/a/Cargo.toml: a build script depends only on") for f in got), got)
        for inherited in ['sha2 = "0.11"\n', 'sha2 = { version = "0.11", package = "sha2" }\n']:
            with self.subTest(inherited):
                clean_tree(self.root)
                root.write_text(root.read_text() + "\n[workspace.dependencies]\n" + inherited)
                crate.write_text(crate.read_text() + '\n[build-dependencies]\nsha2 = { workspace = true }\n')
                self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_build_scripts_are_the_files_main_pins(self):
        for change in [
            lambda: write(self.root, "crates/a/build.rs", "fn main() { }\n"),
            lambda: (self.root / "crates/a/build.rs").unlink(),
            lambda: write(self.root, "crates/a/build.rs", "fn main() {}\n\n"),
        ]:
            with self.subTest(change):
                clean_tree(self.root)
                change()
                got = unsafe_policy.check(self.root, True)
                self.assertIn(
                    "crates/a/build.rs: a build script's file holds the bytes BUILD_SCRIPT_FILES names; "
                    "a change updates the list too. " + unsafe_policy.POLICY,
                    got,
                )
        for key in ['build = "tools/b.rs"', "build = false", 'build = "src/main.rs"', "build = 1"]:
            with self.subTest(key):
                clean_tree(self.root)
                path = self.root / "crates/a/Cargo.toml"
                path.write_text(path.read_text().replace("edition =", f"{key}\nedition =", 1))
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith("crates/a/Cargo.toml: its build script is build.rs") for f in got), got)
        for key in ['build = "build.rs"', "build = true"]:
            with self.subTest(key):
                clean_tree(self.root)
                path = self.root / "crates/a/Cargo.toml"
                path.write_text(path.read_text().replace("edition =", f"{key}\nedition =", 1))
                self.assertEqual(unsafe_policy.check(self.root, True), [])
        clean_tree(self.root)
        (self.root / "crates/a/build.rs").write_bytes(b"fn main() {}\r\n")
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_a_submodule_stops_the_check(self):
        clean_tree(self.root)
        (self.root / "vendor/x").mkdir(parents=True)
        subprocess.run(
            ["git", "-C", str(self.root), "update-index", "--add", "--cacheinfo",
             "160000," + "1" * 40 + ",vendor/x"],
            check=True,
        )
        got = unsafe_policy.check(self.root, True)
        self.assertEqual(
            got, ["vendor/x: the repo holds no submodules; the check can't read what one holds. " + unsafe_policy.POLICY]
        )

    def test_a_manifest_has_no_project_table(self):
        # Every way a TOML header names the table, bare and with a key.
        names = ["project", " project ", '"project"', "'project'", ' "project" ', "project.metadata"]
        bodies = ["", 'name = "x"\n']
        for extra in [f"[{n}]\n{b}" for n in names for b in bodies]:
            for name in ["crates/a", "fuzz", "."]:
                for static_only in (False, True):
                    with self.subTest(extra=extra, name=name, static_only=static_only):
                        clean_tree(self.root)
                        path = self.root / name / "Cargo.toml"
                        path.write_text(path.read_text() + "\n" + extra)
                        rel = "Cargo.toml" if name == "." else f"{name}/Cargo.toml"
                        got = unsafe_policy.check(self.root, static_only)
                        self.assertIn(
                            f"{rel}: a manifest names its package in [package], not [project]. "
                            + unsafe_policy.POLICY,
                            got,
                        )

    def test_a_manifest_sets_no_cargo_features(self):
        for line in ['cargo-features = ["x"]', 'cargo-features = []', '"cargo-features" = ["x"]']:
            for name in ["crates/a", "fuzz", "."]:
                for static_only in (False, True):
                    with self.subTest(line=line, name=name, static_only=static_only):
                        clean_tree(self.root)
                        path = self.root / name / "Cargo.toml"
                        path.write_text(line + "\n" + path.read_text())
                        rel = "Cargo.toml" if name == "." else f"{name}/Cargo.toml"
                        got = unsafe_policy.check(self.root, static_only)
                        self.assertIn(f"{rel}: a manifest sets no cargo-features. " + unsafe_policy.POLICY, got)

    def test_build_dependencies_come_from_crates_io(self):
        for spec in [
            '{ path = "../sha2" }',
            '{ version = "1", path = "../sha2" }',
            '{ git = "https://example.invalid/sha2" }',
            '{ version = "1", registry = "x" }',
            '{ version = "1", registry-index = "https://example.invalid" }',
            '{ version = "1", branch = "x" }',
        ]:
            with self.subTest(spec=spec):
                clean_tree(self.root)
                path = self.root / "crates/a/Cargo.toml"
                path.write_text(path.read_text() + f"\n[build-dependencies]\nsha2 = {spec}\n")
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith("crates/a/Cargo.toml: a build script depends only on") for f in got), got)
                clean_tree(self.root)
                root = self.root / "Cargo.toml"
                root.write_text(root.read_text() + f"\n[workspace.dependencies]\nsha2 = {spec}\n")
                path.write_text(path.read_text() + "\n[build-dependencies]\nsha2 = { workspace = true }\n")
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith("crates/a/Cargo.toml: a build script depends only on") for f in got), got)
        for source in ["", 'source = "git+https://example.invalid/sha2#0"\n', 'source = "registry+https://example.invalid"\n']:
            with self.subTest(source=source):
                clean_tree(self.root)
                write(self.root, "Cargo.lock", f'version = 4\n[[package]]\nname = "sha2"\nversion = "1.0.0"\n{source}')
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith("Cargo.lock: sha2 comes from") and "come from crates.io" in f for f in got), got)
        clean_tree(self.root)
        write(
            self.root,
            "Cargo.lock",
            'version = 4\n[[package]]\nname = "sha2"\nversion = "1.0.0"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            '[[package]]\nname = "a"\nversion = "0.0.0"\n',
        )
        path = self.root / "crates/a/Cargo.toml"
        path.write_text(
            path.read_text()
            + '\n[build-dependencies]\nsha2 = { version = "1", default-features = false, features = ["x"], optional = true }\n'
        )
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_the_repo_holds_nothing_under_a_target_folder(self):
        for rel in ["crates/a/target/debug/x.d", "Target/x.txt", "fuzz/TARGET/y"]:
            with self.subTest(rel):
                clean_tree(self.root)
                write(self.root, rel, "x\n")
                got = unsafe_policy.check(self.root, True)
                self.assertIn(f"{rel}: the repo holds nothing under a folder named target. " + unsafe_policy.POLICY, got)
                (self.root / rel).unlink()
        clean_tree(self.root)
        write(self.root, "crates/a/src/target.rs", "")
        write(self.root, "docs/targets/x.md", "")
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_a_package_sets_no_links_key(self):
        for name in ["crates/a", "crates/store", "fuzz"]:
            with self.subTest(name):
                clean_tree(self.root)
                path = self.root / name / "Cargo.toml"
                path.write_text(path.read_text().replace("edition =", 'links = "x"\nedition =', 1))
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith(f"{name}/Cargo.toml: a package sets no `links` key") for f in got), got)

    def test_no_file_names_another_kind_of_build_script_line(self):
        for rel, data in [
            ("crates/a/build.rs", b'fn main() { println!("cargo:rustc-link-lib=x"); }\n'),
            ("crates/a/src/lib.rs", b'const S: &str = "cargo::rustc-link-search=x";\n'),
            ("bench/src/lib.rs", b"// cargo:RUSTC_FLAGS=x\n"),
            ("crates/a/src/x.rs", b'const S: &str = "rustc-cdylib-link-arg";\n'),
            ("crates/a/src/y.rs", b"\xff rustc-link-arg-bins\n"),
            ("crates/a/assets/lines.txt", b"cargo:rustc-bin-link-arg=x\n"),
        ]:
            with self.subTest(rel):
                clean_tree(self.root)
                (self.root / rel).parent.mkdir(parents=True, exist_ok=True)
                (self.root / rel).write_bytes(data)
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith(f"{rel}:1: a build script prints only") for f in got), got)
                (self.root / rel).unlink()
        clean_tree(self.root)
        write(self.root, "crates/a/src/lib.rs", "// x\n\n// cargo:rustc-link-lib=x\n")
        self.assertTrue(any(f.startswith("crates/a/src/lib.rs:3: a build script") for f in unsafe_policy.check(self.root, True)))
        clean_tree(self.root)
        write(self.root, "docs/notes.txt", "cargo:rustc-link-lib=x\n")
        write(self.root, "crates/a/src/lib.rs", 'const S: &str = "cargo:rustc-env=A=b";\n')
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_no_file_sets_build_flags_through_the_environment(self):
        for rel, text in [
            (".github/workflows/x.yml", pieces("env:\n  R@USTFLAGS: -C@linker=x\n")),
            (".github/workflows/x.yml", pieces("env:\n  C@ARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_L@INKER: x\n")),
            (".github/workflows/x.yml", pieces("    env:\n      C@C: c@lang\n")),
            (".github/workflows/x.yml", pieces("  - run: echo \"R@USTC_WRAPPER=w\" >> $G@ITHUB_ENV\n")),
            ("tools/b.sh", pieces("export C@ARGO_ENCODED_R@USTFLAGS\n")),
            ("tools/b.sh", pieces("R@USTDOCFLAGS='-C@link-a@rg=x' c@argo doc\n")),
            ("tools/b.ps1", pieces("$env:C@ARGO_BUILD_R@USTC_WORKSPACE_WRAPPER = 'w'\n")),
            ("tools/b.cmd", pieces("set C@FLAGS_x86_64_unknown_linux_gnu=-O2\n")),
            ("packaging/Dockerfile", pieces("ENV R@USTC_L@INKER x\n")),
            ("packaging/Dockerfile", pieces("A@RG TARGET_C@C\n")),
            ("tools/b.py", pieces("os.environ['C@ARGO_BUILD_R@USTFLAGS'] = 'x'\n")),
            ("tools/b.py", "subprocess.run(c, env={\"LDFLAGS\": \"x\"})\n"),
            ("web/x.json", pieces('{"C@ARGO_HOST_L@INKER": "x"}\n')),
            ("README.md", pieces("R@USTFLAGS=-C@linker=x c@argo build\n")),
            ("crates/a/src/lib.rs", pieces('fn f(c: &mut Command) { c.env("R@USTC", "x"); }\n')),
            ("crates/a/src/lib.rs", pieces('fn f() { std::env::set_var("A@R", "x"); }\n')),
            ("crates/a/src/lib.rs", pieces('fn f(m: &mut M) { m.insert("C@XXFLAGS", "x"); }\n')),
        ]:
            with self.subTest(rel=rel, text=text):
                clean_tree(self.root)
                write(self.root, rel, text)
                got = unsafe_policy.check(self.root, True)
                no = text[: text.index(next(n for n in text.split() if any(k in n for k in ("FLAGS", "RUSTC", "LINKER", "CC", "AR"))))].count("\n") + 1
                self.assertTrue(any(f.startswith(f"{rel}:{no}: no file sets rustc's") for f in got), got)
                (self.root / rel).unlink()
        clean_tree(self.root)
        write(self.root, "docs/build.md", pieces("Set `R@USTFLAGS=-Ctarget-cpu=native` for speed.\n"))
        write(self.root, "crates/a/src/k.rs", pieces("pub const A@R: u8 = 1;\npub const C@C: [u8; 2] = [1, 2];\npub fn f(x: u8) -> u8 { match x { A@R => 1, _ => 0 } }\n"))
        write(self.root, "web/x.js", "const g = CC => CC + 1;\nconst h = { CC_UNUSED: 1 };\n")
        write(self.root, "README.md", "Licensed CC BY 4.0. RUSTC_BOOTSTRAP is never set. if RUSTC == x\n")
        write(self.root, "crates/a/src/lib.rs", 'pub fn f() -> Option<String> { std::env::var("RUSTC").ok() }\n'
              'const T: [(&str, u8); 1] = [("CC", 1)];\n')
        (self.root / "x.png").write_bytes(pieces(b"\x89PNG\0 R@USTFLAGS=x"))
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_no_file_sets_build_variables_in_any_case_or_passes_cargo_a_config(self):
        for rel, text in [
            ("tools/b.ps1", pieces("$env:r@ustflags = '-C@linker=x'\n")),
            ("tools/b.ps1", pieces("Set-Item -P@ath env:R@USTFLAGS -Value x\n")),
            ("tools/b.cmd", pieces("set r@ustflags=-C@linker=x\n")),
            ("tools/b.cmd", pieces("setx C@C x\n")),
            ("tools/b.py", pieces("os.environ['r@ustc'] = 'x'\n")),
            ("tools/b.py", pieces("os.environ.setdefault('C@c', 'x')\n")),
            ("tools/b.mjs", pieces("process.env.c@c = 'x';\n")),
            (".github/workflows/x.yml", "    rustflags: -Clinker=x\n"),
            (".github/workflows/x.yml", "  env: { a: 1, rustflags: -Clinker=x }\n"),
            (".github/workflows/x.yml", pieces("  - run: echo \"r@ustc=x\" >> $G@ITHUB_ENV\n")),
            (".github/workflows/x.yml", pieces("  - run: printf '%s=%s' R@ustc_Wrapper w >> \"$G@ITHUB_ENV\"\n")),
            (".github/workflows/x.yml", pieces("  - run: echo c@c >> $G@ITHUB_P@ATH\n")),
            (".github/workflows/x.yml", pieces("  - run: c@argo build --config 'target.x.l@inker=\"y\"'\n")),
            (".github/workflows/x.yml", pieces("  - run: c@argo +stable -Z config-include build\n")),
            ("tools/b.sh", pieces("c@argo r@ustc --release -- -C@linker=x\n")),
            ("tools/b.sh", pieces("c@argo r@ustc --release \\\n  -- -C l@ink-a@rg=x\n")),
            ("tools/b.ps1", pieces("c@argo r@ustdoc `\n  -- -L x\n")),
            ("tools/b.sh", pieces("c@argo-zigbuild r@ustc -p x -- -C incremental=x\n")),
            ("docs/soak/tools/x.py", "subprocess.run(c, env={\"RUSTFLAGS\": \"x\"})\n"),
            ("docs/soak/tools/x.ps1", pieces("$env:C@ARGO_HOME = 'x'\n")),
            ("tools/b.sh", pieces("export R@USTUP_HOME=x\n")),
            ("tools/b.sh", pieces("R@USTC_BOOTSTRAP=1 c@argo build\n")),
        ]:
            with self.subTest(rel=rel, text=text):
                clean_tree(self.root)
                write(self.root, rel, text)
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith(f"{rel}:1: no file sets rustc's") for f in got), got)
                (self.root / rel).unlink()
        for data in [pieces(b"\x89PNG\0\n$env:R@USTFLAGS = 'x'\n"), pieces(b"\0\nset C@C=x\n")]:
            with self.subTest(data=data):
                clean_tree(self.root)
                (self.root / "x.png").write_bytes(data)
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith("x.png:2: no file sets rustc's") for f in got), got)
                (self.root / "x.png").unlink()
        clean_tree(self.root)
        write(self.root, "tools/b.ps1", "$h = $env:CARGO_HOME\nif ($env:CC -eq 'x') {}\n$t = @{ rustc = '1' }\n")
        write(self.root, "tools/b.sh", pieces("c@argo-zigbuild r@ustc -p x -- -C strip=none\ncargo r@ustc -p x\ncargo build -- --config\n"))
        write(self.root, "web/x.json", pieces('{"r@ustc": "1.80", "c@c": "x"}\n'))
        write(self.root, "web/x.ts", "const RustDoc = 1;\nconst g = (env) => env.cc=> 1;\n")
        write(self.root, ".github/workflows/x.yml", pieces("  - run: echo \"$dir/bin\" >> \"$G@ITHUB_P@ATH\"\n"))
        write(self.root, "docs/notes.md", pieces("$env:R@USTFLAGS = 'x'\ncargo build --config x\n"))
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_target_folders_incremental_builds_and_more_toolchain_variables(self):
        for rel, text in [
            ("tools/b.sh", pieces("export C@ARGO_TARGET_DIR=x\n")),
            ("tools/b.sh", pieces("C@ARGO_BUILD_BUILD_DIR=x c@argo build\n")),
            ("tools/b.sh", pieces("C@ARGO_INCREMENTAL=1 c@argo build\n")),
            ("tools/b.sh", pieces("C@ARGO_INCREMENTAL=0 C@ARGO_INCREMENTAL=1 c@argo build\n")),
            (".github/workflows/x.yml", pieces("    C@ARGO_PROFILE_DEV_INCREMENTAL: true\n")),
            ("tools/b.py", "env = {\"cargo_incremental\": \"1\"}\n"),
            ("tools/Dockerfile", pieces("RUN C@ARGO_TARGET_DIR=assets/t c@argo build\n")),
            ("tools/b.sh", pieces("c@argo build --target-dir assets\n")),
            ("tools/b.sh", pieces("export r@ustflags=x\n")),
            ("tools/b.sh", pieces("declare -x R@ustflags=x\n")),
            ("tools/b.sh", pieces("typeset -gx A=1 r@ustflags\n")),
            ("tools/b.py", "d = {\"Rustflags\": \"x\"}\n"),
            ("tools/b.sh", pieces("export L@D_PRELOAD=x\n")),
            ("tools/b.sh", pieces("L@IBRARY_PATH=x c@argo build\n")),
            ("tools/b.sh", pieces("C@OMPILER_PATH=x c@argo build\n")),
            ("tools/b.sh", pieces("export L@INK=x\n")),
            ("tools/b.ps1", pieces("$env:C@L = 'x'\n")),
            ("tools/b.cmd", pieces("setx _@LINK_ x\n")),
            ("tools/Dockerfile", pieces("ENV _@CL_=x\n")),
            (".github/workflows/x.yml", "    LINK: x\n"),
            (".github/workflows/x.yml", pieces("  - run: echo \"C@L=x\" >> $G@ITHUB_ENV\n")),
        ]:
            with self.subTest(rel=rel, text=text):
                clean_tree(self.root)
                write(self.root, rel, text)
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith(f"{rel}:1: no file sets rustc's") for f in got), got)
                (self.root / rel).unlink()
        rel = ".github/workflows/x.yml"
        clean_tree(self.root)
        write(self.root, rel, pieces("steps:\n  - run: >\n      c@argo build\n      --config x\n"))
        got = unsafe_policy.check(self.root, True)
        self.assertTrue(any(f.startswith(f"{rel}:3: no file sets rustc's") for f in got), got)
        (self.root / rel).unlink()
        for rel in ["tools/b.sh", "tools/b", ".github/x.bin", "tools/Dockerfile"]:
            with self.subTest(rel=rel):
                clean_tree(self.root)
                (self.root / rel).parent.mkdir(parents=True, exist_ok=True)
                (self.root / rel).write_bytes((b"#!/bin/sh\n" if rel == "tools/b" else b"\n") + b"\0RUSTFLAGS=x\n")
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith(f"{rel}:2: no file sets rustc's") for f in got), got)
                (self.root / rel).unlink()
        clean_tree(self.root)
        write(self.root, "tools/b.sh", "CARGO_INCREMENTAL=0 cargo build\nLD_LIBRARY_PATH=x\nexport link=x\n")
        write(self.root, "tools/c.sh", "steps\ncargo build \\\n  -- --config x\n")
        write(self.root, ".github/workflows/x.yml", (
            pieces("env:\n  C@ARGO_INCREMENTAL: 0\n  C@ARGO_PROFILE_DEV_INCREMENTAL: 'false'\n")
            + pieces("l@inks:\n  l@ink: x\nsteps:\n  - run: |\n      c@argo build\n      echo --config x\n")
        ))
        write(self.root, "tools/b.py", (
            'env = {"CARGO_INCREMENTAL": "0", "CARGO_TARGET_DIR": str(repo / "target" / "cargo")}\n'
            'd = {"rustc": "x", "rustdoc": "y"}\n'
        ))
        write(self.root, "tools/Dockerfile", "RUN CARGO_TARGET_DIR=/tmp/zz cargo install x\n")
        write(self.root, "web/x.ts", pieces("export interface R@ustDoc {}\nexport const C@c = 1;\n"))
        write(self.root, "docs/notes.md", "LINK and CL\n")
        (self.root / "x.png").write_bytes(b"\x89PNG\0\nRUSTFLAGS=x\nexport LINK=x\n")
        self.assertEqual(unsafe_policy.check(self.root, True), [])
        (self.root / "x.png").unlink()

    def test_scripts_and_github_files_are_utf8(self):
        for rel in [".github/workflows/x.yml", ".github/x.txt", "tools/b.ps1", "tools/b.cmd", "tools/b.py"]:
            for enc in ["utf-16", "utf-32", "utf-16-be"]:
                with self.subTest(rel=rel, enc=enc):
                    clean_tree(self.root)
                    (self.root / rel).parent.mkdir(parents=True, exist_ok=True)
                    (self.root / rel).write_bytes(("\ufeff" if enc.endswith("be") else "").encode(enc) + "x\n".encode(enc))
                    got = unsafe_policy.check(self.root, True)
                    self.assertIn(f"{rel}: scripts, and the files under .github/, are UTF-8. " + unsafe_policy.POLICY, got)
                    (self.root / rel).unlink()
        clean_tree(self.root)
        (self.root / "docs/notes.txt").write_bytes("x\n".encode("utf-16"))
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_no_file_is_named_as_a_toolchain_tool(self):
        for tool in TOOLS:
            for suffix in ["", ".exe", ".cmd", ".bat", ".ps1"]:
                for name in cases(tool + suffix)[:2]:
                    with self.subTest(name=name):
                        clean_tree(self.root)
                        write(self.root, f"tools/bin/{name}", "#!/bin/sh\n")
                        got = unsafe_policy.check(self.root, True)
                        self.assertIn(
                            f"tools/bin/{name}: no file in the repo is named after a toolchain tool. "
                            + unsafe_policy.POLICY,
                            got,
                        )
                        (self.root / f"tools/bin/{name}").unlink()
        clean_tree(self.root)
        for name in ["cargo-deny.toml", "links.md", "clang-format.txt", "cc.md", "gitignore"]:
            write(self.root, f"docs/{name}", "x\n")
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_compiled_code_is_found_by_its_first_bytes(self):
        for magic in unsafe_policy.COMPILED_MAGIC:
            with self.subTest(magic=magic):
                clean_tree(self.root)
                (self.root / "assets").mkdir(exist_ok=True)
                (self.root / "assets/blob").write_bytes(magic + b"\0\0\0\0rest")
                got = unsafe_policy.check(self.root, True)
                self.assertIn(
                    "assets/blob: the repo holds no compiled code (crates, objects, libraries). " + unsafe_policy.POLICY,
                    got,
                )
                (self.root / "assets/blob").unlink()

    def test_path_findings_name_the_line(self):
        clean_tree(self.root)
        write(self.root, "tools/b.sh", "set -e\nPATH=bin:$PATH\n")
        got = unsafe_policy.check(self.root, True)
        self.assertEqual(got, [
            "tools/b.sh:2: no file puts the workspace, the working folder or a relative folder on PATH, "
            "or writes one to GITHUB_PATH. " + unsafe_policy.POLICY
        ])

    def test_no_link_attribute_adds_a_native_library(self):
        rel = "crates/a/src/lib.rs"
        for text in [
            '#[link(name = "x")]\nextern "C" {}\n',
            '#[link(kind = "static", name = "x")]\nunsafe extern "C" {}\n',
            '#![link(name = "x")]\n',
            '#[cfg_attr(all(), link(name = "x"))]\nextern "C" {}\n',
            "#[ link ]\nextern {}\n",
            "#[cfg_attr(all(), link)]\nextern {}\n",
            'macro_rules! m { ($m:meta) => { #[$m] extern "C" {} } }\nm!(link(name = "x"));\n',
        ]:
            with self.subTest(text):
                write(self.root, rel, text)
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith(f"{rel}:") and "no `link` attribute" in f for f in got), got)
        write(
            self.root,
            rel,
            "pub fn link(n: u8) -> u8 { n }\npub fn g() -> u8 { let link = 1; link + self::link(2) + link(3) }\n"
            '#[link_name = "x"]\npub fn h() {}\nconst S: &str = "#[link(name = \\"x\\")]";\n// #[link(name = "x")]\n',
        )
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_static_only_never_runs_cargo(self):
        calls = []
        self.enterContext(mock.patch.object(unsafe_policy, "metadata", lambda *a: calls.append(a)))
        self.assertEqual(unsafe_policy.check(self.root, static_only=True), [])
        write(self.root, "crates/a/src/lib.rs", "unsafe fn f() {}\n")
        got = unsafe_policy.check(self.root, static_only=True)
        self.assertTrue(any("crates/a/src/lib.rs: 1 `unsafe` keywords" in f for f in got), got)
        self.assertFalse(any("cargo metadata" in f for f in got), got)
        self.assertEqual(calls, [])
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(unsafe_policy.main(["x", "--static-only", str(self.root)]), 1)
        self.assertEqual(calls, [])

    def test_a_proc_macro_crate_fails(self):
        for rel in ["crates/a", "fuzz"]:
            for lib in [
                "proc-macro = true",
                "proc_macro = true",
                'crate-type = ["proc-macro"]',
                'crate_type = ["rlib", "proc-macro"]',
                'crate-type = "proc-macro"',
                "crate-type = 1",
            ]:
                for static_only in (False, True):
                    with self.subTest(rel=rel, lib=lib, static_only=static_only):
                        clean_tree(self.root)
                        write(self.root, f"{rel}/src/lib.rs", "")
                        path = self.root / rel / "Cargo.toml"
                        path.write_text(path.read_text() + f"\n[lib]\n{lib}\n")
                        got = unsafe_policy.check(self.root, static_only)
                        self.assertTrue(any(f.startswith(f"{rel}/Cargo.toml: the workspace has no proc-macro crates") for f in got), got)
        clean_tree(self.root)
        path = self.root / "crates/a/Cargo.toml"
        path.write_text(path.read_text() + '\n[lib]\ncrate-type = ["rlib"]\n')
        self.assertEqual(unsafe_policy.check(self.root, True), [])

    def test_every_package_is_a_member(self):
        write(self.root, "tools/evil/Cargo.toml", package("evil", "") + '\n[lib]\npath = "lib.txt"\n')
        write(self.root, "tools/evil/lib.txt", "")
        path = self.root / "crates/a/Cargo.toml"
        path.write_text(path.read_text() + '\n[dependencies]\nevil = { path = "../../tools/evil" }\n')
        self.assertFails("tools/evil/Cargo.toml: every package is a workspace member")
        self.assertFails("cargo metadata wasn't run")
        manifest = self.root / "Cargo.toml"
        manifest.write_text(manifest.read_text().replace('exclude = ["fuzz"]', 'exclude = ["fuzz", "x"]'))
        self.assertFails('Cargo.toml: [workspace] exclude must be ["fuzz"]')

    def test_dependencies_come_from_crates_io_or_the_workspace(self):
        for rel, text, needle in [
            ("crates/a/Cargo.toml", package("a") + '\n[patch.crates-io]\nx = { path = "../x" }\n',
             "a manifest can't patch or replace"),
            ("Cargo.toml", None, "a manifest can't patch or replace"),
            ("fuzz/Cargo.toml", None, "fuzz/'s [workspace] table stays empty"),
            (".cargo/config.toml", '[patch.crates-io]\nx = { path = "x" }\n', "a Cargo config sets only"),
            (".cargo/config.toml", '[source.vendored]\ndirectory = "v"\n', "a Cargo config sets only"),
            ("Cargo.lock", 'version = 4\n[[package]]\nname = "x"\nversion = "1.0.0"\nsource = "git+file:///x"\n',
             "x comes from git+file:///x"),
            ("vendor/x.rlib", "", "the repo holds no compiled code"),
        ]:
            with self.subTest(rel=rel, needle=needle):
                clean_tree(self.root)
                (self.root / ".cargo/config.toml").unlink(missing_ok=True)
                (self.root / "Cargo.lock").unlink(missing_ok=True)
                if text is None:
                    path = self.root / rel
                    extra = '\n[workspace]\nmembers = ["x"]\n' if rel.startswith("fuzz") else '\n[replace]\n"x:1.0.0" = { path = "x" }\n'
                    text = path.read_text() + extra
                write(self.root, rel, text)
                self.assertFails(f"{rel}: {needle}")
        clean_tree(self.root)
        (self.root / ".cargo/config.toml").unlink(missing_ok=True)
        (self.root / "vendor/x.rlib").unlink()
        lock = 'version = 4\n[[package]]\nname = "a"\nversion = "0.0.0"\n[[package]]\nname = "x"\nversion = "1.0.0"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n'
        write(self.root, "Cargo.lock", lock)
        self.assertEqual(self.findings(), [])
        (self.root / "Cargo.lock").unlink()

    def test_toolchain_files_name_only_a_channel_and_parts(self):
        write(self.root, "rust-toolchain.toml", '[toolchain]\nchannel = "stable"\ncomponents = ["clippy"]\n')
        self.assertEqual(self.findings(), [])
        write(self.root, "rust-toolchain.toml", '[toolchain]\nchannel = "1.91.1"\n')
        self.assertEqual(self.findings(), [])
        for channel in ["1.74", "1.74.0", "2.0"]:
            write(self.root, "rust-toolchain.toml", f'[toolchain]\nchannel = "{channel}"\n')
            self.assertEqual(unsafe_policy.check(self.root, static_only=True), [], channel)
        for rel, text in [
            ("rust-toolchain.toml", '[toolchain]\nchannel = "1.73.0"\n'),
            ("rust-toolchain", "1.70\n"),
            ("rust-toolchain.toml", '[toolchain]\npath = "/opt/x"\n'),
            ("Rust-Toolchain.TOML", '[toolchain]\nchannel = "stable"\n[other]\n'),
            ("rust-toolchain", "/opt/x\n"),
            ("rust-toolchain", "nightly\n"),
            ("rust-toolchain.toml", '[toolchain]\nchannel = "nightly-2026-01-01"\n'),
        ]:
            with self.subTest(rel):
                for old in ["rust-toolchain.toml", "Rust-Toolchain.TOML", "rust-toolchain"]:
                    (self.root / old).unlink(missing_ok=True)
                write(self.root, rel, text)
                self.assertFails(f"{rel}: a toolchain file")

    def test_cargo_runs_only_after_the_static_checks_pass(self):
        real = unsafe_policy.metadata
        calls = []
        self.enterContext(
            mock.patch.object(unsafe_policy, "metadata", lambda *a: calls.append(a) or real(*a))
        )
        self.assertEqual(self.findings(), [])
        self.assertTrue(calls)
        for rel, text in [
            ("rust-toolchain.toml", '[toolchain]\npath = "/opt/x"\n'),
            (".cargo/config.toml", '[build]\nrustc = "x"\n'),
        ]:
            with self.subTest(rel):
                calls.clear()
                write(self.root, rel, text)
                self.assertFails("cargo metadata wasn't run")
                self.assertEqual(calls, [])
                (self.root / rel).unlink()

    def test_path_attributes_and_mods_stay_out_of_macros(self):
        write(self.root, "crates/a/src/lib.rs", 'macro_rules! m { () => { #[path = "x.rs"] mod x; } }\n')
        self.assertFails("crates/a/src/lib.rs:1: a #[path] attribute can't sit in a macro body")
        write(self.root, "crates/a/src/lib.rs", 'def!(() => { #[cfg_attr(all(), path = "x.rs")] mod x; });\n')
        self.assertFails("crates/a/src/lib.rs:1: a #[path] attribute can't sit in a macro body")
        write(self.root, "crates/a/src/lib.rs", '#[doc(alias = "x")]\nm!(#[utoipa::path(path = "/x")] fn f() {});\n')
        self.assertEqual(self.findings(), [])
        inline = "a `mod` in a macro body or a macro call's arguments must be inline"
        for rel in ["crates/a/src/lib.rs", "crates/winfs/src/lib.rs"]:
            for text in [
                "macro_rules! m { ($($a:tt)*) => { #[$($a)*] mod x; } }\n",
                "macro_rules! m { ($k:ident, $v:tt, $n:ident) => { #[$k = $v] mod $n; } }\n",
                'a::m!(path, "x.txt", mod, x);\n',
                "m!(pub mod x;);\n",
            ]:
                with self.subTest(rel=rel, text=text):
                    write(self.root, rel, text)
                    self.assertFails(f"{rel}:1: {inline}")
            write(self.root, rel, "")
        write(self.root, "crates/winfs/src/x.rs", "")
        text = "mod x;\nmacro_rules! m { ($n:ident) => { pub mod $n { pub mod y {} } }; }\nm!(z);\n"
        write(self.root, "crates/winfs/src/lib.rs", text + "fn f() { let path = 1; assert!(path == 1); }\n")
        self.assertEqual(self.findings(), [])

    def test_path_attributes_name_checked_rust_files(self):
        write(self.root, "crates/a/src/x.rs", "")
        write(self.root, "crates/b/Cargo.toml", package("b"))
        write(self.root, "crates/b/src/lib.rs", "")
        write(self.root, "docs/x.txt", "")
        write(self.root, "crates/a/src/lib.rs", '#[path = "x.rs"]\nmod x;\n#[path = "../../b/src/lib.rs"]\nmod b;\n')
        self.assertEqual(self.findings(), [])
        for text in ['#[path = "../../../docs/x.txt"]\nmod x;\n', '#[cfg_attr(all(), path = "missing.rs")]\nmod x;\n',
                     '#[path = concat!("x", ".rs")]\nmod x;\n']:
            with self.subTest(text):
                write(self.root, "crates/a/src/lib.rs", text)
                self.assertFails("crates/a/src/lib.rs:1: a #[path] must be a plain string naming a checked .rs file")

    def test_a_shebang_line_fails_and_a_byte_order_mark_is_skipped(self):
        for text in ['#!"\nfn f() {}\n', "#!/usr/bin/env run\nfn main() {}\n", '\ufeff#! x\nfn f() {}\n',
                     '---\n"\n---\nfn f() {}\n', '\n  ---cargo\n---\nfn f() {}\n',
                     "#!\u00a0[] x\nfn f() {}\n", "#!\u3000[]\nfn f() {}\n"]:
            with self.subTest(text):
                write(self.root, "crates/a/src/lib.rs", text)
                self.assertFails("crates/a/src/lib.rs:1: a Rust file can't start with `#!`")
        write(self.root, "crates/a/src/lib.rs", "\ufeff#![doc = \"x\"]\n#! [allow(dead_code)]\nfn f() {}\n")
        self.assertEqual(self.findings(), [])
        write(self.root, "crates/a/src/lib.rs", "\ufeffunsafe fn f() {}\n")
        self.assertFails("crates/a/src/lib.rs: 1 `unsafe` keywords")
        write(self.root, "crates/a/src/lib.rs", "#!\u200e[allow(dead_code)]\nfn f() {}\n")
        self.assertEqual(self.findings(), [])

    def test_feature_gates_fail(self):
        write(
            self.root,
            "crates/a/src/lib.rs",
            "#![feature(x)]\n#! [ feature(y)]\n#![cfg_attr(all(), feature(z))]\n#![cfg_attr(test, allow(dead_code))]\n",
        )
        got = self.findings()
        self.assertFalse(any("crates/a/src/lib.rs:4:" in f for f in got), got)
        for no in (1, 2, 3):
            self.assertTrue(any(f"crates/a/src/lib.rs:{no}: the workspace builds on stable Rust" in f for f in got), got)

    def test_rust_reads_line_endings_and_whitespace_as_rustc_does(self):
        rel = "crates/a/src/lib.rs"
        (self.root / rel).write_bytes(b"// note\r/*\nunsafe fn f() {}\n// */\n")
        self.assertFails(f"{rel}: 1 `unsafe` keywords")
        (self.root / rel).write_bytes(b"// note\r\nfn f() {}\r\n")
        self.assertEqual(self.findings(), [])
        write(self.root, "crates/a/src/x.txt", "")
        write(self.root, rel, '#\u200e[path = "x.txt"]\nmod x;\n')
        self.assertFails(f"{rel}:1: a #[path] must be a plain string naming a checked .rs file")
        (self.root / rel).write_bytes(b"fn f() {}\xff\n")
        self.assertFails(f"{rel}: not UTF-8")
        write(self.root, rel, "#[allow(dead_code)\nfn f() {}\n")
        self.findings()  # an unclosed attribute is read to the end of the file

    def test_every_package_and_target_uses_edition_2021_or_later(self):
        path = self.root / "crates/a/Cargo.toml"
        for old, new in [('edition = "2024"', 'edition = "2018"'), ('edition = "2024"\n', ""),
                         ('[lints]', '[lib]\nedition = "2015"\n\n[lints]')]:
            with self.subTest(new):
                clean_tree(self.root)
                path.write_text(path.read_text().replace(old, new, 1))
                self.assertFails("crates/a/Cargo.toml: every package and target uses edition 2021 or later")

    def test_the_include_macro_is_only_called_directly(self):
        forwarded = "`include` (the macro, or an identifier with that name) is named only as a direct call"
        for text in [
            "macro_rules! inc { ($p:literal) => { include!($p) }; }\n",
            "macro_rules! inc ( ($p:literal) => { ::core::include!($p) } );\n",
            "pub use core::include;\n",
            "pub use core::include as inc;\n",
            "call!(include, \"x.md\");\n",
            "def!(() => { include!(\"x.md\"); });\n",
            "fn f(include: bool) {}\n",
        ]:
            with self.subTest(text):
                write(self.root, "crates/a/src/lib.rs", text)
                self.assertFails(f"crates/a/src/lib.rs:1: {forwarded}")
        literal = "include! takes a plain string naming a checked .rs file"
        write(self.root, "crates/a/src/x.rs", "")
        write(self.root, "docs/x.txt", "")
        write(self.root, "crates/a/src/lib.rs", 'include!("x.rs");\n')
        self.assertEqual(self.findings(), [])
        generated = 'include!(concat!(env!("OUT_DIR"), "/x.rs"));\n'
        for text in ['include!("../../../docs/x.txt");\n', 'include!("missing.rs");\n', generated,
                     'include!(concat!("x", ".rs"));\n', "include! { r\"x.rs\" }\n"]:
            with self.subTest(text):
                write(self.root, "crates/a/src/lib.rs", text)
                self.assertFails(f"crates/a/src/lib.rs:1: {literal}")
        write(self.root, "crates/a/src/lib.rs", "")
        self.enterContext(mock.patch.object(unsafe_policy, "GENERATED_INCLUDES", {"crates/a/src/lib.rs"}))
        write(self.root, "crates/a/src/lib.rs", generated)
        self.assertEqual(self.findings(), [])

    def test_an_exception_crate_has_no_build_script(self):
        write(self.root, "crates/winfs/build.rs", "fn main() {}\n")
        self.assertFails("crates/winfs/Cargo.toml: an exception crate builds only the files cargo finds")
        text = package("winfs", EXCEPTION_LINTS).replace('version = "0.0.0"\n', 'version = "0.0.0"\nbuild = false\n')
        write(self.root, "crates/winfs/Cargo.toml", text)
        self.assertEqual(self.findings(), [])

    def test_an_ignored_rust_file_in_an_exception_crate_fails(self):
        write(self.root, ".gitignore", "/target\n/fuzz/target\n/node_modules/\ngen.rs\n")
        write(self.root, "crates/winfs/src/gen.rs", "")
        self.assertFails("crates/winfs/src/gen.rs: a .rs file git ignores, in an exception crate")

    def test_an_exception_crates_mods_resolve_to_checked_files(self):
        bad = "an exception crate's `mod` must be"
        write(self.root, "crates/winfs/src/here.rs", "")
        write(self.root, "crates/winfs/src/a/b.rs", "")
        write(self.root, "crates/winfs/src/foo.rs", "mod bar;\n")
        write(self.root, "crates/winfs/src/foo/bar.rs", "")
        write(self.root, "crates/winfs/tests/t.rs", "mod support;\n")
        write(self.root, "crates/winfs/tests/support/mod.rs", "")
        write(self.root, "crates/winfs/src/lib.rs", "mod here;\npub(crate) mod foo;\nmod a {\n    mod b;\n}\nmod tests {}\n")
        self.assertEqual(self.findings(), [])
        write(self.root, ".gitignore", "/target\n/fuzz/target\n/node_modules/\nhidden.rs\n")
        write(self.root, "crates/winfs/src/hidden.rs", "")
        for text, line in [
            ("mod missing;\n", 1),
            ("mod hidden;\n", 1),
            ("mod a {\n    mod c;\n}\n", 2),
            ('#[path = "a"]\nmod a {\n    mod b;\n}\n', 3),
        ]:
            with self.subTest(text):
                write(self.root, "crates/winfs/src/lib.rs", text)
                self.assertFails(f"crates/winfs/src/lib.rs:{line}: {bad}")
        write(self.root, ".gitignore", "/target\n/fuzz/target\n/node_modules/\nhidden.rs\nmod.rs\n")
        write(self.root, "crates/winfs/src/here/mod.rs", "")  # ignored, beside the checked here.rs
        write(self.root, "crates/winfs/src/lib.rs", "mod here;\n")
        self.assertFails(f"crates/winfs/src/lib.rs:1: {bad}")
        (self.root / "crates/winfs/src/here/mod.rs").unlink()
        write(self.root, "crates/winfs/src/lib.rs", "")
        write(self.root, "crates/winfs/src/foo.rs", "mod here;\n")  # src/foo/here.rs, not src/here.rs
        self.assertFails(f"crates/winfs/src/foo.rs:1: {bad}")

    def test_profile_rustflags_fail(self):
        for rel in ["Cargo.toml", "fuzz/Cargo.toml"]:
            with self.subTest(rel):
                clean_tree(self.root)
                path = self.root / rel
                path.write_text(path.read_text() + '\n[profile.dev]\nrustflags = ["-Aunsafe-code"]\n')
                self.assertFails(f"{rel}: profile dev can't set rustflags or incremental")
        for extra in ['[profile.dev]\nincremental = true\n', '[profile.dev.package.x]\nincremental = true\n']:
            with self.subTest(extra):
                clean_tree(self.root)
                path = self.root / "Cargo.toml"
                path.write_text(path.read_text() + "\n" + extra)
                got = unsafe_policy.check(self.root, True)
                self.assertTrue(any(f.startswith("Cargo.toml: profile dev can't set rustflags or incremental") for f in got), got)

    def test_an_exception_crate_builds_only_files_the_check_sees(self):
        write(self.root, "crates/winfs/src/notes.md", "")
        write(self.root, "crates/winfs/src/unbuilt.rs", "")
        not_built = dict(unsafe_policy.NOT_BUILT, **{"crates/winfs/src/unbuilt.rs": "Kept as text."})
        self.enterContext(mock.patch.object(unsafe_policy, "NOT_BUILT", not_built))
        bad_path = "an exception crate's #[path] must be a plain string"
        for text, needle in [
            ('include!("../../../docs/x.rs");\n', "an exception crate can't name include"),
            ('use core::include as grab;\ngrab!("../../../docs/x.rs");\n', "an exception crate can't name include"),
            ('#[path = "../../../docs/x.rs"]\nmod x;\n', bad_path),
            ('#[path = r"../../../docs/x.rs"]\nmod x;\n', bad_path),
            ('#[cfg_attr(all(), path = "../../../docs/x.rs")]\nmod x;\n', bad_path),
            ('#[path = "notes.md"]\nmod notes;\n', bad_path),
            ('#[path = "inner/missing.rs"]\nmod x;\n', bad_path),
            ('#[path = "unbuilt.rs"]\nmod x;\n', bad_path),
            ('fn f(include: bool) {}\n', "an exception crate can't name include"),
        ]:
            with self.subTest(text):
                write(self.root, "crates/winfs/src/lib.rs", text)
                self.assertFails(f"crates/winfs/src/lib.rs:1: {needle}")
        write(self.root, "crates/winfs/src/inner/x.rs", "")
        write(self.root, "crates/winfs/src/lib.rs", '#[path = "inner/x.rs"]\nmod x;\n')
        self.assertEqual(self.findings(), [])
        write(self.root, "crates/winfs/src/lib.rs", "")
        for extra in ['build = "b.rs"\n', '\n[lib]\npath = "../../docs/x.rs"\n', '\n[[test]]\nname = "t"\npath = "t.rs"\n']:
            with self.subTest(extra):
                if extra.startswith("build"):
                    lints = EXCEPTION_LINTS
                    text = package("winfs", lints).replace('version = "0.0.0"\n', 'version = "0.0.0"\n' + extra)
                else:
                    text = package("winfs", EXCEPTION_LINTS) + extra
                write(self.root, "crates/winfs/Cargo.toml", text)
                self.assertFails("crates/winfs/Cargo.toml: an exception crate builds only the files cargo finds")

    def test_an_unreadable_manifest_is_a_finding(self):
        write(self.root, "crates/a/tests/fixture/Cargo.toml", "[package\n")
        self.assertFails("crates/a/tests/fixture/Cargo.toml: not readable as TOML")


def quote_splits(word: str) -> list[str]:
    """Every way a shell's quotes and escapes split `word` and still read
    it as `word`."""
    forms = [f"$'{word}'"]
    for i in range(len(word) + 1):
        a, b = word[:i], word[i:]
        for q in ('"', "'"):
            forms += [f"{q}{a}{q}{b}", f"{a}{q}{b}{q}", f"{a}{q}{q}{b}"]
        if a and b:
            forms.append(f"{a}\\{b}")
    return forms


def cases(name: str) -> list[str]:
    """`name` as Windows reads it: in upper, lower and title case."""
    return [name, name.lower(), name.title()]


# Names the environment check covers, built from their parts.
FLAGS = "RUST" + "FLAGS"
COVERED = [
    FLAGS, "CARGO_" + "ENCODED_" + FLAGS, "CARGO_" + "HOME", "CARGO_" + "TARGET_DIR",
    "CARGO_" + "PROFILE_DEV_OPT_LEVEL", "CARGO_" + "PROFILE_DEV_DEBUG_ASSERTIONS",
    "RUSTUP_" + "DIST_SERVER", "RUSTUP_" + "TOOLCHAIN", "LD_" + "AUDIT", "LD_" + "PRELOAD", "C" + "C",
    *("_" * k + "CARGO_" + "TERM_COLOR" for k in (1, 2)), "_CARGO_" + "HOME",
]
# And names it leaves alone.
KEPT = ["CARGO_" + "TERM_COLOR", "CARGO_" + "BUILD_JOBS", "CARGO_" + "PROFILE_RELEASE_STRIP",
        "CARGO_" + "PROFILE_DEV_DEBUG", "CARGO_" + "PROFILE_TEST_DEBUG", "CARGO_" + "PROFILE_RELEASE_DEBUG"]
# Each form that sets a variable, by the file it's in.
SETTERS = [
    ("tools/b.ps1", "Set-Item -Path Env:\\{n} -Value x"),
    ("tools/b.ps1", "New-Item Env:\\{n} -Value x"),
    ("tools/b.ps1", "Set-Item Env:/{n} x"),
    ("tools/b.ps1", "${{env:{n}}} = 'x'"),
    ("tools/b.ps1", "$env:{n} += 'x'"),
    ("tools/b.ps1", "$env:{n} = 'x'"),
    ("tools/b.sh", "{n}+=x cargo build"),
    ("tools/b.sh", "{n}=x cargo build"),
    ("tools/b.sh", "A=1 {n}=x cargo build"),
    ("tools/b.sh", "env {n}=x cargo build"),
    ("tools/b.sh", "env -i {n}=x cargo build"),
    ("tools/b.sh", "true && {n}=x cargo build"),
    ("tools/b.sh", "export {n}=x"),
    ("tools/b.sh", "export A='a b' {n}=x"),
    ("tools/b.sh", "f() {{ local -x {n}=x; }}"),
    ("tools/b.sh", "readonly {n}=x"),
    ("tools/b.sh", '{{ echo "{n}<<EOF"; echo x; echo EOF; }} >> "$GITHUB_ENV"'),
    ("tools/Dockerfile", "RUN {n}=x cargo build"),
    ("tools/b.py", "os.environ['{n}'] += 'x'"),
    ("tools/b.py", 'os.environ["{n}"] = "x"'),
    ("tools/b.py", 'd = {{"{n}": "x"}}'),
    ("tools/b.cs", 'psi.EnvironmentVariables.Add("{n}", "x");'),
    ("crates/a/src/x.rs", 'Command::new("x").envs([("{n}", "x")]);'),
    ("crates/a/src/x.rs", 'Command::new("x").env("{n}", "x");'),
    (".github/workflows/x.yml", "env:\n  {n}: x"),
    (".github/workflows/x.yml", '  - run: echo "{n}=x" >> $GITHUB_ENV'),
    (".github/workflows/x.yml", "  - run: {n}=x cargo build"),
    (".github/workflows/x.yml", "    run: {n}=x cargo build"),
]
TOOLS = ["cc", "c++", "gcc", "g++", "clang", "clang++", "cl", "ld", "lld", "ld.lld", "ld.bfd", "ld.gold", "lld-link",
         "mold", "as", "collect2", "sh", "bash",
         "link", "rust-lld", "rustc", "rustdoc", "cargo", "rustup", "git", "ar"]


class EnvForms(unittest.TestCase):
    """The environment and PATH checks, over forms generated from their
    parts rather than written out."""

    def line(self, rel: str, text, path: bool = False):
        data = text if isinstance(text, bytes) else text.encode()
        return (unsafe_policy._path_line if path else unsafe_policy._env_line)(rel, data)

    def test_every_setter_of_a_covered_name_is_caught_in_any_case(self):
        for name in COVERED:
            for n in cases(name):
                for rel, form in SETTERS:
                    text = "\n" + form.format(n=n) + "\n"
                    with self.subTest(rel=rel, text=text):
                        self.assertEqual(self.line(rel, text), 2 + form.count("\n"))

    def test_a_multi_line_value_and_an_appended_one_are_caught(self):
        for name in COVERED:
            for n in cases(name):
                text = f'{{\n  echo "{n}<<EOF"\n  echo x\n  echo EOF\n}} >> "$G' + 'ITHUB_ENV"\n'
                with self.subTest(text=text):
                    self.assertEqual(self.line("tools/b.sh", text), 2)
            for rel in ["tools/Makefile", "tools/b.txt", "tools/b.toml"]:
                with self.subTest(rel=rel, name=name):
                    self.assertEqual(self.line(rel, f"\n{name}+=x\n"), 2)

    def test_kept_names_pass_and_their_neighbours_dont(self):
        for name in KEPT:
            for rel, form in SETTERS:
                with self.subTest(rel=rel, name=name):
                    self.assertIsNone(self.line(rel, form.format(n=name) + "\n"))
                    self.assertEqual(self.line(rel, form.format(n=name + "_X") + "\n"), 1 + form.count("\n"))

    def test_only_stable_or_a_release_from_the_first_linted_one_is_the_toolchain(self):
        name = "RUSTUP_" + "TOOLCHAIN"
        major, minor = unsafe_policy.FIRST_LINTS
        triple = "-x86_64-unknown-linux-gnu"
        good = ["stable", f"{major}.{minor}", f"{major}.{minor}.0", f"{major}.{minor + 23}", f"{major}.{minor + 23}.1"]
        bad = [
            "beta", "nightly", "nightly-2026-01-01", "beta-2026-01-01", "stable" + triple, "nightly" + triple,
            f"{major}.{minor - 1}", f"{major}.{minor - 1}.9", f"{major}.{minor // 10}", f"{major}.{minor}-x",
            f"{major}.{minor + 23}.1" + triple, f"{major}.{minor}.0.0", "x", "/opt/tc", "../tc", "1.97.1/x", "$X",
        ]
        forms = [
            ("tools/Dockerfile", "ENV {n}={v}"),
            ("tools/b.sh", "export {n}={v}"),
            ("tools/b.sh", "{n}='{v}' cargo build"),
            (".github/workflows/x.yml", "env:\n  {n}: {v}"),
            ("tools/b.py", 'os.environ["{n}"] = "{v}"'),
            ("crates/a/src/x.rs", 'Command::new("x").env("{n}", "{v}");'),
        ]
        for rel, form in forms:
            for value in good:
                with self.subTest(rel=rel, value=value):
                    self.assertIsNone(self.line(rel, form.format(n=name, v=value) + "\n"))
            for value in bad:
                with self.subTest(rel=rel, value=value):
                    self.assertEqual(self.line(rel, form.format(n=name, v=value) + "\n"), 1 + form.count("\n"))

    def test_a_target_folder_is_under_tmp_or_target_with_no_dot_steps(self):
        name = "CARGO_" + "TARGET_DIR"
        for root in ["/tmp", "/tmp/a", "target", "target/a"]:
            for step in [".", ".."]:
                for tail in ["", "/", "/x"]:
                    for end in ["", " cargo build", ";", "\t#"]:
                        for q in ["", '"', "'"]:
                            text = f"{name}={q}{root}/{step}{tail}{q}{end}\n"
                            with self.subTest(text=text):
                                self.assertEqual(self.line("tools/b.sh", text), 1)
        for value in ["/tmp/a", "/tmp/.a", "/tmp/..a", "/tmp/a..", "/tmp/...", "target", "target/a.b"]:
            with self.subTest(value=value):
                self.assertIsNone(self.line("tools/b.sh", f"{name}={value} cargo build\n"))

    def test_cargo_command_lines_are_read_as_a_shell_reads_them(self):
        for option in ["--config", "--target-dir"]:
            for form in quote_splits(option):
                with self.subTest(form=form):
                    self.assertEqual(self.line("tools/b.sh", f"cargo build {form} x\n"), 1)
        for form in quote_splits("cargo"):
            with self.subTest(form=form):
                self.assertEqual(self.line("tools/b.sh", f"{form} build --config x\n"), 1)
        for form in quote_splits("--"):
            with self.subTest(form=form):
                self.assertEqual(self.line("tools/b.sh", f"cargo rustc {form} -C link-arg=x\n"), 1)

    def test_a_cargo_line_in_a_file_that_runs_keeps_the_toolchain_and_stable_options(self):
        c = "car" + "go"
        lines = [f"{c} +x build", f"{c}  +x build", f"{c}.exe +x build", f"{c}-x +x run",
                 f"{c} build -Zx", f"{c} -Z x build", f"{c} build --release -Zx -- y"]
        runs = [("tools/b.sh", "{c}"), ("tools/b.ps1", "& {c}"), ("tools/b.py", 'subprocess.run("{c}")'),
                ("tools/Dockerfile", "RUN {c}"), (".github/workflows/x.yml", "  - run: {c}"),
                ("tools/x", "#!/bin/sh\n{c}")]
        for rel, form in runs:
            for line in lines:
                text = form.format(c=line) + "\n"
                with self.subTest(rel=rel, text=text):
                    self.assertEqual(self.line(rel, text), 1 + form.count("\n"))
            for ok in [f"{c} build", f"{c} build -- -Zx", f"{c} build --features x+y", f"{c} build -z"]:
                with self.subTest(rel=rel, ok=ok):
                    self.assertIsNone(self.line(rel, form.format(c=ok) + "\n"))
        for rel in ["docs/x.md", "tools/x.txt", "fuzz/README.md"]:
            for line in lines:
                with self.subTest(rel=rel, line=line):
                    self.assertIsNone(self.line(rel, line + "\n"))
        # The fuzz runs' lines pass in their own files as they read there, and nowhere else.
        build = pieces(b"c@argo +nightly fuzz build --target x86_64-unknown-linux-gnu")
        # Only the first word through pieces(): `${corpus[@]}` keeps its `@`.
        run = pieces(b"c@argo") + (b' +nightly fuzz run --target x86_64-unknown-linux-gnu "$t" "${corpus[@]}" -- '
                                   b'"${flags[@]}" "-max_total_time=$seconds"; then')
        self.assertEqual(unsafe_policy.CMD_CARGO_FUZZ, {
            (".github/workflows/ci.yml", build),
            (".github/workflows/fuzz-nightly.yml", build),
            (".github/workflows/gates-v1.yml", build),
            ("fuzz/run-shard.sh", run.replace(b'"', b"")),
        })
        allowed = [(".github/workflows/ci.yml", b"      - run: " + build + b"\n"),
                   (".github/workflows/fuzz-nightly.yml", b"      - run: " + build + b"\n"),
                   (".github/workflows/gates-v1.yml", b"      - run: " + build + b"\n"),
                   ("fuzz/run-shard.sh", b"#!/usr/bin/env bash\n    if " + run + b"\n")]
        for rel, text in allowed:
            n = text.count(b"\n")
            with self.subTest(rel=rel):
                self.assertIsNone(self.line(rel, text))
                # The same line in any other file that runs fails.
                for other in [".github/workflows/x.yml", ".github/workflows/release.yml", "fuzz/other.sh",
                              "tools/run-shard.sh", *(f for f, t in allowed if t != text)]:
                    self.assertEqual(self.line(other, text), n, other)
                # Another channel, or an unstable or config option before `--`, fails.
                self.assertEqual(self.line(rel, text.replace(b"+nightly", b"+beta")), n)
                for extra in [b" -Zbuild-std", b" --config x=1", b" -Zx"]:
                    changed = text.replace(b"x86_64-unknown-linux-gnu", b"x86_64-unknown-linux-gnu" + extra)
                    self.assertEqual(self.line(rel, changed), n, extra)
        # In fuzz-nightly.yml, a +nightly line other than the build line fails.
        for other in [b"c@argo +nightly fuzz run --target x86_64-unknown-linux-gnu x",
                      b"c@argo +nightly build", b"c@argo +nightly fuzz build"]:
            with self.subTest(other=other):
                self.assertEqual(self.line(".github/workflows/fuzz-nightly.yml", b"      - run: " + pieces(other) + b"\n"), 1)
        # A run-shard.sh run line with another cargo option before `--` fails.
        for extra in [b" -Zbuild-std", b" --config build.rustflags=x", b" --target-dir /x"]:
            with self.subTest(extra=extra):
                self.assertEqual(self.line("fuzz/run-shard.sh", b"#!/usr/bin/env bash\n" + run.replace(b" -- ", extra + b" -- ", 1) + b"\n"), 2)

    def test_a_yaml_value_reads_its_continuation_lines(self):
        for head in ["run:", "- run:", "run: >", "run: >-", "- run: >"]:
            for q in ["", '"', "'"]:
                if q and ">" in head:
                    continue
                text = pieces(f"steps:\n  {head} {q}c@argo build\n      --config x{q}\n")
                if ">" in head:
                    text = pieces(f"steps:\n  {head}\n      c@argo build\n      --config x\n")
                with self.subTest(text=text):
                    self.assertIsNotNone(self.line(".github/workflows/x.yml", text))
        self.assertIsNone(self.line(".github/workflows/x.yml", "steps:\n  - run: |\n      cargo build\n      echo --config\n"))
        self.assertIsNone(self.line(".github/workflows/x.yml", pieces("a: c@argo build\nb: --config x\n")))

    def test_wide_files_are_read_as_text(self):
        text = "first\n" + FLAGS + "=x\n"
        for enc in ["utf-16", "utf-16-le", "utf-16-be", "utf-32", "utf-32-le", "utf-32-be"]:
            # The plain codec names write a byte order mark; the others get one.
            data = text.encode(enc) if enc in ("utf-16", "utf-32") else ("\ufeff" + text).encode(enc)
            for rel in ["tools/b.ps1", "tools/notes.txt"]:
                with self.subTest(enc=enc, rel=rel):
                    self.assertEqual(self.line(rel, data), 2)

    def test_a_nul_byte_spares_only_known_binary_formats(self):
        body = b"\x89\0\0\n" + FLAGS.encode() + b"=x\n"
        for ext in unsafe_policy.BINARY_EXT:
            with self.subTest(ext=ext):
                self.assertIsNone(self.line(f"assets/x{ext}", body))
        for ext in [".bin", ".dat", ".txt", ".cfg", ""]:
            with self.subTest(ext=ext):
                self.assertEqual(self.line(f"assets/x{ext}", body), 2)

    def test_path_never_takes_the_workspace_or_a_relative_folder(self):
        bad = ["bin", "./bin", "../bin", "$PWD/bin", "${PWD}/bin", "$(pwd)/bin", "`pwd`/bin",
               "$GITHUB_WORKSPACE/bin", "${GITHUB_WORKSPACE}/bin", "${{ github.workspace }}/bin",
               "$(realpath bin)", "$(readlink -f bin)", "$(dirname x)/bin", "$(cd bin && pwd)",
               "${BASH_SOURCE%/*}/bin", "$(dirname $0)/bin", "${0%/*}/bin"]
        good = ["/usr/local/bin", "$HOME/.cargo/bin", "$MOCK", "~/bin", "${RUNNER_TEMP}/bin"]
        forms = [
            ("tools/b.sh", "PATH={v}:$PATH"),
            ("tools/b.sh", 'export PATH="{v}:$PATH"'),
            ("tools/b.sh", pieces('echo "{v}" >> "$G@ITHUB_P@ATH"')),
            ("tools/b.sh", pieces("echo {v} >> $G@ITHUB_P@ATH")),
            ("tools/Dockerfile", "ENV PATH={v}:$PATH"),
            ("tools/b.py", 'os.environ["PATH"] = "{v}:/usr/bin"'),
            (".github/workflows/x.yml", "env:\n  PATH: {v}:/usr/bin"),
        ]
        for rel, form in forms:
            for v in bad:
                with self.subTest(rel=rel, v=v):
                    self.assertIsNotNone(self.line(rel, form.format(v=v) + "\n", path=True))
            for v in good:
                with self.subTest(rel=rel, v=v):
                    self.assertIsNone(self.line(rel, form.format(v=v) + "\n", path=True))
        for empty in [":$PATH", "$PATH:", "/bin::$PATH"]:
            with self.subTest(empty=empty):
                self.assertEqual(self.line("tools/b.sh", f"PATH={empty}\n", path=True), 1)
        win_bad = [".\\bin", "bin", "$PSScriptRoot", "%CD%\\bin", "$(Get-Location)\\bin", "$(Resolve-Path bin)"]
        win_forms = [("tools/b.ps1", n + ' = "{v};$env:Path"') for n in [f"$env:{c}" for c in cases("PATH")]]
        win_forms += [("tools/b.ps1", pieces('"{v}" | Out-File $env:G@ITHUB_P@ATH -Append')), ("tools/b.cmd", pieces("set P@ATH={v};%P@ATH%"))]
        for rel, form in win_forms:
            for v in win_bad:
                with self.subTest(rel=rel, v=v):
                    self.assertIsNotNone(self.line(rel, form.format(v=v) + "\n", path=True))
            with self.subTest(rel=rel, v="C:\\tools"):
                self.assertIsNone(self.line(rel, form.format(v="C:\\tools") + "\n", path=True))
        # cmd reads the whole line as the value.
        for v in win_bad:
            with self.subTest(cmd=v):
                self.assertEqual(self.line("tools/b.cmd", pieces(f"set P@ATH=%P@ATH%;{v}\n"), path=True), 1)
        # A line that writes a resolved folder to GITHUB_PATH.
        for cmd in ["realpath bin", "readlink -f bin", "dirname x", "cd bin && pwd"]:
            with self.subTest(cmd=cmd):
                self.assertEqual(self.line("tools/b.sh", pieces(f'{cmd} >> "$G@ITHUB_P@ATH"\n'), path=True), 1)
        text = pieces("python3 -c 'import os; print(os.path.abspath(1))' >> $G@ITHUB_P@ATH\n")
        self.assertEqual(self.line("tools/b.sh", text, path=True), 1)
        # A GITHUB_PATH line leaves the next line read as before.
        text = pieces('echo >> "$G@ITHUB_P@ATH"\nPATH=bin:$PATH\n')
        self.assertEqual(self.line("tools/b.sh", text, path=True), 2)
        # A value PowerShell computes, and a key that only names a path.
        self.assertIsNone(self.line("tools/b.ps1", "$env:PATH = Get-TestPath $Root\n", path=True))
        self.assertIsNone(self.line(".github/workflows/x.yml", "with:\n  path: base\n", path=True))


class Guard(unittest.TestCase):
    """The base-branch workflow that runs main's check on a pull
    request's files keeps its shape."""

    PATH = Path(__file__).resolve().parents[1] / "workflows/unsafe-policy-guard.yml"
    CHECKOUT = "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"
    RUN = "python3 -I base/.github/scripts/unsafe_policy.py --static-only pr"

    @classmethod
    def setUpClass(cls):
        import yaml  # the image's own PyYAML, as runner_guard.py uses

        cls.text = cls.PATH.read_text(encoding="utf-8")
        cls.wf = yaml.safe_load(cls.text)

    def test_triggers_and_concurrency(self):
        on = self.wf.get("on", self.wf.get(True))
        self.assertEqual(
            on,
            {"pull_request_target": {"branches": ["main"], "types": ["opened", "synchronize", "reopened"]}},
        )
        self.assertEqual(
            self.wf["concurrency"],
            {"group": "unsafe-policy-guard-${{ github.event.pull_request.number }}", "cancel-in-progress": True},
        )

    def test_read_only_with_no_secrets_environment_cache_or_artifacts(self):
        self.assertEqual(self.wf["permissions"], {})
        self.assertEqual(list(self.wf["jobs"]), ["guard"])
        job = self.wf["jobs"]["guard"]
        self.assertEqual(job["permissions"], {"contents": "read"})
        self.assertEqual(set(job) - {"name", "runs-on", "permissions", "timeout-minutes", "steps"}, set())
        code = "\n".join(ln for ln in self.text.splitlines() if not ln.lstrip().startswith("#"))
        for word in ["secrets", "environment", "cache", "artifact", "env:", "working-directory", "shell:"]:
            self.assertNotIn(word, code)

    def test_pull_request_files_are_data_only(self):
        steps = self.wf["jobs"]["guard"]["steps"]
        self.assertEqual(len(steps), 3)
        base, pr, run = steps
        for step, ref, path in [
            (base, "${{ github.sha }}", "base"),
            (pr, "${{ github.event.pull_request.head.sha }}", "pr"),
        ]:
            # No if:, continue-on-error or anything else beside uses and with.
            self.assertEqual(set(step), {"uses", "with"})
            self.assertEqual(step["uses"], self.CHECKOUT)
            self.assertEqual(step["with"]["ref"], ref)
            self.assertEqual(step["with"]["path"], path)
            for key in ("persist-credentials", "submodules", "lfs"):
                self.assertIs(step["with"][key], False, key)
        self.assertEqual(base["with"]["sparse-checkout"], ".github/scripts")
        self.assertEqual(
            set(base["with"]), {"ref", "path", "sparse-checkout", "persist-credentials", "submodules", "lfs"}
        )
        self.assertEqual(set(pr["with"]), {"ref", "path", "persist-credentials", "submodules", "lfs"})
        self.assertEqual(set(run), {"name", "run"})
        self.assertEqual(run["run"], self.RUN)
        self.assertNotIn("${{", run["run"])


class Built(unittest.TestCase):
    """The check after a build reads the workspace crates' dep-info."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        # The tree's crates/a has a build script.
        self.enterContext(mock.patch.dict(unsafe_policy.BUILD_SCRIPTS, {"crates/a": "test"}, clear=True))
        self.enterContext(mock.patch.dict(unsafe_policy.BUILD_SCRIPT_FILES, {"crates/a/build.rs": MAIN_RS}, clear=True))
        clean_tree(self.root)
        write(self.root, ".gitignore", "/target\n/fuzz/target\n/node_modules/\n")

    def tearDown(self):
        self.tmp.cleanup()

    def dep(self, name: str, sources: list[str], mtime: float | None = None) -> None:
        out = f"target/debug/deps/{name}.rmeta"
        text = f"{self.root}/{out}: " + " ".join(sources) + "\n\n" + "".join(f"{s}:\n" for s in sources)
        path = self.root / f"target/debug/deps/{name}.d"
        write(self.root, f"target/debug/deps/{name}.d", text)
        if mtime is not None:
            os.utime(path, (mtime, mtime))

    def scanned(self) -> dict[str, str]:
        return {r: unsafe_policy._digest(self.root / r) for r in unsafe_policy.listing(self.root)["all"]}

    def built(
        self, since: float = 0, files: dict | None = None, scripts: list | None = None, build: str = "target",
        dep_info: bool = True,
    ) -> list[str]:
        marker = self.root / "target/marker"
        for name in (scripts or []) if dep_info else []:
            # Each build script's dep-info, older than any marker here.
            if not any((self.root / build).glob(f"**/build/{name}*/**/build_script_build*.d")):
                dep = f"{build}/debug/build/{name}-ffffffffffffffff/build_script_build-ffffffffffffffff.d"
                write(self.root, dep, "x:\n")
                os.utime(self.root / dep, (0, 0))
        files = self.scanned() if files is None else files
        marker_data = {
            "target_directory": str(self.root / "target"),
            "build_directory": str(self.root / build),
            "packages": ["a", "bench"],
            "build_scripts": scripts or [],
            "files": files,
        }
        write(self.root, "target/marker", json.dumps(marker_data))
        os.utime(marker, (since, since))
        for crate in sorted(unsafe_policy.EXCEPTIONS):
            name = crate.rsplit("/", 1)[1]
            if not (self.root / f"target/debug/deps/{name}-1.d").exists():
                self.dep(f"{name}-1", [f"{crate}/src/lib.rs"])
        return unsafe_policy.check_built(self.root, marker)

    def assertBuiltFails(self, needle: str, since: float = 0, files: dict | None = None):
        got = self.built(since, files)
        self.assertTrue(any(needle in f for f in got), got)

    def test_a_file_changed_after_the_scan_fails(self):
        files = self.scanned()
        self.dep("a-1", ["crates/a/src/lib.rs", "docs/anything.txt"])
        write(self.root, "docs/anything.txt", "plain\n")
        files["docs/anything.txt"] = unsafe_policy._digest(self.root / "docs/anything.txt")
        self.assertEqual(self.built(files=files), [])
        for rel in ["crates/a/src/lib.rs", "docs/anything.txt", "crates/winfs/src/lib.rs"]:
            with self.subTest(rel):
                old = (self.root / rel).read_bytes()
                (self.root / rel).write_bytes(old + b"\n")
                self.assertBuiltFails(f"{rel}: a crate read this file, and it changed", files=files)
                (self.root / rel).write_bytes(old)
        write(self.root, "crates/a/src/new.rs", "")
        self.dep("a-1", ["crates/a/src/lib.rs", "crates/a/src/new.rs"])
        self.assertBuiltFails("crates/a/src/new.rs: a crate read this .rs file, which the check didn't scan", files=files)
        for bad in [{"target_directory": str(self.root / "target")}, {"files": {}}, []]:
            with self.subTest(bad):
                write(self.root, "target/marker", json.dumps(bad))
                got = unsafe_policy.check_built(self.root, self.root / "target/marker")
                self.assertTrue(any("not a marker" in f for f in got), got)

    def test_what_cant_be_read_fails(self):
        self.dep("a-1", ["crates/a/src/lib.rs", "target/debug/build/a/out/missing.rs"])
        self.assertBuiltFails("target/debug/build/a/out/missing.rs: a build wrote this file")
        self.dep("a-1", ["crates/a/src/lib.rs"])
        (self.root / "target/debug/deps/b-1.d").write_bytes(b"\xff\xfe")
        self.assertBuiltFails("b-1.d: a dep-info file that can't be read")

    def test_checked_sources_pass(self):
        self.dep("winfs-1", ["crates/winfs/src/lib.rs", "crates/winfs/Cargo.toml"])
        self.dep("a-1", ["crates/a/src/lib.rs", "docs/anything.txt"])
        self.dep("dep-1", ["/elsewhere/registry/dep/src/lib.rs", "target/debug/build/dep/out/gen.rs"])
        write(self.root, "target/debug/build/dep/out/gen.rs", "unsafe fn f() {}\n")
        self.assertEqual(self.built(), [])

    def test_a_source_the_check_did_not_see_fails(self):
        write(self.root, "docs/x.md", "")
        for extra in ["docs/x.md", "/tmp/elsewhere.rs", "target/debug/build/out/gen.rs", "crates/a/src/lib.rs"]:
            with self.subTest(extra):
                self.dep("winfs-1", ["crates/winfs/src/lib.rs", extra])
                self.assertBuiltFails(f"its build read {extra}")

    def test_tracked_data_without_sites_passes_and_with_sites_fails(self):
        write(self.root, "crates/winfs/tests/fixtures/a.bin", "plain data\n")
        (self.root / "crates/winfs/tests/fixtures/b.bin").write_bytes(b"\xff\xfe unsafe")
        self.dep("winfs-1", ["crates/winfs/src/lib.rs", "crates/winfs/tests/fixtures/a.bin",
                             "crates/winfs/tests/fixtures/b.bin", "Cargo.toml"])
        self.assertEqual(self.built(), [])
        for text in ["pub fn f() { unsafe {} }\n", "#[allow(unsafe_code)]\nfn f() {}\n"]:
            with self.subTest(text):
                write(self.root, "crates/winfs/tests/fixtures/a.bin", text)
                self.assertBuiltFails("its build read crates/winfs/tests/fixtures/a.bin")
        write(self.root, "crates/winfs/.gitignore", "gen.txt\n")
        write(self.root, "crates/winfs/gen.txt", "")
        self.dep("winfs-1", ["crates/winfs/src/lib.rs", "crates/winfs/gen.txt"])
        self.assertBuiltFails("its build read crates/winfs/gen.txt")

    def test_other_crates_read_only_checked_rust_and_generated_files_without_sites(self):
        write(self.root, "target/debug/build/a/out/gen.rs", "pub const X: u8 = 1;\n")
        self.dep("a-1", ["crates/a/src/lib.rs", "target/debug/build/a/out/gen.rs"])
        self.assertEqual(self.built(), [])
        for text in ["macro_rules! m { () => { unsafe {} } }\n", "#[allow(unsafe_code)]\nfn f() {}\n"]:
            with self.subTest(text):
                write(self.root, "target/debug/build/a/out/gen.rs", text)
                self.assertBuiltFails("target/debug/build/a/out/gen.rs: a build wrote this file")
        write(self.root, "target/debug/build/a/out/gen.rs", "")
        write(self.root, "crates/a/.gitignore", "gen.rs\n")
        write(self.root, "crates/a/gen.rs", "")
        self.dep("a-1", ["crates/a/src/lib.rs", "crates/a/gen.rs"])
        self.assertBuiltFails("crates/a/gen.rs: a crate read this .rs file")
        self.dep("a-1", ["crates/a/src/lib.rs", "crates/winfs/tests/fixtures/c.bin", "crates/winfs/src/lib.rs"])
        write(self.root, "crates/winfs/tests/fixtures/c.bin", "unsafe {}\n")
        self.assertEqual(self.built(), [])

    def test_workspace_build_scripts_print_only_listed_lines(self):
        for name in unsafe_policy.EXCEPTIONS:
            self.dep(name.rsplit("/", 1)[1] + "-1", [f"{name}/src/lib.rs"])
        out = "target/debug/build/a-0123456789abcdef/output"
        for data in [
            b"cargo:rustc-link-lib=x\n",
            b"cargo::rustc-link-search=native=x\n",
            b"  cargo:rustc-flags=-l x \r\n",
            b"cargo:rerun-if-changed=x\ncargo:rustc-link-arg=x\n",
            b"cargo:rustc-cdylib-link-arg=x\n",
            b"cargo::metadata=k=v\n",
            b"cargo:k=v\n",
            b"cargo:\n",
            b"\xff\n",
            b"cargo:rustc-env=PATH=x\n",
            b"cargo::rustc-env=LODESTAR_BUILD_a=x\n",
            b"cargo:rustc-env= LODESTAR_BUILD_A=x\n",
            b"cargo:rustc-env=LODESTAR_BUILD_\n",
        ]:
            for rel in [out, "target/x86_64-unknown-linux-gnu/release/build/bench-fedcba9876543210/output"]:
                with self.subTest(rel=rel, data=data):
                    write(self.root, rel, "")
                    (self.root / rel).write_bytes(data)
                    got = self.built()
                    self.assertTrue(any(f.startswith(f"{self.root / rel}: a workspace build script") for f in got), got)
                    (self.root / rel).unlink()
        (self.root / out).write_bytes(
            b"cargo:rerun-if-changed=x\ncargo::rerun-if-env-changed=X\ncargo:rustc-env=LODESTAR_BUILD_A=b\n"
            b"cargo:rustc-cfg=x\ncargo::rustc-check-cfg=cfg(x)\ncargo::warning=w\ncargo:error=e\n"
            b"plain text naming rustc-link-lib\n"
        )
        write(self.root, "target/debug/build/dep-0123456789abcdef/output", "cargo:rustc-link-lib=z\n")
        write(self.root, "target/debug/build/a-old/output", "cargo:rustc-link-lib=z\n")
        self.assertEqual(self.built(scripts=["a"]), [])
        got = self.built(scripts=["a", "bench"])
        self.assertEqual(
            got, [f"bench: has a build script but left no output under {self.root / 'target'}. " + unsafe_policy.POLICY]
        )
        saved = (self.root / "target/marker").read_text()
        for key in ["packages", "build_scripts", "build_directory"]:
            with self.subTest(key):
                marker = json.loads(saved)
                del marker[key]
                write(self.root, "target/marker", json.dumps(marker))
                got = unsafe_policy.check_built(self.root, self.root / "target/marker")
                self.assertTrue(any("not a marker the check before the build wrote" in f for f in got), got)

    def test_build_script_outputs_are_read_in_either_layout_whatever_their_age(self):
        for name in unsafe_policy.EXCEPTIONS:
            self.dep(name.rsplit("/", 1)[1] + "-1", [f"{name}/src/lib.rs"])
        for rel in [
            "target/debug/build/a-0123456789abcdef/output",
            "target/debug/build/a/0123456789abcdef/run/stdout",
            "target/x86_64-unknown-linux-gnu/debug/build/a/0123456789abcdef/run/stdout",
        ]:
            with self.subTest(rel):
                write(self.root, rel, "cargo:rerun-if-changed=build.rs\n")
                os.utime(self.root / rel, (1000, 1000))
                self.assertEqual(self.built(since=2000, scripts=["a"]), [])
                (self.root / rel).write_text("cargo:rustc-link-lib=x\n")
                os.utime(self.root / rel, (1000, 1000))
                got = self.built(since=2000, scripts=["a"])
                self.assertTrue(any(f.startswith(f"{self.root / rel}: a workspace build script") for f in got), got)
                (self.root / rel).unlink()
        for rel in [
            "target/debug/build/a/0123456789abcde/run/stdout",
            "target/debug/build/a/0123456789abcdef/stdout",
            "target/debug/build/a/0123456789abcdef/out/stdout",
            "target/debug/build/dep/0123456789abcdef/run/stdout",
        ]:
            with self.subTest(rel):
                write(self.root, rel, "cargo:rustc-link-lib=x\n")
                got = self.built(scripts=["a"])
                self.assertEqual(
                    got, [f"a: has a build script but left no output under {self.root / 'target'}. " + unsafe_policy.POLICY]
                )
                (self.root / rel).unlink()

    def test_a_rebuilt_build_script_leaves_a_new_output(self):
        for name in unsafe_policy.EXCEPTIONS:
            self.dep(name.rsplit("/", 1)[1] + "-1", [f"{name}/src/lib.rs"])
        layouts = [
            ("target/debug/build/a-0123456789abcdef/output", "target/debug/build/a-0123456789abcdef/build_script_build-0123456789abcdef.d"),
            ("target/debug/build/a/0123456789abcdef/run/stdout", "target/debug/build/a/fedcba9876543210/out/build_script_build.d"),
        ]
        for out, dep in layouts:
            with self.subTest(out=out):
                write(self.root, out, "cargo:rerun-if-changed=build.rs\n")
                write(self.root, dep, "x:\n")
                for path, when in [(out, 1000), (dep, 3000)]:
                    os.utime(self.root / path, (when, when))
                got = self.built(since=2000, scripts=["a"])
                self.assertIn(
                    f"a: its build script was built after the check before the build, and left no output "
                    f"since under {self.root / 'target'}. " + unsafe_policy.POLICY,
                    got,
                )
                os.utime(self.root / out, (3000, 3000))
                self.assertEqual(self.built(since=2000, scripts=["a"]), [])
                os.utime(self.root / dep, (1000, 1000))
                os.utime(self.root / out, (1000, 1000))
                self.assertEqual(self.built(since=2000, scripts=["a"]), [])
                (self.root / out).unlink()
                (self.root / dep).unlink()

    def test_a_build_script_output_comes_with_its_dep_info(self):
        for name in unsafe_policy.EXCEPTIONS:
            self.dep(name.rsplit("/", 1)[1] + "-1", [f"{name}/src/lib.rs"])
        layouts = [
            ("target/debug/build/a-0123456789abcdef/output", "target/debug/build/a-fedcba9876543210/build_script_build-fedcba9876543210.d"),
            ("target/debug/build/a/0123456789abcdef/run/stdout", "target/debug/build/a/fedcba9876543210/out/build_script_build.d"),
        ]
        missing = f"a: has a build script output but no build script dep-info under {self.root / 'target'}. "
        for out, dep in layouts:
            with self.subTest(out=out):
                write(self.root, out, "cargo:rerun-if-changed=build.rs\n")
                self.assertEqual(self.built(scripts=["a"], dep_info=False), [missing + unsafe_policy.POLICY])
                for wrong in [
                    "target/debug/build/a/fedcba9876543210/run/build_script_build.d",
                    "target/debug/build/a/fedcba987654321/out/build_script_build.d",
                    "target/debug/build/a-fedcba987654321/build_script_build.d",
                    "target/debug/build/dep-fedcba9876543210/build_script_build.d",
                ]:
                    # A dep-info anywhere else doesn't count.
                    write(self.root, wrong, "x:\n")
                    self.assertEqual(self.built(scripts=["a"], dep_info=False), [missing + unsafe_policy.POLICY])
                    (self.root / wrong).unlink()
                write(self.root, dep, "x:\n")
                os.utime(self.root / dep, (0, 0))
                self.assertEqual(self.built(scripts=["a"], dep_info=False), [])
                self.assertEqual(self.built(scripts=[], dep_info=False), [])
                (self.root / out).unlink()
                (self.root / dep).unlink()

    def test_a_separate_build_directory_is_read(self):
        write(self.root, ".gitignore", "/target\n/bd\n/fuzz/target\n/node_modules/\n")
        for name in unsafe_policy.EXCEPTIONS:
            self.dep(name.rsplit("/", 1)[1] + "-1", [f"{name}/src/lib.rs"])
        out = "bd/debug/build/a/0123456789abcdef/run/stdout"
        write(self.root, out, "cargo:rustc-link-lib=x\n")
        got = self.built(scripts=["a"], build="bd")
        self.assertTrue(any(f.startswith(f"{self.root / out}: a workspace build script") for f in got), got)
        write(self.root, out, "cargo:warning=w\n")
        self.assertEqual(self.built(scripts=["a"], build="bd"), [])
        dep = self.root / "bd/debug/build/b/0123456789abcdef/out/b.d"
        write(self.root, "bd/debug/build/b/0123456789abcdef/out/b.d", "")
        dep.write_text(f"{dep}: crates/a/src/lib.rs bd/gen.rs\n")
        write(self.root, "bd/gen.rs", "unsafe {}\n")
        got = self.built(scripts=["a"], build="bd")
        self.assertTrue(any(f.startswith("bd/gen.rs: a build wrote this file") for f in got), got)

    def test_older_dep_info_is_ignored_and_each_exception_crate_must_be_built(self):
        self.dep("winfs-1", ["crates/winfs/src/lib.rs", "docs/x.md"], mtime=1000)
        self.assertBuiltFails("crates/winfs: no dep-info for it", since=2000)

    def test_the_marker_names_the_target_directory(self):
        write(self.root, "target/marker", "")
        got = unsafe_policy.check_built(self.root, self.root / "target/marker")
        self.assertTrue(any("not a marker the check before the build wrote" in f for f in got), got)
        marker = self.root / "target/rec"
        self.assertEqual(unsafe_policy.check(self.root), [])
        self.assertEqual(unsafe_policy.record(self.root, marker), [])
        saved = json.loads(marker.read_text())
        self.assertEqual(saved["build_directory"], saved["target_directory"])

    def test_the_marker_holds_what_the_check_read(self):
        marker = self.root / "target/rec"
        marker.parent.mkdir()
        unsafe_policy._LAST.clear()
        self.assertTrue(unsafe_policy.record(self.root, marker))
        self.assertFalse(marker.exists())
        rel = "crates/a/src/lib.rs"
        real = unsafe_policy._bytes

        def read_then_change(path: Path) -> bytes:
            data = real(path)
            if path == self.root / rel:
                path.write_bytes(data + b"\n")  # changes after the check read it
            return data

        with mock.patch.object(unsafe_policy, "_bytes", read_then_change):
            self.assertEqual(unsafe_policy.check(self.root), [])
        self.assertEqual(unsafe_policy.record(self.root, marker), [])
        saved = json.loads(marker.read_text())
        files = saved["files"]
        self.assertEqual(saved["build_scripts"], ["a"])
        self.assertIn("a", saved["packages"])
        self.assertEqual(set(files), set(unsafe_policy.listing(self.root)["all"]) - {"target/rec"})
        self.assertNotEqual(files[rel], unsafe_policy._digest(self.root / rel))
        self.dep("a-1", ["crates/a/src/lib.rs"])
        self.assertBuiltFails(f"{rel}: a crate read this file, and it changed", files=files)


class Repo(unittest.TestCase):
    def test_this_repo_passes(self):
        root = Path(__file__).resolve().parents[2]
        self.assertEqual(unsafe_policy.check(root), [])


if __name__ == "__main__":
    unittest.main()
