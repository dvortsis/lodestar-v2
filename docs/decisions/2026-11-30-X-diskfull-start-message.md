# X-diskfull-start-message decisions

Queue item 3l, from X-test-vm's drills: a start with a full disk exits 1, and all the console says is `serve: sqlite: disk I/O error`. The log event `app.command_failed` says only `error=failed`. Neither one mentions disk space or the data folder. The runner approved the plan below; its rulings are recorded under Rulings.

- **Cause (from the code).** `serve`'s error goes through `command_failed` (`crates/lodestar/src/main.rs`). That prints the error's own text, and the log event gets a fixed kind from `failure_kind`. Today `failure_kind` names only the store's WAL refusal (`store_wal_unavailable`). When the disk is full, SQLite usually reports `SQLITE_IOERR` ("disk I/O error"), for example when the WAL's shared memory or a page write can't grow. `SQLITE_FULL` ("database or disk is full") is less common. A failed file write outside SQLite gives `ENOSPC` or `ERROR_DISK_FULL`. Nothing on the start path maps any of these to disk space.
- **Plan.**
  - A start failure counts as a full disk in two cases:
    - the error chain holds `SQLITE_FULL` or an OS disk-full error (`ENOSPC`, `EDQUOT`, `ERROR_DISK_FULL`, `ERROR_HANDLE_DISK_FULL`, or the kinds `StorageFull` and `QuotaExceeded`). This is the same test as the logging sink's `disk_full`, copied as `os_disk_full` in `main.rs` because the logging one is private to a module this slice doesn't own;
    - it holds `SQLITE_IOERR` and the data folder's volume has less than 64 MiB free (`free_bytes`, as Settings' system info reads it). An I/O error with room to spare keeps today's text.
  - The console line then says the disk that holds the data folder is full. It names the folder's path and the free space, says to free space there and start again, and keeps the original error at the end.
  - The log event gets a new fixed kind, `data_folder_disk_full`. Labels never carry a path, so the event names no path and no number.
  - The Windows service's `service.failed` uses the same kind.
- **Files to own.**
  - `crates/lodestar/src/main.rs`: `command_failed`, `failure_kind` and their tests.
  - `crates/lodestar/src/windows/service.rs`: the one `failure_kind` call, which passes the data folder.
  - `crates/lodestar/src/system/info.rs`: `free_bytes` made `pub(crate)`, with no other change.
  - This file, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement.
- **Tests.**
  - The kind for each case: `SQLITE_FULL`, an OS disk-full error, `SQLITE_IOERR` with low free space versus plenty, and other errors.
  - The console text, built from an injected error and an injected free-space reading, so no test needs a full disk.
  - The event carries the new kind and no path.
- **Not in scope.**
  - `crates/search/src/index.rs`, `retry_dir.rs` and `live.rs` (3r).
  - `crates/pipeline/src/lib.rs` and the stop classification (3q).
  - The other `cli` commands' failures, which go through `command_failed` too. They'd get the same mapping only where they pass a data folder, and this slice passes it only for `serve`.
- **Rulings (runner, 2026-11-30).**
  - 64 MiB is a runner number, not an owner one.
  - When free space can't be read, a bare `SQLITE_IOERR` doesn't count as a full disk. Only `SQLITE_FULL` or an OS disk-full error does.
  - Scope is `serve` and the Windows service, plus any store CLI command already going through `command_failed`. Only `serve` does today, so no other command changes. No new plumbing for the others.
  - The event carries the kind only, never a path. The user docs don't list start-failure kinds, so there's nothing to add there.
- **Console text.** `serve: the disk that holds the data folder is full (3 MiB free). Free some space on it, then start Lodestar again. Data folder: <path>. (<original error>)`. Under 1 MiB it shows KiB, and with free space unknown it says so. The path appears only on the console, which already prints the original error's text.
