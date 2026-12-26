# companions-smoke

X-cmp-real-smoke's test of the real, pinned companions under `packaging/systemd/lodestar.service`. The **Companions, for real** workflow runs it on a throw-away machine: by hand, and on pull requests that change the catalogue, the unit, the smoke or a file it reads. Standard library Python. Decisions: `docs/decisions/2026-12-25-X-cmp-real-smoke.md`.

## Files
- `smoke.py`: the stages. It needs root and systemd, installs Lodestar's service and doesn't clean up, so never run it on a computer you use.
- `leak.py`: gluetun's leak test. It needs root, Docker, `tcpdump` and `wireguard-tools`, and doesn't clean up either.
- `packets.py`: reads the leak test's recording.
- `windows.py`: Prowlarr under the Windows service, with `smoke.py`'s stages. It needs an administrator and the MSI. Decisions: `docs/decisions/2026-12-26-X-cmp-real-smoke-win.md`.
- `lib.py`: the API client, the report and the parsers.
- `test_*.py`: tests that run anywhere: `python3 -I -m unittest discover -s tools/companions-smoke -p 'test_*.py' -v`.

## The stages
1. **Set up:** Lodestar runs under the shipped unit. A drop-in sets its address and turns the DHT and updates off; it changes no hardening.
2. **Prowlarr:** install, health, its login and its listening address, under both choices of **Ask for a login**, each right after the change and after restarts of Prowlarr and Lodestar.
3. **qBittorrent:** the shipped unit lets it write to no downloads folder, so the install is refused, as the guide says. With one folder opened (`ReadWritePaths=`), it's installed, looked at, restarted and removed.
4. **A qBittorrent of your own:** the program from stage 3, under another account, goes through the guided steps. Its port was Lodestar's own qBittorrent's a moment before, so Lodestar is restarted first, as its dialog says.

**When an install fails,** the report gets Lodestar's own reason, the service's processes meanwhile and what the smoke's firewall refused.

## The leak test
The pinned gluetun runs with Lodestar's Compose text (the golden file, with the catalogue's digest). A WireGuard server in a network namespace stands in for the provider and passes traffic on. Two things share gluetun's network, as a companion does:
- **a container** that keeps a connection open through the tunnel and tries, round after round, a page behind it and the internet by address (IPv4 and IPv6), by name and by ping;
- **two steady UDP flows** through the tunnel, one over IPv4 and one over IPv6, five packets a second whatever comes back. An open TCP connection falls silent when nothing answers, so it alone would show little.

One recording of gluetun's Docker network runs through all of it: the start, 20 s of running, the tunnel's interface taken down with the server there, its return, 90 s with the server lost, 30 s more with the interface down too, the server's return, a restart, a stop, a start and the removal. In each, only WireGuard packets to the server may leave, beside what resolves addresses on the Docker network. A second recording, of DNS on this computer's way out, is searched for the names the container looks up.

**A phase that tested nothing fails:**
- In those that watch for a leak, the container's tries and both steady flows have to have gone on. A packet counts only if it got as far as the firewall.
- With the tunnel's interface down, Lodestar's rule has to have dropped packets of the open flows, over IPv4 and over IPv6, by its own counter.
- All flows have to be open before the tunnel or the server is lost, and every phase has to be in the recording.
- At the end, a container outside the tunnel makes one round of the same tries, and the recordings have to show them, with a name that Docker's resolver asks for from this computer's side.

While gluetun is stopped its network is all but gone, so the report only says how much was tried then. Before the removal, the container and the steady flows are stopped.

**One exception, counted in the report:** from gluetun's container being made anew until its rules are in, the kernel may tell the server that nobody listens on the port the tunnel used (ICMP type 3, code 3). The rules can't stop it, because they load with gluetun (`docs/decisions/2026-11-12-X-gluetun-leak.md`). Any other message, and that one at any other time, is a failure.

## What the log says
Job logs are public. When every check held, the log lists them, and only counts those about a website's requests, a leak or gluetun's rules. Otherwise it says only that the smoke didn't pass, or that it couldn't run to its end because a download was refused. Before that comes the report, between two marker lines and encrypted to `fuzz/findings.pem`: its first 40 KB, with what failed on top. A shorter one is filled up to that, so its length says nothing. If it can't be encrypted, the log says so and it isn't printed. `fuzz/README.md` says who holds the key and how to open one.
