# X-vpn-worker-flag (builder brief, 2026-12-11)

**Slice:** X-vpn-worker-flag, a new follow-up from #1407 (X-vpn-bind-worker). Core, Opus. Fresh Opus review.
**Branch:** `slice/X-vpn-worker-flag` from current `main`.
**PR title (exact):** `X-vpn-worker-flag: lodestar worker takes --interface for the crawl interface`
**Owns:** `crates/lodestar/src/cli/worker.rs`, `crates/lodestar/src/cli/mod.rs` (WorkerArgs and its test literals), `crates/lodestar/src/windows/service.rs` (WorkerArgs literals only), `docs/decisions/2026-12-11-X-vpn-worker-flag.md`, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Source
docs/decisions/2026-12-11-X-vpn-bind-worker.md (#1407) and 2026-12-11-X-vpn-serve-env.md (#1410). The worker pins its crawl through LODESTAR_DHT_INTERFACE or `dht.interface` in its config.toml. Add `--interface <name>` with the same validation and the same fail-closed rules. Precedence: flag > variable > config file (say so in --help and the decisions file). An undecodable or invalid value refuses the start; a blank flag value refuses (an explicit empty flag is a mistake). The Windows service's worker role: decide whether it can carry the flag (service args) or only the variable/config, and say which.

## Do
1. The flag, precedence, refusal, --help text; unit tests for precedence and refusals that fail on main.
2. No change to how the guard itself works; no migration; no new unsafe.
3. Before-pushing set with one cargo at a time.
