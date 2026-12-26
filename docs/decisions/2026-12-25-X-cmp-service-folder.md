# X-cmp-service-folder decisions

What the qBittorrent install says where Lodestar can't save downloads. X-cmp-real-smoke found that the packaged Linux service refuses every folder, with a sentence that sends people to permissions. Decided by the runner (2026-12-25).

- **It's said before a folder is asked for,** at a first install of qBittorrent: in the install dialog, the first-run wizard and `lodestar companion install`. It names both other ways: qBittorrent as a container, or one you run yourself. It leaves room for a folder you opened to the service.
- **It informs and locks nothing.** The field stays, and a folder that passes the install's own write check is taken as before, such as one that a drop-in of your own opened. An update isn't told, because it keeps the folder it has.
- **Decided by what Lodestar's process sees,** not by who started it: `/` and `/var` are both mounted read-only for it, as `ProtectSystem=strict` does. The root alone isn't enough, because some Linux systems always mount theirs that way. A mount that can't be read counts as writable.
- **The terminal answers for the service in words** (runner). `lodestar companion install` runs only with the server stopped, and a shell can write where the service can't, so what the command sees isn't looked at. On Linux it says that Lodestar checks the folder again when it runs, and names the service's limit. It can't leave a folder the service can't use: no companion can be started from the terminal yet, so each install there ends in `not_wired`, is undone and puts the earlier folder back.
- **"Lodestar can't see that folder"** replaces "That folder doesn't exist" (`downloads_not_found`, unchanged as a code). The unit hides `/home` (`ProtectHome=yes`), so Lodestar can't know which of the two it is.
- **A login setting that couldn't be saved stops the companion, and the sentence now says to choose Restart** after saving again: a later save doesn't start one that's stopped.
- **The generated Compose service says how a Lodestar outside a container reaches the companion** (runner): create the network, let only this computer reach the web port (`127.0.0.1`), and the address to add. These are words in the comment at the top. No port is published for you, as before. In a container the text is as it was. The terminal's notice gives the whole command, with example folders and the service's data folder.
- **`lodestar companion compose` takes `--data-dir` in place of a data folder this account can't see.** The Linux service's is closed to everyone else. Without `--data-dir` it's still refused, and the refusal names it.
- **When the notice can't load,** the line for a missing part (X-part-missing) stands in its place, and the folder is asked for as before.
- **The guide's sentences for this are M8-DOC-3b-5's.**
- **The API change is additive:** `InstallOffer.disk_read_only`. No schema change.
- **The unit is as it was.** A supported way to open one folder is for after 1.0 (runner).

## Tests
- `crates/lodestar/src/companions.rs`: `only_a_disk_that_is_read_only_throughout_counts`, `a_mount_is_read_as_the_kernel_lists_it`, `an_offer_says_whether_the_disk_is_read_only`, `a_template_fits_where_lodestar_runs`.
- `crates/lodestar/src/cli/companion.rs`: `the_services_limit_is_said_ahead_of_the_folder`, `an_install_says_it_first`, `the_command_it_gives_is_accepted`.
- `crates/companions/tests/templates.rs`: `a_native_lodestar_is_told_how_to_reach_it`.
- `web/src/lib/features/settings/companions/companions.test.ts` and `web/src/lib/features/wizard/companion/install.test.ts`: it's said at a first install only, and the install goes on. `service-missing.test.ts`: it can't load.

## Also here (runner)
- **Two tests skip as root in a container that hides which program its first process is,** and say how to run them. In CI they fail instead of skipping.
- **`only_the_childs_own_listener_counts` looks again** when a look ran out of time on a busy computer.
