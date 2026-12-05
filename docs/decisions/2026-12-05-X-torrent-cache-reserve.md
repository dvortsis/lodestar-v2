# X-torrent-cache-reserve decisions

A follow-up to the sources review (runner records r41). The runner approved the design by message (step 0, 2026-12-05).

## Calls
- **A torrent-cache result holds no parse room while it's queued.**
  - Before: the plugin's `Verified` kept the parsed `.torrent` and the parse's `Reserved`. That room stayed taken in the plugin's channel (16) and across the host bridge's send to the pipeline's feed. Up to 17 files held room the node's other parsers (BEP 9 fetches, uploads, other plugins) needed. Meanwhile the judge took its own reserve from the same pool to parse the dict again.
  - Now: `verify_body` reads the claims (trackers, comment) and the believable `creation date` from the parsed file, then drops it. A `Verified` keeps the key, the lookup's reason, the v2 flag, the host, the raw info dict and those claims. `Verified::torrent()` is gone: only tests and the `torrent_cache` and `verified_claims` fuzz targets used it, and they now parse the file themselves.
  - The reserve is dropped at the end of the blocking parse, after the parsed file.
- **Why the pool's contract still holds.** `lodestar_sources::parse` says to hold a reserve until the parse's results are dropped or stored. They're now dropped inside the reserved section. What stays queued is the raw dict: bytes, not parsed data. It is at most 8 MiB (`STREAM`) per file and was already held before, beside the parsed file. So nothing parsed is in memory outside the pool, and a queued file holds less memory than before. The judge's own parse and preparing stay within the pool (`judge_sealed`).
- **A cancellable wait for room.**
  - New: `Pool::take_while(bytes, deadline, go_on)` and `Parses::reserve_for_while`. It is `take`, except that it waits in slices of at most `parse::POLL` (50 ms) and gives up as `Refused::Busy` once `go_on()` reads false. `go_on` is polled, not woken.
  - The reserve keeps its place in line between polls, so it isn't overtaken. Giving up wakes the waiters behind it, as a deadline does. `take` is unchanged.
  - `go_on` is called with the pool unlocked. The ticket is held by a guard that takes it out of the line on every exit short of the room: the deadline, giving up, or a panic in `go_on`. A bad `go_on` can't wedge the node's pool behind a ticket nobody holds.
  - The plugin's lookup clears a flag when its future is dropped (the plugin's shutdown, by its `select!`). The blocking parse waits with that flag, so a lookup stopped while waiting for room leaves the pool's line within 50 ms. Before, it waited out the pool's 30 s wait in the line, holding up every parse behind it, and a runtime dropped without a timeout waited for it.
  - Why not short waits with retries in the plugin: each retry would give up its place in the pool's first-come line, so a large cache reserve could be starved.
