# X-pack-switch-scan-d decisions

Part three of the library scan a pack change runs (§20.6). A change that makes the packs hold more, and nothing less, over a covered library puts no re-judge of every stored torrent due: a background scan puts aside what the change may hold, and today's filter judges it. Calls were made by message with the runner and are flagged to the owner under §2.19. The change of what puts the re-judge due is a §2.26 performance decision of the runner's.

Owns, by the runner's grants:
- `crates/pipeline/src/change_scan.rs` and its tests (new), with its line in `crates/pipeline/src/lib.rs`;
- the scan's wiring in `crates/pipeline/src/writer.rs`;
- the shared readers' helpers (`READ_ROWS`, `begin_read`, `end_read`) and `Read`'s fields made `pub(crate)` in `crates/pipeline/src/core_rejudge.rs` and `core_rejudge/parallel.rs`;
- the pack changes in `crates/store/src/rules.rs`, and `crates/store/src/pack_scan.rs`;
- this file.

## Which changes the scan covers
- **A change that makes the packs hold more, and nothing less, puts no re-judge of every stored torrent due when something is covered** (`pack_scan::note_strengthened`):
  - a pack, or one of its rules, switched on (`Store::set_pack_switch`);
  - a pack switched on with no applied version row changed (`Store::write_pack_versions`);
  - an override that doesn't weaken its rule, other than of SP-3 or SP-4 (`Store::set_pack_override_strengthening`).

  It moves the core epoch, so a write judged by an engine loaded ahead of it is put aside until today's filter judges it (`note_core_written`).
- **With nothing covered, such a change puts the re-judge due as well** (runner, 2026-12-19): no scan can tell what it holds.
- **Every other change puts the re-judge due, which takes away what's covered and any scan under way:**
  - a switch off;
  - a weakening override;
  - a mixed `write_pack_versions` (a switch with versions that change);
  - an accepted version;
  - exceptions;
  - your rules;
  - the core.
- **The two pack writers that wrote with neither also put the re-judge due** (runner, 2026-12-19): `Store::seed_pack_versions` and `Store::apply_pack_defaults`.
- **The re-judge of every stored torrent reads only the `torrents` table** (`ids_after`), and so does the scan. Unverified items aren't stored torrents and aren't judged by either. No part of the library keeps the re-judge for a strengthening change.

## What a scan reads for (`change_scan::look`)
- **On each engine reload the writer compares every pack rule's state (`change_scan::target`, from `Engine::pack_fingerprint`) with what's covered.**
  - The rules that are on and differ are scanned for (`Store::start_pack_scan`). A change while one is under way restarts it from the first torrent with both sets of rules, as a new generation.
  - With nothing covered and no re-judge due, what's covered is recorded from the loaded engine at its core epoch (`Store::seed_pack_scan_covered`): at the first start, and once a re-judge completes.
  - It looks only while no re-judge of every stored torrent is due or under way.
- **A change made while the writer is stopped is found the same way at the next start.** The state differs from the scan's target, so the scan starts again from the first torrent.

## How it reads (`change_scan::ChangeScan`, `Readers`)
- **Reader threads, one per spare core up to the core re-judge's (`MAX_READERS`), each on its own read-only connection.**
  - Each claims runs of `CHUNK` (1,024) ids up to the scan's top.
  - It reads them as the core re-judge's readers do: `read_row` in short read transactions (`READ_ROWS`, 25 ms), each ended before any torrent is judged.
