# X-flake-lease-ttl decisions

The lease snapshot test no longer depends on how long a step takes. The runner decided the scope by message.

## Calls

- **`a_lease_reads_its_snapshot_across_a_swap_and_the_old_index_waits_for_it` runs with a 10-minute lease TTL**, so no pause between its page reads, on any runner, comes near it. It used a 1.5 s TTL that the reader had to keep touching. A step slower than that on a loaded Windows runner expired the lease mid-scroll (`LeaseExpired`).
- **The lease ends by eviction, not by the clock.** The test allows one lease per client. Once the scroll is done, the client's next lease takes the old one's place, and the test waits, by condition, for the retired index's folder to be deleted.
- **Expiry keeps its own test,** `expired_leases_are_swept_without_another_search`, unchanged.
- **Production lease behaviour is unchanged:** only the test's configuration and steps changed.

## Tests

- With a 2 s pause injected between two page reads (local only), the old version fails with `LeaseExpired` and the new one passes.
- The new test passed 15 runs out of 15 locally.
