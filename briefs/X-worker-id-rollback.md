# X-worker-id-rollback: worker ids stay unique across a restore

A store rolled back to a snapshot takes the snapshot's `cluster.next_worker`, and a copy with no cluster set up gets `next_worker = 1` when `Coordinator::create` first runs. Ids issued after the snapshot can then be issued again. Certificates issued after the snapshot aren't in the restored records, so they're refused; the effect is on what's keyed by worker id outside the store (metrics labels, logs, a worker's own state). X-sec-PURGE-H6-H9 (#1579) already raises the copy's next worker id past every purged worker's when the copy holds one.

- **Branch:** `slice/X-worker-id-rollback` from the latest `main`. PR title `X-worker-id-rollback: Keep worker ids unique across a restore`.
- **Model:** Opus (store and cluster state). A fresh Opus reviewer before ready.
- **Goal:** after any restore (`lodestar rollback`, the update rollback on every platform, the snapshot restore paths), no worker id the live store had issued is issued again. This holds whether or not the copy holds cluster rows.
- **Likely shape (confirm at step 0):** the restore carries the live store's highest issued id into the copy (`purges::carry` or beside it), as an integer settings key outside `cluster.*` (the cluster CA reads every `cluster.*` setting as text). `Coordinator::create` and `spend_token` start at or past it. No migration.
- **Owns (the runner confirms at step 0):** `crates/store/src/snapshots/purges.rs` (the carry), `crates/cluster/src/coordinator.rs` (create and spend_token's floor), their tests, and `docs/decisions/<date>-X-worker-id-rollback.md`. Name the exact files at step 0.
- **Tests:** restores to a copy with and without cluster rows, then redeem a join token; the id is past every id the live store issued. Include a mutation note.
- **Step 0:** reply with a plan: the approach, keys, owns, test plan and size. Write no code before the ruling.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.
