# X-adultctx-fix decisions (PR pending)

The fix for held finding ADULTCTX-01 (blocking; child-safety core). Its detail is held until a release ships the fix (`docs/security/v1/README.md` §5), so this file says only what the code now does. Owns: `crates/filter/**`, `lodestar_classify::counters_lowered` in `crates/classify/src/adult.rs` and its re-export in `crates/classify/src/lib.rs` (runner, 2026-12-04), and this file.

## The core's Adult reading (§20.5, §20.9)
- **A torrent the classifier would class as Adult but for counter words is judged by the core's Adult rules:** CS-5a and CS-5b at the Adult window, with no CSX-2, as for a torrent classed Adult. Its category, search placement and every other rule are unchanged.
- **`lodestar_classify::counters_lowered` decides it:** the name and the largest file score at least `ADULT_THRESHOLD` with the counter words read as plain words, and less with them counted. It uses the classifier's own signals, release parse and threshold. Classification is unchanged, so `CLASSIFY_VERSION` doesn't move.
- **It's looked up only where it can change a hit:** the torrent isn't Adult, and a text, in either reading, has a minor age or child-role term within the Adult window of a sexual term. The lookup is charged to the core's work meter (§20.8): the name, the longest file name and one unit per file.
- **Hashed fixtures keep their stored type:** they carry no text for the classifier.

## Core version and re-judge (§20.5)
- **`CORE_VERSION` is 5.** Stored torrents are judged again after the upgrade. 4 hasn't shipped, so users still get one re-judge per upgrade.
- **The re-judge's first phase also takes stored torrents whose counter words keep them from Adult** (`counters_lowered`).

## Precision and budget
- **No item in the shipped precision and pack corpora reads differently.**
- **`budget_worst_case` and `budget` stay under their bounds** (CI's reference runner decides).
