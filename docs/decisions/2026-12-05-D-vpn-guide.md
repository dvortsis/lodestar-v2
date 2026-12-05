# D-vpn-guide decisions

User guide section 3.3 becomes "Use a VPN (optional)" (owner §2.85, D8; plan `docs/plan/2026-11-26-fastest-1.0-proposal.md` §4.6). The facts come from the X-vpn-bind, X-vpn-bind-ui, X-vpn-bind-win, X-vpn-hold-macos, X-leaktest-vpn-held-down and X-vpn-companions (parts 1 and 2) decisions. The runner answered step 0's questions (2026-12-05Z).

## Calls
- **Three routes, the safe choice first** (runner, Q4):
  - **A**, gluetun or another VPN container: recommended on Docker and Unraid. It covers companions and name lookups too.
  - **B**, a system-wide VPN with **Settings → Crawler → VPN interface**: recommended on Windows and on Linux without Docker.
  - **C**, no VPN: only if you accept that peers see your home IP address.
- **Route B on Docker and Unraid needs host networking** (runner, Q1). A container on Docker's bridge network can't see the host's VPN interface. That's Docker's behaviour, so it's stated without a test of ours. Unraid's "VPN tunneled access" network for containers is described at concept level only, as untested with Lodestar, with no steps. Its screenshot is owner-supplied and pending in `SHOTLIST.md`.
- **VPN interface inside gluetun, as an optional extra layer** (runner, Q2). Set it to gluetun's tunnel (`wg0`, or `tun0` with OpenVPN) on top of gluetun's kill switch. The guide says how to confirm it (the status pill isn't **VPN down** while the tunnel is up). It also says that a gluetun tunnel restart briefly shows **VPN down**, then resumes, because gluetun deletes and remakes `wg0` (X-leaktest-vpn-held-down) and Lodestar checks every 2 s (X-vpn-bind).
- **Leak checks.**
  - Route A: gluetun's post-rules check, plus the **VPN down** check when the interface is set.
  - Route B: disconnect the VPN and see **VPN down**; reconnect and see it resume. An optional, advanced `tcpdump` check on the normal interface follows, in a `<details>` block, with a placeholder interface name (runner, Q3).
  - Route C: nothing to check, said plainly.
- **Remote workers:** the guide says a worker with the setting refuses to start "in this release", without naming the follow-up slice (runner).
- **Companions:** a short summary, linking section 8.6, which already holds the full text (X-vpn-companions part 2), rather than repeating it.
- **Glossary:** "VPN down" and "VPN interface" are added, with the wording of `docs/ui-glossary.md`.

## Screenshots
- `settings-vpn-interface.png` and `insights-vpn-down.png`, two new tests in `web/e2e/docs/shots.docs.ts`, over the mock fixtures (granted at step 0).
  - The settings test serves the settings index from its golden, as `settings.routes.test.ts` does, because the shared mock has no VPN interface field.
  - It captures the window, not the full page, so the sticky save bar doesn't cover the field.
  - The Insights test sets the paused clock to the overview fixture's own time, so its times read "1 minute ago". It then runs the clock 31 s, so the top bar and its status pill mount.
