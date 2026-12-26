# X-cmp-update-folder decisions

An update of qBittorrent that fails goes back to the earlier version with the downloads folder it had. Decided by the runner (2026-12-25); it completes X-cmp-home-guard and X-cmp-first-start.

- **The folder is put back before the earlier version starts again,** wherever the update failed: at its start, its health check or its settings. So that version is given access to its own folder and saves there, and it's started once.
- **The manager runs it as part of undoing the update** (`Manager::install_or`). A failure that never stopped the earlier version, and a first install's, are put back after the install, as before.
- **A folder that can't be put back is logged** (`companions.install_failed`, step `downloads_restore`), and the earlier version still starts.
- **What the failed version printed stays in the companion's log,** ahead of the earlier version's, with a line between them that says Lodestar went back. It's there until the next start, or a restart of Lodestar.
- **Known limit** (runner): after a crash of Lodestar during an update, the earlier version keeps the folder chosen for the new one. Its sandbox has that folder only, and it saves there: both read the one saved setting at each start.
- **No API, setting or schema change.**

## Tests
- `crates/companions/tests/manager.rs`: `an_undone_update_starts_the_earlier_version_with_what_it_had`.
- `crates/companions/tests/supervised.rs`: `the_log_of_an_undone_update_is_kept`.
- `crates/companions/tests/limits.rs`: `a_start_has_the_one_downloads_folder_it_names`.
- `crates/lodestar/src/companions.rs`: `a_failed_install_puts_its_own_folder_back`, `after_a_crash_in_an_update_the_earlier_version_has_one_folder`.
