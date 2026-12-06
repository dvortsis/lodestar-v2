# X-win-smoke-paths decisions (#PR)

Follow-ups from the runner's review of #1351 (X-win-service-smoke, merged as 25ce49c5).

## The path filter
- **`crates/lodestar/Cargo.toml` is added to `WINDOWS_SMOKE`** in `ci_changes.py` (the review's important finding).
  - It holds the service's Windows-only dependencies (`[target.'cfg(windows)'.dependencies]`, `windows-service` among them).
  - A bump to one changes only that manifest and `Cargo.lock`, so before this the smoke skipped on the PR and on main's filtered push, and a break showed only at the nightly.
  - `Cargo.lock` stays out (#1351's decision): it changes with every dependency bump in the workspace, and the nightly covers it.
- **`crates/lodestar/src/data_dir.rs` is added too.**
  - It doesn't resolve the Windows data folder: `windows/service.rs`'s `default_data_dir` does, and that's already covered by `crates/lodestar/src/windows/`.
  - But it creates and secures the data folder at every start (`services.rs` calls `data_dir::ensure` and `data_dir::secure`), and `update/layout.rs` creates the folder through it for `bin`. The smoke starts the service at every step, so a break there breaks the smoke.
- **`test_what_it_installs_and_drives_and_its_own_files_apply`** gains both paths. The near-miss test gains another crate's manifest (`crates/store/Cargo.toml`), a test folder's `Cargo.toml`, and backup copies of both files.
  - Without the new regex entries, the test fails on `crates/lodestar/Cargo.toml` (checked by removing them).

## The runner's host
- **One comment line on the job in `ci.yml`:** "GitHub-hosted runners only: a failed run leaves the service installed with the test keys; never move this job to a self-hosted runner."
- **Why it matters:** the job doesn't uninstall the service when it fails. On a GitHub-hosted runner that's harmless, because every job gets a fresh VM. On a self-hosted runner, a service trusting the public TestTrust keys would stay behind.
- **Comments only:** no behaviour changes.

## `previous\` after a rollback: intended
- **What the green run showed:** #1351's final run dumped staging after the rollback with no `previous\pins.json`, only `current\` holding `.2`.
- **That's the design.** `rollback.rs`'s `rotate_back` runs after the reinstall (the module doc's step 5: "the reinstalled MSI made `current\` again"). It removes `current\`, which held the failed version, and renames `previous\` (the reinstalled version) to `current\`.
  - Staging then keeps one MSI, the running version's. That's what the next install needs: the helper's `kept_as_current` finds the running version in `current\`, so a later failed install can still roll back to it.
  - The unit test that rolls back by hand asserts the reinstalled MSI is `current\` again (`rollback.rs`, "The reinstalled MSI is current again").
- **The older MSI (`.1`)** isn't kept after the rollback. The helper keeps a way back to the running version only, never two versions back.
- **No finding for the runner.** The smoke already asserts `current\` is `.2` after the rollback (#1351). It doesn't assert that `previous\` is absent, because that's an internal detail no install depends on.

## Checks
- `python3 .github/scripts/test_ci_changes.py`: 68 tests pass.
- `test_workflow_concurrency.py` and the runner guard pass.
- The PR changes `ci.yml` and `ci_changes.py`, so the smoke runs on it end to end.
