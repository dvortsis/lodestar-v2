# X-funnel-crash-reconcile-b decisions (PR pending)

When the coordinator crashes, or stops, after accepting a worker's result and before writing it, it has that key's lease back at its next start. The worker is done with the lease, but lists it on reconnecting: a list names results accepted in the last 180 s, so that a coordinator still writing them doesn't give their keys away. So the lease stayed with a worker that would never finish it until that worker's next session (`2026-12-22-M8-CHAOS-2.md`, and the same after a clean stop, M8-CHAOS-3).

- **A second list.** When a session's first list named finished leases, the worker sends one more list 180 s later (`FINISHED_GRACE`), without them. The coordinator gives their keys back for re-grant, as it does for any lease a list leaves out.
  - It leaves out only what was finished in the first list. A lease finished since is still named, so its result has its own 180 s.
  - A coordinator that didn't restart has normally written those results by then, or marked their leases as fetched, and a list never gives a marked one back. Only if the session drops before the mark arrives and the writer is also over 180 s behind is a key fetched twice.
  - It's sent once a session. One the coordinator refuses (too soon after another, or the worker is paused) is sent again at the next upkeep, a minute later. A coordinator too old for lists gets none, and a list too long to send isn't tried again.
- **What it costs:** such a key waits up to about three minutes after the reconnect, and is fetched again. Nothing is counted twice: the lease goes back without a loss, as after an expiry.
- **No protocol change** and no new file.
- **Not chosen:** the worker telling a restarted coordinator from one still running, which needs a protocol field; writing every accepted batch before a clean stop, which adds time to a stop and doesn't help a crash.
- **The chaos harness** (`crates/crawler-sim/tests/chaos/worker.rs`, a change the runner granted) sends the second list as the runtime does. After each expiry, the drain no longer reconnects the workers to free such leases: it asks for the second list, then allows no stranded lease at all.

## From #1755's review

- **A removed source's counts stay removed.** The pipeline holds counts for up to 5 s before it writes them. Those of a source purged meanwhile were written after the purge, for good. Now the store leaves out a purged source's counts in the transaction that would write them, and the purge's last step deletes what came in between its steps.
  - That covers its funnel and every counter kept by source. **Late results** are one of those, and a purge didn't delete them before: the source's own share of the funnel didn't add up afterwards. Now they go too, in the store, a snapshot and the purge's preview alike.
  - **Only while the source stays purged.** A lease a remote worker still holds isn't ended by a purge. If the source is switched on again before that lease ends, its end is counted with no find, as before this change; the same goes for counts that wait while it's switched on within the same few seconds.
  - The funnel's counts by event time and the counts by worker aren't deleted by source, so they stay, as before. A worker's own counts of keys rediscovered and dropped do carry the source's number.
  - A store or snapshot that an earlier build purged keeps its late results.
- **The end of a saved row names that row's source.** With a key found again by another source while the store couldn't be written, the end named the later source. If that one was purged before the next write, the store skipped the end, and the old row stayed and could end twice. The first end's source is kept now, in one flush and over lost ones.
  - **What's left:** a key's two ends told out of order, the first of them in a batch that's lost, and the later source purged before the next write. Then the old row stays, and one key ends twice.
- **After the queue's changes were dropped in a running server,** each save until the next start writes the whole queue from memory, with the changes since on top, instead of only naming holders. That's a whole table every 300 s, about 400 ms at 200,000 keys. A crash after such a save then costs what it cost before #1755, not every key since the last good save. The mark stays 0 until the next start, so that start still counts no row and logs the drop.

## Tests

- `leases_a_crash_left_with_a_worker_done_with_them_go_back`: every result accepted, the store kept from being written, then the crash. Every lease goes back on the same session and every key is stored.
- The session's: a second list gives the lease back, is sent again after a refusal, and then no more. The runtime's: what each list names, before and after the grace.
- The counts: a batch before, between and after a purge's steps, with a second source whose counts stay (`source_stop.rs`); a real pipeline whose source is purged between a find and its flush, then stopped and restarted (`funnel_crash.rs`); late results in the preview and in what the purge then deletes (`purge_records.rs`).
- The rows: an end told in either order and over a lost batch (`books.rs`); a save after a drop, with changes since the queue was taken (`queue_log.rs`).
