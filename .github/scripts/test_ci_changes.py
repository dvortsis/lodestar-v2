#!/usr/bin/env python3
"""Tests for the web / e2e / infra applicability rules in ci_changes.py.

Run: python3 .github/scripts/test_ci_changes.py
"""

import base64
import hashlib
import io
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import unittest.mock
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import ci_changes  # noqa: E402


def applies(path: str) -> tuple[bool, bool]:
    return bool(ci_changes.WEB.match(path)), bool(ci_changes.E2E.match(path))


class Applicability(unittest.TestCase):
    def test_docs_only_skips_both(self):
        for f in ["README.md", "docs/architecture.md", "docs/decisions/x.md", "runner/README.md", ".github/workflows/ci.yml"]:
            self.assertEqual(applies(f), (False, False), f)

    def test_rust_only_skips_web_but_api_runs_e2e(self):
        self.assertEqual(applies("crates/dht/src/lib.rs"), (False, False))
        self.assertEqual(applies("crates/api/src/lib.rs"), (False, True))

    def test_web_inputs_apply_to_both(self):
        for f in ["web/src/app.css", "web/src/lib/api/openapi.json", "brand/source/logo.svg",
                  "crates/lodestar/src/settings/golden/settings_index.txt", "crates/search/src/query.rs",
                  "docs/design-tokens.md", "docs/themes.md", ".github/scripts/ci_changes.py"]:
            self.assertEqual(applies(f), (True, True), f)

    def test_each_workflow_applies_to_itself_only(self):
        self.assertEqual(applies(".github/workflows/web.yml"), (True, False))
        self.assertEqual(applies(".github/workflows/e2e.yml"), (False, True))


class Infra(unittest.TestCase):
    def test_only_infra_paths_match(self):
        for f in ["infra/aws/expiration-guard/deployed/index.py", "infra/akamai/terraform/main.tf",
                  "infra/akamai/terraform/scripts/Deploy.ps1", ".github/workflows/fleet.yml",
                  ".github/workflows/operator-wake.yml", ".github/workflows/operator-injection.yml",
                  ".github/workflows/operator-apply.yml", ".github/workflows/operator-tripwire.yml",
                  ".github/workflows/operator-tripwire-sweep.yml"]:
            self.assertTrue(ci_changes.INFRA.match(f), f)
        for f in [".agents/skills/lodestar-fleet/SKILL.md", "crates/infra/src/lib.rs", "web/src/infra.ts",
                  ".github/workflows/fleet.yml.bak", ".github/workflows/operator-tripwire.yml.bak"]:
            self.assertFalse(ci_changes.INFRA.match(f), f)


class InfraWorkflows(unittest.TestCase):
    """test_workflow.py reads every workflow, so any of them turns infra on (X-infra-filter-workflows)."""

    def test_every_workflow_file_in_the_repo_turns_infra_on(self):
        files = sorted(p.name for p in (ci_changes.ROOT / ".github/workflows").iterdir() if p.suffix in {".yml", ".yaml"})
        self.assertIn("web.yml", files)
        for name in files:
            self.assertTrue(ci_changes.INFRA.match(f".github/workflows/{name}"), name)

    def test_an_unrelated_or_new_workflow_turns_infra_on_and_near_misses_dont(self):
        for f in [".github/workflows/web.yml", ".github/workflows/release.yml", ".github/workflows/a-new-one.yml",
                  ".github/workflows/x.yaml", ".github/workflows/ci.yml"]:
            self.assertTrue(ci_changes.INFRA.match(f), f)
        for f in [".github/workflows/web.yml.bak", ".github/workflows/sub/web.yml", ".github/workflows/README.md",
                  ".github/workflows", ".github/scripts/test_ci_changes.py", ".github/actions/x/action.yml",
                  "x/.github/workflows/web.yml"]:
            self.assertFalse(ci_changes.INFRA.match(f), f)

    def test_the_operations_docs_turn_infra_on_but_not_the_imports_folder(self):
        for f in ["docs/operations/cloud-fleet-runbook.md", "docs/operations/lodestar-cloud-assets.md"]:
            self.assertTrue(ci_changes.INFRA.match(f), f)
        for f in ["docs/operations", "docs/operations/", "docs/operationsx/a.md", "docs/operations/imports/x.md",
                  "docs/operations/imports/pilots/smoke/smoke.py", "docs/architecture.md", "docs/user/01-install.md"]:
            self.assertFalse(ci_changes.INFRA.match(f), f)


class FleetTestInputs(unittest.TestCase):
    """infra/fleet/tests read the crawler's switches from config.rs and the collector's
    SWITCH_ENV, so a change to either runs them (X-backoff-escalate-passthrough: #1029
    added a switch to config.rs and merged without the infra job)."""

    def test_the_switch_sources_turn_infra_on_and_near_misses_dont(self):
        for f in ["crates/lodestar/src/config.rs", "docs/soak/tools/linux/collect.py",
                  "docs/soak/tools/analyze_cr.py", "docs/soak/tools/linux/README.md"]:
            self.assertTrue(ci_changes.INFRA.match(f), f)
        for f in ["crates/lodestar/src/config.rs.bak", "crates/lodestar/src/config/mod.rs",
                  "crates/lodestar/src/main.rs", "docs/soak/README.md", "docs/soak/toolsx/a.py"]:
            self.assertFalse(ci_changes.INFRA.match(f), f)


class FleetEmergencyDown(unittest.TestCase):
    def test_the_workflow_turns_infra_on_and_near_misses_dont(self):
        self.assertTrue(ci_changes.INFRA.match(".github/workflows/fleet-emergency-down.yml"))
        for f in [".github/workflows/fleet-emergency-down.yml.bak", ".github/workflows/fleet-emergency-down.yml/x"]:
            self.assertFalse(ci_changes.INFRA.match(f), f)


class CompanionFiles(unittest.TestCase):
    def test_the_rules_and_the_docs_quoting_them_turn_infra_on(self):
        for f in ["packaging/companions/gluetun-post-rules.txt", "docs/user/03-keep-lodestar-safe.md", "docs/operations.md"]:
            self.assertTrue(ci_changes.INFRA.match(f), f)
        for f in ["packaging/companions/gluetun-post-rules.txt.bak", "docs/operations.md.bak", "docs/user/03-keep-lodestar-safe.mdx"]:
            self.assertFalse(ci_changes.INFRA.match(f), f)

    def test_the_packaging_copy_turns_the_rust_jobs_on(self):
        for f in ["packaging/companions/gluetun-post-rules.txt", "packaging/companions/compose/gluetun.yml",
                  "packaging/companions/unraid/gluetun/my-gluetun.xml"]:
            self.assertTrue(ci_changes.RUST_ALSO.match(f), f)
        for f in ["packaging/companions-x/a", "packaging/companions/README.md",
                  "packaging/companions/gluetun-post-rules.txt.bak"]:
            self.assertFalse(ci_changes.RUST_ALSO.match(f), f)


class RustPackagingInputs(unittest.TestCase):
    def test_the_packaging_files_rust_reads_turn_the_rust_jobs_on(self):
        for f in ["packaging/windows/main.wxs", "packaging/windows/portable/Start Lodestar.cmd",
                  "packaging/windows/build-msi.ps1", "packaging/windows/join-ca/x.ps1", "packaging/unraid/x.ps1",
                  "packaging/keys/lodestar-release.pub", "packaging/keys/lodestar-recovery.pub"]:
            self.assertTrue(ci_changes.RUST_ALSO.match(f), f)

    def test_near_misses_dont(self):
        for f in ["packaging/windows/main.wxs.bak", "packaging/windows/join.wxs", "packaging/windows/x.ps1.txt",
                  "packaging/windows/portable/Start Lodestar.cmd.bak", "packaging/windows/portable/other.cmd",
                  "packaging/keysx/a.pub", "packaging/keys/README.md", "packaging/keys/sub/a.pub",
                  "packaging/companions/compose-old/a.yml", "packaging/companions/unraid",
                  "packaging/companions/composed.yml"]:
            self.assertFalse(ci_changes.RUST_ALSO.match(f), f)


class RustDocsInputs(unittest.TestCase):
    def test_the_docs_rust_reads_turn_the_rust_jobs_on(self):
        for f in ["docs/metrics.md", "docs/query-language.md", "docs/legal/legal-notice.md",
                  "docs/operations/imports/bitmagnet-restore/reader-role.sql"]:
            self.assertTrue(ci_changes.RUST_ALSO.match(f), f)

    def test_the_user_guide_is_not_one_of_them(self):
        # Its one Rust reader runs in the small rust-docs job instead.
        for f in ["docs/user/03-keep-lodestar-safe.md", "docs/user/images/x.png", "docs/user/README.md"]:
            self.assertFalse(ci_changes.RUST_ALSO.match(f), f)
            self.assertTrue(ci_changes.USER_GUIDE.match(f), f)

    def test_near_misses_dont(self):
        for f in ["docs/metrics-old.md", "docs/metrics.md.bak", "docs/query-language.md.bak", "docs/user-notes.md",
                  "docs/legal/README.md", "docs/legal/legal-notice.md.bak", "docs/operations.md",
                  "docs/operations/imports/bitmagnet-restore/README.md", "docs/architecture.md"]:
            self.assertFalse(ci_changes.RUST_ALSO.match(f), f)


class UnsafeCheckInputs(unittest.TestCase):
    def test_the_check_and_any_rust_file_turn_the_rust_jobs_on(self):
        for f in [".github/scripts/unsafe_policy.py", ".github/scripts/test_unsafe_policy.py",
                  "docs/reviews/x/evidence.rs", "tools/new/src/main.rs",
                  ".Cargo/config.toml", "fuzz/.cargo/Config.toml", "Rust-Toolchain.toml",
                  "fuzz/rust-toolchain", "cargo.toml", "crates/x/CARGO.LOCK",
                  ".github/workflows/unsafe-policy-guard.yml"]:
            self.assertTrue(ci_changes.RUST_ALSO.match(f), f)

    def test_near_misses_dont(self):
        for f in [".github/scripts/unsafe_policy.md", "docs/notes.rs.md", "docs/rs", "web/src/x.rsx",
                  "docs/cargo/notes.md", "docs/rust-toolchain.md", "docs/cargo.toml.md"]:
            self.assertFalse(ci_changes.RUST_ALSO.match(f), f)


