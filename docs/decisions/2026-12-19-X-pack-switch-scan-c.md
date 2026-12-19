# X-pack-switch-scan-c decisions

Part two of the library scan a pack change runs (§20.6): the conditions from #1569's reviews, and the exact check a scan runs. Filtering behaves as with #1569 merged: every change puts the re-judge of every stored torrent due. The scan, the heavy-job permit, the writer's part and the change that stops a strengthening change from putting the re-judge due follow in X-pack-switch-scan-d. Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns, by the runner's grants: `crates/store/src/pack_scan.rs`; the scan generation's lines beside `LISTS_GEN_KEY` in a rollback (`crates/store/src/snapshots.rs`); the pack fingerprint's documentation and a guard test in `crates/filter/src/engine.rs`; the pack prefilter (`crates/filter/src/packs/prefilter.rs`) and its tests; and this file.

## A change that makes the packs hold more moves the core epoch
- **`pack_scan::note_strengthened` moves `CORE_EPOCH_KEY`, as well as counting the change** (`PACK_SCAN_DUE_KEY`). Writes and the scan's covered state both read it.
  - **Writes:** a write judged by an engine loaded ahead of the change is put aside until today's filter judges it. The writer's batch carries the judging engine's core epoch (`WriteBatch::core_epoch`, `note_core_written`), and the torrents a re-judge judges wait while it's behind (`Store::set_rejudged_by`). So once X-pack-switch-scan-d stops such a change from putting the re-judge due, what's written while the change reaches the writer is judged by today's filter all the same.
  - **The covered state:** an engine loaded ahead of the change is never recorded as covering the library (below).
- **The lists epoch (`LISTS_EPOCH_KEY`) isn't moved for it** (runner, 2026-12-19). An engine takes the lists epoch only when its lists load (`lists::load`). A rule set's load that raised it would claim lists the engine hasn't loaded.
- **Here the core epoch moves by 2 for each such change:** once for the count, and once from the re-judge every change puts due. That's harmless: the epoch is only compared, never counted, and X-pack-switch-scan-d leaves one move per change.
- **Why the core epoch (runner, 2026-12-19):** it reuses the path that already puts aside what an engine behind the store's filter judged, with no new state on the engine or the batch. Moving it doesn't put a re-judge due by itself: a pass under way records nothing for a batch read under an older epoch, and judges that one batch again from where it stands.

## What's covered (#1569, conditions C1 and C5)
- **`Store::seed_pack_scan_covered(covered, epoch)` takes the core epoch the seeding engine was loaded at** (`Engine::core_epoch`, read from `FilterState` before the rule set). It records `covered` only where all of these hold:
  - nothing is covered;
  - no scan is under way;
  - no re-judge of every stored torrent is recorded: `CORE_PASS_KEY` holds no value of any type;
  - the store's core epoch is `epoch`: an integer, or none for 0. A value of another type refuses. No change recorded through `note_strengthened`, and none that puts the re-judge due, came after the engine's load.

  The scan's own keys read a value of the wrong type as missing (below); the core's keys keep the seed closed whatever their type.

  Two cases are refused this way:
  - **(a) A later change.** A re-judge completes under engine E1, a pack is switched on, and the engine reloads to E2: E1's state isn't recorded.
  - **(b) A change during a re-judge.** With nothing covered, a pack is switched on while a re-judge is under way: when the pass completes, the state of the engine it began with isn't recorded.
- **The caller passes the core epoch its engine was loaded at; after a re-judge, the one the pass began with.** Under X-pack-switch-scan-d's rule that equals the epoch the pass finishes at, since any change during the pass moves it.
- **A core whose version moves records its re-judge (`CORE_PASS_KEY`) at its first batch.** The caller seeds only once it has put due any re-judge its build needs. The seed's documentation says what it checks.
- **The seed's guarantee covers the changes recorded through `note_strengthened` and those that put the re-judge due.** Two writers can switch a pack on, or change an applied version row, with neither: `Store::seed_pack_versions` (which the API's `seed_packs` also calls once the engine loads) and `Store::apply_pack_defaults`. X-pack-switch-scan-d has each of them, when it does either, take away what's covered and put the re-judge due (runner, 2026-12-19).
- **A strengthening change with nothing covered puts the re-judge of every stored torrent due** (runner, 2026-12-19). Every such change does so here. X-pack-switch-scan-d keeps it for this case when it drops the re-judge for the rest.

