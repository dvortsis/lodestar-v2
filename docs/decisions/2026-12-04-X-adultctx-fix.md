# X-adultctx-fix decisions (#1281)

The fix for held finding ADULTCTX-01 (blocking; child-safety core). Its detail is held until a release ships the fix (`docs/security/v1/README.md` §5), so this file says only what the code now does. Owns: `crates/filter/**`, `lodestar_classify::counters_lowered` in `crates/classify/src/adult.rs`, its re-export and the file scan it shares with classification in `crates/classify/src/lib.rs` (runner, 2026-12-04), and this file.

## The core's Adult reading (§20.5, §20.9)

- **A torrent the classifier would class as Adult but for counter words is judged by the core's Adult rules:** CS-5a and CS-5b at the Adult window, with no CSX-2, as for a torrent classed Adult. Its category, search placement and every other rule are unchanged.
- **`lodestar_classify::counters_lowered` decides it:** the name and the largest file score at least `ADULT_THRESHOLD` with the counter words read as plain words, and less with them counted. It uses the classifier's own signals, release parse and threshold. Classification is unchanged, so `CLASSIFY_VERSION` doesn't move.
- **It's looked up only where it can change a hit:** the torrent isn't Adult, and a text, in either reading, has a minor age or child-role term within the Adult window of a sexual term.
- **It isn't looked up where a switched-on pattern rule already holds the torrent as strongly as the Adult reading could** (every rule the Adult reading can add acts no more strongly than any core pattern rule). A rule an exception releases for that torrent in that reading doesn't count as holding it. Such a torrent doesn't list the Adult reading's hits in previews and the review queue.
- **It's asked at most once per torrent, and its cost counts toward the budget in the reading that asks** (§20.8): 10 units a byte of every file's path, 64 a byte of the name, the three longest file names and twice the longest folder or file name, 32 a file, and the pair search. The two readings, and the Adult reading of the same torrent, share the answer. Where the earlier reading asks, its work and the lookup's, with the joined reading's where that reading was judged, must stay within the budget, or the torrent is held as too large to judge (CS-0a). A torrent past the budget is held as too large to judge, which acts no more weakly than the Adult rules would.
- **`counters_lowered` reads the file list with classification's own scan** (`scan_files`), so both read the same largest file.
- **Hashed fixtures keep their stored type:** they carry no text for the classifier.

## Core version and re-judge (§20.5)

- **`CORE_VERSION` is 5.** Stored torrents are judged again after the upgrade. 4 hasn't shipped, so users still get one re-judge per upgrade.
- **The re-judge's first phase also takes stored torrents whose counter words keep them from Adult** (`counters_lowered`).

## Precision and budget

- **No item in the shipped precision and pack corpora reads differently.**
- **`budget_worst_case` and `budget` stay under their bounds** (CI's reference runner decides).
