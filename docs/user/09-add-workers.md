# Chapter 9: Add workers

This chapter adds a second computer that crawls for your Lodestar, on Docker, Unraid, Linux or Windows. **Workers come with Lodestar 1.0.** v0.6.1 leaves them out, so nothing in this chapter works there.

> [!NOTE]
> **What you will learn**
> - Say what a [worker](glossary.md#worker) is, and when a second one helps.
> - Keep the [cluster port](glossary.md#cluster-port) private, and say what a [join token](glossary.md#join-token) allows.
> - Add a worker with Docker, on Unraid, on Linux, or with the Windows installer.
> - Read the Workers screen and the status pill.
> - Remove or replace a worker, and fix the usual problems.

## 9.1 Know what a worker is and when it helps
<!-- index: worker; coordinator; main Lodestar; different network; DHT coverage -->

> [!IMPORTANT]
> **Comes with 1.0.** v0.6.1 has no **Settings → Workers** screen, and `lodestar worker` refuses to run. Both the main Lodestar and the worker need 1.0, and the two must run the same cluster protocol (section 9.9).

A worker is a second computer that crawls for your Lodestar and sends what it finds back. The Lodestar that keeps your library is the **[coordinator](glossary.md#coordinator)**. This guide calls it the main Lodestar.

A worker has no web page, no database and no search index. It runs the same `lodestar` program in worker mode. It **dials out** to the main Lodestar, so it needs no open port for the cluster. Its own [DHT](glossary.md#dht) port is separate, and forwarding it is optional.

**When a worker helps.** A worker adds the most when it sits on a **different network**: another internet connection, another router or another [VPN](glossary.md#vpn) exit. Each public address sees a different part of the DHT, so each new address widens what Lodestar can find.

> [!NOTE]
> **A second worker on the same network adds little.** Workers on one home router share its public address and its connection table. They add processing power and sockets, but not reach. Put your second worker at a friend's house, at work (where it is allowed), on a [VPS](glossary.md#vps) or behind a different VPN exit.

The returns also shrink: after a handful of addresses, new ones add less. **Insights** shows what each worker adds (section 9.7), so you can tell when another one stops paying off.

**What a worker shows to others.** A worker crawls from its own network's public address, so [DHT](glossary.md#dht) peers see that address. Get the agreement of whoever owns that network.

The main Lodestar's VPN doesn't cover a worker, and neither does its **[VPN interface](glossary.md#vpn-interface)** setting. To hide a worker's address, put that computer behind a VPN of its own, as [section 3.3](03-keep-lodestar-safe.md#33-use-a-vpn-optional) describes for the main Lodestar.

Outside Docker, you can also hold a worker to its own VPN's [network interface](glossary.md#network-interface). While that interface is down, the worker stops crawling and never falls back to the normal route. Its connection to the main Lodestar keeps the usual route. Follow [Hold a worker to its VPN](#hold-a-worker-to-its-vpn) when you add it.

## 9.2 Keep the cluster port private
<!-- index: cluster port; 8091; overlay network; Tailscale; WireGuard; join token -->

Workers connect to one port on the main Lodestar: the **cluster port**, `8091/tcp`. Everything else about workers depends on keeping that port private.

> [!WARNING]
> **Never forward `8091` on your router.** With Docker or Compose, never publish it without an address either. Unraid's template can't take an address, so section 9.3 gives its safe use. The cluster port is for your own workers only. Open to the internet, it lets anyone try to join your cluster.
>
> If you already did, act in this order. First remove the forward. Then open **Settings → Workers** and revoke any worker you don't recognise: workers that are turned off can't be revoked. Last, if you want workers off, set `enabled = false` under `[cluster]` and restart.

**Recommended: connect over a private overlay network.** An [overlay network](glossary.md#overlay-network) is a private network that runs over the internet and links only your own computers. Tailscale and WireGuard are two common ones.

The main Lodestar and each worker join the overlay. The worker uses the main Lodestar's overlay address, such as `https://100.64.0.10:8091`. Only devices on your overlay can reach the port, so keep other people's devices off it. No router changes are needed. A worker on your home network can use the main Lodestar's LAN address instead.

```mermaid
flowchart LR
    W1[Worker at the cabin] -->|private overlay| C[Main Lodestar<br/>cluster port 8091]
    W2[Worker on a VPS] -->|private overlay| C
    W3[Worker at home] -->|home network| C
    I[Internet] -. blocked .-> C
```

*Diagram: workers reach the main Lodestar's cluster port over a private overlay or your home network. The internet never does.*

In words: each worker opens one connection to the main Lodestar. That connection uses encryption and checks both sides' certificates. Your router forwards nothing to the cluster port.

**The join token.** To add a worker you make a **join token** on the main Lodestar. It is the one-time key that lets a new computer in.

- **What it grants:** the right to join as one named worker. Once joined, the worker keeps its own certificate, and the token is spent.
- **It works once,** and it **expires after 15 minutes.** You make it for one name, so it can't enroll anything else.
- **Making one asks for your admin password,** because a token lets a computer into your cluster.
- **Lodestar shows it once.** Close the dialog and it's gone. Make a new one if you need it again.
- **Keep it private** until the worker has joined. Don't paste it into a chat or a ticket. Never put it in a file you share.
- **To cancel an unused token,** let it expire. To remove a worker that already joined, revoke it (section 9.8).

A worker receives only the data it needs:

- a record of which torrents you already have;
- a copy of your content filters, with your own rules;
- its assignments and its leases.

Sources never run on a worker, so it gets none of their logins. It can't read your database, search or the web page. Your own filter rules can say something about you, and so can the record of your torrents. So run workers only with people you trust.

## 9.3 Turn on workers and publish the cluster port
<!-- index: enabled; [cluster]; config.toml; Cluster (TCP); listen; Windows Firewall rule -->

Workers are off until you turn them on in a file: no screen has a switch for it. The main Lodestar then opens the cluster port and creates the keys it needs for workers.

**Step 1: find `config.toml`.** It lives in the main Lodestar's data folder:

| How you run Lodestar | Where `config.toml` is |
|---|---|
| Unraid | `/mnt/cache/appdata/lodestar/config.toml`, or the **Data** path you chose in the template |
| Docker Compose | Inside the data volume, which is `/data` in the [container](glossary.md#container) (see below) |
| Linux service | `/var/lib/lodestar/config.toml` |
| Windows | `C:\ProgramData\Lodestar\config.toml`; open your editor as an administrator |

The file may not exist yet. Create it. Lodestar must be able to read it.

**On Unraid,** open the terminal (the **>_** icon) and add the lines in one step. Change the path if your **Data** path differs:

```bash
printf '\n[cluster]\nenabled = true\n' >> /mnt/cache/appdata/lodestar/config.toml
```

If `config.toml` already has a `[cluster]` section, edit it instead. **On Windows,** save the file as `config.toml`, not `config.toml.txt`. Notepad adds `.txt` unless you set **Save as type** to **All files**.

**With Docker Compose,** the data is in a Docker volume, and the image has no shell or editor. Use a small throwaway container to add the lines. In a terminal on the main Lodestar's computer, find the volume's name, then add the lines to it:

```bash
docker volume ls
docker run --rm -v <volume>:/data alpine sh -c 'printf "[cluster]\nenabled = true\n" >> /data/config.toml && chmod 644 /data/config.toml'
```

Replace `<volume>` with the volume from the first command, such as `lodestar_lodestar-data`. If `config.toml` already has a `[cluster]` section, edit it by hand instead of adding a second one.

**Step 2: add these lines,** or set `enabled` in a `[cluster]` section that exists already:

```toml
[cluster]
enabled = true
```

**Step 3: restart Lodestar.**
**Result:** **Settings → Workers** now shows **Add worker**. Before this, it says **Workers are off** and repeats the instruction.

The port is `8091` unless you set another one. To change it, add `listen = "0.0.0.0:9091"` under `[cluster]`, with your port in place of `9091`. With Docker or Unraid, change the [port mapping](glossary.md#port-mapping) to match. Lodestar listens on every address of the computer by default, so the next step decides who can reach it.

**With Docker Compose,** open the main `docker-compose.yml`. Uncomment the `8091` line and put your home-network or overlay address in front, such as `- "192.168.1.20:8091:8091/tcp"`. Then run `docker compose up -d`.

> [!WARNING]
> **Always put an address in front of the port.** A line such as `"8091:8091"` makes Docker open it on every network. `ufw` and `firewalld` don't filter ports Docker publishes. Use your LAN or overlay address.

**On Unraid,** edit the main Lodestar container and set **Cluster (TCP)** (an advanced field) to `8091`. Then restart it. The template's port field takes no address, so Unraid opens the port on all of the server's networks. That is safe only if nothing forwards it: check that your router has no rule for `8091`.

**On Linux without Docker,** the port is open on the computer's addresses as soon as workers are on. Use your firewall to allow `8091/tcp` from your private network only. With `ufw`, run this in a terminal on the main Lodestar's computer. Replace `192.168.1.0/24` with your network (Tailscale uses `100.64.0.0/10`):

```bash
sudo ufw allow from 192.168.1.0/24 to any port 8091 proto tcp
```

This assumes `ufw` denies other incoming traffic, which is its default. To undo it, run `sudo ufw delete allow from 192.168.1.0/24 to any port 8091 proto tcp`.

**On Windows,** the installer adds no firewall rule for `8091`, so Windows Firewall blocks it until you add one. Open an [elevated PowerShell](glossary.md#elevated-powershell) on the main Lodestar's PC. To allow it on private networks only, run this in that PowerShell:

```powershell
New-NetFirewallRule -DisplayName "Lodestar cluster (8091/tcp)" -Direction Inbound -Protocol TCP -LocalPort 8091 -Profile Private -Action Allow
```

**Result:** the command prints the new rule. Windows may count a WireGuard or Tailscale tunnel as a **Public** network, which `-Profile Private` blocks. If workers can't connect over the tunnel, replace `-Profile Private` with `-Profile Any` and add `-RemoteAddress 100.64.0.0/10` (Tailscale) or your tunnel's range, so only the tunnel can reach the port. To undo it, run `Remove-NetFirewallRule -DisplayName "Lodestar cluster (8091/tcp)"`.

## 9.4 Add a worker with Docker or Unraid
<!-- index: Lodestar-worker template; compose.worker.yml; LODESTAR_JOIN; LODESTAR_TOKEN; docker run; State path -->

The worker runs from the same image as Lodestar, started with `worker`. It joins the first time it starts, then keeps its own certificate in `/data`.

First make the token:

1. On the main Lodestar, open **Settings → Workers** and select **Add worker**.
2. Type a **Worker name**: 1 to 63 lowercase letters, digits and hyphens, not starting or ending with a hyphen, such as `cabin`.
3. Type **Your admin password** and select **Create join token**.
   **Result:** The dialog shows **Join token** and **Server address**, with **Copy** beside each. It warns that the token is shown only now.
4. Under **How the worker runs**, choose **Docker**, **Compose** or **Unraid**. The box shows the command or settings for that choice.

<img src="images/workers/workers-add.png" alt="The Add a worker dialog after the token is made. The Docker choice is selected and shows a docker run command, then Join token with an example value and Server address.">

*Figure 9.1: The Add a worker dialog with Docker selected. The token is an example, not a real one.*

> [!IMPORTANT]
> **Use a version with workers.** Workers come with 1.0. The install steps in chapters 2 and 4 name v0.6.1, which leaves them out.

> [!TIP]
> **Recommended:** copy the address and token into the settings below. With Compose, use the file below and ignore the token line in the dialog's **Compose** box, so the token isn't written in a file.

### Add a worker with Docker

In a terminal on the worker computer, run this. Replace `<address>` with the **Server address** and `<token>` with the token. The box in the dialog already has them filled in. The token is spent once the worker joins, so a copy left in your shell history can't be used again.

```bash
docker run -d --name lodestar-cabin --restart unless-stopped \
  -p 6882:6881/udp \
  -e LODESTAR_JOIN='<address>' -e LODESTAR_TOKEN='<token>' \
  -v lodestar-cabin:/data ghcr.io/dvortsis/lodestar-v2:latest worker
```

- `-p 6882:6881/udp` publishes the worker's DHT port, which is [UDP](glossary.md#udp). Host port `6882` lets it run beside a main Lodestar that uses `6881`.
- `-v lodestar-cabin:/data` keeps the worker's certificate and its [spool](glossary.md#spool). Use a volume of its own, never the main Lodestar's data.
- `worker` at the end starts worker mode. Without it, the image starts a main Lodestar.

For a second worker on the same computer, make a new token. Use another name after both `--name` and `-v`, and another host port, such as `6883:6881/udp`.

**Result:** the container starts, joins and keeps running. On the main Lodestar, the dialog changes to **`cabin` has joined.**

**Then remove the token.** It is spent. A token left in the container's settings stays readable in `docker inspect`, and the worker warns about it at every start. Remove the container, then run the same command again without the `-e LODESTAR_TOKEN=…` part. Keep the volume: the worker's certificate is in it. To remove the container, run this in a terminal on the worker computer:

```bash
docker rm -f lodestar-cabin
```

### Add a worker with Docker Compose

1. On the worker computer, download `packaging/docker/compose.worker.yml` from the Lodestar repository (the `main` branch), in a terminal on the worker computer:

   ```bash
   curl -fsSLO https://raw.githubusercontent.com/dvortsis/lodestar-v2/main/packaging/docker/compose.worker.yml
   ```

   Then open it in a text editor.
2. Set `LODESTAR_JOIN` to the **Server address**. In a terminal in the same folder, start the worker with the token in your shell, not in the file:

   ```bash
   LODESTAR_TOKEN=<token> docker compose -f compose.worker.yml up -d
   ```

3. Read the worker's log. When it says it has joined, run this in the same terminal to start it without the token:

   ```bash
   docker compose -f compose.worker.yml up -d
   ```

To read the log, run `docker compose -f compose.worker.yml logs -f` in the same folder. The line to look for says it joined as a worker with your name.

The file turns off Docker's health check, because a worker has no web page for it to ask. It also gives the worker 60 seconds to stop, so it can save its spool.

### Add a worker on Unraid

1. On the worker's Unraid server, add the **Lodestar-worker** template the way [section 2.1](02-install-lodestar-on-unraid-and-docker.md#21-install-with-the-unraid-template) adds Lodestar's. Use the template from the repository's `main` branch, and keep its **Repository** at `ghcr.io/dvortsis/lodestar-v2:latest`. In the Unraid terminal, run:

   ```bash
   wget -O /boot/config/plugins/dockerMan/templates-user/lodestar-worker.xml https://github.com/dvortsis/lodestar-v2/raw/main/packaging/unraid/lodestar-worker.xml
   ```
2. Set **Join address** to the **Server address** from the dialog, such as `https://192.168.1.10:8091`.
3. Paste the token into **Join token**.
4. Leave **State path** at `/mnt/cache/appdata/lodestar-worker`, on the [cache pool](glossary.md#cache-pool), not `/mnt/user`.
5. Leave **DHT (UDP)** at `6882`. Forwarding it on your router is optional. It gives better reach, and DHT peers see this network's IP either way.
6. Select **Apply**.
   **Result:** the container starts and joins. The main Lodestar's dialog says **`cabin` has joined.**
7. **Clear the token.** Edit the container, empty **Join token**, and select **Apply**. The worker keeps its own certificate. A token left in the field is ignored, with a warning in the log.

> [!NOTE]
> **Worked example**
> Your main Lodestar runs on Unraid at home. A friend has a small Linux box on another internet connection. You both install Tailscale. On the main Lodestar you set `enabled = true`, publish `8091` and check your router forwards nothing to it, and make a token named `cabin`. Your friend runs the `docker run` line with that address and token, then removes the token. The status pill on your side soon shows `1 worker`.

## 9.5 Add a worker on Linux
<!-- index: lodestar worker; --join; --token-file; --data; Linux worker -->

You run the worker program by hand. Lodestar doesn't ship a service file for a worker, so make your own `systemd` unit if you want it to start at boot.

1. Download a release that has workers, 1.0 or later. Verify it as in [section 4.2](04-install-on-windows-and-linux.md#42-check-the-download-before-you-run-it). Extract it. In a terminal in the extracted folder, install only the program:

   ```bash
   sudo install -m 0755 lodestar /usr/local/bin/lodestar
   ```

   Don't install or start `lodestar.service`. That is the main Lodestar's service.
2. On the main Lodestar, make a join token with **Add worker** and choose **Command line**.
3. In a terminal on the worker, run the command from the dialog, with `--data` added. Replace `<address>` with your address:

   ```bash
   ( read -rs -p 'Join token: ' LODESTAR_JOIN_TOKEN && echo && \
     printf '%s\n' "$LODESTAR_JOIN_TOKEN" | lodestar worker --data "$HOME/lodestar-worker" --join '<address>' --token-file - )
   ```

4. Paste the token when it asks **Join token:**. You see nothing as you paste.
   **Result:** the worker joins, saves its certificate and keeps running. The main Lodestar's dialog says **`cabin` has joined.**

The token goes in through standard input, never on the command line. Anything on a command line is visible to every user of the computer and stays in your shell history. For that reason, `lodestar worker` has no `--token` option.

Start it again later with `lodestar worker --data "$HOME/lodestar-worker"`. It reads the saved certificate and needs no token.

If a main Lodestar or another program on this computer already uses UDP `6881`, give the worker another port. Put `LODESTAR_DHT_PORT=6882` and a space in front of `lodestar worker`, each time you start it.

Give `--data` every time. Without it, the worker uses `$LODESTAR_DATA_DIR`, or a `data` folder in the folder you ran it from, and says it hasn't joined. Choose a folder of its own. The worker refuses a folder that holds a main Lodestar's database.

To stop the worker cleanly, press `Ctrl+C`. It hands its current work back to the main Lodestar first. If the main Lodestar can't be reached, the worker keeps what it had fetched and sends it at the next start.

## 9.6 Add a worker on Windows
<!-- index: Join an existing Lodestar as a worker; installer wizard; Windows worker -->

The Windows installer has a worker mode. Choose it on the computer that will crawl.

1. Make a token on the main Lodestar with **Add worker**, and choose **Windows**. Keep the dialog open.
2. Run the Lodestar installer on the worker PC, as in [section 4.4](04-install-on-windows-and-linux.md#44-install-on-windows). Use the wizard.
3. On the page **How will this PC use Lodestar?**, choose **Join an existing Lodestar as a worker**.
4. On the **Join an existing Lodestar** page, type the main Lodestar's address. Use its cluster port, such as `https://192.168.1.10:8091`. Paste the token into **Join token:**.
5. Finish the wizard.
   **Result:** setup joins, saves the worker's certificate and starts the Lodestar service in worker mode. The main Lodestar's dialog says **`cabin` has joined.**

Setup uses the token once and then deletes it. It isn't saved on the PC, and it isn't shown in setup's log.

- **A silent install can't join.** The installer stops with a message if you run it with `/qn`, `/qb` or `/passive` in worker mode. A silent install would put the token on the command line.
- **A worker has no web page and no Start-menu shortcut.** Check it on the main Lodestar's **Settings → Workers**.
- **Repair and updates keep it a worker,** and never ask for a token again.
- **If joining fails,** setup is undone and tells you why. Make a new token and try again. Setup keeps a log, `join-worker.log`, in a `lodestar-join-<id>` folder under `C:\Windows\Temp`. Only administrators can open it.
- **If setup says the data folder already belongs to a worker,** or to a main Lodestar, the PC ran Lodestar before. Remove the worker on the main Lodestar if it is listed there. Back up `C:\ProgramData\Lodestar` if its library matters to you. Delete it as an administrator, then run setup again.

To move a worker to another main Lodestar, remove it in **Settings → Workers**, uninstall it with `REMOVE_DATA=1` as in [section 4.4](04-install-on-windows-and-linux.md#44-install-on-windows), and install it again.

### Hold a worker to its VPN

Do this for a worker on Linux or Windows, outside Docker, that must crawl only through its VPN. The setting goes into the worker's own `config.toml`.

**On Linux,** you need Linux 5.7 or later (`uname -r` shows yours). Write the file before the worker joins, so it never crawls without it:

1. Connect the VPN. Find the interface's name with `ip -brief link`. A WireGuard tunnel is usually `wg0`.
2. Make the worker's folder and the file. In a terminal on the worker's computer, run this with your interface's name:

   ```bash
   mkdir -m 700 "$HOME/lodestar-worker"
   printf '[dht]\ninterface = "wg0"\n' > "$HOME/lodestar-worker/config.toml"
   ```
3. Join the worker as in section 9.5, with the same folder after `--data`.

You can give `--interface wg0` in the command instead. But then forgetting it once lets the worker crawl outside the VPN, so the file is safer.

**On Windows,** the installer refuses a data folder that already holds a file, so the setting can only follow the install. The worker starts as soon as setup ends. Until step 5, only your VPN app keeps its traffic inside the VPN:

1. Connect the VPN, and turn on the **kill switch** in its app. It blocks traffic outside the VPN. If your app has none, use Docker behind a VPN container instead ([section 3.3](03-keep-lodestar-safe.md#route-a-run-lodestar-through-gluetun-or-another-vpn-container)).
2. [Check the two Windows settings](03-keep-lodestar-safe.md#on-windows-check-weak-host-send-and-forwarding-first), and [find the VPN adapter's name](03-keep-lodestar-safe.md#set-the-vpn-interface).
3. Install the worker as in section 9.6. As soon as setup ends, open an [elevated PowerShell](glossary.md#elevated-powershell) and run `Stop-Service Lodestar`.
4. In the same PowerShell, run `notepad C:\ProgramData\Lodestar\config.toml`. Select **Yes** if Notepad asks to create the file. Add these lines, with your adapter's name, and save:

   ```toml
   [dht]
   interface = "<the VPN adapter's name>"
   ```
5. Run `Start-Service Lodestar`.

**Check it,** on both systems: disconnect the VPN. Within a minute, **Settings → Workers** on the main Lodestar shows **VPN down** for this worker. If it doesn't, the setting isn't in use: stop the worker and check the file. Then connect the VPN again.

## 9.7 Watch your workers
<!-- index: Settings, Workers; status pill; Online; Draining; Drained; VPN down; Paused; Offline; Quarantined; Fetch pool; CPU share; Memory limit; Clock off; Insights, By worker; Marginal gain -->

Open **Settings → Workers** on the main Lodestar. Each row shows whether a worker is healthy. Workers with problems come first.

<img src="images/workers/workers-list.png" alt="The Workers screen with three rows: cabin is Offline, garage is Online with Clock off, and office is Online. Each row shows where it crawls from, what it processes per minute, its spool and its leases.">

*Figure 9.2: Settings → Workers with three example workers.*

**What each status means.** Every status shows an icon and a word.

| Status | What it means | What to do |
|---|---|---|
| **Online** | Connected and working. | Nothing. |
| **Draining** | Handing its work back, then stopping. | Wait until it says **Drained**. **Resume** doesn't keep it running: it lets the worker work again once you start it. |
| **Drained** | You told it to [drain](glossary.md#drain), and it stopped. It stops again each time it starts. | To use it again, select **Resume**, then start it. |
| **Paused** | Holds its work and takes no new work. | Select **Resume** when ready. |
| **VPN down** | The VPN interface you gave the worker is down. It stays connected but crawls nothing. | Bring that computer's VPN back. The worker goes on by itself. |
| **Offline** | Not connected. It crawls nothing meanwhile. What it had already fetched waits in its **spool**, for up to a day, and is sent when it reconnects. | Check that the worker is running and can reach the cluster port (section 9.9). |
| **Quarantined** | You held it, or Lodestar did. It gets no work, and anything it sends is refused. | Select its name: the details say why. Release it only if you know why, and trust that computer and whoever runs it. |
| **Clock off** | Its clock is more than a minute away from the main Lodestar's. | Turn on automatic time (NTP) on that computer. |

**Select a worker's name** to open its details. They cover where it crawls from, its work per minute, CPU and memory use, spool, clock and leases. A [lease](glossary.md#lease) is the main Lodestar's grant of one torrent key to one worker. No two workers fetch the same one.

<img src="images/workers/workers-drawer.png" alt="The details of the worker garage: status Online and Clock off, a warning about its clock, its numbers, its action buttons, its budget and the Danger zone with Revoke and Purge.">

*Figure 9.3: A worker's details, with its actions, its own budget and the Danger zone.*

**The actions.** Pause stops new work and keeps what the worker holds. [Drain](glossary.md#drain) hands its work back and stops the worker. Resume ends either. A worker that is already draining still stops, so start it again. Quarantine holds a worker you don't trust, and releasing it asks for your password.

> [!NOTE]
> **With `docker run` or Compose, a drained worker starts again and again.** It drains and stops, and Docker starts it once more, because of `unless-stopped`. Select **Resume**, and it goes back to work within a few minutes. To keep it off, stop the container on that computer.
>
> **On Unraid, Windows and Linux, it stays stopped.** Select **Resume**, then start it. On Windows, run `Start-Service Lodestar` in an [elevated PowerShell](glossary.md#elevated-powershell). On Linux, run its start command again (section 9.5).
>
> A restart of the main Lodestar ends a drain too. A pause stays.

**The budget.** Each worker has its own limits, because it has its own connection and CPU. Set **Intensity** to **Low**, **Balanced** or **Aggressive**. Balanced is the default. Aggressive sends about five times as many DHT requests, which can overload some home routers. **Crawl the DHT** set to **Off** keeps the worker fetching and processing, but stops its own crawling.

The other fields are for a small computer. Leave them as they are unless you have a reason:

- **Fetch pool:** how many torrent keys the worker may hold at once.
- **CPU share:** in thousandths. 500 or less holds the worker to Balanced, and 250 or less to Low. Above 500 changes nothing.
- **Memory limit:** makes the fetch pool smaller to fit. A limit lower than the worker needs can't be kept. 0 means no limit.

Set a worker's intensity here, in the main Lodestar. The worker doesn't use the **Intensity** field of its Unraid template, or `LODESTAR_INTENSITY`.

**The status pill.** The pill at the top of every page shows the fleet after the searchable count. It gives how many workers are running, and how many are paused or offline. It also gives the torrents per hour the whole cluster stored in the last full hour. It shows only while the pill shows its count.

**Insights.** Open **Insights** and choose the **Discover** or **Fetch** stage. Each has a **By worker** table for this server and each worker. On **Discover** it shows **Granted**, **Rediscovered** and **Dropped**. On **Fetch** it shows **Committed**, **Lost** and **Marked private**.

The **Discover** stage also has **Marginal gain ≈**. It counts keys a worker found that no other worker claimed. A worker on a new network usually adds more. A worker with a near-zero gain adds little, and may be a candidate to remove.

## 9.8 Remove or replace a worker
<!-- index: Drain; Revoke; Purge; update a worker; replace a worker; leases; spool -->

Choose the gentlest action that does what you need.

| You want to | Use | What happens to its work |
|---|---|---|
| Stop it for a while | **Pause**, then **Resume** | It keeps what it holds and takes no more. |
| Stop it cleanly | **Drain** | It hands its work back, then stops. It must be online. To use it again, select **Resume**, then start it. |
| Remove it for good | **Revoke** | Its certificate stops working at once. The leases it holds go to your other workers. |
| Remove it and delete what it stored | **Purge data from this worker** | It is revoked, and every torrent it stored is deleted. This can't be undone. |

**Revoke a worker.**

1. Open **Settings → Workers** and select the worker's name.
2. Select **Revoke** under **Danger zone**.
   **Result:** a dialog reads **Revoke `cabin`?** It says the worker can't connect again, and how many leases go back to the others.
3. Select **Revoke `cabin`**.
   **Result:** the worker leaves the list. Its connection closes within a few seconds.

**Join a worker again.** Do this after a revoke, or when its certificate has expired. The worker still has its old certificate, so that goes first:

- **`docker run`:** run `docker rm -f lodestar-cabin`, then `docker volume rm lodestar-cabin`, with your worker's name.
- **Docker Compose:** in the folder with the file, run `docker compose -f compose.worker.yml down -v`.
- **Unraid:** stop the worker, then delete `/mnt/cache/appdata/lodestar-worker`. Never delete `/mnt/cache/appdata/lodestar`: that is your main Lodestar's library.
- **Linux:** use a new folder after `--data`, and a new token, as in section 9.5.
- **Windows:** uninstall it with `REMOVE_DATA=1` as in [section 4.4](04-install-on-windows-and-linux.md#44-install-on-windows). Then install it again with a new token (section 9.6).

With Docker, Compose or Unraid, then add it as in section 9.4, with a new token.

On Linux and Windows, a worker that was held to its VPN loses that setting with its old folder. Follow [Hold a worker to its VPN](#hold-a-worker-to-its-vpn) again as you add it.

> [!WARNING]
> **A revoked worker leaves the list, so you can't purge its data from here.** To delete what it stored, purge it instead. A purge revokes it too.

**Purge a worker's data.** Select **Purge data from this worker**. The dialog counts the torrents it stored, and asks for **Your admin password** every time. It then shows the progress. You can close it: the purge carries on, and **Settings → Jobs** shows it. The torrents come back only if another worker finds them again.

**Replace a worker.** Revoke the old one. Add the new one with a new name and a new token. Two workers can't share one data folder or one certificate. A second one that connects with the same credentials stops the first.

**Update a worker.** A worker never updates itself. Update the main Lodestar first, then each worker. Its certificate and name stay.

| How the worker runs | How to update it |
|---|---|
| `docker run` | Run `docker pull ghcr.io/dvortsis/lodestar-v2:latest`. Run `docker stop --time 60 lodestar-cabin`, so it can save its work, then `docker rm lodestar-cabin`. Run its command again without the token. Keep the volume. |
| Docker Compose | In the folder with the file, run `docker compose -f compose.worker.yml pull`, then `docker compose -f compose.worker.yml up -d`. |
| Unraid | Open **Docker**, select **Check for Updates**, then **apply update** on the worker. |
| Linux | Download and [check](04-install-on-windows-and-linux.md#42-check-the-download-before-you-run-it) the new release. Stop the worker, install the new `lodestar` program as in section 9.5, and start it again. |
| Windows | Download and [check](04-install-on-windows-and-linux.md#42-check-the-download-before-you-run-it) the new installer, and run it as in [section 4.4](04-install-on-windows-and-linux.md#44-install-on-windows). It keeps the PC a worker. |

> [!TIP]
> **Recommended:** drain a worker before you shut its computer down for long. It hands its work back, and nothing waits for the lease to expire. Select **Resume** before you start it again.

## 9.9 Fix a problem
<!-- index: join refused; worker offline; clock skew; version skew; protocol version; port in use; Workers are off; revoked worker -->

A worker prints its messages to its own log. With `docker run`, run `docker logs lodestar-<name>`. With Compose, run `docker compose -f compose.worker.yml logs`. On Unraid, open the container's log. On Linux, it prints in the terminal. On Windows, open `C:\Windows\Temp\lodestar-service.log` as an administrator for the reason it stopped, and `C:\ProgramData\Lodestar\logs\lodestar.log` for the rest.

| Problem | What to do |
|---|---|
| **Workers are off** on the Workers screen | Set `enabled = true` under `[cluster]` in `config.toml`, then restart (section 9.3). |
| **Workers can't start yet: another program is using the cluster port** | Close that program, or set another port with `listen = "0.0.0.0:<port>"` under `[cluster]` in `config.toml`. |
| **Workers can't start yet: the cluster address isn't one of this computer's** | Set `listen` under `[cluster]` in `config.toml` to an address this computer has. |
| **Workers can't start yet: Lodestar isn't allowed to use the cluster port** | Set `listen` under `[cluster]` to a port above 1024, such as `"0.0.0.0:9091"`. |
| **the coordinator refused the join token: it has expired (a token lasts 15 minutes), was already used, or isn't this coordinator's.** | Make a new token in **Settings → Workers → Add worker**, then join again. Check you pasted the token and not the address. |
| **couldn't join: …** | The worker can't reach the main Lodestar. Check the address, that the cluster port is published, and that both computers are on the same overlay or network. Use the main Lodestar's overlay or LAN address, not `localhost`. |
| **A worker or an open join token already uses that name. Choose another.** | Choose another **Worker name**. |
| **Too many join tokens are open.** | Wait for one to be used or to expire. |
| **This server already has as many workers as it allows.** | Revoke one first. |
| **--join needs the token** | Add `--token-file -`, and pipe the token in as in section 9.5. |
| **LODESTAR_TOKEN is set, but not the coordinator's address** | Set `LODESTAR_JOIN` to the main Lodestar's address, such as `https://192.168.1.10:8091`. |
| **LODESTAR_TOKEN is still set, but this worker has already joined, so it's ignored.** | Remove the token from the container's settings. It works only once. |
| **this worker was removed from the cluster, so it stopped.** | It was revoked. Join it again (section 9.8, "Join a worker again"). |
| **this worker's certificate expired (it was offline too long to renew it), so it stopped.** | Join it again (section 9.8, "Join a worker again"). |
| **another worker with these credentials connected, so this one stopped.** | Run one copy per data folder. Don't copy a joined folder to another computer. |
| **the coordinator runs cluster protocol N, which this version doesn't speak. Update Lodestar on this machine to the coordinator's version.** | Update the worker to the same version as the main Lodestar. See version skew below. |
| **this machine's clock is N s off the coordinator's; set it to update automatically (NTP)** | Turn on automatic time on the worker. The Workers screen shows **Clock off** for it. |
| **the cluster port always uses TLS: write https://, not http://** | Start the address with `https://`. |
| **… is a coordinator's data folder. Give the worker a folder of its own with --data.** | You pointed the worker at the main Lodestar's data. Use a new folder. |
| A worker shows **Offline** | Check that it is running and can reach the cluster port. It sends what it had fetched when it reconnects. Its certificate lasts three days and is renewed halfway, so after a day and a half away it can expire. Then join it again (section 9.8, "Join a worker again"). |
| A worker says it's draining and stops each time it starts | It was told to drain. On the main Lodestar, select its name under **Settings → Workers**, then **Resume**, and start it again. |

**Clock skew.** A worker stamps what it finds with its own clock. The main Lodestar measures the difference and corrects for it. Over a minute apart, the Workers screen shows **Clock off** and the log says so. Turn on automatic time (NTP) on that computer.

**Version skew.** The main Lodestar and a worker must speak the same cluster protocol. Update the main Lodestar first, then each worker. A worker on a different protocol is refused, whether it is older or newer, and it stops. Its log names the coordinator's protocol number. Make both the same version.

> [!TIP]
> If a worker keeps stopping, read its log first. Check the log before you share it: Lodestar logs no torrent details by default, but your own settings may differ ([section 3.4](03-keep-lodestar-safe.md#34-keep-logs-private)).

## 9.10 Check your understanding

1. You want more crawl reach. Your second computer sits on the same home router as the main Lodestar. Will it help much, and what would help more?
2. Why do you keep the cluster port off the internet, and what do you use instead?
3. A join token is shown once. What does it grant, and how long does it last?
4. A worker shows **Offline** and then **Clock off**. What do you check in each case?
5. You revoke a worker. What happens to the leases it held, and can you purge its data afterwards?

> [!TIP]
> **Key takeaways**
> - A worker adds the most reach on a different network. A second worker on the same router adds little.
> - Keep the cluster port off the internet. Use a private overlay such as Tailscale or WireGuard, or your home network.
> - A join token works once, lasts 15 minutes and is shown once. Remove it from the worker's settings after the join.
> - Turn workers on with `enabled = true` under `[cluster]` in `config.toml`, then restart.
> - Pause and Drain stop a worker for a while. Revoke removes it, and Purge also deletes what it stored.
> - Keep every worker on the same version and the same clock as the main Lodestar.

<!-- nav:start -->
---

[← Chapter 8: Add companions](08-add-companions.md) · [Contents](README.md#contents) · [Appendix A: Answers to check your understanding →](appendix-a-answers.md)
<!-- nav:end -->
