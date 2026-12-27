# Glossary

Terms used in this guide, A to Z. Each chapter links a term here the first time it uses it.

## Allowed host names

The names, beyond IP addresses and local names, that Lodestar answers to (`LODESTAR_HTTP_ALLOWED_HOSTS`). Any other name gets 421. See [section 3.1](03-keep-lodestar-safe.md#open-lodestar-by-a-name).

## Bind to an interface

To tie a program's network traffic to one network interface. A program bound to your VPN's interface can't send its traffic out any other way.

## bitmagnet

Another self-hosted torrent indexer. Lodestar can export its torrents as a file that bitmagnet imports.

## Cache pool

A group of SSDs or NVMe drives in Unraid, used for fast storage. A path starting `/mnt/cache` is on it.

## Checksum

A short fingerprint of a file. If the file changes, the fingerprint changes, so you can check a download.

## Cluster port

The port, `8091/tcp` by default, that workers connect to on the main Lodestar. Keep it on your home network or a private [overlay network](#overlay-network). Never forward it on your router.

## Companion

A separate program that Lodestar works with, such as qBittorrent, Prowlarr or gluetun. Lodestar finds it, configures it and checks it, and never bundles it.

## Container

A packaged, running copy of an app. An update replaces it, so only mapped folders keep their files.

## Coordinator

The main Lodestar: the one that keeps the database and the search index and serves the web page. [Workers](#worker) send it what they find.

## DHCP reservation

A router setting that always gives one device the same address on your home network. Routers also call it a static lease or a fixed IP.

## DHT

Distributed hash table: the way BitTorrent nodes find torrents and each other without a central server. It uses UDP.

## Digest

A short summary Lodestar sends every day or every week: its key numbers, how they changed, and anything that needs attention. It holds numbers and content types, never a torrent's name. Not the image digest in chapter 8. See [section 5.4](05-use-lodestar.md#turn-on-the-digest).

## DMZ

A router setting that sends all unrequested internet traffic to one device. Never use it for Lodestar.

## DNS server

The service that turns names such as `example.com` into addresses. Whoever runs it can see which names you look up.

## Drain

A worker action. The worker hands its work back and stops, and stops again each time it starts, until you select Resume or the main Lodestar restarts.

## Dynamic port range

The block of temporary local ports Windows hands out to outgoing connections. Lodestar needs enough of them left for its peer connections.

## Elevated PowerShell

A PowerShell window opened with **Run as administrator**. Windows asks you to confirm. Only an elevated window can read Lodestar's private Windows data folder.

## Feed token

A secret at the end of a feed's address that lets a feed reader read your alert feeds, and nothing else. Lodestar shows it once.

## FUSE

The layer behind Unraid's `/mnt/user` paths. It adds overhead that databases notice.

## GeoIP

A database that guesses a country from an IP address. qBittorrent downloads one to show where peers are.

## Indexer

A service that apps such as Sonarr and Radarr search for torrents. Lodestar acts as one through Torznab.

## Install window

A daily time range, in the PC's local time, when automatic updates may install. In a container, the time zone is **TZ**. On Windows this covers the MSI service and the portable ZIP. **Install now** ignores it.

## Join token

A one-time key that lets one new computer join your cluster as a named [worker](#worker). It works once, expires after 15 minutes and is shown once.

## Lease

The main Lodestar's grant of one torrent key to one [worker](#worker), so no two workers fetch the same one. If a worker vanishes, the lease expires and another worker gets the key.

## Metadata

The description a torrent publishes about itself: name, file list, sizes and dates. It is not the content.

## Named volume and bind mount

A named volume is a data folder Docker manages for you. A bind mount is a folder you pick on the host.

## Network interface

One network connection on a computer, with its own name: a network cable, Wi-Fi, or a VPN tunnel such as `wg0`.

## Network or shared-folder filesystem

NFS, SMB, a Windows network drive, or a shared folder such as the ones WSL2 and Docker Desktop mount from a Windows drive. Its file locking isn't reliable enough for Lodestar's database.

## Newznab category

A number that files a result by kind, such as `5000` for TV or `2000` for movies. Apps search only the categories you choose.

## Notification channel

A place Lodestar can send a message: an ntfy topic, a Discord channel, an email address or a webhook. You set them up in **Settings → Notifications**. See [section 5.4](05-use-lodestar.md#set-up-a-notification-channel).

## Overlay network

A private network that runs over the internet and links only your own computers, such as Tailscale or WireGuard. It lets a [worker](#worker) reach the [cluster port](#cluster-port) without opening it to the internet.

## Port forwarding

A router rule that sends traffic from the internet to one device on your network.

## Port mapping

A rule that connects a port on your server to the port an app listens on inside its container. An address in front, as in `127.0.0.1:8090:8090`, limits it to that one address. `127.0.0.1` means the server itself. Without an address, Docker opens the port on every network the server has.

## Probation

The check Lodestar runs on a new version right after an update. A service must keep running for a minute. A portable copy must also open your library and answer a search. If it fails, the update is rolled back.

## PUID and PGID

The user ID and group ID a container runs as. They decide who owns the files in the data folder. A PUID that only Lodestar uses keeps its data folder private to it.

## Restart record

What Lodestar saves at a clean stop so safe restart can restore each node's waiting time. Most of it is in the data folder. The part kept in a folder outside it stays out of data-folder backups.

## Safe restart

On by default. After a clean restart, Lodestar restores each node's waiting time so it doesn't re-ask nodes it already has samples from. A failed check only means sampling starts at once.

## Setup token

A one-time key printed in the log on first run. You enter it to create the admin password.

## SmartScreen

The Windows feature that shows "Windows protected your PC" for apps it doesn't recognise.

## Spool

A worker's on-disk queue. When the worker can't reach the main Lodestar, it stops crawling. It keeps here what it had already fetched, up to 1 GB and for up to a day, and sends it when it reconnects.

## SQLite

The database Lodestar stores its torrents in. It needs fast local storage.

## SSH tunnel

A private connection from your computer to a server over SSH. It lets you open a page that the server shows only to itself, as if you were sitting at the server.

## TLS reverse proxy

A web server in front of an app that adds HTTPS. Lodestar needs `LODESTAR_SECURE_COOKIES=true` behind one.

## Torznab

The common way apps such as Prowlarr, Sonarr and Radarr search an indexer for torrents.

## Torznab key

A key that lets one app search Lodestar through Torznab, and nothing else. It is shown once, when you create or regenerate it.

## UDP

A network protocol without a connection setup, used for peer discovery. Firewall and router rules list it separately from TCP.

## Update rollback

Putting the previous version back after an update fails its probation, on its own. It also restores your library from a snapshot taken before the update, if there was one, which drops torrents found since. Newer than v0.6.1, your settings and other choices stay as they are now.

## VPN

A private tunnel to another network. It can hide your home IP address from peers and let you reach home safely from outside.

## VPN down

Lodestar's status when it stopped crawling by itself. The VPN interface it's limited to is missing, down or has no address, or its connections can't be attached to it. It protects your traffic and isn't an error: crawling resumes on its own when the VPN is back. Not the same as **Paused**, which is your own pause.

## VPN interface

The setting **Settings → Crawler → VPN interface**: the [network interface](#network-interface) crawling is limited to, such as `wg0` or `tun0`. Empty means any connection.

## VPS

A rented server in a data centre, also called a cloud server. It sits on the internet, with no home router in front of it.

## Webhook signing secret

A secret Lodestar makes for your webhook and shows once. Lodestar signs every webhook request with it, so the receiver can check the request came from Lodestar. See [section 5.4](05-use-lodestar.md#sign-webhook-messages).

## Worker

A second computer that crawls for your Lodestar and sends what it finds back. It has no web page, database or search index.

<!-- nav:start -->
---

[← Appendix B: Settings reference](appendix-b-settings-reference.md) · [Contents](README.md#contents) · [Revisions →](revisions.md)
<!-- nav:end -->
