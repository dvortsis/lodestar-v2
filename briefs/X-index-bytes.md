# X-index-bytes, second session: finish schema v10 (#1633)

**Model:** Opus. **Kind:** core. **Branch:** `slice/X-index-bytes`, with its open pull request #1633. You take the branch over; its first session has ended. Read the pull request's description and `docs/decisions/2026-12-21-X-index-bytes.md` first.

## Where it stands
v10 with options a, b, c and e is built and measured on synthetic data. The real 46.8M library now has a part-by-part measurement (`notes/runner-pending-notes.md` on `runner-state`, 2026-12-22T16:11Z): 637.9 B a torrent against the 560 B line.

## The runner's ruling
1. **Option d joins v10.** `hash:` is resolved by SQLite and the index holds no info-hash terms. Every search that uses a hash keeps its results: whole hashes, v1 and v2, and anything else step 0 listed. A hash that isn't stored gives an empty result, never an error.
2. **Two small additions to v10** come to you by message from the runner, not from this file.
3. **Any new field costs near nothing:** it holds a value only where that differs from one already stored.
4. **Out:** names-only text, dropped positions or frequencies, and anything that changes what a search returns.
5. **Leftover files:** the measurement found 5.7 GB in segment files that no live segment uses, after a normal stop. Find out why, and show that they go at the next start. Fix it here if it's small; otherwise report it.
6. **One schema bump.** v9 keeps answering while v10 is built.

## Order
Merge `main`, resolve the conflicts, then send the runner one message with your plan for 1, 2 and 5 before writing code. After that: build, tests, `size-report` at 50k and 1M with real-shaped file lists, and search timings for `hash:`.

## Done when
CI is green, a fresh reviewer and `/security-review` find nothing blocking, and the runner has the figures. testerbox rebuilds its kept 46.8M library with the result later; that figure goes in your decisions file or a follow-up. Follow `runner/standards.md` and the steward skill. Push only when the runner says so.
