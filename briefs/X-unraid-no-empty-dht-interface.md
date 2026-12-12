# X-unraid-no-empty-dht-interface (builder brief, 2026-12-12)

**Slice:** X-unraid-no-empty-dht-interface, follow-up from #1410 review (docs/decisions/2026-12-11-X-vpn-serve-env.md: serve refuses LODESTAR_DHT_INTERFACE when it is set but blank). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-unraid-no-empty-dht-interface` from current `main`.
**PR title (exact):** `X-unraid-no-empty-dht-interface: Unraid templates never ship an empty crawl-interface variable`
**Owns:** `packaging/unraid/validate.py`, its tests, the Unraid templates under `packaging/unraid/` only if one already ships the variable blank, `docs/decisions/2026-12-12-X-unraid-no-empty-dht-interface.md` (only if a decision is made), and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
An Unraid template that declares LODESTAR_DHT_INTERFACE with an empty Default/value would pass a blank variable to the container, and serve now refuses to start. Unraid passes every declared Config variable even when blank.

## Do
1. Step 0: check every template under packaging/unraid/ for the variable today; say what you found in the PR body.
2. validate.py refuses a main template that declares LODESTAR_DHT_INTERFACE (Type="Variable") with an empty default, with a clear message naming the template; if a template wants the option, it must not be declared at all (document how a user adds it, in the validator's message only). Tests that fail on main (a fixture template with the blank variable).
3. Run the validator's own test command and whatever CI runs for packaging/unraid. No user-guide edits in this slice.
