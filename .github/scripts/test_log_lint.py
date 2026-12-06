#!/usr/bin/env python3
"""Tests for log_lint.py: each rule, what it leaves alone, and the
explicit path list. Run: python3 .github/scripts/test_log_lint.py"""

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import log_lint  # noqa: E402


def findings(code: str, path: str = "crates/x/src/lib.rs") -> list[str]:
    return log_lint.check_source(path, code)


class Macros(unittest.TestCase):
    def test_plain_tracing_macros_are_refused(self):
        for line in [
            'tracing::warn!("x {e}");',
            'warn!("x");',
            "tracing::info!(n, \"y\");",
            "debug!{ \"z\" }",
            "tracing::event!(Level::INFO, \"x\");",
            "let _s = tracing::info_span!(\"fetch\").entered();",
            "tracing::trace!(target: \"t\", \"x\");",
            "::tracing::warn!(\"x\");",
            "warn !(\"x\");",
            "tracing :: error ! (\"x\");",
            "crate::tracing::warn!(\"x\");",
            "self::tracing::info!(\"x\");",
            "super::tracing::debug!(\"x\");",
            "tracing::log::warn!(\"x\");",
        ]:
            with self.subTest(line=line):
                self.assertEqual(len([f for f in findings(f"fn f() {{ {line} }}") if "plain" in f]), 1, line)

    def test_imports_that_get_around_the_rule_are_refused(self):
        for line in [
            "use tracing::{info, warn};",
            "use tracing::warn;",
            "use tracing as t;",
            "use ::tracing::error;",
            "use tracing::*;",
            "extern crate tracing as t;",
            "use tracing::instrument as trace_it;",
            "pub use tracing;",
            "use tracing::{self as t};",
            "use {tracing::warn};",
            "use ::{tracing as t};",
            "use tracing::log::warn;",
            "use tracing::{log};",
            "pub(crate) use crate::tracing::warn;",
            "use self::{tracing::{info}};",
        ]:
            with self.subTest(line=line):
                self.assertEqual(len(findings(line)), 1, line)
        for line in [
            "use tracing::Level;",
            "use tracing::field::{Field, Visit};",
            "use tracing_subscriber::layer::Layer;",
            "use {tracing::Level, std::fmt};",
            "use crate::settings::{self, log};",
            "use std::io::{self as io2};",
        ]:
            with self.subTest(line=line):
                self.assertEqual(findings(line), [], line)

    def test_log_event_and_lookalikes_pass(self):
        for line in [
            "lodestar_log::log_event!(E, n = 1u64);",
            "log_event!(events::X);",
            "my_warn!(x);",
            "self.event!(x);",
            "let warn = 1; let info = warn + 1;",
        ]:
            with self.subTest(line=line):
                self.assertEqual(findings(f"fn f() {{ {line} }}"), [], line)

    def test_comments_and_strings_are_ignored(self):
        code = '''
        // tracing::warn!("in a comment")
        /* info!("in a block /* nested */ comment") */
        /// Doc: `tracing::error!(...)` is refused.
        fn f() { let s = "tracing::warn!(\\"x\\")"; let r = r#"debug!("y")"#; let c = '%'; }
        '''
        self.assertEqual(findings(code), [])

    def test_tests_are_left_alone(self):
        code = '''
        fn real() {}
        #[cfg(test)]
        mod tests {
            fn helper() { tracing::warn!("fine in tests"); }
            #[test]
            fn t() { tracing::info!(error = %e, "x"); }
        }
        #[cfg(test)]
        use tracing::info;
        fn after() { tracing::warn!("caught"); }
        '''
        got = findings(code)
        self.assertEqual(len(got), 1, got)
        self.assertIn(":11:", got[0])
        self.assertTrue(log_lint.is_test_file(Path("crates/a/src/settings/logging_tests.rs")))
        self.assertTrue(log_lint.is_test_file(Path("crates/a/src/logging/tests.rs")))
        self.assertTrue(log_lint.is_test_file(Path("crates/a/tests/canary.rs")))
        self.assertFalse(log_lint.is_test_file(Path("crates/a/src/lib.rs")))

    def test_the_fallback_is_the_one_exemption(self):
        code = 'fn fallback() { tracing::warn!(target: "lodestar_log", "{line}"); }'
        self.assertEqual(findings(code, "crates/log/src/dispatch.rs"), [])
        self.assertEqual(len(findings(code, "crates/log/src/lib.rs")), 1)


