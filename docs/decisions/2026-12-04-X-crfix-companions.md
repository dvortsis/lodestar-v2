# X-crfix-companions part 1 decisions

Part 1 of X-crfix-companions: findings CMP-03 and CMP-04 from the 2026-11-13 code review, and the route editor item from the runner's r36 review. Part 2 (CMP-02) and part 3 (CMP-05) follow, each with its own file. Runner calls are the runner's (2026-12-04Z).

## CMP-03: template folders and Lodestar's data folder (security)

- **The gap:**
  - In a container, every template was built with no data folder and no taken folders (`DataFolders::none()`, `taken: Vec::new()`).
  - So `/srv`, or a folder inside a bind-mounted `/srv/lodestar`, could be given to a companion read-write, over `secrets.key`, the database and the auth file.
  - `lodestar companion compose` passed none even natively.
- **In a container, you give the host folder** (`TemplateRequest.data_dir`, `compose --data-dir`): the folder mapped to `/data`, Unraid's **Data** path.
  - It's required there. Without it the template is refused with `data_dir_required` (fail closed).
  - Natively the running instance's own folder is always checked, and `data_dir` is checked as well if given. On Windows the native folder is a drive path no host folder can name, as before.
  - Nothing reads the host path from inside the container. `/proc/self/mountinfo`'s root is relative to the source filesystem, so it can't prove an overlap on Unraid pools.
- **Other companions' folders are taken.**
  - A built template's settings and downloads folders are kept in `companions.<id>.folders`, one per line. Each build adds to them: a container from an earlier template may still mount its folders, so they stay taken until the companion is removed or forgotten.
  - The companion-files folder a gluetun template mounts is kept in `companions.gluetun-files.folders` (second read, I1). gluetun runs its post-rules as root, so no companion's folder may overlap it. Every gluetun template shares it, so it's a separate list (`ServiceInput.files`) that gluetun's own check ignores, and it isn't cleared with any one companion.
  - Templates are built one at a time from the check to the save, so two built at once can't take the same folder.
  - gluetun's companion-files folder is checked against every companion's kept folders, the routed companion's own older ones included (review I1): a rebuilt qBittorrent's earlier folder, which its old container may still write, can't hold what gluetun runs as root.
  - The rows are read raw: the same `companions.` prefix holds the sealed credential rows, which are blobs (review B1). Before, any saved credential made every template fail with `Internal("store")`.
