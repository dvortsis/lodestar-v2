# X-cmp-real-smoke decisions

The smoke of the real, pinned companions that `2026-11-28-CMP-G.md` left open (plan `docs/plan/2026-11-06-v06-companions.md`, Q20). This first part covers qBittorrent and Prowlarr under the systemd unit; gluetun's follows in a pull request of its own (runner, 2026-12-25).

- **A workflow of its own, and a script** (runner, 2026-12-25): `.github/workflows/companions-real-smoke.yml` and `tools/companions-smoke/`, not a Rust test. It needs root, systemd and the pinned downloads, which no test run here may count on. `companions-smoke.yml` stays as it is: it reaches no network.
- **When it runs:** by hand, and on pull requests that change the catalogue, the unit or the smoke itself. It's not in `ci-ok`, because a download it needs can be refused by the site it comes from.
- **It works through Lodestar's API,** as the app does. The companions are fetched and checked by Lodestar alone, from the catalogue's pins. The qBittorrent for the guided steps is a copy of the installed one, so the script downloads nothing.
- **The unit is the shipped file.** A drop-in sets the address and turns the DHT and updates off. One more opens a single folder for qBittorrent's downloads, after the smoke has seen that the unit alone refuses it. For every check, nothing else of the hardening is changed, and what fails under it goes to the runner (Q20: no relaxation).
  - **After an install that failed,** the smoke makes it once more with the service's system calls recorded, for the encrypted report (runner, 2026-12-25). The check has failed by then and stays failed.
- **Nothing crawls, and the smoke checks it:** the DHT is off from the first start and the crawler paused, qBittorrent has no torrent and its DHT, peer exchange and local discovery are off, and Prowlarr has no indexer. Firewall rules, set before the first start, let the service and the companions out over HTTPS only, so this also holds in the seconds before those settings are made.
- **The public log names the checks only when all of them held** (runner, 2026-12-25; `docs/security/v1/README.md` §5). What a website's request gets is only counted, even then. Otherwise it says that the smoke didn't pass, and no more. The report is always encrypted to `fuzz/findings.pem`, as `2026-12-23-X-fuzz-finds-private.md` has it for the fuzz jobs. If that can't be done, nothing is run.
- **A refused download is "couldn't run",** not a fault of the program: a site that refuses it, is too slow or can't be reached. A wrong checksum or a folder that can't be written to is a failed check. The job is red all the same, since nothing was tested.

## Tests
- `tools/companions-smoke/test_smoke.py`: each look from outside fails on a stand-in that's set wrong, a failure is named in the encrypted report only, only a site's refusal counts as "couldn't run", a write without a body is sent as Lodestar takes it, and the firewall rules come in the right order. The workflow runs them first.
