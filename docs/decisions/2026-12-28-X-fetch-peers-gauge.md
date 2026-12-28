# X-fetch-peers-gauge decisions

The runner asked for this by message (2026-12-28Z), before the 36-hour qualification run.

- **`fetch_pending_peers` says how many peer addresses the fetch pool's keys hold.** The queue is capped at 200,000 keys, but each key keeps up to 32 addresses, so a full queue can still grow in memory. Nothing showed that before: `fetch_pending` counts keys only.
- **It counts a key's whole list, tried addresses included,** since those take memory too. A peer waiting for a place at a busy address isn't in any key's list, so it isn't counted.
- **It's a running count, not a sum taken at each reading.** The pool adds to it where a key gains a peer (`add_peers`, `promote`), and takes from it where the policy drops peers and where a key leaves (`unvouch`). A sum would read 200,000 lists on the pool's own task each time. The count the pool already keeps doesn't fit: it counts keys at each address and network, for untried peers of public keys only.
- **It can't drift unseen in tests.** In builds with debug assertions the pool compares the count with the sum at every snapshot, and a property test runs random finds, answers, evictions, retries, withdrawals and policy changes against that.
- **What the pool does is unchanged.**
- **The soak collector keeps it** with the memory gauges, never as a required metric, so older versions can still be measured.
