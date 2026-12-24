# X-cmp-home-guard decisions

A companion's downloads folder can't be the home folder of the account Lodestar runs under, wherever that is (runner, 2026-12-24).

## What the code does
- **Refused as a downloads folder:** the account's home folder, any folder that holds it, and any hidden folder directly in it, with everything below. An ordinary folder inside it, such as `Downloads`, is fine.
- **The home folder comes from the account's record** in `/etc/passwd` and from `HOME`: both count. `/home/<user>` is refused by its path, whoever's it is.
- **Links are followed first,** so a link to it is refused too.
- **At every start the mount table is read too** (Linux), as for the data folder. So the home folder is refused at any place it's mounted, and so is a downloads folder with it mounted somewhere below.
- **When:** at the install, and again at every start.
- **At the install it's the refusal that's there already,** `bad_downloads`; its sentence now names hidden folders and folders that hold a home folder. No schema change.
- **At a start, the row says why and what to do:** remove the companion and install it again with another folder. New failure code: `downloads_home`.
- **The packaged service and containers are as they were:** the service's account has no home folder of its own, and a container installs no companion.

## Size limits
Each is set to what was measured (`web/.size-limit.mjs`; runner grant, 2026-12-25):
- Settings companions login and failure: 3,537 → 3,729 B, for the new reason on the row.
- Logging event names, companions: 1,160 → 1,164 B, for an event that covers a failed start too.

## Tests
- `crates/companions/src/supervise/limits.rs`: `a_home_folder_is_never_the_downloads_folder`; `limits_linux.rs`: `a_home_folder_is_caught_at_its_other_mounts`.
- `crates/companions/tests/supervised.rs`: `each_start_checks_the_downloads_folder_it_names`, in a process of its own with a home folder of its own.
- `crates/companions/tests/gate.rs`: `a_failed_start_gives_its_own_reason`.
- `crates/lodestar/src/companions.rs`: `a_first_native_qbittorrent_install_takes_a_downloads_folder`, the same way, and `a_failed_start_names_what_to_fix`.
- `web/src/lib/features/settings/companions/companions.test.ts`: "says to choose another downloads folder when it is a home folder".
