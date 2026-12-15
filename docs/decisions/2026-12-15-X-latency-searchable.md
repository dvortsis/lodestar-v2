# X-latency-searchable decisions

Round 1's two counting days put both candidates' p95 discovery-to-searchable at 3600 s against a 600 s target (owner-decisions §2.112). This slice found why and, on the owner's answer B (§2.115), lands the ordering fix and splits the measurement by regime. The runner's rulings are recorded in r59.

## What held the slow group

- **The coordinated-admission FIFO, not a retry delay.** Under coordinated admission a key's first lookup waits for a DHT permit in a FIFO behind every key queued before it. When harvest outruns lookups the queue grows, so each key waits the whole backlog: 10 to 60 minutes in round 1. The crawler simulator showed it directly. On high-latency (all round-1 switches on, production pool defaults), the time to a key's first lookup matched its time to storage: hinted keys (CR-HINT-FIRST's T1) got theirs within a second, and background arrivals 10 to 60 minutes later. Changing the pool's `retry_backoff` from 30 s to 600 s moved the share stored within 600 s from 28.5 % to 28.4 %, so the back-off isn't the cause.
- **Capacity alone doesn't close it without a cost the owner sets.** Screened on a steady overload (harvest above lookup capacity for three hours, `steady_overload`):
  - 240 peer slots with the outstanding cap raised: p95 55 s, but samples sent fell 44 % and stored fell 16 %. The query rate binds, and lookups take it from sampling.
  - The same with the query rate doubled: stored rose 47 to 59 %, but the gate's p95 stayed at 3600 s, and the busiest remote node peaked at 41 to 88 queries a second against 30.
  - A drop or age cap was ruled out by the runner: a key dropped and found again would restart its timer.

  The owner chose B: the ordering fix, at today's capacity and per-node load.

## What lands

- **A fresh band ahead of the background FIFO** (`PoolConfig::fresh_band`, on by default; arm E; runner's call under §2.26).
  - A key's first lookup waits in a band served newest first. After 300 s it joins the back of the FIFO, which is served only once the band is empty (`FreshBand { age: 300 s, burst: u32::MAX }`).
  - Retries stay in the FIFO (runner's ruling). The reason is measured: newest-first applied to them spent lookups on keys that had already found no peers. In a naive LIFO screen, stored fell 42 % and 1,707 keys were lost to NoPeers, against 0.
  - **Requeues go to the band's serving end** (runner's ruling at review, refining "requeues FIFO"). A refused, unacknowledged or pause-cancelled request never ran its lookup, so it's the next background grant, as CR-ADM meant. In the FIFO, a pause and resume under overload would have stranded every lookup that was in flight (`after_a_pause_the_dropped_lookups_go_next`).
  - **Keys leaving T1 join the band** (aged out, or pushed out of a full T1). They are first lookups too. The runner's review measured seed 1 at +0.9 % stored and a 20 s p50, inside the noise.
  - **The cost under sustained overload:** with an unbounded burst the FIFO is served only once the band empties, which under a steady overload it rarely does. So retries and keys that aged out of the band wait until the overload ends, or until `max_pending` evicts them (an evicted key found again is new, with a new timer). The latency series doesn't see them, since they never become searchable. The screen's denominator below shows the scale: on steady_overload 27–29 % of harvested keys reach storage with the band, 25–26 % with FIFO, so most keys go unserved in either arm. No arm reached the 200,000-key cap in the screen, so nothing was evicted.
  - **Restored keys:** the saved fetch queue comes back as arrivals, so after a restart it enters the band and is served newest cohort first, the reverse of its saved order, and what's left after 300 s joins the FIFO. That's left as it is; a restore that skips the band is a possible follow-up.
  - Interactive keys and T1 keep going first, with the same permits: the band only reorders background arrivals (`pool/admission.rs` tests).
  - With coordinated admission off, the plain lookup backlog stays FIFO. CR-COMB promotes the round-1 arms' switches, both with coordinated admission on.
- **The oldest-wait gauge reads a band key's whole wait** (runner, §2.19). A key that ages out of the band keeps its band stamp in the FIFO, so `fetch_admission_oldest_wait_seconds` shows how long a backlogged key has waited, not just its time in the FIFO.
  - The cost is a bounded loss of stamp order: the FIFO's head can read up to the band's age (300 s) younger than a band key queued behind it.
  - The backlog's entry threshold isn't affected, since the band's own head reaches 120 s.

## The two targets and how they're measured

- **The backlog regime** (`pool/backlog.rs`, runner's step-0 ruling).
  - **Entry:** the oldest admission wait reaches 120 s, or a waiting key is evicted.
  - **Exit:** only once the oldest wait has stayed under 30 s for 300 s with no waiting key evicted. An eviction restarts that window, so evicting old waiters can't end a backlog on paper.
  - **Timeline:** each transition goes on a timeline of at most 1,024 entries covering 3 h, in unix seconds. A backlog is dated from when the waiter that showed it was queued, since the keys discovered in the 120 s before it's noticed are the ones it holds longest. Its end is dated when it's decided. `fetch_admission_backlog_seconds_total` counts from the same dated start.
  - **Edges:** the pool looks once per loop turn, so an idle pool still in backlog adds its idle time on its next turn. Dropping a source evicts its waiting keys, which counts as an eviction and so enters a backlog, per the ruling's "any waiting-key eviction".
  - **Exported:**
    - `fetch_admission_backlog` (the state);
    - `fetch_admission_backlog_entered_total` (how often it begins);
    - `fetch_admission_backlog_seconds_total` (how long it held);
    - with the size (`fetch_admission_waiters`) and the oldest wait.
- **A sample is the backlog's if it met one** (runner, §2.19): it was discovered in backlog, or a backlog began before it became searchable. "Clear" means it never met a backlog.
  - The rule approved at step 0 classified by discovery alone. On high-latency it put 93 of 122 "clear" samples over 600 s: keys discovered in the burst's first two seconds whose first lookups failed, so their retries waited behind the backlog.
  - The any-overlap rule moves samples into the backlog series, which can lower its median as well as raise it. In the screen it lowered the backlog p50 by at most 66 s against discovery alone (high-latency FIFO, seed 6: 1,130 s against 1,196 s). It left steady_overload's band p50 unchanged at 19–22 s.
  - **Classified as known when counted:** the gate classifies a record when it counts it, against the transitions noticed by then. A backlog is dated back about 120 s before it's noticed, so a record that became searchable in that window was counted as clear. That isn't strictly conservative for the clear p95: the records moved can be fast or slow, so it can move either way, bounded at one window per backlog entry. The simulator classifies the same way.
- **Measurement:** `discovery_to_searchable_seconds` and its labels are unchanged. `discovery_to_searchable_backlog_seconds` (same buckets) and `discovery_to_searchable_backlog_dropped_total` hold the backlog's samples, so the clear regime is the total less them.
- **The gate reads the coordinator's own pool.** With remote workers, a worker's backlog doesn't show in the split (`docs/metrics.md`).
- **The writer's path:** the gate's module rule was that the writer never takes a lock for the gate. Now it takes the timeline's lock, briefly and without copying, when it counts a record the index already reached or drops one at a full channel. The indexer copies the timeline once per commit.

## The screen (crawler-sim)

All round-1 switches are on, with production pool defaults, on every SCREEN_SEEDS seed (1–8). steady_overload runs 180 min, the others 60 min. Each cell is the min–max over the eight seeds, classified as the gate does: any-overlap, as known when counted. "Share" is stored ÷ harvested. `latency_regimes_screen` reproduces it.

| scenario | FIFO | band (lands) |
|---|---|---|
| steady_overload | backlog p50 4,176–4,331 s; clear p95 114–117 s (283–330 samples); mean wait 4,013–4,118 s; stored 24,025–25,174 (mean 24,412); share 24.5–26.1 % | backlog p50 **19–22 s**; clear p95 77–96 s (268–304 samples); mean wait 2,679–2,987 s; stored 25,997–27,474 (mean 26,656, +9.2 %); share 26.6–29.4 % |
| healthy (never in backlog) | clear p95 32–37 s; mean wait 14–16 s; stored 7,112–7,404 | clear p95 33–37 s; mean wait 14–15 s; stored 7,112–7,394 |
| admission-pressure (backlog on seed 1 only) | clear p95 53–69 s; seed 1 backlog p50 28 s; stored 2,054–2,269 | clear p95 51–111 s; seed 1 backlog p50 20 s; stored 2,094–2,216 |
| high-latency (burst, then drains) | backlog p50 1,032–1,137 s; clear p95 114–117 s; mean wait 964–1,047 s; stored 6,107–6,461 | backlog p50 1,354–1,404 s; clear p95 84–99 s; mean wait 1,010–1,058 s; stored 6,111–6,427 |

- **Steady overload:** the band meets the backlog target on every seed. Its stored gain is beyond the seeds' spread (4.7 % for FIFO, 5.5 % for the band), and sampling is unchanged: samples sent 7,456–8,217 against 7,365–8,202.
- **A short burst far above capacity can't put half within 120 s under any ordering.** high-latency harvests ~16,000 keys in 20 minutes against ~330 lookups a minute, then drains.
- **There, the band makes the burst's median about 25–30 % later than FIFO.** Every key is eventually served, and newest-first leaves the burst's early keys until last.
- **The mean wait there is about the same** (1,010–1,058 s against 964–1,047 s), since the same keys are served either way. The runner flags this trade to the owner in r59.
- **CI runs:**
  - `the_backlog_regime_meets_its_target_under_steady_overload` on seed 1: backlog p50 ≤ 120 s, and stored at least 95 % of FIFO's, outside the seeds' ~5 % spread;
  - `the_clear_regime_meets_its_target_on_the_baselines`: clear p95 ≤ 600 s on healthy and on any scenario with at least 100 clear samples; the rest are printed with their counts.
  - The simulator stands in for the index with its writer, so production adds the prepare, write and index commit (seconds).

## Grants and scope

- **Runner grants (2026-12-15):**
  - `crates/pipeline/src/gate.rs` and `crates/pipeline/src/lib.rs`: the histogram, and handing the pool's timeline to the gate.
  - `crates/sources/tests/admission.rs` and `crates/sources/tests/hint_first.rs`: `fresh_band: None` in their `config()` harnesses only, since those tests pin CR-ADM's and CR-HINT-FIRST's FIFO order. No assertion changed and no test was skipped.
  - The band's own priority tests show interactive keys and T1 still go first with the same permits.
- **Not in scope:** the soak collector, `analyze_cr.py` and the CR-SPEC rule text. The runner slices the gate change separately.
