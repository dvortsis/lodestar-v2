# X-sampler-table-compact decisions

The DHT's sampler remembers up to 200,000 nodes it asked, so it doesn't ask one again too soon. The runner approved the slice and its rules by message (2026-12-25Z): the same places, the same rules, the same order and the same politeness limits, in less memory that is taken once.

- **What a node may be asked, and when, is unchanged.** The table's bound, the shares per IP and per block, the order in which cooldowns end and the frontier's order are the ones before.
- **One packed table instead of a hash map and three ordered sets** (`crates/dht/src/node/sampler/table.rs`). A record is 48 bytes: the address, when it ends (to the nanosecond, as before), its token, its kind and reason, and its places in the orders. An index of slot numbers finds it, and heaps of slot numbers keep the orders.
- **The counts per IP, per block and per IPv6 /48 are packed tables too,** and so is the set of queued addresses.
- **Taken once, never doubled.** Each table is made at its full size with its first entry. An entry that leaves closes its gap at once, so a table that is always full collects no markers and is never rebuilt. The bound is a constant, `BYTES`: 29,040,176 bytes with the split and escalation off, on IPv6. IPv4 never makes the /48 table, 4.7 MB of it. `a_full_sampler_takes_its_bound_and_no_more` holds it to the byte while a full table is replaced several times.
  - The spill filter of `dht.sampler_cooldown_split` (off by default) is apart, as before.
  - `dht.sample_backoff_escalate` (off by default) adds its own two orders and a second queue.
- **Strangers choose the addresses, not where they land.** Each table hashes with a random key of its own (SipHash), as the maps before did. At most half the index and three quarters of a count table are taken. In full tables the longest search looked at under 50 buckets of the index and about 230 of a count table, which lie next to each other. The test bounds them.
- **An IPv6 flow label isn't kept.** It isn't part of who a node is, and no address the DHT learns carries one. A scope is kept, as private test networks use it.
- **Compared with the table before,** which stays in the tests only (`sampler/reference.rs`): `packed_and_plain_agree` gives both the same random operations and compares every answer and every count after each, with both switches on and off. 512 sequences in CI; 150,000 passed on 2026-12-25Z. The simulator's goldens are unchanged.
  - The one thing it doesn't compare is the order among samples still in flight when a clean stop seals them. The map before had none.
- **A clean stop copies the table once,** into the restart snapshot, not twice.
- **What a DHT node adds to the process,** measured as in `2026-12-25-X-worker-memory-return.md` (`crates/dht/tests/memory.rs`, 2026-12-25Z):

| | Before | After |
|---|---:|---:|
| Worker, IPv4: at most while running | 120 MB | 42 MB |
| Worker, IPv6: at most while running | 133 MB | 49 MB |
| Main process, IPv4: at most while running | 125 MB | 43 MB |
| Worker, IPv4: a clean stop included | 134 MB | 68 MB |
| Worker, IPv6: a clean stop included | 151 MB | 81 MB |
| Main process, IPv4: a clean stop included | 143 MB | 72 MB |

- **The tests' bound for a node is now 55 MB,** in place of 135, and `worker_rss` adds as much for the DHT. This replaces that figure in `2026-12-25-X-worker-memory-return.md`.

## A whole worker at its peak (X-worker-peak-room)

Measured with this slice and X-worker-memory-return in, 2026-12-25Z. The runner closes X-worker-peak-room on these figures.

| Whole process, `VmRSS` | |
|---|---:|
| Ordinary, everything full | 139 to 145 MB |
| Peak, the highest of any run | 230 MB |
| Distance to the 256 MB line | 26 MB |

- **What ran:** the release `lodestar worker`, joined as usual, with its have-filter, about 50,000 keys and the sampler's table of 200,000 nodes full. Then it fetched and judged torrents while its DHT went on finding and claiming new ones, with IPv4, IPv6 and both.
- **The network was scripted,** on one machine that has no IPv6, so IPv6 packets were carried over IPv4 below the worker. Each case ran once or twice, for 90 seconds at the peak.
- **Not covered:** slow growth over days, which the 24-hour qualification run watches.
