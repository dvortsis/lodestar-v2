# X-vpn-worker-status (builder brief, 2026-12-12)

**Slice:** X-vpn-worker-status, follow-up from #1407 (docs/decisions/2026-12-11-X-vpn-bind-worker.md, "Telling the coordinator: an accepted gap for now"). Core, Opus (cluster protocol is untrusted network input). Fresh Opus review.
**Branch:** `slice/X-vpn-worker-status` from current `main`.
**PR title (exact):** `X-vpn-worker-status: a worker tells the coordinator its VPN is down, and Settings Workers shows it`
**Owns:** the cluster protocol message types and their encode/decode (find them in step 0, likely crates/cluster or crates/lodestar/src/worker + server cluster code), worker/runtime.rs's status send only, the coordinator's worker registry field, the workers API DTO and handler, `web/src/lib/api/openapi.json`, `web/src/lib/api/schema.d.ts`, the Settings → Workers screen files and its en/zh messages, tests, `docs/decisions/2026-12-12-X-vpn-worker-status.md`, and this slice's own `runner/slices.yaml` entry (kind core, model opus) and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`). If step 0 shows this is over ~1,500 changed lines, stop after step 0 and report a split instead of coding.

## Problem
A worker whose crawl interface is down pauses (pool, claims, DHT) but stays connected, so the coordinator and the user see a connected worker that finds nothing, with no reason shown.

## Step 0 (in the decisions file)
1. Where the pause state lives in the worker and the cheapest message to carry it (a Heartbeat field is the default proposal). Protocol compatibility: an older worker that doesn't send it, and an older coordinator receiving it, must both keep working (check how the protocol versions or tolerates unknown fields; do not loosen its bounds).
2. What the workers API returns now and where "VPN down" belongs on the Workers screen (a status word with its icon, not colour alone; §10 and docs/ui-glossary.md wording).

## Do
1. Worker sends interface-down/up; coordinator stores it per worker, clears it on disconnect; API exposes it; Workers screen shows "VPN down" (en and zh) for such a worker. Tests on each layer that fail on main; a decode test for the new field with hostile input.
2. No change to the pause itself or the guard; no new unsafe; no new dependencies; size-limit for the Workers chunk stays within budget (report the delta).
3. Before-pushing set with one cargo at a time, plus the web set (`npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci`, Playwright for any touched e2e). No CPU load tests 06:00Z–15:00Z.
