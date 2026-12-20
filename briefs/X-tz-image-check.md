# X-tz-image-check

Runner brief, 2026-12-20T03:05Z. Packaging and CI. Small slice.

## Goal
The guide says `TZ` sets the digest hour and the update install window in the container (#1592, #1596). Prove that the release image honours it: the distroless image ships tzdata, and jiff reads `/usr/share/zoneinfo` through `tzdb-zoneinfo`. A regression there (a base-image change, a jiff feature change) must fail CI.

## Owns
- the image smoke job that builds and runs the Docker image (find it in `.github/workflows/ci.yml` or `release.yml`, the "smoke (linux/amd64)" job) and its script
- `docs/decisions/2026-12-20-X-tz-image-check.md`, with a heading naming the PR

## What to build
1. **Step 0:** find where the image is started in CI and how it's probed. Report:
   - whether `/system`'s `host.time_zone` and the updates status's `window_zone` are reachable unauthenticated, or what auth the smoke already uses;
   - how many seconds the extra run adds.
2. **One extra container run** with `TZ=Europe/Berlin`. Assert that `window_zone` (or `host.time_zone`) reads `Europe/Berlin`. Also assert the default run, with no TZ, reads `UTC`.
   - Wait for readiness with the smoke's existing condition, with a deadline of at least 10 s. No fixed sleeps.
3. Don't widen what triggers the job. It runs where the image smoke already runs.

## Process
Step 0: reply with your findings and plan; I'll approve them. Branch `slice/X-tz-image-check` from main, PR titled `X-tz-image-check: <title>`. Follow the steward skill and send `ready <n> <sha>` after ci-ok.
