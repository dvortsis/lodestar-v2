# X-crfix-cluster03 decisions (#1309)

CLUSTER-03 (code review 2026-11-13, important, workers): the worker had no liveness check on the coordinator, so a path that died without a reset stalled it until the kernel gave up retransmitting (about 15 minutes with Linux defaults).

- **The worker ends a session after three silent heartbeats.**
  - **The rule:** with automatic heartbeats (the default), the session ends when no frame of any kind has come from the coordinator for `SILENT_BEATS` (3) × `Welcome.heartbeat_ms` (at least 100 ms).
  - **Why any frame counts:** the coordinator answers every heartbeat, so a live path delivers a frame each interval.
  - **The default:** 15 s with the 5 s heartbeat, the runner's call, matching the coordinator's own three-beat rule (`heartbeat_timeout_beats`, and its send timeout).
  - **Ordering:** the driver reads the connection first and checks the deadline second (`biased;`). Frames already buffered count before the deadline, and commands that are always ready can't hold it back.
  - **Time the worker spent not reading,** waiting for its caller to take events, restarts the count rather than adding to it.
  - **Untested:** these two (the read-first ordering, and the restart after waiting for the event queue) have no test. Showing either one deterministically needs control of time, a paused clock, which `tokio`'s `test-util` would give and the binary may not depend on. A real-time test would have to hold the event queue for a fixed time, which the standards forbid. Comments in `Driver::run` cover them instead.
  - **Left untested, the runner's call:** a real-time test needs a fixed hold, and a clock abstraction in production code costs more than it buys. The restart only prevents a false end, so a regression there would show as extra reconnects, not as a stall.
  - **Hand-driven heartbeats:** sessions that heartbeat by hand (tests) keep no deadline.
- **Sends and the final close are bounded by the same three beats.** A send that doesn't go through ends the session, as the coordinator's `send_on` does.
  - **No close on a dead path:** after a liveness end (silence, or a send that timed out), the link is dropped without a close. A close would have to flush through the same stuck path and could hold the end for as long again.
  - **Waiters hear at once:** before the end is reported, the session stops taking commands and drops every waiting claim, heartbeat, renewal and reconcile reply.
  - **`start()` is bounded too:** the `Hello`, `About` and version-mismatch close are bounded by `reply_timeout`.
  - **Scales with the heartbeat:** the send bound follows the coordinator's heartbeat, as the coordinator's own does. At the default it allows about 70 KB/s for a full 1 MiB frame. A coordinator set to a very short heartbeat makes large sends on a slow uplink end the session.
  - **Batches not yet accepted:** they stay in the runtime's `InFlight` until `Accepted`. When the session ends they go to the spool by the existing offline path and are replayed on the next session.
  - **Waiting callers:** pending claim and heartbeat callers see `Closed`.
- **After the session ends:** it ends as a lost connection (`Ended(None)`). The worker pauses its pool, spools and reconnects, now within about 15 s of the last frame (one `silent_for` after it).
- **No TCP keepalive or `TCP_USER_TIMEOUT`, on either side.**
  - The session is never idle: heartbeats go every 5 s. The three-beat rules on both sides already detect a dead path in about 15 s.
  - Keepalive helps only idle connections, and Linux's first probe comes after 2 h. A user timeout would duplicate the send timeout.
  - Either would add `socket2` as a direct dependency.
