# X-store02-pipe02-fix decisions

The fix for STORE-02 and what was left of PIPE-02 (important, store and pipeline). The findings' detail is held until the release with the fix is out (`docs/security/v1/README.md` §5). This file says what the code does now.

- **What can't be judged is held or refused, and nothing new is stored from it.** When judging something fails on an internal error, the writer treats it as it treats one too large to judge (CS-0a):
  - **A source's claims** are refused, or taken off if they're stored already. They don't hold their key. Their other texts are still judged, and the core's hold on one of those stands. Each source's claims are judged on their own, so the rest of a batch or a page goes on.
  - **A torrent being committed** is held. A firmer hold decided before stands.
  - **A torrent you corrected** is held when judging it as Is adult fails. When judging it with a correction that only loosens fails, what it's judged without that correction stands, as before.
  - **An import candidate** is held, as the core re-judge holds a torrent it can't read.
  - **A stored torrent the backfill classifies again** stays as it is, with its old classification, when today's core has already judged it as it would be now (ruled by the runner). Otherwise it's held. "As it would be now" leaves out one that still waits to be judged, and one not stored as adult that your correction, its source or a classification rule may make adult.
  - **When most of a batch can't be judged** (more than 16, and more than half, as for the core re-judge), the backfill and the candidate sweep hold only what the core itself holds among the others. The batch is tried again after a wait.
  - **An identification** for a torrent whose class can't be read is refused, as for an adult one.
  - **A torrent cache's file** is refused and counted as an error.
- **Any other internal error in the writer costs one step.** Its transaction is rolled back, the holds it marked are settled from the store, and the step ends as with a store error: a background pass waits and tries again, and a batch of claims is lost until its source sends it again. The core gate stays shut meanwhile. The flush's small jobs (verification, age-out, the core's marker) wait the same way.
- **What each step keeps in memory starts over from the store** when it fails this way: the library scan, the core re-judge's readers and the claim signatures. The library scan stops after three failures in a row, and the re-judge of every stored torrent stands for it, as after failed writes. Should it fail again after that, it waits until the rules change or the next start.
- **A promotion that landed before the failure counts as stored.** Only the rest of its batch is lost. What follows a commit in the store (folding the queue's log, clearing the write-ahead log) can't undo it either.
- **A batch of torrents lost this way ends its leases as invalid torrents do.** Its holds are written on their own, without a payload signature when that's what failed. A key found again is fetched once more, and not while the pool still remembers it.
- **A stage that ends all the same is named.** `/healthz` says `stopped: writer` (or `intake`, `pool`, `prepare`), and the log has one line for it. An update's check then refuses the new version.
- **It isn't started again, and the process goes on** (approved by the runner). The stage's channels ended with it, so it can't start alone. Ending the process would be safe for the data, but an error that comes back at each start would then take search and the web UI down with it. A restart is the person's.
- **The on-demand list of the pipeline's log event names** may be 4,340 B, up from 3,960 (measured 4,240 B, plus 100 B), for three new events.
- **Three log events are new:** `pipeline.judge_crashed`, `pipeline.writer_step_crashed` and `pipeline.stage_stopped`. None carries a name or any other text. `judge_crashed` is logged once for each source's claims, and once for each batch of the backfill or the candidate sweep.