## A rollback (C2)
- **A rollback sets the scan's generation (`PACK_SCAN_GEN_KEY`) to one past the higher of the copy's and the live store's (saturating), as it does the floor lists' generation** (`LISTS_GEN_KEY`). The rollback puts the re-judge of every stored torrent due, which leaves no scan under way and nothing covered. A scanner of either store finds its generation isn't the store's at its next progress, records nothing, and stops.

## A value of the wrong type (C3)
- **A scan setting of the wrong type (`settings.value` is `ANY`) reads as missing:**
  - a generation, top or progress makes the scan start again from the first torrent;
  - its rules leave no scan under way, so the next comparison with what's covered starts one;
  - what's covered reads as nothing covered.
- **`Store::stop_pack_scan` puts the re-judge of every stored torrent due whatever the scan's state reads as.** It returns whether the scan under way was the one named.

## The classifier's version (C4)
- **A new classifier version (`CLASSIFY_VERSION`) changes what pack rules read, and doesn't put the re-judge of every stored torrent due by itself.** The core version (`CORE_VERSION`) isn't moved with it (runner, 2026-12-19): that would re-judge every library at each classifier release.
- **A reviewer decides at each classifier bump whether the core version moves, so the library is judged again.** `a_classifier_change_is_decided_for_the_core` pins both versions and fails until someone decides.
- `Engine::pack_fingerprint`'s documentation says this. This file corrects one line of `2026-12-19-X-pack-switch-scan-b.md`: the classifier's version is not among the changes that put the re-judge due.

## The exact check a scan runs
- **`packs::prefilter::scan_matches(engine, name, files, other, not_junk, rules)` says whether any of `rules` may match a stored torrent as the engine applies its versions.**
  - It classifies the torrent as the re-judge of every stored torrent does, with your Not junk correction.
  - It reads each rule's applied versions (`PackVersions::applied_action`) on the torrent as it is, on each of its other readings, and on its Adult reading.
  - It reads no Neutralize entries and no exceptions, which only take matches away.
  - A torrent too large to read again in another reading counts as a match.
- **A scan runs it where the prefilter lets a rule through,** so only what may match is put aside. A scan for a pack whose rules the prefilter barely narrows (FK-1, UC-3) puts aside what the rules match, not every torrent the prefilter lets through.

## Tests
- `crates/store/src/pack_scan.rs`:
  - `a_state_no_one_judged_is_never_covered`: cases (a) and (b);
  - `a_change_that_makes_the_packs_hold_more_moves_the_core_epoch`: it moves the core epoch and puts no re-judge due by itself; a write judged ahead of it is put aside; an engine loaded ahead of it keeps what it put aside waiting, and one that reloads takes the new epoch and serves it;
  - `a_value_of_the_wrong_type_reads_as_missing`;
  - `a_stopped_scan_puts_the_re_judge_due`: for another generation too;
  - `covered_is_seeded_only_with_nothing_due`: an engine loaded ahead of a change;
  - `the_core_keys_keep_the_seed_closed`: a re-judge recorded as text, and a core epoch that isn't an integer.
- `crates/store/src/snapshots.rs`: `a_rollback_moves_the_scan_generation_past_both`.
- `crates/filter/src/engine.rs`: `a_classifier_change_is_decided_for_the_core`.
- `crates/filter/src/packs/prefilter/tests.rs`:
  - `the_exact_check_finds_every_match_inside_the_gate`: a property test. Wherever a rule as this build ships it matches a generated torrent, in any reading or as Adult, the exact check says yes; wherever it says yes, the prefilter lets the rule through;
  - `the_exact_check_reads_every_reading_and_not_junk`.
- Each change here was checked by undoing it: a named test fails without it.
