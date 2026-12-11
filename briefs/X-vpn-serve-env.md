# X-vpn-serve-env (builder brief, 2026-12-11)

**Slice:** X-vpn-serve-env, a new follow-up from #1407 (X-vpn-bind-worker). Core, Opus. A privacy control on config input: /security-review if it can run, else say so; the builder runs a fresh Opus review.
**Branch:** `slice/X-vpn-serve-env` from current `main`.
**PR title (exact):** `X-vpn-serve-env: serve refuses LODESTAR_DHT_INTERFACE and points at the crawl interface setting`
**Owns:** `crates/lodestar/src/config.rs` and its tests, `docs/decisions/2026-12-11-X-vpn-serve-env.md`, and this slice's own `runner/slices.yaml` entry plus its `placement` rule in `runner/dashboard.yaml` (steward §1 step 4; run `cd tools/status-connector && npm test`). Refine owns at step 0 if serve's env reading lives elsewhere; stop and ask beyond a small touch.

## Source
#1407 added `LODESTAR_DHT_INTERFACE` for `lodestar worker`. `serve` reads other `LODESTAR_DHT_*` variables but silently ignores this one, so someone who sets it on the main container believes the crawl is pinned when it isn't (fails open). Runner's call (the builder, acting runner, §2.26/§2.19): serve **refuses** to start when the variable is set (any value, including undecodable; a blank value too unless blank already means unset for every LODESTAR_ variable — match the worker's rule and say which), with a message that names the crawl interface setting in Settings → Network & VPN (X-vpn-bind's setting key) as the way to pin serve. Read docs/decisions for X-vpn-bind, X-vpn-bind-ui and X-vpn-bind-worker first.

## Do
1. The refusal on every serve start path (Linux service, Docker, Windows service/portable if they share config loading; check), before any socket opens. Exit code and log style consistent with other config refusals.
2. Tests that fail on main: set, blank, undecodable (unix bytes; Windows unpaired surrogate under cfg).
3. operations docs only if a config-variables list already lists LODESTAR_DHT_* (then add one line); else name D-vpn-guide as the follow-up.
4. No migration, no format change, no new unsafe.
