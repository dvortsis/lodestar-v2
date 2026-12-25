# Chapter 1: Before you start

Lodestar finds torrents on the BitTorrent network and makes their details searchable on your own server. This chapter says what it does, what it needs and what it never does.

> [!NOTE]
> **What you will learn**
> - Describe what Lodestar collects and what it never touches.
> - Check that your server and network meet the needs.
> - Choose between Unraid, Docker Compose and the other install routes.

## 1.1 Learn what Lodestar does
<!-- index: Lodestar; metadata; DHT; crawler -->

Lodestar is a crawler and search engine for torrent **metadata**. It listens to the [DHT](glossary.md#dht) and finds torrents other people share. It asks peers for each torrent's description and stores it in a local index. You search that index in a web page on your own server.

The description it stores is names, file lists, sizes, dates and swarm counts. Your index never leaves your server.

```mermaid
flowchart LR
    A[Discover] --> B[Fetch] --> C[Understand] --> D[Index] --> E[Serve]
```

*Figure 1.1: How Lodestar turns the DHT into a search page.*

The diagram in words: Lodestar discovers torrents on the DHT and fetches their descriptions from peers. It works out what each one contains and adds it to the index. Then it serves the index to your browser.

### What you can add from 1.0
<!-- index: worker; companion -->

One Lodestar does all of this by itself. From version 1.0 you can add two things, and both are optional:

| Add | What it does | Start here |
|---|---|---|
| A [worker](glossary.md#worker) | A second computer that crawls for your Lodestar. It helps most on another internet connection. | [Chapter 9](09-add-workers.md) |
| A [companion](glossary.md#companion) | A separate program that Lodestar works with, such as the download client qBittorrent. | [Chapter 8](08-add-companions.md) |

**Recommended:** run Lodestar on its own first. Add them later, if you miss something.

## 1.2 Know what Lodestar never does
<!-- index: metadata only; offline by default; telemetry; lawful use; Legal Notice -->

Lodestar never downloads the content of a torrent. It fetches only the small description a torrent publishes about itself, so no movies, music or software land on your disk.

A download client is a separate program that does download. Lodestar hands it a torrent only when you select **Send to** and its name, such as **Send to qBittorrent**. Other apps you connect to it, such as Sonarr, can add torrents too. From 1.0, Lodestar can set one up as a [companion](glossary.md#companion).

Four more facts hold today:

- Lodestar sends no telemetry.
- Updates are off until you choose them, because checking for updates contacts GitHub.
- The child-safety core of the content filters is always on.
- The rule packs, the unauthorised-copy pack included, are on by default in a new install. An install updated from v0.5.1 keeps its packs as they were.

> [!IMPORTANT]
> **Lodestar is made for lawful use.** You run your own copy. You decide what it connects to, and anything you do with what it finds is your sole responsibility. The laws on peer-to-peer networks differ by country and by state. Read the [Legal Notice and Network Risks](../legal/legal-notice.md) before you install. It explains what Lodestar does on your network and what it finds. Setup opens on it, before the [setup token](glossary.md#setup-token), and asks you to confirm that you've read it.

<details>
<summary>What the crawler still shares with the network</summary>

To find torrents, the crawler talks to other DHT nodes and to peers, as every BitTorrent program does. Those nodes can see your public IP address. That is why [Chapter 3](03-keep-lodestar-safe.md#33-use-a-vpn-optional) covers the DHT port and the [VPN](glossary.md#vpn) option.

</details>

## 1.3 Check what you need
<!-- index: requirements; SSD; cache pool -->

You need:

- Unraid, Docker, Windows `x86_64`, or Linux `x86_64` or `aarch64`. The Docker image supports `amd64` and `arm64`.
- Fast local storage for the data folder. On Unraid, use the [cache pool](glossary.md#cache-pool) or another SSD or NVMe pool. The index does random reads and writes, so spinning disks and network shares are slow.
- A way to read the [container](glossary.md#container) log. You need it once, to copy the [setup token](glossary.md#setup-token).
- A home router that copes with many connections. At the default intensity the crawler opens about 400 at once.

You don't need an account, a licence key or an open port on your router.

## 1.4 Choose how to install
<!-- index: install methods -->

| Option | When to use it |
|---|---|
| **Unraid template (recommended)** | You run Unraid. It sets the ports and folders for you. [Chapter 2](02-install-lodestar-on-unraid-and-docker.md#21-install-with-the-unraid-template) |
| Docker Compose | You run Docker on Linux or a NAS other than Unraid. [Chapter 2](02-install-lodestar-on-unraid-and-docker.md#24-install-with-docker-compose) |
| Windows installer | Published MSI and portable ZIP for `x86_64`. [Chapter 4](04-install-on-windows-and-linux.md) |
| Linux service (systemd) | Published archives for `x86_64` and `aarch64`, with a service unit. [Chapter 4](04-install-on-windows-and-linux.md) |

## 1.5 Check your understanding

1. Does Lodestar download the files inside the torrents it finds?
2. Why does the data folder belong on an SSD or NVMe pool?
3. Do you need to open a port on your router to install Lodestar?

> [!TIP]
> **Key takeaways**
> - Lodestar stores torrent descriptions only and never downloads content.
> - Workers and companions come with 1.0, and you don't need either to start.
> - It sends no telemetry. Its regular traffic is the DHT crawl and swarm counts from public trackers.
> - Put the data folder on fast local storage.

<!-- nav:start -->
---

[← Lodestar setup guide](README.md) · [Contents](README.md#contents) · [Chapter 2: Install on Unraid and Docker →](02-install-lodestar-on-unraid-and-docker.md)
<!-- nav:end -->
