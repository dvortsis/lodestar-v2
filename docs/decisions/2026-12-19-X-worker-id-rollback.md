# X-worker-id-rollback decisions (#1582)

After any restore, no worker id the replaced store had issued is issued again, whether or not the restored copy's cluster is set up. Calls were made by message with the runner, and are flagged to the owner under §2.19.

Owns:
- `crates/store/src/snapshots/purges.rs` (`Records`, `carry`);
- one line of `crates/store/src/snapshots.rs` (`purge_one`'s `carry_records`), by the runner's grant;
- `crates/cluster/src/coordinator.rs` (`Coordinator::create`, `spend_token`, the module docs);
- their tests (`crates/cluster/tests/worker_id_restore.rs`, unit tests in `purges.rs`), and this file.

## Worker ids across a restore
- **The problem:** a restored store takes the snapshot's `cluster.next_worker`, and a copy with no cluster set up starts at 1 when the coordinator first runs. Ids issued after the snapshot could be issued again. Certificates issued after the snapshot aren't in the restored records, so they're refused. The risk is to what's keyed by worker id outside the store: metrics labels, logs and a worker's own state.
- **The floor is a setting, `workers.next_floor`,** an integer: the lowest worker id the cluster may issue next.
  - **Not under `cluster.`:** the coordinator reads every `cluster.` row as its own and refuses one it doesn't know.
  - **No key collides with it:** no code matches `workers.` as a bare prefix. The prefixes in use are `workers.prefs.`, `workers.label.`, `workers.standing.` and `workers.purged.`.
  - **No migration.** A build that predates the setting ignores it.
- **Every restore path carries it,** because each runs `snapshots::purge_for_restore`: `lodestar rollback`, the Unix update rollback, and the Windows portable and MSI rollbacks.
  - **The value is the highest of:** the store's `cluster.next_worker`, the store's own `workers.next_floor` (a restored store whose cluster never ran, restored again), and every purged worker's id plus one.
  - **The copy takes it as its floor,** and as its `cluster.next_worker` where its cluster is set up. Neither goes down.
  - **It's carried even when the copy needs nothing else,** as with a copy whose schema predates the filter tables.
  - **A copy's own floor that isn't stored as an integer** counts as its whole-number value (0 when it has none) and is written back as an integer, even when the store gives no floor, so the coordinator never refuses it.
- **The coordinator starts at or past the floor.**
  - **On creation:** a new cluster's next id is the floor, or 1 when there is none.
  - **On each join:** a token is spent at the higher of `cluster.next_worker` and the floor, read in the same write transaction.
  - **Bad values are refused as corrupt:** a floor that isn't a whole number, or isn't a worker id (negative, or past `u32::MAX`), as a bad `cluster.next_worker` is.
- **Left out:**
  - **A copy with no `settings` table:** this build can't restore one at all, as every schema from V1 has the table.
  - **The one-release window:** an update rollback from the first build that carries the floor runs the previous binary, which ignores it. A copy with no cluster rows can then issue ids from 1 again; a copy with `cluster.next_worker` stays safe, as the restore raises that row.
  - **A restore whose store can't be read never runs,** as before this slice, so there's no floor to carry.
  - **A `lodestar backup` restored by hand** (its files copied over the store, by the backup's restore steps) doesn't go through `purge_for_restore`: no store remains to take a floor from.
  - **The hourly snapshot pass doesn't write the floor:** a snapshot only needs it when it's restored, and the restore carries the store's floor at that time.
- **Builds on X-sec-PURGE-H6-H9:** a restore raised the copy's next worker id past every purged worker's only where the copy held one. That rule is folded into the floor.
