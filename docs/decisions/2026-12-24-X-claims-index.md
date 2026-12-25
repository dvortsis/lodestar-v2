# X-claims-index decisions

Reports are applied to claims through an index. The runner approved the plan by message (2026-12-24Z).

- **The store keeps the payload signature of each file list a claim gives,** in a table of its own, `claim_sigs`, by signature (V28, `crates/store/src/claim_sigs.rs`).
- **Triggers on `torrent_claims` keep it,** through the SQL function `claim_sig`, which every store connection has, as V26 does with `pair_k`. So every statement that writes or deletes claims is covered.
- **A report or confirmation puts aside, in its own transaction, the torrents with a matching claim,** beside those that match by their own files and under the same bound (`MAX_ASIDE`). Past it, the core gate is set.
- **A torrent put aside is served again once its claims and its own details are judged,** whatever put it aside (`judge_pending`).
- **A claim that doesn't decode is in every answer,** as whether a key matches it isn't known. Its torrent is put aside, and the claim is taken off when it's judged.
- **The scan for a new key asks the table** once it's filled, and reads every claim until then.
- **The migration only makes the table and the triggers.** The writer fills it with the claims stored before: it reads a batch of them (at most about 6 MB in memory), sorts them, and writes them a few at a time, neighbours in the table together. The place it has reached moves when a whole batch is written, so a restart reads that batch again. Until it's done, a lookup answers nothing, and the scan finds the claims a report matches.
- **The fill gives way to everything that judges.** A step takes fewer claims after a long one, so a slow disk doesn't keep the writer's other work waiting. Nothing shows it in the app: it changes no answer.
- **A claim changed while its batch waits may leave its former row.** That only has one torrent too many judged.
- **What it costs,** measured on 4 cores: 37 to 49 µs for each claim written and about 20 bytes for each kept (198 MB at 10 million). The fill takes 19 s for a million claims on an SSD and about 5 minutes on an imitated hard disk, with no step over the 250 ms bound but for the machine's own stalls.
- **Another way of computing signatures** raises `WAY`: the table is emptied and filled again.
- **An older build refuses the store.** A rollback restores the copy from before the update, as for V27.
- **Owns:** `crates/store/src/claim_sigs.rs`, V28 in `crates/store/src/schema.rs`, `keys_added` in `crates/store/src/filter.rs`, the fill in `crates/pipeline/src/writer.rs`, `judge_pending` in `crates/pipeline/src/core_rejudge.rs`, `crates/pipeline/src/key_scan.rs`, their tests, this file.
