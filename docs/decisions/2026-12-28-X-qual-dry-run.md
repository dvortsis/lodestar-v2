# X-qual-dry-run decisions

**The verdict no longer takes a reading from before the DHT's start for another version's.** On 2026-12-28 G-cr-qual-3's dry run ended with `fail check_verdict` on testerbox, before anything crawled. The build, the image and its settings were right. The same fault could have cost a whole 36-hour run its verdict.

## The cause
- `X-cr-balanced-rate-36h` added `other_version`: a run is another version's when its slots gauge (`dht_lookup_slots_capacity`) isn't the preset's in any reading.
- The gauge reads 0 until the DHT's node has started. The node first looks up its four routers' names, and waits up to 5 s for them (`LOOKUP_TIMEOUT`, `crates/dht/src/node/actor.rs`).
- The dry run's network has no way out. On testerbox the name server there doesn't answer, so the gauge stayed at 0 for about 6 s after the crawl was started. The collector's first reading comes 5 s after its own start, and it read 0.
- **A real run could meet it too:** a name server that is slow to answer through the VPN gives the same first reading. The verdict comes after the last hour, so it would have been NO VERDICT after 36 hours.
- The dry run of 2026-12-26 passed because the check didn't exist yet.

**Reproduced with the same commit's server in a small test image, on a Docker network with no way out:** with a name server that refuses at once, the unchanged tools pass; with one that never answers, they give testerbox's result, the same names in `invalid` and in `failed_checks`.

## What changed
- **`other_version` leaves out the zeros before the gauge is first set, in the first two readings at most.** No version has 0 slots, so those say nothing about the version. Everything else still counts: a third 0, a 0 after the start, a gauge that reads 0 in every reading, and another version's slots behind a first 0. This holds for real runs as for rehearsals, because the cause does. The check that the slots are right in every reading of the window (`preset_slots_capacity`) is unchanged.
- **The verdict says what it saw.** `verdict.json` has one more field, `other_version`: the slots read, the slots expected, and how many intervals asked too much. It's null when the run is this version's.
- **A failed `check_verdict` explains itself.** The line before it names what was wrong, for example `saw check_verdict: other_version` and then `saw other_version: slots 0 128, expected 128, intervals over the rate 0`. The names come from the script's own list, never from the file. The 11 checks that a switch had an effect were never part of the question: without a network they can't pass, and the script doesn't ask them.
- **The dry run asks the same as before.** No name was taken off its list.

## The test
It applies the dry run's own question to a rehearsal whose slots, and whose reading before the start, come from the product's code (`Intensity::peer_slots`, and the ledger's initial value). So it fails when a preset's slots change and the tools' don't, and it fails without this fix. **What's left open:** CI runs the tools' tests when the tools or a run sheet change, not when only the product's code does, so such a change shows at the next of those runs. Selecting them for those files is a change to `.github/scripts/ci_changes.py`, which this slice doesn't own.

## Tried before the machine does
With that commit's server, on networks with no way out and a name server that never answers: the whole dry run ends with `ok check`, `check_early_stop` and the clean stop included. The run itself was taken from its start to its verdict at a rehearsal's length, with a stand-in for the VPN container and for the leak test: guard, start, setup, first reading, the watch with its look at an hour, stop, guard off, second leak test, verdict. Nothing else failed. It doesn't show the real VPN container, the real leak test or cgroup v2's memory readings.
