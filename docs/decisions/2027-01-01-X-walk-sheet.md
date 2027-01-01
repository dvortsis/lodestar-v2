# X-walk-sheet decisions

The cold walk on testerbox has its sheet, `docs/operations/v1-testerbox/walk.md`, and a script, `docs/soak/tools/cold_walk/walk.sh`. The fresh session isn't reviewed and can make mistakes, so the sheet has to hold whatever it does.

## The fence
- **The walk gets a Docker daemon of its own, in gluetun's network namespace** (runner, 2026-12-30). Access to testerbox's own Docker is root on testerbox: one wrong command could remove the VPN container, and a forgotten network setting would crawl with the home address. In the walk's daemon a wrong network has no way out, because its own iptables rules, NAT and forwarding are off and gluetun's firewall is the only one.
- **No firewall rules beside it.** The host guard and both leak tests stay, as for every crawl.
- **`docker` is the walk's for everyone while it runs,** by a wrapper in `/usr/local/bin`. A wrapper only in the session's folder would need a changed PATH, and an agent's shell forgets that between two commands. Once the walk has ended, the wrapper refuses instead of going: a session still at work would otherwise get the real one. Only the sheet's last step takes it away, after the session has stopped. The backstop leaves it, and with it the bench loop's pause.
- **The VPN container has a stand-in there,** the same image asleep on the same network. So the guide's two check commands show the real firewall rules and the real tunnel.
- **It stops mistakes, not an attack.** The daemon is privileged and the session has root. So the script also watches, and compares testerbox's Docker, the VPN container, its firewall rules and the stack's file list before and after.
- **A walk that was cut off never says `ok walk`,** and the end run alone remembers every earlier finding.
- **A Lodestar outside Docker ends the walk but isn't killed** (runner, 2027-01-01): a kill by name could hit something else. The sheet tells testerbox's session to stop it at once.

## The fresh session
- **It's a subagent of testerbox's own session** (runner, 2026-12-30): no new login, no token, no extra user. The sheet checks first that no instruction file about the project reaches it.
- **It gets a browser,** because the first run is in the web UI. It opens only Lodestar's address, and keeps the login between runs.
- **The password goes into one file,** so the script can look for it in the report. A report with a password, magnet, hash, key, token, address or path isn't printed, only the kind and the line's number. Torrent names are for a person to find.

## The leftovers
- **A sample without a readable snapshot is held to the limits of the nearest sample of the same process** (`analyze_cr0.py`). It's still counted as a missing snapshot, and not as one that named its limits.
- **The Windows collector's stop after a sleep** had tests for its arithmetic only. CI now takes the whole collector through one on a simulated clock.
- **The plain mode of `linux/collect.py` stays as it is.** It does hold a crawl to 32 lookups, so with 1.0's defaults it would stop a sound one. No gate and not the walk uses it: the 24-hour run passes `--round 2`, which has the preset's limits.

## What was tried, and what wasn't
- **With a real Docker, real iptables and the real gluetun image,** by hand (`COLD_WALK_DOCKER=1`): a whole walk, with the page opened through the VPN container and by the browser. Containers on a wrong network sent nothing out beside the tunnel, by a packet counter. Afterwards the machine's own lists were the same as before. A container started in the machine's own Docker was stopped. This was a development machine, never testerbox. The tunnel led nowhere, and Lodestar was a page with its name.
- **In CI,** with stand-ins for Docker, the firewall and systemd: the order of the steps, each stop, the end after a kill, and the report.
- **Not tried:** a live tunnel, a crawl, the real Lodestar image, the real leak test within the script, `systemd-run` with its limits, and a subagent with the brief. The first walk is where those meet.
