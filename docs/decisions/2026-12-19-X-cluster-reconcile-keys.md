# X-cluster-reconcile-keys decisions (#1577)

After a clean coordinator restart, a lease a remote worker held stays that worker's under the same token. The built-in worker no longer fetches the key beside it. This is the restart half of finding F1 from M8-CHAOS-1 (#1571). The runner approved the plan at step 0 (2026-12-19Z) and split the fix in two:
- **This PR:** the restart half.
- **X-cluster-reconcile-keys-b:** the expiry half (`ToWorker::Ended` at protocol minor 4), and removing the chaos harness's F1 allowance.

## The finding
- **What happened:** a restart saved each remote lease as a plain fetch-queue row, with no holder and no token. The next run restored every row to the built-in worker under a new token.
- **The reconcile:** the remote worker listed its pre-restart tokens. The coordinator matched none of them and answered `Done { unknown: n }` with no keys. So the worker kept fetching while the built-in worker fetched the same keys: two holders, with no expiry between them, against §19.8 (a takeover isn't an expiry).

## What the code does
- **Saved with its holder.** `fetch_queue` gains two nullable columns, `holder` and `token` (migration V25). `RemoteSink::queue_rows` fills them for each lease a remote worker holds. Keys waiting for a re-grant, and the built-in worker's own keys, leave both empty.
  - **Only both count:** a row with just one of them loads as having no holder.
  - **Older rows:** a row saved before V25 (or by a rollback to an older copy) has no holder, so its key goes to the built-in worker, as before.
  - **Not credentials:** the tokens are fencing numbers (`epoch << 32 | seq`), not credentials. A token on disk grants nothing on its own: a report or result under it counts only from the worker that holds it, over that worker's own mutual-TLS session (§19.8).
- **Restored to its holder first.** At start, the pipeline restores each row with a holder through `LeaseAuthority::restore_held`, under the saved token, before any other restore or grant.
  - **Not fetched locally:** the key isn't put in the built-in worker's pool.
  - **No new harvest:** a restore isn't a grant.
  - **On reconnect:** the holder's reconcile finds the lease held (nothing unknown, nothing returned), and its results under that token commit as current.
  - **When the built-in worker takes it instead:** a key the built-in worker refuses (held, or blocked by the filter) is restored to it and ends as blocked, as before. So is a row whose restore can't be done.
- **No token issued twice.** A run's epoch is its start second, unless something says a later one is needed (`run_epoch` in `pipeline/src/lib.rs`):
  - **The floor:** each start saves its epoch as the settings key `lease_epoch_floor` (no migration), before any token is issued. Not under `cluster.`: the cluster CA reads those keys as text. The next start takes at least one past it. That covers a restart in the same second (the fresh review, P1), and one after a restore raised the epoch past the clock.
  - **Saved holders:** a start also takes at least one past every saved holder's token epoch. A store restored from a copy or a rollback can carry tokens from a later epoch than now.
  - **The authority's own guard:** `restore_held` also raises the epoch past each token it restores, whatever its caller passed.
  - **Result:** no token is ever issued twice. The one exception is a single run issuing more than 2^32 tokens: its epoch moves past the saved floor mid-run (as it did before), and the next start may take an epoch that run used.
  - **Order:** `restore_held` refuses once any token has been issued, so the pipeline restores held rows first.
  - **No room:** a token whose epoch is `u32::MAX` has no later epoch, so it isn't restored to its holder.
- **One TTL to come back.** A restored holder's lease TTL starts at the restore.
  - **Silent past it:** its restored leases expire and wait for a re-grant.
  - **No charge until it lists them (the runner's call, refining its allowance ruling):** until the holder lists a restored lease in a reconcile, that lease's expiry is treated as the built-in worker's would be. Its holder isn't charged against its allowance and doesn't rest, so no key is dropped as lost (the fresh review: a holder down with the rest of the host would otherwise lose every key past its allowance, which the old restart fetched). Once it has listed them, they're its own, and their expiry counts as any lease's does.
  - **Most it gets:** at most one TTL from the restart.
- **Vetted once the cluster can judge holders.** `ClusterServer::with_hooks` calls `LeaseAuthority::vet_restored` once. It judges each holder once, outside the authority's lock, then applies the result under it.
  - **Who keeps their leases:** a restored lease stays only with a holder whose certificate still stands (`tls.worker_stands`: not revoked, and known to the registry) and whose results the sink takes. `InboundSink::refuses_worker` answers that (a required method, so a wrapping sink can't drop it silently); for `RemoteSink` (and the binary's wrapping sink, which forwards it) it is `Standing::refuses_late`, which is true for a quarantined worker and for one whose purge has begun.
  - **No restart undoes these:** a revocation, a quarantine or a purge stays in force.
  - **The cap (the runner's call, refining its step-0 ruling):** a holder that stands keeps every restored lease, past its cap or not. The vet used to send back the leases past the default cap, but a worker's own cap (which can be larger) only comes with its first assignment. The leases it sent back were then re-granted while the holder, told only `Done { unknown }`, kept fetching them: two holders with no expiry between (the fresh review, I1). Restored leases still count toward the holder's cap, so they hold back its new grants until it holds fewer, as a lowered cap does. A lowered cap takes no lease back.
  - **The rest:** each wait for a re-grant as keys the built-in worker held. There's no loss, no allowance charge against the refused worker, and no "last holder" preference.
  - **Before the server is built:** nothing is vetted. A restored lease then expires on the pipeline's own tick a TTL after the restart, and waiting keys go to the built-in worker while no server serves (WK-1).
- **Fencing: late results (plan Q7).** A token from before this run's epoch used to mean a late result. The intake's epoch is now the authority's after the restores, above every restored token, not the run's start time. A restored lease keeps its pre-restart token, so in `remote.rs` an older-epoch token now counts as late only when the sender doesn't hold it (the runner approved this change).
  - **The holder's own token:** current, so its result commits under its lease, as any current result does.
  - **Anyone else's:** a token the sender doesn't hold (another worker's token for the same key, or the holder's own once its lease ended) is late. The late path takes it only when the key is neither in flight nor stored.
  - **Refusals too:** a refused record's lease ends through `report`, which checks the holder and token, whatever the epoch.

## Tests
- **`crates/cluster/src/leases.rs`:**
  - A restart gives remote leases back to their holders. Each is held under the same token, its reconcile lists nothing unknown and returns nothing, waiting keys go to the built-in worker, nothing is harvested again, and the commit counts once.
  - A restored holder that never comes back expires a TTL after the restart.
  - The epoch guard:
    - tokens restored from a later epoch (500, in a run started at 100) are followed by epoch 501;
    - no restore after a grant;
    - none for the built-in worker;
    - none at the last epoch.
  - The vet:
    - one holder that doesn't stand loses its leases;
    - a holder past its cap keeps them all, and gets no new key until it holds fewer;
    - each holder is judged once;
    - no loss is counted and no allowance is charged;
    - the vet runs once;
    - the returned keys go to any target.
  - A restored holder past its allowance that never comes back loses nothing and doesn't rest. Once it has listed its restored leases, they count toward its allowance: their expiry past it (cap 1, three leases) drops two as lost and the holder rests, as with live leases (`restored_leases_charge_their_holder_only_once_it_lists_them`).
  - A property test, `no_key_has_two_live_holders_across_restarts`. It runs random claims, commits, losses, fetched marks, silences, ticks, re-grants and restarts (into an earlier, the same or a later epoch). It checks that every live holder's lease is the coordinator's current one, that no key has two live holders, and that harvested = committed + lost + in flight.
    - A worker counts as holding a key from its grant until its own outcome, or until an expiry ends the lease. Expiry is the only takeover §19.8 allows.
    - With the old restart (everything to the built-in worker), it fails on its first restart with a held key. So do three of the unit tests above.
- **`crates/cluster/tests/transport.rs`:** in a restart with restored leases for a standing worker, a revoked one, a quarantined or purged one (the sink refuses it) and one the registry doesn't know, only the standing worker keeps its lease. The other three wait.
- **`crates/pipeline/tests/remote_intake.rs`:**
  - A real restart: the saved row carries its holder and token, and the lease is the holder's again.
  - The built-in worker holds none.
  - Another worker's record under that same token is late (it doesn't hold it) and refused while the key is in flight, and the holder keeps its lease.
  - The holder's result under its pre-restart token commits as current, not late.
  - The funnel reads harvested 1, stored 1, lost 0.
  - `RemoteSink::refuses_worker` follows the standing.
  - The earlier restart test now checks that the remote key is its holder's again, then ends that lease to reach the late-result path as before.
  - Each start takes a later epoch than the last: two starts in the same second, and a start after the floor was raised past the clock (it takes the floor plus one).
- **The chaos harness (`crawler-sim/tests/chaos/mod.rs`, from #1571):** at a coordinator restart, it records as ended (F1's fault log) only the leases the new run doesn't have current for the same holder and token, after the server's start and its vet. Before this change it recorded every held lease, and its cross-check failed seed 0x1. The F1 allowance stays, for the expiry half, until part b.
  - **The evidence:** the smoke set's `F1_ENDED_LEASE` total was 6 in each run on main (#1571's record). With this change it's 0 in each of 5 runs: every F1 case the smoke set showed came from a restart. The long seeds weren't run; the expiry half's cases, if any show there, stay under the allowance until part b.
- **`crates/store`:**
  - The migration on a V24 row: no holder, the holder must be a worker id.
  - A round trip with and without a holder, including a token with the top bit set.
  - A row with one of the two loads with none.
  - The snapshot plan knows V25.
- **Mutation checks:**
  - With the epoch guard off, the epoch test fails.
  - With the old restart, the property test and three unit tests fail.

## Known limits
- **Crash restarts** (M8-CHAOS-2): the queue is saved periodically. After a crash, a holder may have committed or lost a key since the last save. Its restored lease is then current for a key already terminal or stored, until the holder's reconcile, a store check or the TTL ends it. Clean restarts save and flush, so this only applies after a crash.
- **The cluster off across the restart:** a run that doesn't allow remote workers restores every saved key to the built-in worker at once, as before. One that allows them but whose cluster server isn't built (turned off since, or failing to start) has nothing vetted: the restored keys wait one lease TTL, then expire and go to the built-in worker (WK-1), instead of going to it at once.
- **A lease that expired while its worker was cut off** isn't covered here: its worker still learns nothing at reconnect. That's X-cluster-reconcile-keys-b.

## Owns beyond the step-0 list (the runner confirmed each)
- The binary's wrapping sink in `lodestar/src/cluster/serve.rs` forwards `refuses_worker`. Without it the vet never saw a quarantine or purge (the first fresh review).
- The binary's chaos scenario `workers_reconnect_after_a_coordinator_restart` (`lodestar/tests/cluster_chaos/scenarios.rs`) now expects the held keys stored by their holder, with nothing stale and no fetch by the coordinator. It asserted F1's behaviour before.
- The chaos harness's restart in `crawler-sim/tests/chaos/mod.rs`, as above.
- Every other `QueuedKey` literal gains `held: None`: mechanical, in `sources/src/pool.rs`, one test literal in `pipeline/src/writer.rs`, and tests, including `api/tests/purge_audit.rs` and `api/tests/support/purge.rs` after #1576.
- The v4 rollback test in `store/tests/swarm.rs` drops the two new columns, and the snapshot plan in `store/src/snapshots.rs` names V25.
- Each `InboundSink` in the tests implements `refuses_worker`, now required.
