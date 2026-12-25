<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../../brand/source/logos/horizontal_dark_transparent.png">
    <source media="(prefers-color-scheme: light)" srcset="../../brand/source/logos/horizontal_light_transparent.png">
    <img src="../../brand/source/logos/horizontal_light_transparent.png" alt="Lodestar logo" width="380">
  </picture>
</p>

# Lodestar setup guide

Install Lodestar, set it up safely and keep it running.

## Who this guide is for

You can install an app from the Unraid app store or start a Docker container. This guide adds what the install form doesn't tell you: what each field means, how Docker treats your files and how to keep Lodestar private.

## How to use this guide

Read chapters 1 to 3 in order the first time. Come back to a chapter by task. Anything marked **(planned)** is unavailable in v0.6.1, even if development builds already include it.

### Where to find each task

| If you want to | Go to |
|---|---|
| Learn what Lodestar does and never does | [Chapter 1](01-before-you-start.md) |
| Install Lodestar on Unraid | [Chapter 2](02-install-lodestar-on-unraid-and-docker.md) |
| Install Lodestar with Docker Compose | [Chapter 2](02-install-lodestar-on-unraid-and-docker.md#24-install-with-docker-compose) |
| Create the admin password | [Chapter 2](02-install-lodestar-on-unraid-and-docker.md#25-create-the-admin-password) |
| Reach Lodestar from outside my home | [Chapter 3](03-keep-lodestar-safe.md#31-keep-the-web-ui-off-the-internet) |
| Run Lodestar through a VPN | [Chapter 3](03-keep-lodestar-safe.md#33-use-a-vpn-optional) |
| Back up and restore Lodestar | [Chapter 3](03-keep-lodestar-safe.md#37-back-up-and-restore) |
| Install on Windows or Linux | [Chapter 4](04-install-on-windows-and-linux.md) |
| Search, browse and check crawler health | [Chapter 5](05-use-lodestar.md) |
| Connect Prowlarr, Sonarr or Radarr | [Chapter 7](07-connect-other-apps.md#73-connect-prowlarr) |
| Follow an alert in a feed reader | [Chapter 7](07-connect-other-apps.md#77-follow-an-alert-in-a-feed-reader) |
| Export torrents to bitmagnet | [Chapter 7](07-connect-other-apps.md#78-export-your-torrents-to-bitmagnet) |
| Add qBittorrent or another companion (comes with 1.0) | [Chapter 8](08-add-companions.md) |
| Add a second computer that crawls for Lodestar (comes with 1.0) | [Chapter 9](09-add-workers.md) |
| Keep the worker port off the internet (comes with 1.0) | [Chapter 9](09-add-workers.md#92-keep-the-cluster-port-private) |
| Fix a problem | [Chapter 6](06-troubleshooting.md) |

**Reading paths.** First-time installers read Chapters 1 to 3 in order. Returning readers use the table above to jump to a task, backup step or fix.

## Contents

<!-- contents:start -->
- [Chapter 1: Before you start](01-before-you-start.md)
  - [1.1 Learn what Lodestar does](01-before-you-start.md#11-learn-what-lodestar-does)
  - [1.2 Know what Lodestar never does](01-before-you-start.md#12-know-what-lodestar-never-does)
  - [1.3 Check what you need](01-before-you-start.md#13-check-what-you-need)
  - [1.4 Choose how to install](01-before-you-start.md#14-choose-how-to-install)
  - [1.5 Check your understanding](01-before-you-start.md#15-check-your-understanding)
- [Chapter 2: Install on Unraid and Docker](02-install-lodestar-on-unraid-and-docker.md)
  - [2.1 Install with the Unraid template](02-install-lodestar-on-unraid-and-docker.md#21-install-with-the-unraid-template)
  - [2.2 Settings in the Unraid template](02-install-lodestar-on-unraid-and-docker.md#22-settings-in-the-unraid-template)
  - [2.3 Check the user the container runs as](02-install-lodestar-on-unraid-and-docker.md#23-check-the-user-the-container-runs-as)
  - [2.4 Install with Docker Compose](02-install-lodestar-on-unraid-and-docker.md#24-install-with-docker-compose)
  - [2.5 Create the admin password](02-install-lodestar-on-unraid-and-docker.md#25-create-the-admin-password)
  - [2.6 Check your understanding](02-install-lodestar-on-unraid-and-docker.md#26-check-your-understanding)
- [Chapter 3: Keep Lodestar safe](03-keep-lodestar-safe.md)
  - [3.1 Keep the web UI off the internet](03-keep-lodestar-safe.md#31-keep-the-web-ui-off-the-internet)
  - [3.2 Protect the setup token and the password](03-keep-lodestar-safe.md#32-protect-the-setup-token-and-the-password)
  - [3.3 Use a VPN (optional)](03-keep-lodestar-safe.md#33-use-a-vpn-optional)
  - [3.4 Keep logs private](03-keep-lodestar-safe.md#34-keep-logs-private)
  - [3.5 Choose how updates work](03-keep-lodestar-safe.md#35-choose-how-updates-work)
  - [3.6 Know what protects the content filters and API keys](03-keep-lodestar-safe.md#36-know-what-protects-the-content-filters-and-api-keys)
  - [3.7 Back up and restore](03-keep-lodestar-safe.md#37-back-up-and-restore)
  - [3.8 Keep the safe restart check on](03-keep-lodestar-safe.md#38-keep-the-safe-restart-check-on)
  - [3.9 Check your understanding](03-keep-lodestar-safe.md#39-check-your-understanding)
- [Chapter 4: Install on Windows and Linux](04-install-on-windows-and-linux.md)
  - [4.1 Understand the SmartScreen warning](04-install-on-windows-and-linux.md#41-understand-the-smartscreen-warning)
  - [4.2 Check the download before you run it](04-install-on-windows-and-linux.md#42-check-the-download-before-you-run-it)
  - [4.3 Run it or stop](04-install-on-windows-and-linux.md#43-run-it-or-stop)
  - [4.4 Install on Windows](04-install-on-windows-and-linux.md#44-install-on-windows)
  - [4.5 Install on Linux](04-install-on-windows-and-linux.md#45-install-on-linux)
  - [4.6 Fix a data folder warning](04-install-on-windows-and-linux.md#46-fix-a-data-folder-warning)
  - [4.7 Fix the Windows port warning](04-install-on-windows-and-linux.md#47-fix-the-windows-port-warning)
  - [4.8 Keep Lodestar up to date on Windows](04-install-on-windows-and-linux.md#48-keep-lodestar-up-to-date-on-windows)
  - [4.9 Check your understanding](04-install-on-windows-and-linux.md#49-check-your-understanding)
- [Chapter 5: Use Lodestar](05-use-lodestar.md)
  - [5.1 Search and filter](05-use-lodestar.md#51-search-and-filter)
  - [5.2 Inspect a torrent](05-use-lodestar.md#52-inspect-a-torrent)
  - [5.3 Browse Discover and Insights](05-use-lodestar.md#53-browse-discover-and-insights)
  - [5.4 Get alerts and the digest](05-use-lodestar.md#54-get-alerts-and-the-digest)
- [Chapter 6: Troubleshooting](06-troubleshooting.md)
  - [6.1 Common problems](06-troubleshooting.md#61-common-problems)
  - [6.2 Fix Windows service error 3](06-troubleshooting.md#62-fix-windows-service-error-3)
  - [6.3 Get help](06-troubleshooting.md#63-get-help)
- [Chapter 7: Connect other apps](07-connect-other-apps.md)
  - [7.1 Know what other apps can take from Lodestar](07-connect-other-apps.md#71-know-what-other-apps-can-take-from-lodestar)
  - [7.2 Create a Torznab key](07-connect-other-apps.md#72-create-a-torznab-key)
  - [7.3 Connect Prowlarr](07-connect-other-apps.md#73-connect-prowlarr)
  - [7.4 Connect Sonarr or Radarr directly](07-connect-other-apps.md#74-connect-sonarr-or-radarr-directly)
  - [7.5 Read the apps' error messages](07-connect-other-apps.md#75-read-the-apps-error-messages)
  - [7.6 Regenerate or revoke a key](07-connect-other-apps.md#76-regenerate-or-revoke-a-key)
  - [7.7 Follow an alert in a feed reader](07-connect-other-apps.md#77-follow-an-alert-in-a-feed-reader)
  - [7.8 Export your torrents to bitmagnet](07-connect-other-apps.md#78-export-your-torrents-to-bitmagnet)
  - [7.9 Check your understanding](07-connect-other-apps.md#79-check-your-understanding)
- [Chapter 8: Add companions](08-add-companions.md)
  - [8.1 Know what a companion is](08-add-companions.md#81-know-what-a-companion-is)
  - [8.2 Know the safety rules](08-add-companions.md#82-know-the-safety-rules)
  - [8.3 Add a companion with Docker Compose](08-add-companions.md#83-add-a-companion-with-docker-compose)
  - [8.4 Add a companion on Unraid](08-add-companions.md#84-add-a-companion-on-unraid)
  - [8.5 Add a companion on Windows or Linux](08-add-companions.md#85-add-a-companion-on-windows-or-linux)
  - [8.6 See what Lodestar finds and sets up](08-add-companions.md#86-see-what-lodestar-finds-and-sets-up)
  - [8.7 Add a companion you already run](08-add-companions.md#87-add-a-companion-you-already-run)
  - [8.8 Fix a problem](08-add-companions.md#88-fix-a-problem)
  - [8.9 Check your understanding](08-add-companions.md#89-check-your-understanding)
- [Chapter 9: Add workers](09-add-workers.md)
  - [9.1 Know what a worker is and when it helps](09-add-workers.md#91-know-what-a-worker-is-and-when-it-helps)
  - [9.2 Keep the cluster port private](09-add-workers.md#92-keep-the-cluster-port-private)
  - [9.3 Turn on workers and publish the cluster port](09-add-workers.md#93-turn-on-workers-and-publish-the-cluster-port)
  - [9.4 Add a worker with Docker or Unraid](09-add-workers.md#94-add-a-worker-with-docker-or-unraid)
  - [9.5 Add a worker on Linux](09-add-workers.md#95-add-a-worker-on-linux)
  - [9.6 Add a worker on Windows](09-add-workers.md#96-add-a-worker-on-windows)
  - [9.7 Watch your workers](09-add-workers.md#97-watch-your-workers)
  - [9.8 Remove or replace a worker](09-add-workers.md#98-remove-or-replace-a-worker)
  - [9.9 Fix a problem](09-add-workers.md#99-fix-a-problem)
  - [9.10 Check your understanding](09-add-workers.md#910-check-your-understanding)
- [Appendix A: Answers to check your understanding](appendix-a-answers.md)
- [Appendix B: Settings reference](appendix-b-settings-reference.md)
- [Glossary](glossary.md)
- [Revisions](revisions.md)
- [Index](index.md)
<!-- contents:end -->

## What you need

- A server that runs Unraid, Docker, Windows or Linux.
- Fast local storage (SSD or NVMe) for the data folder.
- Port `8090` free on the server for the web page.
- A password manager for the admin password.

## About this guide

This guide covers the published **v0.6.1** release. Last updated `2026-12-25T00:11:00Z`. See the [release notes](../releases/v0.6.1.md) and [downloads](https://github.com/dvortsis/lodestar-v2/releases/tag/v0.6.1).

Facts come from the tagged packaging files, configuration, setup screens and release assets. [`docs/setup.facts.md`](../setup.facts.md) records the sources. Development plans and the v0.5.2 draft do not describe this release.

Existing application captures show example data and may differ visually from v0.6.1. Follow the written release instructions for control order. Unraid figures are stamped illustrations. [`images/SHOTLIST.md`](images/SHOTLIST.md) records the pending release captures.

<!-- nav:start -->
---

[Chapter 1: Before you start →](01-before-you-start.md)
<!-- nav:end -->
