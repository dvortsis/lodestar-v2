# X-run-sheet-guard decisions

testerbox follows its run sheets by hand. Tests under `docs/soak/tools/` read those sheets and run some of their commands. The runner asked for both parts below (2026-12-28Z).

- **A pull request that changes only a run sheet runs the soak tools' tests.** Before, it skipped them, so a broken sheet could merge green. The sheets are `docs/operations/crawler-qual/README.md`, every page in `docs/operations/v1-testerbox/` and `docs/operations/imports/pilots/recovery/README.md` (`RUN_SHEETS` in `ci_changes.py`).
- **Nothing else runs because of a sheet.** `soak_tools` used to select the Windows collector's test too, and on `main` it brought in every heavy job (X-ci-trim). The Windows test now has its own output, `soak_collector`, which only `docs/soak/tools/` sets. `heavy` reads that one.
- **A sheet that these tests start to read later can't be forgotten.** `test_ci_changes.py` looks through them for paths under `docs/operations/`, and fails if one doesn't select the job.
- **The candidate's 24-hour sheet starts a VPN container that is down before it stops.** `docker start gluetun`, then up to 5 minutes to become healthy, as the qualification's sheet does. A restart of the machine leaves the container down, although its key may still work. Without `up again` the sheet stops, as before, and the container is neither removed nor made again.
- **That command is tested in all three sheets that have it,** run as written with stand-ins for Docker and `sleep`. The guard on the VPN container now also refuses a command that makes it again.
- **Not covered: the recovery run's own tests** (`docs/operations/imports/pilots/recovery/test_recovery.py`). They also read that sheet, but no CI job has ever run them, and the sheet says so. Whether CI should is the runner's call.
