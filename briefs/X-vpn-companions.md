# X-vpn-companions: Companion traffic follows the crawl interface, or the app says plainly that it doesn't

Runner brief, 2026-12-04. Opus, core work: untrusted network and a privacy control (runner records r25). R-v1-cut waits for it.

- **Branch:** `slice/X-vpn-companions` from current main. **PR title:** `X-vpn-companions: Companion traffic follows the crawl interface, or the app says plainly that it doesn't`.
- **Owns:** `crates/companions/**`, `docs/decisions/*-X-vpn-companions.md`. Help text and Settings strings for companions, if the design needs them, by agreement with the runner at step 0. Don't edit `runner/slices.yaml` or `runner/dashboard.yaml`.
- **Spec:** `docs/owner-decisions.md` §1.7.2 (companion traffic follows the VPN settings), `docs/decisions/2026-11-28-X-vpn-bind-ui.md`, `docs/decisions/*-X-vpn-bind.md`, architecture §18.10, `runner/standards.md`.

## The gap
The owner's §1.7.2 says companion traffic follows the VPN settings, but nothing in `crates/companions` reads `crawler.interface`. On Docker and Unraid, a generated companion service stays on the VPN only when it joins gluetun's network.

## Step 0
Read the companion install and run paths and how each supported companion reaches the network. Reply with the design and wait for the go. For example:
- a companion the app installs is set to the same interface where the client supports it;
- on Docker and Unraid, the generated service joins the VPN container's network;
- otherwise install is refused, or the app says plainly that the companion's traffic does not follow the crawl interface, while an interface is set.
Include the help text corrected to match, the tests (including a fail-closed case when the interface is down or missing), and the size.

## Rules
- One at a time with X-cmp01-fix, which also owns `crates/companions/src/**`.
- /security-review before you mark ready. No fixed sleeps; condition waits need deadlines of at least 10 s. No CPU load tests 06:00Z–15:00Z.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
