# X-vpn-node-id-reset (builder brief, 2026-12-12)

**Slice:** X-vpn-node-id-reset, follow-up from #1407 (docs/decisions/2026-12-11-X-vpn-bind-worker.md, "Saved BEP 42 node ids"). Core, Opus. Fresh Opus review.
**Branch:** `slice/X-vpn-node-id-reset` from current `main`.
**PR title (exact):** `X-vpn-node-id-reset: a crawl pinned to an interface doesn't reuse a node id saved without it`
**Owns:** the DHT node-id persistence code you find in step 0 (crates/dht or crates/lodestar, name the files in the PR), its tests, `docs/decisions/2026-12-12-X-vpn-node-id-reset.md`, and this slice's own `runner/slices.yaml` entry (kind core, model opus) and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
A BEP 42 node id saved by a run without a crawl interface was derived from the normal route's public address. When the user later pins the crawl to a VPN interface (serve's LODESTAR_DHT_INTERFACE / dht.interface, or the worker's), the saved id goes out through the VPN, a weak link from the VPN address back to the home address. Applies to serve and worker.

## Step 0 (answer in the decisions file before coding)
1. Where node ids are saved and loaded, for serve and for workers; what is saved with them (address, family, interface?).
2. What BEP 42 re-derivation already happens when the observed external address changes, and whether that alone already fixes it (if so: prove it with a test, document, and stop small).
3. The smallest safe rule. Default proposal: save the interface name (or "unpinned") with the id; on start, if the saved binding differs from the current one, throw the id away and derive a fresh one, logging a fixed line. Ids saved by older versions (no binding recorded) are treated as unpinned. Keep the on-disk change backward-readable; if the format is versioned, follow its rules (on-disk formats are core: no shortcuts).

## Do
1. The rule, with unit tests that fail on main: unpinned→pinned resets, pinned→same pin keeps, pin A→pin B resets, pinned→unpinned resets, old file without binding then pinned resets.
2. No change to how the interface guard works; no new unsafe; no new dependencies.
3. Before-pushing set with one cargo at a time. No CPU load tests or benchmarks between 06:00Z and 15:00Z.
