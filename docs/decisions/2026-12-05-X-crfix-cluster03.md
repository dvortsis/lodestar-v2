# X-crfix-cluster03 decisions

CLUSTER-03 (code review 2026-11-13, important, workers): the worker had no liveness check on the coordinator, so a path that died without a reset stalled it until the kernel gave up retransmitting (about 15 minutes with Linux defaults).

- **The worker ends a session after three silent heartbeats.**
  - **The rule:** with automatic heartbeats (the default), the session ends when no frame of any kind has come from the coordinator for `SILENT_BEATS` (3) × `Welcome.heartbeat_ms` (at least 100 ms).
  - **Why any frame counts:** the coordinator answers every heartbeat, so a live path delivers a frame each interval.
  - **The default:** 15 s with the 5 s heartbeat, the runner's call, matching the coordinator's own three-beat rule (`heartbeat_timeout_beats`, and its send timeout).
  - **Ordering:** the driver reads the connection first (`biased;`), so frames already buffered count before the deadline.
  - **Time the worker spent not reading,** waiting for its caller to take events, restarts the count rather than adding to it.
  - **Untested ordering:** this case needs a paused clock to show deterministically, which `tokio`'s `test-util` would give and the binary may not depend on. It is covered by the ordering and a comment instead.
  - **Hand-driven heartbeats:** sessions that heartbeat by hand (tests) keep no deadline.
- **Sends and the final close are bounded by the same three beats.** A send that doesn't go through ends the session, as the coordinator's `send_on` does.
  - **Batches not yet accepted:** they stay in the runtime's `InFlight` until `Accepted`. When the session ends they go to the spool by the existing offline path and are replayed on the next session; the coordinator counts a replayed duplicate as stale.
  - **Waiting callers:** pending claim and heartbeat callers see `Closed`.
- **After the session ends:** it ends as a lost connection (`Ended(None)`). The worker pauses its pool, spools and reconnects, now within about 15 s of the last frame.
- **No TCP keepalive or `TCP_USER_TIMEOUT`, on either side.**
  - The session is never idle: heartbeats go every 5 s. The three-beat rules on both sides already detect a dead path in about 15 s.
  - Keepalive helps only idle connections, and Linux's first probe comes after 2 h. A user timeout would duplicate the send timeout.
  - Either would add `socket2` as a direct dependency.
