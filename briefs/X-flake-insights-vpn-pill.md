# X-flake-insights-vpn-pill (runner brief, 2026-11-29; for a Duet-owned slot)

- **Slice:** X-flake-insights-vpn-pill. Sonnet, UI test (a flake fixed once, at the root).
- **Branch:** `slice/X-flake-insights-vpn-pill` from current `main`.
- **PR title (exact):** `X-flake-insights-vpn-pill: The VPN-down test waits for the status pill's count`
- **Ready signal:** `ready <full sha>`. Only the runner merges.

## The flake
- `web/e2e/insights.routes.test.ts:196`, "VPN down says the crawl stopped to protect you…", failed on #1197 (2026-11-29): `getByTestId('status-pill-count')` wasn't found within 10 s after `events.send('crawler', crawlerEvent({ paused: true, vpn_down: 'missing', searchable: 7 }))` (line ~230). It passed on other heads.
- `StatusPill.svelte` renders the count only `{#if count}`. Find why a held crawler frame sometimes leaves the pill without a count: for example, the pill's source, the event ordering after `liveEvents`, or the pill not mounted at that width.

## The fix
- Fix the root cause in the test setup or in the component. Keep every assertion.
- Show it: run the test at least 50 times locally with `--repeat-each`, plus under CPU load, outside 06:00Z–15:00Z only.
- No fixed sleeps.

## Rules
- **Owns:** `web/e2e/insights.routes.test.ts` and, if the cause is in the component, `web/src/lib/shell/StatusPill.svelte` (with the runner's ruling at step 0). Plus `docs/decisions/*-X-flake-insights-vpn-pill.md`.
- **Step 0:** the root cause, then the runner's go.
