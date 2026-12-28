# Chapter 3: Keep Lodestar safe

This chapter sets up Lodestar so the web page, your password and your logs stay private, and so you can restore it.

> [!NOTE]
> **What you will learn**
> - Keep the web UI off the internet and reach it remotely through a [VPN](glossary.md#vpn). Add the names you open it by.
> - Protect the [setup token](glossary.md#setup-token) and the admin password.
> - Choose a VPN route, or none, and check it for leaks: a VPN [container](glossary.md#container), a system-wide VPN with **VPN interface**, or no VPN.
> - Keep torrent details out of logs you share.
> - Back up the data folder to another disk or share, and restore it.
> - Keep [safe restart](glossary.md#safe-restart) on and its [restart record](glossary.md#restart-record) out of backups.

## 3.1 Keep the web UI off the internet
<!-- index: port forwarding; web UI; remote access; VPN -->

The web UI on port `8090` holds your login page and your whole index. Do not forward it on your router, and do not put it in the router's [DMZ](glossary.md#dmz). Either one puts the login page on the internet.

To reach Lodestar from outside your home:

1. Set up a VPN to your home network, such as WireGuard or Tailscale.
2. Connect to the VPN from your phone or laptop.
3. Open `http://<server-ip>:8090` as if you were at home.
   **Result:** The page loads through the VPN and nothing is exposed.

A [port forward](glossary.md#port-forwarding) is a router rule that sends traffic from the internet to one device. A VPN instead makes your remote device act as if it were at home.

**From 1.0, keep port `8091` private too.** It's the [cluster port](glossary.md#cluster-port), which [workers](glossary.md#worker) connect to. It's closed unless you turn workers on. Never forward it on your router either: connect workers over your home network or a private network such as Tailscale ([section 9.2](09-add-workers.md#92-keep-the-cluster-port-private)).

### Choose who can open the web UI with Docker
<!-- index: LODESTAR_WEB_IP; 127.0.0.1; ufw; firewalld; VPS; published port -->

With Docker Compose, the address in front of `8090` in the `ports:` line decides who can open the web UI. The compose file sets it from `LODESTAR_WEB_IP`, and uses `127.0.0.1`, the server itself, when that isn't set.

| Setup | `LODESTAR_WEB_IP` | Who can open the web UI |
|---|---|---|
| Your own computer | Not set (recommended) | Only that computer |
| Home server | The server's home-network address, such as `192.168.1.20` (recommended) | Devices on your home network, and on your VPN to it |
| Rented server ([VPS](glossary.md#vps)) | Not set (recommended) | Only the server; you connect through a tunnel |
| Any | `0.0.0.0`, or no address in the `ports:` line | Every network the server has, the internet too on a VPS. **Unsafe.** |

The diagram shows a home server with `LODESTAR_WEB_IP` set to its home-network address.

```mermaid
flowchart LR
    L[Laptop on your home network] --> A[192.168.1.20:8090] --> W[Lodestar web UI]
    I[Anyone on the internet] -. no route .-> A
```

*Diagram: only devices on your home network reach the web UI.*

In words: your laptop reaches the server's home-network address and opens the web UI. Nothing on the internet has a way in, because the router forwards nothing to it.

> [!WARNING]
> A firewall on the server, such as ufw or firewalld, doesn't filter ports Docker publishes. Docker's own rules come first. Choose the address in the `ports:` line instead of relying on the firewall.

#### On a rented server

A VPS has no home router in front of it. With Docker Compose, keep `LODESTAR_WEB_IP` unset, so the web UI answers only on the server itself, and reach it through one of these:

- **An [SSH tunnel](glossary.md#ssh-tunnel) (simplest).** On your computer, run `ssh -L 8090:127.0.0.1:8090 <user>@<vps-address>` and keep it open, then open `http://localhost:8090`.
- **A VPN such as Tailscale or WireGuard.** Set `LODESTAR_WEB_IP` to the server's VPN address, such as a Tailscale `100.` address. Then only devices on your VPN reach it.

**Without Docker,** Lodestar's Linux service answers on every network the server has. On a VPS that includes the internet. Limit it to the server itself before you start it for the first time:

1. Do steps 1 to 3 of [section 4.5](04-install-on-windows-and-linux.md#45-install-on-linux), but leave out the last command, `sudo systemctl enable --now lodestar`: it starts the service.
2. Run `sudo systemctl edit lodestar`. It opens a text editor. Add these lines between the two comments at the top. If the file is empty, type them in:

    ```ini
    [Service]
    Environment=LODESTAR_HTTP_BIND=127.0.0.1:8090
    ```

   Save and close the editor. In nano, press **Ctrl+O**, **Enter**, then **Ctrl+X**.

3. In the same terminal, start the service, then check the address:

    ```bash
    sudo systemctl enable --now lodestar
    sudo ss -ltnp | grep 8090
    ```

   **Result:** The line shows `127.0.0.1:8090`. If nothing is printed, wait a few seconds and run the second command again. If it shows `0.0.0.0:8090` or `*:8090`, run `sudo systemctl stop lodestar` first. Then check step 2 and start it again.
4. Read the setup token with step 4 of [section 4.5](04-install-on-windows-and-linux.md#45-install-on-linux). Then open an SSH tunnel as above, open `http://localhost:8090` on your own computer, and create the password.

Already running it? Do step 2, run `sudo systemctl restart lodestar`, then check the address as in step 3.

On Windows, leave **Let other PCs on my private network open the Lodestar web page** off in the installer. Keep Windows Firewall on ([section 4.4](04-install-on-windows-and-linux.md#44-install-on-windows)). The portable ZIP answers on that PC only, unless you change it.

> [!WARNING]
> Behind a [TLS reverse proxy](glossary.md#tls-reverse-proxy), set the environment variable `LODESTAR_SECURE_COOKIES=true`. The proxy must still be reachable only over your VPN or your LAN.

### Open Lodestar by a name
<!-- index: allowed host names; LODESTAR_HTTP_ALLOWED_HOSTS; http.allowed_hosts; 421; reverse proxy; Host header; Tailscale name; dynamic DNS -->

**Recommended:** keep the web UI on your home network and reach it from outside through a [VPN](glossary.md#vpn). Then you can open Lodestar by its IP address, or by a one-word name such as Tailscale's `http://mybox:8090`, with no setup. You need this section only for the dotted names below.

Lodestar answers a request only when it knows the name the request was sent to. It always answers to:

- any IP address, such as `192.168.1.20`;
- a one-word name, such as `localhost` or `tower`;
- names ending `.localhost`, `.local`, `.lan`, `.internal` or `.home.arpa`.

For any other name, Lodestar answers **421 Misdirected Request**, and the page shows "Lodestar doesn't answer to this name". That includes dotted router names such as `nas.fritz.box` or `server.home`. Add the name yourself when you open Lodestar by:

- a [reverse proxy](glossary.md#tls-reverse-proxy)'s name, such as `lodestar.example.com`;
- a dynamic DNS name;
- a Tailscale name ending `.ts.net`, the long form of its name, even over a VPN;
- a dotted name your router gives your devices;
- the same kind of name in Sonarr, Radarr or Prowlarr. They get an error instead of a page ([section 7.5](07-connect-other-apps.md#75-read-the-apps-error-messages)).

> [!WARNING]
> List only the names you use. Lodestar refuses `*`. An entry is an exact name, or a name with a leading dot, such as `.example.com`, which covers `example.com` and every name under it. Don't write a domain where other people can create names, such as a dynamic-DNS domain like `.duckdns.org`. List your full name there instead.

Set the names in one place, then restart Lodestar. It reads them only at start.

- **Unraid:** set the names in the template field. Open the container, select **Edit**, set **Allowed host names** (advanced view), then select **Apply**. No such field? Select **Add another Path, Port, Variable, Label or Device** and choose **Variable**. Set **Key** to `LODESTAR_HTTP_ALLOWED_HOSTS` and **Value** to your names.
- **Docker Compose:** under `environment:` in `docker-compose.yml`, remove the `#` from the `LODESTAR_HTTP_ALLOWED_HOSTS` line and write your names, then run `docker compose up -d`.
- **Windows and Linux:** add the lines below to `config.toml` in the data folder, then restart Lodestar. The file is `C:\ProgramData\Lodestar\config.toml` on Windows and `/var/lib/lodestar/config.toml` on Linux. It may not exist yet: then create it. Open your editor as an administrator on Windows, or use `sudo` on Linux. On Linux, run `sudo chmod 644 /var/lib/lodestar/config.toml` afterwards, so Lodestar can read it. Notepad adds `.txt` to the name unless you set **Save as type** to **All files**. Restart with `Restart-Service Lodestar` in an [elevated PowerShell](glossary.md#elevated-powershell) on Windows, or `sudo systemctl restart lodestar` on Linux. A service variable on Windows is lost at every update ([section 4.8](04-install-on-windows-and-linux.md#48-keep-lodestar-up-to-date-on-windows)), so use the file. The portable ZIP keeps `config.toml` in its `data` folder. To restart it, press **Ctrl+C** in its console, then open **Start Lodestar.cmd** again ([section 4.3](04-install-on-windows-and-linux.md#43-run-it-or-stop)).

  ```toml
  [http]
  allowed_hosts = ["lodestar.example.com"]
  ```

  If the file already has an `[http]` heading, add only the second line under it.

Separate several names with commas in a variable, such as `lodestar.example.com,mybox.tail1234.ts.net`. A variable replaces the file's list. An entry that isn't a bare host name stops Lodestar from starting, and the log says which entry it is. That includes `*.example.com`, `example.com:8090` and `https://example.com`.

**Result:** The page loads by that name.

A reverse proxy must send Lodestar the name and port you typed. In nginx, add `proxy_set_header Host $http_host;` to the `location` block. With another proxy, check its documentation for how it passes the original `Host` header on.

Without it, Lodestar sees the proxy's own address for it. The page may load, but signing in or saving fails with "Cross-origin requests aren't allowed". If the proxy reaches Lodestar by a dotted name, you get 421 instead. Behind an HTTPS proxy, also set `LODESTAR_SECURE_COOKIES=true` (see the warning above).

If you still see 421, the page or app message says Lodestar doesn't answer to this name. Open Lodestar by its IP address to get in, then fix the entry.

## 3.2 Protect the setup token and the password
<!-- index: setup token; password manager; admin password -->

The setup token is a one-time key to a fresh instance. It appears in the log until you create the admin password, then stops working.

- Don't share a screenshot or a copy of the log before you finish setup.
- Make the admin password long and random, as below, and use it for nothing else.
- Install only apps you trust on the server that runs Lodestar, keep them up to date, and sign out of Lodestar when you've finished.

**Why long and random:** the admin password is all that stands between Lodestar and anyone who can open its page. Short and common passwords are the first ones that people and programs try.

- **With a password manager (recommended):** let it make a random password of at least 16 characters, and save it there. A password manager is an app that makes passwords and remembers them for you. Most browsers and phones have one built in.
- **Without one:** use at least four random words, with a space between them. Open a book at a random page for each word, and take a longer one. Write the words on paper, and keep it at home.
- **Unsafe:** a name, a date or a well-known saying, because others can guess it. A password you use on another site is unsafe too: a leak there opens Lodestar. Use one of the two ways above instead.

Lodestar takes a password from 10 characters. That's the minimum, not what to aim for.

Give every other app that Lodestar signs in to, such as a download client, Prowlarr or a mail server, its own long, random password.

**To change your password,** for example because it's shorter than this, open **Settings → Security**. Enter the current one and a new long, random one under **Change password**, then select **Change password**. That also signs out every other browser.

If you think an app on that server was tampered with, change the password the same way. API keys keep working, so revoke those too and create new ones.

If someone could have read the token before you used it, create the password now. Once an admin exists, the token stops working and can't be used to claim the instance.

## 3.3 Use a VPN (optional)
<!-- index: DHT port; gluetun; VPN; VPN interface; VPN down; system-wide VPN; leak check; connection tracking -->

Lodestar works without a VPN. A [VPN](glossary.md#vpn) changes one thing for it: [DHT](glossary.md#dht) nodes and peers see the VPN's address instead of your home IP address.

A VPN doesn't hide what Lodestar does from the VPN provider, and it doesn't make the web UI private (section 3.1 covers that). Lodestar downloads [metadata](glossary.md#metadata) only, never torrent content, with or without a VPN.

**Set up the VPN before you start crawling.** Newer than v0.6.1, a new Lodestar asks **Do you use a VPN?** right after the admin password. It crawls only once you answer. Select **Not yet** if your VPN isn't ready. v0.6.1 starts crawling as soon as the password exists. With that version, set up the VPN before you create the password.

You have three routes:

| Route | Where it fits | What peers see |
|---|---|---|
| **A. A VPN container, such as gluetun (recommended on Docker and Unraid)** | Docker and Unraid | The VPN's address. Companions and name lookups can share the same VPN. |
| **B. A system-wide VPN (recommended on Windows)** | Windows, Linux 5.7 or later (the Linux service or Lodestar run by hand), or a container on host networking | The VPN's address, for crawl traffic. |
| C. No VPN | Anywhere | Your home IP address. |

Each route below has its steps, a leak check and what Lodestar shows when the VPN drops. A *leak* is traffic that leaves outside the VPN, with your home IP address.

This diagram shows the three paths.

```mermaid
flowchart LR
    subgraph A[Route A]
        LA[Lodestar] --> GA[gluetun container] --> VA[VPN provider]
    end
    subgraph B[Route B]
        LB[Lodestar] --> IB[VPN interface such as wg0] --> VB[VPN provider]
    end
    subgraph C[Route C]
        LC[Lodestar] --> RC[Your router]
    end
    VA --> N[BitTorrent network]
    VB --> N
    RC --> N
```

*Diagram: the three routes from Lodestar to the BitTorrent network.*

In words: in route A, Lodestar has no network of its own and sends everything through the gluetun container. In route B, Lodestar sends its crawl traffic only through the VPN's [network interface](glossary.md#network-interface). In route C, traffic goes through your router with your home IP address.

> [!WARNING]
> Never forward port `8090`, the web UI, on your router, whichever route you choose. Forwarding [UDP](glossary.md#udp) `6881` on your router matters only without a VPN (route C). It's optional. It gives better reach, but it opens that port to the internet. DHT peers see your home IP address either way.

### Route A: Run Lodestar through gluetun or another VPN container
<!-- index: gluetun; VPN container; network=container -->

Use this route on Docker and Unraid. A VPN container holds the VPN connection, and Lodestar joins its network, so Lodestar has no other way out. These steps use gluetun, the one Lodestar's templates are made for. Other VPN containers join the same way, but the post-rules and checks below are gluetun's. With another container, check its kill switch yourself, or set **VPN interface** as below.

#### Run Lodestar through gluetun

The **Lodestar-gluetun** template sets `--network=container:gluetun`, so Lodestar has no network of its own. It uses the network of your existing gluetun container.

```mermaid
flowchart LR
    L[Lodestar] --> G[gluetun container] --> V[VPN provider] --> N[BitTorrent network]
    B[Your browser] --> G
```

*Diagram: Lodestar's traffic leaves through gluetun.*

In words: Lodestar sends everything through the gluetun container to your VPN provider and on to the network. Your browser also reaches the web UI through gluetun.

To use it:

1. Install gluetun first. The template expects the container to be named `gluetun`.
2. Add Lodestar's post-rules to gluetun, as in [Close gluetun's gap when the VPN drops](#close-gluetuns-gap-when-the-vpn-drops) below.
3. In the gluetun container, publish port `8090`, the web UI port. Lodestar can't publish ports itself. Don't forward it on your router; from outside, use a VPN, as in section 3.1.
4. Install the **Lodestar-gluetun** template. If your VPN container has another name, replace `gluetun` in `--network=container:gluetun` in **Extra Parameters**.
   **Result:** Lodestar starts on gluetun's network.
5. Open the web UI at your server address and the port you published on gluetun.
6. If Lodestar shows as stopped after gluetun was down for a while, start it again.

When gluetun restarts, Lodestar stays attached to the old network. It notices that within about half a minute and restarts itself. The web UI comes back as soon as Lodestar has started again.

#### Run Lodestar through gluetun with Docker Compose
<!-- index: gluetun Compose; network_mode service; WireGuard -->

This one Compose file runs gluetun and Lodestar together. Lodestar uses gluetun's network (`network_mode: "service:gluetun"`) and starts only once gluetun reports healthy, so it never crawls on your normal network. Use it in place of the steps in [section 2.4](02-install-lodestar-on-unraid-and-docker.md#24-install-with-docker-compose). The example uses WireGuard, as Lodestar's post-rules do.

To run it:

1. In a terminal on your Docker host, make a folder and move into it:

    ```bash
    mkdir lodestar && cd lodestar
    ```

2. In that folder, download Lodestar's post-rules file and check it:

    ```bash
    curl -fsSL -o post-rules.txt https://raw.githubusercontent.com/dvortsis/lodestar-v2/1118f82d27de39d8d616eb822544beb7e6af093c/packaging/companions/gluetun-post-rules.txt
    sha256sum post-rules.txt
    ```

   **Result:** The line starts with `26a485e39989b300dab8135ae80635d4d25a4a5ba0eaabe0eab7ea74f08830ea`. If it doesn't, delete the file and download it again. gluetun runs these lines as root, so use only this exact file.
3. Make a file named `docker-compose.yml` in the same folder with this content:

    ```yaml
    services:
      gluetun:
        image: qmcgaw/gluetun:v3.41.3
        container_name: gluetun
        restart: unless-stopped
        cap_add:
          - NET_ADMIN
        devices:
          - /dev/net/tun:/dev/net/tun
        environment:
          TZ: Etc/UTC
          # Fill these in from your VPN provider. Lodestar never sees them.
          VPN_SERVICE_PROVIDER: "<your-vpn-provider>"
          VPN_TYPE: wireguard
          VPN_INTERFACE: wg0
          # Many VPN providers don't answer pings: check the VPN with DNS.
          HEALTH_SMALL_CHECK_TYPE: dns
          WIREGUARD_PRIVATE_KEY: "<your-private-key>"
          WIREGUARD_ADDRESSES: "<your-vpn-address>"
        volumes:
          # Lodestar's post-rules: they close the gap when the VPN drops.
          - ./post-rules.txt:/iptables/post-rules.txt:ro
        ports:
          # Lodestar's web UI. Lodestar shares gluetun's network,
          # so its ports are published here. Set LODESTAR_WEB_IP in
          # .env to open it on your home network (section 3.1).
          - "${LODESTAR_WEB_IP:-127.0.0.1}:8090:8090/tcp"

      lodestar:
        image: ghcr.io/dvortsis/lodestar-v2:0.6.1
        container_name: lodestar
        restart: unless-stopped
        stop_grace_period: 60s
        # All of Lodestar's traffic goes through gluetun.
        network_mode: "service:gluetun"
        depends_on:
          gluetun:
            condition: service_healthy
            # Compose restarts Lodestar whenever it restarts gluetun.
            restart: true
        environment:
          TZ: Etc/UTC
          # Lodestar restarts itself when gluetun restarts outside Compose.
          LODESTAR_EXIT_ON_NETWORK_LOSS: "true"
        volumes:
          - lodestar-data:/data

    volumes:
      lodestar-data:
    ```

4. Replace `<your-vpn-provider>`, `<your-private-key>` and `<your-vpn-address>` with the values from your VPN provider's WireGuard setup page. Keep `VPN_INTERFACE: wg0`: the post-rules name the tunnel `wg0`.

   On a home server, also save the server's address in `.env`, as in [section 2.4](02-install-lodestar-on-unraid-and-docker.md#24-install-with-docker-compose) steps 5 and 6. The web UI then opens from your home network.

   gluetun's own documentation lists the provider names it accepts. A provider it doesn't list (`VPN_SERVICE_PROVIDER: custom`) also needs its endpoint and public key: see gluetun's [custom provider page](https://github.com/qdm12/gluetun-wiki/blob/main/setup/providers/custom.md).
5. In the same terminal, check that your Docker Compose is version 2.17 or later. Then check the file and start gluetun alone:

    ```bash
    docker compose version
    docker compose config -q && docker compose up -d gluetun
    ```

   **Result:** The first line shows the version, such as `Docker Compose version v2.29.7`. An older version refuses the file with "Additional property restart is not allowed": update Docker first. `docker compose config -q` prints nothing when the file is valid, and Docker starts only gluetun. If gluetun keeps restarting, run `docker compose logs gluetun` to see why.
6. Before Lodestar starts, check in the same terminal that gluetun loaded the post-rules:

    ```bash
    docker compose exec gluetun iptables -S OUTPUT | head -4
    docker compose exec gluetun ip link show wg0
    ```

   **Result:** After the first line (`-P OUTPUT DROP`), the next three lines name `wg0`: one ends in `CONNMARK --set-xmark 0x800000/0x800000` and two end in `-j DROP`. The second command shows the `wg0` link. If either is different, gluetun is running without the rules: check steps 2 to 4 before you start Lodestar. gluetun skips a missing rules file without a word, so this check is the only proof.
7. Start Lodestar in the same terminal:

    ```bash
    docker compose up -d
    ```

   **Result:** Docker starts Lodestar once gluetun reports healthy. If gluetun can't connect, Lodestar doesn't start.
8. Create the admin password as in [section 2.5](02-install-lodestar-on-unraid-and-docker.md#25-create-the-admin-password). Run `docker compose port gluetun 8090` and open the address it prints, such as `http://192.168.1.20:8090`. When Lodestar asks **Do you use a VPN?** (newer than v0.6.1), select **Yes**, then **Start crawling**.

When gluetun restarts, Lodestar notices it has lost its network within about half a minute and restarts itself. The web UI comes back as soon as Lodestar has started again. If Lodestar shows as stopped after gluetun was down for a while, start Lodestar again. Docker doesn't retry a start that fails because gluetun isn't running.

There is no wait after that restart: sampling starts as soon as Lodestar has found its first DHT nodes.

An automatic updater or any other tool that updates gluetun outside Compose makes a new gluetun container. Lodestar can't rejoin that one by itself, in any version.

You see it this way: the web UI doesn't load, and `docker compose ps` shows Lodestar stopped or restarting again and again. Its log, from `docker compose logs lodestar`, ends with a line that starts `Network lost:`. To fix it, run `docker compose up -d --force-recreate lodestar`. Updating with `docker compose pull && docker compose up -d` avoids this.

To back up, restore or rebuild the index, use the Compose commands in [section 3.7](#37-back-up-and-restore). They work the same with this file.

#### Close gluetun's gap when the VPN drops

gluetun's firewall is its kill switch. When the VPN drops, it blocks every new connection. On its own, though, it lets packets of connections that were already open leave through your normal network, with your home IP. Lodestar's post-rules file closes that gap.

> [!IMPORTANT]
> Add the post-rules file to gluetun before you start Lodestar. Without it, a few packets can leave outside the VPN each time the tunnel drops.

The Compose file above already has the post-rules, and its step 6 is the check. From 1.0, Lodestar can also generate gluetun from its [companion](glossary.md#companion) templates ([chapter 8](08-add-companions.md)). Until then, use the Compose file above or the steps below. If Lodestar generated your gluetun, most of this is done:

| Template | What it already has | What you do |
|---|---|---|
| Compose file | The rules, built in, and `VPN_INTERFACE=wg0`. The companion starts only once gluetun is healthy. | Use Docker Compose 2.23.1 or later: run `docker compose version` to see yours. Older versions refuse the file. Then check the rules: run step 4's commands with `docker compose exec` in place of `docker exec`. Don't skip it: a Compose tool that ignores the built-in rules starts gluetun without them, and without an error. |
| Unraid template | A read-only **Post-rules** path (`/mnt/cache/appdata/gluetun/post-rules.txt`) and `VPN_INTERFACE=wg0`. | Step 1 below, then the check in step 4. If you changed the **Post-rules** path in the form, use your path in step 1's commands. Then set the start order (below). |

Lodestar's own Unraid template has a **Companion files** path, `/mnt/user/appdata/lodestar-companions` by default. Keep it outside Lodestar's **Data** folder: gluetun reads from it, and the **Data** folder holds Lodestar's secrets. With that path set, Lodestar saves the post-rules file at each start, as `gluetun/post-rules.txt` in that folder, so you can skip step 1:

1. Restart Lodestar, then open the Unraid terminal and check the file and who owns its folders:

    ```sh
    sha256sum /mnt/user/appdata/lodestar-companions/gluetun/post-rules.txt
    stat -c '%U %a %n' /mnt/user/appdata/lodestar-companions /mnt/user/appdata/lodestar-companions/gluetun
    ```

   **Result:** The `sha256sum` line starts with the same `26a485e3…` value as step 1's, and both `stat` lines start with `root 755`. If the file is missing, Lodestar's log has the line `The companion-files folder was left as it is: save gluetun's post-rules yourself`, with a short reason:

   | Why | What to do |
   |---|---|
   | The folder isn't set, holds other files, or belongs to another user | Use step 1 instead. |
   | It sits inside Lodestar's **Data** folder or another container's folder | Edit Lodestar, set **Companion files** back to `/mnt/user/appdata/lodestar-companions`, and restart it. |
2. Edit gluetun and set its **Post-rules** path to `/mnt/user/appdata/lodestar-companions/gluetun/post-rules.txt`. Then do the check in step 4.

The file and its folders belong to root. Lodestar can read them but not change them, so nothing it runs can change the rules gluetun runs as root. Settings → Companions will fill in gluetun's **Post-rules** path for you **(planned)**.

> [!IMPORTANT]
> Let Docker create the **Companion files** folder when you apply Lodestar's template. Keep it outside Lodestar's **Data** folder and outside any other container's folder: Lodestar won't use one inside them. Map only the folders Lodestar needs. If you map a whole share or disk into Lodestar, it can't tell the folders apart and refuses on purpose. Don't make it over a network share, and don't run Unraid's **New Permissions** tool on it: Lodestar doesn't use a folder another user can write.

If gluetun started before the file existed, Docker made a folder named `post-rules.txt` in its place. Delete it with `rmdir /mnt/user/appdata/lodestar-companions/gluetun/post-rules.txt`, then restart Lodestar and gluetun. `rmdir` removes only an empty folder, so it can't delete anything else by mistake.

To set the start order on Unraid:

1. Open the **Docker** tab and switch it to **Advanced View** (top right).
2. Select the lock icon above the container list to unlock it, then drag gluetun above the companion. Select the lock again.
3. Turn on **Autostart** for both, and in gluetun's row set **wait** to `30`.

   **Result:** After each restart, Unraid starts gluetun, waits 30 seconds for its firewall, then starts the companion.

The steps below are for a gluetun you set up yourself. With Lodestar's Unraid template, do only steps 1 and 4: the template already has steps 2 and 3. The steps are for WireGuard, the VPN type Lodestar's templates use, and the rules were checked with it.

1. Open the Unraid terminal (**>_** in the top bar). Save the file, then check it:

    ```sh
    mkdir -p /mnt/cache/appdata/gluetun
    wget -O /mnt/cache/appdata/gluetun/post-rules.txt https://raw.githubusercontent.com/dvortsis/lodestar-v2/1118f82d27de39d8d616eb822544beb7e6af093c/packaging/companions/gluetun-post-rules.txt
    sha256sum /mnt/cache/appdata/gluetun/post-rules.txt
    ```

   **Result:** The `sha256sum` line starts with `26a485e39989b300dab8135ae80635d4d25a4a5ba0eaabe0eab7ea74f08830ea`. If it doesn't, delete the file and download it again. gluetun runs these lines as root, so use only this exact file.
2. Edit the gluetun container and add a **Path**: container path `/iptables/post-rules.txt`, host path `/mnt/cache/appdata/gluetun/post-rules.txt`, access mode **Read Only**.
3. Add a **Variable**: key `VPN_INTERFACE`, value `wg0`. The rules name the tunnel `wg0`, and gluetun's own default is `tun0`. Without this variable the rules do nothing.
4. Select **Apply**. Then, in the terminal, check that gluetun loaded the rules:

    ```sh
    docker exec gluetun iptables -S OUTPUT | head -4
    docker exec gluetun ip link show wg0
    ```

   **Result:** After the first line (`-P OUTPUT DROP`), the next three lines name `wg0`: one ends in `CONNMARK --set-xmark 0x800000/0x800000` and two end in `-j DROP`. The second command shows the `wg0` link. If either is different, gluetun is running without the rules: check steps 1 to 3. Its log line `[firewall] enabled successfully` alone doesn't prove it, because gluetun skips a missing file without a word.
5. If Lodestar already runs, restart it now.

With OpenVPN, gluetun names the tunnel `tun0`, and `wg0` isn't a valid OpenVPN device name. Leave `VPN_INTERFACE` unset, and run `sed -i 's/wg0/tun0/g' /mnt/cache/appdata/gluetun/post-rules.txt` after step 1. In step 4, look for `tun0` instead. This variant wasn't tested, so step 4's check is what tells you it works.

If gluetun stops or keeps restarting instead:

| Log line | What to do |
|---|---|
| `post-rules.txt: is a directory` | The file wasn't at the host path, so Docker made a folder there. Delete the folder, repeat step 1, and start gluetun again. |
| `ip6tables is required` | Your server's kernel has no IPv6 firewall. Delete the three lines that start with `ip6tables` from the file, then start gluetun again. |
| `restarting VPN`, again and again | gluetun's health check pings through the VPN by default, and many VPN providers, PIA among them, don't answer pings. A ping to an address on your network, set with `HEALTH_ICMP_TARGET_IP`, fails too, because the rules drop it. Add the variable `HEALTH_SMALL_CHECK_TYPE` with value `dns`, remove `HEALTH_ICMP_TARGET_IP` if you set it, and restart gluetun. gluetun then checks the VPN with a DNS lookup through it. Lodestar's templates already set it. A few restarts in the first half minute after gluetun starts are normal. |

To undo it, remove the Path and the Variable from gluetun, select **Apply**, and restart Lodestar.

With the file, a connection that used the VPN never leaves any other way. Nothing Lodestar or gluetun sends to the internet goes around the VPN either. The rules never let anything new through. One side effect: gluetun no longer answers pings from your network.

**When gluetun stops or restarts,** the VPN server can keep sending packets for the old connection for a short while. They now reach your server itself, not gluetun. Your server may answer them with an ICMP message, "host unreachable" or "port unreachable". ICMP is the kind of network message `ping` uses. These answers leave your home connection directly, outside the VPN.
- **What they reveal:** that your server is on and that the old connection has gone. They go to the VPN server, which already knows your home address because the tunnel came from it. Your internet provider sees only traffic to the VPN server, which it already sees. Nothing readable is in them: only the start of the VPN server's own encrypted packet, sent back to it.
- **The safe choice is to leave this alone.** You don't need extra firewall rules on your server for it. Many NAS and desktop firewalls already drop such packets. Unraid has no host firewall by default, and the advice is the same there. A wrong rule on the server's own firewall can cut you off from it.

**Inbound DHT reach through the VPN** needs a port your VPN provider forwards. Allow it in gluetun with `FIREWALL_VPN_INPUT_PORTS` and set **DHT port** in the template to the same number. Without it, Lodestar still crawls, with fewer nodes.

#### Add Lodestar's own VPN check inside gluetun (optional)
<!-- index: VPN interface with gluetun; wg0; tun0 -->

gluetun's kill switch already keeps Lodestar inside the VPN. You can add a second layer: tell Lodestar to send its crawl traffic only through gluetun's tunnel, with the [VPN interface](glossary.md#vpn-interface) setting. If the tunnel goes, Lodestar stops crawling by itself ([VPN down](glossary.md#vpn-down)).

The cost: with **VPN interface** set, Lodestar skips trackers named by a host name. It also joins the DHT through addresses only ([What the VPN interface doesn't cover](#what-the-vpn-interface-doesnt-cover)). Without it, route A gets name lookups through gluetun.

1. Open **Settings → Crawler** (not **Network & VPN**). Under **VPN**, set **VPN interface** to gluetun's tunnel: the name in its `VPN_INTERFACE` variable (`wg0` in Lodestar's templates). With OpenVPN and no `VPN_INTERFACE`, use `tun0`.
2. Select **Save changes**, then restart Lodestar. The setting **Applies after restart**.

   **Result:** The status pill at the top of the page doesn't say **VPN down** while the tunnel is up. If it does, check the name: it must match the `ip link show` line in the [post-rules check](#close-gluetuns-gap-when-the-vpn-drops).

When gluetun restarts its tunnel, it deletes `wg0` and makes it again. Lodestar shows **VPN down** for a few seconds, then resumes on its own. This is expected.

#### Check route A for a leak
<!-- index: leak check gluetun -->

Route A's leak check is the post-rules check in [Close gluetun's gap when the VPN drops](#close-gluetuns-gap-when-the-vpn-drops). It's that section's step 4 (step 6 with Compose): the `iptables -S OUTPUT` and `ip link show wg0` commands. It shows that gluetun's firewall drops anything that would leave outside `wg0`.

If you also set **VPN interface**, watch for the brief **VPN down** when gluetun restarts its tunnel. It shows that Lodestar's own check works too.

### Route B: Use a system-wide VPN
<!-- index: system-wide VPN; VPN interface; WireGuard; Unraid WireGuard; host networking -->

Use this route on Windows. Here the VPN runs on the computer itself, such as the WireGuard app or your VPN provider's app. You tell Lodestar the VPN's network interface, and Lodestar sends its crawl traffic only through it.

If the VPN drops, Lodestar stops crawling instead of using your normal connection, and starts again by itself when the VPN is back. Its crawl never falls back to your home IP address. On Windows, two network settings could let traffic leave outside the VPN. Lodestar stops crawling while either is on: [check them first](#on-windows-check-weak-host-send-and-forwarding-first).

> [!IMPORTANT]
> **On Docker and Unraid, this route works only with Lodestar's container on host networking**. A container on Docker's usual bridge network can't see the computer's VPN. Otherwise, use route A. On host networking, the web UI answers on every address the computer has, the VPN's included, so limit it with `LODESTAR_HTTP_BIND` as [section 2.4](02-install-lodestar-on-unraid-and-docker.md#24-install-with-docker-compose) shows.

Unraid's built-in WireGuard is a system-wide VPN. It also offers a mode that gives containers their own VPN network ("VPN tunneled access"). That mode works like route A, through a network Unraid makes, and hasn't been tested with Lodestar. On Unraid, use route A.

Lodestar can limit crawling to one interface on Windows and on Linux 5.7 or later. On other systems, such as macOS, it holds crawling stopped instead.

> [!IMPORTANT]
> **Lodestar's Linux service can use VPN interface on Linux 5.7 or later.** It needs the service file from the same download. An older `lodestar.service` doesn't let Lodestar read the network interfaces. Lodestar then shows the interface as missing, and crawling stays stopped. To fix that, run these in the folder of the new download ([section 4.5](04-install-on-windows-and-linux.md#45-install-on-linux)):
>
> ```bash
> sudo install -m 0644 lodestar.service /etc/systemd/system/lodestar.service
> sudo systemctl daemon-reload
> sudo systemctl restart lodestar
> ```
>
> If you changed your copy of the service file, put those changes in `sudo systemctl edit lodestar` instead, because the new file replaces it. Without **VPN interface**, only the VPN's own kill switch keeps crawling on the VPN. Turn that on in the VPN app, or use route A.

#### On Windows, check weak-host send and forwarding first
<!-- index: weak-host send; IP forwarding (Windows); Internet Connection Sharing; Get-NetIPInterface -->

On Windows, two network settings could let crawl traffic leave outside the VPN. With **VPN interface** set, Lodestar doesn't crawl while either is on for a connection in use:

- **Weak-host send**, which lets a connection send packets that carry another connection's address.
- **Forwarding**, which lets a connection pass packets on to other connections. This is IP forwarding inside Windows, not a port forward on your router.

Both are usually off. Some sharing features turn forwarding on, such as Internet Connection Sharing, which shares this computer's internet connection with other devices. The check below can also list connections you didn't set up yourself, such as virtual ones that other Windows features and apps add.

1. Connect your VPN, so its connection is in the list too.
2. From Start, open **PowerShell**.
3. Run this command in PowerShell. It only reads the settings and changes nothing:

    ```powershell
    Get-NetIPInterface | Format-Table InterfaceAlias, AddressFamily, WeakHostSend, Forwarding
    ```

   **Result:** Every row says `Disabled` under both **WeakHostSend** and **Forwarding**, and your VPN's connection is one of the rows. Go on to [Set the VPN interface](#set-the-vpn-interface).

If a row says `Enabled`, **InterfaceAlias** names the connection:

- If you turned on Internet Connection Sharing on any connection, turn it off and run the check again.
- Otherwise, use [route A](#route-a-run-lodestar-through-gluetun-or-another-vpn-container) with Docker instead. This includes `Enabled` on a connection you don't recognise, or on one whose feature you need.

You don't have to repeat this check. Lodestar looks at both settings every 2 seconds. When one is turned on later, it stops crawling and shows **VPN down**. When it's off again, crawling resumes by itself.

#### Set the VPN interface

**On a new install (newer than v0.6.1),** connect your VPN before you answer **Do you use a VPN?** Select **Yes**, then choose the VPN's connection. That sets **VPN interface** and restarts Lodestar, so skip the steps below.

On an existing install:

1. Connect your VPN.
2. Find the VPN interface's name:
   - **Linux:** run `ip -brief link`. A WireGuard tunnel is usually `wg0`; an OpenVPN one is usually `tun0`.
   - **Windows:** open **Network Connections** (press **Win + R**, type `ncpa.cpl`). Use the VPN adapter's name, the first line in bold, not the device description below it. Upper or lower case doesn't matter.
3. In Lodestar, open **Settings → Crawler** (not **Network & VPN**). Under **VPN**, type the name in **VPN interface**, then select **Save changes**.

   ![Settings, Crawler section: the VPN interface field under VPN, outlined, with wg0 typed in and the note about sources and companions below it.](images/settings-vpn-interface.png)

   *Figure 3.1: The VPN interface field. Empty means any connection.*
4. Restart Lodestar. The setting **Applies after restart**.

   **Result:** Lodestar crawls, and the status pill doesn't say **VPN down**. If it says **VPN down**, the reason after it tells you why (table below).

If Lodestar won't start after this, its log names the setting and why. This happens when `dht.bind` in `config.toml` is a specific address, or when the data moved to another kind of computer. Stop Lodestar, clear the setting, then start Lodestar again:

- **Unraid:** `docker run --rm -v /mnt/cache/appdata/lodestar:/data -e PUID=99 -e PGID=100 ghcr.io/dvortsis/lodestar-v2:<your-tag> settings reset crawler.interface`, with your **Data** path, PUID, PGID and the image tag you run.
- **Docker Compose:** `docker compose run --rm lodestar settings reset crawler.interface`, in the folder with `docker-compose.yml`.
- **Windows (the MSI):** in **PowerShell** opened with **Run as administrator**, run `& 'C:\Program Files\Lodestar\lodestar.exe' settings reset crawler.interface`.
- **Linux, run by hand:** run `lodestar settings reset crawler.interface` as the same user.
- **Linux service:** if `dht.bind` caused it, set `bind` back to `0.0.0.0` (or `[::]`) under `[dht]` in `/var/lib/lodestar/config.toml`, then restart the service. A reset run as the service is planned ([operations guide](../operations.md#10-the-command-line)).

> [!NOTE]
> With **VPN interface** set, `dht.bind` in `config.toml` must stay `0.0.0.0` or `[::]` (any address). Lodestar refuses a specific address with it. The variable `LODESTAR_DHT_INTERFACE` isn't this setting: while it's set, Lodestar doesn't start.

#### What Lodestar shows when the VPN is down

Lodestar checks the interface every 2 seconds, and at once when a send fails. When the interface is missing or down, Lodestar stops crawling: it sends nothing, not even answers to other DHT nodes. This is **VPN down**. It protects you, and it isn't an error.

- The status pill says **VPN down**. For screen readers, it adds: "Crawling stopped to keep your traffic on the VPN. It resumes on its own when the VPN is back."
- **Insights** shows the reason on the crawler line, such as "wg0 is down".

![Insights with the status pill showing VPN down and the crawler line explaining that wg0 is down.](images/insights-vpn-down.png)

*Figure 3.2: VPN down in the status pill and on Insights.*

| Reason shown | What to do |
|---|---|
| `<name>` isn't there | Connect the VPN. Check the name in **VPN interface**. |
| `<name>` is down | Connect the VPN. |
| `<name>` has no address yet | Wait for the VPN to finish connecting. |
| Lodestar can't attach to `<name>` | Linux: the computer (on Docker or Unraid, the host) needs Linux 5.7 or later, such as Unraid 6.12 or later. Windows: reconnect the VPN and check the name. |
| A Windows network setting (weak-host send or forwarding) could let crawl traffic leave outside the VPN | Run the [check above](#on-windows-check-weak-host-send-and-forwarding-first) to find the connection, and turn the setting off. |
| Lodestar couldn't read Windows' network settings | Restart Lodestar. If the reason stays, use route A. |
| This system can't limit crawling to one interface | Use route A, or clear **VPN interface**. |
| `<name>` can't be used | Check the name, reconnect the VPN, and look in Lodestar's log for the reason. |

When the interface is back, crawling resumes by itself. If you paused Lodestar yourself, it stays paused.

#### Check route B for a leak

1. While Lodestar runs, disconnect the VPN.

   **Result:** Within a few seconds the status pill says **VPN down**, and Insights shows the reason.
2. Connect the VPN again.

   **Result:** **VPN down** goes away, and crawling resumes on its own.

<details>
<summary>Advanced: watch your normal connection while the VPN is down (Linux)</summary>

This check uses `tcpdump`, a packet capture tool, and needs root. Skip it if you aren't used to it: the check above is enough for most people.

1. Find your normal interface's name with `ip -brief link`, such as `eth0`. Here it's written `<normal-interface>`.
2. Disconnect the VPN, and wait until Lodestar shows **VPN down**.
3. Run `sudo tcpdump -n -i <normal-interface> udp src port 6881` for a minute, then press **Ctrl + C**.

   **Result:** It captures nothing: nothing was sent from Lodestar's DHT port. Use the port in **DHT port** if you changed it. This watches the DHT port only, not Lodestar's other connections or other programs.

</details>

#### What the VPN interface doesn't cover

> [!WARNING]
> **VPN interface** covers the crawl, not everything Lodestar sends. Notifications and sources go the way the rest of the computer's traffic goes. If your VPN app doesn't carry all of it, or the VPN drops, those services can see your home IP address. To prevent that, turn on your VPN app's kill switch, or use [route A](#route-a-run-lodestar-through-gluetun-or-another-vpn-container).

- **Notifications:** messages to ntfy, Discord, email and webhooks use the computer's usual route.
- **Name lookups:** with **VPN interface** set, crawling never asks your computer's [DNS server](glossary.md#dns-server) for a name, because that server may answer from outside the VPN. So trackers named by a host name are skipped, and tracker health is mostly gone. Swarm counts still come from the DHT.
- **Starting the DHT:** with the default bootstrap list, Lodestar joins the DHT through built-in addresses of the usual routers. With a list of your own, it uses only its entries written as an address. If it never connects, add bootstrap nodes written as an IP address and port to `dht.bootstrap` in `config.toml`.
- **Windows:** trackers reached over HTTP are off while **VPN interface** is set.
- **Sources and the torrent cache:** they use the computer's usual route. The app has no screen to change that yet. Use route A if they must stay on the VPN.
- **Update checks and lists you subscribe to:** on Linux they go through the VPN interface too. Their name lookups still use your computer's DNS server. On Windows they stop working while **VPN interface** is set, so update by hand ([section 4.4](04-install-on-windows-and-linux.md#44-install-on-windows)).
- **Remote workers (from 1.0):** this setting doesn't reach a [worker](glossary.md#worker) on another computer. A worker uses that computer's normal connection unless you limit it there.
- **Companions (from 1.0):** on Linux, a qBittorrent that Lodestar runs on its direct route follows it, and a SOCKS5 route you chose is kept. Its name lookups and its own requests ([GeoIP](glossary.md#geoip), RSS, search plugins) don't follow it. Prowlarr and FlareSolverr that Lodestar runs aren't started; give Prowlarr its own SOCKS5 route through the VPN to run it. Companions you run yourself, or in their own container, don't follow it. See [section 8.6](08-add-companions.md#86-see-what-lodestar-finds-and-sets-up).

To undo route B, clear **VPN interface**, select **Save changes** and restart Lodestar.

### Route C: Run without a VPN
<!-- index: no VPN; DHT port forwarding -->

Lodestar works without any VPN and without any router change. DHT nodes and peers see your home IP address, as they do for any BitTorrent program.

| Option | What it means |
|---|---|
| **No forwarding (recommended)** | Do nothing on the router. Nothing from the internet reaches Lodestar, and it still crawls, with fewer nodes. |
| Forward UDP `6881` | Better reach, because other nodes can contact you. |

There's nothing to check for leaks in this route: all traffic uses your home IP address.

<details>
<summary>Why a busy crawler can slow your home router</summary>

The crawler opens hundreds of short outbound connections at once: about 400 at `balanced`, about 1000 at `aggressive`. It also sends short questions to other BitTorrent users. That's up to 50 a second at `low`, 250 at `balanced` (200 up to v0.6.1) and 1000 at `aggressive`. Consumer routers track every connection and every address asked in a small table. When it fills, the whole household slows or drops. Start at `low`, raise the intensity step by step and watch the router's connection count. A VPN avoids this because the tunnel carries the load.

</details>

## 3.4 Keep logs private
<!-- index: logs; diagnostics; torrent details -->

By default Lodestar's logs contain no torrent details. They record what Lodestar did, not what it found.

- **Leave torrent details off (recommended).** You can turn them on in **Settings → Logging**, under **Data preset**, to look into a problem. Choose **For 1 hour** or **For 24 hours** rather than **Until I turn it off**. They then go to the log file and the live log, not to `docker logs`, unless you change that under **Console** too.
- **After you logged torrent details,** delete the files that hold them: **Settings → Logging**, then **Delete files with torrent details…** under **Danger zone**. This can't be undone. Lodestar can't delete what `docker logs` or the system journal kept. If you turned details on under **Console**, don't share those logs.
- When you report a problem, open **Settings → About** and select **Show diagnostics**. Read the text, then select **Copy diagnostics**. It holds facts such as versions, the platform, memory, uptime, the number of recent errors and the names of settings you changed. It holds no setting values, paths, torrent details or logs.
- Read any log before you post it, in every version. Remove IP addresses, tokens and names.

The setup token is the one secret that appears in the log. It stops working once the admin password exists.

## 3.5 Choose how updates work
<!-- index: updates -->

Updates are off until you choose them, because checking contacts GitHub. On Docker and Unraid you update by hand. The Windows installs can also update from inside the app ([section 4.8](04-install-on-windows-and-linux.md#48-keep-lodestar-up-to-date-on-windows)).

**Recommended:** back up before every update.

To update by hand:

1. Take a backup while Lodestar runs ([section 3.7](#37-back-up-and-restore)). It is your rollback.
2. Stop the container.
3. Select the release you want. On Unraid, edit **Repository** to its exact image tag, then apply. For Compose, edit `image:` first.
   **Result:** Unraid starts the selected release with the existing data folder.
4. For Compose, run these commands in the folder containing `docker-compose.yml` on your Docker host:

    ```bash
    docker compose pull
    docker compose up -d
    ```

   **Result:** Compose starts the selected image with the existing data volume. A pinned `0.6.1` tag stays on v0.6.1 until you change it.

> [!NOTE]
> There is no wait after an update or a normal restart. Sampling begins as soon as Lodestar has found its first DHT nodes. See [section 3.8](#38-keep-the-safe-restart-check-on).

> [!WARNING]
> An update can change your library's format, and an older version can't open the new one. v0.6.1 does this to a library of v0.6.0 or v0.5.1. Back up first, and see [Go back to v0.6.0](#go-back-to-v060) or [Go back to v0.5.1](#go-back-to-v051).

Safe restart is on by default: [section 3.8](#38-keep-the-safe-restart-check-on). On Linux without Docker, update by hand: stop the service, install the verified release package, then start it again.

### Update from v0.6.0 to v0.6.1
<!-- index: update from v0.6.0; sign in again after an update -->

This update is one-way: v0.6.0 can't open your library afterwards. The search index stays as it is.

1. [Back up](#37-back-up-and-restore), and copy the backup to another disk. On the Windows portable ZIP and the Linux service, stop Lodestar first. Then copy the whole data folder, as in step 1 of [the update from v0.5.1](#update-from-v051-to-v061). That copy is your way back.
2. Check that the disk with Lodestar's data has room for a second copy of `lodestar.db`.
3. Install v0.6.1, as in step 4 of the update from v0.5.1. Windows can also use **Settings → Updates**. If Lodestar on Windows already updated itself, go on with step 4.
4. Reload any Lodestar page that was open, then sign in. Everyone signs in once more after this update. With tens of millions of torrents, the first start takes some minutes before the page opens.
5. Open **Settings**, then **About**.
   **Result:** It reads **Lodestar 0.6.1**.

In the background, Lodestar then checks every stored torrent against its content filters once. That can take a few hours on a small server. Search works meanwhile.

<a id="update-from-v051-to-v060"></a>

### Update from v0.5.1 to v0.6.1
<!-- index: update from v0.5.1; one-way update; confirm the version -->

This update is one-way: v0.5.1 can't open your library afterwards. It also rebuilds the search index once.

1. Back up first.
   - **Unraid, Docker Compose and the Windows MSI:** follow [section 3.7](#37-back-up-and-restore) while Lodestar runs, and copy the backup to another disk. On v0.5.1, the Windows command needs one line before it, in the same PowerShell window:

     ```powershell
     $env:LODESTAR_DATA_DIR = 'C:\ProgramData\Lodestar'
     ```

   - **Windows portable ZIP:** stop Lodestar with **Ctrl+C**. On another disk, make a new folder with today's date in its name, such as `Lodestar 2026-12-26`. Copy the whole `data` folder into it. Never copy over an older copy: the two would mix.
   - **Linux service:** in a terminal, paste this whole block. Replace `/mnt/backup` with a private folder that exists on another disk:

     ```bash
     COPY="/mnt/backup/lodestar-$(date +%Y%m%d-%H%M%S)" &&
     sudo systemctl stop lodestar &&
     sudo cp -aT /var/lib/private/lodestar "$COPY.part" &&
     sudo mv -T "$COPY.part" "$COPY" &&
     echo "Copy finished: $COPY"
     ```

     **Result:** The last line says `Copy finished:` and the copy's folder. Write that name down: it's your way back. Each copy gets a folder of its own, named after the date and time.

     Without that line, the copy isn't complete. Read the message above it, fix what it names and paste the block again. You can delete a folder whose name ends in `.part`.

2. Check the free space where Lodestar keeps its data. Allow twice the figure for your library, and at least 2 GB.
   - Without room for a copy of your database, v0.6.1 doesn't start. It changes nothing, and the log says how much it needs.
   - With room for the copy but not for the new index, it starts, but new torrents may not show up in search. Free some space, then restart Lodestar.

   | Torrents | Time | Extra space at the peak |
   |---|---|---|
   | 100,000 | About 1 minute | About 0.2 GB |
   | 1 million | About 8 minutes | About 2 GB |
   | 10 million | About 75 minutes | About 17 GB |

   Only the last row was measured, on a desktop PC with a slightly earlier build. The others are worked out from it. A small server takes longer.
3. Do you open Lodestar by a name with a dot, such as `lodestar.example.com`, or through a proxy? With Unraid or Docker Compose, add the name now ([section 3.1](#open-lodestar-by-a-name)). On Windows and Linux, wait until after step 4: v0.5.1 won't start with that setting in `config.toml`.
4. Install v0.6.1.
   - **Unraid:** on the **Docker** tab, select the **Lodestar** icon, then **Edit**. Set **Repository** to `ghcr.io/dvortsis/lodestar-v2:0.6.1`, then select **Apply**. Changing the tag makes Unraid download the new version. If you want to keep `:latest`, don't use **Apply**: select **Check for Updates** on the **Docker** tab, then **apply update** beside Lodestar.
   - **Docker Compose:** set `image:` to `ghcr.io/dvortsis/lodestar-v2:0.6.1`. Then run `docker compose pull`, and after it `docker compose up -d`.
   - **Windows MSI:** install the new MSI over the old one ([section 4.4](04-install-on-windows-and-linux.md#44-install-on-windows)).
   - **Windows portable ZIP:** replace everything in its folder except `data`, then start it.
   - **Linux service:** repeat steps 1 to 3 of [section 4.5](04-install-on-windows-and-linux.md#45-install-on-linux) with the new download, then run `sudo systemctl restart lodestar`. Step 3 there replaces `lodestar.service` too. If you changed yours, first put those changes in `sudo systemctl edit lodestar`.
5. Sign in, read the updated Legal Notice and select **I have read it, continue**. Until you've added the name from step 3, open Lodestar by its IP address, or at `http://localhost:8090` on the machine itself.
6. Confirm the version: open **Settings**, then **About**.
   **Result:** It reads **Lodestar 0.6.1**. If the page has no **Settings → About**, or shows another number, you're still on the old version: repeat step 4.

Search works while the index is rebuilt, more slowly and with some filters missing.

## 3.6 Know what protects the content filters and API keys
<!-- index: API keys; content filters; child-safety core -->

The child-safety core of the content filters is always on. A change that would weaken protection asks for your password and shows a plain-language warning first.

The review queue, under **Settings → Filters & Safety**, lists what the filters hold. **Confirm as abuse** there refuses that torrent from then on. It usually also refuses every torrent whose files have exactly the same sizes, so a renamed copy doesn't get in. A harmless torrent can have the same sizes: check the name and the size first.

If you confirmed one by mistake, select **Show the torrents you marked as abuse** on the same page, then **Take back**. Lodestar doesn't restore what it removed. Those torrents return only if it finds them again and no filter stops them.

The five optional packs cover malware, lures, fakes, spam and scams. They are on by default in a new install, with the unauthorised-copy pack. An install updated from v0.5.1 keeps its packs as they were.

API keys let other apps, such as [Torznab](glossary.md#torznab) clients, talk to Lodestar: see [section 7.2](07-connect-other-apps.md#72-create-a-torznab-key). Create one key per app and regenerate any key that leaks. Never use the admin password as a key.

## 3.7 Back up and restore
<!-- index: backup; restore; seal.key; data folder -->

`lodestar backup` makes a consistent copy of everything that can't be rebuilt, and it is safe while Lodestar runs. It writes a new folder `lodestar-backup-<time>` under `backups/` in the data folder, with a `README.txt` that repeats the restore steps.

**Keep each backup on another disk or share.** The `backups/` folder is on the same disk as the database. If that disk fails, or the data folder is deleted or damaged, the backups are lost with it. So copy each backup to another disk or share right after you make it. Or write it there with `--to` ([Write backups straight to another disk or share](#write-backups-straight-to-another-disk-or-share)).

- **Unraid:** a private share on the array. The [cache pool](glossary.md#cache-pool) keeps the database fast, and the array keeps the backup safe if the pool fails. A share whose **Primary storage** is a pool writes there too. So on the **Shares** tab, select the share and set **Primary storage** to **Array**. On Unraid before 6.12, set **Use cache pool** to **No**.
- **Docker Compose:** a folder on another disk of the Docker host.
- **Windows:** another drive, such as a USB drive.

Lodestar has no backup schedule yet: make a backup from the command line, as below, before each update and on a routine of your own.

Lodestar keeps the backups in `backups/` in step with the database:

- Each hour it applies to them the deletions, holds and lists it applies to the database.
- It deletes a backup 90 days after it was made, as it does the copies it takes for an update. Copy a backup off the server to keep it longer.
- Copy a backup off while Lodestar is stopped, or right after `lodestar backup` finishes.
- A backup you write elsewhere with `--to` is yours. Lodestar never changes or deletes it, and it keeps everything the database held when you made it.

| File in the backup | What it holds |
|---|---|
| `lodestar.db` | The database. It is the source of truth. |
| `auth.json` | The admin password hash and the key that signs sessions. |
| `seal.key` | The key that unseals the names Lodestar holds back for review, and that reads the database's records of hybrid torrents (torrents with two hashes). Without it, the database won't open until you run `lodestar reset-pair-records` (see [the command line](../operations.md#10-the-command-line)). |
| `config.toml` | Your settings file, if you made one. |

The search index isn't in the backup. Lodestar rebuilds it from the database. `secrets.key` isn't in it either. That file protects the secrets you entered for integrations, proxies and notification channels. After a restore to a new server, enter them again.

> [!WARNING]
> The backup holds `seal.key` and `auth.json`. Keep it on a private share. Never place it on a share that is public over SMB.

To back up on Unraid:

1. Open the Unraid terminal and paste:

    ```bash
    docker exec Lodestar /lodestar backup
    ```

   Lodestar must be running.
   **Result:** After a few log lines, the command prints the folder and what it holds, for example:

    ```text
    Backup written to /data/backups/lodestar-backup-20261115-121546
      lodestar.db    1.19 MiB
      seal.key       32 B
      auth.json      107 B
    The store holds 0 torrents (schema v27).
    The search index isn't included. After a restore, rebuild it with `lodestar reindex`.
    The folder holds secrets (seal.key, auth.json): keep it private. Its README.txt has the restore steps.
    ```

   `/data` inside the container is your **Data** folder, `/mnt/cache/appdata/lodestar`.

2. Copy that folder off the [cache pool](glossary.md#cache-pool), to a private share whose **Primary storage** is **Array** (see above). In the same terminal, replace `<backup-folder>` with the name printed and `<share>` with a private share you already have:

    ```bash
    cp -a /mnt/cache/appdata/lodestar/backups/<backup-folder> /mnt/user/<share>/
    ```

   **Result:** The copy finishes without an error.

To restore on Unraid:

1. On the Docker tab, select the **Lodestar** icon, then **Stop**.
2. Open the Unraid terminal. Delete the old write-ahead files, which belong to the old database. Check the path before you run it:

    ```bash
    rm -f /mnt/cache/appdata/lodestar/lodestar.db-wal /mnt/cache/appdata/lodestar/lodestar.db-shm
    ```

3. Copy the files from the backup, then give them to Lodestar's user.

   Lodestar can't open files that belong to someone else, and won't start. If you changed **PUID** and **PGID**, use your numbers in place of `99:100`. In the same terminal, replace `<share>` and `<backup-folder>` as before:

    ```bash
    cd /mnt/user/<share>/<backup-folder>
    cp lodestar.db seal.key auth.json /mnt/cache/appdata/lodestar/
    cd /mnt/cache/appdata/lodestar
    chown 99:100 lodestar.db seal.key auth.json
    ```

   Add `config.toml` to the `cp` and `chown` lines only if the backup has one.
4. Mark the search index for rebuild. The old index doesn't match the restored database and would show the wrong torrents. In the same terminal, run:

    ```bash
    docker run --rm -v /mnt/cache/appdata/lodestar:/data -e PUID=99 -e PGID=100 ghcr.io/dvortsis/lodestar-v2:0.6.1 reindex
    ```

   Use the same image as your container's **Repository** field. If you changed **PUID** and **PGID**, use your numbers.

   **Result:** After a few log lines, it prints `The search index is marked for rebuild.` If it says `refused` and asks you to stop Lodestar, stop it on the Docker tab. Then run the command again.

   If the data folder has no index for this version, the command prints `There's no search index yet.` instead. A folder Lodestar never started on is one example. That's fine: the start builds one. Until it's finished, searches use any index an older version left in the folder, so results can be incomplete or out of date.
5. On the Docker tab, select the **Lodestar** icon, then **Start**.
   **Result:** Lodestar rebuilds the search index from the database. Results fill in while it runs.
6. Sign out the other sessions and replace your API keys.

   The backup brings back the admin password, sessions and API keys that existed when it was made, including any key you revoked since. So sign in with the password from that time. Then:

   - Go to **Settings**, then **Security**, and select **Sign out other sessions…**.
   - Revoke every API key listed there, including any you had revoked before: the restore brings those back live.
   - Create new keys and paste them into the apps that use them.

   If you changed the admin password since the backup, change it again on the same page: the old one works until you do. Choose a long, random one, as in [section 3.2](#32-protect-the-setup-token-and-the-password). Changing it also signs out every other browser.

You can also copy the whole data folder while Lodestar is stopped. That copy includes a matching index, so step 4 doesn't apply when you restore it. After you put it back, give everything in it to Lodestar's user: `chown -R 99:100 /mnt/cache/appdata/lodestar`.

### Write backups straight to another disk or share

`lodestar backup --to <folder>` writes the backup into a folder you choose, instead of `backups/` in the data folder. In a container, you first map that folder into the container.

- **The folder must belong to Lodestar's user.** Lodestar refuses a folder that other accounts can change, with a message that says `refused: other accounts can change` and names the folder. This keeps other apps from moving or swapping the backup's files, as long as they don't run as the same user. With a [PUID](glossary.md#puid-and-pgid) that only Lodestar uses, such as `1500`, no other container does ([section 2.3](02-install-lodestar-on-unraid-and-docker.md#23-check-the-user-the-container-runs-as)).
- **The backup is yours to manage.** Lodestar never deletes a backup written with `--to`, even after 90 days. It also keeps the torrents and data you deleted after you made it. Delete old backups yourself.

On Unraid:

1. Open the Unraid terminal. Make a folder on a private share whose **Primary storage** is **Array**, give it to Lodestar's user, and close it to other accounts. Replace `<share>` with the share's name. If you changed **PUID** and **PGID**, use your numbers in place of `99:100`:

    ```bash
    mkdir -p /mnt/user/<share>/lodestar-backups
    chown 99:100 /mnt/user/<share>/lodestar-backups
    chmod 700 /mnt/user/<share>/lodestar-backups
    ```

   **Result:** The commands print nothing.

   > [!WARNING]
   > Don't run **Tools → New Permissions** on that share afterwards. It opens the folder to every account, and Lodestar then refuses it. If that happens, run the `chown` and `chmod` lines again to keep the folder Lodestar's alone.

2. On the Docker tab, select the **Lodestar** icon, then **Edit**. Select **Add another Path, Port, Variable, Label or Device** and choose **Path**. Set **Name** to `Backups`, **Container Path** to `/backups` and **Host Path** to `/mnt/user/<share>/lodestar-backups`. Select **Add**, then **Apply**.
   **Result:** Unraid recreates the container and starts it.
3. In the Unraid terminal, make the backup:

    ```bash
    docker exec Lodestar /lodestar backup --to /backups
    ```

   **Result:** It first warns that the backup is outside Lodestar's data folder. Then it prints `Backup written to /backups/lodestar-backup-<time>` and the files, as above. On the share, that folder is `/mnt/user/<share>/lodestar-backups/lodestar-backup-<time>`.

To restore it, follow the Unraid restore steps above, with `<share>/lodestar-backups` in place of `<share>`.

With Docker Compose, use a folder on another disk of the Docker host. Replace `/srv/backup-disk` with a folder on that disk. `65532` is the image's default user. If you set `PUID` and `PGID`, use your numbers:

1. In a terminal on the Docker host, make the folder, owned by Lodestar's user and closed to other accounts:

    ```bash
    sudo install -d -o 65532 -g 65532 -m 700 /srv/backup-disk/lodestar-backups
    ```

2. In `docker-compose.yml`, add this line under `volumes:`, below the `/data` line and lined up with it. Then run `docker compose up -d`:

    ```yaml
          - /srv/backup-disk/lodestar-backups:/backups
    ```

3. Make the backup in the same terminal:

    ```bash
    docker exec lodestar /lodestar backup --to /backups
    ```

   **Result:** It warns that the backup is outside Lodestar's data folder, then prints `Backup written to /backups/lodestar-backup-<time>`. On the host, it's in `/srv/backup-disk/lodestar-backups`.

To restore it, follow the Compose restore steps below. In step 3, replace `$PWD/<backup-folder>` with `/srv/backup-disk/lodestar-backups/<backup-folder>`.

### Back up and restore with Docker Compose
<!-- index: backup Docker; named volume backup; docker cp; restore Docker -->

With Compose and the recommended [named volume](glossary.md#named-volume-and-bind-mount), Docker keeps the data in a volume, not in a folder you browse. The commands below copy files in and out of it. Run them on the Docker host, in the folder that holds `docker-compose.yml`.

- **The volume's name:** the commands assume that folder is named `lodestar`, so the volume is `lodestar_lodestar-data`. Run `docker volume ls` to see yours, and use its name if it differs.
- **A bind mount** (`./data:/data`): the data is already in `./data`. Follow the Unraid steps above with that folder, your `PUID` and `PGID` (`65532` unless you set them) in place of `99:100`, and the Compose `reindex` command below.

To back up, follow the two steps below. Or write the backup straight to another disk of the Docker host instead ([Write backups straight to another disk or share](#write-backups-straight-to-another-disk-or-share)).

1. In a terminal on the Docker host, make the backup. Lodestar must be running:

    ```bash
    docker exec lodestar /lodestar backup
    ```

   **Result:** It prints `Backup written to /data/backups/lodestar-backup-<time>`, the files and the restore hint, as on Unraid.

2. In the same terminal, copy the folder out of the volume, into the current folder. Replace `<backup-folder>` with the name printed, such as `lodestar-backup-20261115-121546`:

    ```bash
    docker cp lodestar:/data/backups/<backup-folder> .
    ```

   **Result:** The command ends without an error, and `ls <backup-folder>` shows `README.txt`, `auth.json`, `lodestar.db` and `seal.key`. Move that folder somewhere private on another disk: it holds the secrets in `seal.key` and `auth.json`.

To restore, with the backup folder in the current folder:

1. In a terminal in the folder with `docker-compose.yml`, stop Lodestar:

    ```bash
    docker compose stop lodestar
    ```

2. In the same terminal, delete the old write-ahead files, which belong to the old database:

    ```bash
    docker run --rm -v lodestar_lodestar-data:/data busybox:1.36 rm -f /data/lodestar.db-wal /data/lodestar.db-shm
    ```

   The image has no shell, so these steps use the small `busybox` image to reach the volume. **Result:** The command prints nothing.
3. In the same terminal, copy the files from the backup into the volume, then give them to Lodestar's user. `65532` is the image's default user. If you set `PUID` and `PGID`, use your numbers:

    ```bash
    docker run --rm -v lodestar_lodestar-data:/data -v "$PWD/<backup-folder>":/backup:ro busybox:1.36 cp /backup/lodestar.db /backup/seal.key /backup/auth.json /data/
    docker run --rm -v lodestar_lodestar-data:/data busybox:1.36 chown 65532:65532 /data/lodestar.db /data/seal.key /data/auth.json
    ```

   **Result:** Both commands print nothing. If the backup has a `config.toml`, add `/backup/config.toml` to the first command, before `/data/`, and `/data/config.toml` to the end of the second.
4. In the same terminal, mark the search index for rebuild:

    ```bash
    docker compose run --rm lodestar reindex
    ```

   **Result:** It prints `The search index is marked for rebuild.` If it says `refused` and that the store is open in another process, Lodestar is still running: repeat step 1.

   If the data folder has no index for this version, the command prints `There's no search index yet.` instead. A folder Lodestar never started on is one example. That's fine: the start builds one. Until it's finished, searches use any index an older version left in the folder, so results can be incomplete or out of date.
5. Start Lodestar in the same terminal:

    ```bash
    docker compose start lodestar
    ```

   **Result:** Lodestar rebuilds the search index from the database. Then sign out the other sessions and replace your API keys, as in step 6 of the Unraid restore.

### Back up and restore on Windows
<!-- index: backup on Windows; restore on Windows; ProgramData -->

On Windows, `lodestar backup` finds the data folder by itself, so you don't need to set `LODESTAR_DATA_DIR`:

- **Installed (the MSI):** the service's folder, `C:\ProgramData\Lodestar`. If that folder isn't private, the command refuses, as the service does, and says how to fix it.
- **Portable:** the `data` folder beside `lodestar.exe`, when you run it from that folder.

If you choose where the backup goes with `--to`, choose a folder on an NTFS drive. A FAT32 or exFAT drive, such as many USB sticks, can't keep the backup private, so the backup stops there. Lodestar never changes or deletes a backup written with `--to`. Keep it private, and delete it once you're done with it.

If the command says `no store at`, it names the folder it looked in. In the same PowerShell, point it at the folder that holds `lodestar.db` with this line, here for `D:\Lodestar`. Then run the backup command again.

```powershell
$env:LODESTAR_DATA_DIR = 'D:\Lodestar'
```

To back up an installed Lodestar (the MSI):

1. From Start, open **PowerShell** with **Run as administrator**. Only administrators and the service can open the data folder.
2. Paste this in PowerShell:

    ```powershell
    & 'C:\Program Files\Lodestar\lodestar.exe' backup
    ```

   Lodestar can keep running.
   **Result:** The command prints `Backup written to` and a folder under `C:\ProgramData\Lodestar\backups`, with the files it holds, as on Unraid.
3. Copy that folder to a private place off this PC, for example a USB drive. In the same PowerShell, replace `<backup-folder>` with the name printed and `E:\` with your drive:

    ```powershell
    Copy-Item -Recurse 'C:\ProgramData\Lodestar\backups\<backup-folder>' 'E:\'
    ```

   **Result:** The copy finishes without an error.
4. Delete the copy left in `C:\ProgramData\Lodestar\backups` once it's safe elsewhere. It holds `auth.json` and `seal.key`, the keys listed above. In the same PowerShell, replace `<backup-folder>` as before:

    ```powershell
    Remove-Item -Recurse 'C:\ProgramData\Lodestar\backups\<backup-folder>'
    ```

You can skip steps 3 and 4 and write the backup straight to the other drive with `--to`. Replace `E:\` with your drive, which must be NTFS. In the same PowerShell, paste:

```powershell
& 'C:\Program Files\Lodestar\lodestar.exe' backup --to 'E:\Lodestar backups'
```

**Result:** It warns that the backup is outside Lodestar's data folder, then prints `Backup written to E:\Lodestar backups\lodestar-backup-<time>`. Only you, `SYSTEM` and Administrators can open it. Lodestar never deletes it: delete old backups yourself.

To restore an installed Lodestar:

1. Open **PowerShell** with **Run as administrator**. In that PowerShell, stop the service:

    ```powershell
    Stop-Service Lodestar
    ```

2. Delete the old write-ahead files, which belong to the old database. Check the paths, then run this in the same PowerShell:

    ```powershell
    Remove-Item -Force -ErrorAction SilentlyContinue 'C:\ProgramData\Lodestar\lodestar.db-wal', 'C:\ProgramData\Lodestar\lodestar.db-shm'
    ```

3. Copy the files from the backup. Add `config.toml` to the list only if the backup has one. In the same PowerShell, replace `E:\<backup-folder>` with where your backup is:

    ```powershell
    Copy-Item 'E:\<backup-folder>\lodestar.db', 'E:\<backup-folder>\seal.key', 'E:\<backup-folder>\auth.json' 'C:\ProgramData\Lodestar\'
    ```

4. In the same PowerShell, mark the search index for rebuild:

    ```powershell
    & 'C:\Program Files\Lodestar\lodestar.exe' reindex
    ```

   **Result:** It prints `The search index is marked for rebuild.` If it says `refused`, the service is still running: repeat step 1.

   If the data folder has no index for this version, the command prints `There's no search index yet.` instead. A folder Lodestar never started on is one example. That's fine: the start builds one. Until it's finished, searches use any index an older version left in the folder, so results can be incomplete or out of date.
5. Start the service in the same PowerShell:

    ```powershell
    Start-Service Lodestar
    ```

   **Result:** Lodestar rebuilds the search index from the database. Then sign out the other sessions and replace your API keys, as in step 6 of the Unraid restore.

A portable copy works the same way from its own folder. Open PowerShell in the folder that holds `lodestar.exe` and run `.\lodestar.exe backup`; the backup goes under `data\backups`. To restore, stop Lodestar (**Ctrl+C** in its window) and delete `data\lodestar.db-wal` and `data\lodestar.db-shm`. Copy the files from the backup into `data`, run `.\lodestar.exe reindex`, then run **Start Lodestar.cmd** again.

### Go back to v0.6.0
<!-- index: go back to v0.6.0; rollback; pre-v27 -->

> [!WARNING]
> Going back brings back security problems that v0.6.1 fixes. Go back only if v0.6.1 doesn't work for you, and update again as soon as you can.

v0.6.0 can't open the library once v0.6.1 has started on it. Before it changed your library, v0.6.1 saved a copy in the data folder, as `lodestar.pre-v27.db`.

What going back costs:

- **Torrents found since the update are lost.** Ones you deleted stay deleted.
- **Most settings go back** to what they were before the update. The VPN interface and each source's network setting stay as they are now. A rollback done by a newer version keeps your settings ([section 4.8](04-install-on-windows-and-linux.md#what-a-rollback-brings-back)).
- **The search index is rebuilt.** At 10 million torrents, that took over an hour in a test. A small server takes longer. Results fill in while it runs.
- **Disk space.** The copy from before the update and the database you leave are both kept for 90 days. Each is about the size of `lodestar.db`.

> [!WARNING]
> **Did you go back before, or restore a v0.6.0 backup after the update?** Then the folder can hold more than one copy, such as `lodestar.pre-v27.1.db`. `lodestar.pre-v27.db` can be the older one.
>
> After step 1, list the copies. The command changes nothing, and shows the date each was taken:
>
> - **Unraid:** `docker run --rm -v /mnt/cache/appdata/lodestar:/data -e PUID=99 -e PGID=100 ghcr.io/dvortsis/lodestar-v2:0.6.1 rollback`, with your own numbers if you changed them.
> - **Docker Compose:** `docker compose run --rm lodestar rollback`
> - **Windows:** `& 'C:\Program Files\Lodestar\lodestar.exe' rollback`
>
> In step 2, use the newest one whose name starts with `lodestar.pre-v27`. A copy whose name starts with `lodestar.pre-v13` holds your v0.5.1 library: that one is for [v0.5.1](#go-back-to-v051).

1. Stop Lodestar, as in step 1 of [Go back to v0.5.1](#go-back-to-v051).
2. Put the old library back with step 2 of that section. In its command, use the image tag `:0.6.1` and the file `lodestar.pre-v27.db`, or the newest one from the list. On the Windows portable ZIP and the Linux service, put back the copy you made before the update instead.
   **Result:** It prints `Restored lodestar.pre-v27.db.`, or the name you used, and the name of the copy it keeps of the newer library.
3. Install v0.6.0 again, and start it.
   **Result:** Your password works, and **Settings → About** reads **Lodestar 0.6.0**.

### Go back to v0.5.1
<!-- index: go back to an older version; rollback; pre-v13 -->

> [!WARNING]
> Going back brings back security problems that later versions fix. Go back only if v0.6.1 doesn't work for you, and tell us why at <https://github.com/dvortsis/lodestar-v2/issues>. Torrents found since the update are lost.

#### With Unraid, Compose or the MSI installer

The update from v0.5.1 saved a copy in the data folder before it changed your library, as `lodestar.pre-v13.db`. Lodestar keeps that copy for 90 days. Restore it with v0.6.1, not v0.5.1: only the newer version carries over what you deleted or blocked since the update.

> [!WARNING]
> **Did you go back before, or restore a v0.5.1 backup after the update?** Then the folder can hold more than one copy. `lodestar.pre-v13.db` can be the older one.
>
> After step 1, list the copies. The command changes nothing, and shows the date each was taken:
>
> - **Unraid:** `docker run --rm -v /mnt/cache/appdata/lodestar:/data -e PUID=99 -e PGID=100 ghcr.io/dvortsis/lodestar-v2:0.6.1 rollback`, with your own numbers if you changed them.
> - **Docker Compose:** `docker compose run --rm lodestar rollback`
> - **Windows:** `& 'C:\Program Files\Lodestar\lodestar.exe' rollback`
>
> In step 2, use the newest one whose name starts with `lodestar.pre-v13`. A copy whose name starts with `lodestar.pre-v27` holds a v0.6.0 library: that one is for [v0.6.0](#go-back-to-v060).

1. Stop Lodestar. On Unraid, select its icon on the **Docker** tab, then **Stop**. With Compose, run `docker compose stop lodestar`. On Windows, run `Stop-Service Lodestar` in PowerShell opened with **Run as administrator**.
2. Put the old library back. `--yes` answers the question it would ask, so it works in any terminal.
   - **Unraid,** in the terminal. If you changed **PUID** and **PGID**, use your numbers:

     ```bash
     docker run --rm -v /mnt/cache/appdata/lodestar:/data -e PUID=99 -e PGID=100 ghcr.io/dvortsis/lodestar-v2:0.6.1 rollback lodestar.pre-v13.db --yes
     ```

   - **Docker Compose,** in the folder that holds `docker-compose.yml`, with `image:` still on v0.6.1:

     ```bash
     docker compose run --rm lodestar rollback lodestar.pre-v13.db --yes
     ```

   - **Windows,** in the same PowerShell:

     ```powershell
     & 'C:\Program Files\Lodestar\lodestar.exe' rollback lodestar.pre-v13.db --yes
     ```

   **Result:** It prints `Restored lodestar.pre-v13.db.`, or the name you used, and the name of the copy it keeps of the newer library.
3. If you added `allowed_hosts` or `interface` to `config.toml` after the update, take those lines out: v0.5.1 won't start with them.
4. **Do you use VPN interface?** v0.5.1 doesn't have that setting. Before you start v0.5.1, turn on the kill switch in your VPN app. On Docker and Unraid, you can run Lodestar through a VPN container instead ([route A](#route-a-run-lodestar-through-gluetun-or-another-vpn-container)).
5. Install v0.5.1 again. On Unraid, set **Repository** to `ghcr.io/dvortsis/lodestar-v2:0.5.1`, then **Apply**. With Compose, set `image:` to the same, then run `docker compose up -d`. On Windows, install the [v0.5.1 MSI](https://github.com/dvortsis/lodestar-v2/releases/tag/v0.5.1) over the newer one.
   **Result:** You sign in with your current password. Lodestar rebuilds the search index, so results fill in while it runs.

#### On the Windows portable ZIP or the Linux service

Use the copy you made before the update. What you deleted or blocked since then comes back, so block it again.

1. Put your copy back.
   - **Windows portable ZIP:** stop Lodestar with **Ctrl+C**. Rename the `data` folder beside `lodestar.exe`, for example to `data newer 2026-12-26`. Then copy the `data` folder from your copy to its place. Never copy it over the old one: the two would mix.
   - **Linux service:** in a terminal, list your copies, with your own folder in place of `/mnt/backup`:

     ```bash
     sudo ls -1 /mnt/backup
     ```

     Choose the last one from before the update. Its name holds the date and time, such as `lodestar-20261226-031500`. One that ends in `.part` isn't complete. A copy made with an older version of this guide can have another name, such as `lodestar-v0.5.1`.

     In the same terminal, paste this whole block, with your copy's folder in the first line:

     ```bash
     COPY="/mnt/backup/<your-copy>"
     NOW="$(date +%Y%m%d-%H%M%S)"
     if [ "${COPY%.part}" = "$COPY" ] && sudo test -f "$COPY/lodestar.db"; then
       sudo systemctl stop lodestar &&
       sudo cp -aT "$COPY" "/var/lib/private/lodestar-back-$NOW" &&
       sudo mv -T /var/lib/private/lodestar "/var/lib/private/lodestar-newer-$NOW" &&
       sudo mv -T "/var/lib/private/lodestar-back-$NOW" /var/lib/private/lodestar &&
       echo "Your copy is back. The newer library is in /var/lib/private/lodestar-newer-$NOW"
     else
       echo "No complete copy of Lodestar in $COPY. Nothing was changed."
     fi
     ```

     **Result:** The last line says `Your copy is back.` The newer library stays beside it until you delete it.

     Without that line, your library is still the newer one, in its place or in a folder whose name starts with `lodestar-newer-`. Fix what the message names, such as a full disk, and paste the block again. You can delete a folder whose name starts with `lodestar-back-`.
2. **Do you use VPN interface?** v0.5.1 doesn't have that setting. Before you start v0.5.1, turn on the kill switch in your VPN app.
3. Install the [v0.5.1 download](https://github.com/dvortsis/lodestar-v2/releases/tag/v0.5.1) the way you installed v0.6.1, and start it.
   **Result:** Lodestar runs v0.5.1 with your library from before the update.

#### If you update to v0.6.1 again later

Going back removed most settings you made since the first update. If you used **VPN interface**, check it in **Settings → Crawler**, then restart Lodestar.

### Rebuild the search index
<!-- index: reindex; rebuild index; lodestar reindex -->

The search index is built from the database, so it can always be rebuilt. Do it after a restore, or when search shows torrents the database doesn't have. Lodestar must be stopped: a running Lodestar refuses, with a message that says so, and changes nothing.

| Where | Commands |
|---|---|
| Docker Compose | `docker compose stop lodestar`, then `docker compose run --rm lodestar reindex`, then `docker compose start lodestar` |
| Unraid | Stop **Lodestar** on the Docker tab. In the terminal, run `docker run --rm -v /mnt/cache/appdata/lodestar:/data -e PUID=99 -e PGID=100 ghcr.io/dvortsis/lodestar-v2:0.6.1 reindex`, with your **PUID** and **PGID** if you changed them, then start **Lodestar** again. |
| Windows (the MSI) | In PowerShell opened with **Run as administrator**: `Stop-Service Lodestar`, then `& 'C:\Program Files\Lodestar\lodestar.exe' reindex`, then `Start-Service Lodestar` |

**Result:** The command prints `The search index is marked for rebuild.` If there's no index for this version yet, it prints `There's no search index yet.` instead. At the next start, Lodestar builds a new index from the database. Results fill in while it runs.

Until the new index is finished, searches use any index an older version left in the data folder. Results can be incomplete or out of date until then.

### Keep the data folder owner-only
<!-- index: data folder permissions; chmod; folder mode -->

The data folder holds the store, the search index and your settings. Only Lodestar's own user should be able to open it, so Lodestar keeps it owner-only. That's mode 700: only the owner can read, write or open it. That's the safe choice because the folder holds your library, settings and keys, and no other account needs it.

- **A folder Lodestar creates** is owner-only from the start.
- **A folder Lodestar's user owns** is made owner-only at the next start, if it's plainly Lodestar's: empty, or holding Lodestar's files. In Docker and on Unraid with `PUID`/`PGID`, Lodestar hands the folder to that user first.
- **A folder that belongs to another user, or that other users can write in,** stops the start. The log names the folder and says what to change. If the owner is the problem, see [section 2.3](02-install-lodestar-on-unraid-and-docker.md#if-the-data-folder-belongs-to-another-user).
- **Any other folder that isn't plainly Lodestar's own** is never changed. That's a folder root owns, a link, or a folder holding other files, such as a whole share. If other users can read it, Lodestar logs one warning at start. The warning gives the folder's path and says "the data folder can be read by other users".

If you see that warning, give the folder to Lodestar's user. Don't run `chmod 700` as the folder's owner instead. Lodestar reaches a folder root owns through the group or other permissions, so that would lock it out.

1. Find the folder in the warning, for example the folder you set in `LODESTAR_DATA_DIR`. Check it holds only Lodestar's files, not a whole share or a home folder. If it doesn't, point Lodestar at a folder of its own. If the path is a link (`ls -ld` shows `->`), set `LODESTAR_DATA_DIR` to the folder it points to.
2. Give the folder to Lodestar's user:
   - **Docker or Unraid:** set `PUID` and `PGID` to the user and group Lodestar should run as, and don't use `--user`. Lodestar hands the folder over itself. If you must use `--user`, give the folder to that user ID instead.
   - **Linux without Docker:** run this in a terminal, with Lodestar's user and group and your folder's path:
     ```bash
     sudo chown lodestar:lodestar /path/to/lodestar-data
     ```
3. Restart Lodestar.

   **Result:** Lodestar makes the folder owner-only, and the next start logs no warning.

Unraid's appdata backup runs as root, so it can still copy the folder. On Windows, the installed service's folder `C:\ProgramData\Lodestar` is already limited to SYSTEM, Administrators and the service ([chapter 4](04-install-on-windows-and-linux.md)). A portable copy makes its `data` folder private when it starts, if the folder is plainly Lodestar's and belongs to your account. Otherwise it leaves the folder as it is and logs one warning.

## 3.8 Keep the safe restart check on
<!-- index: safe restart; restart record; witness folder -->

Lodestar asks each DHT node for a list of torrents, and a node tells Lodestar how long to wait before asking it again. [**Safe restart**](glossary.md#safe-restart) keeps those waiting times across a restart, so Lodestar doesn't spend its first hours re-asking nodes it already has samples from.

What it does:

- When Lodestar stops cleanly, it saves a [restart record](glossary.md#restart-record). At the next start it checks that the record and the data folder still belong together. If the check passes, it restores the waiting times and carries on.
- If the check fails, Lodestar restores nothing and **samples at once**. A failed check never delays sampling. A first install, a crash and an image update all sample at once.
- Sampling starts once Lodestar has found its first DHT nodes. It may hold for up to 10 seconds first, while it loads the restart record.
- If Lodestar keeps crashing and restarting, it waits up to a minute after its last start before asking the network again. That stops a restart loop from asking the same nodes over and over.

**Recommended:** leave it on. It is on by default, and there is nothing to set up. To turn it off, set `safe_restart = false` under `[dht]` in `config.toml`, or the variable `LODESTAR_DHT_SAFE_RESTART=false`. Off, Lodestar still samples at once after every start; it re-asks some nodes early.

Where the restart record is kept, in a folder **outside** the data folder:

| Install | Restart record folder |
|---|---|
| Linux service | `/var/lib/lodestar-witness` |
| Windows service | `C:\ProgramData\Lodestar-witness` |
| Docker and Unraid | `/var/lib/lodestar-witness`, inside the container |
| Portable copy or `./lodestar serve` by hand | Linux: `~/.local/state/lodestar` (or `$XDG_STATE_HOME/lodestar`). Windows: `%LOCALAPPDATA%\Lodestar\witness` |

On Docker and Unraid the folder is part of the container, not a volume.

An image update, or editing the template and selecting **Apply**, replaces the container, so the record is lost once. The next start then samples at once and loses only that run's restored waiting times. 

**Don't map this folder to a volume or to appdata.** Unraid's appdata backup would then copy it together with `/data` and defeat the check.

**Keep that folder out of backups taken with the data folder.** The check works because the record and the data folder must agree.

If you restore an old data folder together with its old record, the two agree again. Lodestar can't tell the data went back in time. A home-folder backup of a portable copy can catch the record too, so leave that folder out.

Back up only the data folder ([section 3.7](#37-back-up-and-restore)). An old copy of the whole folder then fails the check, and Lodestar samples at once. A backup made with `lodestar backup` doesn't hold these waiting times, so restoring one doesn't bring old ones back.

> [!NOTE]
> Safe restart saves effort. It doesn't make the index fill faster. The index grows over days and weeks.

## 3.9 Check your understanding

1. A friend wants to open Lodestar from work. What do you set up, and what do you not do?
2. What does forwarding UDP `6881` on your router change, and what does it not change?
3. Why must a backup stay on a private share, and what does a restore bring back that you should know about?

> [!TIP]
> **Key takeaways**
> - Never forward port `8090`. Use a VPN for remote access. Forwarding `6881` over UDP is optional, and opens that port to the internet.
> - Make the admin password long and random: at least 16 characters from a password manager, or at least four random words.
> - Lodestar answers only to names it knows. Add the names you use, no wildcards, and restart.
> - A VPN is optional. Use a VPN container on Docker and Unraid, or **VPN interface** with a system-wide VPN on Windows and Linux. **VPN down** means Lodestar stopped crawling to keep your traffic on the VPN.
> - Run `lodestar backup`, keep the result private and copy it off the cache pool.
> - Safe restart is on by default. A failed check only means sampling starts at once. Keep its folder out of data-folder backups.

<!-- nav:start -->
---

[← Chapter 2: Install on Unraid and Docker](02-install-lodestar-on-unraid-and-docker.md) · [Contents](README.md#contents) · [Chapter 4: Install on Windows and Linux →](04-install-on-windows-and-linux.md)
<!-- nav:end -->
