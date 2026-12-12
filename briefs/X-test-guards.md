# X-test-guards (builder brief, 2026-12-12)

**Slice:** X-test-guards, two test-strength follow-ups from the #1427 and #1431 reviews. Test-only slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-test-guards` from current `main`.
**PR title (exact):** `X-test-guards: The VPN log leak check and the Overview icon wait can't pass vacuously`
**Owns:** the VPN-down Logs test from #1427 (find it in step 0 via `docs/decisions/2026-12-12-X-vpn-logs.md`), `web/src/lib/features/settings/overview/OverviewScreen.test.ts`, `docs/decisions/2026-12-12-X-test-guards.md`, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`). Tests only: no product code change. If a product change looks needed, stop and report.

## Problem
1. The #1427 test that checks a VPN-down log line doesn't leak an address matches `ip:port`, so a leak of the bare IP would pass. Use an address from a documentation range (RFC 5737 or RFC 3849) that no other fixture uses, and fail on the IP alone in any form.
2. `OverviewScreen.test.ts` `iconsLoaded` waits until every screen with no icon of its own has swapped the gear. If no screen lacked its own icon, the wait would pass at once and the teardown flake (#1431) would come back unnoticed. Add a one-line guard that at least one such screen exists.

## Do
1. Step 0: read the two decisions files and the tests.
2. Show each guard bites: describe in the report how you made each new assertion fail (a temporary local change, reverted).
3. Wait with a deadline of at least 10 s; no fixed sleeps.
4. Web set: npm run check, npx vitest run, npm run build, npm run size:ci, and Playwright for any touched e2e spec.
