# X-sec-cr-dht decisions (#1278)

Fixes for DHT-05, DHT-09, DHT-10 and S4-09 (important, network). Each finding's detail is held until a release carries the fix (`docs/security/v1/README.md` §5). This file says only what the DHT node does now. Architecture §5 (DHT) and §3 (budgets) are affected. Crawl-rate measurements are below.

## Routing table and lookups

- **One entry per network prefix.** The routing table holds at most one node per public IPv4 address or IPv6 /64, across its buckets and replacement caches (`routing::prefix_key`). A v4-mapped IPv6 address counts as its IPv4 address. BEP 42's exempt addresses (private, loopback, link-local) stay unlimited, as before. Why /64: it's one subscriber's usual IPv6 allocation, the same cut the node's other IPv6 limits use.
- **One live candidate per network prefix per lookup.** A lookup keeps the first candidate it hears of for each prefix (`Lookup::add`), with the same key and exemptions. A candidate that fails gives its prefix up, so another node there can still be asked.
- **A query budget per lookup.** Every lookup sends at most `MAX_LOOKUP_QUERIES` = 64 queries, to candidates and outside the list (routers, hints) together, then ends once its queries are answered or time out. An owned request's legs still share its own `MAX_PEER_QUERIES`. 64 is the existing per-request cap, and about twice the most any lookup sends in crawler-sim (35; histogram in the PR).

## BEP 42 for other nodes' ids (soft)

- **The node prefers BEP 42-valid ids and never refuses an invalid one** (`secure_id::prefers`; the module doc now says so). A full bucket asks to ping its invalid-id entries first. A full replacement cache evicts its oldest invalid id before any valid one. A bad entry's slot goes to the newest verified valid replacement first. A lookup asks valid ids first among its K closest live candidates, closest first within each kind, and trims invalid ids first when it holds too many. Why soft: much of the network still runs ids that aren't BEP 42-valid, and refusing them would shrink the tables and slow lookups.

## The external-address vote

- **A run's first majority is adopted at once; a later change waits.** The first majority after a start is taken at once, whatever address was saved before (an address that changed while the node was stopped, or a host now reached over IPv6 only, is picked up as soon as 5 reporters agree). After that, a new majority must lead for `ExternalIp::HOLD` (5 minutes) and win 5 more reports meanwhile before the node takes BEP 42 ids for it and rebuilds its tables. A genuine address change is adopted within a few minutes of the hold (test `a_new_address_is_adopted_once_the_hold_has_passed`).
- **Within a run, only the same family, or IPv4, replaces the address in use.** An IPv4 address is replaced only by an IPv4 majority; an IPv6 one by either family's, IPv4 preferred, as the tally already preferred it. So an IPv6 address can give way to IPv4 at most once in a run, after which the address stays IPv4 for the rest of the run (accepted by the runner, 2026-12-04Z). A node's sockets don't change family while it runs. Reports still count only from the family they report (unchanged).

## Held hashes

- **The node doesn't serve hashes the content filter holds** (§20.3). `dht::Config::held` takes a `HeldFilter`, a check the binary supplies; `None` holds nothing. With one, held hashes are left out of `sample_infohashes` answers (`num` counts what is served) and never enter the sample window. `get_peers` for a held hash gets nodes and a token but no peers or BEP 33 filters, as from a node that stores nothing for it. An announce for one gets the usual reply and isn't stored. The check runs per query, so a hash held later is covered at once. Harvesting is unchanged: intake already refuses held hashes.
- **Wiring outside `crates/dht`** (approved by the runner, 2026-12-04Z): `crates/lodestar/src/services.rs` gives the node a filter over the pipeline's `HeldSet` (`contains`, which also covers hashes a batch is about to hold).

## Crawl rate

- **The baselines don't exercise the new limits.** crawler-sim's baselines (`healthy`, `high-latency`, `admission-pressure`, `live-lookup`, and the 60-minute `admission_pressure_hour`) give random, BEP 42-invalid ids to nodes on distinct IPv4 addresses. So the per-prefix limits and the BEP 42 preference never act there, and their byte-identical reports before and after show only that the query budget is never reached. The per-lookup query counts are in the PR description.
- **A new scenario, `shared-prefix`, does.** It is `healthy` with one node in three on the previous node's IP (another port) and half the ids BEP 42-valid (`NetConfig::shared_ip_permille`, `bep42_permille`; `secure_id::with_filler` makes the ids without a random source). Steady state per minute, before and after: admitted 254.6 and 245.4, completed 251.0 and 241.0, fetched and stored 78.9 and 80.0. That is one seed; across seeds 1–8, `healthy`'s steady stored rate spreads 8.6% (`noise_floor`), so differences of a few percent are within the noise. The live rate is watched in round 1.
