# Release screenshots and pending captures

This guide targets v0.5.1. Existing Search, detail, Discover and Insights images were generated from mock fixtures by `npm run docs:shots`. They are examples, not captures of the published binary. Refresh them against v0.5.1 before treating them as exact release evidence.

The setup illustration uses labels from `web/src/lib/features/auth/messages/en.json` and step order from `SetupForm.svelte` at tag v0.5.1. The Windows illustration uses `packaging/windows/main.wxs` at that tag. Both are stamped illustrations. Unraid illustrations use the template fields.

| Chapter | Screenshot | Source | Status |
|---|---|---|---|
| 2.1 | Unraid Add Container with Repository pinned to `0.5.1` and Data on the pool | Owner | Pending host capture; `unraid-template-illustration.svg` shows the main fields |
| 2.3 | PUID 99 and PGID 100 in Advanced View | Owner | Pending host capture; `unraid-puid-pgid-illustration.svg` (its source stamp is `lodestar.xml:28-31` since the unused Hot path and Cold path fields were removed) |
| 2.5 | Container log with setup token redacted | Owner | Pending host capture |
| 2.5 | v0.5.1 setup: token, Legal Notice, then password | Release UI | Pending release capture; `setup-v051-illustration.svg` replaces the development setup capture |
| 3.3 | Settings → Crawler, VPN interface with `wg0` typed in and its note | Mock fixtures | Present (`settings-vpn-interface.png`, from `npm run docs:shots`); newer than v0.5.1 |
| 3.3 | Insights and the status pill showing VPN down, with the reason | Mock fixtures | Present (`insights-vpn-down.png`, from `npm run docs:shots`); newer than v0.5.1 |
| 3.3 | Unraid's WireGuard tunnel page (VPN Manager), with keys and addresses hidden | Owner | Pending host capture, with the Unraid version in the caption |
| 4.2 | Checksum and Minisign verification | Owner | Pending host capture |
| 4.3 | SmartScreen More info and Run anyway | Owner | Pending host capture |
| 4.4 | MSI Options with both boxes unchecked | Owner | Pending host capture; `windows-options-illustration.svg` |
| 4.4 | Windows Services showing Lodestar: Automatic (Delayed Start), `NT SERVICE\Lodestar` | Owner | Pending host capture; `windows-service-illustration.svg` (source: `packaging/windows/main.wxs` `ServiceInstall`) |
| 4.6 | Insights exception for a data folder on a FUSE or network filesystem | Fixture capture | Pending; needs a `data_filesystem` fixture in `web/e2e/docs/shots.docs.ts` |
| 4.7 | Insights exception with the `netsh` command | Fixture capture | Pending; needs an `ephemeral_ports` fixture in `web/e2e/docs/shots.docs.ts` |
| 4.8 | Updates status card with a version available and Install now (newer than v0.5.1) | Fixture capture | Pending; needs a Windows updates fixture in `web/e2e/docs/shots.docs.ts`; until then `windows-update-status-illustration.svg` (source: `web/src/lib/features/settings/updates/messages/en.json`) |
| 5.1 | Search with facets and composition bars | Existing mock fixtures | Present; pending v0.5.1 verification (`search-light.png`, `search-dark.png`) |
| 5.2 | Torrent detail drawer | Existing mock fixtures | Present; pending v0.5.1 verification (`detail-light.png`, `detail-dark.png`) |
| 5.3 | Discover and Insights | Existing mock fixtures | Present; pending v0.5.1 verification (`discover-{light,dark}.png`, `insights-{light,dark}.png`) |
| 5.3 | Status pill in normal and stalled states | Release UI | Pending release capture |
| 7.2 | Settings → Outputs with the Torznab address and a key named Prowlarr | Mock fixtures | Present (`outputs-light.png`, `outputs-dark.png`, from `npm run docs:shots`); newer than v0.5.1. The address shows the test server's origin |
| 7.3 | Prowlarr's Generic Torznab form with URL, API Path `/api` and API Key | Owner | Pending capture from Prowlarr, with the key hidden and the version in the caption |
| 7.7 | bitmagnet export section of Settings → Outputs | Mock fixtures | Present (`outputs-export-light.png`, `outputs-export-dark.png`); newer than v0.5.1 |
| 7.7 | bitmagnet export showing Done | Fixture capture | Pending; needs an export-job fixture in `web/e2e/docs/shots.docs.ts` (newer than v0.5.1) |
| 8.5 | Settings → Companions with qBittorrent, its health and the Install dialog (newer than v0.5.1) | Fixture capture | Pending; `companions.routes.test.ts` has no docs shots yet, so add a test to `web/e2e/docs/shots.docs.ts`; until then `images/companions/companions-screen-illustration.svg` (labels from `web/src/lib/features/settings/companions/messages/en.json`) |
| 8.5 | The Install dialog's **Sandbox** line, with the warning and the checkbox at **Off** (newer than v0.5.1) | Fixture capture | Pending; needs a test in `web/e2e/docs/shots.docs.ts` |
| 8.5 | A companion row held with **Not started: its sandbox level dropped**, its two levels and **Start at this level** (newer than v0.5.1) | Fixture capture | Pending; needs a test in `web/e2e/docs/shots.docs.ts` and a fixture row with `held` |
| 8.4 | Unraid `flash` share showing `config/plugins/dockerMan/templates-user` | Owner | Pending host capture |
| 8.5 | qBittorrent Tools → Options → Web UI with IP address `127.0.0.1` (Windows) | Owner | Pending capture from qBittorrent, with the version in the caption |
| 9.4 | Add a worker dialog with Docker selected and an example token | Fixture capture | Present (`workers/workers-add.png`, from `npm run docs:shots`); newer than v0.5.1. The token is an example, not a real one |
| 9.4 | Unraid Add Container for Lodestar-worker with Join address, Join token and State path | Owner | Pending host capture, with the join token empty or hidden and the Unraid version in the caption |
| 9.6 | The Windows installer's mode page and Join an existing Lodestar page | Owner | Pending host capture, with the token field empty and the Windows version in the caption |
| 9.7 | Settings → Workers with three example workers | Fixture capture | Present (`workers/workers-list.png`, from `npm run docs:shots`); newer than v0.5.1 |
| 9.7 | A worker's details with its actions and budget | Fixture capture | Present (`workers/workers-drawer.png`, from `npm run docs:shots`); newer than v0.5.1 |
| 9.7 | Status pill with the fleet ("· 3 workers · 4.2k/h") and Insights By worker with Marginal gain | Fixture capture | Pending; needs a fleet and a per-worker stage fixture in `web/e2e/docs/shots.docs.ts` |

`setup-notice.png`, `setup-screen.png` and `sources-{light,dark}.png` remain development assets. They are not used as v0.5.1 setup or Sources instructions. Sources, webhook setup and safe restart are outside this release guide.