class Instrument(unittest.TestCase):
    def test_instrument_needs_skip_all(self):
        refused = [
            "#[instrument]\nfn f(name: &str) {}",
            "#[tracing::instrument(level = \"debug\")]\nfn f(name: &str) {}",
            "#[instrument(skip(name, path))]\nfn f(name: &str, path: &Path) {}",
            "#[instrument(fields(x = 1))]\nfn f(name: &str) {}",
            "#[instrument(\n    level = \"debug\",\n    skip(a)\n)]\nfn f(a: u8, b: u8) {}",
            "#[::tracing::instrument]\nfn f(name: &str) {}",
            "#[cfg_attr(feature = \"x\", instrument(level = \"debug\"))]\nfn f(name: &str) {}",
        ]
        for code in refused:
            with self.subTest(code=code):
                self.assertEqual(len([f for f in findings(code) if "skip_all" in f]), 1, code)
        allowed = [
            "#[instrument(skip_all)]\nfn f(name: &str) {}",
            "#[tracing::instrument(skip_all, fields(id = n))]\nfn f(n: u8) {}",
            "#[instrument(level = \"debug\", skip_all)]\nfn f() {}",
        ]
        for code in allowed:
            with self.subTest(code=code):
                self.assertEqual(findings(code), [], code)
        # `err` and `ret` record the error and the return value.
        for code in [
            "#[instrument(skip_all, err)]\nfn f() -> Result<(), E> {}",
            "#[instrument(skip_all, ret)]\nfn f() -> u8 {}",
            "#[instrument(skip_all, err(Display))]\nfn f() -> Result<(), E> {}",
        ]:
            with self.subTest(code=code):
                self.assertEqual(len(findings(code)), 1, code)
        self.assertEqual(findings("#[derive(Debug)]\nstruct Instrumented;"), [])


class ErrorFields(unittest.TestCase):
    def test_untyped_error_fields_are_refused(self):
        for args in ["error = %e", "err = ?err", "%e", "?err", "% e", "%error", "?io_err", "cause = %x", "error = ?self.last", "reason = %e", "detail = ?err"]:
            with self.subTest(args=args):
                code = f"#[instrument(skip_all, fields({args}))]\nfn f() {{}}"
                self.assertTrue(any("error field" in f for f in findings(code)), args)

    def test_operators_and_other_fields_pass(self):
        for code in [
            "fn f() { let r = a % e; let x = g(e)?; let y = h()?; }",
            "fn f() -> Result<(), E> { let n = m % 2; Ok(()) }",
            "#[instrument(skip_all, fields(n = %count))]\nfn f() {}",
            "fn f() { lodestar_log::log_event!(E, error = lodestar_log::Error::new(&e)); }",
        ]:
            with self.subTest(code=code):
                self.assertEqual(findings(code), [], code)


