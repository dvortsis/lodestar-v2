# Chapter 2: Install on Unraid and Docker

This chapter installs Lodestar from the Unraid template or with Docker Compose, then takes you through first run.

> [!IMPORTANT]
> This guide covers v0.6.1. Use image `ghcr.io/dvortsis/lodestar-v2:0.6.1` to stay on this release. The `latest` tag follows stable releases; `nightly` follows development.

> [!WARNING]
> **Update to v0.6.1:** it fixes security problems in v0.6.0 and v0.5.1. [Back up first](03-keep-lodestar-safe.md#37-back-up-and-restore): an older version can't open your library after the update. The [release notes](../releases/v0.6.1.md) have the steps.
>
> Keep Lodestar's web page (port 8090 by default) on your home network, also after the update. Don't forward that port on your router or open it to the internet. To reach Lodestar away from home, use a [VPN](glossary.md#vpn) to your home network, such as WireGuard or Tailscale ([how](03-keep-lodestar-safe.md#31-keep-the-web-ui-off-the-internet)).

> [!NOTE]
> **What you will learn**
> - Install Lodestar from the Unraid template with the data folder on a pool.
> - Set the template fields to their recommended values.
> - Give Lodestar a [PUID](glossary.md#puid-and-pgid) of its own, so its data folder stays private to it.
> - Install with Docker Compose.
> - Create the admin password with the [setup token](glossary.md#setup-token).

## 2.1 Install with the Unraid template
<!-- index: Unraid; template; Community Applications -->

Lodestar's template is `packaging/unraid/lodestar.xml`. Community Applications doesn't list Lodestar yet **(planned)**, so you add the template by hand once.

To install from the template:

1. Open the Unraid terminal (the **>_** icon at the top right of the web UI).
2. Paste this command in the terminal to download the template:

    ```bash
    wget -O /boot/config/plugins/dockerMan/templates-user/lodestar.xml https://github.com/dvortsis/lodestar-v2/raw/v0.6.1/packaging/unraid/lodestar.xml
    ```

   **Result:** The command ends without an error.
3. Open the **Docker** tab and select **Add Container**.
4. In **Template**, choose **Lodestar** under **User templates**.
   **Result:** The form shows **Web UI**, **DHT / peers (UDP)** and **Data**.
5. Set **Repository** to `ghcr.io/dvortsis/lodestar-v2:0.6.1`. Check the remaining fields against [section 2.2](#22-settings-in-the-unraid-template).
6. Select **Apply**.
   **Result:** Unraid pulls the image and starts the [container](glossary.md#container). A **Lodestar** icon appears on the Docker tab.

![Unraid template form showing Web UI, DHT UDP port and Data pool path](images/unraid-template-illustration.svg)
*Figure 2.1: The three main fields in the Unraid template, with Data outlined on `/mnt/cache`. Illustration, not a live screenshot.*

Then check the user in [section 2.3](#23-check-the-user-the-container-runs-as) and finish with [section 2.5](#25-create-the-admin-password).

> [!WARNING]
> Don't choose the **Lodestar-gluetun** template unless a gluetun [VPN](glossary.md#vpn) container already runs. It has no network of its own. [Chapter 3](03-keep-lodestar-safe.md#33-use-a-vpn-optional) explains it.

## 2.2 Settings in the Unraid template
<!-- index: template fields; appdata; Intensity -->

Fields marked *advanced* appear after you select **Show more settings**.

### Web UI

The port your browser uses to open Lodestar. The template maps host port `8090` to container port `8090`.

**Recommended:** `8090`. Change the host side only if another app uses it. Keep the container side at `8090`.

**Unsafe:** Forwarding this port on your router. Keep it on your home network and use a VPN instead. [Chapter 3](03-keep-lodestar-safe.md#31-keep-the-web-ui-off-the-internet) says why.

**Safe to change later:** Yes. Edit the container, change the host port and apply.

### DHT / peers (UDP)

The port Lodestar uses to talk to the [DHT](glossary.md#dht). It is [UDP](glossary.md#udp), not TCP.

**Recommended:** `6881` on the Unraid side. Don't forward this port on your router: Lodestar works without that. Forwarding gives better reach, but it opens the port to the internet. DHT peers see your IP address either way, unless you use a VPN ([section 3.3](03-keep-lodestar-safe.md#33-use-a-vpn-optional)).

**Safe to change later:** Yes.

### Peers (TCP) (advanced)

Reserved for incoming peer connections **(planned)**. Lodestar only makes outbound fetches today, so nothing listens here.

**Recommended:** leave it on `6881`. Don't forward it.

### Cluster (TCP) (advanced)
<!-- index: Cluster port -->

The port [workers](glossary.md#worker) connect to. Workers come with 1.0, so nothing uses this field in v0.6.1.

**Recommended:** leave it empty.

### Data

The folder where Lodestar keeps its index, database and settings. It is the one folder that survives an update, because a container is rebuilt on every update. Lodestar needs no other folder mapped: everything lives here. A template from v0.5.1 still shows **Hot path** and **Cold path** under **Advanced View**. Leave both empty, because Lodestar doesn't use them.

**Recommended:** `/mnt/cache/appdata/lodestar`. Use a pool path (`/mnt/cache/...` or `/mnt/<pool>/...`), not `/mnt/user/...`. The `/mnt/user` path goes through Unraid's [FUSE](glossary.md#fuse) layer, which is slow for this workload and risky for [SQLite](glossary.md#sqlite).

**Unsafe:** A path on the array or under `/mnt/user`. Use your [cache pool](glossary.md#cache-pool) instead.

**Safe to change later:** Only by moving the folder. Stop the container, copy the folder, change the field and start it.

### Companion files
<!-- index: Companion files -->

A folder outside **Data** where Lodestar saves one small file on every start: firewall rules for gluetun, a VPN container. [Companions](glossary.md#companion) themselves come with 1.0.

**Recommended:** leave it as it is. Without gluetun, the file does nothing. With gluetun, [section 3.3](03-keep-lodestar-safe.md#33-use-a-vpn-optional) uses it.

**Unsafe:** a folder inside **Data**, or one that holds **Data**. Lodestar doesn't save the file there. Use a folder of its own instead.

**Safe to change later:** Yes. If you empty the field, Lodestar still starts, and only skips the file.

### PUID and PGID (advanced)

The user ID and group ID Lodestar runs as. The [PUID and PGID](glossary.md#puid-and-pgid) decide who owns the files in **Data**. On start, Lodestar makes **Data** belong to this user and then gives up root for good.

**Recommended:** a PUID that only Lodestar uses, such as `1500`, with PGID left at `100` (`users`). A user ID that only Lodestar uses keeps its data folder private to it, even from other containers. The `users` group keeps the shares Lodestar reads, such as a watch folder, working as before. Section 2.3 shows how. `99` and `100`, Unraid's `nobody` and `users`, also work.

**Unsafe:** `0`. That is root, and Lodestar refuses to start with it. Use a number of its own, or `99` and `100`, instead.

**Safe to change later:** Yes. Lodestar makes **Data** belong to the new user on the next start.

### TZ (advanced)

The server's time zone. It sets the time zone of the update [install window](glossary.md#install-window) and when the [digest](glossary.md#digest) goes out (its **Digest hour**). Log timestamps stay in UTC whatever you set.

**Recommended:** your own time zone, as a name from the time zone list, such as `Europe/Berlin` or `America/New_York`. Then the digest and updates come at the hours you chose. If unsure, leave `Etc/UTC`, and pick those hours in UTC.

- **Unraid:** select **Show more settings** in the template, and type the name in **TZ**.
- **Docker Compose:** in `docker-compose.yml`, change the line under `environment:` to your zone:

  ```yaml
  TZ: Europe/Berlin
  ```

  Then run `docker compose up -d` in the folder containing `docker-compose.yml`.

**Unsafe:** a misspelled name. If Lodestar can't find the zone you set, it works in UTC. Copy the name exactly from the list.

**Safe to change later:** Yes. It applies when the container restarts.

### Intensity (advanced)

How hard the crawler works: `low`, `balanced` or `aggressive`. Balanced opens about 400 [metadata](glossary.md#metadata) connections at once. Aggressive opens about 1000.

**Recommended:** `balanced`. Start at `low` if your network slows down.

**Unsafe:** `aggressive` can fill a home router's connection table, which slows the whole household. Use `balanced` or `low` instead.

**Safe to change later:** Yes, in the template. Apply the change and the container restarts. While the field has a value, the app shows the setting but can't change it. Don't leave the field empty: up to v0.6.1, Lodestar won't start. **(Newer than v0.6.1)** An empty field means that you choose the intensity in the app, in **Settings → Crawler**.

### Allowed host names (advanced)
<!-- index: Allowed host names (template) -->

Names you open Lodestar by, such as `lodestar.example.com`. You need it only for a name with a dot: from a reverse proxy, dynamic DNS or Tailscale, or your router's own, such as `nas.fritz.box`. The server's IP address, a one-word name such as `tower`, and names ending in `.local` or `.lan` always work.

**Recommended:** leave it empty, unless you use such a name. [Open Lodestar by a name](03-keep-lodestar-safe.md#open-lodestar-by-a-name) says how to fill it in.

**Safe to change later:** Yes. Apply the change and the container restarts. Type bare names only: with an entry such as `https://example.com`, Lodestar won't start.

### Log level (advanced)

The templates have no Log level field. The optional custom container variable
`LODESTAR_LOG` sets how much Lodestar logs on every output: `error`, `warn`, `info` or `debug`.
Change this variable in the container configuration and restart to apply it.
If you add this variable to the container configuration, use `LODESTAR_LOG` as its key.
While it's set, the log levels in **Settings → Logging** are read-only.

**Recommended:** leave it unset; the default is `info`. Logs hold no torrent details by default.

## 2.3 Check the user the container runs as
<!-- index: PUID; PGID; file owner; permissions -->

Lodestar starts as root for a moment only to switch to the user in **PUID** and **PGID**. It makes the **Data** folder that user's own, then drops root. You don't change owners yourself.

To check the user:

1. On the Docker tab, select the **Lodestar** icon, then **Edit**.
2. Turn on **Advanced View** at the top right.
3. Check **PUID** and **PGID**.
   **Result:** They show `99` and `100`, the template's defaults, or the numbers you chose.

![Unraid Advanced View showing PUID 99 and PGID 100 fields](images/unraid-puid-pgid-illustration.svg)
*Figure 2.2: PUID and PGID in Advanced View set to Unraid's nobody and users defaults. Illustration, not a live screenshot.*

> [!CAUTION]
> Never set **PUID** or **PGID** to `0`. That is root, so a bug in Lodestar could change anything on your server.

### Give Lodestar its own user ID (recommended)

A user ID is the number Linux uses to decide who owns a file. Give Lodestar a number that nothing else on your server uses. Its data folder then stays private to Lodestar, even from other containers.

1. Choose a number that you haven't used for another container or an Unraid user, such as `1500`. Leave **PGID** at `100`.
   Unraid keeps no list of the numbers containers use. Check the **PUID** of each other container in **Advanced View** if you're not sure.
2. Optional: check that no Unraid user has the number. In the terminal, run:

    ```bash
    grep -E '^[^:]*:[^:]*:1500:' /etc/passwd
    ```

   **Result:** Nothing is printed. If a line is printed, choose another number.
3. On the Docker tab, select the **Lodestar** icon, then **Edit**, and turn on **Advanced View**.
4. Set **PUID** to your number, leave **PGID** at `100`, then select **Apply**.
   **Result:** The container restarts. On start, Lodestar makes **Data** belong to the new user. You don't change owners yourself.
5. If you installed the **Lodestar-gluetun** template instead, do steps 3 and 4 on the **Lodestar-gluetun** container.

To undo it, set **PUID** back to `99` and apply. Lodestar makes **Data** belong to that user again on start.

> [!NOTE]
> Folders Lodestar uses outside **Data**, such as a watch folder, are reached through the `users` group. If the log shows a warning that one can't be read or written, check the folder. Its group should be `users`, and the group should be able to read and write it. Never change the owner of `appdata` or of a whole share to fix it.

#### A worker

Workers come with 1.0. A [worker](glossary.md#worker) doesn't take over its **State path** on its own when the number changes, so you hand it over first. On a worker on another server, choose a number that server doesn't use.

> [!CAUTION]
> Type the worker's **State path** exactly, such as `/mnt/cache/appdata/lodestar-worker`. Never run the command on `/mnt/user`, `/mnt/cache/appdata` or a whole share: it changes the owner of everything inside. Run it only on the worker's own folder instead.

1. On the Docker tab, select the **Lodestar-worker** icon, then **Stop**.
2. In the terminal, give the **State path** to your number:

    ```bash
    chown -R 1500:100 /mnt/cache/appdata/lodestar-worker
    ```

   Use your number and your **State path**. **Result:** Nothing is printed.
3. Select the **Lodestar-worker** icon, then **Edit**, and turn on **Advanced View**.
4. Set **PUID** to your number, leave **PGID** at `100`, then select **Apply**.
   **Result:** The worker starts and connects again.

To undo it, stop the worker, run the same command with `99:100`, then set **PUID** back to `99` and apply.

Two log messages point at this step:

- **"started as root without the SETUID/SETGID capabilities"**: the container was started with those permissions removed. Unraid's template doesn't do this. In Compose, remove `cap_drop: ALL`, or add `cap_add: [SETUID, SETGID, CHOWN]` after it.
- **The data folder "doesn't look like Lodestar's"**: **Data** already holds other files and belongs to someone else, so Lodestar won't take it over. Point **Data** at an empty folder.

### If the data folder belongs to another user
<!-- index: data folder owner; chown; belongs to another user -->

Lodestar normally makes **Data** belong to its own user on start. It can't always:

- The container was started with Docker's `--user` option (`user:` in Compose), so Lodestar never has the right to change owners.
- The container was started without the CHOWN permission, for example with `cap_drop: ALL`.
- A database file was copied or restored by another user, into a folder that already belongs to Lodestar.

Lodestar then stops. **(Newer than v0.6.1)** The log names the folder or the files, the user that owns them and the user Lodestar runs as. For an empty folder that Docker made, it also prints the command that fixes it. v0.6.1 names the owner of the folder in some cases. In others it says only "Permission denied" or "unable to open database file".

**Recommended:** set **PUID** and **PGID**, and remove `--user` or `user:`. Lodestar then takes the folder over itself on the next start. With a [named volume](glossary.md#named-volume-and-bind-mount), Compose's default, that's all you need: there is no folder of your own to change.

If that doesn't fit, find your case:

| What you see | What to do |
|---|---|
| The log prints a command | Stop Lodestar, run the command in a terminal on the server, and start it again |
| The log says the folder holds other files | It isn't Lodestar's folder. Map an empty folder to `/data` instead |
| `/data` is mapped read-only (`:ro`) | Map an empty folder that Lodestar can write in instead |
| Docker runs rootless or with `userns-remap` | Use a named volume. Docker sets its owner, and user numbers in the log aren't the server's |
| Lodestar runs in an LXC container, without Docker | Follow the steps below in a terminal inside that container |
| It's a [worker](glossary.md#worker) | Follow [A worker](#a-worker) above. A worker never takes a folder over |
| The folder is empty, or holds Lodestar's files from a copy or a restore | Follow the steps below |

> [!CAUTION]
> Type the folder's path exactly. Never run these commands on `appdata`, `/mnt/user` or a whole share: they change the owner of everything inside. Run them only on Lodestar's own folder instead.

1. Stop Lodestar.
2. In a terminal on the server, list what the folder holds. On Unraid, leave out `sudo` here and below.

    ```bash
    sudo ls -lA "<your-data-folder>"
    ```

   **Result:** The list is empty, or `lodestar.db` is in it and you know the rest. If not, it isn't Lodestar's folder: map an empty folder to `/data` instead.
3. Look for other disks or shares mounted inside the folder. The command in step 5 would change their files too.

    ```bash
    findmnt -lno TARGET | grep -F "$(realpath "<your-data-folder>")/"
    ```

   **Result:** Nothing is printed. If a folder is listed, unmount it, or leave out step 5 and map an empty folder to `/data` instead.
4. In the same terminal, look for files that also have a name somewhere else. A new owner would apply there too.

    ```bash
    sudo find "<your-data-folder>" -type f -links +1
    ```

   **Result:** Nothing is printed. If a file is listed, don't go on. Map an empty folder to `/data` and [restore a backup](03-keep-lodestar-safe.md#37-back-up-and-restore) there.
5. In the same terminal, run the command for your setup. Replace `99:100` or `65532:65532` with the user the log says Lodestar runs as.

   In the terminal on Unraid, with your own **Data** path if you changed it:

    ```bash
    chown -R 99:100 /mnt/cache/appdata/lodestar
    ```

   In the terminal on a Docker host, where `<your-data-folder>` is the folder you mapped to `/data`:

    ```bash
    sudo chown -R 65532:65532 "<your-data-folder>"
    ```

   **Result:** Nothing is printed.
6. Start Lodestar.
   **Result:** The log no longer names another user, and the web page opens.

**To undo it,** run the same command again with the owner the log named first, such as `chown -R 0:0`. If the folder's files had different owners, this gives them all the same one.

## 2.4 Install with Docker Compose
<!-- index: Docker Compose; named volume; bind mount; docker-compose.yml -->

Docker Compose runs Lodestar from one file, `docker-compose.yml`. The file maps the web UI, the DHT port and a data volume for `/data`.

| Option | When to use it |
|---|---|
| **[Named volume](glossary.md#named-volume-and-bind-mount) (recommended)** | The default in the file. Docker manages the volume and keeps it across updates. |
| Bind mount | You want the data in a folder you pick, such as `./data`. |

> [!IMPORTANT]
> **Using a VPN? Do [section 3.3](03-keep-lodestar-safe.md#33-use-a-vpn-optional) first.** The steps below give Lodestar your normal network. Newer than v0.6.1, Lodestar asks **Do you use a VPN?** right after you create the admin password, and crawls only once you answer. v0.6.1 doesn't ask: it starts crawling as soon as the password exists. After that, it crawls at every start. To keep your home IP away from DHT peers, use the [gluetun Compose file](03-keep-lodestar-safe.md#run-lodestar-through-gluetun-with-docker-compose) in place of these steps.

To install with the named volume:

1. In a terminal on your Docker host, make a folder and move into it:

    ```bash
    mkdir lodestar && cd lodestar
    ```

2. In that folder, download the compose file:

    ```bash
    curl -fsSLO https://raw.githubusercontent.com/dvortsis/lodestar-v2/v0.6.1/docker-compose.yml
    ```

3. Open `docker-compose.yml` in a text editor. Set `image:` to `ghcr.io/dvortsis/lodestar-v2:0.6.1` and save it.
4. Choose who can open the web UI. By default only the Docker host itself can, which suits a desktop or a rented server.

   | Where Lodestar runs | Who opens the web UI | What to do |
   |---|---|---|
   | Your own computer | You, on that computer | Nothing. Open `http://localhost:8090`. |
   | **A home server (most setups)** | Computers on your home network | Set `LODESTAR_WEB_IP` to the server's address, as below. |
   | A rented server ([VPS](glossary.md#vps)) | You, over a tunnel or VPN | Nothing. Reach it as in [section 3.1](03-keep-lodestar-safe.md#on-a-rented-server). |

5. On a home server only, find its address:

    ```bash
    hostname -I
    ```

   **Result:** The command prints the server's addresses. Pick the one on your home network, usually starting with `192.168.` or `10.`. Skip `172.17.0.1`, which is Docker's own, and `100.` addresses, which belong to Tailscale. In your router, give the server a [DHCP reservation](glossary.md#dhcp-reservation), so this address doesn't change.
6. On a home server only, save that address in a file named `.env` next to `docker-compose.yml`. Replace `<your-address>` with it:

    ```bash
    echo "LODESTAR_WEB_IP=<your-address>" > .env
    ```

   **Result:** `cat .env` prints one line, such as `LODESTAR_WEB_IP=192.168.1.20`.
7. Start Lodestar in the same terminal:

    ```bash
    docker compose up -d
    ```

   **Result:** Docker pulls the image and starts the container `lodestar`. The pinned image stays on v0.6.1.
8. In the same terminal, check which address the web UI uses:

    ```bash
    docker compose port lodestar 8090
    ```

   **Result:** The command prints `127.0.0.1:8090` by default, or your server's address, such as `192.168.1.20:8090`. If it prints `0.0.0.0:8090`, the web UI is open on every network the host has. Set that line under `ports:` in `docker-compose.yml` back to `"${LODESTAR_WEB_IP:-127.0.0.1}:8090:8090/tcp"`, and check that `.env` doesn't say `0.0.0.0`. Then run `docker compose up -d` again.
9. In the same terminal, check that it is healthy:

    ```bash
    docker inspect --format '{{.State.Health.Status}}' lodestar
    ```

   **Result:** The command prints `healthy` after about 30 seconds. `healthy` means that Lodestar answers, its sources run and it can write to its database. **(Newer than v0.6.1)** Of the sources, only the crawler counts: **Settings → Sources** shows when another one has a problem.

   `healthy` doesn't mean Lodestar is finding torrents. The status pill on the **Search** screen and **Insights** show that ([section 5.3](05-use-lodestar.md#53-browse-discover-and-insights)). If the command prints `unhealthy`, read the log with `docker compose logs lodestar`. A full disk is one cause.

> [!WARNING]
> Keep the data on local SSD or NVMe storage. Don't put the volume on a network share or a [FUSE](glossary.md#fuse) filesystem. The database is [SQLite](glossary.md#sqlite) and misbehaves there. Lodestar will refuse to start if its data folder is on a share where the database can't work properly **(planned)**.

Lodestar runs as user and group `65532` unless you set `PUID` and `PGID`. Keep that user ID to Lodestar: if another container you run also uses `65532`, set `PUID` to a number nothing else on the host uses. A user ID that only Lodestar uses keeps its data folder private to it, even from other containers.

To keep the data in a folder you own instead:

1. In a terminal on your Docker host, find your user and group IDs:

    ```bash
    id
    ```

   **Result:** The output shows `uid=` and `gid=` numbers, for example `1000`.
2. If `id` printed `uid=0`, you are in a root shell. Skip this step and keep `PUID` and `PGID` commented out, or use the numbers of a non-root account. Never use `0`.
3. In `docker-compose.yml`, change the two commented lines under `environment:` to the lines below, with your numbers. Delete the `#` and the space after it, so `PUID` lines up with `TZ`:

    ```yaml
          PUID: "1000"
          PGID: "1000"
    ```

4. Replace `- lodestar-data:/data` with `- ./data:/data`.
5. In the folder with `docker-compose.yml`, make the data folder and start Lodestar:

    ```bash
    mkdir data && docker compose up -d
    ```

   **Result:** Lodestar makes `data` belong to your user on start.

Do not use `network_mode: host` unless you need it. It skips Docker's network translation for better DHT reach, but `LODESTAR_WEB_IP` then has no effect and Lodestar listens on every network the host has. If you use it, add `LODESTAR_HTTP_BIND: "192.168.1.20:8090"` under `environment:`, with your server's address, or `127.0.0.1:8090` on a rented server.

Use `ghcr.io/dvortsis/lodestar-v2:0.6.1` in the `image:` field to update only when you decide.

For an exact image that a moved tag cannot change, use its digest instead of the tag. A digest identifies the image content; a tag can be moved. Once you have pulled the image, paste this in the server's terminal. It prints the value to put in the `image:` field:

```bash
docker image inspect --format '{{index .RepoDigests 0}}' ghcr.io/dvortsis/lodestar-v2:0.6.1
```

### Add a watch folder (optional)

A watch folder is a folder where you drop `.torrent` files. Lodestar checks it every 10 seconds, adds each file the same way as an upload, then moves it into `added/` or `failed/` inside that folder. Past 100,000 kept files, new ones are deleted after import.

> [!WARNING]
> **Drop copies, not your only files.** Lodestar deletes a file whose torrent the content filters refuse or hold. That includes a file already in `added/`, if the filters hold its torrent later.

The variable `LODESTAR_WATCH_DIR` tells Lodestar which folder to watch. It works in Docker Compose and on Unraid.

The path in the variable is the path *inside* the container. Docker only shows Lodestar the folders you map. So map the host folder to a container path first, then put that container path in the variable.

**Recommended:** a folder of its own outside the data folder, such as `/mnt/user/torrents/watch` on Unraid or `./watch` next to `docker-compose.yml`, mapped to `/watch` in the container.

**Unsafe:** the data folder, a folder inside it, or a folder that holds it, such as `/data/watch` or `/`. Lodestar refuses these and never reads them, because a watch folder there could touch its database. Use a separate folder instead.

To add one with Docker Compose:

1. In a terminal in the folder with `docker-compose.yml`, make the watch folder:

    ```bash
    mkdir watch
    ```

2. In `docker-compose.yml`, add this line under `environment:`, lined up with `TZ`:

    ```yaml
          LODESTAR_WATCH_DIR: /watch
    ```

   Then add this line under `volumes:`, below the `/data` line and lined up with it:

    ```yaml
          - ./watch:/watch
    ```

3. Let Lodestar move files out of the folder. Lodestar sets the owner of **Data** only, so the watch folder is up to you:
   - **If you set `PUID` and `PGID` to your own user's numbers (recommended, simpler):** skip this step. The folder you made is already yours, and Lodestar runs as you.
   - **Otherwise:** run the command below in the same terminal. Lodestar's user then owns the folder, your group can still add files, and new files keep that group.

    ```bash
    sudo chown 65532:$(id -g) watch && sudo chmod 2775 watch
    ```

4. Apply the change in the same terminal:

    ```bash
    docker compose up -d
    ```

   **Result:** The container restarts and the log shows "Watching a folder for .torrent files".

On Unraid, edit the container, select **Add another Path, Port, Variable, Label or Device**, and add a **Path** with container path `/watch` and your host folder. Then add a **Variable** with key `LODESTAR_WATCH_DIR` and value `/watch`, and apply.

Lodestar's user or group must be able to write in that folder. That's the **PUID** and **PGID** you set, or `99` and `100` if you left them. A folder you create inside an Unraid share already allows it.

For any other folder, run **Tools → New Permissions** on the share that holds it. Never run it on `appdata`: it can break other containers. Use a folder in another share instead.

While the variable is set, the watch folder setting in the app is read-only and shows the variable. To change the folder, edit the variable and restart. To turn the watch off, remove the variable. An empty value counts as not set.

If something is wrong with the folder, the log says why:

- **Lodestar doesn't start** and the log shows `LODESTAR_WATCH_DIR: Use a full path`: the value doesn't start with `/`. Use the container path, such as `/watch`.
- **The log shows "The watch folder is off until its setting is fixed"** with a reason. Lodestar checks again every 10 seconds, so a missing folder is picked up once it's there.
  - `missing`: the folder isn't mapped, or Lodestar can't open it.
  - `inside_data_dir` or `holds_data_dir`: the folder overlaps the data folder.
  - `not_directory` or `link`: the path is a file or a link, not a folder.
  - `unreadable`: Lodestar's user (the `PUID` and `PGID` you set; if you set none, 65532 with Compose, or 99 and 100 on Unraid) can't read the folder.
  - `subfolder_create_failed`: Lodestar's user can't write in the folder, or it's mapped read-only.
  - `subfolder_not_directory`: something named `added` or `failed` in the folder is a file. Move it away.
  - `subfolder_link`: `added/` or `failed/` inside the folder is a link. Replace it with a plain folder.
  - `too_many_stuck`: Lodestar couldn't move 1,024 files out of the folder, so it stopped reading it. Fix the folder's permissions, then restart the container.
- Don't map the folder read-only (`:ro`). Lodestar moves or deletes each file it takes.

## 2.5 Create the admin password
<!-- index: setup token; admin password; first run; Legal Notice -->

On a fresh data folder, Lodestar prints a one-time **setup token** to its log. Anyone who can read the log can claim a fresh instance, so do this before anyone else can reach the web UI.

To create the admin password:

1. Read the log. On Unraid, select the **Lodestar** icon on the Docker tab, then **Logs**. With Compose, run this on the Docker host:

    ```bash
    docker compose logs lodestar
    ```

2. Find the line that contains `enter setup token` and copy the word right after it. The line also has a time and a level at its start.
3. Open `http://<server-ip>:8090` in your browser. Replace `<server-ip>` with your server's address, or use `localhost` on the same machine. With Compose, use the address `docker compose port lodestar 8090` printed in [section 2.4](#24-install-with-docker-compose) step 8.
4. Read the **Legal Notice**. It says what Lodestar does on your network, what it finds, and what is yours to decide.

    **Setup shows a summary first** (newer than v0.6.1). Select **Read the full Legal Notice** to open the whole text under the summary. The full text is what counts, and what you confirm you have read.

    Scroll the box to read all of it. Then select **I have read the Legal Notice**, and **Continue**.

5. Paste the token, then select **Continue**.
6. Let your password manager make a random password of at least 16 characters, and save it there. Enter it in **New admin password** and **Confirm password**, then select **Create password and sign in**.

   This password is all that stands between Lodestar and anyone who can open its page. Nobody is likely to guess a long, random one. No password manager? Use at least four random words: [section 3.2](03-keep-lodestar-safe.md#32-protect-the-setup-token-and-the-password) says how to choose them.

   **Result:** Lodestar signs you in. It prints no token again.
7. Answer **Do you use a VPN?** (newer than v0.6.1; v0.6.1 doesn't ask, and starts crawling now). Until you answer, Lodestar contacts nobody on the BitTorrent network.

   - **No, start now** starts crawling over your normal connection.
   - **Yes** shows what to do next. In a container, that's a VPN container such as gluetun: set it up first, as in [section 3.3](03-keep-lodestar-safe.md#33-use-a-vpn-optional). Outside a container, choose your VPN's connection, then select **Start crawling**. Lodestar restarts once, and crawls only through that connection.
   - **Not yet** leaves crawling off. Lodestar asks again each time you sign in.

   The question holds Lodestar's own crawling only. A [companion](glossary.md#companion) you start by hand, such as qBittorrent, connects on its own.

   **Result:** Lodestar opens **Finish setting up**, a short wizard of optional steps.
8. Go through the steps, or skip any of them. You can change them later in **Settings**. The exception is a value set in the Unraid template or the Compose file, such as **Intensity** on Unraid: change it there.

![The setup page's first step, Legal Notice: a summary of six points, and at the bottom of the window the outlined checkbox I have read the Legal Notice above the Continue button.](images/setup-notice.png)
*Figure 2.3: The Legal Notice step with its summary (newer than v0.6.1).*

![The setup page's second step, Setup token, with the field for the token and Continue below it.](images/setup-screen.png)
*Figure 2.4: The setup token comes after the Legal Notice.*

![The page Do you use a VPN? says that other computers can see the internet address Lodestar uses, and that crawling starts when you answer. The outlined buttons are Yes, No, start now and Not yet.](images/setup-vpn.png)
*Figure 2.5: Nothing crawls until you answer (newer than v0.6.1).*

![After Yes, outside a container: under Crawl only through your VPN, the outlined list of connections has wg0 selected. Below it are Back, Start crawling and Not yet.](images/setup-vpn-interface.png)
*Figure 2.6: Choose your VPN's connection (newer than v0.6.1). The names and addresses are examples.*

The crawler starts when you answer the question about a VPN. In v0.6.1 it starts as soon as you've created the admin password. Create the password promptly, so nobody else on your network can claim the instance. The library fills slowly while the DHT routing table warms up.

> [!NOTE]
> **What to expect in the first hours**
> - Search works at once, but the index is small. It grows over days, not minutes.
> - There is no wait after a start. Sampling starts as soon as Lodestar has found its first DHT nodes. The index still grows over days and weeks.

To read the notice again later, open **More** → **About**. The **Legal** section shows it.

After an update from v0.5.1, Lodestar shows the notice once more, because it has changed since. The same goes for v0.5.1's release candidates. Read it and select **I have read it, continue**. It shows again only when a later version changes the notice in substance. Apps that use an API key or a feed link keep working meanwhile.

**Newer than v0.6.1:** the notice has changed again, so an update from v0.6.1 shows it once more too. It then opens on the same summary as in setup. Select **Read the full Legal Notice** and read it. Then select **I have read the Legal Notice**, and **Continue**.

> [!NOTE]
> **Worked example**
> You lost the token. While no admin exists, every start prints a fresh token. Restart the container, read the log again and use the newest token.

## 2.6 Check your understanding

1. Which Unraid path do you use for **Data**, and why not `/mnt/user/appdata/lodestar`?
2. Which **PUID** and **PGID** do you choose on Unraid, and which value never?
3. When does the setup token stop being needed?

> [!TIP]
> **Key takeaways**
> - Map **Data** to a pool path such as `/mnt/cache/appdata/lodestar`.
> - Give Lodestar a **PUID** only it uses, such as `1500`, keep **PGID** `100`, and never use `0`.
> - Create the admin password straight after the first start. Make it long and random: at least 16 characters.

<!-- nav:start -->
---

[← Chapter 1: Before you start](01-before-you-start.md) · [Contents](README.md#contents) · [Chapter 3: Keep Lodestar safe →](03-keep-lodestar-safe.md)
<!-- nav:end -->
