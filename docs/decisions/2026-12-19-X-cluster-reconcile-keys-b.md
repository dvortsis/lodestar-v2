# X-cluster-reconcile-keys-b decisions (#1589)

The expiry half of finding F1 from M8-CHAOS-1 (#1571). Part a (#1577) fixed the restart half. Here, a worker whose leases expired while it was cut off is told which of them ended when it reconnects, and stops fetching them before it acts on the reconcile answer. The runner approved the plan at step 0 (2026-12-19Z), with the rulings named below.

## The finding
- **Steps:**
  1. A worker is cut off, or between sessions, longer than the lease TTL.
  2. The coordinator expires its leases and grants the keys to other nodes.
  3. The worker reconnects and lists its leases (WK-11b). `ClusterServer::holding` matched the listed pairs against what it holds and kept only a count of the rest. `ReconcileAnswer::Done` is three counts, so the answer named no keys.
  4. The worker's side only counted the answer (`spool.rs` `listed`). The ended leases stayed in `WorkerLeases` and the pool, and the worker fetched them beside their new holder.
- **Effect:** two nodes fetch one key past the expiry. Fencing held: the ended token's result was stale, and nothing was counted twice. But the fetch was wasted, and §19.8 allows a takeover only by an expiry the first holder learns of.

## What the code does
- **`ToWorker::Ended { round, leases }` at protocol minor 4 (`proto.rs`).**
  - **What it carries:** the listed pairs the coordinator doesn't hold for the worker.
  - **When:** sent after the round's last part, before its `Reconciled`, so the worker drops them before it acts on the answer.
  - **The cap:** each message carries 1 to `MAX_HOLDING_BATCH` leases (8,192), the same bound as a `Holding` part, with the same refusing deserializer. A round sends as many messages as it needs, never more in all than the round listed (`MAX_HOLDING`). A worker listing more than that sends no list at all (today's rule), so it gets no `Ended` either. A message over the cap doesn't decode, which ends the session as a protocol error, as with the other bounded frames.
  - **Versions:** `PROTOCOL_MINOR` is 4 and `MINOR_ENDED` is 4. The minors are documented in the doc comments on those constants and in the module's message table (the runner's ruling: no `docs/` file lists them).
- **The coordinator (`server.rs`).**
  - `Gathering` keeps the listed pairs the worker doesn't hold, matched by (key, token) under one lock (`LeaseAuthority::held_mask`), only for a session whose `Hello.minor` is 4 or later.
  - **The coordinator's cap, `MAX_ENDED` (196,608):** what a real worker can list, its held leases (the client's `MAX_HELD`, 131,072) and its results out (the runtime keeps at most 50,000), with room. A round with more listed leases it doesn't hold keeps none of them and only counts them, as for a worker below minor 4. So a junk list, even one whose last part never comes, can't make the coordinator buffer up to `MAX_HOLDING` (about 2M) pairs per worker (the runner's review). Tested.
  - At the round's last part, if it stands (not refused, not too soon), they go out in `Ended` frames before `Reconciled`.
  - `unknown` stays the same count. A new `reconcile_ended` counter counts the pairs named.
- **A worker below minor 4** gets today's behaviour: the count only, and no `Ended`.
  - **What it sends under an ended token counts nothing:** a result is `stale` (not held: refused, not stored, no funnel row), and an outcome is a stale report with no loss counted. The key's funnel row stays with its current holder.
  - **The cost** is the overlap: two fetches, one counted. Tested.
- **The worker client (`client.rs`).**
  - An `Ended` for the round being reconciled drops each named lease the session holds under that token at once. The leases are passed on as `WorkerEvent::LeasesEnded` once the round's answer is in, in parts of at most `MAX_HOLDING_BATCH`. Before then, a long list could fill the event queue while `holding` waited for its answer, and the round timed out (the fresh review).
  - One for another round is ignored.
  - **The client's cap:** more ended leases in a round than it listed is a protocol error, so `Driver.ended` stays within the session's own list (the runner's review). Tested.
  - One from a coordinator whose `Welcome.minor` is below 4 is a protocol error: such a coordinator can't have sent it.
- **The worker runtime (`lodestar/src/worker/runtime.rs`).** `LeasesEnded` drops each key from `WorkerLeases` only if it's held under the named token (`WorkerLeases::drop_if`, in `pipeline/src/worker.rs`). A key held under another token, or not held, is ignored, as is a result already sent out (it's late, and takes the Q7 path).
- **The pool withdraw (`sources/src/pool.rs`, the runner's ruling: in this slice).**
  - The dropped keys go to `PoolHandle::withdraw`, which forgets each key the pool holds and isn't fetching (ready, waiting for a lookup slot, looking for peers, backing off).
  - **Unless the worker holds it again when the pool gets to it** (the fresh review, blocking). The withdraw runs later, on the pool's task, and the same key can be re-granted to this worker in between: the re-grant isn't ordered with the reconcile's answer. The pool entry is then the new lease's, and forgetting it would leave a lease nothing fetches or ends. So the withdraw takes a check (`WorkerLeases::holds`), run when the pool reaches each key. It counts and reports no loss, because the lease ended elsewhere and there's nothing to report it under. It's counted in `PoolStats::withdrawn`.
  - **A key already being fetched finishes** (the runner's ruling). `deliver` then finds no lease, so it sends no result and reports no loss. `WorkerLeases` remembers the keys `Ended` dropped (at most 65,536), so such a fetch is dropped quietly, not logged as `LEASE_MISSING`, the log for a lease that should never be missing. The withdraw returns the keys it forgot, and the runtime forgets them as ended too (`WorkerLeases::forget_ended`): no fetch of theirs will come, so the set holds only keys whose fetch is still under way (the runner's review: it used to keep withdrawn keys for good). This is the only window left: a fetch that started before the reconnect.
  - **Also left:** a grant still in the worker's own channel into the pool, not yet admitted, when the `Ended` arrives. It's fetched once and its result dropped the same way. That needs a backlog older than a lease TTL.
- **The chaos harness (`crawler-sim/tests/chaos/**`).**
  - **The allowance is gone:** the harness's worker handles `LeasesEnded` as the runtime does, dropping the leases from its queue. After its reconcile's answer it reads events until it has seen as many ended leases as the answer counted `unknown`, before its reconnect returns, so a step can't fetch in between.
  - **A fetch under a lease a fault ended now fails the seed where it fetches.** The F1 bucket (`f1_ended_lease`) and `FetchRecord::f1` are removed, and the report shows `LEASES_ENDED` instead.
  - **The "accepted results to commit" wait is removed** (#1575's follow-up). A commit whose fetched lease expired meanwhile counts once since X-cluster-funnel-commit, so time may move while the writer is behind.
    - **What that uncovered:** with time free to move, an `Expire` can end a fetched lease before its batch commits, and the key is granted again. The late commit then settles the key and ends the re-grant (X-cluster-funnel-commit's design). The harness used to fail the seed for a lease "the coordinator ended with no injected fault" (seed 0x8, about 1 run in 10).
    - **The harness now accepts that one case** (`check::ended_by_late_commit`): a held lease that isn't current, whose key is stored, where some worker's batch of that key under an older token was accepted at least a lease TTL before this lease was granted. So the older fetched lease had expired before the key was granted again. A re-grant inside the TTL is a double grant and still fails the seed (the runner's review: the time check was missing). The harness's workers record each grant's and each acceptance's base time for it. The worker isn't told; a real one would fetch it and be refused as stale. It's dropped unfetched and counted in the report (`ended_by_commit`). Any other lease the coordinator ends under a connected worker still fails the seed.
  - **Seeds 0x8 and 0x48 join the smoke set.** 0x8 is F2's regression seed. 0x48 has workers reconnect after their leases expired, so `Ended` is exercised there, and the smoke test asserts it fired.
  - **A harness bug from part a, found by long seed 0x58** (about 1 run in 2):
    - **The cause:** the `Stale` step guesses tokens in the coordinator's current epoch. Before any grant since a restart, it read that epoch from a lease the coordinator restored. Since part a, a remote worker's restored lease keeps its earlier run's token, so the guesses fell in the earlier epoch. They read as late results, not stale ones, and the fencing check's count came up short.
    - **The fix:** it now takes the authority's own epoch (`LeaseAuthority::epoch`, above every restored token since part a).
    - **Not F1, and not a coordinator bug:** the records were still refused.

## Tests
- **`proto.rs`:** `Ended` is bounded like a `Holding` part (empty and round 0 refused, over the cap doesn't decode), round-trips, and has the next tag (16).
- **`client.rs`:** a stale round's `Ended` is ignored. The current round's drops only the leases held under the named tokens (one held under another token stays) and arrives as `LeasesEnded`. One from a minor-3 coordinator, or more ended than listed, ends the session as a protocol error.
- **`cluster/tests/transport.rs`:** two workers' leases expire while they're away.
  - The minor-4 worker's reconcile names both in `Ended` before the answer, and `reconcile_ended` counts them.
  - The minor-3 worker gets the count only and no `Ended`, and its report under the ended token counts nothing (a stale report, no outcome).
  - A list past `MAX_ENDED` is only counted: no `Ended`, and `reconcile_ended` stays 0.
- **`crawler-sim/tests/chaos/check.rs`:** the late-commit exception holds only for a grant at least a TTL after the older batch's acceptance. One a millisecond inside the TTL, the same or an older token, another key, or no recorded grant doesn't qualify.
- **`leases.rs`:** the property test from part a, extended.
  - A silent worker keeps its leases through an expiry until it reconnects. It then lists them and drops what isn't held (the `Ended` set).
  - Connected workers never share a key, and each of their leases is current. The funnel identity holds throughout.
  - With the drop removed, it fails at once.
- **`pipeline/src/worker.rs`:** `drop_if` drops only under the named token. After it, a finished fetch finds no lease (no result, no loss) and is known as ended, once. A key the pool withdrew instead is forgotten as ended (`ended_len` back to 0). A new grant of the key clears it, and a result already out is left alone.
- **`sources/tests/pool.rs`:**
  - A withdraw forgets a key looking for peers, with no loss counted or reported. A key being fetched finishes and comes out, an unknown key is skipped, and new keys are taken as usual.
  - It forgets a key in each waiting state: ready, waiting for a lookup slot, looking, and backing off (checked before the withdraw: no lookup out, still queued). The pool's own checks hold after each, and it returns the keys it forgot.
  - A key the check says is held again stays.
  - Nothing withdrawn is looked up or fetched later.
- **`lodestar/tests/cluster_gate/gate.rs`:** the protocol freeze test takes minor 4.
  - `Ended` is appended last.
  - Only the minor byte in `Hello` and `Welcome` changed (03 → 04); every other frame is byte for byte as before.
- **The chaos smoke set:** with 7 seeds (0x8 added), 30 runs in a row, then 20 more after the fresh review's fixes, all passed with the strict check; those seeds drew no cut-off past the TTL with a reconnect, so `LEASES_ENDED` was 0, and the late-commit case came up twice. With 0x48 added and the runner's review fixed, 20 more runs passed, with `Ended` firing (8 leases) in each. A scan of smoke-shape seeds 0x9..0x80 found no failure, and `Ended` in seven of them.
  - Before the late-commit fix, seed 0x8 failed 2 of 20 runs.
- **Long seeds 0x0..0x100 (256 seeds; part a ran none):** all passed with the strict check, after the 0x58 fix above. `Ended` dropped 844 leases across them (up to 29 in one seed), and 22 retries after a loss were counted. Run again after the fresh review's fixes: all 256 passed, with 836 leases ended and 20 retries. Again after the runner's review (the late-commit exception narrowed to grants a TTL after the acceptance): all 256 passed, with 837 leases ended and 24 retries. No seed showed F1.
- **The binary's cluster scenarios** (`exactly_once_through_a_kill_a_partition_and_a_coordinator_restart` in `cluster_gate/gate.rs`, `a_partitioned_workers_stale_results_are_fenced_off` in `cluster_chaos/scenarios.rs`) expected a partitioned worker's results under its ended leases to arrive and be fenced off as stale. They now heal the link first, wait for the runtime to drop the ended leases (its `leases_ended` count), then let its fetches finish (`WorkerLeases::ended_len` back to 0). Nothing arrives stale and nothing is stored from them. Both pass 5 runs in a row.
- **Fencing stays covered (the runner's addition):** `an_older_partitioned_workers_stale_results_are_fenced_off` runs the original scenario with the cut-off worker at protocol minor 3 (`Settings::minor`, set only by tests). It never gets `Ended`, overlaps as before, and its results under the ended leases arrive stale, are refused and aren't stored, with `reconcile_ended` and its `leases_ended` both 0. It passes 5 runs in a row.

## Known limits
- **A fetch under way at the reconnect finishes,** and its result is dropped: the only window left (the runner's ruling).
- **A grant not yet admitted to the pool** when `Ended` arrives is fetched once and dropped (above).
- **A worker below minor 4** still fetches beside the new holder until its own lease report or the key's next grant. That costs a fetch, and nothing is counted twice.

## Owns
Approved at step 0 (`cluster/src/{proto.rs,server.rs,client.rs}`, `pipeline/src/worker.rs`, `lodestar/src/worker/runtime.rs`, `crawler-sim/tests/chaos/**`, this file), plus:
- `sources/src/pool.rs` for the withdraw, with its test (the runner's ruling);
- `lodestar/tests/cluster_gate/gate.rs`, the protocol freeze test's compatible minor bump;
- `lodestar/src/cluster/testing.rs`, one match arm naming the new event;
- `cluster/src/leases.rs`, the property test and `held_mask`, which replaced `held_tokens`;
- `crawler-sim/tests/chaos_smoke.rs`, seeds 0x8 and 0x48, and the report lines;
- the binary's two cluster scenarios above (`cluster_gate/gate.rs`, `cluster_chaos/scenarios.rs`), whose assertions described F1's behaviour, and the minor-3 variant;
- `lodestar/src/worker/session.rs`: `Settings::minor`, test-only, the minor a worker says in `Hello` (a build always says its own). The session passes `LeasesEnded` to the runtime unchanged, as every event it doesn't handle itself.
