# X-upgrade-smoke-forms decisions

- **The release checks now also update the Linux service and the portable Windows ZIP.** The image and the MSI were covered already (X-upgrade-smoke-main).
- **Only from the newest released version** (runner, 2026-12-26). The library's format changes are tested from every version with the image and the MSI. These two test what only they have: the unit, the service's own account and systemd's folder; the launcher, its window and the `data` folder. The newest row moves on with each release.
- **They follow the user guide, step by step.** The way back is the copy of the data folder made before the update, not `lodestar rollback`, because that's what the guide gives for these two. The service test runs the guide's own two blocks for the copy and the way back, read from the page (`packaging/smoke/guide.py`). A file check on every pull request compares the guide's install commands with the test's, and stops when the two blocks change in a way the test doesn't know.
- **Everything runs twice,** with another setting each time. The second way back must end with the second copy: a backup or a folder set aside that lands inside an older one would bring back the wrong library.
- **The service:** after each start, the program that runs is the one just installed, the unit in use is the one from the tarball, it doesn't run as root, it wasn't started twice, and nobody else can open its data folder. Each stop must be clean.
- **The ZIP is started with `Start Lodestar.cmd` and stopped with a real Ctrl+C** in its window (`packaging/smoke/portable.py`). Lodestar is never killed: that would hide a fault in its clean stop.
- **`Start Lodestar.cmd` opens the web page from Windows' own folder now, no longer from its own** (runner, 2026-12-26). In the test's first run Windows refused to delete the folder just after the stop. Most likely the launcher's small window held it, which waits 3 seconds before it opens the page. With the old launcher the folder was free moments later, so a browser that keeps it in use wasn't shown; the change covers that too. The test uses this ZIP by itself first, and its folder must be deletable afterwards.
- **Only x86_64.** The aarch64 tarball can't run on that runner.
- **Unraid has no run of its own.** It uses the same image. Its templates have the same fields and defaults as v0.6.1's; only descriptions and links differ.
- **`packaging/smoke/shared.ps1`** holds what the two Windows tests share. It was moved out of `upgrade.ps1`, not copied.
- **Each row in `released.json` has the checksums of the tarball and the ZIP too,** from the release's signed `SHA256SUMS`.

## Tried before CI
- **The service test,** with v0.6.1's real tarball and a build of `main`, under systemd 255 in a container: 17 seconds without the download. A unit that runs as root and one with another data folder both fail it.
- **The ZIP test's PowerShell,** on Linux with Linux programs and a stand-in for the window. Then the first package build on Windows: the real window opened and Ctrl+C stopped Lodestar cleanly in all five starts.
