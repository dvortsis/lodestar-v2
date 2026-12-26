# X-worker-memory-return decisions

A worker's resident memory against its 256 MB (`docs/owner-decisions.md` §1.6.5, architecture §19.8). The runner approved the parts below by message (2026-12-24Z and 2026-12-25Z). The line itself is unchanged, and it's the peak that counts.

- **On Linux a worker gives freed memory back after 10 ms, not after a second.** mimalloc reads `MIMALLOC_PURGE_DELAY` once, before `main`, and setting it from Rust would need `unsafe`. So `lodestar worker` starts itself again once with the variable set:
  - in the same process (`exec`), so its number stays the same, and before any thread, socket or secret exists;
  - never when the variable is set already, by you or by the start before, so it can't loop. mimalloc's older name for it counts too;
  - not for `--join-only` and `--rotate-key`, which do one thing and exit;
  - where it fails, the worker prints one line and goes on without it. The failed start leaves SIGPIPE at its default, so the worker handles that signal from then on, and a closed pipe or connection stays an ordinary error.
  - A `LODESTAR_THP` value Lodestar doesn't know isn't passed on, so its warning is said once.
  - **Dropping an ignored `LODESTAR_TOKEN` is the same start,** so it too now runs the file installed at the worker's path, where it ran the image in memory. The two differ only once the file has been replaced. If the new file can't be started, the worker refuses to go on with the token still in its environment, and says to remove the variable.
  - Nothing inherits the variable: a worker starts no process of its own on Linux. `serve` is unchanged.
- **A batch of results waiting for its answer is held once.** It was held twice: as sealed records and as the encoded batch. Now only the batch is kept. Its records' bytes still count in the outbound queue until it's accepted, so a link that never answers still pauses fetching (WK-10b).
- **The outbound queue takes 4 MiB, not 8** (`OUTBOUND_BYTES`; the runner's call, `docs/owner-decisions.md` §2.26). That's at least four full batches on the way at once. This and the point above replace the 8 MiB, plus up to 8 more for the encoded copies, of `2026-11-07-WK-10b.md` and `2026-11-08-WK-10c.md`.
- **What a worker's DHT takes is measured, not allowed for.** `worker_rss` added 60 MiB for it (plan Q5). It now adds 135 MB, the bound `crates/dht/tests/dht_memory.rs` holds the node to:

| | IPv4 | IPv6 |
|---|---:|---:|
| Full table, hours 1 to 6 | 69 MB | 78 MB |
| After 7 hours | 106 MB | 119 MB |
| At most while running | 120 MB | 133 MB |
| At most, a clean stop included | 134 MB | 151 MB |

  - **How:** the real node on an in-memory socket and tokio's paused clock, at Balanced with a worker's settings. The network is scripted: about ten million nodes, two in five of them silent, and 100 queries a second from others. Release build, the binary's allocator, the worker's purge delay, one address family per run. The figures are what the node added to the process. Measured 2026-12-25Z.
  - **Nearly all of it is the sampler's table** of 200,000 nodes and its counts per IP and per block. Its hash tables double once, when the first cooldowns end after six hours.
  - **Not covered:** both families in one node (they share the table), Aggressive, and real traffic.
  - **CI runs two simulated minutes of it** (`the_table_fills`), so the measurement can't stop working unseen between the weekly runs. That run says nothing of memory.
  - **With production's hash maps.** The `testing` feature swaps in ordered ones of another size, so the test needs `testing-maps`, which keeps production's. The simulator never uses it.
- **A worker at the defaults with 50,000 keys is within the line while it runs:** 113.3 MB, and 248.3 MB with the DHT's 135, against 256 MB (`worker_rss`, 2026-12-25Z). **A clean stop isn't covered:** the node then takes up to 151 MB, so with this slice alone a stop may pass 256 MB for a moment.
- **Next:** X-sampler-table-compact makes the DHT's part smaller and stops it doubling. X-worker-peak-room then measures a whole worker at its peak.
- **`worker_rss` offers lost keys again** until the worker has held all 50,000 for three seconds. The pool's queue takes 4,096 at a time and answers a key that finds it full as lost, so granting them all at once lost some on a slow machine.
- **A possible later step, not for 1.0:** a key granted to a worker whose queue is full comes back as lost and has to be found again. It could wait at the coordinator instead.
- **The resident-set test of the prepare stage** (`worker_room_rss.rs`) allows one and a half times the room, with the worker's purge delay.
- **The weekly run measures both** (`bench-10m.yml`, "worker memory"): `worker_rss`, and the DHT's memory for each family.
