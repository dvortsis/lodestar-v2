# X-store02-pipe02-fix decisions

The fix for STORE-02 and what was left of PIPE-02 (important, store and pipeline). The findings' detail is held until the release with the fix is out (`docs/security/v1/README.md` §5). This file says what the code does now.

- **What can't be judged is held or refused, never stored.** When judging something fails on an internal error, the writer treats it as it treats one too large to judge (CS-0a):
  - **A source's claims** are refused, or taken off if they're stored already. They don't hold their key. Their other texts are still judged, and the core's hold on one of those stands.
  - **A torrent being committed** is held. A firmer hold decided before stands.
  - **A torrent you corrected** is held when judging it as Is adult fails. When judging it with a correction that only loosens fails, what it's judged without that correction stands, as before.
  - **An import candidate** and **a stored torrent the backfill classifies again** are held, as the core re-judge holds a torrent it can't read.
  - **An identification** for a torrent whose class can't be read is refused, as for an adult one.
  - **A torrent cache's file** is refused and counted as an error.
- **Any other internal error in the writer costs one step.** Its transaction is rolled back, the holds it marked are settled from the store, and the step ends as with a store error: a background pass waits and tries again, and a batch of claims is lost until its source sends it again.
- **What each step keeps in memory starts over from the store** when it fails this way: the library scan, the core re-judge's readers and the claim signatures. A page of claims that fails as a whole is gone through one claim at a time, and a claim that can't be judged is taken off. The library scan stops after three in a row, and the re-judge of every stored torrent stands for it, as after failed writes.
- **A promotion that landed before the failure counts as stored.** Only the rest of its batch is lost.
- **A batch of torrents lost this way ends its leases as invalid torrents do.** Its holds are written on their own. A key found again is fetched once more, and not while the pool still remembers it.
- **A stage that ends all the same is named.** `/healthz` says `stopped: writer` (or `intake`, `pool`, `prepare`), and the log has one line for it. An update's check then refuses the new version.
- **It isn't started again, and the process goes on** (approved by the runner). The stage's channels ended with it, so it can't start alone. Ending the process would be safe for the data, but an error that comes back at each start would then take search and the web UI down with it. A restart is the person's.
- **The on-demand list of the pipeline's log event names** may be 4,340 B, up from 3,960 (measured 4,240 B, plus 100 B), for three new events.
- **Three log events are new:** `pipeline.judge_crashed`, `pipeline.writer_step_crashed` and `pipeline.stage_stopped`. None carries a name or any other text.
