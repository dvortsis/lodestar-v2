# X-vpn-companions decisions (part 1)

Owner §1.7.2: "Companion traffic follows the VPN settings." Until now nothing in the companion wiring read the crawl interface (`crawler.interface`, `dht.interface`; X-vpn-bind), so a companion went out by the normal route whatever it was set to (`docs/decisions/2026-11-28-X-vpn-bind-ui.md` recorded the gap). The runner split this slice in two (2026-12-04Z):

- **Part 1 (this PR):** companions Lodestar installs and runs on Windows and bare-metal Linux.
- **Part 2:** Docker and Unraid templates, the CLI's `companion compose`, the status line, the help text and the user guide.

## The rule

With a crawl interface set, every companion follows it, or doesn't start, or (part 2) the app says plainly that it doesn't. **Unset, nothing changes**: every route is built as before (tests: `no_crawl_interface_leaves_routes_alone` and the unchanged route tests).

## Companions Lodestar runs (managed native installs)

- **A direct setting becomes the crawl interface's route.** A companion's own route (`companions.<id>.egress`, Q18) that is direct is built as an interface route on the crawl interface (`CompanionRoutes::following`), through the same `EgressFactory` probe sources use. A route you chose yourself, SOCKS5, is kept: it's an explicit choice, and its own probe already holds the companion while the proxy is down. An unreadable setting stays down, as before.
- **qBittorrent binds to it before it starts.** `Session\Interface`, `Session\InterfaceName` (the name) and `Session\InterfaceAddress` (empty: any address on that interface) go into its `qBittorrent.conf` before every start (`manager::bind_interface`, `config_files::write_qbittorrent_interface`). Before this, the only binding was set later through its WebUI, so it would have started unbound. The WebUI configure still sets the same interface (`current_network_interface`), as it did for an interface route.
  - The writer is the CMP-3 writer, generalized to keys in any section (`qt_set`): the same refusals of malformed or look-alike keys and sections, everything else kept byte for byte, atomic and private. The name is a checked `InterfaceName` (`A–Z a–z 0–9 _ . : -`), so it needs no quoting in Qt's INI format.
  - A failed write fails the start (`interface_not_written`): it's never started unbound. Test: `a_conf_that_cant_name_the_interface_refuses_the_start`.
- **The kill switch holds it while the interface is down or missing.** The existing gate (CMP-4b, Q9): a route not checked yet counts as down, so qBittorrent is never spawned before the first check finds the interface up, and is stopped when it goes. Tests: `an_interface_route_binds_qbittorrent_first_and_holds_it_until_up` (the conf names the interface, and the companion is held with no run and no pid while the route is unchecked, missing or down) and `routes_follow_the_crawl_interface` (a missing interface's route goes down and never up).
- **Only on Linux.** The interface route is Linux's (`SO_BINDTODEVICE`-style naming); elsewhere `EgressFactory` keeps it down (`unsupported`), so the companion is held. Today that's no loss: qBittorrent's native install is Linux-only (Windows is a guided installer), and Prowlarr can't follow it anywhere.
- **A crawl interface name a companion's config can't hold** (`InterfaceName` is narrower than Linux's own rule, e.g. `wg+0`) gives a route that's down for good (`invalid_interface`): the companion never starts, never on the direct route instead.

## Companions that can't bind an interface: fail closed (runner, Q1)

Prowlarr (and FlareSolverr, which follows Prowlarr's route) have no interface setting. With the crawl interface set and a direct setting, the gate refuses them before anything is spawned (`cant_follow_route`, "Can't follow your VPN setting"), as Q8 already did for any route a companion can't follow. **There's no "go direct anyway" switch** (runner, 2026-12-04Z): Prowlarr's indexer searches show what you search for. The way out is to give Prowlarr its own SOCKS5 route through the VPN, or to clear the interface. Tests: `routes_follow_the_crawl_interface` (Prowlarr is given the interface route, which the gate refuses) and `a_companion_that_cant_bind_is_refused_the_interface_route` (a guard that predates this slice: refused, nothing written for it).

## Companions Lodestar doesn't run are never rebound (runner, 2026-12-04Z)

Lodestar never changes the network binding of a companion it doesn't run (a guided or confirmed qBittorrent, Prowlarr or FlareSolverr you run yourself). This is the brief's "the app says plainly" branch: part 2's status line says, on that companion's own row, "Doesn't follow your VPN interface: Lodestar doesn't run it" whenever an interface is set. The approved design first bound your own qBittorrent through its WebUI; the self-review found three cases where that goes wrong, and the runner dropped it:

- **One you already bound can't be confirmed.** qBittorrent bound the usual way (an interface and an address, or another VPN interface) is "yours", so CMP-8b refuses to change its binding (`would_loosen_companion_setting`), and the confirmation fails where it works today.
- **One in a container published on loopback** counts as on this machine, but its network namespace has no such interface: it would be bound to nothing, and its torrents would stop without a word.
- **One confirmed before the interface was set** would never be bound: nothing reconfigures it at start, so it would stay unbound with no sign.

The confirmation is unchanged from main. Test: `confirming_your_bound_qbittorrent_leaves_its_binding` (bound to `wg0` and `10.2.0.2`, it's confirmed, and nothing written to it names an interface or address).

## DNS: stated, not closed (runner, Q2; flagged to the owner under §2.19)

qBittorrent bound to the interface still looks tracker names up through the computer's own DNS, which may answer from outside the VPN. The crawl itself sends no name outside the interface (X-vpn-bind's DNS section), but a companion's resolver isn't Lodestar's to replace. The runner chose (a): accept it for native installs, and say so plainly. Part 2's help text and status line say that tracker name lookups use the computer's own DNS and may go outside the VPN, and recommend the Docker or Unraid gluetun route, whose DNS goes through gluetun, for full coverage. This refines §1.7.2; the runner flags it to the owner.

## qBittorrent's own requests: stated, not closed (runner)

`Session\Interface` binds libtorrent's traffic: peers, trackers and DHT. qBittorrent's own Qt-side requests (its GeoIP database download, on by default; RSS; torrents added by URL; search plugins) don't follow it and go by the normal route. Lodestar sends qBittorrent magnets only, so its own downloads aren't affected. qBittorrent's defaults are left unchanged (runner); part 2's help text states this limit beside DNS.

## Not changed

No security-relevant default beyond the above (runner). The API's egress choices stay direct and SOCKS5; the interface route comes only from the crawl interface.
