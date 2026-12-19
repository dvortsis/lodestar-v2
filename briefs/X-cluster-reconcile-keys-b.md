# X-cluster-reconcile-keys-b: the expiry half of F1

Runner brief, 2026-12-19. Slot 4. Opus. Core cluster correctness work.

Part a (#1577, `docs/decisions/2026-12-19-X-cluster-reconcile-keys.md`) fixed the restart half of F1 from M8-CHAOS-1 (#1571). This slice is the expiry half, as part a's "Known limits" names it: **a lease that expired while its worker was cut off.** Its worker learns nothing at reconnect and can go on fetching a key the coordinator has since granted to someone else.

- **Runner's ruling (step 0 of part a):** the coordinator tells a reconnecting worker which of its listed leases ended, with `ToWorker::Ended` at protocol minor 4. The message is bounded: say the cap and what happens past it (more messages, or a fall-back the worker handles safely).
- **Goal:** across a cut-off longer than the lease TTL, a key has at most one live holder. The worker stops fetching an ended lease before its results could count. Exactly-once, fencing (§19.8) and the funnel invariant (`harvested = Σ terminal + in flight`) hold.
- **Compatibility:** a worker at minor 3 or below never receives `Ended`. Say what the coordinator does for it (fencing already rejects its late results; state the counting) and test it.
- **Remove the chaos harness's F1 allowance** in `crates/crawler-sim/tests/chaos/**`. Run the smoke set (5 runs) and at least the long seeds that part a didn't run, with `F1_ENDED_LEASE` at 0. If a long seed still shows F1, stop and report it before you change anything else.
- **Owns (the runner confirms at step 0):** `crates/cluster/**` (coordinator, protocol, worker side of reconcile), the worker client if it lives elsewhere (name it), `crates/crawler-sim/tests/chaos/**`, the binary's cluster chaos scenarios if they assert the old behaviour, `docs/decisions/<date>-X-cluster-reconcile-keys-b.md`, and the protocol section of the docs that lists message minors (name it).
- **Step 0:** reply with the root cause in code, the message shape and cap, the compatibility path, the owns, the test plan (a cluster unit test, a property that no key has two live holders across a cut-off past TTL, the harness runs) and the size. Write no code before the ruling.
- Follow `.claude/skills/steward/SKILL.md`. Send `ready-local` before the first push. The runner merges.