class Paths(unittest.TestCase):
    def tree(self, files: dict[str, str]) -> Path:
        d = tempfile.mkdtemp()
        root = Path(d)
        for rel, text in files.items():
            (root / rel).parent.mkdir(parents=True, exist_ok=True)
            (root / rel).write_text(text)
        return root

    def test_every_crate_is_checked(self):
        root = self.tree({
            "crates/a/src/lib.rs": 'fn f() { tracing::warn!("x"); }\n',
            "crates/a/src/tests.rs": 'fn t() { tracing::warn!("x"); }\n',
            "crates/a/tests/it.rs": 'fn t() { tracing::warn!("x"); }\n',
            "crates/b/src/deep/mod.rs": 'fn f() { info!("y"); }\n',
        })
        got = log_lint.run(root, [])
        self.assertEqual(len(got), 2, got)

    def test_not_yet_swept_files_skip_only_the_plain_macro_rules(self):
        root = self.tree({
            "crates/a/src/old.rs": 'fn f() { tracing::warn!("x"); }\n#[instrument]\nfn g(a: u8) {}\n',
        })
        got = log_lint.run(root, ["crates/a/src/old.rs"])
        self.assertEqual(len(got), 1, got)
        self.assertIn("skip_all", got[0])

    def test_the_list_only_shrinks(self):
        root = self.tree({"crates/a/src/done.rs": "fn f() {}\n"})
        got = log_lint.run(root, ["crates/a/src/done.rs", "crates/a/src/gone.rs"])
        self.assertEqual(len(got), 2, got)
        self.assertTrue(any("no plain macro left" in g for g in got))
        self.assertTrue(any("missing" in g for g in got))

    def test_a_renamed_tracing_dependency_is_refused(self):
        root = self.tree({
            "crates/a/Cargo.toml": '[dependencies]\nlog2 = { package = "tracing", version = "0.1" }\n',
            "crates/a/src/lib.rs": "fn f() {}\n",
        })
        self.assertEqual(len(log_lint.run(root, [])), 1)

    def test_log_check_case_3(self):
        root = self.tree({
            "crates/a/Cargo.toml": '[dependencies]\nlg = { package = "lodestar-log", path = "../log" }\n',
            "crates/a/src/lib.rs": "fn f() {}\n",
        })
        self.assertEqual(len(log_lint.run(root, [])), 1)
        root = self.tree({
            "crates/a/Cargo.toml": '[dependencies]\nlodestar-log = { path = "../log" }\n',
            "crates/a/src/lib.rs": "fn f() {}\n",
        })
        self.assertEqual(log_lint.run(root, []), [])

    def test_a_log_dependency_is_refused(self):
        for manifest in [
            '[dependencies]\nlog = "0.4"\n',
            '[dependencies]\nlogs = { package = "log", version = "0.4" }\n',
            '[dependencies.log]\nversion = "0.4"\n',
            '[target.\'cfg(windows)\'.dependencies]\nlog = "0.4"\n',
            '[dependencies]\nlog.workspace = true\n',
            '[dependencies]\nlog.version = "0.4"\n',
            '[dependencies]\n"log" = "0.4"\n',
        ]:
            with self.subTest(manifest=manifest):
                root = self.tree({"crates/a/Cargo.toml": manifest, "crates/a/src/lib.rs": "fn f() {}\n"})
                self.assertEqual(len(log_lint.run(root, [])), 1, manifest)
        root = self.tree({
            "crates/a/Cargo.toml": '[dependencies]\nlogos = "1"\n[dev-dependencies]\nlog = "0.4"\n',
            "crates/a/src/lib.rs": "fn f() {}\n",
        })
        self.assertEqual(log_lint.run(root, []), [])

    def test_the_list_may_not_grow_against_the_base(self):
        base = 'NOT_YET_SWEPT = [\n    "a.rs",\n    "b.rs",\n]\n'
        self.assertEqual(log_lint.listed_in(base), ["a.rs", "b.rs"])
        self.assertEqual(log_lint.grown(["a.rs", "b.rs"], ["a.rs"]), [])
        self.assertEqual(len(log_lint.grown(["a.rs"], ["a.rs", "c.rs"])), 1)
        # A base without the script (or the list) has nothing to compare.
        self.assertEqual(log_lint.grown(None, ["c.rs"]), [])
        self.assertIsNone(log_lint.listed_in("X = 1\n"))

    def test_every_dependency_table_is_walked(self):
        for manifest in [
            '[target.\'cfg(target_os = "windows")\'.dependencies.log]\nversion = "0.4"\n',
            '[target.\'cfg(unix)\'.build-dependencies]\nlog = "0.4"\n',
            '[build-dependencies]\nlog = "0.4"\n',
            'dependencies = { log = "0.4" }\n',
            '[dependencies]\nx = { package = "log", version = "0.4" }\n',
            '[target.\'cfg(windows)\'.dependencies]\nt = { package = "tracing", version = "0.1" }\n',
            'build-dependencies = { t = { package = "tracing" } }\n',
            '[dependencies]\nwslog = { workspace = true }\n',
        ]:
            with self.subTest(manifest=manifest):
                root = self.tree({
                    "Cargo.toml": '[workspace.dependencies]\nwslog = { package = "log", version = "0.4" }\n',
                    "crates/a/Cargo.toml": manifest,
                    "crates/a/src/lib.rs": "fn f() {}\n",
                })
                self.assertEqual(len(log_lint.run(root, [])), 1, manifest)
        # Dev-dependencies, under a target too, `tracing` by its name, and
        # a dependency named `log` that is another crate.
        root = self.tree({
            "crates/a/Cargo.toml": '[dependencies]\nlog = { package = "x", version = "1" }\n',
            "crates/a/src/lib.rs": "fn f() {}\n",
        })
        self.assertEqual(log_lint.run(root, []), [])
        root = self.tree({
            "crates/a/Cargo.toml": (
                '[dependencies]\ntracing = "0.1"\n'
                '[target.\'cfg(unix)\'.dev-dependencies]\nlog = "0.4"\n'
                '[dev-dependencies]\nt = { package = "tracing" }\n'
            ),
            "crates/a/src/lib.rs": "fn f() {}\n",
        })
        self.assertEqual(log_lint.run(root, []), [])

    def test_the_bench_manifest_is_checked(self):
        root = self.tree({"bench/Cargo.toml": '[dependencies]\nlog = "0.4"\n'})
        self.assertEqual(len(log_lint.run(root, [])), 1)

    def test_an_unparseable_manifest_fails_closed(self):
        root = self.tree({"crates/a/Cargo.toml": "[dependencies\nlog = \n", "crates/a/src/lib.rs": "fn f() {}\n"})
        got = log_lint.run(root, [])
        self.assertEqual(len(got), 1, got)
        self.assertIn("doesn't parse", got[0])

    def test_an_unreadable_base_list_fails_closed(self):
        exempt = {("crates/log/src/dispatch.rs", "tracing"): "x"}
        ok = 'NOT_YET_SWEPT = ["a.rs"]\nEXEMPT = {("crates/log/src/dispatch.rs", "tracing"): "x"}\n'
        self.assertEqual(log_lint.against_base(ok, ["a.rs"], exempt), [])
        # No script at the base: nothing to compare.
        self.assertEqual(log_lint.against_base(None, ["a.rs"], exempt), [])
        for source in [
            "NOT_YET_SWEPT = sorted(FILES)\nEXEMPT = {}\n",
            'EXEMPT = {}\n',
            "NOT_YET_SWEPT = [\n",
            'NOT_YET_SWEPT = ["a.rs"]\nEXEMPT = dict(x=1)\n',
        ]:
            with self.subTest(source=source):
                self.assertNotEqual(log_lint.against_base(source, ["a.rs"], exempt), [], source)

    def test_the_script_reads_its_own_lists(self):
        # The next pull request's base is this copy: its lists must read
        # back, whatever form they're written in.
        own = Path(log_lint.__file__).read_text(encoding="utf-8")
        self.assertEqual(log_lint.against_base(own, log_lint.NOT_YET_SWEPT, log_lint.EXEMPT), [])
        for form in ["NOT_YET_SWEPT = []", "NOT_YET_SWEPT: list[str] = []"]:
            self.assertEqual(log_lint.listed_in(form), [], form)
        # Declared without a value: unreadable, so the base check fails closed.
        self.assertIsNone(log_lint.listed_in("NOT_YET_SWEPT: list[str]"))
        self.assertNotEqual(
            log_lint.against_base("NOT_YET_SWEPT: list[str]\nEXEMPT = {}\n", [], {}), []
        )

    def test_exempt_may_not_grow_against_the_base(self):
        base = 'NOT_YET_SWEPT = []\nEXEMPT = {("a.rs", "tracing"): "why"}\n'
        self.assertEqual(log_lint.against_base(base, [], {("a.rs", "tracing"): "why"}), [])
        self.assertEqual(log_lint.against_base(base, [], {}), [])
        got = log_lint.against_base(base, [], {("a.rs", "tracing"): "why", ("b.rs", "tracing"): "new"})
        self.assertEqual(len(got), 1, got)
        self.assertIn("EXEMPT", got[0])

    def test_a_base_that_doesnt_resolve_fails(self):
        root = Path(__file__).resolve().parents[2]
        with self.assertRaises(log_lint.BaseUnreadable):
            log_lint.base_source(root, "refs/heads/no-such-branch-for-log-lint")

    def test_the_repository_is_clean(self):
        root = Path(__file__).resolve().parents[2]
        self.assertEqual(log_lint.run(root), [])



