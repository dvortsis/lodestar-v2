# X-cluster-funnel-commit decisions

A row the writer commits is counted as Stored exactly once, even when its lease expired between the writer taking the result and the commit ending the lease. This fixes finding F2 of M8-CHAOS-1 (#1571). The runner approved the plan at step 0 (2026-12-19Z), narrowed as below.

## The finding
- **Steps:** a worker's batch is accepted (the coordinator marks the lease fetched). The writer takes the result while the lease is current (`commit_all`'s fencing check). Before the commit ends the lease, the coordinator's tick expires it under the fetched-lease rule (X-wk-fetched-lease: no commit a TTL after the mark). The key then waits for a re-grant, or is re-granted.
- **The symptom:** the commit's lease release under the old token found nothing, and the writer counts Stored only when it ends a lease. So the stored row was counted nowhere, and the key stayed in flight. The queue of keys waiting for a re-grant isn't saved across a restart, so a coordinator restart dropped the key: harvested N, stored N−1, lost 0, in flight 0, and `harvested = Σ terminal + in flight` (§19.8, §10.17) was broken for good.
- **Without a restart,** the funnel usually healed later: the re-grant's holder fetched the key again, and its commit counted Stored as an existing row. That was a refetch of a stored row, and still wrong if the re-grant was lost.

## What the code does
- **The authority remembers accepted leases.** While a key is still in flight, `LeaseTable` remembers each lease of it that ended without an outcome while carrying the fetched mark (`accepted`, filled in `end_all`, the path an expiry and an eviction take).
  - **Who:** the holder and token of each such lease.
  - **How many:** at most four per key (`ACCEPTED_HOPS`), the newest kept.
  - **Forgotten:** when the key reaches a terminal state (a commit, a loss, a report, or a drop from the waiting queue), and when the key is granted afresh as a new harvest.
- **A commit under such a lease's token settles the key** (`AuthorityState::settle`, from `release` and `commit`).
  - **What ends:** whatever stands for the key now, once. That's the key waiting for a re-grant (taken out of the queue) or its re-grant's lease (ended; that holder's later commit or loss is stale, as any stale report is).
  - **What comes back:** the lease, for the funnel. It's credited to the worker that fetched it and carries its token, cohort and source. The key is remembered as committed, as any commit is.
  - **Nothing left:** if nothing stands for the key any more (it ended some other way meanwhile), nothing is counted, and the memory goes.
- **Fencing stays as §19.8 writes it (runner's narrowing).** An entry goes into `accepted` only for a lease that ended while carrying the fetched mark: intake had accepted its holder's results while its token was current. So the commit settles a batch intake accepted under a then-current token; a stale token is never what makes a result count.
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
  - (f) The built-in worker's commit, by token alone, settles the same way.
  - A silent lease that expired settles nothing (the narrowing).
  - The memory is capped and forgotten on a fresh harvest.
  - The fetched-lease test's old assertion (the expired lease's commit is stale) now reads: it commits once, then it's stale.
  - **Mutation checks:** with settling off, (a), (b), (c), (f) and the fetched-lease test fail. Recording leases that ended silent fails the silent-lease test, the cap test and an older fetched-lease test.
- **In `crates/pipeline/src/writer.rs`:** `a_commit_after_its_fetched_lease_expired_counts_stored_once`. The expiry lands between the store commit and the lease release. The funnel balances (harvested 1, stored 1, out of flight), and a second delivery counts nothing more. With settling off it fails.
- **The chaos harness:** smoke seed 0x8 runs without the "accepted results to commit" wait once #1571 merges, in a follow-up commit (runner's ordering).

## Known limits
- **More than four expiries:** a key expired and re-granted more than four times forgets its oldest accepted lease. That lease's commit then counts as late, as before this change.
