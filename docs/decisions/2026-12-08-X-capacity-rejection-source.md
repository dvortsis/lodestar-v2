# X-capacity-rejection-source decisions

From `docs/decisions/2026-11-23-runner-records-r14.md` (lane L2): `dht_peer_rejection_reasons_total{reason="capacity"}` ran 3.8 to 6.1 M an hour on four lanes, and it isn't fetch admission. This slice lets the next lane say which caller is turned away. Counts only: no wait, rate, cap or bound changes.

## Where capacity refusals come from (step 0)
- **One site.** `Actor::admit_request` (`crates/dht/src/node/actor.rs`) is the only place that counts `peer_rejected_capacity`. It refuses when the actor's queued and running owned requests already fill its slots: `Config::peer_slots()`, 32 (`PEER_REQUEST_CAPACITY`) by default, or the intensity preset's count with `dht.preset_slots` on.
- **Two commands reach it:**
  - `Command::RequestPeers`, sent by `NodeHandle::request_peers_with`. Callers: the pipeline's finder (`crates/pipeline/src/dht.rs`, `forward`, a pool request without a session) and the cluster worker's finder (`crates/lodestar/src/worker/dht.rs`, `forward`, which never streams).
  - `Command::RequestSession`, sent by `NodeHandle::request_session`. Caller: the pipeline's finder, for a pool request with a session (`dht.streaming_peers` on).
- **Each carries a permit or none.** The pool attaches an admission permit (CR-ADM) only when `dht.coordinated_admission` is on and the key isn't private. Otherwise it sends none.
- **Not counted, unchanged:** `Command::GetPeers` (`Node::get_peers`) drops silently at the same capacity and isn't in `dht_peer_rejected_total` today. No production code calls it. A full scrape queue isn't a peer rejection.

## The decision
- **A sibling family, not a new label on the existing one:** `dht_peer_capacity_rejections_total{source}`. Adding `source` to `dht_peer_rejection_reasons_total` would split its existing series and give `paused` and `caller_closed` a label they don't need. A sibling leaves every existing series byte-for-byte as it was, so dashboards and lane scripts that read `{reason="capacity"}` keep working.
- **The label set is fixed by the code, never by network input:** `final`, `final_coordinated`, `stream`, `stream_coordinated`. That's the command the request came in on, crossed with whether it held a permit (`CapacitySource` in `crates/dht/src/node/mod.rs`).
- **It partitions the capacity reason.** Each capacity refusal increments `peer_rejected_capacity` and exactly one source, in the same branch, so the four sum to `{reason="capacity"}`. A scrape taken while refusals are being counted can see them briefly differ. Paused and caller-closed refusals keep their own reasons and aren't counted by source.
- **Tests:** `capacity_rejections_count_under_their_callers_source` (`actor.rs`) refuses one request of each source at capacity and checks that only its own source moved, that the four sum to the capacity reason, and that paused and caller-closed refusals count under none. `capacity_rejections_render_by_source` (`crates/lodestar/src/metrics.rs`) checks each source renders under its own label, all four at 0 by default, and that `docs/metrics.md` has the row.

## Left open
- **The pool's own reason for asking** isn't visible to the DHT: an arrival, a retry or a requeue (`WaitKind`), and the key's class (interactive, hinted, background). On the shipped defaults (coordinated admission and streaming both off) every capacity refusal lands in `final`, so this family alone says "the pool's uncoordinated lookups", not which of the pool's paths sends them. Carrying that reason needs `crates/sources/src/plugin.rs` (`PeerRequest`), `crates/sources/src/pool.rs` and both finders, which this slice doesn't own. It's raised to the runner as a step-0 question, not built here.
