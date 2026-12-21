# X-drain-slowdown decisions (#1631)

G-import-50M entry 3 (696fc2af) drained leg C's import in about 5.3 h on about 3.9 cores, against 3.5 h on about 2.4 cores in entry 2 (ba70dc92). This slice finds what ran beside the drain and stops it.

## Step 0: what ran beside the drain
- **The core re-judge ran beside the drain.** On main, three `core-rejudge` threads took 61.9 CPU s of a 218.8 CPU s drain of 400,000 torrents, where ba70dc92's drain took 160.8 CPU s and ran no re-judge: the re-judge accounts for all of main's extra 58.0 CPU s, and the indexer thread's own CPU was no higher (54.7 against 61.5 CPU s). Clearing the pass record by hand between the fresh start and the import brought main's drain back to ba70dc92's (the step-0 table below).
- **Not the warm-up (#1619), the reindex-log retries (#1618) or their log kinds.** The `index-warm` thread never showed in a sample, taken every 5 s: it warms the index served at the start, which before a first import is empty, so it ends at once. Beyond the re-judge's threads, only the async runtime's workers took more CPU on main (2.4 against 0.9 CPU s); the indexer, its merge threads and the rest took the same or less.
- **Why it ran: the packs' first seeding left a pass that nothing clears.** Since X-pack-switch-scan-d (#1578, between the two commits), seeding the packs on a fresh store puts the core re-judge due (`filter::core_due_from_start`). The store has no core marker yet, so the pass records version 1. The start then marks the empty store as judged by today's core (`Store::seed_core_marker`), which left the pass in place. With the marker at today's core and nothing stored, no re-judge is due, so none runs to finish the pass and clear it. While a pass record exists, `Store::advance_core_seen` doesn't move the mark, so every torrent the offline import stores stays above it. The next start judges all of them again, beside the drain.

## Call: a store with nothing stored keeps no pass
- **Seeding the marker on a store with no torrents drops any pass recorded on it** (`Store::seed_core_marker`), marked or not. The re-judge reads only stored torrents (§20.5, `core_rejudge.rs`: a quarantine row is never judged again), so on an empty store a pass has nothing to judge. This covers the packs' first seeding, any other filter change before anything is stored, and a pass a start began over the empty store and stopped before it finished. Seeding runs whenever a start begins a fresh re-judge pass (it acts only on an empty store), and in every import before its first write, so the store is clean before anything is written.
- **The import seeds the marker after the packs** (`cli/import.rs`, `run_job`): it read the filter, which seeds the packs on a fresh store, after the marker's seed, so an import into a data folder no server had started left the packs' pass under today's core and the next start judged everything imported again. It now reads the filter first (`an_import_into_a_fresh_store_owes_no_core_re_judge`).
- **The epoch stays where the change moved it,** so a batch judged before the change is still put aside when it's stored (`WriteBatch::core_epoch`). **The core gate stays** and puts the re-judge due again from the first stored torrent, so only a pass over every stored torrent lifts it, as before.
- **A store with torrents is left as it is:** seeding changes nothing there, and every pass on it runs as before.

## Call: stores already left with such a pass heal
- **The two kinds of pass are told apart by the version they record.** A pass a change puts due records the core the store was judged by (`core_due_from_start`), and one a build records as it runs records that build's core (`Store::set_core_rejudge`). So a pass for a real change under today's core records today's core, and a pass for a newer core than the store was judged by runs while the marker is older (`judged < version`). Only a pass recorded before the marker existed records another core (version 1) on a store marked by today's.
- **At the next start, a pass for an older core than today's goes when nothing else is due:** the store is judged by today's core, no gate is set and nothing is stored past the mark (`Store::core_rejudge_due`). It then judges nothing today's core needs. Kept, it would only stop the mark from moving.
- **A pass for today's core is never dropped there,** and resumes from its place after a restart. Nor is one on a store judged by an older core, one for a newer core, one under the gate, or one with anything stored past the mark.
- **A store that stored torrents while the pass blocked the mark is judged again once.** Torrents above the mark can't be told from ones an older build stored, which must be judged again, so they are. That pass then finishes and clears the record, and the store is clean from there on.
- **No rules-change pass is dropped.** A change records the core the store was judged by, so on a store judged by today's core it records today's (every `rules.rs` and `pack_scan.rs` change, `set_pack_switch` among them, and a snapshot restore, which records the copy's own core: an older copy's, or 1 with no marker, runs as an older core's full re-judge because its marker is older too). The one way a change records a core other than the build's on a store that ends up judged by the build's is a downgrade: a store last judged by a newer core (or restored from a newer build's copy), changed before the older build first lowers its marker, records the newer core. That pass is kept as before: the older build didn't run it before this change either (`core_rejudge_due` already returned `None` there), and the next upgrade resumes it (`a_rules_change_pass_is_never_dropped`).
- **One count can go:** a pass that held every stored torrent, leaving none, loses its totals when its store is seeded. They're counts only, for the pass's summary.

## Measurements
This sandbox: 4 vCPU, shared with other build sessions whose compiles ran alongside, so drain times vary with their load; CPU seconds vary less. Release builds of `lodestar`. Each run is a fresh data folder: a server start and stop, then `lodestar import start` of smoke's generated magnetico source with the server stopped, then a start timed until searchable equals stored, with the server's CPU read from `/proc`.

Step 0 (400,000 torrents; ba70dc92 against the main of the time):

| Run | Drain | Server CPU | Cores | Re-judge CPU |
|---|---|---|---|---|
| ba70dc92 | 139.7 s | 190.8 s | 1.37 | 0 |
| main | 196.8 s | 314.8 s | 1.60 | 97.6 s |
| main, pass cleared before the import | 112.8 s | 164.1 s | 1.45 | 0 |

The fix (400,000 torrents; the fix against ba70dc92 and against main without it, run in turn):

| Run | Drain | Server CPU | Cores | Re-judge CPU |
|---|---|---|---|---|
| ba70dc92 | 79.6 s | 160.8 s | 2.02 | 0 |
| main | 81.0 s | 218.8 s | 2.70 | 61.9 s |
| ba70dc92, in the head's later series | 97.7 s | 198.8 s | 2.03 | 0 |
| fix (this PR's head, that later series) | 92.8 s | 190.5 s | 2.05 | 0 |
| fix, fresh start by main (the pass left behind) | 92.7 s | 145.2 s | 1.57 | 0 |

The head's row is the mean of two runs of the release build of this PR's head (the import's reordering aside, which doesn't touch this path: the start before the import has already seeded the packs), run in turn with ba70dc92 on the same data, on an otherwise idle sandbox (no other session was building; the load average, the bench's own, was 0.8 to 2.3 at each run's start). In that series ba70dc92 drained in 96.2 and 99.2 s on 196.7 and 200.9 CPU s (mean 97.7 s, 198.8 CPU s, 2.03 cores), and the head in 92.0 and 93.5 s on 188.9 and 192.0 CPU s. Neither ran a re-judge.

- **With the fix, the drain's CPU is back to ba70dc92's** (190.5 against 198.8 CPU s in the head's series) and no re-judge runs. A store a build without the fix started fresh is cleaned by the fixed import's seeding (last row).
- **Drain time follows the spare cores.** With few other sessions running, the re-judge's three threads found idle cores and the drain's time barely moved (81.0 against 79.6 s); under load it was 40% longer (196.8 against 139.7 s). testerbox's drain was 50% longer on 3.9 cores against 2.4, which fits the re-judge taking cores the indexer's merges wanted.

## What to expect on testerbox
- **A fresh G-import-50M run on a build with this fix runs no core re-judge after its first import.** Leg C's drain should be back near entry 2's 3.5 h on about 2.4 cores. That's modelled from the 400,000-torrent runs, not measured at 50M.
- **A store kept from entry 3** is clean if its one re-judge finished. If a pass record is still there, the next start finishes that re-judge once, then it's clean.
