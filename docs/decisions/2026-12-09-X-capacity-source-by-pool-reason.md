# X-capacity-source-by-pool-reason decisions

From runner records r49 (`docs/decisions/2026-12-09-runner-records-r49.md`) and the question [X-capacity-rejection-source](2026-12-08-X-capacity-rejection-source.md) left open: on the shipped defaults, coordinated admission and streaming are off, so every capacity refusal lands in `dht_peer_capacity_rejections_total{source="final"}`. That family can't say which of the pool's paths is turned away. This slice carries the pool's own reason for asking to the DHT and counts refusals by it. Counts only: no admission, scheduling, wait, rate, cap or bound changes.

## What was split
- **The pool names its reason on every request.** `PeerRequest` (`crates/sources/src/plugin.rs`) gains `ask: Option<PoolAsk>`. The pool sets it at its one send site (`request_peers_as`, `crates/sources/src/pool.rs`) from what it already has there:
  - `kind`: the `WaitKind` it passed in, the same value `fetch_admission_waits_total{kind}` and `fetch_admission_grants_total{kind,…}` count.
  - `class`: with a grant, the queue it was granted from (`Grant::class`, the same value `fetch_admission_grants_total{…,class}` counts); without one, the class the backlog served it as (interest, then a held hint, then background), read before the hint mark is cleared. The grant path's existing class rule is now that one helper (`send_class`), unchanged.
  - Any other asker sends `None`: the reverifier's refetch (`crates/pipeline/src/reverify.rs`).
- **The finders pass it on.** Both finders, the pipeline's (`crates/pipeline/src/dht.rs`) and the cluster worker's (`crates/lodestar/src/worker/dht.rs`), map it through one function, `DhtSource::node_ask`, to the node's own `Ask` (`crates/dht/src/node/mod.rs`). They hand it over with `NodeHandle::request_peers_asked` and `request_session_asked`. The node doesn't depend on the sources crate, so the two crates each keep their own enums and the finder maps one to the other.
- **The actor counts it in the same branch as the capacity reason.** `Actor::admit_request_asked` increments `peer_rejected_capacity`, its `CapacitySource` (#1372) and its `Ask`, together. `Command::RequestPeers` and `RequestSession`, and the `request_peers_with` and `request_session` handle methods, stay as they were and count as `Ask::Other`. So the node's own tests, the crawler simulator and any caller that doesn't say keep working unchanged.

## The label set
- **A sibling family, `dht_peer_capacity_rejections_by_ask_total{kind,class}`.** Adding labels to `dht_peer_capacity_rejections_total{source}` would split its four series, which `docs/metrics.md` and lane scripts read. A sibling leaves every existing series as it was.
- **Ten series, fixed by the code, never by network input:**
  - the pool's three kinds by its three classes: `kind` is `arrival`, `retry` or `requeue`, and `class` is `interactive`, `background` or `hinted`. The strings are the ones the pool's own `fetch_admission_*` families use;
  - `kind="other",class="none"`: any caller that isn't the pool.
- **What the labels mean on the defaults.** Without coordinated admission, a key that waited in the pool's backlog for a free lookup is sent as `retry` (the backlog keeps no kind; this is the pool's existing labelling, not a new rule), and `requeue` needs coordinated admission. `hinted` needs `dht.hint_first`. So with every switch off, the four series that can move are `arrival` and `retry` by `interactive` and `background`.
- **It partitions the capacity reason, as `{source}` does.** Each capacity refusal counts exactly one ask, so the ten sum to `dht_peer_rejection_reasons_total{reason="capacity"}`; a scrape taken while refusals are being counted can see them briefly differ. Paused and caller-closed refusals aren't counted by ask.

## Behaviour is unchanged
- The actor reads the ask only after it has decided to refuse for capacity, to pick the counter. Nothing the pool decides reads it either: it's built from values the pool already computed, after every choice of order and grant is made.
- The handoff's failure path is shared now (`NodeHandle::hand_off`, with `Command::into_permit`), and so is the shutdown drain: a request that doesn't reach admission closes its admission first and then returns its permit, as before, for all four request commands.
- **Tests:**
  - `an_ask_changes_no_admission` (`actor.rs`) runs the same requests with asks and without, past capacity, with and without permits, closed and paused. It checks that the answers, the queue, the slots in use, every existing counter and the permits are identical, and only the new count differs.
  - `capacity_rejections_count_under_why_the_caller_asked` (`actor.rs`) refuses each ask at capacity with no permit and no session, the defaults r49 names, as a final and as a streaming request. It checks that only that ask moved, that `{source}` still reads `final` and `stream`, that the asks sum to the capacity reason, that a caller that doesn't say counts as `other`, and that paused and closed refusals count under none.
  - `asks_are_a_fixed_set_in_index_order` (`actor.rs`) checks the labels and the index order.
  - `an_asked_handoff_that_fails_returns_its_permit` (`actor.rs`) checks that a full or closed command channel returns an asked request's permit and closes its admission.
  - `asked_requests_queued_at_shutdown_return_their_permits` (`actor.rs`) checks that asked requests still in the command channel at a stop close their admissions and return their permits as `shutdown`, counting no ask.
  - `on_the_defaults_each_reason_names_itself` (`pool.rs`) checks, with coordinated admission and streaming off (asserted as `PoolConfig`'s defaults), an arrival, a retry after a refusal, a retry cut short by interest, interactive and hinted arrivals, and backlogged keys in their own classes. `a_coordinated_refusal_comes_back_as_a_requeue` (`pool.rs`) checks the requeue.
  - `the_pools_reasons_map_to_the_nodes_labels` (`crates/pipeline/src/dht.rs`) checks the finders' mapping: nine distinct slots, and `other` for anyone else.
  - `forward_passes_the_pools_reason_to_the_node`, once in each finder (`crates/pipeline/src/dht.rs` and `crates/lodestar/src/worker/dht.rs`), fills a real loopback node's slots through the finder's own `forward` and checks that the refusal past them counts under the pool's ask, never `other`: the pipeline's on both the final and the streaming path, the worker's on its final path. Each fails if `forward` drops the ask or sends `other`.
  - `capacity_rejections_render_by_ask` (`crates/lodestar/src/metrics.rs`) checks each series renders under its own labels, all ten at 0 by default, and the docs rows for the new family and the two it splits.
  - The existing `capacity_rejections_count_under_their_callers_source` and `capacity_rejections_render_by_source` are unchanged and still pass, so the `{source}` series are as #1372 left them.

## Outside the owned paths
- `crates/pipeline/src/reverify.rs` and `crates/sources/tests/pool.rs` build `PeerRequest` by struct literal, so each gains `ask: None`, one line apiece.