- **Known limits (runner):**
  - The guide's `/var/lib/docker/volumes` advice for a named volume relies on `HostPath` refusing `/var/lib/docker` already. Where Docker keeps its data elsewhere (rootless Docker, some NAS systems), it gives no protection; enter the real folder there.
  - The folder rows of a companion that only ever had a template (nothing installed or added), and the `gluetun-files` row, are never cleared. They only refuse more; a way to clear them is a follow-up.
  - Remembering the data folder in the form, so it isn't typed each time, is a follow-up.
  - A template for another companion may not overlap them (`inside_other_companion`). The same companion can be built again with its own.
  - The row is cleared when the companion is removed (natively, with its credential rows) or forgotten (the guided path's `row_keys`).
  - The command line sees no rows, so its `taken` stays empty, and the packaging README says Lodestar knows only the folders of templates it built.
- **`DataFolders::new` takes the one folder.** Unraid's hot and cold paths are gone from its template. PK-unraid's "dead API to drop" note (`2026-11-11-PK-unraid.md:11`) was right about those two parameters, not about the main path, which this fix uses.
- **The user-visible text follows `user-docs`:**
  - the form's field is **Lodestar's data folder on the host**, with help that names Unraid's **Data** path and `/mnt/cache/appdata/lodestar`;
  - the refusal is a sentence that says where to find it;
  - section 8.3 of the guide shows where it is in Compose, section 8.4 where it is on Unraid.
- **Tests (each checked to fail without its change):**
  - `a_container_template_without_the_host_data_folder_is_refused` (and a refused template keeps nothing);
  - `kept_folders_are_taken_by_other_companions_only` (with folders kept across rebuilds);
  - `the_gluetun_companion_files_folder_is_kept_for_every_template`;
  - `kept_folders_are_read_beside_sealed_credentials` (review B1);
  - `the_companion_files_folder_is_none_of_the_routed_companions_old_folders` (review I1);
  - in `lodestar-companions`: `a_companion_files_folder_in_use_is_no_companions_folder`, next to the generator's existing tests of the data-folder and taken rules;
  - `removal_clears_the_template_folders`;
  - the CLI's `compose_keeps_out_of_lodestars_data_folder`;
- **Not tested:** the CLI's refusal when the release itself fails to save. `Releasing` is the same `forget_client` call serve's removal makes, and the manager refuses any release error before deleting (its own tests).
  - the web template test.
- **Where the rules are tested:** the shipped catalogue awaits its image pins, so in the binary every template is refused `awaiting_pin` before the folder rules run.
  - The binary's tests check what `Service::input` hands the generator (the data folder, `taken`, `files`) and what's kept.
  - The generator's refusals are tested in `lodestar-companions`, whose tests have a catalogue with pinned images.
  - The binary can't turn that crate's `testing` feature on, even for tests: CI's guard refuses any test-only feature in `cargo tree -p lodestar`, dev-dependencies included.
  - So `template` calling `remember` after a successful build has no binary-level test until images are pinned. That a refused template keeps nothing is tested.

## CMP-04: the CLI's removal and Integrations

- **The gap:** the CLI's manager used `Unwired`, whose `release` is the trait's default `Ok`. So `lodestar companion remove qbittorrent --yes` left `lodestar-qbittorrent` and its sealed password in Integrations, and a new install was then refused `managed_client_in_use`. This broke `2026-11-11-X-cmp-native-handover.md:38`.
- **The fix:** the CLI loads the settings registry over the store, which needs no running server, and releases the entry as serve does (`forget_client`).
  - A failed save refuses the removal before anything is deleted.
  - The list of what it deletes names the entry.
- **The CLI stops every companion an earlier run left running** (`pidfile::kill_orphans`, as serve does at start), not only the one being removed, and only once it holds the companion lock. Serve supervises companions only while it holds that lock, so no companion the CLI kills has a live supervisor (runner's condition). While serve runs, the CLI's open is refused and nothing is killed or deleted. The CLI loads the settings registry for `remove` only, so a bad saved setting doesn't stop `list` or `install`.
- **Tests:**
  - `remove_takes_the_managed_client_out_of_integrations`;
  - `remove_refuses_while_serve_holds_the_companions`, which holds only the companion lock over a store of its own, so the refusal is that lock's. A run record left in place proves nothing was killed.

  Both were checked to fail without their change.

## The route editor follows the row (runner, r36)

- With a VPN interface set and a direct route, the row said the companion follows the interface (or isn't started), while the route editor said "directly, outside any VPN" and warned so.
- The editor now reads the row's `interface`:
  - with `follows`, the route line says it follows the interface, and choosing Direct says so instead of the outside-any-VPN warning;
  - with `cant_follow`, it says it isn't started.
- **Known, ruled safe (runner):** a companion whose saved route is SOCKS5 has no `interface` value (part 2 of X-vpn-companions), so choosing Direct in its editor still shows the outside-any-VPN warning. It over-warns and never leaks. A follow-up, where the API reports what Direct would do (follows or cant_follow), fixes it.

## Size budgets (runner §2.26)

| Budget                                       | Before  | Measured | Limit               |
| -------------------------------------------- | ------- | -------- | ------------------- |
| Settings companions parts (on demand)        | 29.5 KB | 29.72 KB | 29.75 KB (raised)   |
| Settings companions route editor (on demand) | 6 KB    | 5.57 KB  | 6 KB                |
| Settings CompanionsScreen (first view)       | 33.5 KB | 33.47 KB | 33.5 KB (unchanged) |

The template form's data-folder field and its text (en and zh) are the parts' growth. They load only when the form opens; the first view doesn't change.
