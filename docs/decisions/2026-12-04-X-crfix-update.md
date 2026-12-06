# X-crfix-update decisions (#1280)

The code review's UPDATE-03, UPDATE-04 and UPDATE-06, in the updater (architecture §12.2). The design was approved by the runner as written on 2026-12-04.

## UPDATE-03: a rollback that restores the store moves the whole search index aside

- **The rule, on all three paths:** when a rollback restores a store snapshot, the whole index root (`<data>/index`) is renamed to `index.before-rollback-<YYYYMMDD>-<HHMMSS>`, exactly as `lodestar rollback` does. `lodestar_search` already deletes that folder at the next index open (`rebuild.rs` `moved_aside` / `purge_moved_aside`), and the index rebuilds from the restored store. Before, the Unix journal removed only the index folders newer than `index_before`, which is empty outside probation, and Windows removed none: the index kept torrents the restored store no longer has. The aside name comes from one function, `update::layout::index_aside`, tested against the name the search crate purges.
- **A rename, never a delete:** it's O(1), needs no free space, and an index that's already gone counts as done, so every step stays idempotent when a crash resumes it.
- **Unix journal (step 5):** keys on `journal.snapshot.is_some()` and stamps the name from `journal.at`, so a resumed step 5 names the same folder. Without a snapshot, step 5 is unchanged. **No journal format change:** the journal refuses unknown fields, and the decision reads existing ones, so an older build resuming this build's journal still does its own step 5. A link in place of the root is renamed itself, never followed.
- **Windows MSI helper (SYSTEM, step 3):** after the snapshot is renamed over the store, beneath the same pinned data folder, `index` is opened as a folder with `DELETE` access (`lodestar_winfs::open_deletable`, `Beneath::dir()`) and renamed by that handle (`layout::Pin::rename_dir`). No path is resolved again. A link or junction (or anything but a folder) in place of `index` is refused by the open, like every entry SYSTEM touches: the rollback halts rather than rename through it. The store is already restored by then and the rollback marker keeps the service from starting. That halt has its own recovery text (cause `Index`): it says the store _was_ restored and adds the step "move or delete `<data>\index`; if it's a link, remove the link itself, not its target", so an administrator doesn't bring the service back over the stale index. Any other failure (a sharing violation or a denied access from antivirus, the indexer or a backup holding a file under `index`, after the open and rename's own retries of about 1.3 s) isn't final: the rollback is left pending for the helper's next run, which finds the snapshot gone and the store restored (done) and tries the index again. Reviewed with /security-review.
- **Windows portable (the user's own process):** the same rename beside the store with `layout::rename_retrying`, only when a snapshot was restored. A failure refuses the start with a new log code, **`index_not_moved`** (`update.install_failed`), so the next start tries again (the store restore counts as done once the snapshot is gone and the store is it); the store restore keeps `store_not_restored`. The restore runs in the program rolled back _to_, so this applies when that version carries this change; a rollback to an older portable build restores the store as before and leaves the index.

## UPDATE-04: probation attempts and time can't be lost to a failed write

- **An attempt that can't be recorded starts nothing.** If `pending` can't be written when an attempt is charged, the supervisor says why and what to do ("free some space on that disk or make the folder writable by Lodestar's user, then start Lodestar again") and exits non-zero before it starts the child. Before, it started anyway and every start re-read the same count, so probation never ran out. This follows the existing rule for repairing `pending` ("Nothing will start until it can be written"). Docker's or systemd's restart policy backs off; nothing touches the store.
- **The supervisor also keeps what it charged in memory,** keyed by version and kind: attempts and used time. Charging, settling time, the out-of-attempts check and refunds take the larger of memory and `pending`. A used-time write that fails is still counted for this process, and a `pending` repaired or rewritten with a lower count can't give a failing version more tries than it had. Its scope is one probation: memory is cleared when the probation passes, when its rollback begins and when a switch writes a fresh `pending`.

## UPDATE-06: the Windows inventory, built now or stated for 1.0

- **Install automatically (MSI and portable: `mode: auto`, `when: window`, Always install security fixes):** not here. The runner placed it as its own slice, **X-win-auto-install**, gating the 1.0 cut, because owner §2.13 already promises it. Until it merges the policy treats `auto` as Check and notify.
- **Manual Roll back on Windows (`POST /updates/rollback`, `lodestar rollback --update`):** its own slice, **X-win-manual-rollback**, as fill work. If it isn't merged at the cut, it's a stated 1.0 limit, which the runner flags to the owner. The automatic rollback after a failed probation is built. `lodestar rollback <snapshot>` (store only) works on Windows.
- **Worker updates over the cluster channel (§12.2 "Workers"):** moved to 1.1; the runner records and flags it. Workers update by their own install meanwhile.
- **The other rows, as approved:**
  - A notifier with no installer handle answers `not_built_yet` only in tests; every Windows build gets both handles. No change.
  - Targets other than Unix and Windows answer `windows_helper`: no such target ships. Stated for 1.0.
  - Windows probation is 60 s Running, one attempt, no self-test: already flagged to the owner in `2026-11-09-PK-win-upd-3.md`. Stated for 1.0.
  - `history.json` on Windows: already written (X-win-upd-history). No change.
  - Index clean-up on Windows: built here (UPDATE-03) for rollbacks that restore the store. A rollback without a store migration still keeps the failed version's own new index folders on Windows; they cost disk only.
  - Nightly has no key: owner §2.52, Nightly checks stay off until it exists. Stated for 1.0.
  - The stale "Install and Roll back answer `not_built_yet`" doc comments in `update/mod.rs`, `update/windows/mod.rs` and the `update/windows/check.rs` header now say what's built and name the two follow-up slices.

## Architecture §12.2

Step 5's text in `docs/architecture.md` stays as it is; this file records the change (a snapshot rollback moves the whole index aside).

## Tests and size

- Each test fails without its change, and none sleeps for a fixed time.
- UPDATE-03: the journal moves the index aside for a snapshot rollback outside probation, keeps it without a snapshot, repeats step 5 as a no-op and renames a linked root without following it; the helper's restore moves it aside, repeats as a no-op, halts on a link with the index recovery steps, and leaves any other failure to its next run, which finishes; the Event Log text keeps its fixed shapes for the new cause; the portable rollback moves it aside with and without a migration, and an index that can't be moved refuses the start (store restored, journal kept) until a later start moves it once and clears the journal; `Pin::rename_dir` renames a pinned folder and refuses a link (Unix) or a junction (Windows); the aside name matches the one the search crate purges.
- UPDATE-04: supervisor unit tests for the refusal and for memory outlasting a failed write and a stale `pending` (three charged attempts reach the rollback), and an end-to-end test in `crates/lodestar/tests/supervisor.rs` (granted by the runner) where an unwritable `pending` starts nothing and the next start charges the attempt.
- No web change, so the Search page's first load is unchanged.
