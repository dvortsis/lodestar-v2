# X-funnel-crash-reconcile decisions (#1755)

§19.8 asks that the funnel adds up after coordinator restarts: harvested = stored + lost − late + in flight. After a crash it didn't (`2026-12-22-M8-CHAOS-2.md`): the counts on disk were a few seconds old, the saved queue up to 300 s. Now both are always of one moment.

- **A key's saved row comes and goes with its counts** (`crates/pipeline/src/books.rs`). Whatever counts a find, an end or a late result's correction also notes the row it adds or ends, under one lock. The writer takes both together and writes them in one transaction. A find and its end between two flushes write no row.
- **The counts and rows wait for the flush tick** (every 5 s) instead of going with every batch (runner). Torrents are written at once, as before. So a crash loses up to 5 s of counts, or up to 10 s if the tick is late, but always both sides of them.
- **At the start, a saved key that's stored is counted as stored, and its row removed.** Its lease ended uncounted: a crash came between the commit and the flush after it, or something else stored the key meanwhile, which the running pipeline counts as stored too. It's counted under the torrent's own hour and source.
- **The recount after a crash** (`repair_rollups`, which the server runs before the pipeline starts) does that first, so the two never count a torrent twice. What it then finds uncounted was found and stored within the lost seconds, so it adds the find as well as the end.
- **The mark.** Both do that only in a queue this code has kept since the last start: `fetch_queue_counted` must equal `lease_epoch_floor`, which every build takes anew at its start, before it counts anything. An older build that ran in between leaves them different, whether it crashed or stopped. Then no row is counted, as before. The new epoch, the mark and the other rows left out go in one durable transaction.
- **Rows go to a log first** (`crates/store/src/queue_log.rs`). Keys are random, so rows written to `fetch_queue` with every batch would change a disk page each: 8.7 GB an hour in the largest case below. Each flush appends one entry to `settings` instead, and the 300 s save folds the entries into the table. The start, a clean stop and a purge fold them too.
  - **An earlier build** opens the store as before (no migration) and doesn't read the entries. So it starts with the queue as the last save left it, up to 300 s old: keys found since are forgotten though their find is counted, and keys that ended since come back and end twice. That's what a crash cost before this change. After a clean stop there are no entries, so nothing is lost.
  - **Back on this build:** the entries name the write of the queue they follow (`fetch_queue_writes`, which every build counts). The earlier build's next save moved it on, so the entries are dropped. If it never saved, the table is still the one they follow, and they're applied. Either way the mark no longer matches, so the first start counts no row.
  - **Bound:** past 4 MiB they're folded right after a batch, in a transaction of their own. Where the table can't be written, they're dropped at 16 MiB with the mark, and the next start counts no row. Torrents are stored meanwhile.
  - **An entry that can't be read** (disk damage, or a later build's format after a rollback) drops them all, with the mark: they build on each other. The queue goes on from its last save (while the server runs, the next save writes it whole again: X-funnel-crash-reconcile-b), no start or purge fails on it, and the purged source's hashes go with the entries. The next start logs `pipeline.queue_changes_dropped`, as it does after a drop at 16 MiB.
  - **Nothing shows them.** Settings are read by key or by prefix everywhere, and no prefix in use covers them. They hold info hashes, a source's number and a time, as `fetch_queue` does.
  - **A purge leaves no hash of its source behind,** in the table or an entry: it folds and deletes in one step, its end does so again for keys that came while it ran, and a purged source's keys are never appended. An interrupted purge goes on from where it stood, as before.
    - **An earlier build that purges a source** doesn't know the entries, so its hashes stay in them until this build runs again. In a snapshot that build purged they stay for good. This build never fetches those keys.
  - **A backup or restore point** is a copy of one moment, entries included. A restore changes none of the three.
- **The 300 s save** says who holds each row. It writes few changes row by row, and many with the whole table in key order, which takes the fewest pages.
- **A row newer than the last 300 s save names no holder** (runner). After a crash the built-in worker gets such a key, even if a remote worker still holds it: at most those keys are fetched twice. Before, they were lost.
- **A batch that's lost for good leaves its counts to the next flush,** with their rows. Without them, a later end would count a find that never was. Its other rollups are lost, as before.
- **A source switched off before the start:** its keys end there as evicted, which is how the writer ends what's fetched for it. They used to drop out of the queue uncounted. A purged source's go without a count, since its counts are gone.
- **Refetches** are never counted, saved or restored.
- **Power loss:** ordinary commits aren't synced one by one, so the last ones can be lost, in reverse order. The store is then at an earlier commit, where counts, rows and torrents still agree. That's older than after a killed process by whatever SQLite hadn't synced. The start's transaction, the 300 s save and the clearing of holders are synced, and each syncs the commits before it.
- **The bound on notes:** one per lease open now, and one per saved row whose lease has ended since the last flush, however long the store can't be written.

## Measured

Bytes written per hour, counts and queue only (a simulated hour: a batch a second, a save every 300 s, a fifth of the rows changing between saves):

| Keys queued | Finds/s | Before | Now |
|---|---|---|---|
| 200,000 (the pool's limit) | 55 | 324 MB | 398 MB |
| 200,000 | 5 | 328 MB | 308 MB |
| 20,000 | 55 | 72 MB | 127 MB |
| 2,000 | 5 | 61 MB | 52 MB |

- **The 300 s save** at 200,000 keys takes about 400 ms, 290 before, in the same runs. The writer waits for it, as before; grants don't:
  - **64 claims with their store check while saves run back to back,** 200,000 leases held: p95 205–234 µs, 235–253 before.
- **The fold at 4 MiB,** which the writer waits for: 0.45 s for 122,000 new keys on 200,000 rows, 0.79 s before the keys were sorted.
- **The queue's part of a start** at 200,000 keys (store calls only): 0.19 s with no entries (the counting of stored keys alone; 0.27 s with the queue's load), 0.32 s with 300 s of them at 55 finds/s, 0.66 s with 4 MiB. Before: 0.28 s with no entries. A counted queue's keys are no longer looked up twice.
- **The longest hold of the shared lock:** 33 µs with 200,000 notes.
- **Ingest** (`ingest-bench`, medians of 20 alternating pairs): at full speed 2,196 torrents/s before and 2,214 now (+0.8%), no difference that 20 pairs can show: runs of one version range from about 1,950 to 2,650. The grant's p95 is 15.5 and 16.5 ms there, 4.8 and 4.8 ms at the paced 1,000/s, both within the spread of equal runs.
- **Bytes the coordinator wrote in the same runs:** 1,195 MB before, 1,186 MB now.

## Tests

- `crates/pipeline/tests/funnel_crash.rs`: a real pipeline whose runtime is dropped after a find, a loss, a commit, a late result, a promotion, a failed batch and the 300 s save, and between a torrent and its counts; an older build in between; starts that end early; restored copies; entries that can't be read; a private find, which stays private.
- The chaos check allows no gap any more: at every crash, the counts on disk must add up on their own, and the recount must then count every torrent there. Outside a crash, the saved queue must hold exactly the keys in flight.
- **After 1.0, the chaos harness gets a flush setting,** so that some seeds hold counts for 5 s (runner). It flushes every 50 ms now. In the review's run, 51 of 263 long seeds crashed between a torrent and its counts, and all passed. The smoke seeds hit it only by timing, so their test doesn't require it: `funnel_crash.rs` forces that case.
- The log against a plain map, over random batches, saves, starts and cleared holders; its bound; entries that can't be read, at every write of the queue; a purge, also one killed part-way and resumed, and in a snapshot.
