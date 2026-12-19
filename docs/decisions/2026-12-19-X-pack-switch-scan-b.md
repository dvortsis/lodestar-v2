# X-pack-switch-scan-b decisions

Part one of the library scan a pack change runs (§20.6): what records a change that makes the packs hold more, the scan's state in the store, each pack rule's state as the loaded engine describes it, and the pack prefilter's inputs (#1566). The scan that reads the library and the writer's part follow in X-pack-switch-scan-c. Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns: `crates/store/src/pack_scan.rs` (with its line and re-exports in `crates/store/src/lib.rs`); `Store::set_pack_switch`, `Store::set_pack_override` and the switch in `Store::write_pack_versions` (`crates/store/src/rules.rs`); the `SetPackOverride` arm of `FiltersApi::apply` (`crates/api/src/filters.rs`); `Engine::pack_fingerprint` (`crates/filter/src/engine.rs`); the pack prefilter (`crates/filter/src/packs/prefilter.rs`) and its tests; `crates/api/tests/pack_scan_due.rs`; and this file.

## A change that makes the packs hold more
- **These changes are recorded as making the packs hold more, in their own transaction** (`pack_scan::note_strengthened`):
  - a pack, or one of its rules, switched on (`Store::set_pack_switch`, and `Store::write_pack_versions` with a switch, the path that records the versions of the rules it turns on);
  - an override that doesn't weaken its rule, set or taken out. The API decides this as it decides the password (`overrides::weakens`, `OverrideChange::weakening`), and calls `Store::set_pack_override_strengthening` for it. `Store::set_pack_override` records no scan and puts the re-judge of every stored torrent due, so a caller that doesn't say which way an override goes takes that path (runner, 2026-12-19).
- **What a change records:** `PACK_SCAN_DUE_KEY` counts it.
- **Torrents written while a change reaches the writer** are covered in X-pack-switch-scan-c, by moving `LISTS_EPOCH_KEY` with the change (runner, 2026-12-19). The engine takes that epoch when its lists load, so X-pack-switch-scan-c also has the rule set's load take it. Here, the re-judge of every stored torrent judges them.
- **The re-judge of every stored torrent is put due with each of these changes.** X-pack-switch-scan-c runs the scan for them and puts the re-judge due only for the rest (runner §2.26, 2026-12-19).
  - A change that weakens a rule, and one that both strengthens and weakens, put it due.
  - A pack switched off releases what it holds (`release_rules`).

## Each pack rule's state
- **`Engine::pack_fingerprint(rule)` describes what decides what a rule holds, as text.** It reads the loaded engine, not the stored rows:
  - whether the rule is on;
  - the versions that apply, and those not accepted;
  - the effect of your override: none, replace (with its action, and whether it has an `unless`), or at least an action.

  Two engines with the same text for a rule hold the same torrents with it. Rules with a different text from what the library was last covered under, and on, are the ones a scan reads for.

## The scan's state (`crates/store/src/pack_scan.rs`)
- **What's covered** (`PACK_SCAN_COVERED_KEY`): the rules' state the library was last scanned or judged under, as the caller's text. The store doesn't know the pack rules: rules are a bit set and states are text.
- **A scan under way** (`PackScan`):
  - its rules (`PACK_SCAN_RULES_KEY`, present only while one is under way);
  - its generation (`PACK_SCAN_GEN_KEY`, kept once it ends, so each scan has a new one);
  - the highest torrent id when it started (`PACK_SCAN_TOP_KEY`);
  - how far it has read (`PACK_SCAN_THROUGH_KEY`);
  - the state it covers once done (`PACK_SCAN_TARGET_KEY`).
- **Starting** (`Store::start_pack_scan(rules, target)`):
  - With none under way, a scan starts from the first torrent, up to the highest id stored.
  - With one under way that reads every rule asked for, it goes on from where it is, covering the new target.
  - Otherwise it starts again from the first torrent with both sets of rules, up to the highest id stored. Each start is a new generation.
- **Progress** (`Store::pack_scan_progress(generation, ids, ranges, through)`): in one transaction, it puts aside the torrents found, and every torrent in the given id ranges (`hide_ids`: `LIST_PENDING`, a `list_pending` row and a re-index). It records the progress only for the generation under way, and never backwards. What another generation found is put aside all the same.
- **Done** (`Store::finish_pack_scan`): once a scan has read up to its top, its target becomes what's covered, in the same transaction.
- **A scan that can't go on** (`Store::stop_pack_scan`): it ends, and the re-judge of every stored torrent is put due in the same transaction (`core_due_from_start`), so what the scan would have put aside is judged (runner, 2026-12-19). Its target becomes what's covered: the re-judge judges under it or a later state.
- **The first start** (`Store::seed_pack_scan_covered`): what's covered is recorded from the loaded engine with no scan, only where none is recorded, no scan is under way and no re-judge of every stored torrent is due. Where a re-judge is due, it's recorded once that pass completes, from the engine loaded then (runner, 2026-12-19).

## The pack prefilter's inputs (#1566)
- **`Prefilter::new` takes the torrent's other readings (`&Other`), the same the judgment plans** (`Other::of` with the stored legacy encoding). Its documentation states what `may_match` holds against: a judgment whose facts are today's classification of the same name and files, with padding honoured as the store reads it, and whose readings are the same.
- **The text parts of a rule's test are read only where the torrent has one reading.**
- **`every_rule_has_a_gate_decision` pins each rule's current manifest version and `CLASSIFY_VERSION`:** a new version, or a change to the classifier, fails it until the rule's test is read again.
- **`tiny_video_is_the_classifiers` checks that the prefilter's tiny-video size is the classifier's,** just under and at it.
- **The reach test runs a fixed 1,500 cases.**
- **The generator adds:**
  - lists of more files than the rules read;
  - legacy encodings that aren't ASCII-compatible (UTF-16LE, ISO-2022-JP);
  - every dangerous extension;
  - document and image double extensions.

## What a scan reads, and what it costs
- **SP-3 and SP-4 read only what the writer counts at commit** (the flooding level, a clone's original). Switching the Spam pack on applies them to torrents as they next pass the writer; a scan of the stored library doesn't apply them (runner, 2026-12-19). The switch prompt's text says nothing of those two re-checking the stored library.
- **FK-1 and UC-3 let most media torrents through the prefilter:** a film, a TV episode, an album and an ebook all pass both. A scan for the Fakes or unauthorised-copy pack therefore classifies close to every stored torrent. Measured at 1M, that is about 9 minutes at 50M with four threads, against about 4 minutes for a pack whose rules the prefilter narrows.

## Tests
- `crates/store/src/pack_scan.rs`:
  - `a_scan_starts_widens_and_goes_on`
  - `progress_puts_aside_and_records_only_its_generation`
  - `a_scan_finishes_once_it_has_read_everything`
  - `a_stopped_scan_puts_the_re_judge_due`
  - `changes_that_make_the_packs_hold_more_are_counted`
  - `a_plain_override_puts_the_re_judge_due`
  - `covered_is_seeded_only_with_nothing_due`
- `crates/api/tests/pack_scan_due.rs`: `an_override_that_strengthens_is_recorded_and_one_that_weakens_isnt`.
- `crates/filter/src/engine.rs`: `a_pack_fingerprint_follows_what_decides_the_rule`.
- `crates/filter/src/packs/prefilter/tests.rs`: the B2a tests with the changes above, and `tiny_video_is_the_classifiers`.
