# X-worker-cutoff-pause decisions

A worker that loses its coordinator stops dialling before its share of the per-remote limits goes to others, so the fleet never opens more connections to a peer from one address, or samples a DHT node more often, than one install would (§19.5, plan Q9). It refines `2026-11-08-WK-10e.md` and WK-5's "a worker without a session opens no new connection".

## The numbers
Kept together in `crates/cluster/src/cutoff.rs`, with the default 5 s heartbeat. None is owner-set.

| Since | What happens | After |
|---|---|---|
| the last answered heartbeat was sent | the worker stops dialling and sampling | 2 beats: 10 s |
| the last frame | either side ends the session, as before | 3 beats: 15 s |
| the coordinator last heard from it | its share goes to others | 19 s: 2 beats, the longest dial (8 s) and a late timer (1 s) |

- **Two beats and not three:** the pause has to come well before the session's end on both sides, and at one beat a single late answer would pause a healthy worker.
- **The longest dial is one fetch's whole deadline** (`FetchOptions::timeout`). It covers the second connection a fetch may open to the same peer. A pause stops the pool from going on to another peer. A `sample_infohashes` query takes 4 s at most.
- **Changing one number alone fails a test** (`the_cutoffs_numbers_are_the_ones_in_use`).

## The worker
- **The next answer resumes it,** on the same session. A pause drops nothing: fetches under way finish, and the queue stays. It lifts no other pause (a full spool, the crawl interface, a drain).
- **The pool and the DHT also ask before they start anything** (`PoolConfig::gate`, `dht::Config::may_start`), once per round and not per dial. The pool looks again every second while it may not.
- **The pool lends no connection either while it may not** (`PoolHandle::fetch_outside`): whoever waits is told at once, and it counts as a pause in `PoolHandle::pauses`. A re-check caught by it is put back, never counted against a worker. The coordinator's own pool has no such gate and goes on.
- **In the DHT, sampling and new lookups stop.** A lookup under way runs on (25 s at most), and so does the routing table's upkeep: only sampling is divided between workers (WK-10e).
- **A machine back from sleep doesn't dial first.** On Linux the timers' clock stands still in a sleep, so the check also reads `CLOCK_BOOTTIME`. A fetch whose time ran out in the sleep ends the next time it would run, before it can connect again. Windows' own clock counts a sleep already. macOS has no such clock in the crates used here, so there a worker may dial for up to 10 s after a wake.

## The coordinator
- **A worker that's gone stays in the plan until its 19 s are over,** counted from when it was last heard from; its session and leases end as before, and it shows as disconnected. Back sooner, it keeps its place.
- **Only `Drained` hands its share over at once:** the worker has then ended its fetches. A revoked worker may not have heard, so it keeps its share for the same time, then goes for good.
- **After a start, enrolled workers count for 19 s,** at an unknown address, which plans the fleet as one address. The new coordinator can't know who was cut off just before. The store's certificates say who is enrolled (`lodestar_cluster::enrolled`), before the pipeline starts, so the first dial already keeps to the share. One that reports in takes its real place at the next tick (1 s). Without enrolled workers nothing changes.
- **With the port closed the shares still end in time.** No tick runs then, so the task that opens the port looks after them: when workers are turned off, and while the port can't be opened.
- **The DHT's source holds the BEP 51 scale** (`DhtSource::set_sample_scale`) and gives it to every node it makes, as it does the crawler's pause, so a node made again after the interface returns has the current one.
- **`Membership` moved from the binary to the cluster crate** (`placement.rs`), so the chaos tests run the real one.

## Cost
- A coordinator with enrolled workers crawls more slowly for 19 s after each start, those long offline included. With two or more it also leaves the peers in the others' part alone (WK-10e), so a key known only from those can use up an attempt.
- A lost worker's DHT shard is uncovered for 4 s longer than before.
- One check of the clock takes about 80 ns (a debug build here).
