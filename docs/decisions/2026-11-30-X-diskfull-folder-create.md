# X-diskfull-folder-create decisions

Queue item 3u, a follow-up to X-diskfull-start-message (3l), found in its review. The runner approved the plan below.

- **Cause.** `Services::start` turned `data_dir::ensure`'s `io::Error` into a String (`creating <path>: <error>`). That dropped the error chain, so 3l's disk-full check never saw the OS's disk-full error when the data folder couldn't be created. The console said only `serve: creating <path>: No space left on device (os error 28)`, and the log said `error=failed`.
- **Fix.** A small error type, `CreateDataDir { path, source }`, in `services.rs`. Its text is unchanged, and the `io::Error` is its source. A full disk then maps to `data_folder_disk_full`, and the console names the folder and its free space, as it does for the store. Any other create error, such as permission denied, keeps its text and kind.
- **Tests (`main.rs`).**
  - A wrapped disk-full error counts as a full disk.
  - A wrapped permission-denied error doesn't, even with no room, and its kind is never `data_folder_disk_full` (the runner asked for this assertion).
  - Two nits held from 3l's review: `failure_kind` with a data folder, the Windows service's path, which Linux doesn't compile; and a wording fix in 3l's decisions file.
- **Not changed (listed as the runner asked).** Other start-path errors in `services.rs` that are still turned into Strings, so a full disk there isn't recognised:
  - `seal_key`: `creating <path>: <error>` when the filter's seal key file is created.
  - `loading auth: <error>` from `Auth::load`.
  - `reading the Prowlarr source's settings: <error>`.
