# Chapter 4: Install on Windows and Linux

Install v0.6.1 from the published Windows or Linux downloads. Check the download first, then choose a service or a portable run. The last two sections explain two warnings Lodestar can show about your PC.

> [!NOTE]
> **What you will learn**
> - Explain why Windows shows "Windows protected your PC" for Lodestar.
> - Check a download against its [checksum](glossary.md#checksum) with PowerShell.
> - Decide when to run the file and when to stop.
> - Install the Windows service, portable ZIP or Linux service, and say what each leaves on your PC.
> - Move a data folder off a slow or unsafe filesystem, and fix the Windows port warning with the `netsh` command Insights gives you.
> - Choose an update setting, install an update and read an [update rollback](glossary.md#update-rollback) on Windows.

## 4.1 Understand the SmartScreen warning
<!-- index: SmartScreen; unsigned; code signing -->

Windows builds of Lodestar ship **unsigned** for now, because the project has no code-signing certificate. [SmartScreen](glossary.md#smartscreen) shows "Windows protected your PC" for apps it doesn't recognise, and for apps without a publisher signature. The warning doesn't mean the file is harmful. It means Windows can't tell who made it.

That is why you verify the file yourself before you run it.

## 4.2 Check the download before you run it
<!-- index: checksum; Get-FileHash; SHA-256 -->

A [checksum](glossary.md#checksum) is a short fingerprint of a file. If the file changes by one byte, the fingerprint changes. Download Lodestar only from the project's official release page: [v0.6.1 downloads](https://github.com/dvortsis/lodestar-v2/releases/tag/v0.6.1).

> [!WARNING]
> Don't run an installer from a mirror, forum post or re-upload. Get it from the official release page instead.

Each release has one file called `SHA256SUMS` beside the installer and archives. Its lines look like `<hash>  <file name>`. Use releases only. Nightly builds are workflow artifacts with a `.sha256` file each and no signature.

To check the download on Windows:

1. On the release page, download the installer and `SHA256SUMS`. Put both in your **Downloads** folder.
2. Open **PowerShell** from the Start menu.
3. In PowerShell, paste this command. Replace `<file>` with the installer's file name:

    ```powershell
    (Get-FileHash "$HOME\Downloads\<file>" -Algorithm SHA256).Hash.ToLower()
    ```

   **Result:** PowerShell prints 64 letters and digits.
4. Open `SHA256SUMS` in Notepad and find the line for your installer.
5. Compare the two values character by character.
   **Result:** They are identical.

To check a download on Linux:

1. Open a terminal in the folder that holds the file and `SHA256SUMS`.
2. In that terminal, run:

    ```bash
    sha256sum --check --ignore-missing SHA256SUMS
    ```

   **Result:** The line for your file ends in `OK`.

The checksum checks file integrity. The signature checks that the checksum list was signed with the project's release key. v0.6.1 includes `SHA256SUMS.minisig`. The public key has ID `02910813433E81E0`. With [minisign](https://jedisct1.github.io/minisign/) installed, check the signature before relying on the checksums:

1. Open a terminal in a folder that holds `SHA256SUMS` and `SHA256SUMS.minisig`.
2. Download the public key. In Windows PowerShell, use `curl.exe` in place of `curl`:

    ```bash
    curl --fail --silent --show-error --location --remote-name https://raw.githubusercontent.com/dvortsis/lodestar-v2/v0.6.1/packaging/keys/lodestar-release.pub
    ```

3. In the same terminal, run:

    ```bash
    minisign -V -p lodestar-release.pub -m SHA256SUMS
    ```

   Add `-x <path>/SHA256SUMS.minisig` if the signature is in another folder.
   **Result:** minisign prints `Signature and comment signature verified`.

## 4.3 Run it or stop
<!-- index: Run anyway; More info -->

If the hashes match, run the file. When SmartScreen appears, select **More info**, check the file name, then select **Run anyway**.

If the hashes differ, stop. Delete the file and download it again from the official release page. If it still differs, don't run it, and report it at <https://github.com/dvortsis/lodestar-v2/issues>.

> [!TIP]
> Select **Run anyway** only after the hashes match. Never turn off SmartScreen or Defender to get past the warning.

## 4.4 Install on Windows
<!-- index: Windows; MSI; portable ZIP; Windows service; Defender; uninstall; REMOVE_DATA -->

Choose a download from the [v0.6.1 release](https://github.com/dvortsis/lodestar-v2/releases/tag/v0.6.1). Both Windows packages require `x86_64`.

| Option | When to use it |
|---|---|
| **MSI installer (recommended)** | Run Lodestar as a service that starts with Windows, with firewall rules and a Start-menu shortcut. Download `lodestar-0.6.1-x86_64.msi`. |
| Portable ZIP | Try Lodestar without installing anything. Download `lodestar-0.6.1-x86_64-windows-portable.zip`. |

### Install the MSI

The installer shows a welcome page, the licence, one **Options** page, then **Ready**. From 1.0, a first install also asks **How will this PC use Lodestar?** before **Options**. It has no folder page: the program always goes in `C:\Program Files\Lodestar`. There, the scripts Windows runs as SYSTEM stay out of reach of other users.

1. Verify the MSI as described in [section 4.2](#42-check-the-download-before-you-run-it), then open it.
2. Accept the licence. If setup asks how this PC will use Lodestar, keep **This PC runs Lodestar (recommended)**. The other choice makes this PC a [worker](09-add-workers.md) for a Lodestar on another computer.
3. On **Options**, leave both boxes unchecked unless you have a reason:

    - **Exclude Lodestar's data folder from Windows Defender scans.** Defender then skips `C:\ProgramData\Lodestar`. Lodestar writes its database and index all day, so scanning every write can slow it several times over. **Recommended:** leave it off. Lodestar works without it, only slower. If you turn it on, only that folder is excluded, never a drive.
    - **Let other PCs on my private network open the Lodestar web page.** This opens `8090/tcp` in the firewall, for private networks only. The page on this PC works either way. **Recommended:** leave it off unless another trusted computer on your home network needs the page.

4. Finish the installer and accept the Windows administrator prompt for this verified installer.
   **Result:** The **Lodestar** service starts. Its files are in `C:\Program Files\Lodestar`, and its data is in `C:\ProgramData\Lodestar`.
5. From Start, open **PowerShell** with **Run as administrator**. The log gets a new [setup token](glossary.md#setup-token) line each time Lodestar starts, and only the newest token works. In that PowerShell, run this to print the newest:

    ```powershell
    Get-Content -LiteralPath 'C:\ProgramData\Lodestar\logs\lodestar.log' | Select-String 'setup token' | Select-Object -Last 1
    ```

6. Open `http://localhost:8090/` and complete [first-run setup](02-install-lodestar-on-unraid-and-docker.md#25-create-the-admin-password).
   **Result:** You sign in with your new password. Keep the token and log private.

![Windows installer options showing both optional checkboxes left unchecked](images/windows-options-illustration.svg)
*Figure 4.1: Recommended Windows installer options. Illustration, not a live screenshot.*

You can also set the options from the command line, for an unattended install. The two properties are `DEFENDER_EXCLUSION=1` and `WEB_FIREWALL=1`, for example `msiexec /i lodestar-0.6.1-x86_64.msi DEFENDER_EXCLUSION=1`. You can add or remove the Defender exclusion later in **Windows Security → Virus & threat protection → Manage settings → Exclusions**.

### What the installer sets up

| Part | What it is |
|---|---|
| Service | **Lodestar**, running as its own unprivileged account, `NT SERVICE\Lodestar`. It starts a little after Windows boots (**Automatic (Delayed Start)**) and runs `lodestar.exe serve`. |
| After a crash | Windows restarts it up to twice, 60 seconds apart. After that it stays stopped, and the count starts again after a day, so check a service that stays stopped ([section 6.1](06-troubleshooting.md#61-common-problems)). |
| Program | `C:\Program Files\Lodestar` |
| Data | `C:\ProgramData\Lodestar`. Only SYSTEM, Administrators and the service can read it. Logs are in its `logs` folder. |
| [Restart record](glossary.md#restart-record) | `C:\ProgramData\Lodestar-witness`, a folder outside the data folder for [safe restart](glossary.md#safe-restart) ([how it works](03-keep-lodestar-safe.md#38-keep-the-safe-restart-check-on)). Keep it out of data-folder backups. If Lodestar can't make it private, or you set the data folder to `C:\ProgramData` itself or to this folder, Lodestar logs a warning at each start, keeps no record for that run and samples at once. |
| Firewall | `6881/udp` ([UDP](glossary.md#udp), for the [DHT](glossary.md#dht)) for the Lodestar program on private networks only. `8090/tcp` only if you ticked the web-page option. |
| Start menu | A **Lodestar** folder with a **Lodestar** shortcut that opens `http://localhost:8090/` in your browser. |

![The Lodestar service in Windows Services: Automatic (Delayed Start), running as NT SERVICE\Lodestar](images/windows-service-illustration.svg)
*Figure 4.2: The Lodestar service as Windows Services shows it. Illustration, not a live screenshot.*

> [!WARNING]
> Do not open `C:\ProgramData\Lodestar` in File Explorer, and never select **Continue** on its permission prompt. Doing so adds your account to the folder's permissions, and the service then refuses to start until you fix it. Use [elevated PowerShell](glossary.md#elevated-powershell) instead. If this already happened, follow [the error 3 fix](06-troubleshooting.md#62-fix-windows-service-error-3).

This command, run in PowerShell, shows the service's state at any time:

```powershell
Get-Service Lodestar
```

**Result:** `Status` shows `Running`.

### Uninstall the MSI

Open **Settings → Apps → Installed apps** (**Apps & features** on Windows 10), find **Lodestar**, and select **Uninstall**.

**Result:** The service, program, firewall rules, Start-menu shortcut and any Defender exclusion on the data folder are removed. **Your data stays** in `C:\ProgramData\Lodestar`: your library, password and keys. Reinstalling picks it up again. Small installer log folders named `C:\Windows\Temp\lodestar-secure-*` also stay. Only administrators can read them, and you can delete them. The service's own notes, `C:\Windows\Temp\lodestar-service.log`, stay as well.

The restart record folder `C:\ProgramData\Lodestar-witness` stays too, even with `REMOVE_DATA=1`. Delete it by hand if you want it gone.

To delete the data as well, uninstall with `REMOVE_DATA=1`. It deletes only `C:\ProgramData\Lodestar`: if you chose another data folder, delete that one yourself. Use the same MSI file you installed: Windows ties an uninstall to that exact build, so after an update use the newer file. In an elevated PowerShell, go to the folder that holds it and run:

```powershell
cd "$HOME\Downloads"
msiexec /x lodestar-0.6.1-x86_64.msi REMOVE_DATA=1
```

If you already uninstalled and want the data gone now, install the same MSI again, then run this command.

> [!WARNING]
> `REMOVE_DATA=1` deletes your library, password and keys, and you can't undo it. Take a [backup](03-keep-lodestar-safe.md#37-back-up-and-restore) first if you might want any of it. If the folder holds a link or junction, the installer leaves the folder and the uninstall still finishes. Your data is then still there. The reason is logged under `C:\Windows\Temp\lodestar-secure-*`, which only administrators can read.

### Use the portable ZIP

The portable ZIP installs nothing: no service, no firewall rules, no changes to Windows. Delete the folder to remove it.

1. Verify the ZIP, then extract it into a private folder inside your own user folder, such as **Documents**. Use a local SSD. Don't use the top of a drive, a shared drive, or a synced folder such as OneDrive.
2. Open **Start Lodestar.cmd**. A console window opens and then your browser opens `http://127.0.0.1:8090/`. If Windows asks about the firewall, tick **Private networks** only and clear **Public networks**.
3. Copy the setup token from the console and complete setup in the browser.
   **Result:** Lodestar keeps its database and settings in the `data` folder beside `lodestar.exe`.
4. To stop, press **Ctrl+C** in the console and wait for shutdown to finish. Windows may ask "Terminate batch job (Y/N)?"; answer **N**. The window then prints "Lodestar stopped." and waits for a key; press any key to close it.
   **Result:** Lodestar saves its database and index before exiting.
   Closing the window also stops Lodestar. Windows gives it only a few seconds, so it saves its crawl state first. If time runs out, the next start repairs what wasn't saved, which makes that start slower. **Ctrl+C** is still the safer way, because it waits for every save.

How it differs from the service:

| | MSI service | Portable ZIP |
|---|---|---|
| Starts with Windows | Yes | No: run **Start Lodestar.cmd** each time |
| Runs as | Its own account, `NT SERVICE\Lodestar` | You |
| Data | `C:\ProgramData\Lodestar`, readable by Administrators only | `data` folder beside `lodestar.exe`. Readable by you, SYSTEM and Administrators only, as Lodestar sets at each start |
| Web page | This PC, and other PCs on private networks if you ticked that option | This PC only, unless you change `bind` in `config.toml` (below) |
| Firewall rules | Added for you | Windows asks the first time: allow private networks only |
| Remove | Uninstall, as above | Delete the folder |

**Recommended:** use the MSI for a PC that stays on. Use the ZIP to try Lodestar.

#### The portable data folder and web page

At each start, the portable copy sets the `data` folder so that only you, SYSTEM and Administrators can open it. Everything inside inherits that. If the folder belongs to another account, holds other files or is the top of a drive, Lodestar logs the warning `system.data_dir_not_private` and leaves it. Keep the folder inside your own user folder, as step 1 says.

The web page answers on this PC only. To open it from another trusted computer on your home network:

1. Stop Lodestar with **Ctrl+C**.
2. Open **Notepad** and open `config.toml` in the `data` folder. If there is none, make it there: set **Save as type** to **All files**, or Notepad saves it as `config.toml.txt`. Add these lines and save. If the file has an `[http]` heading already, add only the second line under it:

    ```toml
    [http]
    bind = "0.0.0.0:8090"
    ```

   This means every network this PC is on. Windows Firewall then decides which networks can reach the page.
3. Before you start Lodestar, open **Windows Security**, then **Firewall & network protection**, then **Allow an app through firewall**. If **lodestar** is in the list with **Public** ticked, select **Change settings** and clear it. If it isn't in the list, Windows asks in the next step.
4. Open **Start Lodestar.cmd** again. If Windows asks about the firewall, tick **Private networks** only and clear **Public networks**.
   **Result:** Computers on your home network open `http://<this-pc-address>:8090/`, and this PC still opens `http://127.0.0.1:8090/`. Networks Windows treats as public, such as a café's, can't reach the page.

**Settings → Network & VPN** shows the address, but you can't change it there. To go back to this PC only, take the `bind` line out and start Lodestar again.

**Recommended:** leave the web page on this PC unless another trusted computer needs it. Never forward port `8090` on your router.

## 4.5 Install on Linux
<!-- index: Linux; systemd; service; tarball; journalctl -->

Download `lodestar-0.6.1-x86_64-linux-musl.tar.gz` for Intel or AMD Linux, or `lodestar-0.6.1-aarch64-linux-musl.tar.gz` for ARM64 Linux. Each holds one program, `lodestar`, with the web page built in, plus `lodestar.service`, `README.txt` and `LICENSE`. It needs no other packages.

**Recommended:** use the included systemd service for an installation that starts at boot. The unit is hardened: it runs as an unprivileged dynamic user (`DynamicUser=yes`), with no extra privileges and a read-only system.

To install the Linux service:

1. Download the archive, `SHA256SUMS` and `SHA256SUMS.minisig` into a private folder. Verify them using [section 4.2](#42-check-the-download-before-you-run-it).
2. Open a terminal in that folder and extract the archive:

    ```bash
    tar -xzf lodestar-0.6.1-<arch>-linux-musl.tar.gz
    cd lodestar-0.6.1-<arch>-linux-musl
    ```

   Replace `<arch>` in both commands with `x86_64` or `aarch64`, matching your download.
3. **On a rented server,** follow [section 3.1](03-keep-lodestar-safe.md#on-a-rented-server) for this step: started as below, the web page answers on the internet.

   In the same terminal, install the program and service:

    ```bash
    sudo install -m 0755 lodestar /usr/local/bin/lodestar
    sudo install -m 0644 lodestar.service /etc/systemd/system/lodestar.service
    sudo systemctl daemon-reload
    sudo systemctl enable --now lodestar
    ```

   **Result:** The service starts at once and at every boot. It keeps its data in `/var/lib/lodestar`, which systemd creates for it, and no other user can read it.
4. Read the token in the same terminal:

    ```bash
    sudo journalctl -u lodestar --no-pager | grep 'setup token'
    ```

5. Open `http://localhost:8090/` on that machine, or `http://<server-ip>:8090/` on your trusted home network, and complete setup.
   **Result:** You sign in and can search the local index.

Replace `<server-ip>` with your server's address. If a firewall on the server blocks the web page, allow `8090/tcp` only from your trusted home network. Never forward it on your router. `6881/udp` is the DHT port; forwarding it is optional and opens that port to the internet.

Day to day:

| To | Run |
|---|---|
| See whether it runs | `systemctl status lodestar` |
| Read the log | `sudo journalctl -u lodestar` |
| Follow the log as it grows | `sudo journalctl -u lodestar -f` |
| Restart or stop it | `sudo systemctl restart lodestar` or `sudo systemctl stop lodestar` |

The service has a second private folder, `/var/lib/lodestar-witness`, for the restart record. [Safe restart](glossary.md#safe-restart) is on by default, so Lodestar fills it. The Windows service has the same kind of folder, `C:\ProgramData\Lodestar-witness`. Don't back either up together with the data folder ([section 3.8](03-keep-lodestar-safe.md#38-keep-the-safe-restart-check-on)). If Lodestar can't create the folder, or it's inside the data folder, that run keeps no record and samples at once.

To try Linux without a service, open a terminal in the extracted folder and run `LODESTAR_HTTP_BIND=127.0.0.1:8090 ./lodestar serve` as your normal user. The web page then answers on this computer only. Lodestar stores its data in `./data`. Stop with **Ctrl+C** and wait for shutdown.

To open the page to your home network, run `./lodestar serve` instead. Never do that on a rented server: the page would be open to the internet.

In a terminal on the Linux server, remove the service with these commands:

```bash
sudo systemctl disable --now lodestar
sudo rm /etc/systemd/system/lodestar.service /usr/local/bin/lodestar
sudo systemctl daemon-reload
```

The service is gone. Your data stays in systemd's state folder, `/var/lib/lodestar`, so a reinstall picks it up. To delete it too, run `sudo rm -r /var/lib/private/lodestar` and `sudo rm /var/lib/lodestar` after a [backup](03-keep-lodestar-safe.md#37-back-up-and-restore). This can't be undone. It also leaves `/var/lib/private/lodestar-witness` and a link `/var/lib/lodestar-witness`: remove those the same way.

| Mistake | What to do instead |
|---|---|
| Install an archive for the wrong processor | Match `x86_64` or `aarch64` to your Linux machine. |
| Run a portable copy from a shared or synced folder | Use a private folder on local SSD storage. |
| Close a running console without stopping Lodestar | Press **Ctrl+C** and wait for shutdown. |

## 4.6 Fix a data folder warning
<!-- index: filesystem warning; FUSE; user share; network filesystem; data folder -->

Lodestar's database and search index do many small reads and writes, and the database relies on file locking. Some filesystems are slow at this or can't lock files reliably. At start, Lodestar checks which filesystem holds its data folder. It warns you in three places:

- the **Storage & retention** step of the setup wizard;
- **Settings**, on the Overview and About screens;
- the Insights page, under **Needs attention**.

The same advice is in the start-up log and in `lodestar stats`. A warning never stops you. It tells you what to move and where.

| What the warning says | Why it matters | What to do |
|---|---|---|
| **Unraid's user share** (`/mnt/user`) | The share goes through Unraid's [FUSE](glossary.md#fuse) layer, which is slow for the index and risky for the database. | Move the data folder to a pool path. In the [container's](glossary.md#container) template, set the data folder's host path to one such as `/mnt/cache/appdata/lodestar` ([section 2.2](02-install-lodestar-on-unraid-and-docker.md#22-settings-in-the-unraid-template)). Keep only backups on the array. |
| **A FUSE filesystem** | FUSE filesystems such as mergerfs or ntfs-3g are slow for the index and may not give the database the locking it needs. | Keep the data folder on a local disk, ideally an SSD. |
| **A [network or shared-folder filesystem](glossary.md#network-or-shared-folder-filesystem)** | NFS, SMB, a Windows network drive, and the shared folders WSL2 and Docker Desktop mount from a Windows drive can't lock files reliably enough, and the database can be damaged. | Keep the data folder on a local disk, ideally an SSD. Send only backups to the share. |

To move a data folder you already use:

1. Stop Lodestar and wait until it has stopped:
   - Unraid or Docker: stop the container.
   - Windows service: run `Stop-Service Lodestar` in an elevated PowerShell.
   - Portable ZIP: press **Ctrl+C** in its console.
   - Linux service: run `sudo systemctl stop lodestar`.
2. Copy the whole data folder, or for the portable ZIP the whole extracted folder, to a new folder on a local disk. Compare the size of the copy with the original.
   On Unraid, Docker and Linux, use `cp -a` so the owner stays the same ([section 2.3](02-install-lodestar-on-unraid-and-docker.md#23-check-the-user-the-container-runs-as)).
3. Point Lodestar at the new place. On Unraid, change the template's **Data** host path. On Docker, change the volume or bind mount. For the portable ZIP, start it from the new folder.
4. Start Lodestar and check that the warning is gone and your library is there. Keep the old folder until you're sure.
   **Result:** The warning no longer appears and your library is unchanged.

The Linux service keeps its data under `/var/lib`, so it warns only if you mounted a share or FUSE filesystem there. Mount a local disk there instead. The Windows service keeps its data in `C:\ProgramData\Lodestar` on the system drive.

> [!TIP]
> The warning's detail line can name the filesystem type, such as `fuse.shfs` or `nfs4`. You don't need it to fix the problem. Include it if you ask for help.

## 4.7 Fix the Windows port warning
<!-- index: ephemeral ports; netsh; dynamic port range; port warning -->

Every connection Lodestar opens to a peer uses a temporary local port, taken from the [dynamic port range](glossary.md#dynamic-port-range) Windows sets aside. Hyper-V, WSL and Docker Desktop can reserve blocks inside that range.

When too few ports are left, fetches fail and other programs on the PC can lose their network access. The Insights page lists this under **Needs attention**. Lodestar also logs it at start.


In an elevated PowerShell, find the line (the portable ZIP prints it in its console):

```powershell
Get-Content -LiteralPath 'C:\ProgramData\Lodestar\logs\lodestar.log' | Select-String 'windows.ports_low'
```

It shows `family`, `fix_start` and `fix_count`. Put them into `netsh int <family> set dynamicport tcp start=<fix_start> num=<fix_count>`. If `fix_count` is 0, no range is large enough: lower the intensity instead, as at the end of this section.

Lodestar checks again about once an hour.

The sentence tells you how many ports are left and how many Lodestar and the rest of this PC need. It then gives one of two fixes.

**A command to run.** The exception shows a command with the numbers filled in for your PC. `ipv4` becomes `ipv6` when that range has the problem. You run it in an administrator Command Prompt or PowerShell. Its form is:

```powershell
netsh int ipv4 set dynamicport tcp start=<start> num=<count>
```

It moves where Windows' temporary range starts and how big it is, so enough ports are left for everything. Copy the command from the exception, not from this page: the numbers depend on your PC.

1. Note your current range, so you can restore it: run `netsh int ipv4 show dynamicport tcp` and write down `Start Port` and `Number of Ports`. Use `ipv6` in place of `ipv4` for the other range.
2. Open **Start**, type **Command Prompt**, right-click it and select **Run as administrator**. PowerShell as administrator works too.
3. Paste the command from the exception and press Enter.
   **Result:** `netsh` prints `Ok.`
4. Check the range in the same Command Prompt:

    ```powershell
    netsh int ipv4 show dynamicport tcp
    ```

   **Result:** `Start Port` and `Number of Ports` match the command you ran. If the command you ran says `ipv6`, check with `ipv6` too.

The exception clears within an hour. If it stays, run `netsh int ipv4 show excludedportrange protocol=tcp` to see which blocks other programs reserve.

> [!WARNING]
> The command changes Windows' network settings for the whole PC. Run it only from an exception on your own PC, as an administrator. To undo it, run the same command with the `Start Port` and `Number of Ports` you wrote down. Windows' default range is `start=49152 num=16384`, for `ipv4` and `ipv6`.

**No command.** When no range is large enough, the exception says to lower the crawler's intensity in Settings, then restart Lodestar.

Open **Settings → Crawler**, set **Crawl intensity** one step lower (**Balanced** to **Low**), and save. If it is already **Low**, or **Peer socket limit** is set, lower that limit instead. Intensity only sets the socket count while the limit is empty.

Then restart Lodestar, because the change applies at the next start:

- Windows service: run `Restart-Service Lodestar` in an elevated PowerShell.
- Portable ZIP: press **Ctrl+C**, wait for shutdown, then open **Start Lodestar.cmd** again.
- Linux: run `sudo systemctl restart lodestar`.

## 4.8 Keep Lodestar up to date on Windows
<!-- index: updates; Windows update; Install now; install window; rollback; probation; Restart now; Event Viewer; update helper; previous.exe; signed list; event ID 901; event ID 900; An update can't be rolled back; Lodestar didn't install the update -->

> [!NOTE]
> v0.5.1 can't update itself. To update it to v0.6.1, install the newer MSI over the old one by hand. For the portable ZIP, replace everything in its folder except `data`. Take a [backup](03-keep-lodestar-safe.md#37-back-up-and-restore) first. From v0.6.0 on, the steps in this section work.

A newer Lodestar can check for updates and install one, either when you press **Install now** or by itself inside the [install window](glossary.md#install-window). It goes back by itself if the new version doesn't start properly. This works for the MSI service and the portable ZIP. For the Docker and Linux ways of updating, and the command line, see [Upgrades and Backups](../operations.md#7-upgrades-and-backups).

### Choose the update setting

Open **Settings → Updates** in the **System** group. Under **How to update**, choose one:

| Choice | What it does | Windows |
|---|---|---|
| **Off** | Lodestar never contacts GitHub. **Check now** still works when you press it. | The default until you choose. |
| **Check and notify** | Lodestar checks every 6 hours and tells you about new releases. Nothing installs unless you press **Install now**, or turn on **Always install security fixes**. | For when you want to choose each update yourself. |
| **Install automatically** (recommended) | Installs by itself at the level you pick, inside the [install window](glossary.md#install-window). | Works for the MSI service and the portable ZIP. |
| **Container image updates** | For Docker and Unraid. | Not shown on Windows. |

**Recommended:** **Install automatically** with **Fixes only**, and leave **Always install security fixes** on. Fixes and security releases then install at night, and a failed one goes back on its own. Checking contacts GitHub and sends nothing about you beyond what any download shows, your IP address. Turn updates on only if you accept that. Leave **Off** if you would rather update by hand.

### Choose what installs by itself

These settings are on the same screen. **Which releases** shows once you choose **Install automatically**. The days to wait and the install window are under **Advanced**, further down. They apply to **Install automatically**, and the security setting to **Check and notify** too.

| Setting | Choices | Recommended |
|---|---|---|
| **Which releases** | **Fixes only**: bug and security fixes. A fix never changes your library's format. A security release may, after a snapshot. **Fixes and features**: new features too, which may change the format or rebuild the search index in the background. **All releases**: major releases too. | **Fixes only** |
| **Always install security fixes** | On or off. On, a security release installs at the next install window, whatever you chose under **Which releases**, without the days to wait. | On |
| **Days to wait after a release** | 0 to 14. A release that turns out bad can be withdrawn before it reaches you. Security releases don't wait. | 3 |
| **Install window** | A daily time range in the PC's local time. | `03:00-05:00` |

Some releases never install by themselves:

- **A release that needs manual steps** waits for you at every level. Read its notes, then select **Install now**.
- **On the MSI service, a release that couldn't be rolled back.** A rollback reinstalls the installer of the version you run now. Sometimes that installer isn't offered for download, and Lodestar doesn't keep it already. The screen then shows **An update can't be rolled back**, and the release waits for **Install now**. Take a [backup](03-keep-lodestar-safe.md#37-back-up-and-restore) first. The update helper checks this again before it installs. If it still finds no installer to keep, it installs nothing, and Lodestar downloads that installer at the next try.
- **A release you skipped, or one that failed here before.**

The status card says when the newest release installs, or **Waits for you**. If an automatic install fails, Lodestar tries it again only after its next check, and only inside the install window. A check runs every 6 hours, or when you select **Check now**.

A setting locked by a `LODESTAR_UPDATES*` variable shows "Set by …" and can't be changed in the app.

**Recommended:** use the setting in **Settings → Updates**, not a variable. The app keeps the setting in your data folder, so it survives every update.

On Windows, a variable set on the Lodestar service **is lost on every install or update**, including **Install now**. An update removes the service and creates it again, and the variables go with it. Lodestar then goes back to the setting saved in the app, then `config.toml`, then its default. Nothing warns you.

A *service variable* is a setting Windows keeps with the service in the registry, its settings database. Windows hands it to Lodestar when the service starts.

If you still need a variable, set it again after each install or update. The names and allowed values are in [Appendix B](appendix-b-settings-reference.md#updates-settings-on-windows). A wrong value stops Lodestar from starting. The command below replaces any variables already set on the service.

1. Open **Start**, type **Command Prompt**, right-click it and select **Run as administrator**.
2. For two or more variables, separate them with `\0`, as in `"LODESTAR_UPDATES=notify\0LODESTAR_UPDATES_CHANNEL=stable"`. In that Command Prompt, paste this command, with your own variable between the quotes, and press Enter:

   ```bat
   reg add HKLM\SYSTEM\CurrentControlSet\Services\Lodestar /v Environment /t REG_MULTI_SZ /d "LODESTAR_UPDATES=notify" /f
   ```

3. Restart the service in the same Command Prompt:

   ```bat
   net stop Lodestar && net start Lodestar
   ```

**Result:** the setting shows "Set by …" again.

**If Lodestar won't start,** remove the variables. In the same administrator Command Prompt, run `reg delete HKLM\SYSTEM\CurrentControlSet\Services\Lodestar /v Environment /f`, then `net start Lodestar`.

Keep secrets out of service variables: anyone who can sign in to this PC can read them in the registry.

### Know when an install can run

Two things don't stop **Install now**.

- **The install window** is a daily time range in the PC's local time, `03:00-05:00` by default. It holds back automatic installs. **Install now** ignores the window and the **Days to wait** setting.
- **Updates Off or paused.** **Check now** and **Install now** both work while updates are **Off** or paused: they are your own request. Switching to **Off**, or starting a pause, withdraws an **Install now** that still waits for the update helper. An example is one waiting for Windows to restart. That install then doesn't happen. To pause updates, use **Pause automatic updates** on the same screen.

If an **Install now** is waiting and you would rather it didn't run, switch updates to **Off** or start a pause. If they are already **Off**, switch to **Check and notify** and back to **Off**.

A pause also stops automatic installs until it ends. If Lodestar couldn't save the pause, it says so, and nothing installs by itself until Lodestar restarts or you pause or resume again.

An automatic install that the PC's shutdown interrupts doesn't count as a failure. Lodestar tries it again at the next install window after it starts.

### What Lodestar checks before it installs

Lodestar installs a release only if the project's key signed its list of releases. The download must also match the size and SHA-256 [checksum](glossary.md#checksum) that list gives. A file that doesn't match is thrown away, so nobody can swap an update on the way to you. The Windows files carry no publisher signature yet, so the signed list is the check ([section 4.1](#41-understand-the-smartscreen-warning)).

### Update the MSI service

With **Install automatically**, these steps run without you inside the install window. The page then shows the same states. To update now, follow them yourself.

1. Open **Settings → Updates**. If the status card says a version is available, read its notes.
2. Take a [backup](03-keep-lodestar-safe.md#37-back-up-and-restore). **Recommended** before every update, and above all before the first one. If the screen shows **An update can't be rolled back**, the backup is your only way back. A failed update can't put your version back on its own, because its installer isn't available to download.
3. Select **Install now**. For a release with manual steps, read its notes under **Release notes** first. A dialog then asks you to confirm with **Install**.
   **Result:** The card shows Downloading, then Installing. The **Lodestar update helper**, a scheduled task the installer set up, does the install as SYSTEM. The web page goes quiet while the **Lodestar** service stops, the new version installs and the service starts again.
4. Wait for the page to come back. It can take a few minutes. The service must stay running for 60 seconds before the new version counts as good.
   **Result:** The card shows the new version, with "not checked yet". Select **Check now**, and it says "up to date".

The previous installer is kept in `C:\Program Files\Lodestar\updates`, a folder only administrators can change, so a failed update can put it back. After you installed the MSI by hand, Lodestar also downloads the installer of the version you run now. It checks it against the signed list, then keeps it there before the install starts. The version you installed by hand must itself be newer than v0.5.1.

**Install now** works only with the default data folder, `C:\ProgramData\Lodestar`. With any other data folder, download the new installer and run it.

Sometimes Windows needs a restart to put the new files in place. The page then says **The update is installed**, and a notification says so too, if you have them on for updates. The old version runs until you restart Windows. Do that when it suits you, and the helper finishes the update at the next start.

In v0.6.1 and earlier, nothing tells you: the page shows the old version.

![The Updates screen with the status card showing 0.5.3 available and an Install now button](images/windows-update-status-illustration.svg)
*Figure 4.3: The Updates status card. Illustration, not a live screenshot.*

#### If the page says "Lodestar didn't install the update"

**Settings → Updates** shows this notice when the update helper stopped before it changed anything. Nothing was installed or changed, and Lodestar is still on the old version.

Before it installs, the helper makes sure no program still runs under the Lodestar service's Windows account, `NT SERVICE\Lodestar`. For some running programs, it couldn't confirm which account owns them. It can't rule out that one of them is still Lodestar's, so it stopped.

1. Select **Install now** to try again.
   **Result:** the update installs as in the steps above, or the notice comes back.
2. If the notice keeps coming back, open **Event Viewer**, then **Windows Logs → Application**. Look for an **Error** from the source **Lodestar update helper**, event ID 900, whose text reads like this:

   ```text
   Lodestar's update helper didn't install the update: the account that owns 2 running process(es) couldn't be confirmed.
   ```

   The number is how many running programs it couldn't confirm. Another Error 900 from the same source may sit beside it and name the refusal without a number. Read the one with the number.
3. Include that event's text when you [ask for help](06-troubleshooting.md#63-get-help).

Event ID 900 also marks a failed rollback (below). Its text says which step stopped, so the two don't look alike.

#### If the page says "Installed under a replaced signing key"
<!-- index: signing key; Installed under a replaced signing key; Installed under a revoked signing key -->

**From v0.6.1, on Windows.** v0.6.1 calls this notice "Installed under a revoked signing key". Newer versions call it "Installed under a replaced signing key". Both mean the same.

A *signing key* is the project's secret for signing its list of releases. With it, Lodestar can tell that a release comes from the project. This notice means that the project has since replaced the key that signed the version you run. As of v0.6.1, the key has not been replaced, so you don't need to look for this notice.

The notice alone is no sign that anything is wrong with your PC or your library. Lodestar keeps running, and shows it even when updates are **Off**. The fix is to install the newest version, which is signed with the current key.

1. Take a [backup](03-keep-lodestar-safe.md#37-back-up-and-restore).
2. Open **Settings → Updates** and select **Check now**. If the notice goes, the current list confirms the version you run, and you're done. With updates **Off**, it can come back after a restart, until the next check.
3. If **Install now** is shown, select it.
   **Result:** the newest version installs, and the notice is gone.
4. If **Install now** isn't shown, download the newest version from the [official release page](https://github.com/dvortsis/lodestar-v2/releases). Check the file and the signature as in [section 4.2](#42-check-the-download-before-you-run-it), with the public key of that newest version.
5. Run the MSI over the version you have. For the portable ZIP, close Lodestar and replace everything in its folder except `data`.
   **Result:** the notice is gone.

**If the notice stays,** open **Settings → About** and compare the version with the one you installed. If it's the old one, the new version isn't running yet: restart Windows, or start the portable copy again. If it's the new one, [ask for help](06-troubleshooting.md#63-get-help) and include the version and the notice's text.

**What it can't tell you:** Lodestar knows the key only for versions that v0.6.1 or newer installed itself, through **Install now** or an automatic install. For a version you installed by hand, or one that v0.6.0 installed, it shows no notice, whatever key signed it.

**Roll back** can show a similar line: "The key that signed *version* has been replaced. Update again as soon as you can." You can still roll back. Update again soon afterwards.

### Update the portable ZIP

With **Install automatically**, these steps run without you inside the install window, while the console window is open. To update now, follow them yourself.

1. Open **Settings → Updates** and select **Install now**. A portable copy installs only when it sits in a normal folder with a `data` folder beside `lodestar.exe`, as the ZIP lays it out.
2. Wait. Lodestar downloads the new ZIP, checks it, swaps its own program for the new one and restarts.
   **Result:** The console window stays open and keeps running Lodestar. The page comes back on the new version. There is no service to stop, so the only break is the restart.
3. Leave it running for 5 minutes. The old program is kept as `data\bin\previous.exe` until the new one passes its health check, then it is removed.

### Roll back

An [update rollback](glossary.md#update-rollback) puts the previous version back.

Lodestar checks every new version after it installs, and this check is called [probation](glossary.md#probation). If the new version fails it, Lodestar rolls the update back **on its own**. You don't press anything.

- **Service:** the new service must reach Running within 5 minutes, then stay running for 60 seconds. If not, the helper restores your library from the snapshot taken before the update, if the update took one. It then reinstalls the previous version and starts the service.
- **Portable:** the new copy must start, open your library, answer a search, listen on its web port and report healthy within 5 minutes. If not, or if it keeps crashing at start, Lodestar puts `previous.exe` back and starts the old version. It restores the snapshot too, if the update took one.

If the update took a snapshot, the rollback restores it, and your library goes back to before the update. Newer than v0.6.1, your settings and other choices stay as they are now. With v0.6.1, most settings go back too ([what a rollback brings back](#what-a-rollback-brings-back)).

The search index is built again, so a search can miss results for a while. A version that failed is skipped, so Lodestar doesn't offer it again. Wait for the next release.

What you see:

- **Settings → Updates** says that the last update didn't work and was rolled back, on the service and the portable copy. **History** lists it as **Rolled back**. The old version runs again.
- Portable: the console window and `data\logs\lodestar.jsonl` record it too.
- In **Event Viewer**, under **Windows Logs → Application**, the service writes a **Warning** from the source **Lodestar**, event ID 4, while the rollback runs. It says the service is waiting because an update is being undone in its data folder. The service carries on by itself afterwards. Until then it stays idle, so nothing opens a half-restored library. Older versions don't write this Warning.

**Roll back by hand.** On the MSI service, an update that passed its health check can be undone. **Settings → Updates** then offers **Roll back to** the version you ran before, in the **Danger zone**.

1. Take a [backup](03-keep-lodestar-safe.md#37-back-up-and-restore) first.
2. Select **Roll back to** *version* and confirm with your password. The dialog says whether your library goes back to its state from before the update, and how many torrents that removes. With v0.6.1, most settings go back too.
   **Result:** the page stops answering while the update helper stops the service. It restores your library from the update's snapshot, if there is one, and reinstalls the previous version. Then it starts the service again. This takes a few minutes.

The update history then says that you rolled the update back. An older version without **Roll back** leaves that out. The version you left isn't offered again; the next release is.

**Do you use a [VPN](glossary.md#vpn)?** A version older than 0.6 can't hold crawling to a [VPN interface](glossary.md#vpn-interface). Turn on your VPN's **kill switch** before you go back to one. Such a version doesn't know some newer settings either. They apply again when you update.

After going back to a version older than 0.6, check your **Alerts** as well. One whose search the older version can't read gets its search from before the update back, and is paused. It stays paused after you update again.

Roll back is offered only for the last update the update helper installed, while the previous version's installer is kept. If that update changed your library's format, its snapshot (kept for 90 days) must still be there too. Otherwise the **Danger zone** isn't shown, and the command below says why.

Before a snapshot is restored, Lodestar removes from it what you deleted, held back or purged since the update, so nothing you removed comes back.

The portable ZIP has no **Roll back** yet. To go back to an older version on purpose, install that version's ZIP or MSI by hand. If the newer version changed your library's format, the older one can't open it. Restore the backup you took before the update ([section 3.7](03-keep-lodestar-safe.md#37-back-up-and-restore)).

**After any rollback, check your settings.** If you use **VPN interface**, open **Settings → Crawler** and check that it still names your VPN. If it's empty, set it again, then restart Lodestar.

An administrator can ask for the same rollback from a command prompt opened with **Run as administrator**: `"C:\Program Files\Lodestar\lodestar.exe" rollback --update`. It says what it would do and asks before it goes ahead.

**If the update helper won't roll back,** **Settings → Updates** says that the rollback didn't happen, and why. The helper also writes a **Warning**, event ID 901, to the Application log, with a short code. Its source is **Lodestar update helper**. The full reason is in `updates\result.json` in Lodestar's data folder. Nothing was changed, and the service keeps running.

If the helper never answers, there's no warning to find. **(Newer than v0.6.1)** Keep the page open: after 30 minutes it says that the rollback didn't happen, and what to do. A notification says so too, if you've set one up.

**If an update goes ahead without a way back,** the **Lodestar update helper** writes a **Warning**, event ID 901. Only **Install now** goes ahead like that. An automatic install with no way back installs nothing. It goes to the Application log. Its source is **Lodestar update helper**. The text says why no installer for your version could be kept.

- If it says a file in Lodestar's updates folder was thrown away and you didn't put it there, check who can change `C:\ProgramData\Lodestar`.
- If the update then fails its health check, restore your backup or install your old version's MSI by hand.

The Updates screen warns you ahead only when your version's installer isn't offered for download. A failed download or a refused file shows only in this Warning.

**If a service rollback fails,** the **Lodestar update helper** writes an **Error**, event ID 900, to the Application log. Its source is **Lodestar update helper**. The text says which step stopped and what an administrator does next.

- If the failure came after the rollback began, the service stays stopped and disabled. Neither version then opens a half-restored library.
- Follow the numbered steps in the event, in order. Installing the MSI is one of them, not the whole fix.
- The helper's journal is in `C:\Program Files\Lodestar\updates`. The service's own notes are in `%SystemRoot%\Temp\lodestar-service.log`, which is `C:\Windows\Temp`.
- See also [section 6.3](06-troubleshooting.md#63-get-help). Don't delete the data folder.

If the portable rollback fails, read the console window, which says what stopped, and `data\logs\lodestar.jsonl`. If an update was interrupted between its program swaps, **Start Lodestar.cmd** puts the previous version back. It prints "Lodestar put the previous version back after an interrupted update."

#### What a rollback brings back
<!-- index: rollback, what it keeps; snapshot restore; settings after a rollback -->

This applies when a rollback restores a snapshot. An update that didn't change your library's format has none, and its rollback changes nothing in your library.

**Newer than v0.6.1:** a rollback brings back your library and keeps the choices you've made since.

| | After the rollback |
|---|---|
| **Torrents, collections and marks on torrents** | As before the update. What was added since is lost. A torrent or collection you deleted since stays deleted. |
| **Alerts** | One added since is lost, and one you deleted stays deleted. One you still have stays as it is now, also if you paused it or changed its channels since. |
| **API keys** | One created since is lost: create it again, and enter it in the app that used it. One you revoked stays revoked. |
| **Settings, sources, connected apps, [companions](glossary.md#companion) and workers** | As they are now, with their passwords and keys. |
| **Filter rules, other blocklists, exceptions and *Always allow*** | As they are now. |
| **Child-safety rules, and blocklists that are part of the locked floor** | These only get stricter. One you switched off or removed since comes back. |

A torrent you released from quarantine since can be held again. If so, release it again.

**With v0.6.1,** most settings go back to what they were before the update. Your VPN interface, each source's and companion's own network setting and your webhook tokens stay as they are now. Check your settings after the rollback.

**Which of the two applies?** On Windows, the version you're leaving does the rollback. Going back from v0.6.1 follows the v0.6.1 rule. Going back to v0.6.1 from a newer version follows the table. The dialog of **Roll back to** says which.

### Restart Lodestar yourself

A restart is separate from an update. When saved changes wait for one, every Settings screen says so at the bottom, for example "3 changes apply after a restart".

1. Select **Review** to see which changes wait.
2. Select **Restart now**. The dialog says how long crawling pauses.
3. Select **Restart now** in the dialog.
   **Result:** the page shows "Restarting…" and comes back by itself when Lodestar runs again.

**Restart now shows only while changes wait and Lodestar can restart itself.** If it can't, the same line gives the reason instead. To restart at any other time, run `Restart-Service Lodestar` in an [elevated PowerShell](glossary.md#elevated-powershell). For the portable ZIP, press **Ctrl+C** in its window, then open **Start Lodestar.cmd**.

What to expect:

- **Service:** Lodestar shuts down cleanly and Windows starts it again after 60 seconds. The page's estimate is how long the last start took, plus a minute.
- **Paused for about a day:** Windows restarts the service on its own only twice a day. Lodestar keeps one for a crash. So Restart now is **paused for about a day** after a Restart now or an unexpected stop. It is also paused at the first start after upgrading from a version that didn't keep this record. Restart the service from **Services** (`services.msc`) instead. Each Restart now of the service writes events 7024 and 7031 to the **System** log, which is normal.
- **Portable:** a new copy starts first and takes over when the old one has finished. The console keeps running. It prints "Lodestar restarted and keeps running in this window." It doesn't print "Lodestar stopped." To stop it, press **Ctrl+C** and wait.

**Recommended:** after a restart, keep the browser tab open until the page comes back. Then close it if you like.

### Fix update problems

| Problem | What to do |
|---|---|
| **Install now** is missing or does nothing | The button shows only while a newer release is offered, it hasn't been skipped, and this install can update itself. It's also hidden while the page says **The update is installed**: restart Windows first. After a restart, or when the last check is out of date, select **Check now** first. For a service, the data folder must be `C:\ProgramData\Lodestar`. The portable folder must hold `lodestar.exe` with `data` beside it, and `data` must be private ([the portable data folder](#the-portable-data-folder-and-web-page)). The reason shows beside **Install automatically** under **How to update**. |
| The page says "Lodestar didn't install the update" | The update helper couldn't confirm which account owns some running programs, so it installed nothing. Select **Install now** to try again. If it keeps happening, follow [the steps for this notice](#if-the-page-says-lodestar-didnt-install-the-update). |
| The page says "Installed under a replaced signing key" ("a revoked signing key" in v0.6.1) | The project has replaced the key that signed the version you run. Install the newest version: follow [the steps for this notice](#if-the-page-says-installed-under-a-replaced-signing-key). |
| The page says the update is waiting | Windows wouldn't start the service at the end of the install, so nothing changed. Lodestar tries again at the next Windows start unless you switch updates **Off** or pause them first. If they are already **Off**, it still tries again: to cancel, switch to **Check and notify**, then back to **Off**. |
| An update didn't install by itself | Open **Settings → Updates** and read the status card. It says when the release installs, or **Waits for you**. A release that needs manual steps, a level above **Which releases**, a pause, or **An update can't be rolled back** keeps it waiting for **Install now**. Check that the PC is on during the install window. |
| The update rolled back | The failed version is skipped, so **Install now** refuses it. Keep running the old version and wait for the next release. Report the failure ([section 6.3](06-troubleshooting.md#63-get-help)), and don't install the failed build by hand. |
| The portable window says "Lodestar stopped." but it still runs | An older **Start Lodestar.cmd**, from a ZIP made before the fix, prints this after a restart while the new copy keeps running in the window. Open `http://localhost:8090/`: if the page answers, Lodestar is running, and **Ctrl+C** in that window stops it. On v0.5.1 and older, closing the window kills it without a clean shutdown; newer versions get only the few seconds Windows allows to stop, so **Ctrl+C** is still safer. Use the newer ZIP's launcher. |
| The service stays stopped after a rollback | Follow "If a service rollback fails" above. If there's no Error 900, the rollback is waiting to try again. Restart Windows and the helper finishes it. |

## 4.9 Check your understanding

1. Why does the MSI installer have no folder page, and where does the program go?
2. What stays on your PC after you uninstall the MSI, and how do you remove it as well?
3. Your data folder is on Unraid's `/mnt/user`. Where should it go, and why?
4. Insights shows the ports exception with no command. What do you do?

Answers are in [Appendix A](appendix-a-answers.md#chapter-4-install-on-windows-and-linux).

> [!TIP]
> **Key takeaways**
> - Windows builds are unsigned, so SmartScreen warns. Compare the `Get-FileHash` value with the checksum, and if they differ, don't run the file.
> - The MSI is the recommended Windows install; uninstalling keeps your data unless you ask otherwise.
> - A data folder on a share or FUSE filesystem belongs on a local disk.
> - On Windows, **Install automatically** with **Fixes only** and **Always install security fixes** on is the recommended update setting. Updates install inside the install window, a failed update rolls back on its own, and one that couldn't be rolled back waits for you.

<!-- nav:start -->
---

[← Chapter 3: Keep Lodestar safe](03-keep-lodestar-safe.md) · [Contents](README.md#contents) · [Chapter 5: Use Lodestar →](05-use-lodestar.md)
<!-- nav:end -->
