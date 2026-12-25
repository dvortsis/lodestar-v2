# companions-smoke

X-cmp-real-smoke's test of the real, pinned companions under `packaging/systemd/lodestar.service`. The **Companions, for real** workflow runs it on a throw-away machine: by hand, and on pull requests that change the catalogue, the unit or the smoke. Standard library Python. Decisions: `docs/decisions/2026-12-25-X-cmp-real-smoke.md`.

## Files
- `smoke.py`: the stages. It needs root and systemd, installs Lodestar's service and doesn't clean up, so never run it on a computer you use.
- `start.py`: starts a companion by itself, for the report of an install that failed.
- `lib.py`: the API client, the report and the parsers.
- `test_smoke.py`: tests that run anywhere: `python3 -I -m unittest discover -s tools/companions-smoke -p 'test_*.py' -v`.

## The stages
1. **Set up:** Lodestar runs under the shipped unit. A drop-in sets its address and turns the DHT and updates off; it changes no hardening.
2. **Prowlarr:** install, health, its login and its listening address, under both choices of **Ask for a login**, each right after the change and after restarts of Prowlarr and Lodestar.
3. **qBittorrent:** the shipped unit lets it write to no downloads folder, so the install is refused, as the guide says. With one folder opened (`ReadWritePaths=`), it's installed, looked at, restarted and removed.
4. **A qBittorrent of your own:** the program from stage 3, under another account, goes through the guided steps.

**When an install fails,** the report gets Lodestar's own reason, the processes seen and what the smoke's firewall refused meanwhile. The smoke then starts a copy of the program through Lodestar's launcher as Lodestar does, and with one thing changed at a time (its environment, its folders, no sandbox), with what it said, how it ended and which system calls were refused. If it starts by itself, the unit is looked at: it's installed again with the hardening undone, and the one line it fails under is searched for by halves. That's for the report only: the check stays failed, and the unit in the repository isn't touched.

## What the log says
Job logs are public. When every check held, the log lists them, and only counts those about a website's requests. Otherwise it says only that the smoke didn't pass, or that it couldn't run to its end because a download was refused. The report (its first 40 KB, with what failed on top) follows between two marker lines, encrypted to `fuzz/findings.pem`. If it can't be encrypted, the log says so and it isn't printed. `fuzz/README.md` says who holds the key and how to open one.
