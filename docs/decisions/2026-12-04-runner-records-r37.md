# runner-records-r37 decisions (#1283)

The runner's records from X-crfix-update's step 0 (2026-12-04, UTC). The rulings are the runner's under `docs/owner-decisions.md` §2.19 and are flagged to the owner; no owner decision or owner-set number changes. R-v1-cut gains one dependency; its checks are unchanged.

## New slices

- **X-win-auto-install (Opus, core) gates the 1.0 cut.** `docs/owner-decisions.md` §2.13 gives every platform Install automatically at three levels and Always install security fixes. On Windows, the MSI service and the portable build both still treat `auto` as Check and notify (`crates/lodestar/src/update/windows/check.rs`, module docs), so the owner's choice does nothing there. The slice builds both on the path a manual Install already takes: signed and verified, inside the install window, health-checked, rolled back automatically on failure, and never for a release that needs manual steps. It runs after X-crfix-update, which holds `crates/lodestar/src/update/**`, and after X-win-upd-first-rollback: until that lands, the first in-app update after an MSI installed by hand can't roll back, which a manual Install covers with the guide's backup advice but an unattended one can't. It joins R-v1-cut's dependencies, since 1.0 ships the owner's settings on every platform. The guide's lines saying Windows never installs unattended change with it.
- **X-win-service-smoke waits for X-win-auto-install too,** so the service smoke tests the update engine as 1.0 ships it (its r30 notes).
- **X-win-upd-manual-rollback-2 (Opus, core) is fill work.** It wires the helper side that X-win-upd-manual-rollback built: the scrubbed snapshot first (that file's follow-up 1, a content-safety rule), then the helper's request, the API's answer and `lodestar rollback --update`. It runs after X-win-auto-install, which shares `crates/lodestar/src/update/windows/**`.
  - **A 1.0 limit if it isn't merged at the cut (runner, §2.19, flagged).** Windows then ships with automatic rollback only, as the user guide already says (PK-guide-3), and the release notes name it as a known limit. Automatic rollback after a failed health check works either way.

## Scope

- **Updating remote workers over the cluster channel stays out of 1.0,** as `docs/plan/2026-11-06-v06-workers.md` §5 Q13 already records (runner, flagged on 2026-11-06). 1.0 workers update the way their platform does, and the Workers screen shows each worker's version with that platform's steps, never a dead button (WK-16's notes). Nothing new to flag.

## Records

- r36's decisions file said "evening" for its merges; it now names them in UTC (`docs/owner-decisions.md` §2.35).