class UserGuideReaders(unittest.TestCase):
    """The rust-docs job runs the guide's one Rust reader. A second reader must join it, or put
    `docs/user/` back in RUST_ALSO."""

    READERS = {"crates/sources-plugins/tests/safety.rs"}
    # A full link to the guide on GitHub, as a message may give, reads no file.
    LINK = re.compile(r"https://github\.com/dvortsis/lodestar-v2/(?:blob|tree)/[\w.-]+/docs/user/")

    @classmethod
    def names_the_guide(cls, text):
        return "docs/user" in cls.LINK.sub("", text)

    def test_a_link_hides_only_itself(self):
        link = '"https://github.com/dvortsis/lodestar-v2/blob/main/docs/user/02-x.md#y"'
        read = 'include_str!("../../../docs/user/02-x.md")'
        self.assertFalse(self.names_the_guide(f"const A: &str = {link};"))
        self.assertTrue(self.names_the_guide(f"let a = ({link}, {read});"))
        self.assertTrue(self.names_the_guide(f"const A: &str = {link};\nconst B: &str = {read};"))
        for near in ["https://github.com/other/lodestar-v2/blob/main/docs/user/x.md",
                     "https://github.com/dvortsis/lodestar-v2/../docs/user/x.md", "docs/user/x.md"]:
            with self.subTest(near=near):
                self.assertTrue(self.names_the_guide(near))

    def test_only_the_known_rust_file_reads_the_guide(self):
        found = set()
        for top in ("crates", "bench", "fuzz"):
            for path in (ci_changes.ROOT / top).rglob("*.rs"):
                if "target" in path.parts:
                    continue
                text = path.read_text(encoding="utf-8", errors="replace")
                if self.names_the_guide(text):
                    found.add(path.relative_to(ci_changes.ROOT).as_posix())
        self.assertEqual(
            found,
            self.READERS,
            "A Rust file reads docs/user/: add it to READERS and make the rust-docs job run it "
            "(.github/workflows/ci.yml), or put `^docs/user/` back in RUST_ALSO (ci_changes.py).",
        )


class ChangedFileList(unittest.TestCase):
    def test_nul_separated_output_keeps_a_path_with_a_space_whole(self):
        raw = "crates/a/src/lib.rs\0packaging/windows/portable/Start Lodestar.cmd\0docs/user/x.md\0"
        changed = ci_changes.parse_changed(raw)
        self.assertEqual(changed, ["crates/a/src/lib.rs", "packaging/windows/portable/Start Lodestar.cmd",
                                   "docs/user/x.md"])
        self.assertTrue(any(ci_changes.RUST_ALSO.match(f) for f in ["packaging/windows/portable/Start Lodestar.cmd"]))
        self.assertTrue(any(ci_changes.RUST_ALSO.match(f) for f in changed))

    def test_a_launcher_only_change_turns_rust_on_end_to_end(self):
        # Through the real entry point: a git repo whose only change is the launcher.
        with tempfile.TemporaryDirectory() as d:
            def git(*a):
                subprocess.run(["git", "-C", d, "-c", "user.name=t", "-c", "user.email=t@t", *a], check=True,
                               capture_output=True)
            git("init", "-q", "-b", "main")
            Path(d, "a.txt").write_text("a")
            git("add", "-A"); git("commit", "-qm", "base")
            git("checkout", "-qb", "pr")
            launcher = Path(d, "packaging/windows/portable/Start Lodestar.cmd")
            launcher.parent.mkdir(parents=True)
            launcher.write_text("x")
            git("add", "-A"); git("commit", "-qm", "pr")
            raw = subprocess.run(["git", "-C", d, "diff", "--no-renames", "--name-only", "-z", "main...pr"],
                                 check=True, capture_output=True, text=True).stdout
        self.assertEqual(ci_changes.parse_changed(raw), ["packaging/windows/portable/Start Lodestar.cmd"])


class UpdateManifest(unittest.TestCase):
    def test_the_builder_release_yml_and_the_verifier_apply(self):
        for f in [".github/scripts/update_manifest.py", ".github/scripts/install_minisign.sh",
                  ".github/scripts/publish_release.py", ".github/scripts/test_publish_release.py",
                  "docs/releases/v0.6.0.update.json", ".github/scripts/test_update_manifest.py",
                  ".github/workflows/release.yml", "crates/update/src/doc.rs", "crates/update/examples/verify_envelope.rs"]:
            self.assertTrue(ci_changes.UPDATE_MANIFEST.match(f), f)

    def test_other_paths_dont(self):
        for f in ["crates/updater/x.rs", "crates/lodestar/src/update/engine.rs", ".github/workflows/freshness.yml",
                  "docs/decisions/2026-11-08-PK-manifest.md", "docs/releases/v0.6.0.md", ".github/scripts/update_manifest.pyc"]:
            self.assertFalse(ci_changes.UPDATE_MANIFEST.match(f), f)


class CompanionPins(unittest.TestCase):
    def test_the_tool_and_what_its_tests_read_apply(self):
        for f in ["tools/companion-pins/pin.py", "tools/companion-pins/keys/README.md", ".github/workflows/companion-pins.yml",
                  "crates/companions/data/catalogue.json", "crates/companions/src/catalogue.rs",
                  "crates/lodestar/src/update/check.rs"]:
            self.assertTrue(ci_changes.COMPANION_PINS.match(f), f)

    def test_near_misses_dont(self):
        for f in ["tools/companion-pinsX/pin.py", "tools/companion-pins", ".github/workflows/companion-pins.yml.bak",
                  "crates/companions/data/catalogue.json.orig", "crates/companions/src/catalogue.rs.bak",
                  "crates/companions/src/manager.rs", "crates/lodestar/src/update/download.rs",
                  "docs/decisions/2026-11-11-CMP-13.md"]:
            self.assertFalse(ci_changes.COMPANION_PINS.match(f), f)


class TestShards(unittest.TestCase):
    def test_the_shard_script_and_its_tests_run_the_rust_jobs(self):
        for f in [".github/scripts/test_shards.py", ".github/scripts/test_test_shards.py"]:
            self.assertTrue(ci_changes.RUST_ALSO.match(f), f)

    def test_near_misses_dont(self):
        for f in [".github/scripts/test_shards.py.orig", "docs/test_shards.py", ".github/scripts/test_test_test_shards.py"]:
            self.assertFalse(ci_changes.RUST_ALSO.match(f), f)


class Advisories(unittest.TestCase):
    def test_the_lockfile_deny_toml_and_the_ci_files_apply(self):
        for f in ["Cargo.lock", "fuzz/Cargo.lock", "deny.toml", ".github/workflows/ci.yml", ".github/scripts/ci_changes.py"]:
            self.assertTrue(ci_changes.ADVISORIES.match(f), f)

    def test_every_manifest_applies(self):
        # A crate's manifest can change what fuzz/Cargo.lock must hold while
        # Cargo.lock stays as it was, so the job's --locked run must see it.
        for f in ["Cargo.toml", "crates/store/Cargo.toml", "crates/sources-plugins/Cargo.toml", "fuzz/Cargo.toml", "bench/Cargo.toml"]:
            self.assertTrue(ci_changes.ADVISORIES.match(f), f)

    def test_near_misses_dont(self):
        for f in ["crates/store/src/Cargo.toml", "docs/Cargo.toml", "Cargo.toml.orig", "fuzz/Cargo.lock.orig", "Cargo.lock.orig", "deny.toml.bak",
                  "docs/deny.toml", ".github/workflows/web.yml", ".github/scripts/test_ci_changes.py",
                  "crates/store/src/lib.rs", "docs/decisions/2026-11-13-X-ci-advisories.md"]:
            self.assertFalse(ci_changes.ADVISORIES.match(f), f)


class Unraid(unittest.TestCase):
    def test_the_templates_and_validator_apply(self):
        for f in ["packaging/unraid/lodestar.xml", "packaging/unraid/validate.py", "packaging/unraid/test_validate.py"]:
            self.assertTrue(ci_changes.UNRAID.match(f), f)

    def test_near_misses_dont(self):
        for f in ["packaging/unraidX/validate.py", "packaging/icons/lodestar-256.png", "packaging/docker/Dockerfile",
                  "docs/user/02-install-lodestar-on-unraid-and-docker.md"]:
            self.assertFalse(ci_changes.UNRAID.match(f), f)


