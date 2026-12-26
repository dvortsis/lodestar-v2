# X-cmp-temp-folder decisions

Prowlarr, as Lodestar installs it, couldn't make the key for its login page, because it had no folder for temporary files. Each companion now has one of its own. No release has a build of a companion yet. Decided by the runner (2026-12-26).

- **`temp/` in the companion's own folder, on every system,** given as `TMPDIR` on Linux and macOS and as `TEMP` and `TMP` on Windows, as before there. A template can't replace it. The sandbox is as it was: the system's shared `/tmp` stays out of reach, and nothing runs from the companion's folder.
- **It's emptied before each start,** so files left by a crash don't pile up. A file that can't be deleted doesn't stop the start, folders are followed down to a fixed depth, and no link or junction is followed. It goes by the folder that's open rather than by its path, so what's swapped in meanwhile isn't touched. A link in its place stops the start, as it did on Windows.
- **The row of an installed qBittorrent says whom to sign in as** (`Companion.sign_in_as`, an addition to the API): Lodestar makes its login with a user name of its own, which was shown nowhere. The guide's sentence is M8-DOC-3b-5's.

## Tests
- `crates/companions/tests/limits.rs`: `a_file_made_in_the_temp_folder_can_be_kept`, in the real sandbox: a file is written in the system's folder for temporary files, moved to another folder of the companion's and read back, and `/tmp` is refused.
- `crates/companions/src/supervise/process.rs`: `the_temp_folder_starts_empty`, `a_very_deep_temp_folder_is_left`, `a_link_for_the_temp_folder_is_not_followed`, `a_swap_meanwhile_deletes_nothing_else`, and on Windows `a_junction_is_not_followed`.
- `crates/lodestar/src/companions.rs`: `the_row_names_whom_to_sign_in_as`, and `web/src/lib/features/settings/companions/companions.test.ts` for its words.
