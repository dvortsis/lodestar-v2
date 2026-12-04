# X-win-upd-first-rollback: rollback for the first in-app update after a hand-installed MSI

Runner brief, 2026-12-04. Opus, core. `/security-review` required (the helper runs as SYSTEM).

## The gap
PK-guide-3 found it (`docs/decisions/2026-11-11-PK-guide-3.md`, "The first in-app update after a hand-installed MSI can't roll back"). The helper keeps only MSIs it installed: an install rotates staging's `current\` (the running version's MSI and pins) to `previous\` and keeps the new one as `current\`. After an MSI installed by hand, `current\` is empty, so the first in-app update leaves no `previous\` and `rollback.rs` `previous_msi` answers "no MSI for {from} is kept". A failed probation then halts after the store step instead of reinstalling, and a manual Roll back is refused (`manual_plan`). The guide covers it today with backup advice, which an unattended install (X-win-auto-install, after this slice) can't rely on.

## What to build
Before the helper installs an update over a running version whose MSI it doesn't keep, it obtains that running version's MSI so a rollback can reinstall it. Propose the source and the order in step 0. Constraints:
1. **Only a verified MSI is kept.** Whatever the source, the MSI is checked exactly as an install's MSI is (signed release metadata, size and SHA-256 pins, the publisher signature check the install path already does) before it's written as `current\` with its `Pins`. Never keep Windows Installer's own cached copy (`%WINDIR%\Installer`): it isn't the signed release file.
2. **The running version is the one the service runs,** as the helper already determines it; never a version a request names.
3. **When it can't be obtained** (offline, the release is gone, the check fails): say what you recommend in step 0. The runner's starting point: a manual Install goes ahead with a notice that rollback isn't available for this update and the guide's backup advice; it never weakens the existing checks. X-win-auto-install will refuse to install unattended in that case.
4. **Same file rules as the rest of the helper:** everything beneath staging's pinned folders, no path resolved again, links refused, the new code idempotent across a crash at any step (tests with the existing fault points or new ones).
5. **No journal or pins format change** unless step 0 shows one is needed; if so, older helpers resuming the new format must refuse cleanly.
6. **`manual_plan`** keeps refusing a running version the helper didn't install unless the obtained MSI makes the plan sound; say which in step 0.
7. **Docs:** the guide's lines about the first update after a hand install (`docs/user/04-install-on-windows-and-linux.md`, Windows updates) change with it, through the `user-docs` skill. Grant requests for other paths go to the runner first.

## Owns
`crates/lodestar/src/update/windows/rollback.rs`, `crates/lodestar/src/update/windows/helper.rs` (slices.yaml). Expect to need `crates/lodestar/src/update/windows/msi.rs` or `check.rs` and the guide page: ask in step 0. Never beside X-sec-S8-28, X-sec-S5-* update slices or X-win-auto-install.

## Steps
0. A PR body with the plan (source, order, the can't-obtain case, tests, any extra paths), then wait for the runner's go.
1. Build, with tests that fail without the change (check by mutation), no fixed sleeps.
2. `/security-review`, then steward until ready.
