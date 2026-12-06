# X-win-service-smoke decisions (#1351)

One Windows CI job, `windows-service-smoke` in `ci.yml`, installs the real Lodestar service from an MSI and drives its update, a failed probation and its rollback. It uses the real update helper, the service control manager (SCM) and `msiexec` (§12.2, R-v1-cut's path). It changes no product code. The runner approved the plan on 2026-12-06, with the guards below.

## What runs
- **Three builds of the head,** `<base>-smoke.1`, `.2` and `.3` (for example `0.5.0-smoke.2`):
  - Each is set through `LODESTAR_VERSION`, which build.rs already reads and release.yml already uses.
  - build.rs takes only the crate's own `major.minor.patch` with a pre-release, so the smoke versions are pre-releases, and the semantic version orders them, as the helper's rule 4 does.
  - The three MSIs share the base's `ProductVersion`, as a release's nightlies do. `main.wxs`'s `MajorUpgrade AllowDowngrades="yes"` takes a same-version upgrade, and the rollback's reinstall.
  - Each binary is built as release.yml builds the MSI's: `--release --no-default-features --features web`. The job checks that each one carries its version.
- **The scenario** (`crates/lodestar/tests/windows_service_smoke.rs`, run with `--ignored` in that job only):
  1. **Install `.1` by hand** (`msiexec /i`). The service runs it.
  2. **Update to `.2`.** The test stages `.2` and starts the helper's task.
     - Staging lays out `<data>\updates\` exactly as `msi::hand_over` does: what an earlier install left is removed; then the signed `manifest.json`, `.1`'s MSI to keep, `.2`'s MSI, and `request.json` last, written through a rename.
     - The task is the one the MSI registers (`Lodestar update helper`), started with `schtasks /run` as the service starts it.
     - The real helper verifies the request and stops the service. Its copy runs `msiexec`, and `.2` passes the 60 s probation.
  3. **A failed probation on `.3`.** The test stages `.3` the same way. Once `.3` is in probation, it kills the service's process with `taskkill /F`. The helper rolls back to `.2`.
- **The service's own check and download aren't driven** (runner's ruling (a)). The check reaches only GitHub's `update-manifest` release (`update/check.rs`: https, allowlisted hosts, public addresses), so a job can't point it at its own manifest. Those steps stay covered by the fakes in `update::windows::check`. From the hand-over on, everything is real.

## Assertions
- **After each step:**
  - the service is `RUNNING`;
  - the program in Program Files is the expected smoke version, by the version string build.rs embeds;
  - the store's schema (`max(version)` in `schema_migrations`, read-only) is this build's `latest_schema_version()`;
  - the start type is the MSI's delayed automatic;
  - no journal is left in staging, and no rollback marker in `<data>\bin`.
- **After `.2`:** the answer is `installed`, staging keeps `.2` as `current` and `.1` as `previous`.
- **After `.3`:** the answer is `rolled_back`, `.2` runs again, and `.3` is in `skipped` as `failed`.
- **The store across the rollback:** none of the three versions migrates, so the rollback restores no snapshot (`choose` finds none the failed version took). The assertion is that `.2` opens the store `.3` used, at the same schema. A migrating release's snapshot restore stays with the fakes.

## Signing and trust (runner's ruling (b))
- **The Windows helper trusts only the embedded keys.** `cli/update_helper.rs` uses `update::built_root()`, from `crates/update/keys/` through `include_str!`. The debug-only `LODESTAR_UPDATE_TEST` trust root is `#[cfg(unix)]`, so Windows has no runtime test-key path.
- **The key swap:**
  - Before any build, the job copies `crates/lodestar/tests/fixtures/service-smoke/` over `crates/update/keys/`. That's `TestTrust`'s recovery, release and freshness public keys, and `statements.json` as `[]`.
  - The smoke test signs its manifests with the same `TestTrust` (`lodestar-update`'s `testing` feature, already a dev-dependency).
  - The MSIs are unsigned, and the helper passes `NotSigned` (§2.23, `authenticode_verdict`), so no certificate is involved.
- **Guards,** because the seeds are public and a binary trusting them must never leave the job:
  1. The job runs only on a pull request, a push to main, the nightly and a manual run. Its `if:` also refuses a `refs/tags/` or `refs/heads/release/` ref, whatever the triggers say later.
  2. Its rust-cache key is `windows-service-smoke-test-keys`, which no other job restores (rust-cache adds the job's id), and it saves only on main (`save-if`).
  3. Nothing is uploaded: no `actions/upload-artifact`. A red run's evidence is printed to the log.
  4. A last step (`if: always()`) puts `crates/update/keys` back, then fails if `git status --porcelain` or `git diff HEAD` shows any difference there. Nothing in the job commits.
  5. `embedded_keys_match_packaging` is untouched.
- **The fixtures are checked on every test run:** `the_fixture_keys_are_test_trusts_and_never_the_real_ones` checks they're `TestTrust`'s, that they parse as the embedded keys do, and that none is a key in `packaging/keys/`.

## The failed probation (runner's ruling (c))
- **The kill lands inside the hold.** The helper's probation waits up to 5 min for Running, then checks every 2 s for 60 s that the service is still Running (`helper.rs` `healthy()`). The test kills the service's process only when all of these hold:
  - the journal shows the install judged (`to` is `.3`, no pending `msiexec`, the rollback not begun);
  - the service is Running;
  - `.3` is on disk.
- **A kill before the hold can't pass by another path:** the SCM's restart (60 s, `main.wxs`) would then let `.3` pass probation, and the `rolled_back` assertion fails loudly.
- **Not a stub program:** a program that never reaches Running fails `msiexec` itself. `ServiceControl Wait="yes"` makes it exit 1920, which is the failed-install path, not probation.

## When it runs (runner's ruling (d))
- **On paths:** `ci_changes.py` gives a new output, `windows_smoke`. A pull request or a push to main runs the job when it touches any of these:
  - the Windows update or service code (`crates/lodestar/src/update/`, `crates/lodestar/src/windows/`, `cli/update_helper.rs`);
  - the update crate, or `packaging/windows/`;
  - the smoke's own test, fixtures or failure dump;
  - `ci.yml` or `ci_changes.py`.
- **A push to main is filtered from its `before` to its head,** unlike the other jobs, which a push always runs. A push it can't tell runs the job: no `before`, a new branch's zero SHA, or a commit missing from the clone. The nightly, a manual run and the `full-ci` label always run it.
- **Not on `Cargo.lock`:** a dependency bump reaches the smoke at the next filtered push or the nightly.
- **In `ci-ok`,** where a skip passes.
- **Cost, measured on the first run** (PR #1351's run 47635264197, job 146037323423): 35.1 min cold.
  - The three builds and their MSIs took 21.1 min.
  - The test's own build and the scenario took 12.2 min, the scenario itself 8.6.
  - Installing cargo-wix took 1.2 min.
  - Every pull request runs cold until main has saved the job's cache. **Post-merge check (runner-accepted):** the warm minutes are measured on the first run after main's first run saves the cache, and reported to the runner.

## When it's red
- The test prints each step's state as it goes. A failed assertion prints the service's state and the program on disk, the store's schema, `result.json`, the journal, `skipped`, the rollback marker and both update folders.
- The dump step (`.github/scripts/windows_service_smoke_dump.ps1`) runs after every smoke, red or green, so a green run shows the dump works too. It prints these in `::group::` blocks:
  - `sc queryex`, `sc qc` and `sc qfailure`, and the task's state;
  - the helper's files;
  - the tail of every `msiexec` log;
  - Lodestar's and Windows Installer's Application events;
  - the SCM's System events for the service.
- Anything the smoke finds in the product goes to the runner as a finding with its reproduction, and the runner slices the fix.

## Not covered here
- The service's check and download (the fakes, above).
- A signed MSI's Authenticode check: the smoke's MSIs are unsigned, which passes.
- An install that needs a restart (exit 3010) and the boot run.
- The portable build.
- Install at the next window and manual Roll back, which aren't built.

## The deliberately broken run
- On PR #1351's head 252c0420 (job 146053249673), a wrong assertion went in right after the first install (start type `DEMAND_START`). It was reverted in the next commit.
- **What showed:**
  - the test failed with its own state print (left `2   AUTO_START  (DELAYED)`, right `3   DEMAND_START`);
  - the keys step passed.
- **It found a bug in the dump.** Its helper function was named `Group`, and an alias wins over a function: `group` is Group-Object's alias, so every section errored.
  - The functions are now `Write-Section` and `Write-File`.
  - The dump runs on every smoke, so the next green run proves it.
