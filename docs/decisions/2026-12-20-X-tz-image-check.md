# X-tz-image-check decisions (#1599)

The image smoke proves the release image honours `TZ`, which the guide says sets the digest hour and the update install window in the container (#1592, #1596). A base-image change that drops the zone data, or a jiff feature change that stops reading it, fails CI.

Owns:
- the "smoke (linux/amd64)" job in `.github/workflows/release.yml`;
- its script, `packaging/smoke/flow.py` (`zone`);
- this file.

## The check
- **What it reads:** `/updates` `policy.window_zone`, the system zone jiff resolves from `TZ` and the image's zoneinfo (`tz-system`, `tzdb-zoneinfo`).
  - It also requires `unavailable` to be null. An update engine that couldn't be built reads "UTC" whatever the zone, so its value would prove nothing.
- **What it doesn't assert:** `/system` `host.time_zone` is printed, but it echoes the environment and proves nothing about the image.
- **The default run, with no `TZ`,** must read `UTC`.
- **The `TZ=Europe/Berlin` run** must read `Europe/Berlin`.
- **The wait is condition-based:** up to 30 s for the zone, and the smoke's own health loop (60 × 2 s) for the container. There are no fixed sleeps.
- **`lodestar-tz` reuses the smoke's session and data folder,** so it needs no second setup.
  - It stops cleanly.
  - Its log is in the always-run "Container logs" step, which removes it after a failure.
- **Triggers are unchanged.** It runs wherever the image smoke runs, and adds about 10 s.
