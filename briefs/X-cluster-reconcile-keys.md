# X-cluster-reconcile-keys: a restarted coordinator's reconcile names the keys it took over

Fix slice for finding **F1** from M8-CHAOS-1 (PR #1571, its decisions file): a double fetch after a clean coordinator restart. Public finding, not held. Core cluster correctness work: Opus.

- **Branch:** `slice/X-cluster-reconcile-keys` from the latest `main` (after #1575, merged as ef0b0225). PR title `X-cluster-reconcile-keys: <title>`.
- **What happens:**
  1. A clean coordinator restart restores the leases it had issued, but hands them to the built-in worker.
  2. The remote worker's reconcile gets `Done{unknown: n}`, with no keys.
  3. So the remote keeps fetching under its pre-restart tokens, while the built-in worker fetches the same keys: a double fetch.
- **Runner's ruling (M8-CHAOS-1):** this is a finding against §19.8. Restarts are named; a takeover is not an expiry. The chaos checker carries a named allowance for F1 until this fix lands, and this slice removes that allowance.
- **Goal:** after a clean coordinator restart, a key is fetched by at most one holder at a time. A remote's reconcile learns exactly which of its leases are no longer its, and stops fetching them before anyone else starts. Exactly-once and fencing (§19.8) hold, and the funnel invariant (`harvested = Σ terminal + in flight`) holds.
- **Owns (the runner confirms at step 0):**
  - the coordinator's restore and reconcile in `crates/cluster/**`, with the worker side of reconcile if it lives elsewhere (name it);
  - the protocol message, if the answer has to carry keys (say whether this is a wire change and how old workers behave);
  - the chaos harness's F1 allowance in `crates/crawler-sim/tests/chaos/**`;
  - `docs/decisions/<date>-X-cluster-reconcile-keys.md`.
- **Also in this slice, once #1571 merges:** remove the harness's "accepted results to commit" wait (the follow-up #1575's decisions file names), so smoke seed 0x8 runs without it. If #1571 hasn't merged by your push, say so and it rides the next PR that touches the harness.
- **Depends on:** #1571 (M8-CHAOS-1) for the harness allowance. Step 0 and the cluster fix can start before then.
- **Step 0:** reply to the runner with:
  - the root cause in code;
  - the fix, including whether restored leases stay with their remote holder, or are revoked by key in the reconcile answer;
  - any wire change and its compatibility;
  - owns;
  - the test plan: a cluster unit test, the harness seed(s) that hit F1 with the allowance removed, and a property that no key has two live holders across a restart;
  - the size.

  Write no code before the ruling.
- Follow `.claude/skills/steward/SKILL.md`. Send `ready-local` before the first push. The runner merges.
