# X-aud-restore-drill decisions (#1607)

The restore drill the 2026-12-12 audit asked for (F-007): one integration test, `crates/lodestar/tests/backup_restore.rs`, runs `lodestar backup` while the server serves, restores by the guide's own steps into an empty data folder, and searches the rebuilt index. It runs on every OS the binary's tests run on. Architecture §7 and §8 are unchanged.

## The drill
- **The library is the v0.5.1 fixture** (`tests/fixtures/v051`), checked against its `SHA256SUMS` (every file, and that it lists them all) as `upgrade_v051.rs` does, and started once so the store and index are this build's. It already has six torrents with known names, sizes and file types, a `seal.key`, and an account with a known password. No new fixture was needed.
- **The backup goes to `--to` a folder outside the data folder,** standing in for the copy the guide has the user move off the machine. The source data folder is then stopped and, on Unix, deleted before the restore, so nothing restored can come from it. Windows can hold a file briefly after the process that had it open exits, so there the delete is best effort.
- **The restore follows the backup's own `README.txt`,** which the guide's per-platform steps (`docs/user/03-keep-lodestar-safe.md` §3.7) spell out:
  - The test asserts each README step's wording, so a change to the README's steps shows up here.
  - Step 3's "these files" are the files the README lists. The test asserts that this list is exactly the files in the folder, then copies those files.
  - Step 2 runs on a folder with nothing to delete, as written ("if they exist").
- **What passes:**
  - Five queries find exactly their torrents from an index built from the restored store: by name, by file extension, and by size on either side of a bound.
  - The restored folder had no index before the start.
  - The old password signs in, and the accepted Legal Notice survives.
  - `seal.key` and `auth.json` come back byte for byte.
- **Step 6 is checked through the API.** The session taken before the backup works again on the restored server, which is why the guide signs the other sessions out. `POST /api/v1/sessions/revoke-others` then ends it.
- **Commands run as root when the test starts as root** (`PUID=0`, `LODESTAR_ALLOW_ROOT=1`), as `tests/cli.rs` runs them. Who owns restored files is `maintenance_runs_as_puid`'s subject, not this drill's. Elsewhere those variables only log that they're ignored.
- **The server and HTTP helpers are copied from `upgrade_v051.rs`, not moved to `tests/common`.** Moving them would change `upgrade_v051.rs`, which this slice doesn't own. A module in `common/` would also be compiled into every test that declares `mod common`, and each of those would then fail the dead-code lint for helpers it doesn't use. Merging the two copies is a small follow-up for whoever next owns both files.

## What the drill found
- **The backup and restore work as the guide says.** No code changed.
- **One guide result didn't match.** In a data folder with no index for the running version, such as one Lodestar never started on, `lodestar reindex` prints `There's no search index yet.`, not the `The search index is marked for rebuild.` that the guide's Unraid, Compose and Windows step 4 and its "Rebuild the search index" table promise. v0.5.1 prints the same. Section 3.7 now gives both results (guide revision 3.32). It also says that `reindex` moves aside only this version's index: when an older version's index is still in the folder, the start serves it while the new one builds, so results can be incomplete or out of date until the build finishes. The README's step 4 makes no promise about the output, so it's unchanged.

## Follow-ups
- **`reindex` could also move older versions' indexes aside,** so a restored folder never serves an out-of-date index while it rebuilds. That's for a later slice that owns `crates/lodestar/src/cli/reindex.rs`.
