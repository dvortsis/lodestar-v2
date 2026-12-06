# X-win-smoke-paths decisions (#1358)

Follow-ups from the runner's review of #1351 (X-win-service-smoke, merged as 25ce49c5).

## The path filter
- **`crates/lodestar/Cargo.toml` is added to `WINDOWS_SMOKE`** in `ci_changes.py` (the review's important finding).
  - It holds the service's Windows-only dependencies (`[target.'cfg(windows)'.dependencies]`, `windows-service` among them).
  - A bump to one changes only that manifest and `Cargo.lock`, so before this the smoke skipped on the PR and on main's filtered push, and a break showed only at the nightly.
  - `Cargo.lock` stays out (#1351's decision): it changes with every dependency bump in the workspace, and the nightly covers it.
- **`crates/lodestar/src/data_dir.rs` is added too.**
  - It doesn't resolve the Windows data folder: `windows/service.rs`'s `default_data_dir` does, and that's already covered by `crates/lodestar/src/windows/`.
  - On Windows the service creates the folder itself (`service.rs`, `create_dir_all` before `Services::start`). `Services::start` and `Bin::open` (`update/layout.rs`) then call `data_dir::ensure` on the existing folder, and `data_dir::secure` does nothing off Unix.
  - So only `ensure`'s existing-folder branch runs in the smoke. It's listed because a break there fails every start, and listing it costs little.
- **`crates/winfs/` (lodestar-winfs) is added** (found by the self-review).
  - It's another `cfg(windows)` dependency in the same manifest: every create, rename and delete the helper makes as SYSTEM beneath the data folder goes through a pinned folder handle there (X-sec-S8-32, `update/layout.rs`). The rollback's store restore and its pins do too.
  - A change to that crate alone touches neither the manifest nor `crates/lodestar/src/update/`, so before this it skipped the smoke the same way.
- **`test_what_it_installs_and_drives_and_its_own_files_apply`** gains the three paths (and the winfs manifest). The near-miss test gains:
  - another crate's manifest (`crates/store/Cargo.toml`);
  - a test folder's `Cargo.toml`;
  - backup copies of both files;
  - `crates/winfsx/`.
  - Without the new regex entries, the test fails on `crates/lodestar/Cargo.toml` (checked by removing them).

## The runner's host
- **A comment on the job in `ci.yml`:** "GitHub-hosted runners only: every run, green or red, leaves the service installed with the test keys; never move this job to a self-hosted runner."
  - The brief's wording said "a failed run". The smoke never uninstalls, though: it ends with `.2` installed and running, and the helper's task registered, green or red. The comment says "every run", a refinement for the runner to confirm.
- **Why it matters:** on a GitHub-hosted runner the leftover service is harmless, because every job gets a fresh VM. On a self-hosted runner, a service trusting the public TestTrust keys would stay behind.
- **Comments only:** no behaviour changes.

## `previous\` after a rollback: intended
- **What the green run showed:** #1351's final run dumped staging after the rollback with no `previous\pins.json`, only `current\` holding `.2`.
- **That's the design.** `rollback.rs`'s `rotate_back` runs after the reinstall (the module doc's step 5: "the reinstalled MSI made `current\` again"). It removes `current\`, which held the failed version, and renames `previous\` (the reinstalled version) to `current\`.
  - Staging then keeps one MSI, the running version's. That's what the next install needs: the helper's `kept_as_current` finds the running version in `current\`, so a later failed install can still roll back to it.
  - Unit tests pin it:
    - the automatic rollback's test in `helper.rs` asserts `current\` holds `0.6.0`'s MSI and `previous\` doesn't exist;
    - the manual rollback's test in `rollback.rs` asserts the reinstalled MSI is `current\` again.
- **`.1`'s MSI** was already dropped when `.3`'s install moved `.2` into `previous\` (`helper.rs`'s `keep`). Staging holds at most `current\` and `previous\`: a way back to the running version, never two versions back.
- **No finding for the runner.** The smoke already asserts `current\` is `.2` after the rollback (#1351). It doesn't assert that `previous\` is absent, because that's an internal detail no install depends on.

## Checks
- `python3 .github/scripts/test_ci_changes.py`: 68 tests pass.
- `test_workflow_concurrency.py` and the runner guard pass.
- The PR changes `ci.yml` and `ci_changes.py`, so the smoke runs on it end to end.
