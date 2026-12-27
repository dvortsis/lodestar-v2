# X-healthz-sources decisions

`/healthz` counts only what Lodestar itself needs (runner, 2026-12-27). Until now every source that was on at the start counted, so Docker marked the container unhealthy, and an update's check could go back a version, for a source turned off since or one with a wrong key.

- **Of the sources, only the crawler (the DHT) counts,** and only while it should run: on at the start, not turned off since, and not running. The line is still `stopped: dht`.
- **Every other source is an extra.** An indexer manager, the webhooks, the torrent cache or a later feed can stop on its own setup or remote error. Its row in **Settings → Sources** and Insights says so, as before.
- **A source turned off isn't counted, whichever it is.** The pipeline remembers that it stopped the source on purpose, also when it lost its key or was purged. One turned on again runs from the next start and doesn't count until then.
- **The store's writes count as before** (`2026-11-30-X-healthz-store-writes.md`), and an update's check still passes a store that can't write.
- **The update's check needs no rule of its own:** it asks `/healthz`. It also searches the index and looks at the DHT's port, as before.

## Tests
- `crates/pipeline/tests/stop_saves.rs`: `only_a_crawler_that_stopped_by_itself_is_down`, with an error, a panic, running, and turned off.
- `crates/lodestar/tests/consent_gate.rs`: `a_sources_trouble_leaves_the_health_check_green`, the real program and `lodestar healthcheck`: a wrong path, a changed address, a source turned off.
- `crates/lodestar/src/main.rs` already holds that an update's check refuses `stopped: dht`.