- **Each torrent:**
  - goes through the pack prefilter (`Prefilter::new` with the judgment's own other readings);
  - for the rules the prefilter lets through, goes through the exact check (`scan_matches`, with your Not junk correction);
  - counts as a match if it won't read, or if its check panics.
- **A chunk whose reader fails is put aside whole.**
- **Only the writer writes.** In one transaction it writes what the chunks found (and the failed ranges) and how far the scan has read without a gap (`Store::pack_scan_progress`). It ends the scan once that reaches the top (`Store::finish_pack_scan`). A chunk read ahead of one not back yet waits for it.
- **On a store with no file to open again (in memory), the writer reads one chunk a turn on its own connection.**

## The core goes first (`HeavyPermit`)
- **While the core re-judge has a pass due or under way, no reader claims a chunk.** The writer sets this at each engine reload and after each re-judge batch.
- **The permit is checked before each claim, never inside a read group.** A reader finishes the chunk it holds and waits with no read transaction open.
- **The core re-judge never waits on the scan** (runner, 2026-12-19). The permit isn't on the pool's `yield_hook`, so no permit is ever withheld from the core's readers, and the pool's `LOST` is untouched.

## Falling back
- **The scan stops, and the re-judge of every stored torrent is put due in the same transaction (`Store::stop_pack_scan`), when:**
  - no reader opens within `OPEN_DEADLINE` (30 s), or every reader is gone;
  - `FAILURES_OFF` (3) chunks fail in a row; what they failed on is put aside first;
  - progress fails to write `FAILURES_OFF` times in a row. What it found is kept and written at the next turn until then.
- **A failure is logged as a store write failure.** No log event is added. The re-judge that stands for a stopped scan logs as it runs.

## Kept for later
- A generation that doesn't read as an integer starts again at 1 (#1573's review, P2). An earlier scan's reader keeps its own generation and records nothing.
- The exact check is held against the rules as this build ships them. An engine applying older versions (MW-2@1, FK-2@1) is a follow-up for the property tests.

## Tests
- **`crates/pipeline/src/change_scan/tests.rs`:**
  - **`the_scan_judges_as_the_re_judge`, the property test that gates this part.** Over 64 generated libraries of 200 torrents, with packs on and off and a random strengthening change (a pack switched on, or a drop override), the scan and the judgment of what it put aside leave every torrent's verdict as the re-judge of every stored torrent does: held or not, hidden, demoted, flagged, waiting.
    - `CHANGE_SCAN_CASES` with `the_scan_judges_as_the_re_judge_at_length` (ignored) runs more: 500 pass locally in a minute.
  - `every_match_is_put_aside_and_judged_and_nothing_else_is`: end to end with two readers. Every malware match is put aside and judged; no other torrent is put aside or judged, counted.
  - `a_second_change_mid_scan_starts_it_again`.
  - `a_reader_that_fails_puts_its_chunks_aside_and_the_re_judge_stands_for_the_scan`.
  - `readers_that_wont_open_stop_the_scan`.
  - `a_check_that_panics_counts_as_a_match`.
  - `a_scan_goes_on_after_a_stop_and_starts_again_for_a_change_made_while_down`.
  - `the_core_goes_first_and_the_scan_holds_no_read_while_it_waits`: a pass put due while chunks are in flight runs to its end, and a checkpoint that needs every reader out of the WAL completes.
  - `a_mixed_change_takes_the_re_judge_of_every_stored_torrent`.
  - `progress_never_passes_a_chunk_not_back`.
  - `the_permit_waits_for_the_core_and_lets_a_stop_through`.
- **`crates/pipeline/src/writer.rs`:** `the_writer_scans_for_a_pack_switched_on`.
- **`crates/store/src/pack_scan.rs`:**
  - `only_a_strengthening_change_over_a_covered_library_skips_the_re_judge`;
  - `seeding_the_pack_versions_puts_the_re_judge_due`;
  - `a_write_judged_ahead_of_a_pack_switched_on_is_put_aside`.
- **Mutation checks:** each of the following fails a named test:
  - putting every torrent aside (the narrowing);
  - putting none aside (the equivalence test catches it);
  - progress that passes a chunk not back yet;
  - the core epoch not moving;
  - the epoch guard on what's covered;
  - a strengthening change with nothing covered not putting the re-judge due;
  - the writer not looking again at a reload.
  One mutation passes, accepted as latency only (runner, 2026-12-19): taking out the writer's nudge to judge what a scan turn put aside. The flush tick sets the judgment of waiting torrents going again.
- **No fixed sleeps:** every wait polls a condition with a deadline of at least 10 s.
