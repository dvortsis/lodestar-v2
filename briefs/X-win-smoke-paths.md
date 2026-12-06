# X-win-smoke-paths (runner brief, 2026-12-06)

**Slice:** X-win-smoke-paths. Opus (CI routing; small).
**Branch:** `slice/X-win-smoke-paths` from current `main`.
**PR title (exact):** `X-win-smoke-paths: The Windows service smoke also runs when the service's manifest changes`
**Owns:** `.github/scripts/ci_changes.py`, `.github/scripts/test_ci_changes.py`, the `windows service smoke` job's comment lines in `.github/workflows/ci.yml` (comments only), `docs/decisions/*-X-win-smoke-paths.md`.

## Source
The runner's review of #1351 (X-win-service-smoke, merged 25ce49c5):
- **Important:** `WINDOWS_SMOKE` in `ci_changes.py` doesn't list `crates/lodestar/Cargo.toml`. That file holds the service's Windows-only dependencies (`[target.'cfg(windows)'.dependencies]`, including `windows-service`). A PR that bumps one changes only the manifest and `Cargo.lock`, so the smoke skips on the PR and on main's filtered push, and the break shows only at the nightly.
- **Polish:** the job doesn't uninstall the service on failure. That's fine on GitHub-hosted runners, where every job gets a fresh VM, but it needs a comment so the job never moves to a self-hosted runner unnoticed.
- **Question:** after the rollback, `previous\pins.json` is missing in the green run's dump, and the smoke doesn't assert `previous\` there.

## Do
1. Add `crates/lodestar/Cargo.toml` to `WINDOWS_SMOKE`. Decide whether `crates/lodestar/src/data_dir.rs` (which resolves the Windows data folder) belongs too, and say why either way.
2. Add matching lines to `test_what_it_installs_and_drives_and_its_own_files_apply`, plus a near miss (e.g. another crate's `Cargo.toml`).
3. In `ci.yml`, add one comment line to the smoke job: "GitHub-hosted runners only: a failed run leaves the service installed with the test keys; never move this job to a self-hosted runner." Comments only, no behaviour change.
4. Read the helper's rollback code and say in the decisions file whether dropping `previous\` after a rollback is intended. If it is, say so. If it isn't, don't fix it here: report it to the runner as a finding.
5. Decisions file per `docs/decisions/README.md`, citing #1351.

## Checks
`python3 .github/scripts/test_ci_changes.py`, `test_workflow_concurrency.py`. The PR changes `ci.yml` and `ci_changes.py`, so the smoke runs on this PR (about 35 min): that's the end-to-end check for step 1.

## Size
Under 150 lines.
