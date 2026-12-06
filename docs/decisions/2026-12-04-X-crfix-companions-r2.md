# X-crfix-companions part 2 decisions

Part 2 of X-crfix-companions: finding CMP-02 from the 2026-11-13 code review. Part 1 is `2026-12-04-X-crfix-companions.md`; part 3 (CMP-05) follows. Runner calls are the runner's (2026-12-04Z).

## CMP-02: a native qBittorrent's downloads folder (data loss)

- **The gap:** nothing set `Supervised.downloads` or qBittorrent's save path.
  - Under the sandbox a native qBittorrent could write only its own folder, so everything it downloaded landed in `<data>/companions/qbittorrent/home/`.
  - Remove deletes that folder, with every download in it, and its confirmation said only "Folder: companions/qbittorrent".
- **The fix: a downloads folder, asked at install.**
  - `CompanionInstallRequest.downloads` (the API), `lodestar companion install --downloads` (the CLI), and a **Downloads folder** field in the install dialog and the setup wizard's qBittorrent step.
  - It's saved in `companions.qbittorrent.downloads` (`guided::downloads_key`), a raw settings row like the folders row, so a settings import can't write it.
  - Each start reads the row (`Prelaunch.downloads`) and grants it read-write. Each configuration sets it as qBittorrent's default save path (`ConfigureInput::downloads`). Both read the row at the time, so a changed row takes effect at the next start.
  - The managed download client in Integrations gets no save path: qBittorrent's own default is the folder, which is what a torrent without one uses.
- **The rule** (`downloads_rule`, the same for the API and the CLI):
  - Only qBittorrent takes one. Any other companion refuses a folder (`takes_no_downloads`).
  - A first install needs one (`downloads_required`). An update keeps the saved one unless another is given.
  - It must be a full path (`bad_downloads`) to an existing folder (`downloads_not_found`, so a typo isn't created silently), outside Lodestar's data folder in both directions (`downloads_overlap_data`) and outside the companion's own folder (`downloads_inside_companion`).
  - It's checked by the same function each start uses (`limits::check_downloads`), and saved as its real path, through any link, so the start grants exactly what was checked. Resolving a link rather than refusing it is accepted by the runner: the real path is checked at every start.
  - Lodestar must be able to create a file in it (`downloads_not_writable`, second read B1). Lodestar's process has the companion's own limits, so a folder it can't write would fail every download.
  - One that can't be installed here (a container, Windows' guided install, no pin) is asked for none: the manager refuses it for its own reason, as before.
- **Known limit: the Linux systemd service (second read, B1).** The shipped unit (`DynamicUser=yes`, `ProtectSystem=strict`, `ProtectHome=yes`) leaves only Lodestar's own state folder writable, so there every downloads folder is refused `downloads_not_writable`.
  - Section 8.5 says so and points to a container or section 8.7 until then.
  - Letting the service write to a folder you choose (a `ReadWritePaths=` drop-in, and an owner or group the dynamic user can write as) changes the unit's security defaults, so it's left to the runner as a follow-up. It's unreachable today: no native qBittorrent is pinned.
- **`limits::check` is tightened (runner: approved).** Each start now refuses a downloads folder inside the companion's own folder, as well as one overlapping Lodestar's data folder. Before, `<own>/downloads` was allowed.
  - No pinned native qBittorrent exists yet (the catalogue awaits its pins), so nothing installed breaks.
  - A start refused this way fails with `downloads_inside_companion` and isn't started; it never falls back to no folder.
- **The row's lifecycle:**
  - Saved before the install runs, so the first start has it. If the install fails, it's put back as it was while the install still holds the companion's lock, so another install can't save its own in between, and even when the request was dropped (second read, I1). A failed put-back is logged (`companions.install_failed`, step `downloads_restore`).
  - **Backstop:** a native qBittorrent with no readable row isn't started (its route is `None`), so it can never fall back to saving in its own folder (second read, I1).
  - Cleared when the companion is removed, with its credential and folders rows. Only a native install saves one, so a companion you added and forget never has one (`guided::row_keys` leaves it out).
  - The folder itself is never deleted. The removal plan lists it as a new kind, `kept`, with its full path, so the confirmation says it stays. The CLI's `remove` says "It keeps the downloads folder …".
