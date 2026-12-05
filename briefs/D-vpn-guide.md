# D-vpn-guide: User guide 3.3 becomes Use a VPN (optional), with three routes and a leak check for each

Runner brief, 2026-12-05. A docs slice built by an Opus session. The runner reviews it before merge. M8-DOC-3a waits for it, and that's on the longest chain to 1.0.

- **Branch:** `slice/D-vpn-guide` from current main. **PR title:** `D-vpn-guide: User guide 3.3 becomes Use a VPN (optional), with three routes and a leak check for each`.
- **Owns:** `docs/user/03-keep-lodestar-safe.md`, `docs/user/appendix-b-settings-reference.md`, `docs/user/revisions.md`, `docs/user/index.md` and `docs/decisions/*-D-vpn-guide.md`. Screenshots and diagrams are under `docs/user/images/`; name the folder and any screenshot spec you need at step 0. Don't edit `runner/slices.yaml` or `runner/dashboard.yaml`.
- **Spec:**
  - `docs/owner-decisions.md` §2.85, D8: three routes, each with its leak check and the safe choice recommended.
    - gluetun or any VPN container;
    - a system-wide VPN, Unraid's built-in WireGuard included;
    - no VPN.
  - `docs/plan/2026-11-26-fastest-1.0-proposal.md` §4.6.
  - `.claude/skills/user-docs/SKILL.md`, and the owner's documentation-skills `github-docs`.
  - The facts come from the decisions files only: `docs/decisions/2026-11-28-X-vpn-bind.md`, `-X-vpn-bind-ui.md`, `-X-vpn-hold-macos.md`, `-X-leaktest-vpn-held-down.md`, `2026-11-29-X-vpn-bind-win.md`, `-X-flake-insights-vpn-pill.md`, and `2026-12-04-X-vpn-companions.md` and `-r2.md`, plus the code they name.
  - Describe the setting exactly as the UI and appendix B name it.

## What it adds
- Section 3.3 is rewritten as "Use a VPN (optional)".
  - It explains plainly what a VPN does and doesn't do for Lodestar.
  - It gives the three routes. Each route has steps, how to check for a leak, and what Lodestar shows when the VPN is down (the hold).
  - It recommends the safe choice.
- Appendix B: X-vpn-bind's setting, with its default and its effect.
- Companions behind a VPN, per X-vpn-companions.
- `revisions.md` and `index.md` entries.

## Rules
- Use placeholders, never real addresses, hosts or keys. Use the documentation ranges (192.0.2.0/24, 2001:db8::/32) where an example address is unavoidable.
- No provider endorsements; gluetun is named because the owner named it. No instructions that weaken a safe default.
- Screenshots: use the fixture app and the existing docs screenshot flow (`web/e2e/docs/`, the user-docs skill). Use diagrams where a screenshot can't show a network route.

## Step 0
Reply with:
- the outline;
- the facts you'll state, each with its source;
- the screenshots and diagrams you'll make, and the files you need beyond the owns;
- any fact you couldn't confirm from the code.

Wait for the go. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
