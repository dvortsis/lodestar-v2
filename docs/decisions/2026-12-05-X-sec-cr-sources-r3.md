# X-sec-cr-sources decisions (part 3)

SRC-07 (important, sources). The detail stays held under the security README's §5. The runner made these calls by message.

## Calls
- **A bounded unverified backlog.**
  - BitTorrent keys found with claims and no metadata yet are kept to 500,000 per source and 2,000,000 in all.
  - A write that adds items brings each adding source back to its cap, then the network back to the total cap, in the write's own transaction. Each drops the oldest first (lowest id: first found).
  - Each eviction drops up to 4,096 more than the write added, so a store over a cap comes back under it however fast a source adds.
  - An item is dropped 30 days after a source last reported it. The writer runs one bounded step (up to 4,096 items, least recently reported first) at each flush. A step with nothing due takes no write lock.
  - Every drop is journalled, so snapshots lose the key too, as they do for a hold.
  - Usenet items keep their own cap and aren't touched by these.
  - The numbers are the runner's calls (owner decisions §2.19, §2.26), flagged to the owner.
- **Counted by the item's source.**
  - The per-source cap and count use the source whose claims the item holds: the source that first found it or, once that source's claims were purged, the source whose claims took over. There's no separate first-finder record.
  - The DHT crawl stores no unverified items (its finds carry no claims), so the cap applies only to sources that report claims.
- **Schema V21, additive.**
  - Each source's count, per network, is kept in its own table by triggers in the transaction of every insert, delete and change of network or source. That includes the content-safety deletes, a purge's reassignment and a source's claims taking an item over. It is backfilled at the migration.
  - Two new indexes serve a source's oldest items and the least recently reported.
- **Seen in health and metrics.**
  - Each source's health shows the BitTorrent unverified items it holds.
  - `unverified_evicted_total{reason}` counts drops by `cap_source`, `cap_total` and `aged`, with no source label.
- **Memory and disk.**
  - The counts table holds one row per network and source, at most 64 sources.
  - An eviction or age-out step holds at most about 4,096 ids beyond what its write added (about 32 KiB).
  - At the total cap the two new indexes take about 30–40 MB on disk.
  - The caps bound rows, not bytes: each item's claims stay bounded on their own.
