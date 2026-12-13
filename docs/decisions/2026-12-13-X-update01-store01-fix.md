# X-update01-store01-fix decisions (PR pending)

The record for held findings UPDATE-01 (blocking), STORE-01 (blocking) and UPDATE-05 (important), surface "update rollback and store restore", from the 2026-11-13 code review. Their detail is held until a release ships the fix (`docs/security/v1/README.md` §5), so this file names them by id, severity and surface only. Decided by the runner, 2026-12-13.

## Already fixed on `main`; this PR changes no code
- **Step 0 checked each finding against `main` at 5c6d7713.** All three are fixed by an earlier merged change, and none still holds.
- **No code is added** (runner, 2026-12-13).
- **R-sec-cut tracks this slice by its merged PR,** so the record lands as a docs-only PR.
- **The runner holds the change and the tests that assert it.** Each test passes at this PR's base and fails with the fix removed (a local check). They're named here when the detail is published (§5).
