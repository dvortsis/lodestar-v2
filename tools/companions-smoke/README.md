# companions-smoke

X-cmp-real-smoke's test of the real, pinned companions under `packaging/systemd/lodestar.service`. The **Companions, for real** workflow runs it on a throw-away machine: by hand, and on pull requests that change the catalogue, the unit or the smoke. Standard library Python. Decisions: `docs/decisions/2026-12-25-X-cmp-real-smoke.md`.

## Files
- `smoke.py`: the stages. It needs root and systemd, installs Lodestar's service and doesn't clean up, so never run it on a computer you use.
- `windows.py`: Prowlarr under the Windows service, with `smoke.py`'s stages. It needs an administrator and the MSI. Decisions: `docs/decisions/2026-12-26-X-cmp-real-smoke-win.md`.
- `calls.py`: what the service starts and what becomes of it, for the report of an install that failed.
- `lib.py`: the API client, the report and the parsers.
- `test_smoke.py`: tests that run anywhere: `python3 -I -m unittest discover -s tools/companions-smoke -p 'test_*.py' -v`.

## The stages
1. **Set up:** Lodestar runs under the shipped unit. A drop-in sets its address and turns the DHT and updates off; it changes no hardening.
2. **Prowlarr:** install, health, its login and its listening address, under both choices of **Ask for a login**, each right after the change and after restarts of Prowlarr and Lodestar.
3. **qBittorrent:** the shipped unit lets it write to no downloads folder, so the install is refused, as the guide says. With one folder opened (`ReadWritePaths=`), it's installed, looked at, restarted and removed.
4. **A qBittorrent of your own:** the program from stage 3, under another account, goes through the guided steps. Its port was Lodestar's own qBittorrent's a moment before, so Lodestar is restarted first, as its dialog says.

**When an install fails,** the report gets Lodestar's own reason, the service's processes meanwhile and what the smoke's firewall refused. The same install is then made once more with the service's system calls recorded (`strace`): what it starts, how that ends and what the system refuses. The check stays failed.

## What the log says
Job logs are public. When every check held, the log lists them, and only counts those about a website's requests. Otherwise it says only that the smoke didn't pass, or that it couldn't run to its end because a download was refused. The report (its first 40 KB, with what failed on top) follows between two marker lines, encrypted to `fuzz/findings.pem`. If it can't be encrypted, the log says so and it isn't printed. `fuzz/README.md` says who holds the key and how to open one.
