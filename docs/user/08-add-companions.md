# Chapter 8: Add companions

This chapter sets up the helper programs Lodestar can run beside itself, such as a download client, on Docker, Unraid, Windows and Linux. **Companions come with Lodestar 1.0.** v0.6.1 leaves them out, so nothing in this chapter works there.

> [!NOTE]
> **What you will learn**
> - Say what a [companion](glossary.md#companion) is and which one to start with.
> - Name the four safety rules that apply on every platform.
> - Add a companion with Docker Compose, on Unraid, or on Windows and Linux.
> - See what Lodestar finds and sets up for you, and what you still do yourself.
> - Add a companion you already run, and fix the usual problems.

## 8.1 Know what a companion is
<!-- index: companion; qBittorrent; Prowlarr; gluetun; download client; catalogue; Settings, Companions -->

> [!IMPORTANT]
> **Comes with 1.0.** v0.6.1 has no **Settings → Companions** screen, and `lodestar companion` refuses to run.

A companion is a separate program that Lodestar works with. Lodestar finds it, configures it and checks that it still answers. It never bundles one inside its own download.

| Companion | What it does | Where it can run |
|---|---|---|
| **qBittorrent** | Downloads the torrents you pick. It's a download client. | Docker, Unraid, Windows, Linux |
| **Prowlarr** | Manages [indexers](glossary.md#indexer) for Lodestar's Prowlarr source. | Docker, Unraid, Windows, Linux |
| **gluetun** | Sends other containers' traffic through your [VPN](glossary.md#vpn). | Docker and Unraid only |

> [!TIP]
> **Recommended:** use **qBittorrent** as your download client. It's the one Lodestar sets up most fully, and the wizard offers it first.

Lodestar stays a [metadata](glossary.md#metadata) index. A companion downloads only when you ask it to.

Lodestar's built-in catalogue lists the companions. It ships inside the program and changes only with a release. A download is offered only when the catalogue holds a checked **SHA-256** for it (a [checksum](glossary.md#checksum)).

qBittorrent, Prowlarr and gluetun have a checked download. FlareSolverr doesn't, and its Compose and Unraid files are refused too. On Windows and Linux, its row says **This companion isn't available to install yet.** So does gluetun's row: it runs only as a [container](glossary.md#container).

<details>
<summary>What about i2pd and the others?</summary>

The catalogue holds qBittorrent, Prowlarr, gluetun and FlareSolverr (an optional helper for Prowlarr, off unless you switch it on). A Usenet client, i2pd, aMule and Kubo come in later releases **(planned)**. This chapter doesn't cover those.

</details>

## 8.2 Know the safety rules
<!-- index: Docker socket; socket proxy; gluetun route; LAN only; port forwarding; least privilege -->

These four rules hold on every platform. Lodestar's generated files follow them, and you keep to them when you change anything.

1. **No Docker socket.** Lodestar never asks for access to `/var/run/docker.sock`. A container that holds the socket can control every container on the host, which is the same as being root. So on Docker and Unraid, Lodestar *shows* you the companion's service or template and you apply it. A "managed containers" mode that creates containers through a restricted socket proxy is an advanced option, off by default, and **(planned)**. Leave it off even when it arrives, unless you understand the risk.
2. **Companion ports stay on the internal network.** A companion's web page and API port are meant to be reached only by Lodestar. That means the Docker network between them, or `127.0.0.1` on Windows and Linux. Other local programs can reach `127.0.0.1` too, so the companion requires a sign-in there. The files Lodestar generates publish no port.
3. **VPN traffic goes through gluetun.** Where you use a VPN, a companion shares gluetun's network. In Compose that is `network_mode: service:gluetun` (a gluetun service Lodestar prints) or `network_mode: "container:<name>"` (one you already run). On Unraid it is `--network=container:<name>`. The companion then has no route to the internet except the VPN.
4. **A companion's web page never leaves your LAN.** Never forward its port on your router, and never put it behind a public address. For remote access use a VPN ([section 3.1](03-keep-lodestar-safe.md#31-keep-the-web-ui-off-the-internet)).

```mermaid
flowchart LR
    L[Lodestar] -->|internal network| Q[qBittorrent]
    Q -->|shares gluetun's network| G[gluetun]
    G --> V[VPN provider]
    V --> N[BitTorrent network]
    R[Your router] -. never forwards .-> Q
```

*Diagram: a companion on the internal network, leaving through gluetun. The router forwards nothing to it.*

In words: Lodestar talks to qBittorrent on the internal network. qBittorrent has no network of its own: it uses gluetun's, so everything it sends goes to your VPN provider. Your router never sends traffic from the internet to it.

Companions run with the least rights that work. A native companion runs as Lodestar's own account, and Lodestar refuses to start one if it runs as root or an administrator. A container companion runs as the `PUID` and `PGID` you give it.

## 8.3 Add a companion with Docker Compose
<!-- index: compose service; lodestar companion compose; network_mode; --gluetun; --gluetun-container -->

Lodestar prints a Compose service for the companion. You read it, paste it into your own Compose file and apply it.

The generated service joins an **existing** Docker network that Lodestar must be on too. Its default name is `lodestar`. Lodestar's own Compose file and Unraid template don't put it on a network of that name, so set that up first:

1. Create the network once: `docker network create lodestar`. On Unraid, open the terminal (the `>_` icon) and run it there. Then open **Settings → Docker** in Advanced View, stop Docker, set **Preserve user defined networks** to **Yes**, and start Docker again. Without that, the network disappears when Docker restarts.
2. Put Lodestar on it. In Compose, add `networks: [lodestar]` to Lodestar's service, and a top-level `networks:` block with `lodestar:` set to `external: true`. On Unraid, set Lodestar's **Network Type** to `lodestar`.

To use another network, name it with `--network <name>` instead.

Lodestar can't see its own data folder on the host from inside its container, so you give it with `--data-dir`. It then refuses any companion folder inside that folder, or one that holds it, so no companion can reach Lodestar's secrets.

With `--gluetun`, the printed file needs Docker Compose 2.23.1 or later. Run `docker compose version` to see yours.

To print qBittorrent's service:

1. Find **Lodestar's data folder on the host**, mapped to `/data`. In Compose it's the left side of the `:/data` line, such as `/srv/lodestar`. For a named volume such as the default `lodestar-data`, use `/var/lib/docker/volumes`.
   For a relative path such as `./data:/data`, give the full path: the folder that holds your Compose file, plus `/data`, such as `/home/you/lodestar/data`. A relative path is refused.
2. Create both folders first. In a terminal on your server, run this with your own paths:

   ```bash
   sudo install -d -o 1000 -g 1000 /srv/qbittorrent /srv/downloads
   ```

   If another account should own them, use the numbers `id` shows for it, here and in `--puid` and `--pgid` in the next step.
3. Run the command in the Lodestar container. Replace the two folders with folders on your server, one for qBittorrent's settings and one for its downloads. Both are required for qBittorrent. Prowlarr takes `--config-dir` only, and gluetun takes neither:

   ```bash
   docker exec lodestar /lodestar companion compose qbittorrent --data-dir /srv/lodestar --config-dir /srv/qbittorrent --downloads /srv/downloads
   ```

   **Result:** The command prints a Compose service named `qbittorrent`. It runs the pinned image, on the network you named, with those two folders, `Etc/UTC` as its time zone and no published ports.
4. Copy each printed service into your Compose file under `services:`.

   If your file has no top-level `networks:` block yet, copy that too. If you added one above, keep yours and don't paste a second: Compose rejects a file with two. With `--gluetun`, also copy the `configs:` block to the top level.
5. Start it with `docker compose up -d`.
   **Result:** The container starts and keeps running. Add it to Lodestar with section 8.7. Only qBittorrent can be added there today.

A container that already has the same name stops the new one from starting, so remove or rename the old one first.

### If Lodestar doesn't run in a container

Use this for Lodestar's Linux service, or a Lodestar you start yourself. It isn't on Docker's network, so qBittorrent has to answer on this computer:

1. In a terminal, create the network once: `docker network create lodestar`.
2. Create both folders, as in step 2 above.
3. In the app, open **Settings → Companions** and select **Run as its own container** on qBittorrent's row. Give the two folders and choose how its traffic leaves. Select **Compose service**, then **Copy**. Paste it into a new file, `docker-compose.yml`, in a folder of its own.

   In a terminal, this prints the same file for the Linux service:

   ```bash
   lodestar companion compose qbittorrent --config-dir /srv/qbittorrent --downloads /srv/downloads --data-dir /var/lib/lodestar
   ```

4. In that file, publish the web port for this computer only. Add these lines under the `qbittorrent` service, or under `gluetun` if the file has one:

   ```yaml
       ports:
         - "127.0.0.1:8080:8080"
   ```

5. In that folder, run `docker compose up -d`. Then add `http://127.0.0.1:8080` in **Settings → Companions**, under **Companions you already run** (section 8.7).
   **Result:** The row says **Something there answers as qBittorrent would.**

Keep the `127.0.0.1:` in front. Without it, the page answers other computers too.

### What the command refuses, and its options

The command never starts anything. It refuses some input:

- **without `--data-dir`, when Lodestar runs in a container:** **Lodestar runs in a container, so it can't see where its data is on the host. Add --data-dir …**;
- a folder inside Lodestar's data folder, or one that holds it. That's `--data-dir`. On Linux outside a container, it's also Lodestar's own data folder;
- a folder that sits inside another companion's appdata folder;
- a system folder such as `/etc`, `/opt` or most of `/var`, a home folder itself such as `/home/alex`, or a folder directly in `/mnt` such as `/mnt/downloads`. Under `/mnt`, use at least two levels, such as `/mnt/disk1/downloads`;
- a hidden folder directly in a home folder, such as `/home/alex/.ssh`, or any `.docker` folder;
- any value with a `$` in it.

It also refuses a companion whose image isn't pinned in your version, which today is only FlareSolverr. The message says **awaiting_pin**. Nothing is written without a pinned image [digest](glossary.md#digest).

Useful options:

| Flag | What it does |
|---|---|
| `--data-dir <path>` | Lodestar's data folder on the host, which no companion folder may overlap. Required when Lodestar runs in a container. |
| `--puid` and `--pgid` | The user and group the companion runs as. Both default to `1000`. Use the numbers of the account that owns the two folders. Lodestar refuses `0`, which is root. |
| `--gluetun` | Prints a gluetun service too, and puts the companion on its network. |
| `--gluetun-container <name>` | Routes through a gluetun container you already run, by its container name. |

For a VPN, add `--gluetun` or `--gluetun-container`. The printed gluetun service is for a **WireGuard** VPN; for OpenVPN, run gluetun yourself and use `--gluetun-container`. It has placeholders for your VPN settings, each written `FILL_IN_YOURSELF`. gluetun refuses to start until you replace them, and the companion can't start without gluetun, so nothing leaves before you finish. Lodestar never asks for, stores or writes your VPN key.

> [!WARNING]
> **Without** `--gluetun` or `--gluetun-container`, the companion's traffic leaves outside any VPN. Choose one of them if you want it inside one.

The app offers the same choices. Open **Settings → Companions** and select **Run as its own container** on the row. Set **How its traffic leaves** to **Directly (no VPN)**, **Through a new gluetun container** or **Through a gluetun container I already run**. Then select **Compose service**, and **Copy**. The screen warns that **Directly** leaves outside any VPN. Nothing you enter there is stored.

To open a companion's own web page, for example to set qBittorrent's password, add a `ports:` entry for its web port. Use your server's LAN address, such as `"192.168.1.20:8080:8080"`, and never `0.0.0.0`. Never forward it on your router (rule 4), and remove the entry afterwards if you don't need it.

For a companion behind gluetun, publish the port on the gluetun service instead. If you publish qBittorrent's peer port, don't use `6881` on the same host as Lodestar's own [DHT](glossary.md#dht) port, which is [UDP](glossary.md#udp) `6881`.

<details>
<summary>Why not let Lodestar start the container itself?</summary>

To start a container, Lodestar would need the Docker socket (rule 1 in section 8.2). Anything that can reach the socket can start a container with the whole host disk in it. That isn't a risk worth taking for a download client, so Lodestar shows you the file and you apply it.

</details>

> [!NOTE]
> **Worked example**
> You run Lodestar and gluetun with Compose. You run `docker exec lodestar /lodestar companion compose qbittorrent --data-dir /srv/lodestar --gluetun-container gluetun --config-dir /srv/qbittorrent --downloads /srv/downloads`. The printed service has `network_mode: "container:gluetun"`, so qBittorrent has no network of its own. You paste it, run `docker compose up -d` and add it in Lodestar by its **Address**. Because qBittorrent now lives inside gluetun, the address is gluetun's, such as `http://gluetun:8080`, and gluetun must be on Lodestar's network.

## 8.4 Add a companion on Unraid
<!-- index: Unraid template; templates-user; Add Container; Community Applications -->

On Unraid, Lodestar gives you the companion's template with every field filled in. You save it and Unraid reads it.

Unraid can't open a template from a link that fills in the form. It reads a template only from a file saved on the Unraid flash drive. So you save the file first, in Unraid's own **templates-user** folder.

The template joins a Docker network named `lodestar` (or the one you choose) that must exist and that Lodestar must be on. Set that up as in section 8.3.

To add qBittorrent:

1. In Lodestar, open **Settings → Companions**.
2. On the qBittorrent row, select **Run as its own container**.
3. Under **How its traffic leaves**, choose how it reaches the internet:
   - **Directly (no VPN)**;
   - **Through a new gluetun container**;
   - **Through a gluetun container I already run**, then type **gluetun container name**.
4. Set **Lodestar's data folder on the host** to the **Data** path in Lodestar's own template: open **Docker**, select Lodestar's icon, then **Edit**, and copy **Data**. By default it's `/mnt/cache/appdata/lodestar`.
   Lodestar can't see this folder from inside its container, so it asks. It then refuses any companion folder inside it, or one that holds it, because it holds Lodestar's secrets. Without it, the template is refused with **Enter Lodestar's data folder on the host first**.
5. Set **Settings folder on the host** and **Downloads folder on the host**. For qBittorrent, both are required, although the screen says they are optional. Put them on the [cache pool](glossary.md#cache-pool), such as `/mnt/cache/appdata/qbittorrent`, as [section 2.2](02-install-lodestar-on-unraid-and-docker.md#22-settings-in-the-unraid-template) does.
   Lodestar also remembers the folders of each template it builds, and refuses to give them to another companion. A folder directly in `/mnt`, such as `/mnt/downloads`, is refused: name a share, such as `/mnt/user/downloads`.
6. Select **Unraid template**.
   **Result:** Lodestar shows the template file, such as `my-qbittorrent.xml`, with **Copy**, and a line **In Unraid, open:** with a path.
7. Save the file in `/boot/config/plugins/dockerMan/templates-user/` on the Unraid server. The easiest way is the `flash` share from another computer: `\\<server>\flash\config\plugins\dockerMan\templates-user`. Use the exact file name Lodestar showed.
8. In your browser, put your Unraid server's address in front of the path from step 6, such as `http://tower` followed by the path. Or open **Docker → Add Container** and pick the template under **Template**.
   **Result:** Add Container opens with the form filled in.
9. Review the form. Lodestar fills in `1000` for **PUID** and **PGID**. **Recommended:** set them to `99` and `100`, Unraid's usual ones, so your shares can open the downloads. Then select **Apply**.
   **Result:** Unraid creates the container. Add it to Lodestar with section 8.7. Only qBittorrent can be added there today.

To open the companion's own web page, add a **Port** for its web port in the template form, on your LAN only. Never forward it on your router. Remove it afterwards if you don't need it.

If you chose a new gluetun, check that your VPN is a **WireGuard** one. For OpenVPN, run gluetun yourself and choose **Through a gluetun container I already run**.

Lodestar shows two files. Apply gluetun's first and fill in its VPN settings. The companion's template shares gluetun's network, so that container must exist already. Before you apply gluetun's, save Lodestar's post-rules file, as [Close gluetun's gap when the VPN drops](03-keep-lodestar-safe.md#close-gluetuns-gap-when-the-vpn-drops) shows. Without the file, gluetun won't start. Once both templates are applied, set the start order, as the same section shows.

Saving a template replaces one of the same name. Applying it replaces the container of that name, with its settings. To keep a gluetun you already run, choose **Through a gluetun container I already run**.

If you'd rather fill the form by hand, Lodestar also shows each field and its value to copy.

> [!NOTE]
> **Worked example**
> Your Unraid server already runs gluetun. In **Settings → Companions**, you choose **Through a gluetun container I already run**, enter `gluetun` and select **Unraid template**. You save `my-qbittorrent.xml` into `templates-user`, open the path Lodestar showed, check the form and apply it. The container starts with `--network=container:gluetun`.

## 8.5 Add a companion on Windows or Linux
<!-- index: managed companion; supervised; lodestar companion install; lodestar companion remove; Install dialog; Job Objects; Landlock; downloads folder; sandbox; accept-sandbox -->

When Lodestar runs directly on Windows or Linux, it can install a companion itself. It then starts and stops it as a **child process**: a program that Lodestar launches and watches.

- **On Linux,** Lodestar limits how many files it can have open. It also puts it in a Landlock sandbox where the kernel supports it.
- **On Windows,** a companion stops when Lodestar does. There's no sandbox, so it can read Lodestar's data folder.

<img src="images/companions/companions-screen-illustration.svg" alt="Illustration of Settings, Companions: the qBittorrent row shows Running and an installed version, with the buttons Restart, Logs, Remove, Passwords and keys and Run as its own container">

*Figure 8.1: Settings → Companions, one companion's row. An illustration, not a capture: the labels come from the app and the version is an example.*

Each install asks you first. Lodestar shows what it will download and does nothing until you confirm.

> [!IMPORTANT]
> Lodestar installs only what the catalogue lists, only from the hosts the catalogue lists, and only when the file's SHA-256 matches the pinned one. A file that doesn't match is refused.

Where Lodestar runs in a container, it can't install a companion itself. Use section 8.3 or 8.4 instead.

### Install from the app

1. Open **Settings → Companions**.
2. On the companion's row, select **Set up**, or **Update** if it's installed and a newer version is offered.
   **Result:** The dialog **Install qBittorrent?** shows **Program**, **Version**, **Licence**, **Download size**, **SHA-256 checksum** and **Where it runs**. Nothing is downloaded yet.
3. For qBittorrent, type its **Downloads folder**: the full path of an existing folder outside Lodestar's data folder, such as `/srv/downloads`. Create the folder first. Lodestar must be able to write to it. On an update, leave it empty to keep the current one. If you change it on an update, move your files from the old folder first: qBittorrent can't write to the old folder after that.
4. Read the **Sandbox** line (see [Check the sandbox](#check-the-sandbox) below). If it says **Off**, tick **I understand this program could read Lodestar's data**. **Install** stays unavailable until you do.
5. Read the details, then select **Install**.
   **Result:** Lodestar downloads the file, checks it, installs it into its own folder, generates a random password, configures the companion and starts it. The row's status turns **Running**.

> [!IMPORTANT]
> **With Lodestar's Linux service (systemd), Lodestar can't write to a downloads folder yet.** The service sees the rest of the computer as read-only. That keeps a compromised program from changing your files. So the install refuses every folder you haven't opened to the service yourself. The dialog, the first-run wizard and the terminal say so before you type one.
>
> The refusal says **Lodestar can't write to that folder**, or **Lodestar can't see that folder** for one under `/home`, which the service hides. A later release will let you choose a folder the service may write to **(planned)**.
>
> Until then, run qBittorrent as its own container ([the steps for a Lodestar outside a container](#if-lodestar-doesnt-run-in-a-container)). Or install it yourself and use section 8.7.

<a id="service-file"></a>

> [!IMPORTANT]
> **With the Linux service, use the `lodestar.service` file from the same download.** Newer systemd versions don't let a service run programs from its data folder. The file that comes with 1.0 allows it there only for companions and Lodestar's own updates. With an older file, Lodestar still runs, but on those systems it refuses to install a companion.
>
> The new file replaces the old one. If you changed yours, first put those changes in `sudo systemctl edit lodestar`. Then run these in a terminal, in the folder of the new download ([section 4.5](04-install-on-windows-and-linux.md#45-install-on-linux)):
>
> ```bash
> sudo install -m 0644 lodestar.service /etc/systemd/system/lodestar.service
> sudo systemctl daemon-reload
> sudo systemctl restart lodestar
> ```

The first-run wizard has the same step, under **Download client**. Select **Install qBittorrent for me**, check the details, type the **Downloads folder** and select **Confirm and install**. Select **Not now** to skip it. The wizard offers this only where Lodestar can install it itself, which means native Linux, not Windows, Docker or Unraid.

You can also run these commands in a terminal. They can't start companions yet: `install` shows what it would install, and then answers `not_wired`. So install from the app.

```bash
lodestar companion list
lodestar companion install qbittorrent
lodestar companion install qbittorrent --downloads /srv/downloads --sha256 <the SHA-256 it showed>
lodestar companion remove qbittorrent
lodestar companion remove qbittorrent --yes
lodestar companion accept-sandbox qbittorrent
lodestar companion accept-sandbox qbittorrent --accept-unsandboxed
```

- Without `--sha256`, `install` only shows what it would install, with its SHA-256, size and licence. Run it again with `--sha256` and that exact value to confirm. There's no `--yes`: you type the hash.
- qBittorrent's first install needs `--downloads` with its downloads folder, as in the app. An update keeps the saved one.
- `install` shows the sandbox level too. Where the sandbox is off, add `--accept-unsandboxed` to confirm that you accept it, as the app's checkbox does.
- `accept-sandbox` is for a companion that wasn't started because its sandbox level dropped. See [Check the sandbox](#check-the-sandbox).
- Without `--yes`, `remove` only shows what it would delete. Run it again with `--yes` to delete it.
- `list`, `install`, `remove` and `accept-sandbox` need Lodestar stopped. `compose` doesn't. See [`docs/operations.md`](../operations.md#10-the-command-line) for the command line.

### Check the sandbox

A **sandbox** is a fence around a program: it limits which files the program can open. Lodestar starts each companion it installs inside one where the computer supports it. The fence matters because a companion runs under **Lodestar's own account**. Without the fence, a companion could read everything Lodestar can, including its saved passwords and keys.

How strong the fence is depends on the computer, not on Lodestar's settings. The install dialog's **Sandbox** line shows it before you confirm:

| What the dialog says | Where you see it | What it means for your data |
|---|---|---|
| **On: it can't reach Lodestar's data** | A recent Linux kernel with Landlock | Lodestar's data is out of the companion's reach. Nothing to do. |
| **Partly on: its files are kept apart, but not everything is covered** | An older Linux kernel | The companion can't open Lodestar's files, but it might reach Lodestar's data another way. |
| **Off: this computer can't sandbox it** | Windows, or Linux without Landlock | The companion could read Lodestar's data, including its saved passwords and keys. |

On **Settings → Companions**, a companion's row also says **Sandbox:** with its level whenever the sandbox isn't fully on.

> [!WARNING]
> **Partly on** and **Off** come with a warning, because the companion shares Lodestar's account. With **Off**, the install waits until you tick **I understand this program could read Lodestar's data**. In the terminal, `install` refuses until you add `--accept-unsandboxed`.

> [!TIP]
> **Recommended:** if the sandbox isn't fully on, install the companion yourself under **another account**, then add it to Lodestar by its address (section 8.7). A program under another account can't read Lodestar's files at all, whatever the sandbox does. Use Lodestar's own install only when you accept the warning.

#### When the sandbox level drops

Lodestar remembers the level you confirmed at install, or at each update. Every time it starts the companion, it compares the computer's level with that one: at Lodestar's own start and at **Restart**. A running companion keeps the level it started with.

The level can drop later. For example, the computer boots an older Linux kernel without Landlock, or you move Lodestar's data folder to another computer. A companion installed at **On** would then run with less protection than you agreed to. So Lodestar doesn't start it.

```mermaid
flowchart TD
    S[Lodestar starts the companion] --> C{Is this computer's level at least the one you confirmed?}
    C -->|Yes, the same or higher| R[It starts]
    C -->|No, lower| H[It isn't started: the row says why]
    H --> A[You tick the box and select Start at this level]
    A --> R
```

*Diagram: the check at every start.*

In words: at each start Lodestar compares the two levels. The same level or a higher one starts as usual. A lower one stops it, until you accept the lower level.

**What you see:** the row shows **Not responding** and a warning, **Not started: its sandbox level dropped**, with two lines:

- **Installed with:** the level you confirmed;
- **This computer now:** the level it would get today.

The event log records **Companion sandbox level dropped** each time.

**Before you accept,** check why the level dropped. If the computer booted the wrong kernel, start it with the usual one and restart Lodestar instead. The companion then starts at its old level, and you accept nothing.

To accept the lower level:

1. Open **Settings → Companions** and find the row with **Not started: its sandbox level dropped**.
2. Read **This computer now** and the warning under it.
3. Tick **I understand this program could read Lodestar's data**.
4. Select **Start at this level**.
   **Result:** Lodestar saves the level shown as the one you confirmed, and starts the companion. The row shows **Restarting. Its health shows here when it's back.**

If the level dropped again while the page was open, Lodestar refuses. The row then shows the new level, and the box is unticked. Read it again, and accept it only if you're sure.

In the terminal, with Lodestar stopped:

1. Run `lodestar companion accept-sandbox qbittorrent`.
   **Result:** It shows **installed with** and **this computer now**, with the warning, and changes nothing.
2. Run `lodestar companion accept-sandbox qbittorrent --accept-unsandboxed`.
   **Result:** It saves this computer's level, and the companion starts the next time Lodestar starts.

**To undo an acceptance**, fix the computer first so it gives the higher level again. Then update the companion when an update is offered, or remove it and install it again: each install saves the level it confirms. A level that rises never needs your answer; it starts as usual.

An update records the level its dialog shows, as an install does. So updating a held companion also accepts this computer's level: read the dialog's **Sandbox** line first.

A companion installed before this check existed has no saved level. Its first start saves the level it gets, and nothing is stopped.

### What Lodestar keeps an eye on

Lodestar checks each companion's health every 30 seconds. After three failed checks it restarts it. It waits 1 second first, then 2, doubling up to 5 minutes. After five crashes within 10 minutes it stops restarting it. The row then shows **Not responding**. Select **Restart** to try again. **Logs** shows its recent output, with passwords removed.

If the row says that qBittorrent's downloads folder is your home folder, remove qBittorrent. Then install it again with another folder, such as `/srv/downloads`. Your downloads stay.

### Install qBittorrent on Windows

The only official qBittorrent for Windows is an installer. It needs an administrator and runs as a desktop program, and Lodestar's service is neither. So **Lodestar never downloads or runs this installer.** You install qBittorrent yourself, and Lodestar takes over after that:

1. Download qBittorrent from `https://www.qbittorrent.org/download`.
2. Install it and start it.
3. In qBittorrent, open **Tools → Options → Web UI** and turn on **Web User Interface (Remote control)**. Then:
   - set **IP address** to `127.0.0.1`, so only this computer can reach it (the default `*` opens it to your whole network), and keep **Port** `8080`;
   - keep the user name `admin`, which Lodestar always signs in as;
   - set a long, unique password from a password manager;
   - leave **Bypass authentication for clients on localhost** off.
4. If Windows Firewall asks about qBittorrent, allow **Private networks** only, or select **Cancel**. Lodestar reaches it on `127.0.0.1`.
5. In Lodestar, follow section 8.7. Lodestar finds qBittorrent at `http://localhost:8080`.

Use qBittorrent 5.3.1 or a later 5.3 release. If yours is older, update it first. When its set-up step arrives **(planned)**, it will refuse a version outside that range.

On the qBittorrent row, the message says **This one is set up through the guided setup, not downloaded by Lodestar.** That is expected.

### Remove a companion

1. Open **Settings → Companions** and select **Remove** on the row.
   **Result:** The dialog **Remove qBittorrent?** lists the **Folder** and the **Saved setting** rows it will delete. For qBittorrent it also says **Kept: the downloads folder** with its path.
2. Select **Remove** in the dialog.
   **Result:** The companion stops, and its folder and those rows are deleted. The download client Lodestar set up for it in **Settings → Integrations** goes too. The downloads folder and everything in it stay. Nothing else changes.

The terminal `remove` command does the same, with Lodestar stopped:

- It lists **the download client qBittorrent (Lodestar) in Integrations, if it's there** among what it deletes. If that entry can't be taken out, nothing is removed.
- It says **It keeps the downloads folder**, with its path.
- It refuses while Lodestar is running.
- Before it deletes anything, it stops any companion an earlier run left running, not only the one you remove.

A companion folder lives under `companions/<name>` in Lodestar's data folder.

## 8.6 See what Lodestar finds and sets up
<!-- index: detection; auto-configuration; Change route; save path; Prowlarr; hand-over; managed download client -->

However you installed a companion, Lodestar can find it, set it up and keep checking it.

**Where Lodestar looks.** Only these places, and nowhere else:

- `127.0.0.1`, then `::1`, on the companion's usual port: `8080` for qBittorrent, `9696` for Prowlarr and `8000` for gluetun;
- the container names `qbittorrent`, `prowlarr` and `gluetun` on Docker's network, on the same ports (only when Lodestar itself runs in Docker);
- one address you type yourself.

It never scans a range or a subnet. A probe never sends a password.

**What Lodestar sets up on a companion it installed:**

| Companion | Lodestar sets |
|---|---|
| **qBittorrent** | A random password, replacing the one it came with. The default save path, which is the **Downloads folder** you chose when Lodestar installed it. Local sign-in is required, so a program on the same computer must sign in too. The web page's listening address. The [network interface](glossary.md#network-interface) or address, when Lodestar runs it and you route it through a VPN on Windows or Linux. |
| **Prowlarr** | A login for its web page, asked of everyone, on this computer too. Its proxy: on to follow a SOCKS5 VPN route, off for a direct route. |
| **gluetun** | Nothing. Lodestar only checks that it answers. |

Lodestar also makes the qBittorrent it installed your managed download client, in **Settings → Integrations**. It hands the Prowlarr it installed to the Prowlarr source. The source's address and API key, under **Settings → Sources → Prowlarr**, become the companion's.

- The source doesn't turn on by itself. Turn it on in **Settings → Sources**: read what its dialog says, then confirm with your admin password. Lodestar has filled in the address and the API key. Restart Lodestar afterwards.
- Lodestar never replaces your own Prowlarr. If the source is set to your own Prowlarr, Lodestar's Prowlarr can't be installed, updated or restarted into it. The app says **The Prowlarr source uses your own Prowlarr**. Keep using your own Prowlarr.
- Removing Lodestar's Prowlarr takes its API key out of the source, which turns the source off. Your own address and key are never taken out. To use the source again, enter your own Prowlarr's address and key, then turn it on again.
- The terminal `remove` command can't change sources, so it refuses to remove a Prowlarr the source still uses. Remove it in the app instead, with Lodestar running.

For a companion you run yourself, the app today records its address and checks whether something answers there. Configuring it for you (replacing its password and making it your download client) is not in the app yet **(planned)**. Set those in the companion, and add it as a download client by hand in **Settings → Integrations**.

**What you still do yourself:**

- fill in your VPN settings in gluetun;
- choose the folders companions use;
- add indexers in Prowlarr;
- forward a peer-to-peer port on your router, if you choose to. Lodestar's generated files publish no port, so on Docker you publish it yourself in the Compose file or template. Never do that on a companion that shares gluetun's network. Never forward a companion's web page port.

**Change a companion's route.** The route is how a companion's traffic leaves: directly, or through a SOCKS5 proxy, which some VPN services offer. Only a companion Lodestar installed has one. It's copied from the source that needs the companion when it first starts. A later change to that source's route doesn't reach it. To change it:

1. Open **Settings → Companions** and select **Change route** on the row.
2. Under **How its traffic leaves**, choose **Directly (no VPN)** or **Through a SOCKS5 proxy**. For a proxy, type its **Proxy address**, such as `10.8.0.1:1080`.
3. Select **Save and restart**. Type your Lodestar password under **Your password**, then select **Save and restart** again.
   **Result:** The companion restarts on the new route. If it can't restart now, the row says that it uses the route at its next start.

Where a companion's route uses a SOCKS5 proxy, three things bypass it:

- email notifications connect directly, so leave them off;
- a FlareSolverr pairing leaves directly, so don't pair them;
- per-indexer proxies you add in Prowlarr bypass the route.

Prowlarr's row says the same under **Prowlarr's route uses a SOCKS5 proxy**.

**Companions and the VPN interface.** **Settings → Crawler → VPN interface** limits crawling to one network interface, such as your VPN's (`wg0`). With it set, a companion follows it only where Lodestar runs it on its direct route. Each companion's row says which applies:

| The row says | What it means | What to do |
|---|---|---|
| **Follows your VPN interface.** | Lodestar [binds](glossary.md#bind-to-an-interface) qBittorrent to the interface before each start, and holds it while the interface is down. It sets qBittorrent's own setting, **Options → Advanced → Network interface**, so leave that as it is. | Nothing. |
| **Can't follow your VPN interface, so it isn't started.** | Prowlarr and FlareSolverr can't be bound to an interface. Lodestar won't start them outside it. | **Prowlarr:** give it a SOCKS5 route through your VPN with **Change route**, or leave it stopped. **FlareSolverr:** it can't take a SOCKS5 route. Leave it stopped, clear **VPN interface**, or run it behind gluetun in Docker ([section 8.3](#83-add-a-companion-with-docker-compose)). |
| **Doesn't follow your VPN interface: Lodestar doesn't run it.** | You run it, or it runs in its own container. Lodestar never changes its network settings. | Route it yourself: gluetun ([section 8.3](#83-add-a-companion-with-docker-compose)), or its own interface setting. |

Even when qBittorrent follows the interface, some of its traffic doesn't:

- **Name lookups.** qBittorrent asks your computer's usual [DNS server](glossary.md#dns-server), by your usual route. Your DNS provider can see which trackers it looks up.
- **qBittorrent's own requests.** Its [GeoIP](glossary.md#geoip) download (on by default), RSS feeds, torrents added by URL and search plugins don't follow the interface. Lodestar sends qBittorrent magnet links only, so its own downloads aren't affected. Lodestar leaves these qBittorrent settings as they are.
- **The address fallback.** If qBittorrent can't bind to the interface itself, it binds to the interface's address instead. Whether that traffic stays on the VPN then depends on how your system routes by address.

If you need all of qBittorrent's traffic inside the VPN, run it in Docker behind gluetun ([section 8.3](#83-add-a-companion-with-docker-compose)). There it has no other route out.

**Certificates on a VPN or proxy route.** Such a route goes through a SOCKS5 proxy, a VPN address or a [VPN interface](glossary.md#vpn-interface). On such a route, Lodestar checks each server's certificate itself. A certificate is what proves a site is the one you meant to reach.

- It trusts the certificate authorities (the companies that issue certificates) installed on your computer or in the container.
- It doesn't check whether a certificate was revoked (cancelled early by its issuer). A direct route uses your operating system's own check, which can.
- There is nothing to set.

On Windows, a source on such a route can fail to verify a site whose root certificate isn't in Windows' store yet. It then reports **the server's certificate isn't trusted**.

If every source on such a route reports it, search Lodestar's log for `integrations.tls_roots_`. The line counts the root certificates Lodestar found and kept; `integrations.tls_roots_degraded` means some couldn't be read or used, or none is usable.

> [!WARNING]
> Don't open the site in a browser on this computer outside the VPN to fix it. That visit leaves your normal network, which is what the route is there to prevent. Add the root certificate with the steps below instead.

To add the root certificate without contacting the site:

1. Select **Start**, type `cmd`, right-click **Command Prompt** and select **Run as administrator**. Windows asks whether to let it make changes to your device: select **Yes**.
2. Go to your Downloads folder, so the files below land where you can find them. In that Command Prompt, paste:

   ```bat
   cd /d "%USERPROFILE%\Downloads"
   ```
3. Download Microsoft's list of root certificates. This contacts Windows Update, not the site. In the same Command Prompt, paste:

   ```bat
   certutil -generateSSTFromWU roots.sst
   ```
4. Open your Downloads folder and double-click `roots.sst`. Find the root certificate the site's operator names, right-click it, select **All Tasks** > **Export**, and save it in your Downloads folder as `root.cer`.
5. Add only that certificate to **Trusted Root Certification Authorities**. In the same Command Prompt, paste:

   ```bat
   certutil -addstore Root root.cer
   ```

   **Result:** `certutil` reports that the certificate was added.
6. Restart Lodestar. It reads the root certificates once, when it starts.

   **Result:** after the restart, try the source again; it connects.

To undo step 5, run `certutil -delstore Root "<name>"` with the certificate's name. On Docker, update the Lodestar image instead.

**Passwords and keys.** A companion Lodestar installed has a generated password or key. To see it, select **Passwords and keys** on the row, then **Show**, enter **Your Lodestar password** and select **Show it**. Lodestar asks every time and never remembers it. The value stays until you select **Hide**.

**Make a new one** replaces it at once, so anything using the old one needs the new one. Treat it like a password. A password you pasted yourself is never shown back.

**Prowlarr's login.** The Prowlarr Lodestar installed always asks for a login, on this computer too. A Prowlarr you run yourself isn't covered: Lodestar never changes its login. The row in **Settings → Companions** says who to sign in as:

- `lodestar`, with the password under **Passwords and keys**; or
- the login you made in Prowlarr yourself.

If Lodestar had to turn the login on, the row says what changed and why. If you change this setting in Prowlarr, or the password of `lodestar`, it goes back within a few minutes.

To use a login of your own, change both its user name and its password in Prowlarr. If you change only the user name, the password stays the one under **Passwords and keys**. Apps that use Prowlarr's API key keep working.

If you've lost the password of your own login, select **Login setting** on the row, then **Use Lodestar's login instead**, and confirm. Your login stops working, and you sign in as `lodestar` from then on. The row has this button only while Prowlarr uses a login of yours.

If Prowlarr doesn't start because it refuses one of its own settings, its row says so. For a setting kept in Prowlarr's file, the row gives the file and the line to delete. Deleting it puts that setting back to normal and changes nothing else.

If the file itself is damaged, the row says how to rename it, and Prowlarr then starts with a new one. If you had connected Prowlarr to Postgres, copy those lines from the old file into the new one. On Windows, open both files with Notepad, started with **Run as administrator**, and never open their folder in File Explorer.

## 8.7 Add a companion you already run
<!-- index: Companions you already run; Look for companions; Remove address; hand-over; guided; temporary password -->

Use this for a qBittorrent you started yourself (section 8.3, 8.4 or the Windows installer), or one you run on another computer. The app records where it is and checks every 30 seconds whether something answers there.

> [!IMPORTANT]
> Today only qBittorrent can be added here. Prowlarr and gluetun answer **This can't be done yet.** **(planned)**. To use Prowlarr, [add it as a source](#connect-your-own-prowlarr-or-jackett) instead ([Chapter 7](07-connect-other-apps.md) covers the other direction).

1. Open **Settings → Companions** and scroll to **Companions you already run**.
2. Select **Look for companions**.
   **Result:** Lodestar lists each companion it found, such as **Found qBittorrent**, or **None found.**
3. Select **Add qBittorrent** next to the one you want.
   If nothing was found, or the companion is on another computer, choose it under **Companion** instead, type its **Address**, such as `http://192.168.1.20:8080`, and select **Add**. Lodestar adds it only if something there answers as that program would.
   **Result:** The companion's row shows its **Address**, and below it what Lodestar sees there.

<img src="images/companions/companions-added.png" alt="Settings, Companions: the qBittorrent row, outlined, shows Not installed by Lodestar, the address http://192.168.1.20:8080, the line Something there answers as qBittorrent would, and the button Remove address. The form for another address is below it.">

*Figure 8.2: The row of a qBittorrent you run yourself, once its address is added. The address is an example.*

| The row says | What to do |
|---|---|
| **Not checked yet.** | Wait a few seconds. |
| **Something there answers as qBittorrent would.** | Nothing. |
| **Something answers there, but not as qBittorrent does.** | The program may be stopped behind a [reverse proxy](glossary.md#tls-reverse-proxy), or another one uses that port now. Check that the program is running, and the address and the port. |
| **Lodestar can't reach it there.** | Check that the program is running, and the address and the port. With an `https://` address, check its certificate too: Lodestar refuses one it can't trust. |

After a program stops, it can take about two minutes until the row says so. The checks never sign in. An answer doesn't prove which program it is, so Lodestar changes nothing because of one. To download with it, add it in **Settings → Integrations** too.

To take an address out again, select **Remove address** on the row and confirm. Lodestar stops checking it and deletes the address, and any password saved for it. The program itself keeps running. An entry for it in **Settings → Integrations** stays too. To use another address, add the companion again with the new one.

On Windows, the qBittorrent row also has **Passwords and keys**. Open it, paste the password you set in qBittorrent under **Temporary password for qBittorrent**, and select **Save**. The message **Saved. It isn't shown again.** appears, and Lodestar keeps the password sealed. The password field appears only for qBittorrent on Windows. Replacing it with a random one is not in the app yet **(planned)**.

> [!WARNING]
> Only add an address you trust. Lodestar refuses addresses it can't use safely, with **That address can't be used.**

If Lodestar installed qBittorrent for you, you don't need this section. Lodestar says **Lodestar installed this one itself, so this isn't needed.**

### Connect your own Prowlarr or Jackett
<!-- index: Prowlarr; Jackett; indexer manager; API key, of Prowlarr or Jackett -->

1. In **Settings → Sources**, open the row **Prowlarr / Jackett** and select **Settings…**. Enter its **Address**, such as `http://192.168.1.20:9696`, choose the **Indexer manager** and enter your Lodestar password. Then select **Save settings**.
2. On the same row, turn on **Use this source**. Read what the dialog says, then enter the API key and your Lodestar password. Select **Save and turn on**.
   In Prowlarr, the key is under **Settings → General**. In Jackett, it's at the top of the dashboard.
3. Restart Lodestar.
   **Result:** The row says **Running**.

**On the same computer.** Prowlarr's own Windows service and its Linux instructions run Prowlarr under an account of its own. Lodestar sends the API key there only once you approve that account. Until then, the source's row says that another account is listening on its address, and nothing is sent.

1. In **Settings → Sources**, on the source's row, select **See who runs it**.
   **Result:** Lodestar names the account and the port, such as `prowlarr` on port `9696`.
2. Check that this is the account you run Prowlarr or Jackett under. If you don't know the account, don't approve it: find out which program uses that port first.
3. Tick **I run this app under …**, enter **Your Lodestar password** and select **Approve**.
   **Result:** The row names the account you approved and says **Lodestar tries again within 15 minutes.**
4. After 15 minutes, open **Settings → Sources** again.
   **Result:** The message is gone once Lodestar gets through.

On Windows, Lodestar sometimes can't read the account and names the program instead. That approval lasts until the program restarts.

The approval is for that one account on that one port. It ends when you save another port in the source's address. To take it back yourself, open the source's row and select **Remove approval**.


## 8.8 Fix a problem
<!-- index: companion not detected; credentials refused; port in use; Needs setup; Set up chip -->

A source that needs a companion that isn't there shows **Needs qBittorrent** with **Set up** under **Settings → Sources**, instead of failing. Select **Set up** to open the install dialog in place. If the companion is installed but silent, the source shows **qBittorrent isn't responding**; open **Settings → Companions** and select **Restart**.

| Problem | What to do |
|---|---|
| **None found.** after **Look for companions** | The companion may not be on its usual port or may be on another computer. Behind a gluetun you set up yourself, the companion's own name doesn't answer, so type gluetun's address, such as `http://gluetun:8080`. Behind a gluetun from Lodestar's own file, the companion's name works. Choose it under **Companion**, type its **Address**, and select **Add**. In Docker, check that Lodestar and the companion share a network: Lodestar finds a container by its name on Docker's network. |
| **That program didn't answer there.** | The address or port is wrong, or the program isn't running. Check that the program is running and that its web interface is on. In a container, the address works only inside the Docker network, so you can't test it from your browser unless you publish its port on your LAN (section 8.3). |
| **The companion didn't answer.** | The program is stopped or still starting. Wait a minute, then try again. |
| **The companion refused the saved password.** | The password changed outside Lodestar. Reset the password in the companion, then add it again with section 8.7. |
| **That password isn't right.** | You typed the wrong **Your Lodestar password** for **Show**. That is your Lodestar admin password, not the companion's. |
| **Too many tries. Wait a few minutes and try again.** | Lodestar limits how often you can try a password. Wait, then try again. |
| **This can't be done yet.** | Only qBittorrent can be added under **Companions you already run** today. |
| **Lodestar is using a download client you set up yourself.** | You already added a download client by hand. Remove it in **Settings → Integrations**, then install qBittorrent from Lodestar again. |
| A port is already in use | A companion Lodestar installed always uses its usual port on this computer, `8080` or `9696`, and can't be moved. Find the other program, stop it or move it, then select **Restart**. On Windows run `netstat -ano \| findstr :8080`. On Linux run `ss -ltnp`. |
| **This companion isn't available to install yet.** | This version of Lodestar has no checked download for it here. Lodestar works without FlareSolverr. gluetun runs only as a container (section 8.3 or 8.4). |
| **Lodestar is running in a container, so it can't install this program itself.** | Run the companion as its own container (section 8.3 or 8.4). |
| **This program isn't available for this computer.** | There's no build for your system. Install it yourself and use section 8.7. |
| **The sandbox on this computer is now lower than the level this companion was installed with, …** | Its sandbox level dropped. Find out why first, then accept the lower level only if you're sure. See [When the sandbox level drops](#when-the-sandbox-level-drops). |
| **Confirm that you understand this program could read Lodestar's data, then try again.** | The sandbox is off on this computer. Tick the box in the install dialog, or add `--accept-unsandboxed` in the terminal. Better, install the companion yourself under another account (section 8.7). |
| **qBittorrent isn't running because Lodestar couldn't confirm its settings.** | Select **Restart**. If it happens again, close any other program that uses its port, and look at **Logs**. |
| **Lodestar stopped Prowlarr because its web page opened without a login.** | Select **Restart**. If it happens again, please report it. |
| **Lodestar has no API key for Prowlarr, so it didn't start it.** | Under **Passwords and keys**, make a new API key. Prowlarr then starts. |
| **Something else is changing this companion. Try again in a minute.** | An install or restart is running. Wait for it to finish. |
| **Another account on this computer, or a companion Lodestar runs, is listening on this source's address, …** (**Settings → Sources**) | Prowlarr or Jackett runs under its own account, and Lodestar sends its key there only once you approve it. See [Connect your own Prowlarr or Jackett](#connect-your-own-prowlarr-or-jackett). |
| **The Prowlarr source uses your own Prowlarr.** | Keep using your own Prowlarr. Lodestar never replaces it with its own. |
| **Enter a downloads folder.** | qBittorrent needs one the first time Lodestar installs it. Type the full path of an existing folder, such as `/srv/downloads`. |
| **Enter a full path like /srv/downloads, …** | Use only letters, digits, spaces, `-`, `_` and `.`. A system folder such as `/etc` or `/opt`, a home folder itself such as `/home/alex`, a folder that holds it, or a hidden folder in it such as `/home/alex/.config` can't be used, wherever your home folder is. An ordinary folder inside your home folder, such as `/home/alex/Downloads`, can. Not with Lodestar's Linux service, though, which can't see `/home` at all: see the note in section 8.5. A folder directly in `/mnt`, such as `/mnt/downloads`, can't: use one more level, such as `/mnt/disk1/downloads`. |
| **Lodestar can't write to that folder.** | With the Linux service, no change of permissions helps: see the note in section 8.5. Otherwise, give the account Lodestar runs under write access to the folder. |
| **Lodestar can't see that folder. Check the path, …** | Check the spelling, and create the folder if it isn't there. If it exists, the account Lodestar runs under may not open it. Lodestar's Linux service can't see anything under `/home`: see the note in section 8.5. |
| **Programs can't run from the folder Lodestar installs companions in, …** | Nothing was downloaded. With the Linux service, install the [service file from the same download](#service-file). Otherwise, the disk with Lodestar's data is mounted with `noexec`: mount it without that option. Then try again. |
| **That folder is inside Lodestar's data folder or contains it.** | Choose a folder that has nothing to do with Lodestar's data folder, such as `/srv/downloads`. Downloads there could fill the disk Lodestar's database is on. |
| **That folder is inside qBittorrent's own folder, which removing it deletes.** | Choose a folder outside `companions/qbittorrent`, so removing qBittorrent can't delete your downloads. |
| **What you confirmed no longer matches what's on offer.** | Nothing was changed. Open the install dialog again to see the new details. |
| **Lodestar couldn't save this companion's settings in Integrations or Sources.** | Check **Settings → Integrations** (qBittorrent) or **Settings → Sources → Prowlarr** (Prowlarr), then try again. |

> [!TIP]
> If a companion keeps stopping, select **Logs** on its row. If you share the output, check it first: the log shows only what the companion printed, with passwords removed.

## 8.9 Check your understanding

1. Why does Lodestar show you a Compose service instead of starting the container itself?
2. You want to reach qBittorrent's web page while you're away from home. Should you forward its port on your router?
3. Which companion do you recommend as a download client, and why do you confirm each install?
4. **Look for companions** says **None found.** while qBittorrent is running on another computer. What do you do?

> [!TIP]
> **Key takeaways**
> - A companion is a separate program. Start with qBittorrent as your download client.
> - Four rules hold everywhere: no Docker socket, internal-network ports, VPN through gluetun, and a web page that never leaves your LAN.
> - On Docker and Unraid, Lodestar shows the file and you apply it. On Windows and Linux it installs, starts and watches the companion once you confirm.
> - Lodestar looks only at the usual ports, container names and the addresses you type. You fill in VPN settings, folders and indexers.
> - Passwords are random and shown only after you re-enter your Lodestar password.
> - Lodestar shows each companion's sandbox level before you install it. If its level later drops, Lodestar doesn't start it until you accept the lower level.

<!-- nav:start -->
---

[← Chapter 7: Connect other apps](07-connect-other-apps.md) · [Contents](README.md#contents) · [Chapter 9: Add workers →](09-add-workers.md)
<!-- nav:end -->
