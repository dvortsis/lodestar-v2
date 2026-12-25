# X-funnel-crash-reconcile-b decisions (PR pending)

When the coordinator crashes, or stops, after accepting a worker's result and before writing it, it has that key's lease back at its next start. The worker is done with the lease, but lists it on reconnecting: a list names results accepted in the last 180 s, so that a coordinator still writing them doesn't give their keys away. So the lease stayed with a worker that would never finish it until that worker's next session (`2026-12-22-M8-CHAOS-2.md`, and the same after a clean stop, M8-CHAOS-3).

- **A second list.** When a session's first list named finished leases, the worker sends one more list 180 s later (`FINISHED_GRACE`), without them. The coordinator gives their keys back for re-grant, as it does for any lease a list leaves out.
  - It leaves out only what was finished in the first list. A lease finished since is still named, so its result has its own 180 s.
  - A coordinator that didn't restart loses nothing: it has written those results by then, or marked their leases as fetched, and a list never gives a marked one back.
  - It's sent once a session. One refused as too soon after another is sent again. A coordinator too old for lists gets none, and a list too long to send isn't tried again.
- **What it costs:** such a key waits up to about three minutes after the reconnect, and is fetched again. Nothing is counted twice: the lease goes back without a loss, as after an expiry.
- **No protocol change,** no store change, no new file, and nothing on the write path.
- **Not chosen:** the worker telling a restarted coordinator from one still running, which needs a protocol field; writing every accepted batch before a clean stop, which adds time to a stop and doesn't help a crash.
- **The chaos harness** (`crates/crawler-sim/tests/chaos/worker.rs`, a change the runner granted) sends the second list as the runtime does. After each expiry, the drain no longer reconnects the workers to free such leases: it asks for the second list, then allows no stranded lease at all.
- **Tests:**
  - `leases_a_crash_left_with_a_worker_done_with_them_go_back`: every result accepted, the store kept from being written, then the crash. Every lease goes back on the same session and every key is stored.
  - The session's: a second list gives the lease back, is sent again after a refusal, and then no more. The runtime's: what each list names, before and after the grace.
