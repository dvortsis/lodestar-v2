# Windows 1.0 soak: runbook

This is the owner's run for gate **G-v1-windows**. It tests the release candidate (RC) installer on your Windows PC, the way a normal user runs Lodestar: as a Windows service. It takes about **26 hours**, of which you are busy for about 50 minutes.

**Pass means these four hold** (the report's **Windows 1.0 checks** lists service restart, build binding, upgrade and uninstall; memory has its own section):

1. **Memory.** Private memory grows by no more than 2.0 MiB an hour over hours 12–24 (upper 95 % bound). This is CR-0's rule, unchanged.
2. **No service restart, same build throughout.** The service runs as one process for the whole 24 hours, and its program file (SHA-256) never changes during the run. The hash is the proof of which build ran: every candidate's installer has the same file name, and `lodestar --version` only says which candidate it calls itself.
3. **Upgrade.** Upgrading from the last public release (`<last-release>`, below) leaves the service running on the new program file, with your data.
4. **Clean uninstall.** The service and program files are gone, and your data is kept or removed as you chose.

A *service* is a program Windows starts by itself and keeps running in the background. You do not need to sign in for it to run.

## Before you start

**Wait for the runner's word.** One thing has to be settled first: whether this PC has to crawl through a VPN ([the question](../operations/v1-gates.md#questions)). Phase 1 leaves Lodestar crawling, and this page doesn't set up a VPN.

- Windows 10 or 11, an administrator account, Python 3.12 or newer, and [PowerShell 7](https://learn.microsoft.com/powershell/scripting/install/installing-powershell-on-windows) (`pwsh`).
- At least 50 GB free on `C:`. Docker Desktop stopped. Windows set not to sleep (Settings → System → Power), and **Windows Update paused for 1 week** (Settings → Windows Update → Pause updates; you resume it in Phase 5), because a forced restart ends the run.
- Do not run the soak on a PC whose Lodestar data you want to keep. If it has one, first [back up its data](../user/03-keep-lodestar-safe.md#37-back-up-and-restore), or use another PC.
- Two installers: the MSI of the **last public release** before the RC (v0.6.1 on 2026-12-29Z, so `<last-release>` below means `lodestar-0.6.1-x86_64.msi`) and the RC MSI. **The RC's file is `lodestar-1.0.0-x86_64.msi`, without `rc`,** and 1.0.0's own will have the same name. It's in the RC's draft on the [releases page](https://github.com/dvortsis/lodestar-v2/releases), which only you see while signed in. Check both as [section 4.2 of the user guide](../user/04-install-on-windows-and-linux.md#42-check-the-download-before-you-run-it) describes.
- A copy of this repository, for `docs/soak/tools`.
- Remove any earlier Lodestar first, so this run starts clean. This **deletes its data, and you can't undo it**: `Start-Process msiexec -ArgumentList '/x', '<old-msi>', 'REMOVE_DATA=1' -Wait`.

All commands run in an **elevated** PowerShell 7 (Start → `pwsh` → Run as administrator). Set these once. The run folder must not exist yet. Open PowerShell in the folder that holds both MSI files first (`cd` to it), because the `msiexec` commands use bare file names.

```powershell
$Tools = 'C:\path\to\repo\docs\soak\tools'
$Run   = 'C:\LodestarSoak\run'
$Life  = 'C:\LodestarSoak\lifecycle.json'
. "$Tools\cr0-common.ps1"
New-Item -ItemType Directory C:\LodestarSoak | Out-Null
```

## Phase 1: install the last release and let it fill (about 1 h)

1. Install `<last-release>` with the default options. Open `http://localhost:8090/`, finish first-run setup, and leave it crawling.
2. In Lodestar's settings, set **Intensity** to the preset the runner names: the one that G-cr-qual qualified.
3. Wait until the torrent count is above zero (about 30 minutes). Then record where you start, before the upgrade:

   ```powershell
   $Before  = Get-SoakTorrentCount '127.0.0.1:8090'
   $FromVer = Get-SoakInstalledVersion   # information only
   $OldPid  = Get-SoakServiceIdentity Lodestar
   $OldImg  = (Get-SoakServiceImage Lodestar).sha256   # the runner compares it with lodestar.exe in <last-release>'s portable zip
   ```

## Phase 2: upgrade to the RC (about 10 min)

1. Install the RC MSI over the top, default options. Do not uninstall first. Accept the administrator prompt. The command waits until the installer finishes:

   ```powershell
   Start-Process msiexec -ArgumentList '/i', 'lodestar-1.0.0-x86_64.msi' -Wait
   ```
2. Wait until `Get-Service Lodestar` shows `Running` **and** `http://localhost:8090/` loads (the upgrade restarts the service; if the next command fails with a metrics error, wait a minute and run it again), then record the upgrade:

   ```powershell
   Save-SoakUpgrade $Life -FromVersion $FromVer -FromImageSha256 $OldImg -TorrentsBefore $Before -PreviousStartTicks $OldPid.start_ticks -Bind 127.0.0.1:8090
   ```

3. In Lodestar's settings (Settings → Updates), check that automatic updates are **Off**, which is the Windows default. An update installed during the soak would restart the service and fail the run. Lodestar first shows its Legal Notice once more, because 1.0 has a newer one: confirm it.

   **Result:** `lifecycle.json` holds the two versions, the program file's hash before and after, whether the service runs, restarted and runs the installed program, whether the data folder is non-empty, and the torrent count before and after. **Pass needs** `torrents_after` at least `torrents_before`.

## Phase 3: a dry run, then the 24 h soak (about 25 h)

**First the dry run, about 7 minutes.** It goes the whole way, from the start to a verdict, so a fault shows now and not after a day. Restart the service first, as after every upgrade:

```powershell
Restart-Service Lodestar
$Dry = 'C:\LodestarSoak\dry-run'
pwsh -File "$Tools\cr0-soak.ps1" -Exe 'C:\Program Files\Lodestar\lodestar.exe' -Root $Dry `
  -Commit <rc-commit-sha> -Ui embedded -Bind 127.0.0.1:8090 -ServiceName Lodestar -DryRun
Copy-Item $Life "$Dry\lifecycle.json"
python "$Tools\analyze_cr0.py" $Dry --dry-run | Tee-Object C:\LodestarSoak\dry-run.txt
```

**Go on only if the last line starts with `DRY RUN PASSED`.** Each line above it is one check, `ok` or `FAIL`, with what it saw. If one failed, don't start the 24 hours: send the runner those lines (they're also in `C:\LodestarSoak\dry-run.txt`) and the file `$Dry\events.log`. A second dry run needs a new folder name, because the collector never writes into an old one. The dry run changes nothing in Lodestar, and it doesn't count as the soak.

**Then the soak.** Start the collector. It watches the service and never stops or restarts it. It waits until the crawler samples, which is at once since CR-0w, then a 30-minute warm-up, then records 24 hours.

```powershell
pwsh -File "$Tools\cr0-soak.ps1" -Exe 'C:\Program Files\Lodestar\lodestar.exe' -Root $Run `
  -Commit <rc-commit-sha> -Ui embedded -Bind 127.0.0.1:8090 -ServiceName Lodestar
```

The collector refuses to start if the running service isn't the installed `lodestar.exe`, or if `-Exe` isn't that file. After an upgrade, restart the service (`Restart-Service Lodestar` in the elevated PowerShell), or reboot if Windows says a restart is pending, then start it again. Restart after every upgrade even if the check passes.

Leave the window open and the PC awake. The collector asks Windows not to go to sleep while it runs, but closing a laptop's lid can still do it. If the PC does sleep between hours 12 and 24, the run ends with `sampling_gap_voids_memory_window`, because the memory rule can't be judged any more. If it sleeps earlier, the run goes on, but the report will say `Gate evidence: no: coverage_below_required`, because a minute or two without a reading already leaves less than 24 measured hours. To check progress, read `$Run\status.json`. To stop early, create the file `$Run\stop.request`: the run then does not count.

**Result:** the window ends with `reason: baseline_window_complete` in `$Run\result.json`. Don't restart the service, Windows or the PC during the run. A restart ends the run early and the restart check fails; you start again from Phase 3, with a new folder name in `$Run`. **With any other `reason`, stop here and don't uninstall:** send the runner `$Run\result.json` and `$Run\events.log`.

## Phase 4: uninstall (about 5 min)

1. Keep the lifecycle file with the run, then uninstall and record it. Choose **kept** (the default uninstall) for this run:

   ```powershell
   Move-Item $Life "$Run\lifecycle.json"
   Start-Process msiexec -ArgumentList '/x', 'lodestar-1.0.0-x86_64.msi' -Wait
   Save-SoakUninstall "$Run\lifecycle.json" -DataPolicy kept
   ```

   Use the same MSI file you installed. To also check data removal, add `'REMOVE_DATA=1'` to the `-ArgumentList` and pass `-DataPolicy removed`.

   **Result:** the service and `C:\Program Files\Lodestar` are gone; `C:\ProgramData\Lodestar` is still there (kept) or gone (removed).

## Phase 5: verdict (about 5 min)

```powershell
python "$Tools\analyze_cr0.py" $Run --output C:\LodestarSoak\report.md
```

Resume Windows Update (Settings → Windows Update → Resume updates).

Open `report.md`. The **Memory gate** says "meets the bar", and the **Windows 1.0 checks** section shows `pass` on all four lines: service restart, build binding, upgrade and uninstall. `absent` or `fail` on any of them is not a pass. **A line "Lookup slots: the build says …" isn't a pass either:** the build's number of lookups isn't its preset's. Send the report to the runner. If the line **Gate evidence** near the top says `no`, send the report all the same and point the runner to that line.

## What to send back

Send the runner **`report.md`** (the runner checks `service_image_sha256` in `run.json` against the `lodestar.exe` inside the RC's portable zip), plus `$Run\run.json`, `$Run\result.json`, `$Run\lifecycle.json` and the dry run's output, `C:\LodestarSoak\dry-run.txt`. They hold versions, hashes, counts, memory figures and pass/fail lines only. The time-zone field is withheld in service mode.

**Never send** the raw `samples.jsonl` or `metrics` folder unless asked, the database, anything under `C:\ProgramData\Lodestar` (logs, keys, the setup token), your password, or screenshots of the web page. Keep them private.
