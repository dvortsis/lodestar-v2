# runner-records-r42 decisions

The runner's records from the slices that landed or reached step 0 between r41 and the 2026-12-05T12:03Z review. The calls below are the runner's under `docs/owner-decisions.md` §2.19 and §2.26 and are flagged to the owner (the dashboard's "Runner calls flagged to you (2026-12-05, records r42)" note). No owner decision or owner-set number changes.

## New slices

- **Three fix slices from M8-SEC-7's review (#1313) gate the 1.0 cut** and join G-v1-security's dependencies. The review found six important findings, S7-01 to S7-06, all held (`docs/security/v1/README.md` §5); their detail goes to each session by message.
  - **X-sec-S7-01-04** (integrations): S7-01 to S7-04. It runs one at a time with X-crfix-integrations, which shares its files.
  - **X-sec-S7-05** (companions and logs). It is also M8-SEC-6's surface.
  - **X-sec-S7-06** (logging), after X-logscrub-fix-5, which shares its files.
- **Two CI fixes from red runs on main.** X-flake-dht-restored-sample makes a DHT restart test wait for its samples to arrive instead of reading its sockets once. X-filter-budget-flood-commit wins back speed in the filter for one §20.8 case that measures 46 to 51 µs against its 50 µs budget; the budget and the gate don't change.
- **X-crfix-search-index is split in two at its step 0; both parts gate the 1.0 cut.** Part 1 keeps the id and fixes SEARCH-03, SEARCH-06 and SEARCH-07. Part 2, X-crfix-search-index-b, fixes SEARCH-04 and STORE-03 after it, with the same files. X-search-gate-followups now waits for both.

## Corrections

- **X-torrent-cache-reserve's files are in `sources-plugins`,** not the `lodestar` crate as r41 recorded: `crates/sources-plugins/src/torrent_cache.rs`, its tests, and its fuzz target if the signature changes.

## Candidates, not yet sliced

- **M8-SEC-7's polish findings, S7-07 to S7-12** (backlog, in `docs/security/v1/7-integrations-privacy.md` §4). For S7-07, the runner recommends a note on the user guide's security page now (`/metrics` is open on the LAN by design and shows which sources are on), and a setting that puts `/metrics` behind a login after 1.0. That is the owner's call; it is in the dashboard's "Also for you" note.
- **A remote replay that arrives while the writer is still ending its lease can be counted twice at intake.** X-flake-spool-replay fixes only the test's timing. Changing intake is a behaviour change in the pipeline, so it waits until the security slices that hold the pipeline's files are done.
- **A distinct "not enough disk" state for the search rebuild banner,** in the API and the web UI, from X-crfix-search-index's step 0.

## Process

- **A reviewer ran a test loop under CPU load during night-rule hours** (2026-12-05, about 06:25Z to 06:30Z), in its own cloud container while reviewing #1305. It touched none of the owner's machines. Reviewer prompts now state the night rule (§2.89).

## Flags for the owner (§2.19, §2.26)

- **A worker ends its session after three silent heartbeats** (X-crfix-cluster03, #1309): 15 s with the default 5 s heartbeat, matching the coordinator's own rule. Two timing details are left without a test, the runner's call: a test would need a fixed wait, which the standards forbid, or a test clock in production code.
- **A thin DHT table re-bootstraps per address family, with backoff** (X-crfix-dht, #1310): rounds come 30 s, 1, 2, 4 and 8 min apart, then every 15 min. Router names are looked up again on the same schedule.
- **The web UI** (X-crfix-web, #1312):
  - a rejected live-events stream retries after 30 to 60 s, doubling to a 10-minute cap, instead of stopping until a reload;
  - the live log handles each resync reason on its own, which reverses part of S-logs-1. A resync on the first frame after history is ignored, which extends S-logs-1's known gap;
  - eleven lazily loaded size limits rise by 86 to 135 B each; the app's first view (the Search route's initial JS) is unchanged.
- **X-sec-cr-windows (#1307) and X-sec-cr-sources-r3 (#1308):** the runner made calls within their held detail, flagged by id. The runner gives the owner the specifics directly.
