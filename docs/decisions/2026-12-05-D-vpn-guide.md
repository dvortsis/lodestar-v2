# D-vpn-guide decisions

User guide section 3.3 becomes "Use a VPN (optional)" (owner §2.85, D8; plan `docs/plan/2026-11-26-fastest-1.0-proposal.md` §4.6). The facts come from the X-vpn-bind, X-vpn-bind-ui, X-vpn-bind-win, X-vpn-hold-macos, X-leaktest-vpn-held-down and X-vpn-companions (parts 1 and 2) decisions. The runner answered step 0's questions (2026-12-05Z).

## Calls

- **Three routes, the safe choice first** (runner, Q4):
  - **A**, gluetun or another VPN container: recommended on Docker and Unraid. It covers companions and name lookups too.
  - **B**, a system-wide VPN with **Settings → Crawler → VPN interface**: recommended on Windows. For Lodestar run by hand on Linux it works.
  - **C**, no VPN: only if you accept that peers see your home IP address.
- **The packaged Linux service can't use VPN interface yet** (runner, review of #1322). Its unit's `RestrictAddressFamilies` has no `AF_NETLINK`, so the interface check (`getifaddrs`) fails and the interface always reads as missing. That fails closed: crawling stays stopped (the known S8-55 and companions Q20). Adding `AF_NETLINK` relaxes hardening, which is the owner's call, so the guide never tells readers to edit the unit. On Linux it recommends route A, or a system-wide VPN with the VPN's own kill switch.
- **Resetting a setting that stops the start, per platform** (runner, review of #1322): Unraid's one-off container, Compose's `run --rm`, Windows' elevated `lodestar.exe`, and the bare command for a hand-run Lodestar. For the Linux service, put `dht.bind` back in `/var/lib/lodestar/config.toml`; a reset run as the service is planned (`docs/operations.md` §10).
- **Route B on Docker and Unraid needs host networking** (runner, Q1). A container on Docker's bridge network can't see the host's VPN interface. That's Docker's behaviour, so it's stated without a test of ours. Unraid's "VPN tunneled access" network for containers is described at concept level only, as untested with Lodestar, with no steps. Its screenshot is owner-supplied and pending in `SHOTLIST.md`.
- **VPN interface inside gluetun, as an optional extra layer** (runner, Q2). Set it to gluetun's tunnel (`wg0`, or `tun0` with OpenVPN) on top of gluetun's kill switch. The guide says how to confirm it (the status pill isn't **VPN down** while the tunnel is up). It also says that a gluetun tunnel restart briefly shows **VPN down**, then resumes, because gluetun deletes and remakes `wg0` (X-leaktest-vpn-held-down) and Lodestar checks every 2 s (X-vpn-bind).
- **Leak checks.**
  - Route A: gluetun's post-rules check, plus the **VPN down** check when the interface is set.
  - Route B: disconnect the VPN and see **VPN down**; reconnect and see it resume. An optional, advanced `tcpdump` check follows, in a `<details>` block, with a placeholder interface name (runner, Q3). It captures only packets sent from the DHT port (`udp src port`), so inbound packets don't read as a leak (runner, review of #1322).
  - Route C: nothing to check, said plainly.
- **Remote workers:** the guide says a worker with the setting refuses to start "in this release", without naming the follow-up slice (runner).
- **Companions:** a short summary, linking section 8.6, which already holds the full text (X-vpn-companions part 2), rather than repeating it.
- **Glossary:** "VPN down" and "VPN interface" are added, with the wording of `docs/ui-glossary.md`.

## Screenshots

- `settings-vpn-interface.png` and `insights-vpn-down.png`, two new tests in `web/e2e/docs/shots.docs.ts`, over the mock fixtures (granted at step 0).
  - The settings test serves the settings index from its golden, as `settings.routes.test.ts` does, because the shared mock has no VPN interface field.
  - It captures the window, not the full page, so the sticky save bar doesn't cover the field.
  - The Insights shot is cropped to the top bar and the context bar (runner, review of #1322). Its Health tile reads "Paused" under the VPN hold, a product gap the runner queues separately.
  - The Insights test sets the paused clock to the overview fixture's own time, so its times read "1 minute ago". It then runs the clock 31 s, so the top bar and its status pill mount.
