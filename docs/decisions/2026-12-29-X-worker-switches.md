# X-worker-switches decisions

**A remote worker's crawler switches have defaults of their own: all twelve off, and safe restart on, as today.** The runner's ruling (2026-12-29Z). It lands before CR-COMB, which turns eleven of the switches on for the main process.

## Why

- **The 36-hour run qualifies the main process, not a worker.** A worker built its DHT node from the same `[dht]` defaults, so CR-COMB would have changed workers too.
- **It wouldn't fit.** With the eight switches that act in the node on, a worker's DHT node takes 95 to 110 MB at its peak instead of 42 to 47. A whole worker's highest peak was 231 MB with them off (`2026-12-25-X-sampler-table-compact.md`), against the 256 MB of architecture §3 and §19.8.

## What a worker takes, and from where

| Setting | From |
|---|---|
| Eight switches that act in the DHT node: `responder_hints`, `hint_first`, `lookup_end`, `soft_timeout`, `preset_slots`, `target_prefixes`, `sampler_cooldown_split`, `sample_backoff_escalate` | The worker's own `config.toml` or `LODESTAR_DHT_*` variable; otherwise a worker's default, off |
| `safe_restart` | The same; otherwise on |
| `coordinated_admission`, `streaming_peers`, `utp`, `route_backoff`, and the fetch pool's half of `hint_first` | Nowhere: a worker's pool and fetches don't read them. They get the same rule, so that wiring one up later can't bring the main process's default with it |
| The other `[dht]` keys (addresses, ids, start nodes, sampling, listening, read-only, the restart record's folder, the VPN interface) | The worker's own file or environment, otherwise the shared default |
| Shard, intensity, the share of the sampling interval | The main Lodestar, in `Assign` |

- **The main Lodestar never sends a switch.** `Assign` has none, and this change doesn't touch the protocol. So an older worker beside a newer main process, or the reverse, works as before. An older worker keeps its own version's defaults, all off.

## What changes

- **One place:** `Config::worker_dht` in `crates/lodestar/src/config.rs`. `lodestar worker` builds its node from `Config::worker_dht_config`, never from the main process's `dht_config`.
- **The defaults are `lodestar_dht::node::Config::worker`,** each switch named there. The memory test needs them, and it can't link the app.
- **Nothing changes on `main` today:** both sets of defaults are the same until CR-COMB.
- **The twelve switches' variables are now in `config::ENV_VARS`,** which says what was set. A worker needs to know that, not only the value: once the main default is on, a worker's own `true` looks the same as no setting.
- **The tests:**
  - `the_main_defaults_never_reach_a_worker` gives the main process the opposite of every default, by name, and checks that a worker still gets its own. A new switch is covered as soon as it's in `Dht::switches`.
  - `a_worker_keeps_the_switches_set_for_it` sets each switch both ways, by file and by variable.
  - `a_workers_node_is_pinned` pins the shared defaults that aren't switches (ids, sampling, listening), so a change of one stops there and is decided for workers too.
  - `the_node_has_a_workers_switches` checks the node that the command starts.

**With CR-COMB's commits on top,** in a local branch that wasn't pushed: they apply without a conflict, and these four tests and all of `config`'s and `metrics`' pass.

## The memory measurement

`crates/dht/tests/dht_memory.rs`, which the weekly run uses, now measures a worker's node with `Config::worker` instead of the library's defaults. The memory limit is checked first, so a miss says so. The limit stays 55 MB, and `worker_rss.rs` still adds 55 MB for the DHT.

Seven simulated hours with the table full, 2026-12-29Z. One run each, and two with the switches on:

| A worker's DHT node, at most while running | IPv4 | IPv6 |
|---|---:|---:|
| `main` before this change | 42.0 MB | 46.5 MB |
| With this change | 42.0 MB | 46.5 MB |
| The eight switches on, as CR-COMB alone would give a worker | 95.3 and 98.0 MB | 104.4 and 109.1 MB |
| The same, a clean stop included | 128.6 and 132.1 MB | 136.1 and 143.3 MB |

- **With the eight switches on, the test fails on its memory limit** on both families. CR-COMB's own run gave 107.7 and 109.5 MB.
- **The weekly run measures the defaults for workers, not the app's use of them:** a change in `config.rs` that let the main process's defaults through would pass it. The tests above catch that, on every pull request.
- **`main_node` still measures the library's defaults,** which is not what the main process runs after CR-COMB. That process has its own limit, and the 36-hour run measures it.
