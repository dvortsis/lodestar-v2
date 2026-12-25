# X-claims-index decisions

Reports are applied to claims through an index. The runner approved the plan by message (2026-12-24Z).

- **The store keeps the payload signature of each file list a claim gives,** in a table of its own, `claim_sigs`, by signature (V28, `crates/store/src/claim_sigs.rs`).
- **Triggers on `torrent_claims` keep it,** through the SQL function `claim_sig`, which every store connection has, as V26 does with `pair_k`. So every statement that writes or deletes claims is covered.
- **A report or confirmation puts aside, in its own transaction, the torrents with a matching claim,** beside those that match by their own files and under the same bound (`MAX_ASIDE`). Past it, the core gate is set.
- **A torrent put aside is served again once its claims and its own details are judged,** whatever put it aside (`judge_pending`). Both have one time a batch. The re-judge of every stored torrent looks at a torrent's own details alone, so it holds or marks one that waits, and leaves it waiting.
- **A claim that doesn't decode is in every answer,** as whether a key matches it isn't known. Its torrent is put aside, and the claim is taken off when it's judged.
- **The scan for a new key asks the table** once it's filled, a few keys at a time: once the step's 250 ms are up, the rest wait for the next step. Before the table is filled it reads every claim.
- **The migration only makes the table and the triggers.** The writer fills it with the claims stored before: it reads a batch of them (at most about 6 MB in memory), sorts them, and writes them a few at a time, neighbours in the table together. The place it has reached moves when a whole batch is written, so a restart reads that batch again. Until it's done, a lookup answers nothing, and the scan finds the claims a report matches.
- **The fill gives way to everything that judges.** A step takes fewer claims after a long one, so a slow disk doesn't keep the writer's other work waiting. Nothing shows it in the app: it changes no answer.
- **The fill writes a row only when the claim is still there and still gives that signature,** so the table has exactly what the claims give, also when a source is purged meanwhile.
- **A step of a source's purge takes no more claims or torrents after 125 ms,** as each has its signature worked out once more. The commit comes on top.
- **What it costs,** measured on 4 cores:
  - **A claim written:** 29 to 56 µs more with 5 to 40 files. A claim with 10,000 files takes about 3 ms more for each write or delete.
  - **Disk:** about 20 bytes for each claim kept (198 MB at 10 million).
  - **The fill:** 41 s for a million claims on an SSD, no step over 60 ms. On an imitated hard disk it takes 3.6 minutes when the system can keep 256 MB of the file in memory, no step over 160 ms. With none kept, each claim is read from the disk again, and a million take well over an hour. A library of tens of millions then takes days, with the disk busy, and reports go on using the scan of every claim until the fill is done.
  - **A cheaper fill, if that's needed later:** write a batch unchecked, then check it once, in the order of the claims, before the place moves.
  - **A purge's step:** at most 220 ms, for claims with 5, 40 or 10,000 files.
- **Another way of computing signatures** raises `WAY`: the table is emptied and filled again.
- **An older build refuses the store.** A rollback restores the copy from before the update, as for V27.
- **Owns:** `crates/store/src/claim_sigs.rs`, V28 in `crates/store/src/schema.rs`, `keys_added` in `crates/store/src/filter.rs`, the fill in `crates/pipeline/src/writer.rs`, `judge_pending` in `crates/pipeline/src/core_rejudge.rs`, `set_marks_rejudged` in `crates/store/src/lib.rs`, the time of a purge's step in `crates/store/src/unverified.rs`, `crates/pipeline/src/key_scan.rs`, their tests, this file.
