# X-cluster-funnel-commit decisions (#1575)

A row the writer commits is counted as Stored exactly once, even when its lease expired between the writer taking the result and the commit ending the lease. This fixes finding F2 of M8-CHAOS-1 (#1571). The runner approved the plan at step 0 (2026-12-19Z), narrowed as below.

## The finding
- **Steps:** a worker's batch is accepted (the coordinator marks the lease fetched). The writer takes the result while the lease is current (`commit_all`'s fencing check). Before the commit ends the lease, the coordinator's tick expires it under the fetched-lease rule (X-wk-fetched-lease: no commit a TTL after the mark). The key then waits for a re-grant, or is re-granted.
- **The symptom:** the commit's lease release under the old token found nothing, and the writer counts Stored only when it ends a lease. So the stored row was counted nowhere, and the key stayed in flight. The queue of keys waiting for a re-grant isn't saved across a restart, so a coordinator restart dropped the key: harvested N, stored N−1, lost 0, in flight 0, and `harvested = Σ terminal + in flight` (§19.8, §10.17) was broken for good.
- **Without a restart,** the funnel usually healed later: the re-grant's holder fetched the key again, and its commit counted Stored as an existing row. That was a refetch of a stored row, and still wrong if the re-grant was lost.

## What the code does
- **The authority remembers accepted leases.** While a key is still in flight, `LeaseTable` remembers each lease of it that ended without an outcome while carrying the fetched mark (`accepted`, filled in `end_all`, the path an expiry and an eviction take).
  - **What:** each such lease as it ended (holder, token, cohort, source).
  - **How many:** at most four per key (`ACCEPTED_HOPS`), the newest kept, and at most 65,536 keys (`ACCEPTED_KEYS`); past that, a lease isn't remembered and its commit counts as late, as before.
  - **Forgotten:** when the key reaches a terminal state (a commit, a loss, or a drop from the waiting queue), and when the key is granted afresh as a new harvest. A re-grant's store check finding the row stored (`report` with no loss) ends the re-grant but keeps the memory: the accepted batch's commit is what stored it, and counts it (fresh review: the check runs beside the writer, so it can land between the store commit and the lease release).
- **A remote worker's commit under such a lease's token settles the key** (`AuthorityState::settle`, from `commit`). The built-in worker's commit path (`release`, by token alone) settles nothing: the built-in worker's leases are never marked fetched, so a stale token there could only be another worker's (fresh review).
  - **What ends:** whatever stands for the key now, once. That's the key waiting for a re-grant (taken out of the queue) or its re-grant's lease (ended; that holder's later commit or loss is stale, as any stale report is).
  - **What comes back:** the lease, for the funnel. It's credited to the worker that fetched it and carries its token, cohort and source. The key is remembered as committed, as any commit is.
  - **Nothing left:** if nothing stands for the key any more, a re-grant's store check found it stored (the only way the memory outlives the key's flight), and the commit counts it with the remembered lease.
- **Fencing stays as §19.8 writes it (runner's narrowing).** An entry goes into `accepted` only for a lease that ended while carrying the fetched mark. The mark is set when the holder reports its result `Fetched`, after intake accepted the batch under the then-current token; an accepted batch isn't marked until that report lands. So the commit settles a batch intake accepted under a then-current token; a stale token is never what makes a result count.
  - **Nothing is recorded for:** a lease that ended silent, with no accepted results. Its holder's late results stay on the late path, as before.
  - **A stale commit settles nothing when** the token was never issued for the key, the token is another worker's, or the commit is for another key.
- **The writer** is unchanged apart from a test-only hook between a batch's store commit and its lease releases (`before_leases`). Its fencing check before the commit stays: a result whose lease is already gone when the writer takes it is still dropped.
- **X-wk-fetched-lease** is refined, not reversed: a fetched lease still expires a TTL after its mark, and the key still waits for a re-grant. Only the expired lease's own accepted batch may still commit, once.

## Tests
- **In `crates/cluster/src/leases.rs`:**
  - (a) An accepted batch commits after its lease expired: the key leaves flight once, credited to its fetcher with its cohort and source, and a second commit or a loss is stale.
  - (b) It commits after the key was re-granted to B: B's lease ends, B holds nothing, `outstanding` is 0, B's later commit and report are stale, and nothing is counted twice.
  - (c) Two hops (A, then B, whose batch was accepted too, then C): A's commit settles it, and B's is stale afterwards.
  - (d) Fencing: a guessed token, another worker's, or another key's settles nothing.
  - (e) The key was lost after the expiry: the commit counts nothing.
  - (f) The built-in worker's commit path, by token alone, settles nothing; the fetching worker's own commit still does.
  - A re-grant's store check finds the row stored before the commit ends its lease: the commit still counts the key, once.
  - `crates/pipeline/tests/lease_authority.rs` (a late commit under an expired token, through the built-in worker's path, is refused) passes unchanged.
  - A silent lease that expired settles nothing (the narrowing).
  - The memory is capped and forgotten on a fresh harvest.
  - Forgotten on every terminal state, so a later accepted commit counts nothing more: a built-in worker's loss of the re-grant, a drop past the holder's allowance, a drop past the waiting queue's cap (`MAX_PENDING`), the re-grant's holder committing it, and the built-in worker releasing it.
  - Past `ACCEPTED_KEYS` keys, a new key's accepted lease isn't recorded; a key already remembered still records its next hop.
  - The fetched-lease test's old assertion (the expired lease's commit is stale) now reads: it commits once, then it's stale.
  - **Mutation checks:** with settling off, (a), (b), (c) and the fetched-lease test fail. Recording leases that ended silent fails the silent-lease test, the cap test and an older fetched-lease test. Forgetting on a stored report fails the store-check test. Not forgetting in `lost`, in the allowance drop, in the queue-cap drop, on the holder's commit, or in `release`, and dropping the key cap, each fails its own test above (fresh review).
- **In `crates/pipeline/src/writer.rs`:** `a_commit_after_its_fetched_lease_expired_counts_stored_once`. The expiry lands between the store commit and the lease release. The funnel balances (harvested 1, stored 1, out of flight), and a second delivery counts nothing more. With settling off it fails.
- **The chaos harness:** smoke seed 0x8 runs without the "accepted results to commit" wait once #1571 merges, in a follow-up commit (runner's ordering).

## Known limits
- **A stored row can still be counted as lost.** A key's accepted batch may commit after the key left flight with a loss: dropped from the waiting queue past its holder's allowance or the queue's cap, refused by the built-in worker's floor (`Blocked`), or found held by a re-grant's store check. The funnel balances (the key is counted once, as lost), but the row it counts as lost is stored.
- **More than four expiries:** a key expired and re-granted more than four times forgets its oldest accepted lease. That lease's commit then counts as late, as before this change.
- **A lease ended unmarked mid-write:** the memory needs the `Fetched` mark, which follows `Accepted` by a round trip to the worker. A lease that an `evict` or a `reconcile` ends in that window, while its batch is mid-write, isn't remembered, and its commit loses its Stored count as in F2. This matches the step-0 ruling (only marked leases are remembered).
- **Dead entries count against the cap.** An entry for a fetched-expired key whose results the writer fenced out stays until the key reaches a terminal state or is granted afresh; in a writer stall there can be many. They count against `ACCEPTED_KEYS`. A full cap only stops recording new keys: nothing is evicted and nothing is counted twice; a commit under an unrecorded lease counts as late, as before this change. Pruning by age would need each entry's end time, which `end_all` isn't given on every path, so it's left out.
