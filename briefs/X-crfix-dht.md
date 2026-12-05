# X-crfix-dht: DHT-06, DHT-07 and DHT-08 fixes (important, DHT)

Runner brief, 2026-12-05. Opus, core work: the DHT node's bootstrap and routing-table maintenance. From the 2026-11-13 full code review, re-checked against main (all three still present; line numbers below are the review's and have moved). These findings are not held; the text below is the review's own.

- **Branch:** `slice/X-crfix-dht` from current main. **PR title:** `X-crfix-dht: Code review: DHT-06, DHT-07 and DHT-08 fixes (important, DHT)`.
- **Owns:** `crates/dht/**`, `docs/decisions/*-X-crfix-dht.md`. A metric or event name outside the crate (`docs/metrics.md`, the event-names list) needs the runner's grant at step 0.
- **Spec:** `docs/architecture.md` §5 (the crawler, bootstrap, politeness), `docs/owner-decisions.md` §2.33 (politeness) and anything on the DHT, `runner/standards.md`, `docs/metrics.md`.
- **Communication:** message the runner (`send_message`) for step 0 and `ready <PR> <full sha>`.

## Step 0
Send the runner:
- the design for each finding: when a bootstrap round re-resolves router names (and its backoff), which family re-bootstraps and its backoff schedule, and how a bucket records its last refresh (plus whether a bad entry is replaced before a split);
- the tests: each must fail without its change; drive time with the crate's test clock, no fixed sleeps, condition waits with deadlines of at least 10 s;
- the size (expect well under 1,500 lines).
Wait for the runner's go.

## Rules
- Politeness first: no change may raise the steady-state query rate to routers or neighbours. Say how many queries a minute a healthy node and a thin-IPv6 node send to routers before and after.
- No CPU load tests 06:00Z–15:00Z.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.

## Findings (from the review)

#### DHT-06 Bootstrap router names are resolved once; a start without DNS never joins
- Severity: important
- Kind: correctness
- Confidence: confirmed
- Where: `crates/dht/src/node/actor.rs:510` and `:656-668` (`resolve`, once, 5 s per name), `:2300-2341` (`start_bootstrap` uses `self.bootstrap`), `:2476-2483` (re-bootstrap passes no saved nodes), `:2344-2360` (one warning)
- What: `run` resolves the router names before the event loop and never again. The re-bootstrap every 30 ticks reuses the resolved list and `Vec::new()` for saved nodes (those are used only by the first bootstrap).
- Failure scenario: the process starts before DNS works (a VPN sidecar such as gluetun still connecting, which architecture §5 names as a common Unraid setup; or a boot race). `self.bootstrap` is empty; saved nodes time out during the first lookup. Every later re-bootstrap has no router and no node to ask, so the table stays empty until the process is restarted. `dht.bootstrap_unreachable` is logged once (`resolved=0`) and never again.
- Suggested fix: re-resolve when a bootstrap round starts with an empty (or wholly unanswered) router list, with backoff; keep the saved nodes for re-bootstraps while the table is empty.
- Tracked?: not found.

#### DHT-07 A thin table in one family re-queries every family's bootstrap routers every 30 s, with no backoff
- Severity: important
- Kind: correctness
- Confidence: confirmed
- Where: `crates/dht/src/node/actor.rs:2476-2483` (`thin` is `any` family below 32 nodes), `:2315-2332` (`start_bootstrap` loops over all families and their routers)
- What: when any family's table has fewer than `HEALTHY_NODES`, `start_bootstrap` runs for all families, each asking all of its routers. There is no backoff and no per-family condition.
- Failure scenario: `bind` lists an IPv6 address on a host whose IPv6 doesn't reach the DHT (Docker's default bridge, a VPN without IPv6). The IPv6 table never reaches 32 nodes, so the healthy IPv4 family sends `find_node` to every resolved public router every 30 s for the life of the process, plus a redundant self-lookup. That is the load on shared routers that §2.33 politeness is meant to avoid.
- Suggested fix: re-bootstrap only the thin family, and back off (30 s, 1 min, … capped) while it stays thin.
- Tracked?: not found. §16 records "thin tables keep bootstrapping" for a single table only.

#### DHT-08 A stale bucket that cannot change is refreshed again on every tick
- Severity: important
- Kind: resource
- Confidence: likely
- Where: `crates/dht/src/routing.rs:395-402` (`refresh_targets` reads `last_changed`, which only a contact from a node in that bucket updates), `:268-281` (a full last bucket splits before its bad entries are replaced); `crates/dht/src/node/actor.rs:2416-2424`
- What: starting a refresh lookup doesn't stamp the bucket. A bucket with no live node, in a keyspace region that has none, stays stale for good, and `maintain` starts lookups for the first two stale buckets every tick. Such buckets appear over time: the last bucket keeps dead entries (they are only swapped when a verified replacement exists) and splits on the next arrival rather than replacing them, so churn deepens the table into prefix lengths where the DHT has under one node per bucket.
- Failure scenario: after days of uptime the table has a few deep, dead buckets. Every second two `find_node` lookups for targets beside our own id query the same 8-16 nearest neighbours: roughly 16+ queries a second forever (about a third of the Low budget), all aimed at the same few nodes.
- Suggested fix: record when a bucket was last refreshed and refresh it at most once per `REFRESH_AFTER_SECS`; replace a bad entry before splitting. Add a test that a refreshed bucket isn't refreshed again on the next tick.
- Tracked?: not found.