class ConcurrencyCheckRunsOnEveryPullRequest(unittest.TestCase):
    """test_workflow_concurrency.py reads ci.yml, web.yml and e2e.yml. It runs in the `changes` job, which
    every pull request runs, because the Rust jobs it used to sit behind skip a web.yml-only PR
    (X-workflow-tests-filter)."""

    SCRIPT = "python3 .github/scripts/test_workflow_concurrency.py"

    def ci_text(self):
        return (ci_changes.ROOT / ".github/workflows/ci.yml").read_text()

    def job_block(self, text, job):
        lines = text.splitlines()
        start = lines.index(f"  {job}:")
        end = next((i for i in range(start + 1, len(lines)) if re.match(r"  [A-Za-z0-9_-]+:", lines[i])), len(lines))
        return lines[start:end]

    def test_it_runs_once_in_the_changes_job_with_no_condition(self):
        text = self.ci_text()
        self.assertEqual(text.count("test_workflow_concurrency.py"), 1)
        block = self.job_block(text, "changes")
        steps = [i for i, line in enumerate(block) if self.SCRIPT in line]
        self.assertEqual(len(steps), 1)
        # A plain one-line step, and the job itself has no `if:` that could skip it.
        self.assertRegex(block[steps[0]], rf"^      - run: {re.escape(self.SCRIPT)}(\s+#.*)?$")
        following = block[steps[0] + 1] if steps[0] + 1 < len(block) else ""
        self.assertFalse(following.startswith("        "), following)  # no step-level `if:` or `env:` under it
        self.assertFalse([line for line in block if re.match(r"    if:", line)])

    def test_the_macos_nightlys_tests_run_on_every_pull_request_too(self):
        text, line = self.ci_text(), "      - run: python3 -I .github/scripts/test_macos_nightly.py"
        self.assertEqual(text.splitlines().count(line), 1)
        block = self.job_block(text, "changes")
        self.assertFalse(block[block.index(line) + 1].startswith("        "))

    def test_the_rust_gated_lint_job_no_longer_carries_it(self):
        self.assertFalse([line for line in self.job_block(self.ci_text(), "lint") if "test_workflow_concurrency" in line])

    def test_a_web_or_e2e_workflow_only_pr_still_skips_the_rust_jobs(self):
        run_pr = EndToEnd.run_pr
        for f in [".github/workflows/web.yml", ".github/workflows/e2e.yml"]:
            kv = run_pr(self, {f: "x"})
            self.assertEqual((kv["rust"], kv["infra"]), ("false", "true"), f)


