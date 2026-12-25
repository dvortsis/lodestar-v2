# Appendix B: Settings reference

Every field in the Lodestar Unraid template in one table. The recommended value is the safe choice for most setups.

| Setting | What it does | Recommended | Notes |
|---|---|---|---|
| Web UI | Port for the web page and API (`8090/tcp`) | `8090` | Never forward it on your router. |
| DHT / peers (UDP) | Port for DHT traffic (`6881/udp`) | `6881` | Forwarding is optional and opens the port to the internet. |
| Peers (TCP) | Reserved for incoming peers (planned) | `6881` | Nothing listens yet. Don't forward it. |
| Cluster (TCP) | Port for workers, from 1.0 (`8091/tcp`) | Empty | Nothing uses it before 1.0. Never forward it on your router. |
| Data | Index, database and settings (`/data`) | `/mnt/cache/appdata/lodestar` | Use a pool path, not `/mnt/user`. |
| Companion files | Folder for one file, gluetun's post-rules (`/companions`) | `/mnt/user/appdata/lodestar-companions` | Keep it outside **Data** ([section 2.2](02-install-lodestar-on-unraid-and-docker.md#companion-files)). |
| PUID | User ID Lodestar runs as; it makes Data this user's on start | `99` | Recommended: a number only Lodestar uses, such as `1500` (section 2.3). Never `0` (root). |
| PGID | Group ID Lodestar runs as | `100` | Recommended: leave `100` (`users`). Never `0` (root group). |
| TZ | Time zone for the digest hour and the install window | Your own zone, such as `Europe/Berlin`; `Etc/UTC` if unsure | Log timestamps stay UTC. A misspelled name means UTC ([section 2.2](02-install-lodestar-on-unraid-and-docker.md#tz-advanced)). |
| Intensity | Crawler effort (`LODESTAR_INTENSITY`) | `balanced` | `aggressive` can overload home routers. Don't leave it empty: up to v0.6.1, Lodestar won't start. **(Newer than v0.6.1)** Empty means that you choose it in the app. |
| Allowed host names | Extra names Lodestar answers to (`LODESTAR_HTTP_ALLOWED_HOSTS`) | Empty | Only the names you use; no wildcards. Restart to apply ([section 3.1](03-keep-lodestar-safe.md#open-lodestar-by-a-name)). |
| DHT port | Gluetun template only (`LODESTAR_DHT_PORT`) | `6881` | Match the port your VPN provider forwards, or leave `6881`. Don't leave it empty: up to v0.6.1, Lodestar won't start. **(Newer than v0.6.1)** Empty counts as not set. |
| Restart with gluetun | Gluetun template only (`LODESTAR_EXIT_ON_NETWORK_LOSS`) | `true` | Lodestar restarts after gluetun does. Never leave it empty: Lodestar won't start. |

## Updates settings on Windows

These are in **Settings → Updates**. Each can also be set in `config.toml` or locked by a variable. A variable takes only the values in the last column, in lowercase. Any other value stops Lodestar from starting.

| Setting (key) | Label | Default | Recommended | Notes | Value in a variable |
|---|---|---|---|---|---|
| `updates.mode` (`LODESTAR_UPDATES`) | How to update | Off | Install automatically, with Fixes only, once you choose to turn updates on | Install automatically installs inside the install window. It never installs a release that needs manual steps. The MSI service installs by itself only when a failed update can be rolled back. Container image updates is for Docker and Unraid. | `off`, `notify`, `auto` or `image` |
| `updates.level` (`LODESTAR_UPDATES_LEVEL`) | Which releases | Fixes only | Fixes only | Which releases Install automatically installs. **Install now** installs any release you pick. | `fixes`, `features` or `all` |
| `updates.security_fixes` (`LODESTAR_UPDATES_SECURITY_FIXES`) | Always install security fixes | On under Install automatically, off under Check and notify | On | Installs a security release at the next install window, whatever the level, without the days to wait. Under Check and notify it is the one thing that installs without you. | `auto`, `on` or `off` |
| `updates.channel` (`LODESTAR_UPDATES_CHANNEL`) | Channel | Stable | Stable | Beta gets pre-releases, which are tested less than Stable. An older `nightly` value still lets Lodestar start, but Lodestar follows Beta and says so in the log and on the Updates screen. If `config.toml` or the variable says `nightly`, change it to `stable` or `beta` and restart Lodestar to clear the notice. A value saved in the app is changed to `beta` for you, and the notice ends at the next restart. | `stable` or `beta` |
| `updates.wait_days` (`LODESTAR_UPDATES_WAIT_DAYS`) | Days to wait after a release | 3 | 3 | 0 to 14. **Install now** ignores it. | A whole number, `0` to `14` |
| `updates.window` (`LODESTAR_UPDATES_WINDOW`) | Install window | `03:00-05:00` | Leave as it is | The PC's local time. Automatic installs only; **Install now** ignores it. | A range like `03:00-05:00` |
| `updates.allow_reindex` (`LODESTAR_UPDATES_ALLOW_REINDEX`) | Allow search index rebuilds | On | On | Applies to automatic installs. | `true` or `false` |
| `updates.notify_before` (`LODESTAR_UPDATES_NOTIFY_BEFORE`) | Notify me: Before an automatic install | Off | Leave as it is | Sends a message when a release is ready to install, to the channels in **Updates go to** (**Settings → Notifications**). | `true` or `false` |
| `updates.notify_after` (`LODESTAR_UPDATES_NOTIFY_AFTER`) | Notify me: After an update | On | Leave as it is | Sends a message once an update is installed. | `true` or `false` |
| `updates.notify_failure` (`LODESTAR_UPDATES_NOTIFY_FAILURE`) | Notify me: When an update fails or is rolled back | On | Leave as it is | Sends a message when an update fails or is rolled back, and Lodestar keeps the version it had. | `true` or `false` |

## Crawler settings

This is in **Settings → Crawler**, under **VPN**.

| Setting (key) | Label | Default | Recommended | Notes |
|---|---|---|---|---|
| `crawler.interface` (`dht.interface` in `config.toml`) | VPN interface | Empty: any connection | Empty, unless you use a system-wide VPN, or want an extra check inside gluetun ([section 3.3](03-keep-lodestar-safe.md#33-use-a-vpn-optional)) | Limits crawling to one network interface, such as `wg0`, `tun0` or a Windows adapter's name. If it goes down, crawling stops (**VPN down**) and resumes when it's back. Applies after restart. No container variable. Windows, or Linux 5.7 or later. Lodestar's Linux service needs the `lodestar.service` from the same download ([section 3.3](03-keep-lodestar-safe.md#route-b-use-a-system-wide-vpn)). A remote worker with it refuses to start. |

## Search settings

This is in **Settings → Search & ranking**, behind **Advanced** below **Enable search**.

| Setting (key) | Label | Default | Recommended | Notes |
|---|---|---|---|---|
| `search.trigram` (`trigram` under `[search]` in `config.toml`) | Trigram index | On | On, unless the server is short on disk and nobody uses pattern searches ([section 5.1](05-use-lodestar.md#keep-pattern-search-on-or-turn-it-off-to-save-disk)) | Builds the index that `/…/` pattern searches use. Off refuses pattern searches, mostly holds alerts that use one until it's back on (new ones are still accepted), and saves disk only on torrents indexed from then on; a search index rebuild frees the rest. Turned back on, it's added to every torrent in the background, and pattern searches are slower until that finishes. Applies after restart. No container variable. |

## Notification and digest settings

These are in **Settings → Notifications** and **Settings → Insights & digest**. They're saved in the app only: no `config.toml` key or variable sets them. [Section 5.4](05-use-lodestar.md#54-get-alerts-and-the-digest) shows how to set them up.

| Setting (key) | Label | Default | Recommended | Notes |
|---|---|---|---|---|
| `notifications.route_alerts` | Alerts go to | None | A channel only you can read | New results for your alerts. |
| `notifications.route_updates` | Updates go to | None | The same channel | New versions, as **Notify me** in **Settings → Updates** chooses. |
| `notifications.route_health` | Health goes to | None | The same channel | When saving stops or search falls behind, and when it recovers. |
| `insights.digest` | Digest | Off | Weekly, if you want a summary | Daily or weekly. It holds numbers and content types, never a torrent's name. |
| `insights.digest_day` | Digest day | Monday | Leave as it is | Weekly only. |
| `insights.digest_hour` | Digest hour | 3 (03:00) | A quiet hour | 0 to 23, in the server's time zone: the PC's on Windows, and in a container UTC unless **TZ** is set. |
| `insights.digest_channels` | Digest goes to | None | A channel only you can read | Email, ntfy or Discord. The RSS feed isn't active yet. |

## Release scope

This reference covers v0.6.1.

Safe restart is a setting in `config.toml`, `[dht] safe_restart` (`LODESTAR_DHT_SAFE_RESTART`). It is on by default, and **on is recommended**. Turn it off with `false`; Lodestar then samples at once after every start and re-asks some nodes early. Its restart record folder (`LODESTAR_DHT_WITNESS_DIR`, `/var/lib/lodestar-witness` in Docker and the Linux service) is set for you: leave it as it is ([section 3.8](03-keep-lodestar-safe.md#38-keep-the-safe-restart-check-on)).

The templates do not include a Log level field. You can optionally add a custom
container variable with key `LODESTAR_LOG` to set how much Lodestar logs on every output
(`error`, `warn`, `info` or `debug`). Change this variable in the container configuration and restart to apply it.
**Recommended:** leave it unset; the default is `info`.

A custom container variable with key `LODESTAR_WATCH_DIR` turns on the watch folder: a folder where Lodestar adds every `.torrent` file you drop in. Its value is the container path of a folder you map as its own **Path**, such as `/watch`. [Section 2.4](02-install-lodestar-on-unraid-and-docker.md#add-a-watch-folder-optional) shows the steps.
**Recommended:** a folder outside **Data**. Lodestar never reads a watch folder that is **Data**, is inside it or holds it.

Transparent huge pages are a Linux feature that hands out memory in 2 MB pieces. They can make Lodestar's memory use creep up over days, so Lodestar turns them off for itself only.

A custom container variable with key `LODESTAR_THP` and value `allow` turns them back on; removing the variable turns them off again. A change takes effect when the container restarts.
**Recommended:** leave it unset unless you are asked to set it while tracking down a problem.

Blocklist downloads ignore the `HTTPS_PROXY` variable, a setting that sends web requests through a proxy server. They use the container's own route, so a VPN that covers the whole container still applies. **Recommended:** to send them through a VPN, use the gluetun template ([section 3.3](03-keep-lodestar-safe.md#33-use-a-vpn-optional)), not a proxy variable.

<!-- nav:start -->
---

[← Appendix A: Answers to check your understanding](appendix-a-answers.md) · [Contents](README.md#contents) · [Glossary →](glossary.md)
<!-- nav:end -->
