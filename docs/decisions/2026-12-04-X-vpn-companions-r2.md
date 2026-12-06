# X-vpn-companions part 2 decisions

Part 2 of X-vpn-companions (owner §1.7.2, "Companion traffic follows the VPN settings"). Part 1 (#1271, `2026-12-04-X-vpn-companions.md`) bound the qBittorrent Lodestar runs to the crawl interface and refused the companions that can't be bound. This part makes the app say plainly which companions follow it, and states the limits. Runner calls are the runner's (2026-12-04Z).

## The companion's row says whether it follows

- **Each row gets an `interface` field** (`GET /companions`, architecture §18.10). With a crawl interface set, it's one of:
  - `follows`: Lodestar runs it on its direct route and binds it to the interface. On Linux only, where an interface route is built, and only for a name its config can take. A name the crawl accepts but the config can't (a Windows name with a space) is `cant_follow`: its route stays down (security review).
  - `cant_follow`: Lodestar runs it on its direct route, but it can't be bound, so it isn't started (part 1's fail-closed rule). A SOCKS5 route lets it run: Prowlarr only. FlareSolverr can't take one (`cant_follow_route`), so it stays stopped unless the interface is cleared or it runs behind gluetun.
  - `not_run_by_lodestar`: you run it, or it runs in its own container. Lodestar never changes its network setting (part 1), so it doesn't follow.
- **Null when there's nothing to say:**
  - no crawl interface is set;
  - the companion takes no route (gluetun) or isn't here;
  - its own route is SOCKS5 or unreadable. The route line already says where it goes.
- **The rule is the start's own,** read from the same saved route, so the row can't claim more than the start does. The crawl interface needs a restart to change (`crawler.interface` is `restart`), so the value read at start is the one the row uses.
- **The row shows it as one sentence.** The `not_run_by_lodestar` sentence is the runner's: "Doesn't follow your VPN interface: Lodestar doesn't run it." A code this UI doesn't know shows nothing; it's never guessed or printed.
- **Tests:**
  - `rows_say_whether_they_follow_the_crawl_interface` covers each value and each null case: no interface, SOCKS5, gluetun, a container, and one you added.
  - Two web tests cover the row's sentence and an unknown code.

## Stated limits (runner)

The crawl interface's help text (`settings_crawler_interface_set_note`) now says:

- which companions follow the interface, and that ones you run yourself don't;
- **DNS:** qBittorrent's name lookups go through the system resolver, by your usual route (part 1, runner Q2(a)).
- **qBittorrent's own requests:** its GeoIP download, RSS, torrents added by URL and search plugins don't follow `Session\Interface` (part 1). qBittorrent's defaults are unchanged.
- **libtorrent's address fallback:** if binding to the device itself fails, libtorrent binds to the interface's address instead.

These refine §1.7.2; the runner flags them to the owner.

## The kill switch between probes (runner)

- **The route is checked every 15 s** (`EGRESS_PROBE_EVERY`). A probe that finds the interface down or missing holds qBittorrent; one that finds it up lets it start.
- **Between probes, qBittorrent's own binding (`Session\Interface` in its config, written before each start) keeps its traffic on the interface.** Bound to the device, its traffic can't leave by another interface. If the interface goes down between probes, that traffic stops until the interface is back, and the next probe holds qBittorrent. With libtorrent's address fallback, it depends on how the system routes by source address. That's the stated limit above.

## Architecture

- **§18.10's "Companion traffic follows your egress settings" line is corrected.** It said every companion follows, through interface binding on native installs, but:
  - only a companion Lodestar runs is bound;
  - one that can't be bound doesn't start;
  - one you run yourself isn't changed, and its row says so.

## Size budgets raised (runner §2.26)

`main` had 10 to 40 B of room in the three budgets this touches, so any visible text needed more. The runner chose to raise them and keep the stated privacy limits in the app, where people set the interface. The wording was trimmed first, and the fuller text is in the user guide (`docs/user/08-add-companions.md`, section 8.6). Measured with `npm run size:ci`:

| Budget                                 | Before   | Measured | New limit | What grew                                               |
| -------------------------------------- | -------- | -------- | --------- | ------------------------------------------------------- |
| Settings section (own JS + CSS)        | 33.23 KB | 33.56 KB | 33.57 KB  | The VPN interface's set note (en and zh).               |
| Settings messages (on demand)          | 5.3 KB   | 5.58 KB  | 5.6 KB    | The same set note.                                      |
| Settings CompanionsScreen (first view) | 33.24 KB | 33.47 KB | 33.5 KB   | The row's three sentences (en and zh) and their lookup. |

The "Before" figures are `main` after WK-16, which raised two of these by its own registry entry while this PR was open. The runner approved 33.5 and 33.4 KB on the earlier base; the same growth on the new one puts them at measured plus about 30 B, the runner's rule. The runner flags these to the owner.
