# Runner records r56 decisions

The owner's ruling on round 1's day 2 (`docs/owner-decisions.md` §2.111), carried into the round's tools and run sheet, and the runner's calls since r55, flagged to the owner under `docs/owner-decisions.md` §2.19.

## Round 1: the owner's after-test ruling (§2.111)
- **`analyze_cr.py` adds `OWNER_AFTER_TEST_RULINGS`,** set to arms B and C on `r1-a1`'s day 2, repeat 1. Without it, `gate-round` would read that day as `leak_test_not_passed` for every candidate, and each arm's `leak_test_failed` event as an infrastructure fault, although the owner ruled the day counts.
  - An arm is ruled only with the archive's evidence: its latest `after` test failed after the recorded shutdown, and a `retest` passed after that failure. Without it the day reads as before the ruling.
  - Only that test's own `leak_test_failed` event is skipped: one naming that arm alone, recorded from the failed test up to the arm's next leak test. A host-level failure (no arm), any other cause, an event naming another arm too, an earlier failed after-test, a failed retest, or a failure after the passing retest still counts. A time without a zone is no evidence.
  - The verdict lists the ruled arms on that day as `owner_ruled_after_tests`. The golden verdict is unchanged: the key appears only where a ruling applies.
  - `test_gate_round.py` `OwnerAfterTestRulingTests` checks the ruled day, each missing piece of evidence, another arm or repeat, another failed test of a ruled arm, a time without a zone, and the events that still count.
- **The run sheet's §6 step 10** gains the owner's rule: the after-tests start within minutes of the shutdown, and anything watching for the day's end must say so if it stops.
- **Before §8,** the host re-runs `archive` so the retests are in the day's archive. It keeps the saved gluetun logs and their hashes (X-cr-round1-day1-fixes).

## Refinements a user could notice
Each was the runner's call at step 0 or in review, and each is recorded in its slice's own decisions file:
- `2026-12-14-X-apisec01-fix.md` (#1485), flags (a) to (g):
  - an existing key with the Search API scope now works on the read-only search routes;
  - a key's view is narrower than the web UI's, and leaves out Adult and imported torrents (both fail closed);
  - a key can't search `sig:` by info hash, and searches `source:` by public sources only;
  - a key's detail read carries only the "Identified as" answers whose terms allow it.
