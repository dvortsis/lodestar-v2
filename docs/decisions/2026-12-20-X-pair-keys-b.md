# X-pair-keys-b decisions (#1601)

A snapshot and a rollback's copy keep the pair records whose hashes they hold, list or store, and every record the live store doesn't hold, with the runner's rulings of 2026-12-20Z. It follows `docs/decisions/2026-12-19-X-pair-keys.md`.

- **Which snapshots:** those at V19 to V25, which hold the hybrid pair records in `swarm_pairs`: the hourly pass's snapshots and the `.pre-vN.db` migration snapshots. A snapshot below V19 holds no pairs; one at V26 or later holds them keyed. Neither is changed here.
- **The rule:** a `swarm_pairs` row stays when any of these holds.
  - **Either hash is in what the snapshot holds or lists** (`pairs::plain_reach`):
    - its `cs_hashes`, `tombstones` and `quarantine` hashes;
    - what any of its lists names: floor-marked or not, enabled or not, in force or a version held back;
    - the floor-marked lists' held-back removals (`floor.pending:` settings).

    The lists count whatever their state because one action in the snapshot's build, enabling a list or taking a held version, puts them in force. This keeps more rows than the enabled lists alone would.
  - **Either hash is one the snapshot stores** (`pairs::plain_stored`): a torrent under its v1 or truncated v2 hash, an unverified BitTorrent item, or an import candidate under either hash. A stored torrent's row holds its own hashes. Each is one indexed probe of the snapshot in SQL, so the stored hashes are never all read into memory. A build from V21 on records a hybrid's pair whenever it verifies the hybrid's info dict (`commit_live`; `pair_tests::only_a_dict_verified_here_records_a_pair`).
  - **The live store doesn't record the same pair.** A snapshot keeps a pair row the live store doesn't record, so a rollback to it reaches the partner through that row. Each candidate row is checked with one probe of the live store's keyed records (`pairs::partners`).

  Every other row is deleted. A rollback's copy also counts the live store's floor-marked lists, which the copy's lists hold after the carry (`carry_lists`); counting them too keeps the two sets from parting. `pairs::carry_to_copy` adds the live store's rows for the same helper's set, and for each hybrid torrent and import candidate the copy stores, computed when the carry runs. The carry probes the copy's rows that carry a v2 hash, since a pair records a hybrid's two hashes, as it reads them. The trim reads it once the rest of the pass is done, so a row added for a quarantine row the same pass then expires is deleted in that pass.
- **Where:** in `purge_one`, last in its write transaction, on what the snapshot holds and lists once the rest of the pass is done. That covers the hourly pass and a rollback's copy (`purge_for_restore`), after the holds and lists it takes. `purge_one` takes the live store's connection for the check (`purge_snapshots_at` passes the store's own, `purge_for_restore` the store it restores over). With no live store, the pass leaves the rows as they are.
- **The snapshot pass's own partner deletions** look the partners up in the live store (`Live::read`), so they don't use the snapshot's rows.
- **Look first:** a snapshot with no row to delete is left as it is (`pairs::any_plain_outside` stops at the first), so it isn't written and its modification time isn't touched.
- **In pages:** the rows are read `PLAIN_PAGE` (10,000) at a time in key order, and each page's rows to delete are deleted before the next page is read, so the pass holds one page of them at a time. The set of held and listed hashes is held in memory for the pass.
- **Opening:** through `open_rw`, as the pass opens every snapshot. A store without `swarm_pair_keys` has no key check, and the snapshot's rows are plain SQL; the pair functions run on the live store's connection only.
- **On disk:** the deletes run in the pass's write, which has `secure_delete` on, runs in WAL mode and ends with its checkpoint and `settle`, so the freed pages are zeroed and the snapshot ends as one file. `KeepTime` puts the snapshot's modification time back, which its expiry goes by.
- **When:** each such snapshot is trimmed on the first pass that finds a row to delete: the writer's first purge tick after a start, and each source purge's own pass.
- **Tests:**
  - `a_snapshot_keeps_the_pair_records_it_holds_lists_or_stores` (V19, V24 and V25): which rows are kept, including a disabled list's and those of a stored torrent, unverified item and import candidate, and of a hash stored only as a torrent's or a candidate's truncated v2 hash; a byte scan of the file for the dropped hashes; the modification time; and a second pass that changes nothing.
  - `a_snapshot_keeps_a_pair_record_the_live_store_doesnt_record`: with a live store whose records were dropped (`pair_key::reset`), and with one that never recorded the pair, the row stays, and the rollback's copy keeps it.
  - `a_later_hold_reaches_the_stored_partner_after_a_rollback`: a hold the restored build takes under one hash finds the stored other hash through the copy's row.
  - `a_plain_copy_takes_only_the_pairs_it_holds_lists_or_stores`: the carry adds the pair of a stored hybrid torrent.
  - `with_no_live_store_the_plain_records_stay`: `purge_one` with no live store changes nothing; with it, the row goes.
  - `a_trimmed_snapshot_restores_the_same_reach` (proptest, 64 cases). A rollback to a snapshot the pass trimmed, and to the same snapshot with the trim off (a test-only switch, `pairs::KEEP_PLAIN`, set back by a drop guard), restore the same things:
    - the torrents, holds, put-asides, unverified items and import candidates;
    - the partners of every hash the copy holds, stores (as a v1 or truncated v2 hash) or any of its lists names, read with the test's own SQL. Some of its stored rows hold the hash only as their truncated v2 hash.

    After the pass, the snapshot gives the same either way. Each store may record pairs the other doesn't. The switched-off run uses `carry_to_copy` with this helper's set, which counts every list's hashes. Three mutations fail it: a set without `quarantine`, a trim without the live-store check, and a trim without the stored check.
- **Cost:** `plain_trim_cost` (ignored; release build). Its setup is a V25 snapshot with 1,000,000 `swarm_pairs` rows, 50,000 tombstones (half under a pair's hash), a floor-marked list of 1,000,000 other hashes and 1,000,000 stored torrents under other hashes, and a live store recording the 1,000,000 pairs.
  - The first pass, which trims 975,000 rows, took 7.10 to 9.08 s over three runs.
  - The next pass took 185 to 314 ms.

  The trim runs within the pass's 30 s budget per snapshot (`claims::PASS_BUDGET`, `purges::PASS_BUDGET`), measured at these numbers.
