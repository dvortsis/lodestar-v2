# Chapter 6: Troubleshooting

This chapter lists common problems with fixes, then says how to get help.

## 6.1 Common problems

| Problem | Likely cause | Fix |
|---|---|---|
| The web page doesn't load | The [container](glossary.md#container) isn't running, or the port is taken | Check that the container shows as started. On Unraid, open the Docker tab. With Compose, run `docker compose ps` on the Docker host. If another app uses `8090`, change the host side of the **Web UI** port. |
| The page says "Lodestar doesn't answer to this name" (421 Misdirected Request), or an app reports `[421:MisdirectedRequest]`. | You opened Lodestar by a name it doesn't know, such as a reverse proxy's name or a `ts.net` name, or the proxy didn't pass the original name on | Open it by its IP address. Then add the name and restart, and check the proxy sends the original `Host` header ([section 3.1](03-keep-lodestar-safe.md#open-lodestar-by-a-name)). |
| Behind a reverse proxy, the page loads but sign-in or saving fails with "Cross-origin requests aren't allowed". | The proxy doesn't send the name you typed in the `Host` header | In nginx, add `proxy_set_header Host $http_host;`. Other proxies: see [section 3.1](03-keep-lodestar-safe.md#open-lodestar-by-a-name). |
| With Docker Compose, the web page opens on the server but not from another computer | The web UI answers only on the server itself, the safe default | On a home server, save its address in `.env` next to `docker-compose.yml`, such as `LODESTAR_WEB_IP=192.168.1.20`, then run `docker compose up -d` ([section 2.4](02-install-lodestar-on-unraid-and-docker.md#24-install-with-docker-compose)). On a rented server, use a tunnel instead ([section 3.1](03-keep-lodestar-safe.md#on-a-rented-server)). |
| With Docker Compose, `docker compose up -d` fails with `cannot assign requested address` | The address in `.env` isn't one the server has: a typo, the router gave the server a new address, or a VPN address before the VPN is up | Run `hostname -I` and put the current home-network address in `.env`, then run `docker compose up -d`. Give the server a [DHCP reservation](glossary.md#dhcp-reservation) so it keeps that address. On a rented server, Docker can start before the [VPN](glossary.md#vpn): leave `LODESTAR_WEB_IP` unset and use an [SSH tunnel](glossary.md#ssh-tunnel) ([section 3.1](03-keep-lodestar-safe.md#on-a-rented-server)). |
| Lodestar exits with "started as root without the SETUID/SETGID capabilities" | The container was started with those permissions removed | In Compose, remove `cap_drop: ALL`, or add `cap_add: [SETUID, SETGID, CHOWN]` after it ([section 2.3](02-install-lodestar-on-unraid-and-docker.md#23-check-the-user-the-container-runs-as)). |
| Lodestar exits saying the data folder "doesn't look like Lodestar's" | **Data** holds other files and belongs to someone else | Point **Data** at an empty folder, such as `/mnt/cache/appdata/lodestar` ([section 2.3](02-install-lodestar-on-unraid-and-docker.md#23-check-the-user-the-container-runs-as)). |
| Lodestar exits saying the data folder, or a file in it such as `lodestar.db`, "belongs to another user". v0.6.1 says only "Permission denied" or "unable to open database file" | The folder or the file belongs to a user other than the one Lodestar runs as, and Lodestar couldn't change that itself | Set **PUID** and **PGID** instead of `--user`, or give the folder to Lodestar's user ([section 2.3](02-install-lodestar-on-unraid-and-docker.md#if-the-data-folder-belongs-to-another-user)). |
| **Apply** or `docker compose up` fails with "manifest unknown", or with `failed to resolve reference "…": …: not found` | The image name or tag is wrong. The name is `lodestar-v2`, not `lodestar`, and the tag has no `v`: `0.6.1`, not `v0.6.1` | Set the repository or Compose image to `ghcr.io/dvortsis/lodestar-v2:0.6.1` exactly, then pull it again. `0.6` and `latest` also work. Don't use `nightly`: it's a development build that can leave data a release can't read. |
| You lost the [setup token](glossary.md#setup-token) | The log scrolled, or you haven't created a password yet | Restart the container. Read the log again and use the newest token. |
| Few new torrents appear after a restart | There is no wait after a start. Sampling starts once Lodestar has found its first [DHT](glossary.md#dht) nodes, so a slow start means it is still finding nodes or the DHT port is blocked | Wait a few minutes. If still nothing comes, follow the next row. The index grows over days and weeks. |
| Nothing is discovered | The [DHT](glossary.md#dht) can't bootstrap, or outbound [UDP](glossary.md#udp) is blocked | Read the log for DHT errors. Check that DNS and outbound UDP work from the server. Without a forwarded port the crawler is slow but still works. |
| A tracker you added never shows swarm counts | A tracker named by host name is asked only at a public internet address. The exception is a name only your own network uses, such as `nas` or `tracker.lan`, which may also be at a home-network address | Use the tracker's public name. For a tracker on your own network, use a local name such as `tracker.lan`, or its address. With a [VPN interface](glossary.md#vpn-interface) set, Lodestar looks up no tracker names, so only a tracker given by its IP address is asked. |
| The database is slow, or the log keeps saying "the store is busy" or "database is locked" | The data folder is under `/mnt/user` or on a network share | Once is harmless: it passes by itself. If it keeps happening, move the data folder to a pool path such as `/mnt/cache/appdata/lodestar` ([section 2.2](02-install-lodestar-on-unraid-and-docker.md#22-settings-in-the-unraid-template)). |
| `lodestar backup --to` stops with `refused: other accounts can change` and a folder | Accounts other than Lodestar's can change the backup folder, or a folder above it. On Unraid, **Tools → New Permissions** does this to a share | Give that folder to Lodestar's user, and close it to other accounts. In a container, the message names it as the container sees it: `/backups` is the **Host Path** you mapped. On Unraid, run `chown 99:100` and `chmod 700` on that host folder, with your **PUID** and **PGID** if you changed them ([section 3.7](03-keep-lodestar-safe.md#write-backups-straight-to-another-disk-or-share)). Then run the backup again. |
| After you restore or copy files, Lodestar stops at once. The log ends with `attempt to write a readonly database`, `unable to open database file` or `Permission denied` | The copied files belong to another user, so Lodestar can't open them | Stop Lodestar and give the data folder's files to its user, then start it. On Unraid: `chown -R 99:100 /mnt/cache/appdata/lodestar`, with your **PUID** and **PGID** if you changed them. With Docker Compose and the named volume: `docker run --rm -v lodestar_lodestar-data:/data busybox:1.36 chown -R 65532:65532 /data` ([section 3.7](03-keep-lodestar-safe.md#37-back-up-and-restore)) |
| Unraid or Docker shows Lodestar using much more memory than you expect, such as 1.6 GB | The figure can include parts of your library and search index that the system keeps loaded, because that makes searches faster. In a test with 10 million torrents, all of it together was about 1.7 GB, and Lodestar's own memory about 0.4 GB | Nothing to fix. The system gives that part back by itself when other apps need the memory. Searches can then be slower for a while, because they read the disk again. |
| Your home network gets slow | The crawler fills the router's connection table. Newer than v0.6.1, `balanced` asks up to 250 questions a second instead of 200 | Set **Intensity** to `low` and raise it step by step. |
| The web UI won't load and nothing new is found after gluetun restarts or updates | Lodestar shares gluetun's network. When gluetun's container restarts, Lodestar stays attached to the old network, which no longer works, while Docker still shows it as running. To check, run `sudo readlink /proc/$(docker inspect -f '{{.State.Pid}}' gluetun)/ns/net /proc/$(docker inspect -f '{{.State.Pid}}' lodestar)/ns/net` in a terminal on the server: two different lines mean Lodestar is on the old network. On Unraid, leave out `sudo` and use your containers' names, such as `Lodestar-gluetun` and `Lodestar` | Restart Lodestar: on Unraid, select its icon on the Docker tab, then **Restart**. With Compose, run `docker compose restart lodestar`, or `docker compose up -d --force-recreate lodestar` if another tool updated gluetun. Lodestar's gluetun templates set `LODESTAR_EXIT_ON_NETWORK_LOSS=true` and a restart policy, and Lodestar then restarts itself within about half a minute. With Compose, that isn't enough after another tool updated gluetun: use the second command above. If yours doesn't restart itself: on Unraid, add the Variable `LODESTAR_EXIT_ON_NETWORK_LOSS` with value `true`, and add `--restart=unless-stopped` to **Extra Parameters**. With Compose, add the variable and `restart: true` under `depends_on: gluetun:` ([section 3.3](03-keep-lodestar-safe.md#run-lodestar-through-gluetun-with-docker-compose)). If Lodestar shows as stopped after gluetun was down for a while, start Lodestar again: Docker doesn't retry a start that fails because gluetun isn't running. Companions that use gluetun's network, such as qBittorrent, still need a restart by hand after gluetun restarts outside Compose. |
| The Windows service won't start and Windows shows "service-specific error 536870915" (older versions: "error 3") | The data folder `C:\ProgramData\Lodestar` isn't private any more, most often because **Continue** was selected on its permission prompt in File Explorer | Follow [section 6.2](#62-fix-windows-service-error-3). |
| Windows logs three failure events for one problem | Windows restarts the service twice after it stops with an error, 60 seconds apart, so one problem shows three times. When the cause is the data folder ([section 6.2](#62-fix-windows-service-error-3)), the Application log also has three notes from the source **Lodestar**, one for each start | Fix the cause once, as in [section 6.2](#62-fix-windows-service-error-3). The count starts again after a day. |
| Other computers can't open the portable ZIP's web page | The portable copy answers on this PC only until you set `bind` in `config.toml` | Follow [The portable data folder and web page](04-install-on-windows-and-linux.md#the-portable-data-folder-and-web-page). Allow private networks only. |
| The portable ZIP logs the warning `system.data_dir_not_private` | Lodestar couldn't make the `data` folder private. The warning's `reason` says why: `link`, `drive_root`, `not_lodestars` (other files in it), `other_owner`, `hand_made_entry` (its permissions name another account) or `tool_failed` (for example a USB stick formatted FAT32 or exFAT) | Stop Lodestar. Extract a fresh copy of the ZIP into a folder of your own that isn't synced, such as `C:\Users\<you>\Lodestar`, on an NTFS drive. Before its first start, copy the old `data` folder itself beside the new `lodestar.exe`. Then open the new **Start Lodestar.cmd**. |
| Other computers can't open the web page of a Lodestar installed with the MSI | The installer opens the page to other computers only if you ticked **Let other PCs on my private network open the Lodestar web page**. It's off by default | If another trusted computer needs the page, note your version in **Settings → About**, or in Windows under **Settings → Apps → Installed apps**. Uninstall Lodestar, which keeps your data. Then install that version or a newer one with the box ticked, never an older one: it may not open your library ([section 4.4](04-install-on-windows-and-linux.md#install-the-msi)). If the box was ticked, see the next row. |
| Other computers can't open the web page although you allowed it, or few torrents are found, on Windows | Windows treats your network as a **Public network**. Lodestar's firewall rules allow private networks only, on purpose | If this is your own home network and you trust every device on it, set it to private: **Settings → Network & internet**, select your connection, then under **Network profile type** select **Private network**. On a network you don't control, such as a café or hotel, leave it **Public**. Never add the Public profile to Lodestar's rules: that opens Lodestar to everyone on such networks. |
| On Windows, **Settings → Updates** says "Installed under a replaced signing key" ("a revoked signing key" in v0.6.1) | The project has replaced the key that signed the version you run. That alone doesn't mean anything is damaged | Install the newest version from the official release page, and check it first ([the steps](04-install-on-windows-and-linux.md#if-the-page-says-installed-under-a-replaced-signing-key)). |
| Lodestar logs the warning `logging.folder_shared` on Windows | You chose a folder of your own for the logs, and other accounts can open it | Logs can name torrents and addresses. The safe choice is Lodestar's own `logs` folder: in **Settings → Logging**, choose **Reset to default** for **Log folder**, then restart Lodestar. A folder of your own usually inherits other accounts' access from its drive, so Lodestar's own folder is the simple way to keep logs private. Delete the log files left in your old folder. |
| The Windows service stops at once and stays stopped | Windows restarts it twice after an error, then leaves it stopped until you start it or restart Windows | First open **Event Viewer**, then **Windows Logs → Application**, and look for an **Error** from the source **Lodestar** (event ID 3, 5 or 6). If there is one, follow [section 6.2](#62-fix-windows-service-error-3). Otherwise look for the reason in the log. In an [elevated PowerShell](glossary.md#elevated-powershell), run `Get-Content -LiteralPath 'C:\ProgramData\Lodestar\logs\lodestar.log' -Tail 50`. If Windows reported error 536870915 or "error 3", follow [section 6.2](#62-fix-windows-service-error-3). Otherwise fix what the log names, then run `Start-Service Lodestar`. |
| Lodestar won't start and the web page doesn't load. On Linux the journal says `serve: binding 0.0.0.0:8090: Address already in use`. The portable ZIP's console says `binding 127.0.0.1:8090` and "Only one usage of each socket address". The Windows service log says only `service: stopped on an error` | Another program already uses port `8090`, so Lodestar can't start | On Windows, run `netstat -ano \| findstr :8090` in an elevated PowerShell. Take the number at the end of the line and run `Get-Process -Id <number>` to see which program it is. Stop or reconfigure that program. On Linux, run `sudo ss -ltnp \| grep 8090`. To move Lodestar instead on Linux, run `sudo systemctl edit lodestar`, add `[Service]` and `Environment=LODESTAR_HTTP_BIND=0.0.0.0:8091`, then run `sudo systemctl restart lodestar` and open `http://localhost:8091/` from then on. If you use [workers](09-add-workers.md), take another number, such as `8092`: they connect on `8091`. |
| The Windows service runs, but the web page doesn't load. Event Viewer has a **Warning** from **Lodestar**, event ID 4 | An update is being undone, and Lodestar waits until that has finished | Wait a few minutes: the service carries on by itself. If it keeps waiting, the reason is in `C:\Windows\Temp\lodestar-service.log` ([section 4.8](04-install-on-windows-and-linux.md#roll-back)). |
| Lodestar won't start and says "the disk that holds the data folder is full". The Windows service log says `data_folder_disk_full` | No space is left for the database | Free some space on that disk, then start Lodestar again. Don't delete anything in the data folder yourself. |
| After an update, Lodestar won't start and says "this version migrates the store, and keeps a copy of it first" | The new version needs room for a copy of your database, so that you can go back. Nothing was changed | Free as much space as the message names on that disk, then start Lodestar again. |
| Lodestar won't start and says "database schema v… is newer than this build supports" | You started an older version than the one that last used this data folder | Start the newer version again. To go back on purpose, see [section 3.7](03-keep-lodestar-safe.md#37-back-up-and-restore). |
| After you go back to v0.6.0 or v0.6.1, Lodestar won't start, and the message starts with `cluster.enabled:` | `config.toml` turns workers on, and a rollback doesn't change that file | Take the `enabled = true` line out of the `[cluster]` section of `config.toml`, then start Lodestar again. Put it back after you update. |
| The status pill or Insights says **VPN down** and nothing new is found | The [VPN interface](glossary.md#vpn-interface) you set is gone or down, so Lodestar stopped crawling to keep its traffic on the VPN | Connect the VPN again. Crawling goes on by itself ([section 3.3](03-keep-lodestar-safe.md#33-use-a-vpn-optional)). |
| The status pill says **Waiting for you**, or a page says **Crawling hasn't started** (newer than v0.6.1) | Nobody has answered **Do you use a VPN?** yet, so Lodestar hasn't contacted the BitTorrent network | Select the status pill and answer. [Section 2.5](02-install-lodestar-on-unraid-and-docker.md#25-create-the-admin-password) says what each answer does. |
| The wizard, Settings or Insights warns about the data folder, or about ports on Windows | The data folder is on a [FUSE](glossary.md#fuse) or network filesystem, or Windows has too few outgoing ports left | See [section 4.6](04-install-on-windows-and-linux.md#46-fix-a-data-folder-warning) and [section 4.7](04-install-on-windows-and-linux.md#47-fix-the-windows-port-warning). |

## 6.2 Fix Windows service error 3
<!-- index: error 3; error 536870915; 0x20000003; event 7024; event ID 5; event ID 6; data folder is a file; can't be read; can't be written; can't be created; full path; Windows service; icacls; Repair; folder_shared; service-specific error 3 -->

If Event Viewer shows event ID 5 or 6 from **Lodestar**, go to "Other refusals" at the end of this section.

At every start the Lodestar service checks that `C:\ProgramData\Lodestar` is private: only SYSTEM, Administrators and `NT SERVICE\Lodestar` have permissions, nothing is inherited, and nothing inside is a link. If the check fails, the service refuses to start. Windows shows "service-specific error 536870915" (`0x20000003`). Event Viewer has event 7024 in the **System** log, which may show only the raw code, such as `%%536870915`. Older versions show "error 3" instead.

Lodestar also writes a short note to the Application log. Open **Event Viewer**, then **Windows Logs → Application**, and look for an **Error** from the source **Lodestar**, event ID 3.

It names the data folder and says to run the installer's **Repair** as an administrator. It holds only the folder's path and that fix, so anyone who can open Event Viewer can read it. The exact reason is still in the file below.

Windows doesn't know why. Lodestar writes the reason to `C:\Windows\Temp\lodestar-service.log`, which only administrators can read. It names the folder and the extra account. When the one problem is a single extra user account, it also gives the exact command that removes it.

> [!WARNING]
> Don't delete the folder: it holds your library, your password and your keys. The steps below remove only the extra account.

**Recommended:** if the extra account is your own administrator account, run the installer's **Repair** (step 2). If your account was added to the data folder itself, it removes your account's entries and makes the folder private again. It refuses anything else, so it can't hide another problem.

To fix it:

1. Read the reason. Open an [elevated PowerShell](glossary.md#elevated-powershell) ([section 4.4](04-install-on-windows-and-linux.md#44-install-on-windows)) and run in that PowerShell:

    ```powershell
    Get-Content "C:\Windows\Temp\lodestar-service.log" -Tail 20
    ```

   **Result:** The last line says the folder isn't private and why, for example that it grants access to `DESKTOP-1\alex (S-1-5-21-…)`.
2. If the account it names is your own, run **Repair**. Open **Control Panel → Programs and Features**, right-click **Lodestar**, then select **Repair**. Allow it when Windows asks for administrator permission.

   Repair can use your account only if it is listed directly in `net localgroup Administrators`. A work or school (Microsoft Entra ID) account can't use it: `whoami /user` shows its number starting with `S-1-12-1-`. Run Repair anyway: it checks the whole folder first and tells you what to do.

   **Result:** Repair finishes without an error and starts the service. Continue with step 4.

   If the service then stops again and step 1's reason names your own account on something inside the folder, such as `logs in it`, do step 3. Repair doesn't look for your account there.

   If Repair stops with an error, read why in its log. In the same elevated PowerShell, run these lines. They find only logs that Lodestar's installer made:

    ```powershell
    $owners = "S-1-5-18", "S-1-5-32-544"
    $owner = { param($p) (Get-Acl -LiteralPath $p).GetOwner([Security.Principal.SecurityIdentifier]).Value }
    $log = Get-ChildItem "C:\Windows\Temp\lodestar-secure-*\secure-datadir.log" |
      Where-Object { -not (($_.Attributes -bor $_.Directory.Attributes) -band [IO.FileAttributes]::ReparsePoint) } |
      Where-Object { (& $owner $_.DirectoryName) -in $owners -and (& $owner $_.FullName) -in $owners } |
      Sort-Object LastWriteTime | Select-Object -Last 1
    if ($log) { Get-Content $log.FullName -Tail 3 } else { "No installer log found" }
    ```

   If the last line says `STOPPED: Repair can't fix this for your account`, continue with step 3. If it says anything else, Repair found another problem: don't run step 3, and read the last paragraph of this section.
3. Remove your own account's entries. Don't copy a command from a log: these lines work out your account's number themselves, so they never remove anyone else's. Run them in the same elevated PowerShell:

    ```powershell
    $me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    icacls "$env:ProgramData\Lodestar" /remove:g "*$me" /T /C /L
    ```

   Compare `$me` with the account number in step 1's reason. If they differ, for example because you opened PowerShell as another administrator, ask for help ([section 6.3](#63-get-help)).

   **Result:** `icacls` reports the files it processed. It removes your account's entries and changes nothing else.
4. In the same PowerShell, start the service, wait about 10 seconds, then check that it is still running:

    ```powershell
    Start-Service Lodestar
    Get-Service Lodestar
    ```

   **Result:** `Status` shows `Running`, and the web page loads. If it shows `Stopped`, the check refused again: repeat step 1 and read the new reason.

If the account isn't yours, or Repair stopped with another message, someone else may have put files in the folder. Then, as an administrator, move everything in it to a safe place and check it. Delete the folder and run Repair, which creates it again. If you aren't sure, ask for help first ([section 6.3](#63-get-help)).

**Other refusals: event IDs 5 and 6.** These stop the service with the same error 3. The temp log, `C:\Windows\Temp\lodestar-service.log`, gives the exact reason. To read it, run this in an elevated PowerShell, as in step 1 above:

```powershell
Get-Content "C:\Windows\Temp\lodestar-service.log" -Tail 20
```

Event ID **5** means a path setting isn't a full path. It's one of `LODESTAR_DATA_DIR`, `LODESTAR_DHT_WITNESS_DIR`, `--config` or `%ProgramData%`. In the config file, it's `data_dir`, `restart_witness_dir` or a `blocklist` file. A full path starts with a drive letter, a colon and a backslash, such as `D:\Lodestar`. The temp log names the setting. Set it to a full path or remove it, then run `Start-Service Lodestar`.

In `config.toml`, write the path as `'D:\Lodestar'` (single quotes) or `"D:/Lodestar"`. `"D:\Lodestar"` in double quotes is an error.

Event ID **6** means the service can't use its data folder. The note names the folder and the setting that chose it: `LODESTAR_DATA_DIR`, `data_dir` in the config file, or the default, `C:\ProgramData\Lodestar`. It also says what it found, in one of these phrases:

| The note says the folder | What to do |
|---|---|
| is a file, not a folder | Move or rename that file. For the default folder, the service then creates the folder at its next start. |
| can't be read by the service account | For the default folder, run the installer's **Repair**. For your own folder, see below. |
| can't be written to by the service account | For the default folder, run **Repair**. If Repair stops and `icacls "C:\ProgramData\Lodestar"` shows a `(DENY)` entry, remove it with `icacls "C:\ProgramData\Lodestar" /remove:d "<account>"`, using the account it shows, then run **Repair** again. For your own folder, see below. Windows Security's **Controlled folder access** can also block writes: allow `lodestar.exe` there, or use a folder it doesn't protect. |
| can't take new files | The drive may be full or write-protected. The temp log names Windows' error. Free some space or make the drive writable, or set the setting to a folder on another drive. |
| can't be created | A file is in the way, or the drive doesn't exist. The temp log names the file in the way; move it away. For the default folder, don't create the folder yourself: make sure `C:\ProgramData` is a folder, then run **Repair**. For your own folder, create it, then see below. |

**Recommended:** use the default folder. The service keeps it private. To go back to it, remove `LODESTAR_DATA_DIR` or `data_dir`, then run `Start-Service Lodestar`. Your library stays in the old folder, and the default folder starts empty. To bring the library with you, back it up first and restore it into the default folder ([section 3.7](03-keep-lodestar-safe.md#37-back-up-and-restore)).

If you keep your own folder, such as `D:\Lodestar`, make it private to the **service account**, `NT SERVICE\Lodestar`, the account Windows runs Lodestar's service as. A new folder shares the permissions of the drive it's on, which usually let every user read it.

> [!WARNING]
> The command below stops the folder, and everything in it, from inheriting other accounts' access from the drive. Use it only on a folder that holds nothing but Lodestar's data. Never give **Everyone** or **Users** access to the folder instead: it holds your library, your password and your keys. Give access to `NT SERVICE\Lodestar` only, as below.

Run this in an elevated PowerShell:

```powershell
icacls "D:\Lodestar" /inheritance:r /grant:r "*S-1-5-18:(OI)(CI)F" "*S-1-5-32-544:(OI)(CI)F" "NT SERVICE\Lodestar:(OI)(CI)F"
```

**Result:** `icacls "D:\Lodestar"` lists only `NT AUTHORITY\SYSTEM`, `BUILTIN\Administrators` and `NT SERVICE\Lodestar`. If it lists another account, remove that entry: `icacls "D:\Lodestar" /remove:g "<account>"` for an allow entry, or `/remove:d "<account>"` for a `(DENY)` entry. For a `(DENY)` entry for **Everyone**, use `/remove:d "*S-1-1-0"`, which works in any language of Windows. Then run `Start-Service Lodestar`. To undo the change, run `icacls "D:\Lodestar" /inheritance:e`.

If File Explorer later says you don't have permission to open the folder, select **Cancel**, not **Continue**: **Continue** adds your own account to the folder.

## 6.3 Get help

Open an issue at <https://github.com/dvortsis/lodestar-v2/issues>. Include your Lodestar version, install method, what you expected and what happened. **Copy diagnostics** in **Settings → About** gives the versions and the names of the settings you changed, without their values, paths or torrent details. Add the last lines of the log with the setup token, IP addresses and torrent names removed.

<!-- nav:start -->
---

[← Chapter 5: Use Lodestar](05-use-lodestar.md) · [Contents](README.md#contents) · [Chapter 7: Connect other apps →](07-connect-other-apps.md)
<!-- nav:end -->
