# X-cmp-first-start-b decisions

Newer systemd versions don't let a service run programs from its data folder. The service file now allows that for companions and Lodestar's own updates only. Decided by the runner (2026-12-26). No release has a build of a companion yet.

- **Programs run from two folders of the state directory, and from nowhere else in it:** `companions` and `bin`. The rest of the data folder and the restart record's folder lose that right on every systemd that knows the setting (248 and later).
- **The two folders are made by a step ahead of the start,** `ExecStartPre=`, because systemd gives the right only to folders that exist by then. The step runs as the service's own user, and a failure in it doesn't stop the service: installs are then refused, as below. The runner's first form nested them in `StateDirectory=`. With `DynamicUser=`, systemd 245 and 249 then refuse to start the service, so that form isn't used.
- **A folder that isn't there doesn't stop the service,** as with a drop-in that changes `StateDirectory=`: each path has a `-`.
- **`ExecPaths=` also lifts a `noexec` that an administrator set on the disk,** for those two folders and this service only.
- **systemd before 248** logs that it doesn't know the two settings and starts the service as before.
- **Not narrower than `companions`.** An app's own data is in there too, but the paths differ for each app, so the unit would need a line for each. The app's sandbox already lets it run programs only from its install folder.
- **An install or update of a companion is refused ahead of the download where programs can't run from the folder,** on every Linux install (`start_noexec`), and also when that can't be read (`start_noexec_unknown`). It's the check in-app updates have, now shared.
- **In-app updates keep their refusal.** A verified update runs from a sealed copy in memory where the system allows it, so the right for `bin` is the fallback. The refusal's text now names the service file as well as the volume.
- **A start that isn't made says why in the log:** `launcher_exec_denied`, `launcher_exec_missing` or `launcher_exec_busy`, and `launcher_exec` for any other cause.
- **The commands to install the service file follow in the guide** (M8-DOC-3b-5). The screen names the file, `systemctl daemon-reload` and the restart: without the reload, a restart keeps the old service file.
- **An older service file with this version:** Lodestar runs as before. On a systemd that refuses programs in the data folder, companions and in-app updates are refused with the remedy.

## Tests
- `packaging/systemd/test_unit.py` pins the lines.
- `crates/companions/src/layout.rs`: `noexec_is_read_from_the_mount`.
- `crates/companions/tests/manager.rs`: `nothing_is_downloaded_where_programs_cant_run`, `the_folders_own_mount_is_what_is_read`.
- `crates/companions/src/supervise/limits_linux.rs`: `an_exec_that_fails_says_why`.
- `crates/companions/tests/limits.rs`: `a_launcher_that_cant_launch_fails_the_start` has a case for each reason.
- `web/src/lib/features/settings/companions/companions.test.ts` and `web/src/lib/features/wizard/companion/install.test.ts`: the words for both codes.
- `packaging/systemd/starts.sh` starts the unit with a small program in Lodestar's place: a new install, a second start, a data folder without the two folders, one of them that can't be made, and a drop-in that leaves a folder out. A workflow of its own runs it on `ubuntu-22.04` and `ubuntu-latest` when the unit changes. It builds nothing, so it takes seconds.
- Run by hand, each version in a container, also going back to the older service file. With 259 also an update's first run and `rollback --update`.

| systemd | Listed in `StateDirectory=` | As shipped: data folder, record folder | As shipped: `companions`, `bin` |
|---|---|---|---|
| 245 (Ubuntu 20.04) | doesn't start | as before, with a warning | run |
| 249 (Ubuntu 22.04) | doesn't start | refused | run |
| 252 (AlmaLinux 9) | starts | refused | run |
| 255 (Ubuntu 24.04) | starts | refused | run |
| 259 (Ubuntu 26.04) | starts | refused | run |