class SecretPath(unittest.TestCase):
    """The ways around `log_event!` to the outputs, and to the setup token."""

    DECLARED_IN = "crates/lodestar/src/logging/events.rs"

    def secret(self, code: str, path: str = "crates/x/src/lib.rs", known: set[str] | None = None) -> list[str]:
        out = log_lint.check_source(path, code, **({"known": known} if known else {}))
        return [f for f in out if any(w in f for w in ("emit", "SetupToken", "Record", "named on its own", "handed on", "macro's path"))]

    def test_a_direct_emit_and_its_imports_are_refused(self):
        for code in [
            "fn f() { lodestar_log::emit(&E::EVENT, &[]); }",
            "fn f() { ::lodestar_log::emit(&E::EVENT, &[]); }",
            "fn f() { crate::m::lodestar_log::emit(&E::EVENT, &[]); }",
            "fn f() { lodestar_log::r#emit(&E::EVENT, &[]); }",
            "use lodestar_log::emit;",
            "use lodestar_log::{Name, emit};",
            "use lodestar_log::*;",
            "use lodestar_log as l;\nfn f() { l::emit(&E::EVENT, &[]); }",
            "use lodestar_log as l;\nuse l::*;\nfn f() { emit(&E::EVENT, &[]); }",
            "use l::emit;\nuse lodestar_log as l;\nfn f() { emit(&E::EVENT, &[]); }",
            "extern crate lodestar_log as k;\nuse k as l;\nuse l::{self, *};\nfn f() {}",
            "extern crate lodestar_log as l;\nfn f() { l::emit(&E::EVENT, &[]); }",
        ]:
            with self.subTest(code=code):
                self.assertTrue(self.secret(code), code)

    def test_log_event_and_other_emits_pass(self):
        for code in [
            "fn f() { lodestar_log::log_event!(E, size = 3u64); }",
            "use lodestar_log::{Name, log_event};",
            "fn f() { web_build::emit(&b, &out); emit(out, w); }",
            "use lodestar_log as l;\nfn f() { l::log_event!(E); }",
        ]:
            with self.subTest(code=code):
                self.assertEqual(self.secret(code), [], code)

    def test_a_setup_token_outside_its_event_is_refused(self):
        for code in [
            "fn f() { let t = lodestar_log::SetupToken(&token); }",
            "fn f() { lodestar_log::log_event!(OTHER, token = lodestar_log::SetupToken(&t)); }",
            "fn f() { lodestar_log::log_event!(evil::AUTH_SETUP_TOKEN, token = lodestar_log::SetupToken(&t)); }",
            "fn f() { let t = opt.map(lodestar_log::SetupToken); }",
            "fn f() { let t = lodestar_log::SetupToken { 0: s }; }",
            "fn f() { let t = lodestar_log::SetupToken::<'static>(s); }",
            "use lodestar_log::SetupToken as T;",
            'lodestar_log::catalogue! { "x"; E { id: "x.e", component: Auth, level: Warn, message: "m", fields: { token: SetupToken } } }',
            # Its id in a comment or the event's name doesn't make another file the declaration.
            'lodestar_log::catalogue! { "x"; AUTH_SETUP_TOKEN { id: "x.e", component: Auth, level: Warn, // id: "auth.setup_token"\n message: "m", fields: { token: SetupToken } } }',
        ]:
            with self.subTest(code=code):
                self.assertTrue(self.secret(code), code)

    def test_the_setup_token_event_passes(self):
        call = (
            "fn f() { lodestar_log::log_event!(crate::logging::events::AUTH_SETUP_TOKEN, "
            "token = lodestar_log::SetupToken(&t), address = lodestar_log::Listen(a)); }"
        )
        declaration = (
            'lodestar_log::catalogue! { "x"; AUTH_SETUP_TOKEN { id: "auth.setup_token", component: Auth, '
            'level: Warn, message: "m", fields: { token: SetupToken, address: Label } } }'
        )
        self.assertEqual(self.secret(call, "crates/lodestar/src/services.rs"), [])
        self.assertEqual(self.secret(declaration, self.DECLARED_IN), [])
        self.assertTrue(self.secret(declaration, "crates/lodestar/src/other.rs"))
        for code in [
            "use lodestar_log::SetupToken;",
            '#[cfg(test)]\nmod tests { fn f() { let t = lodestar_log::SetupToken("x"); } }',
        ]:
            with self.subTest(code=code):
                self.assertEqual(self.secret(code), [], code)

    def test_only_the_token_field_of_its_event_passes(self):
        head = "fn f() { lodestar_log::log_event!(crate::logging::events::AUTH_SETUP_TOKEN, "
        services = "crates/lodestar/src/services.rs"
        self.assertEqual(self.secret(head + "address = a, token = lodestar_log::SetupToken(&t)); }", services), [])
        for rest in [
            "token = t, address = lodestar_log::SetupToken(&t)); }",
            "token = t, other = { let s = lodestar_log::SetupToken(&t); s }); }",
            "token == lodestar_log::SetupToken(&t)); }",
        ]:
            with self.subTest(rest=rest):
                self.assertTrue(self.secret(head + rest, services), rest)

    def test_only_its_event_s_fields_declare_it(self):
        event = 'AUTH_SETUP_TOKEN {{ id: "auth.setup_token", component: Auth, level: Warn, message: "m", fields: {{ {f} }} }}'
        catalogue = 'lodestar_log::catalogue! {{ "x"; {events} }}'
        ok = catalogue.format(events=event.format(f="token: SetupToken, address: Label"))
        self.assertEqual(self.secret(ok, self.DECLARED_IN), [])
        other = 'OTHER { id: "x.o", component: Auth, level: Warn, message: "m", fields: { token: SetupToken } }'
        for code in [
            catalogue.format(events=event.format(f="address: Label") + " " + other),
            catalogue.format(events=event.format(f="address: Label")) + "\nstruct S { token: SetupToken }",
        ]:
            with self.subTest(code=code):
                self.assertTrue(self.secret(code, self.DECLARED_IN), code)

    def test_a_glob_import_names_what_it_brings_in(self):
        self.assertEqual(self.secret("use lodestar_log::url::*;"), [])
        self.assertTrue(any("glob" in f for f in self.secret("use lodestar_log::*;")))
        self.assertTrue(any("imports `lodestar_log::emit`" in f for f in self.secret("use lodestar_log::emit;")))

    def test_log_check_case_4(self):
        self.assertTrue(self.secret("fn f() { l::emit(&E::EVENT, &[]); }", known={"l"}))
        self.assertTrue(self.secret("use crate::m::l::emit;", known={"l"}))
        self.assertEqual(self.secret("fn f() { l::emit(&E::EVENT, &[]); }"), [])
        # A name declared elsewhere counts in paths only.
        self.assertEqual(self.secret("fn f() { let l = 3; g(l); }", known={"l"}), [])
        self.assertTrue(self.secret("fn f() { m!(super::l); }", known={"l"}))
        self.assertTrue(self.secret("use crate::a::l;\nfn f() { m!(l); }", known={"l"}))
        self.assertTrue(self.secret("fn f() { m!(l); }", known=None) == [])
        root = Path(tempfile.mkdtemp())
        (root / "crates/x/src").mkdir(parents=True)
        (root / "crates/x/src/a.rs").write_text("pub use lodestar_log as l;\n")
        (root / "crates/x/src/b.rs").write_text("fn f() { crate::a::l::emit(&E::EVENT, &[]); }\n")
        self.assertTrue(any("b.rs" in p and "emit" in p for p in log_lint.run(root, not_yet=[])))
        # A chain of names over several files, in any order.
        chain = Path(tempfile.mkdtemp())
        (chain / "crates/x/src").mkdir(parents=True)
        (chain / "crates/x/src/z.rs").write_text("pub use lodestar_log as a1;\n")
        for i, f in zip(range(2, 7), "yxwvu"):
            (chain / f"crates/x/src/{f}.rs").write_text(f"pub use crate::{chr(ord(f) + 1)}::a{i - 1} as a{i};\n")
        (chain / "crates/x/src/t.rs").write_text("fn f() { a6::emit(&E::EVENT, &[]); }\n")
        self.assertTrue(any("t.rs" in p and "emit" in p for p in log_lint.run(chain, not_yet=[])))

    def test_log_check_case_1(self):
        for code in [
            "fn f() { let r = lodestar_log::Record { event: &E::EVENT, fields: &[] }; }",
            "use lodestar_log::Record;\nfn f() { let r = Record { event: &E::EVENT, fields: &[] }; }",
            "use lodestar_log::{Record};\nfn f() { let r = Record::<'_> { event: &E::EVENT, fields: &[] }; }",
            "use lodestar_log::Record as R;",
            "use lodestar_log::Record;",
            "use lodestar_log::r#Record;",
            "fn f() { let r = ::lodestar_log::Record { event: &E::EVENT, fields: &[] }; }",
            "fn f() { let r = lodestar_log::r#Record { event: &E::EVENT, fields: &[] }; }",
            "fn f() { m!(lodestar_log::Record); }",
            "fn f() { let r = lodestar_log::Record::<'_> { event: &E::EVENT, fields: &[] }; }",
            "pub use lodestar_log::Record;",
            "pub(crate) use lodestar_log::Record;",
            "type R<'a> = (lodestar_log::Record<'a>);",
            "type R<'a> = lodestar_log::Record<'a>;",
            "use lodestar_log::Record;\ntype R<'a> = Record<'a>;",
        ]:
            with self.subTest(code=code):
                self.assertTrue(self.secret(code), code)
        for code in [
            "struct Record { a: u8 }\nfn f() { let r = Record { a: 1 }; }",
            "fn record(&self, r: &lodestar_log::Record<'_>) {}",
        ]:
            with self.subTest(code=code):
                self.assertEqual(self.secret(code), [], code)
        self.assertEqual(self.secret("fn record(&self, r: &::lodestar_log::Record<'_>) {}"), [])
        self.assertEqual(self.secret("fn record(&self, r: &lodestar_log::Record) {}"), [])
        self.assertEqual(self.secret("use lodestar_log::Record;", "crates/lodestar/src/logging/mod.rs"), [])
        self.assertTrue(self.secret("pub use lodestar_log::Record;", "crates/lodestar/src/logging/mod.rs"))
        built = "fn f() { let r = lodestar_log::Record { event: &E::EVENT, fields: &[] }; }"
        self.assertEqual(self.secret(built, "crates/lodestar/src/logging/preview.rs"), [])

    def test_log_check_case_2(self):
        for code in [
            "fn f() { m!(lodestar_log); }",
            "macro_rules! m { ($c:ident) => { $c::emit(&E::EVENT, &[]) } }",
            "macro_rules! m { ($c:path) => { $c::Record { event: e, fields: f } } }",
            "macro_rules! m { ($($p:tt)*) => { $($p)*::emit(&E, &[]) } }\nfn f() { m!(::lodestar_log); }",
            "macro_rules! m { ($f:ident) => { lodestar_log::$f(&E, &[]) } }\nfn f() { m!(emit); }",
            "macro_rules! m { ($c:path) => { $c::{emit}(&E, &[]) } }",
        ]:
            with self.subTest(code=code):
                self.assertTrue(self.secret(code), code)
        for code in ["extern crate lodestar_log;", "use lodestar_log::{self, Name};", "fn f() { lodestar_log::log_event!(E); }"]:
            with self.subTest(code=code):
                self.assertEqual(self.secret(code), [], code)

    def test_the_log_crate_itself_is_left_alone(self):
        code = "pub fn emit() {}\nfn f() { let t = SetupToken(\"x\"); }"
        self.assertEqual(self.secret(code, "crates/log/src/value.rs"), [])
        self.assertTrue(self.secret(code, "crates/lodestar/src/x.rs"))

if __name__ == "__main__":
    unittest.main()