- **Known limits (runner's review, for the runner to place):**
  - **A failed update with a new folder (I1).** The new row is saved before the install. If the update fails, the manager's undo restarts the old version inside the install, with the new folder granted and set as its save path; the row is put back only after. Until its next restart, that old version saves to the new folder. Nothing is lost. It can't be tested in the binary until a native qBittorrent is pinned, so it's recorded rather than changed without a test.
  - **No way to change or fix the folder on an installed qBittorrent (I3)** but an update with a new one. If the folder is deleted, each start is refused `bad_folder`, and the row shows the general sentence: a sentence of its own would grow the first view past its budget. A follow-up goes with the native pin.
  - **Changing the folder on an update (I2):** torrents in the old folder can't be written after the next start. The update's help and guide §8.5 say to move the files first.
- **Not tested:** the install putting the row back after a failed install, on both paths, and the rule's call to the write probe (the tests run as root, which writes anywhere; the probe itself is tested). The shipped catalogue awaits its pins, so every native install is refused before it reaches the manager in the binary's tests, and the binary can't turn on `lodestar-companions`' `testing` feature (CI's guard). The rule itself is tested through its `installable` seam, and saving and restoring is the same `save_downloads` call the tests use.
- **Tests (each checked to fail without its change):**
  - `a_downloads_folder_is_checked_before_its_saved` and the updated `<own>/downloads` case in `limits`;
  - `each_start_checks_the_downloads_folder_it_names` (`lodestar-companions`' supervised tests);
  - `a_first_native_qbittorrent_install_takes_a_downloads_folder` (every refusal code, an update, a companion that takes none);
  - `the_configuration_sets_the_downloads_folder_as_the_save_path` (`lodestar-companions`, runner's review B1): the configuration's input carries the folder as qBittorrent's save path;
  - `the_downloads_folder_reaches_each_start_and_survives_removal` (no start without the folder, the start's grant, the row read for the configuration, the `kept` item, the row cleared, the folder left);
  - `the_write_probe_leaves_nothing`;
  - the API's install test: the folder reaches the install, and a downloads refusal is a 400 on `field: downloads` with its message (second read, B2);
  - the CLI's `remove_keeps_the_downloads_folder`;
  - the web tests for the request body, the refusal sentences and the remove dialog's kept folder.

## Outside the brief's owns (runner: approved)

- `crates/api`: the request field, the `kept` removal kind, the trait's and handler's signature, and the fakes in its tests.
- `crates/lodestar/src/cli/mod.rs`: the parse test's new `downloads: None`.
- `web/`: the install dialog, the wizard step, the remove dialog, messages (en and zh), and the regenerated `openapi.json` and `schema.d.ts`.
- `docs/user/08-add-companions.md` and its revisions entry.

## The web UI

- The install dialog asks for the **Downloads folder** only for qBittorrent that Lodestar will run. On an update its help says to leave it empty to keep the current one, and an empty field isn't sent.
- A downloads refusal shows its sentence on the field. The dialog words the install's failure itself, from the error the row hands it, so the six sentences load with the dialog and not with the first view.
- The setup wizard's qBittorrent step has the same field. A downloads refusal returns to the confirmation with the offer and the typed folder kept, instead of the failed state.
- The remove dialog lists a `kept` item apart from what's deleted: "Kept: the downloads folder … and everything in it."

## Size budgets (runner §2.26)

| Budget                                       | Before   | Measured | Limit               |
| -------------------------------------------- | -------- | -------- | ------------------- |
| Settings CompanionsScreen (first view)       | 33.47 KB | 33.50 KB | 33.5 KB (unchanged) |
| Settings companions parts (on demand)        | 29.72 KB | 31.49 KB | 31.75 KB (raised)   |
| Sources companion chip and setup (on demand) | 27.41 KB | 29.06 KB | 29.25 KB (raised)   |
| Wizard steps (on demand)                     | 55.51 KB | 57.07 KB | 57.25 KB (raised)   |

The growth is the downloads field (the field and input components these chunks didn't load before), its help and refusal sentences in en and zh, and the kept folder's line. The sentences were shortened before measuring. Each grows a chunk that loads only when its dialog or step opens.
