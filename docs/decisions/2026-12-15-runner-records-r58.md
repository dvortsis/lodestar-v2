# Runner records r58 (2026-12-15)

Covers #1493, #1494 and #1495, the latency screens, and the owner's answer on item 52.

## Owner decisions recorded
- **§2.114, item 52:** the benchmark runner goes on a dedicated testing machine the owner sets up, running `docs/operations/bench-runner.md` steps 1 to 4. §2.113's Root/Unraid-VM part is withdrawn, and so is r57's §2.19 flag for a VM on the Unraid box. Queue item 52 is rewritten to the owner's steps on that machine.

## Owner question opened
- **Item 72, the 1.0 latency target under sustained overload.** The X-latency-searchable screens on the crawler simulator used its new steady-overload scenario, where discovery outruns fetching as it did in round 1. No setting met "p95 discovery to searchable ≤ 600 s" (CR-SPEC-R1 rule 4.3) without paying for it in one of three ways:
  - **Less sampling:** more lookup slots at today's query rate passed (p95 60 s), but samples fell 43 % and stored torrents 14 %.
  - **More load on remote nodes:** doubling Balanced's query rate with more slots stored 47–59 % more. But the busiest node's peak rose from 30 to as much as 88 queries a second, and the p95 stayed at 3600–7200 s.
  - **Dropping keys that missed their turn:** the runner ruled this out, because it improves the measure without improving the crawler.
  - Serving the newest finds first, at today's capacity, put about 60 % of stored torrents within 120 s (against 9 %) and cost nothing in the controls, but its p95 stayed over target.
  - The target is the owner's, so the choice is too: queue item 72, with the runner's recommendation (B). X-latency-searchable stays open, and nothing from the screens lands until the answer.
- **Withdrawn runner call:** raising Balanced's DHT peer slots from 80 to 240. It passed the finite-catalogue screen. But it broke CR-1c's invariant (2 · slots · α ≤ ¾ · `max_outstanding`), and under a backlog it cut sampling by about a quarter.
- **X-latency-searchable's owns are narrowed at step 0** to `crates/sources/src/pool/**` and `pool.rs`, `crates/crawler-sim/**` and `crates/lodestar/src/metrics.rs`. Pipeline and the rest of `crates/lodestar/src` are dropped.

## Slices
- **X-admission-wait-gauge (#1494, new, placed by its own PR):** exports the age of the oldest waiter in the fetch pool's admission queues. A requeue at the front is stamped no later than the head it goes before, so a pause doesn't hide the backlog's age. It changes no grant order. Round 1's collector already scrapes the other admission and loss metrics. Adding this gauge to the collector is left for the next soak-tooling slice.
- **X-torznab-key-view (new):** Torznab's view of an API key matches the Search API key view set by #1495. The runner gives the session the rest by message.
- **X-search-key-cursor:** launched; it adds its own entry.

## §2.19 flags (refinements of owner decisions; the runner flags them to the owner)
- **X-nightly-off-v1 (#1493, §2.113 item 3),** from its decisions file:
  - a `nightly` in `config.toml` or the environment reads as Beta with a warn line and never fails start;
  - a value saved in the app is rewritten to Beta once at start;
  - **§2.26:** the "Settings logging event names, system (on demand)" size limit is raised from 7.11 kB to 7.15 kB.
- **X-search-key-view (#1495, APISEC-01's follow-up),** from its decisions file:
  - a key's view includes imports again, which lifts #1485's flag (e);
  - a key can search `sig:` by info hash within its view, which lifts (d);
  - a key's hits and detail omit `id` and `score`, and `explain` is refused for a key;
  - a key's source facet counts public sources only;
  - a session's own top-level `private:no` and `private_source:no` also bound its `sig:` reference;
  - on an upgraded install, a key's counts are exact once the index walk completes. Served rows are always checked against the stored row.

## Grants recorded
- **#1493:**
  - `crates/lodestar/src/config.rs`, `cli/rollback.rs`, `update/{engine.rs,mod.rs,windows/check.rs}`;
  - `crates/api/src/dto/updates.rs`, `crates/lodestar/src/logging/events.rs`;
  - the web logging event names and messages, `web/.size-limit.mjs`, `web/e2e/settings-updates.keyboard.test.ts`;
  - `crates/update/**`, `crates/lodestar/src/settings/**` and the Updates screen were already in its owns.
- **#1495:**
  - `crates/api/src/{facets.rs,torrents.rs,dto/search.rs,dto/torrents.rs}`;
  - `crates/api/tests/{search_keys.rs,openapi.rs,provenance.rs}`;
  - the regenerated `openapi.json` and `schema.d.ts`.

## Notes
- **#1493's review polish goes to the next slice that touches the updater:**
  - make `check_any` test-only, in the same pattern as `overlay_in`;
  - add a Windows helper test for a request naming `nightly`;
  - add a version note on Appendix B's values.
- **A flake sighting** in `web/e2e/settings-sources.keyboard.test.ts`, on #1493, in code that PR doesn't touch. It passed on the re-run. A second sighting gets a fix slice.
- **Still open for the next plan record:** CR-COMB's path after round 1, meaning which defaults the release candidate is measured with. It now also depends on item 72.