class EndToEnd(unittest.TestCase):
    def test_docs_only_pr_reports_web_and_e2e_false(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = {**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1", "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
                   "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}

            def git(*a):
                return subprocess.run(["git", "-C", tmp, *a], check=True, capture_output=True, text=True, env=env).stdout.strip()

            git("init", "-q")
            git("commit", "-q", "--allow-empty", "-m", "base")
            base = git("rev-parse", "HEAD")
            (Path(tmp) / "docs").mkdir()
            (Path(tmp) / "docs/x.md").write_text("x")
            git("add", ".")
            git("commit", "-q", "-m", "docs")
            head = git("rev-parse", "HEAD")
            code = (
                f"import sys, pathlib; sys.path.insert(0, {str(HERE)!r}); import ci_changes; "
                f"ci_changes.ROOT = pathlib.Path({tmp!r}); ci_changes.packages = lambda: {{}}; "
                "ci_changes.FUZZ = []; ci_changes.main()"
            )
            out = subprocess.run([sys.executable, "-c", code, "pull_request", base, head, "[]"],
                                 check=True, capture_output=True, text=True, cwd=tmp).stdout
            kv = dict(line.split("=", 1) for line in out.splitlines())
            self.assertEqual((kv["web"], kv["e2e"]), ("false", "false"))
            self.assertEqual(kv["rust"], "false")
            self.assertEqual(kv["infra"], "false")
            self.assertEqual(kv["update_manifest"], "false")
            self.assertEqual(kv["companion_pins"], "false")
            self.assertEqual(kv["unraid"], "false")
            self.assertEqual(kv["advisories"], "false")

    def test_a_workflow_only_pr_runs_infra_and_a_change_outside_does_not(self):
        kv = self.run_pr({".github/workflows/web.yml": "x"})
        self.assertEqual((kv["infra"], kv["rust"], kv["rust_docs"]), ("true", "false", "false"))
        for f in ["docs/architecture.md", ".github/scripts/other.py", "web/src/app.css"]:
            self.assertEqual(self.run_pr({f: "x"})["infra"], "false", f)

    def test_a_lockfile_only_pr_runs_the_advisory_check(self):
        self.check_lockfile_only_pr("Cargo.lock")

    def test_a_fuzz_lockfile_only_pr_runs_the_advisory_check(self):
        self.check_lockfile_only_pr("fuzz/Cargo.lock")

    def check_lockfile_only_pr(self, lockfile):
        with tempfile.TemporaryDirectory() as tmp:
            env = {**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1", "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
                   "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}

            def git(*a):
                return subprocess.run(["git", "-C", tmp, *a], check=True, capture_output=True, text=True, env=env).stdout.strip()

            git("init", "-q")
            git("commit", "-q", "--allow-empty", "-m", "base")
            base = git("rev-parse", "HEAD")
            (Path(tmp) / lockfile).parent.mkdir(parents=True, exist_ok=True)
            (Path(tmp) / lockfile).write_text("# lock\n")
            git("add", ".")
            git("commit", "-q", "-m", "lock")
            head = git("rev-parse", "HEAD")
            code = (
                f"import sys, pathlib; sys.path.insert(0, {str(HERE)!r}); import ci_changes; "
                f"ci_changes.ROOT = pathlib.Path({tmp!r}); ci_changes.packages = lambda: {{}}; "
                "ci_changes.FUZZ = []; ci_changes.main()"
            )
            out = subprocess.run([sys.executable, "-c", code, "pull_request", base, head, "[]"],
                                 check=True, capture_output=True, text=True, cwd=tmp).stdout
            kv = dict(line.split("=", 1) for line in out.splitlines())
            self.assertEqual(kv["advisories"], "true")

    def run_pr(self, files: dict[str, str], labels: str = "[]", event: str = "pull_request",
               base: str | None = None) -> dict[str, str]:
        """ci_changes.py on a throwaway repo whose PR (or push, with `event`) adds `files`; no crates,
        so only the filters matter. `base` replaces the base commit's SHA (a push's `before`)."""
        with tempfile.TemporaryDirectory() as tmp:
            env = {**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1", "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
                   "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}

            def git(*a):
                return subprocess.run(["git", "-C", tmp, *a], check=True, capture_output=True, text=True, env=env).stdout.strip()

            git("init", "-q")
            git("commit", "-q", "--allow-empty", "-m", "base")
            base_sha = git("rev-parse", "HEAD")
            for name, text in files.items():
                path = Path(tmp) / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
            git("add", ".")
            git("commit", "-q", "-m", "pr")
            head = git("rev-parse", "HEAD")
            code = (
                f"import sys, pathlib; sys.path.insert(0, {str(HERE)!r}); import ci_changes; "
                f"ci_changes.ROOT = pathlib.Path({tmp!r}); ci_changes.packages = lambda: {{}}; "
                "ci_changes.FUZZ = []; ci_changes.main()"
            )
            out = subprocess.run([sys.executable, "-c", code, event, base_sha if base is None else base, head, labels],
                                 check=True, capture_output=True, text=True, cwd=tmp).stdout
        return dict(line.split("=", 1) for line in out.splitlines())

    def test_a_guide_only_pr_runs_the_small_job_not_the_rust_jobs(self):
        kv = self.run_pr({"docs/user/05-x.md": "x"})
        self.assertEqual((kv["rust"], kv["rust_docs"]), ("false", "true"))
        self.assertEqual(kv["test_os"], "[]")

    def test_a_guide_change_with_rust_runs_the_full_job_which_covers_it(self):
        # Cargo.lock stands in for a crate change (packages() is mocked empty here); it also sets rust.
        kv = self.run_pr({"docs/user/05-x.md": "x", "Cargo.lock": "# lock\n"})
        self.assertEqual(kv["rust"], "true")
        self.assertEqual(kv["rust_docs"], "false")

    def test_the_safety_guide_still_turns_infra_on(self):
        kv = self.run_pr({"docs/user/03-keep-lodestar-safe.md": "x"})
        self.assertEqual((kv["infra"], kv["rust"], kv["rust_docs"]), ("true", "false", "true"))

    def test_a_pr_that_doesnt_touch_the_guide_skips_it(self):
        self.assertEqual(self.run_pr({"docs/x.md": "x"})["rust_docs"], "false")

    def test_the_full_ci_label_runs_the_small_job_too(self):
        out = subprocess.run([sys.executable, str(HERE / "ci_changes.py"), "pull_request", "a", "b", '["full-ci"]'],
                             check=True, capture_output=True, text=True).stdout
        self.assertIn("rust_docs=true", out)

    def test_crash_exits_nonzero(self):
        # A bad base must fail the script (the workflow step then fails, not an empty output).
        r = subprocess.run([sys.executable, str(HERE / "ci_changes.py"), "pull_request", "0" * 40, "0" * 40, "[]"],
                           capture_output=True, text=True)
        self.assertNotEqual(r.returncode, 0)
        self.assertNotIn("web=", r.stdout)

    def test_non_pr_events_run_everything(self):
        out = subprocess.run([sys.executable, str(HERE / "ci_changes.py"), "push", "a", "b"],
                             check=True, capture_output=True, text=True).stdout
        self.assertIn("web=true", out)
        self.assertIn("e2e=true", out)
        self.assertIn("mmap_retention=true", out)
        self.assertIn("infra=true", out)
        self.assertIn("advisories=true", out)
        self.assertIn("rust_docs=true", out)
        self.assertIn("update_manifest=true", out)
        self.assertIn("companion_pins=true", out)
        self.assertIn("unraid=true", out)
        self.assertIn("windows_smoke=true", out)  # a push it can't tell (not commits here) runs it

    def test_the_full_ci_label_runs_the_advisory_check(self):
        out = subprocess.run([sys.executable, str(HERE / "ci_changes.py"), "pull_request", "a", "b", '["full-ci"]'],
                             check=True, capture_output=True, text=True).stdout
        self.assertIn("advisories=true", out)


class WindowsSmoke(unittest.TestCase):
    """The Windows service smoke (X-win-service-smoke): the update and service paths, on a PR and on
    a push to main alike; the nightly, a manual run and full-ci always."""

    def test_what_it_installs_and_drives_and_its_own_files_apply(self):
        for f in ["crates/lodestar/src/update/windows/helper.rs", "crates/lodestar/src/update/mod.rs",
                  "crates/lodestar/src/windows/service.rs", "crates/lodestar/src/cli/update_helper.rs",
                  "crates/lodestar/build.rs", "crates/lodestar/src/cli/mod.rs", "crates/lodestar/src/main.rs",
                  "crates/store/src/snapshots.rs", "crates/store/src/snapshots/claims.rs",
                  "crates/lodestar/Cargo.toml", "crates/lodestar/src/data_dir.rs",
                  "crates/winfs/src/windows.rs", "crates/winfs/Cargo.toml",
                  "crates/update/src/verify.rs", "crates/update/keys/lodestar-release.pub",
                  "packaging/windows/main.wxs", "packaging/windows/build-msi.ps1",
                  "crates/lodestar/tests/windows_service_smoke.rs",
                  "crates/lodestar/tests/fixtures/service-smoke/lodestar-release.pub",
                  ".github/scripts/windows_service_smoke_dump.ps1", ".github/workflows/ci.yml",
                  ".github/scripts/ci_changes.py"]:
            self.assertTrue(ci_changes.WINDOWS_SMOKE.match(f), f)

    def test_near_misses_dont(self):
        for f in ["crates/lodestar/src/updates.rs", "crates/lodestar/src/cli/update_helper.rs.bak",
                  "crates/lodestar/build.rs.bak", "crates/store/src/snapshots_x.rs", "crates/store/src/open.rs",
                  "crates/lodestar/src/cli/serve/mod.rs", "crates/store/Cargo.toml", "crates/lodestar/Cargo.toml.bak",
                  "crates/lodestar/src/data_dir.rs.orig", "crates/lodestar/tests/Cargo.toml",
                  "crates/winfsx/src/lib.rs",
                  "crates/lodestar/src/cli/serve.rs", "crates/updater/src/lib.rs", "packaging/linux/smoke.sh",
                  "crates/lodestar/tests/update_windows.rs", "crates/lodestar/tests/fixtures/other/x",
                  "Cargo.lock", ".github/workflows/release.yml", "docs/decisions/x-X-win-service-smoke.md",
                  "x/crates/update/src/lib.rs"]:
            self.assertFalse(ci_changes.WINDOWS_SMOKE.match(f), f)

    def test_a_pr_runs_it_only_for_its_paths(self):
        self.assertEqual(EndToEnd.run_pr(self, {"crates/update/src/verify.rs": "x"})["windows_smoke"], "true")
        self.assertEqual(EndToEnd.run_pr(self, {"docs/x.md": "x"})["windows_smoke"], "false")
        self.assertEqual(EndToEnd.run_pr(self, {"docs/x.md": "x"}, labels='["full-ci"]')["windows_smoke"], "true")

    def test_a_push_to_main_is_filtered_from_its_before(self):
        push = lambda files, **kw: EndToEnd.run_pr(self, files, event="push", **kw)  # noqa: E731
        self.assertEqual(push({"packaging/windows/main.wxs": "x"})["windows_smoke"], "true")
        kv = push({"docs/x.md": "x"})
        self.assertEqual(kv["windows_smoke"], "false")
        self.assertEqual(kv["rust"], "true")  # every other job still runs on main
        # A push it can't tell runs it: a new branch's zero SHA, or a commit missing from the clone.
        self.assertEqual(push({"docs/x.md": "x"}, base="0" * 40)["windows_smoke"], "true")
        self.assertEqual(push({"docs/x.md": "x"}, base="1" * 40)["windows_smoke"], "true")

    def test_the_nightly_and_a_manual_run_always_run_it(self):
        for event in ["schedule", "workflow_dispatch"]:
            self.assertEqual(EndToEnd.run_pr(self, {"docs/x.md": "x"}, event=event)["windows_smoke"], "true", event)


class TestSystems(unittest.TestCase):
    """`test_os`: a system dropped from it takes its tests out of CI, and an empty list skips them all."""

    BOTH = '["ubuntu-latest", "windows-latest"]'

    def test_every_run_with_rust_tests_names_linux_and_windows(self):
        for event in ("push", "schedule", "workflow_dispatch"):
            self.assertEqual(EndToEnd.run_pr(self, {"docs/x.md": "x"}, event=event)["test_os"], self.BOTH, event)
        self.assertEqual(EndToEnd.run_pr(self, {"docs/x.md": "x"}, labels='["full-ci"]')["test_os"], self.BOTH)
        for f in ("crates/store/src/x.rs", "Cargo.lock", ".github/workflows/ci.yml", "docs/metrics.md"):
            self.assertEqual(EndToEnd.run_pr(self, {f: "x"})["test_os"], self.BOTH, f)

    def test_a_pull_request_without_rust_names_none(self):
        self.assertEqual(EndToEnd.run_pr(self, {"docs/x.md": "x"})["test_os"], "[]")


class DiffListsOldPaths(unittest.TestCase):
    def test_a_file_moved_out_of_a_crate_lists_its_old_path_too(self):
        with tempfile.TemporaryDirectory() as tmp:
            git = lambda *a: subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", *a], cwd=tmp, check=True,  # noqa: E731
                                            capture_output=True, text=True).stdout.strip()
            git("init", "-q")
            (Path(tmp) / "crates/a").mkdir(parents=True)
            (Path(tmp) / "docs").mkdir()
            (Path(tmp) / "crates/a/data.txt").write_text("a line\n" * 50)
            git("add", "."), git("commit", "-q", "-m", "base")
            base = git("rev-parse", "HEAD")
            git("mv", "crates/a/data.txt", "docs/data.txt"), git("commit", "-q", "-m", "move")
            with unittest.mock.patch.object(ci_changes, "ROOT", Path(tmp)):
                self.assertEqual(ci_changes.diff(base, git("rev-parse", "HEAD")), ["crates/a/data.txt", "docs/data.txt"])


class OutsideReaders(unittest.TestCase):
    def test_line_endings_and_lint_settings_select_the_rust_jobs(self):
        for f in (".gitattributes", "docs/x/.gitattributes", "clippy.toml", ".clippy.toml", "rustfmt.toml", ".rustfmt.toml"):
            self.assertEqual(ci_changes.select([f])["rust"], "true", f)
        for f in ("docs/gitattributes", ".gitattributes.md", "docs/clippy.toml"):
            self.assertEqual(ci_changes.select([f])["rust"], "false", f)

    """A file outside the crates that Rust names by its path must run the Rust jobs."""

    def test_every_file_rust_code_names_selects_the_rust_jobs(self):
        named = re.compile(r'"(?:\.\./)*((?:\.github|packaging|docs|web|brand|infra|tools|runner)/[\w./ @-]+)"')
        root, seen, missed = ci_changes.ROOT, set(), {}
        for path in (p for top in ("crates", "bench", "fuzz") for p in (root / top).rglob("*.rs") if "target" not in p.parts):
            for name in named.findall(path.read_text(encoding="utf-8", errors="replace")):
                if (root / name).is_file() and not name.startswith("docs/user/"):  # UserGuideReaders
                    seen.add(name)
                    if ci_changes.select([name])["rust"] != "true":
                        missed.setdefault(name, set()).add(path.relative_to(root).as_posix())
        self.assertIn("docs/metrics.md", seen)
        self.assertEqual(missed, {}, "add these to RUST_ALSO in ci_changes.py")


class RunSheets(unittest.TestCase):
    """The sheets testerbox follows by hand run the tests that read them, and nothing else (X-run-sheet-guard)."""

    ROOT = ci_changes.ROOT
    SHEETS = ["docs/operations/crawler-qual/README.md", "docs/operations/imports/pilots/recovery/README.md",
              *(f"docs/operations/v1-testerbox/{n}.md" for n in ("README", "bench", "bitmagnet", "crawl"))]

    def test_a_change_to_one_sheet_selects_the_soak_tools_tests_alone(self):
        nothing = ci_changes.select(["docs/x.md"])
        self.assertEqual(nothing["soak_tools"], "false")
        for sheet in self.SHEETS:
            with self.subTest(sheet):
                self.assertTrue((self.ROOT / sheet).is_file())
                self.assertEqual(ci_changes.select([sheet]), {**nothing, "soak_tools": "true"})
                self.assertEqual(EndToEnd.run_pr(self, {sheet: "x"})["soak_tools"], "true")
                self.assertEqual(EndToEnd.run_pr(self, {sheet: "x"}, event="heavy")["heavy"], "false")

    def test_the_tools_themselves_still_select_both_jobs(self):
        for f in ("docs/soak/tools/x.py", ".github/workflows/ci.yml"):
            kv = ci_changes.select([f])
            self.assertEqual((kv["soak_tools"], kv["soak_collector"]), ("true", "true"), f)

    def test_near_misses_dont(self):
        for f in ("docs/operations/crawler-qual/README.md.bak", "docs/operations/crawler-qual/other.md",
                  "docs/operations/v1-testerbox/x/crawl.md", "docs/operations/v1-testerbox/crawl.txt", "docs/operations/v1-testerboxes/crawl.md",
                  "docs/operations/imports/pilots/10m/README.md", "docs/operations/release.md", "x/docs/operations/crawler-qual/README.md"):
            self.assertEqual(ci_changes.select([f])["soak_tools"], "false", f)

    def test_every_sheet_the_soak_tools_tests_read_selects_them(self):
        read = set()
        for path in (self.ROOT / "docs/soak/tools").rglob("test_*.py"):
            # Both ways to write a path: "docs/operations/a/b.md", and "operations" / "a" / "b.md".
            text = re.sub(r'"\s*/\s*"', "/", path.read_text(encoding="utf-8"))
            read |= {f"docs/{name}" for name in re.findall(r'"(?:docs/)?(operations/[\w./-]+\.md)"', text)}
        self.assertLessEqual({f"docs/operations/{n}.md" for n in (
            "crawler-qual/README", "imports/pilots/recovery/README", "v1-testerbox/crawl", "v1-testerbox/bitmagnet")}, read)
        missed = [f for f in sorted(read) if ci_changes.select([f])["soak_tools"] != "true"]
        self.assertEqual(missed, [], "add these to RUN_SHEETS in ci_changes.py")


class HeavyOnMain(unittest.TestCase):
    """`ci_changes.py heavy`: main skips the heavy jobs only if no file changed since its
    newest tested commit selects one (X-ci-trim)."""

    def heavy(self, files, **kw):
        return EndToEnd.run_pr(self, files, event="heavy", **kw)["heavy"]

    def test_a_push_that_touches_nothing_they_test_skips_them(self):
        for f in ("docs/x.md", "web/src/app.css", "runner/slices.yaml", "docs/user/x.md", ".github/workflows/web.yml"):
            with self.subTest(f):
                self.assertEqual(self.heavy({f: "x"}), "false")

    def test_any_file_that_selects_a_heavy_job_on_a_pull_request_runs_them_all(self):
        for f in ("crates/store/src/x.rs", "Cargo.lock", ".github/workflows/ci.yml",
                  ".github/scripts/ci_changes.py", ".github/scripts/test_shards.py", "docs/metrics.md",
                  "docs/soak/tools/x.py", "web/src/lib/api/openapi.json"):
            with self.subTest(f):
                self.assertEqual(self.heavy({f: "x", "docs/x.md": "x"}), "true")

        # Outside a crate, these are only in the real tree.
        for f in ("bench/x", "fuzz/x"):
            self.assertEqual(ci_changes.select([f])["rust"], "true")

    def test_each_output_that_selects_a_heavy_job_is_enough_alone(self):
        for key in ci_changes.HEAVY_OUTPUTS:
            only = {k: str(k == key).lower() for k in ci_changes.HEAVY_OUTPUTS}
            printed = []
            with (unittest.mock.patch.object(ci_changes, "push_changes", return_value=[]),
                  unittest.mock.patch.object(ci_changes, "select", return_value=only),
                  unittest.mock.patch.object(ci_changes, "emit", printed.append),
                  unittest.mock.patch.object(sys, "argv", ["ci_changes.py", "heavy", "a", "b"])):
                ci_changes.main()
            self.assertEqual(printed[0]["heavy"], "true", key)

    def test_a_push_it_cant_tell_runs_them(self):
        # The last: the lookup found no commit.
        for base in ("0" * 40, "1" * 40, "-x", ""):
            self.assertEqual(self.heavy({"docs/x.md": "x"}, base=base), "true", base)

    def test_a_base_outside_the_heads_history_runs_them(self):
        git = lambda *a: subprocess.run(["git", *a], cwd=ci_changes.ROOT, capture_output=True, text=True).stdout.strip()  # noqa: E731
        head = git("rev-parse", "HEAD")
        other = subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit-tree", f"{head}^{{tree}}", "-p", head, "-m", "x"],
                               cwd=ci_changes.ROOT, capture_output=True, text=True).stdout.strip()
        self.assertEqual(ci_changes.push_changes(head, head), [])
        # A commit after the head, as after main is set back: a plain diff would be empty.
        self.assertIsNone(ci_changes.push_changes(other, head))
        self.assertEqual(ci_changes.push_changes(head, ""), None)

    def test_no_event_prints_it_with_the_rest(self):
        for event in ("push", "schedule", "workflow_dispatch", "pull_request"):
            self.assertNotIn("heavy", EndToEnd.run_pr(self, {"docs/x.md": "x"}, event=event), event)

    def test_the_drift_jobs_still_run(self):
        kv = EndToEnd.run_pr(self, {"docs/x.md": "x"}, event="push")
        for key in ("rust", "bench", "infra", "advisories", "companion_pins", "update_manifest", "unraid", "soak_tools", "soak_collector"):
            self.assertEqual(kv[key], "true", key)


class FuzzShards(unittest.TestCase):
    """The fuzz job's matrix (X-ci-fuzz-pack): at most FUZZ_SHARDS jobs, every target in exactly one."""

    def test_the_cap_is_six(self):
        self.assertEqual(ci_changes.FUZZ_SHARDS, 6)

    def test_every_target_appears_once_in_at_most_six_stable_round_robin_groups(self):
        for n in (0, 1, 6, 7, 58):
            names = [f"t{i:02d}" for i in range(n)]
            shards = ci_changes.fuzz_shards(names)
            self.assertEqual(len(shards), min(6, n), n)
            self.assertEqual([s["shard"] for s in shards], [str(i + 1) for i in range(len(shards))], n)
            flat = [t for s in shards for t in s["targets"]]
            self.assertEqual(sorted(flat), names, n)
            self.assertEqual(len(flat), len(set(flat)), n)
            for i, s in enumerate(shards):
                self.assertEqual(s["targets"], names[i::len(shards)], n)
                self.assertTrue(s["targets"], n)
            # Stable: the same input gives the same split, and it survives the JSON output.
            self.assertEqual(ci_changes.fuzz_shards(list(names)), shards, n)
            self.assertEqual(json.loads(json.dumps(shards)), shards, n)

    def test_the_shard_sizes_differ_by_at_most_one(self):
        sizes = [len(s["targets"]) for s in ci_changes.fuzz_shards([str(i) for i in range(58)])]
        self.assertEqual(sizes, [10, 10, 10, 10, 9, 9])

    def test_none_selected_gives_no_shards(self):
        self.assertEqual(json.dumps(ci_changes.fuzz_shards([])), "[]")

    def test_a_full_run_shards_every_target_and_matches_the_list(self):
        out = subprocess.run([sys.executable, str(HERE / "ci_changes.py"), "push", "a", "b"],
                             check=True, capture_output=True, text=True).stdout
        kv = dict(line.split("=", 1) for line in out.splitlines())
        listed = json.loads(kv["fuzz"])
        shards = json.loads(kv["fuzz_shards"])
        self.assertEqual(listed, ci_changes.FUZZ)
        self.assertTrue(listed)
        self.assertLessEqual(len(shards), 6)
        self.assertEqual(sorted(t for s in shards for t in s["targets"]), sorted(listed))

    def test_a_pr_that_selects_no_target_gives_empty_lists(self):
        kv = EndToEnd.run_pr(self, {"docs/x.md": "x"})
        self.assertEqual((kv["fuzz"], kv["fuzz_shards"]), ("[]", "[]"))


class FuzzJob(unittest.TestCase):
    """ci.yml's fuzz job, ci-ok, and fuzz/run-shard.sh, which the job and
    fuzz-nightly.yml run (stdlib only: no YAML parser)."""

    SCRIPT = ci_changes.ROOT / "fuzz/run-shard.sh"
    OPTIONS = ("# a comment\n\n"
               "alpha\t4096\t10\t512\t2560\n"
               "beta 65536 10 64 2560\n"
               "gamma\t1024\t10\t8\t2560\n"
               "delta\t2048\t10\t512\t2560\n")

    def setUp(self):
        self.text = (ci_changes.ROOT / ".github/workflows/ci.yml").read_text()

    def job(self, name, text=None):
        # Up to the next job, or the comment block above it.
        m = re.search(rf"^  {re.escape(name)}:\n(.*?)(?=^  ([a-z][a-z0-9_-]*:|#)|\Z)", text or self.text, re.M | re.S)
        self.assertIsNotNone(m, name)
        return m.group(1)

    def test_the_changes_job_passes_the_shards_on(self):
        self.assertIn("      fuzz_shards: ${{ steps.c.outputs.fuzz_shards }}\n", self.job("changes"))

    def test_the_job_keeps_its_condition_and_runs_the_shards(self):
        body = self.job("fuzz")
        for line in ("    name: fuzz (shard ${{ matrix.shard }})\n",
                     # fuzz-nightly.yml is the scheduled run (TEST-04).
                     "    if: needs.changes.outputs.fuzz != '[]' && github.event_name != 'schedule' && github.event_name != 'push'\n",
                     "    timeout-minutes: 60\n",
                     "      fail-fast: false\n",
                     "        include: ${{ fromJSON(needs.changes.outputs.fuzz_shards) }}\n",
                     "    runs-on: ubuntu-latest\n",
                     "      - run: car" + "go +nightly fuzz build --target x86_64-unknown-linux-gnu\n",
                     "      - run: fuzz/run-shard.sh --check\n"):
            self.assertIn(line, body)

    def test_the_nightly_saves_the_build_cache_pull_requests_start_from(self):
        # rust-cache's key covers all of these: one that differs brings back cold builds.
        nightly = (ci_changes.ROOT / ".github/workflows/fuzz-nightly.yml").read_text()
        for text in (self.text, nightly):
            body = self.job("fuzz", text)
            cache = re.search(r"      - uses: Swatinem/rust-cache@.*\n((?:        .*\n)+)", body).group(1)
            inputs = [line.strip() for line in cache.splitlines() if not line.strip().startswith("#")]
            self.assertEqual(inputs, ["with:", "workspaces: fuzz", "shared-key: fuzz"])
            self.assertNotRegex(body, r"(?m)^    env:")
            self.assertIn("    runs-on: ubuntu-latest\n", body)
        for line in (r"      - uses: dtolnay/rust-toolchain@.*", r"      - uses: Swatinem/rust-cache@.*", r"      - run: .* fuzz build .*"):
            found = re.findall(line, self.job("fuzz"))
            self.assertEqual(len(found), 1, line)
            self.assertEqual(found, re.findall(line, self.job("fuzz", nightly)))
        # The workflow-level variables, whatever they are.
        shared = [re.search(r"^env:\n((?:  \S.*\n)+)", text, re.M).group(1) for text in (self.text, nightly)]
        self.assertEqual(shared[0], shared[1])
        self.assertIn('  schedule:\n    - cron: "17 4 * * *"\n', nightly)

    def test_the_run_step_calls_the_script_with_sixty_seconds(self):
        body = self.job("fuzz")
        step = ("      - id: run\n"
                "        env:\n"
                "          TARGETS: ${{ toJSON(matrix.targets) }}\n"
                "          SHARD: ${{ matrix.shard }}\n"
                '          FUZZ_SECONDS: "60"\n'
                "        shell: bash\n"
                "        run: fuzz/run-shard.sh\n")
        self.assertIn(step, body)
        self.assertEqual(body.count("FUZZ_SECONDS"), 1)
        self.assertNotIn("-max_total_time", body)

    def test_pull_requests_restore_the_corpus_cache_and_never_save_it(self):
        body = self.job("fuzz")
        self.assertIn("actions/cache/restore@", body)
        self.assertIn("          path: fuzz/corpus\n          key: fuzz-corpus-v1-${{ github.run_id }}\n"
                      "          restore-keys: fuzz-corpus-v1-\n", body)
        self.assertNotIn("actions/cache/save", self.text)
        self.assertNotRegex(self.text, r"actions/cache@")
        # The restore comes before the run.
        self.assertLess(body.index("actions/cache/restore@"), body.index("      - id: run\n"))

    def test_only_the_scheduled_nightly_saves_the_corpus(self):
        nightly = (ci_changes.ROOT / ".github/workflows/fuzz-nightly.yml").read_text()
        self.assertEqual(nightly.count("actions/cache/save@"), 1)
        self.assertNotRegex(nightly, r"actions/cache@")
        save_job = self.job("corpus", nightly)
        self.assertIn("    if: always() && github.event_name == 'schedule' && github.ref == 'refs/heads/main'\n", save_job)
        self.assertIn("actions/cache/save@", save_job)
        self.assertIn('          FUZZ_SECONDS: "600"\n', nightly)
        self.assertIn("        run: fuzz/run-shard.sh\n", nightly)
        self.assertIn("permissions:\n  contents: read\n", nightly)

    def test_ci_ok_passes_a_skipped_fuzz_job_and_fails_a_failed_shard(self):
        body = self.job("ci-ok")
        needs = re.search(r"needs: \[(.*?)\]", body).group(1).split(", ")
        self.assertIn("fuzz", needs)
        # The first step's script: up to the next step (X-ci-main-concurrency).
        script = re.search(r"run: \|\n(.*?)(?=\n      \S|\Z)", body, re.S).group(1)
        script = "\n".join(line[10:] for line in script.splitlines())

        def run(results):
            return subprocess.run(["bash", "-e", "-c", script], env={"RESULTS": results, "PATH": "/usr/bin:/bin"},
                                  capture_output=True, text=True).returncode

        # needs.fuzz.result is the matrix's aggregate: one failed shard makes it "failure".
        self.assertEqual(run('["success", "skipped"]'), 0)
        self.assertNotEqual(run('["success", "failure"]'), 0)
        self.assertNotEqual(run('["success", "cancelled"]'), 0)

    # What a stand-in crash prints and keeps: none of it may be readable in public.
    PANIC = "thread '<unnamed>' panicked at fuzz_targets/x.rs:1:1: PLANTED-PANIC"
    INPUT = b"PLANTED-INPUT"

    @classmethod
    def setUpClass(cls):
        # A key pair of the test's own, not the one in fuzz/findings.pem.
        cls.keys = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.keys.cleanup)
        cls.key, cls.cert = Path(cls.keys.name, "key"), Path(cls.keys.name, "cert")
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "365", "-subj", "/CN=test",
                        "-keyout", str(cls.key), "-out", str(cls.cert)], check=True, capture_output=True)

    def opened(self, sealed):
        """The files of a finding, by name; None when it doesn't open."""
        r = subprocess.run(["openssl", "cms", "-decrypt", "-binary", "-inform", "PEM", "-recip", str(self.cert),
                            "-inkey", str(self.key)], input=sealed.encode(), capture_output=True)
        if r.returncode != 0:
            return None
        with tarfile.open(fileobj=io.BytesIO(r.stdout)) as tar:
            return {m.name: tar.extractfile(m).read() for m in tar if m.isfile()}

    def printed(self, stdout):
        """The findings printed in the log, by target."""
        return dict(re.findall(r"^=== fuzz finding (\w+): begin ===\n(.*?)^=== fuzz finding \1: end ===$",
                               stdout, re.M | re.S))

    def shard(self, targets, failing, seeds=(), no_folder=(), options=None, seconds="60", args=(), files=(),
              extra_bins=0, kept="crash-x", content=INPUT, cert=None, tools=None):
        """Run fuzz/run-shard.sh with a stand-in cargo that prints PANIC for
        every target and fails for `failing`, keeping `content` as `kept` for
        each failing target not in `no_folder`, and a slow-unit file for every
        target. Returns (exit code, cargo calls, outputs, summary, files staged
        for upload with their text, everything the script printed). `tools`
        stands in for programs the script calls, by name."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            bin_dir = tmp / "bin"
            bin_dir.mkdir()
            log = tmp / "calls"
            cargo = bin_dir / "cargo"
            cargo.write_text("#!/bin/bash\n"
                             f"echo \"$*\" >> {str(log)!r}\n"
                             f"echo {shlex.quote(self.PANIC)}; echo {shlex.quote(self.PANIC)} >&2\n"
                             "mkdir -p fuzz/artifacts/$6 && touch fuzz/artifacts/$6/slow-unit-x\n"
                             f"case \" {' '.join(no_folder)} \" in *\" $6 \"*) rm -r fuzz/artifacts/$6;; esac\n"
                             f"case \" {' '.join(failing)} \" in *\" $6 \"*)"
                             f" test -d fuzz/artifacts/$6 && cp {str(tmp / 'content')!r} fuzz/artifacts/$6/{kept}; exit 1;; esac\n")
            (tmp / "content").write_bytes(content)
            cargo.chmod(0o755)
            for name, text in (tools or {}).items():
                (bin_dir / name).write_text("#!/bin/bash\n" + text)
                (bin_dir / name).chmod(0o755)
            work = tmp / "work"
            (work / "fuzz/fuzz_targets").mkdir(parents=True)
            for s in seeds:
                (work / "fuzz/seeds" / s).mkdir(parents=True)
            for f in files:
                (work / "fuzz/fuzz_targets" / f"{f}.rs").write_text("")
            (work / "fuzz/options.tsv").write_text(self.OPTIONS if options is None else options)
            (work / "fuzz/findings.pem").write_text(self.cert.read_text() if cert is None else cert)
            (work / "fuzz/Cargo.toml").write_text(
                "[package]\nname = \"x\"\n\n" + "".join(
                    f"[[bin]]\nname = \"{b}\"\npath = \"fuzz_targets/{b}.rs\"\n\n"
                    for b in ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "omega"]
                    + [f"filler_{i}" for i in range(extra_bins)]))
            out, summary, runner_temp = tmp / "out", tmp / "summary", tmp / "runner-temp"
            runner_temp.mkdir()
            env = {"PATH": f"{bin_dir}:/usr/bin:/bin", "TARGETS": json.dumps(targets), "SHARD": "3",
                   "FUZZ_SECONDS": seconds, "GITHUB_OUTPUT": str(out), "GITHUB_STEP_SUMMARY": str(summary),
                   "RUNNER_TEMP": str(runner_temp)}
            r = subprocess.run(["bash", "--noprofile", "--norc", str(self.SCRIPT), *args],
                               env=env, cwd=work, capture_output=True, text=True)
            calls = log.read_text().splitlines() if log.exists() else []
            stage = runner_temp / "fuzz-findings"
            staged = {p.relative_to(stage).as_posix(): p.read_text() for p in stage.rglob("*") if p.is_file()}
            result = (r.returncode, calls, out.read_text() if out.exists() else "",
                      summary.read_text() if summary.exists() else "", staged, r.stdout + r.stderr)
            # Whatever a test is about: nothing the tool printed or kept is public.
            for text in (*result[2:4], *staged.values(), result[5]):
                self.assertNotIn("PLANTED", text)
                self.assertNotIn(base64.b64encode(self.INPUT).decode(), text)
            return result

    def test_every_target_runs_with_its_options_row_and_passing_shard_reports_no_failure(self):
        code, calls, out, summary, staged, _ = self.shard(["alpha", "beta"], failing=[], seeds=["beta"])
        self.assertEqual(code, 0)
        self.assertEqual(calls, [
            "+nightly fuzz run --target x86_64-unknown-linux-gnu alpha fuzz/corpus/alpha -- "
            "-max_len=4096 -timeout=10 -malloc_limit_mb=512 -rss_limit_mb=2560 -max_total_time=60",
            "+nightly fuzz run --target x86_64-unknown-linux-gnu beta fuzz/corpus/beta fuzz/seeds/beta -- "
            "-max_len=65536 -timeout=10 -malloc_limit_mb=64 -rss_limit_mb=2560 -max_total_time=60",
        ])
        self.assertEqual(out, "passed=alpha beta\nany_failed=false\n")
        self.assertEqual(staged, {})
        self.assertIn("| `alpha` | passed |", summary)
        self.assertIn("| `beta` | passed |", summary)

    def test_the_nightly_seconds_reach_every_target(self):
        _, calls, _, _, _, _ = self.shard(["alpha"], failing=[], seconds="600")
        self.assertTrue(calls[0].endswith(" -max_total_time=600"), calls)

    def test_bad_seconds_fail_before_any_target(self):
        for bad in ["0", "60s", "-1", "1e3", " 60"]:
            code, calls, _, _, _, _ = self.shard(["alpha"], failing=[], seconds=bad)
            self.assertNotEqual(code, 0, bad)
            self.assertEqual(calls, [], bad)

    def test_a_target_without_a_valid_row_fails_and_the_others_still_run(self):
        options = self.OPTIONS + "epsilon\t4096\t10\t0\t2560\nzeta\t4096\t10\n"
        code, calls, out, summary, _, _ = self.shard(["alpha", "omega", "epsilon", "zeta", "beta"], failing=[],
                                                     options=options)
        self.assertEqual(code, 0)
        self.assertEqual([c.split()[5] for c in calls], ["alpha", "beta"])
        self.assertIn("failed=omega epsilon zeta\n", out)
        self.assertIn("| `omega` | failed |", summary)

    def test_a_finding_is_printed_encrypted_and_opens_with_the_key(self):
        code, _, out, summary, staged, log = self.shard(["alpha", "beta"], failing=["beta"])
        # The step itself succeeds so the later steps run; the job's last step fails it.
        self.assertEqual(code, 0)
        self.assertEqual(out, "any_failed=true\nfailed=beta\npassed=alpha\n")
        self.assertEqual(staged, {})
        self.assertRegex(log, r"(?m)^::error::fuzz target beta failed \(crash\) after \d+ s$")
        self.assertIn("| `beta` | failed | crash |", summary)
        findings = self.printed(log)
        self.assertEqual(list(findings), ["beta"])
        files = self.opened(findings["beta"])
        self.assertEqual(files["beta/inputs/crash-x"], self.INPUT)
        self.assertIn("beta/inputs/slow-unit-x", files)
        self.assertEqual(files["beta/output.txt"].decode().splitlines(), [self.PANIC] * 2)
        # A changed finding doesn't open.
        lines = findings["beta"].splitlines(keepends=True)
        last = lines[-3]
        lines[-3] = ("B" if last[0] == "A" else "A") + last[1:]
        self.assertIsNone(self.opened("".join(lines)))

    def test_the_log_says_how_a_target_failed(self):
        for kept, kind in [("crash-x", "crash"), ("oom-x", "memory"), ("timeout-x", "timeout"), ("leak-x", "leak"),
                           ("odd", "no input kept")]:
            _, _, _, summary, _, log = self.shard(["alpha"], failing=["alpha"], kept=kept)
            self.assertIn(f"::error::fuzz target alpha failed ({kind}) after ", log)
            self.assertIn(f"| `alpha` | failed | {kind} |", summary)
        with unittest.mock.patch.object(self, "PANIC", "Fuzz target exited with signal: 9 (SIGKILL) PLANTED"):
            self.assertIn("alpha failed (killed)", self.shard(["alpha"], failing=["alpha"], no_folder=["alpha"])[5])

    def test_a_failure_is_named_even_if_the_script_stops_later(self):
        # An odd name stops it: the target before it had failed.
        code, _, out, _, _, _ = self.shard(["alpha", "beta", "kappa"], failing=["alpha"])
        self.assertNotEqual(code, 0)
        self.assertEqual(out, "any_failed=true\nfailed=alpha\n")

    def test_the_key_is_wrapped_with_oaep_and_sha256_and_the_text_with_gcm(self):
        sealed = self.printed(self.shard(["alpha"], failing=["alpha"])[5])["alpha"]
        shown = subprocess.run(["openssl", "cms", "-cmsout", "-print", "-noout", "-inform", "PEM"], input=sealed,
                               capture_output=True, text=True, check=True).stdout
        self.assertRegex(shown, r"algorithm: aes-256-gcm")
        wrap = shown[shown.index("keyEncryptionAlgorithm"):shown.index("encryptedKey:")]
        self.assertIn("rsaesOaep", wrap)
        # The digest, and the one inside MGF1.
        self.assertEqual(wrap.count("sha256"), 2, wrap)

    def test_the_readmes_commands_open_a_finding_and_refuse_a_strangers_link(self):
        readme = (ci_changes.ROOT / "fuzz/README.md").read_text()
        block = readme[readme.index("**To open a finding,**"):].split("```sh\n")[1].split("```")[0]
        first, rest = block.split("\n", 1)
        self.assertTrue(first.startswith("log="))

        def opened(log):
            with tempfile.TemporaryDirectory() as tmp:
                # As GitHub's raw log has it.
                Path(tmp, "job.log").write_text("".join(f"2026-12-23T17:30:02.1234567Z {line}\n"
                                                        for line in log.splitlines()))
                r = subprocess.run(["bash", "-c", f"log=job.log target=beta key={self.key}\n{rest}"], cwd=tmp,
                                   env={"PATH": "/usr/bin:/bin", "TMPDIR": tmp}, capture_output=True, text=True)
                return r.stdout, {p.name: p.read_bytes() for p in Path(tmp).rglob("finding/**/*") if p.is_file()}

        said, files = opened(self.shard(["alpha", "beta"], failing=["alpha", "beta"])[5])
        self.assertIn("opened in", said)
        self.assertEqual(files["crash-x"], self.INPUT)
        # Anyone can encrypt to the certificate.
        for kind in (tarfile.SYMTYPE, tarfile.LNKTYPE, tarfile.FIFOTYPE):
            packed = io.BytesIO()
            with tarfile.open(fileobj=packed, mode="w:gz") as tar:
                m = tarfile.TarInfo("beta/output.txt")
                m.type, m.linkname = kind, str(self.key)
                tar.addfile(m)
            sealed = subprocess.run(["openssl", "cms", "-encrypt", "-binary", "-aes-256-gcm", "-recip", str(self.cert),
                                     "-outform", "PEM"], input=packed.getvalue(), capture_output=True, check=True).stdout
            said, files = opened(f"=== fuzz finding beta: begin ===\n{sealed.decode()}=== fuzz finding beta: end ===")
            self.assertIn("refused", said)
            self.assertEqual(files, {})

    def test_a_failure_doesnt_stop_the_others_and_each_is_handed_over(self):
        code, calls, out, summary, staged, log = self.shard(["alpha", "beta", "gamma", "delta"],
                                                            failing=["alpha", "gamma", "delta"], no_folder=["delta"])
        self.assertEqual(code, 0)
        self.assertEqual([c.split()[5] for c in calls], ["alpha", "beta", "gamma", "delta"])
        self.assertIn("failed=alpha gamma delta\n", out)
        self.assertEqual(staged, {})
        # A passing target's files (beta's slow unit) are never handed over; one
        # with no folder (delta) hands over its output.
        findings = {t: sorted(self.opened(f)) for t, f in self.printed(log).items()}
        self.assertEqual(findings, {t: [f"{t}/inputs/crash-x", f"{t}/inputs/slow-unit-x", f"{t}/output.txt"]
                                    for t in ("alpha", "gamma")} | {"delta": ["delta/output.txt"]})
        self.assertIn("| `beta` | passed |", summary)
        self.assertIn("Failed: alpha gamma delta. What each kept is in the job's log or the "
                      "artifact named fuzz-findings-shard-3, encrypted", summary)

    def test_a_finding_too_long_for_the_log_is_uploaded_encrypted(self):
        # Random, so it doesn't compress; the marker shows it isn't staged as it is.
        content = self.INPUT + os.urandom(80_000)
        _, _, out, _, staged, log = self.shard(["alpha", "beta"], failing=["alpha", "beta"], no_folder=["beta"],
                                               content=content)
        self.assertIn("has_upload=true\n", out)
        self.assertEqual(list(self.printed(log)), ["beta"])
        self.assertEqual(list(staged), ["alpha.pem"])
        self.assertEqual(self.opened(staged["alpha.pem"])["alpha/inputs/crash-x"], content)

    def test_a_finding_that_cant_be_encrypted_is_neither_printed_nor_uploaded(self):
        for cert in ["", "not a certificate"]:
            code, _, out, _, staged, log = self.shard(["alpha", "beta"], failing=["alpha"], cert=cert)
            self.assertEqual(code, 0)
            self.assertEqual(out, "any_failed=true\nfailed=alpha\npassed=beta\n")
            self.assertEqual((staged, self.printed(log)), ({}, {}))
            self.assertIn("::error::The finding of fuzz target alpha couldn't be encrypted", log)
            self.assertIn("fuzz target beta: passed", log)

    def test_a_step_of_the_hand_over_that_fails_says_nothing_of_the_input(self):
        # `cp`'s own error names the file, and an input's name is its hash. A
        # full disk can also end openssl early with a good exit status.
        for tools in [{"cp": 'echo "cp: PLANTED-INPUT: $*" >&2; exit 1\n'},
                      {"tail": 'echo "tail: PLANTED-INPUT" >&2; exit 1\n'},
                      {"tar": 'echo "tar: PLANTED-INPUT" >&2; exit 1\n'},
                      {"openssl": '/usr/bin/openssl "$@" | head -n 9\n'},
                      {"openssl": "exit 0\n"}]:
            code, _, out, _, staged, log = self.shard(["alpha", "beta"], failing=["alpha"], tools=tools)
            self.assertEqual((code, out), (0, "any_failed=true\nfailed=alpha\npassed=beta\n"), tools)
            self.assertEqual(staged, {})
            self.assertNotIn("BEGIN CMS", log)
            self.assertNotIn("crash-x", log)
            self.assertIn("::error::The finding of fuzz target alpha couldn't be encrypted", log)

    def step(self, job, name):
        """The script of a named step of fuzz-nightly.yml."""
        nightly = (ci_changes.ROOT / ".github/workflows/fuzz-nightly.yml").read_text()
        text = self.job(job, nightly).split(f"      - name: {name}\n")[1]
        script = re.search(r"        run: \|\n((?:          .*\n|\n)+)", text).group(1)
        return "\n".join(line[10:] for line in script.splitlines())

    def test_the_nightly_publishes_no_failed_targets_corpus(self):
        def bash(script, cwd, **env):
            return subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", script], cwd=cwd,
                                  env={"PATH": "/usr/bin:/bin", **env}, capture_output=True, text=True).returncode

        def files(root):
            return sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file())

        stage, drop = self.step("fuzz", "stage corpora"), self.step("corpus", "drop the failed targets' corpora")
        for passed, failed, staged, kept in [
            ("alpha", "beta", ["alpha/new", "failed-3.txt"], ["alpha/new", "gamma/old"]),
            ("alpha beta", "", ["alpha/new", "beta/new"], ["alpha/new", "beta/new", "beta/old", "gamma/old"]),
            ("", "alpha beta", ["failed-3.txt"], ["gamma/old"]),
            # The run step didn't finish: no outputs.
            ("", "", [], ["beta/old", "gamma/old"]),
        ]:
            with tempfile.TemporaryDirectory() as tmp:
                work, temp, cache = Path(tmp, "work"), Path(tmp, "temp"), Path(tmp, "cache/fuzz/corpus")
                for f in [work / "fuzz/corpus/alpha/new", work / "fuzz/corpus/beta/new", cache / "beta/old",
                          cache / "gamma/old"]:
                    f.parent.mkdir(parents=True, exist_ok=True)
                    f.write_bytes(b"x")
                self.assertEqual(bash(stage, work, RUNNER_TEMP=str(temp), PASSED=passed, FAILED=failed, SHARD="3"), 0)
                self.assertEqual(files(temp / "corpus"), staged)
                # What download-artifact does with merge-multiple.
                shutil.copytree(temp / "corpus", cache, dirs_exist_ok=True)
                self.assertEqual(bash(drop, Path(tmp, "cache")), 0)
                self.assertEqual(files(cache), kept)
                for odd in ("../x", "-r"):
                    self.assertNotEqual(bash(stage, work, RUNNER_TEMP=str(temp), PASSED=odd, FAILED="", SHARD="3"), 0)
                (cache / "failed-1.txt").write_text("../../keep\n")
                self.assertNotEqual(bash(drop, Path(tmp, "cache")), 0)

    def test_the_committed_certificate_is_the_runners(self):
        cert = (ci_changes.ROOT / "fuzz/findings.pem").read_text()
        self.assertNotIn("PRIVATE KEY", cert)
        # Whoever holds this one's key can read every finding (fuzz/README.md).
        pem = cert.replace("-----BEGIN CERTIFICATE-----", "").replace("-----END CERTIFICATE-----", "")
        self.assertEqual(hashlib.sha256(base64.b64decode(pem)).hexdigest(),
                         "949ccf415ae70e5df33fa5e03481a2320a3666c3761ef8ec5abd52df8d789471")
        _, _, _, _, _, log = self.shard(["alpha"], failing=["alpha"], cert=cert)
        sealed = self.printed(log)["alpha"]
        self.assertTrue(sealed.startswith("-----BEGIN CMS-----\n"))
        # The test's key doesn't open it.
        self.assertIsNone(self.opened(sealed))

    def test_check_refuses_a_certificate_that_cant_be_encrypted_to(self):
        names = ["alpha", "beta", "gamma", "delta"]
        code, _, _, _, _, log = self.shard([], failing=[], args=["--check"], files=names, cert="broken")
        self.assertNotEqual(code, 0)
        self.assertIn("::error::fuzz/findings.pem can't be encrypted to", log)

    def test_check_warns_before_the_certificate_expires(self):
        names = ["alpha", "beta", "gamma", "delta"]
        for days, warns in [("30", True), ("120", False)]:
            cert = subprocess.run(["openssl", "req", "-x509", "-key", str(self.key), "-days", days, "-subj", "/CN=test"],
                                  capture_output=True, text=True, check=True).stdout
            code, _, _, _, _, log = self.shard([], failing=[], args=["--check"], files=names, cert=cert)
            self.assertEqual(code, 0)
            self.assertEqual("::warning::fuzz/findings.pem expires within 90 days" in log, warns, days)

    def test_an_empty_or_odd_target_list_fails_the_step(self):
        self.assertNotEqual(self.shard([], failing=[])[0], 0)
        # An odd name, or a name that isn't one of the fuzz crate's [[bin]]s.
        for odd in [["--help"], ["alpha", "kappa"], ["package"], ["x"]]:
            code, calls, _, _, _, _ = self.shard(odd, failing=[])
            self.assertNotEqual(code, 0, odd)
            self.assertEqual(calls, [] if odd[0] != "alpha" else calls[:1], odd)
            self.assertFalse(any(c.split()[5] != "alpha" for c in calls), odd)

    def test_a_valid_target_is_never_refused_among_many_bins(self):
        # The bin check once piped the names into `grep -q` under pipefail: grep's
        # early exit could end printf with SIGPIPE and refuse a valid name (almost
        # every time with thousands of names after it).
        code, calls, out, _, _, _ = self.shard(["alpha"] * 40, failing=[], extra_bins=3000)
        self.assertEqual(code, 0)
        self.assertEqual(len(calls), 40)
        self.assertTrue(out.endswith("\nany_failed=false\n"), out)

    def test_options_with_a_leading_zero_are_no_row(self):
        # --check and the run agree: the awk refuses what the run's own check would.
        options = self.OPTIONS.replace("alpha\t4096\t10\t512", "alpha\t4096\t010\t512")
        code, calls, out, _, _, _ = self.shard(["alpha", "beta"], failing=[], options=options)
        self.assertEqual(code, 0)
        self.assertEqual([c.split()[5] for c in calls], ["beta"])
        self.assertIn("failed=alpha\n", out)

    def test_an_options_row_with_an_extra_column_never_reaches_cargo(self):
        # The awk already refuses non-numbers; anything else reaching cargo stops the run.
        for row in ["alpha\t4096\t10\t512\t2560\textra\n"]:
            code, calls, _, _, _, _ = self.shard(["alpha"], failing=[], options=row)
            self.assertEqual(calls, [], row)

    def test_check_wants_exactly_one_valid_row_per_target(self):
        ok = self.shard([], failing=[], args=["--check"], files=["alpha", "beta", "gamma", "delta"])
        self.assertEqual(ok[0], 0, ok[5])
        # A target with no row, a row for no target, a repeated row, a bad row.
        for files, options in [
            (["alpha", "beta", "gamma", "delta", "omega"], None),
            (["alpha", "beta", "gamma"], None),
            (["alpha", "beta", "gamma", "delta"], self.OPTIONS + "alpha\t4096\t10\t512\t2560\n"),
            (["alpha", "beta", "gamma", "delta"], self.OPTIONS.replace("gamma\t1024", "gamma\tbig")),
        ]:
            code, calls, _, _, _, stdout = self.shard([], failing=[], args=["--check"], files=files, options=options)
            self.assertNotEqual(code, 0, (files, options))
            self.assertIn("::error::", stdout)
            self.assertEqual(calls, [])

    def test_check_refuses_a_seed_that_is_only_a_selector_byte(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            (work / "fuzz/fuzz_targets").mkdir(parents=True)
            (work / "fuzz/fuzz_targets/alpha.rs").write_text("")
            (work / "fuzz/options.tsv").write_text("alpha\t4096\t10\t512\t2560\n")
            (work / "fuzz/findings.pem").write_text(self.cert.read_text())
            seeds = work / "fuzz/seeds/alpha"
            seeds.mkdir(parents=True)
            (seeds / "empty").write_bytes(b"")
            (seeds / "whole").write_bytes(b"\x02d4:infoe")

            def check():
                return subprocess.run(["bash", str(self.SCRIPT), "--check"], cwd=work, capture_output=True, text=True)

            self.assertEqual(check().returncode, 0)
            (seeds / "only-prefix").write_bytes(b"\x02")
            r = check()
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("fuzz/seeds/alpha/only-prefix is one byte", r.stdout)

    def test_the_repos_options_cover_every_target(self):
        r = subprocess.run(["bash", str(self.SCRIPT), "--check"], cwd=ci_changes.ROOT, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_the_upload_and_the_last_step_follow_the_run_steps_outputs(self):
        upload = ("      - if: always() && steps.run.outputs.has_upload == 'true'\n"
                  "        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2\n"
                  "        with:\n"
                  "          name: fuzz-findings-shard-${{ matrix.shard }}\n"
                  "          path: ${{ runner.temp }}/fuzz-findings\n")
        nightly = (ci_changes.ROOT / ".github/workflows/fuzz-nightly.yml").read_text()
        # The nightly also uploads the corpora its corpus job merges.
        for text, uploads in ((self.text, 1), (nightly, 2)):
            body = self.job("fuzz", text)
            self.assertIn(upload, body)
            self.assertEqual(body.count("actions/upload-artifact@"), uploads)
            self.assertNotIn("fuzz/artifacts", body)
            last = body.rstrip("\n").split("\n      - ")[-1]
            self.assertTrue(last.startswith("if: always() && steps.run.outputs.any_failed == 'true'\n"), last)
            self.assertIn("exit 1", last)
        # Every workflow that uploads findings, whatever runs the script:
        # only what it encrypted. fuzz/artifacts holds the inputs as they are.
        uploading = []
        for path in sorted((ci_changes.ROOT / ".github/workflows").glob("*.y*ml")):
            text = path.read_text()
            self.assertNotIn("fuzz/artifacts", text, path.name)
            self.assertNotIn("fuzz-work", text, path.name)
            named = re.findall(r"name: fuzz-findings-shard-\$\{\{ matrix\.shard \}\}.*\n *path: (.*)\n", text)
            self.assertEqual(len(named), text.count("name: fuzz-findings"), path.name)
            self.assertEqual(text.count("/fuzz-findings"), len(named), path.name)
            self.assertLessEqual(set(named), {"${{ runner.temp }}/fuzz-findings"}, path.name)
            uploading += [path.name] * len(named)
        self.assertEqual(uploading, ["ci.yml", "fuzz-nightly.yml", "gates-v1.yml"])
        # The script reads its inputs from env, never from an expression.
        script = self.SCRIPT.read_text()
        self.assertNotIn("${{", script)
        self.assertIn("set -euo pipefail\n", script)

    def test_the_build_runs_once_before_the_targets(self):
        body = self.job("fuzz")
        build = "      - run: car" + "go +nightly fuzz build --target x86_64-unknown-linux-gnu\n"
        self.assertEqual(body.count(build), 1)
        self.assertLess(body.index(build), body.index("      - id: run\n"))


if __name__ == "__main__":
    unittest.main()
