# X-cmp-real-smoke-win decisions

The smoke of the real companions (X-cmp-real-smoke) on Windows, for 1.0: Prowlarr under the service that the MSI installs. Its rules are the same: the public log, the encrypted report, pinned downloads through Lodestar alone, and nothing crawls.

- **A second job in the same workflow, and one more script.** `tools/companions-smoke/windows.py` uses `smoke.py`'s Prowlarr stages. Only what differs on Windows is in it.
- **qBittorrent isn't installed.** On Windows Lodestar leaves its installer to you, and the smoke checks that it says so.
- **There's no sandbox on Windows.** The smoke checks that Lodestar says so, and that an install goes ahead only once that's accepted.
- **Firewall rules by program, before the first start:** Lodestar and the pinned Prowlarr get out over HTTPS only. The smoke stops if the firewall is off, a rule is missing or a program runs that has none.
- **Two checks of its own:** Prowlarr runs under the service's account, and it ends when the service does.

## Tests
- `tools/companions-smoke/test_smoke.py`: the listeners read from `netstat`, the fence's rules, when it stands and which programs it covers, and an install without a sandbox.
