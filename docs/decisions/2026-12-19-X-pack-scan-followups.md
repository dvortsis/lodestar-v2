# X-pack-scan-followups decisions

Two follow-ups to the pack-switch scan (#1566, #1569, #1573, #1578). The mechanism for a scan generation that doesn't read as an integer is the runner's refinement: it was agreed by message with the runner and is flagged to the owner under §2.19.

Owns:
- `crates/store/src/pack_scan.rs`;
- test code in `crates/pipeline/src/change_scan/tests.rs`, by the runner's grant;
- this file.

## A generation that doesn't read as an integer
- **The risk:** a scan's generation (`filter.pack_scan.gen`) stored as text, a real or a blob read as 0. The next scan then took 1, which a walker from an earlier scan could still hold. That walker's progress and finish could match the scan under way and record progress for torrents it never read.
- **Such a scan reports a generation no walker holds:** `i64::MIN`. Progress and finish never match it. Every reader of the generation outside the store (`crates/pipeline/src/change_scan` and the writer) only compares it or hands it back to the store. None shows it, does arithmetic on it or keeps it.
- **It starts again in the transaction that finds it.** A scan start, a progress write or a finish that reads such a generation restarts the scan from the first torrent, under a fresh generation, with the same rules and target.
  - Progress and finish then return false: the walker looks again and takes the fresh generation.
  - What the walker found is still put aside, as for any generation that isn't the one under way.
- **A fresh generation goes past every one handed out.**
  - **`filter.pack_scan.gen_high`** is the highest generation the store has handed out. It's an integer, raised in every transaction that writes the generation, and by every progress write or finish that reads one.
  - **The fresh generation is one past the higher of the two** wherever either reads. The generation only goes up, so it's the highest on a store from before the high was kept.
  - **It's 1 where neither is set:** no scan has started.
- **If neither reads, and one at least is set, the clock decides:** the fresh generation is this second × 2^31, plus one, saturating at the largest integer.
  - This covers a store from before the high whose generation doesn't read, and a store with both unreadable.
  - That's past every generation counted up from 1.
  - It's also past every earlier such fallback, as long as the clock has moved on since that one and fewer than 2^31 scans have started after it.
  - **At the largest integer the count stops,** so a later start would take the same generation again. Neither path gets there: the clock's product saturates only after about 2106, and counting there from 1 isn't possible in practice.
- **No migration:** it's a `settings` key. A build that predates it neither reads nor raises it. This build raises it at its first progress write or finish on a scan that build started, and its next start goes past the generation that build counted on to.
- **A rollback's restore isn't changed** (`snapshots::purge_for_restore`). It writes the copy's generation past both stores' readable ones, and doesn't carry or raise the high. Where the live store's generation doesn't read, the copy can then hand out a generation the live store did. No walker holds one by then: a restore runs only while Lodestar has the store closed (`lodestar rollback` locks it and refuses while any process has it open; the update rollbacks restore before the old version starts), so every walker has stopped. The copy's next fresh generation is past the higher of its own generation and high.

## Older rule versions in the property tests
- **The pack-scan property tests also run with MW-2 and FK-2 at version 1,** the versions an install has applied until it takes their narrowing.
  - With those rows, the engine applies version 1 of each.
  - **A change that makes either hold more,** handled by the scan, holds exactly what the re-judge at that version holds.
  - **Switched back before today's filter judges it,** the change releases what the scan put aside: every torrent's verdict is as it was before the change. Switching back holds less, so it puts the re-judge of every stored torrent due, and that's what releases it; the test checks the re-judge is put due.
- **The generated torrents reach the versions' difference.** Besides the general torrents, a fifth are music-production packs and a fifth short-episode seasons near the guards MW-2 and FK-2 took after version 1. A check over a fixed seed shows each rule alone at version 1 leaves some verdicts other than at the version this build ships.
  - The scan's own exact check reads every reading of a torrent, and under another one MW-2's current version can still match a guarded pack. So the difference shows in the judged verdicts, which is what the test compares.
- **The tests live in the pipeline's `change_scan` test module,** because the store's tests can't load an engine. They take a quarter of that module's case count (`CHANGE_SCAN_CASES`, 64 by default, so 16), with 200 torrents a case.
