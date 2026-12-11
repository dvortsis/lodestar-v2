# X-filter-budget-undecided decisions

Runner brief X-filter-budget-undecided, 2026-12-11, from runner records r33 (`docs/decisions/2026-12-04-runner-records-r33.md`). The `filter budget (§20.8)` job failed "undecided" on `main` twice, both times on the same held case. This is a measurement change the runner decides under `docs/owner-decisions.md` §2.26: a refinement under §2.19, which the runner flags to the owner.

**Unchanged:**
- the owner's 50 µs per torrent at 10,000 rules (§1.6.6, architecture §20.8);
- every case, held or reported, the corpus, the rule counts and the order the cases run in;
- the statistic: the third-fastest of seven timed passes;
- the 15% drift and spread checks (`DRIFT`), the busy-attempt retry, the re-measure and its scaling;
- the calibration workload, its warm-up, `CALIB_*`, `ENGINE_SPEED`, `REFERENCE_RATIO` and `SPEED`;
- the CI job's invocation.

**Superseded:** architecture §20.8 says each case is timed "after one warm-up". Each case now warms for one pass and then for at least 25.6 ms more (`WARM_UP_S`) before its seven timed passes. The architecture text also still says "median"; the third-fastest replaced it in `2026-11-05-X-filter-budget-noise.md`.

## Diagnosis: the case was still warming when it was timed
- **The case:** "engine, packs on, 10,000 rules, mixed, at commit, from an always-adult source, from prepare's trail". The writer judges the find again from the trail that prepare kept, so it's the cheapest held case: about 1 µs per torrent, so one pass over the 512 torrents takes about half a millisecond. The next-cheapest held case, the core, takes about 8 µs per torrent.
- **Both failures (`main`, EPYC 9V45, rustc 1.100.1):** its passes fell through all seven timed passes, after the one warm-up pass, on every attempt. All three attempts flagged the case's spread, so no attempt could decide:

| Job | Attempt | Timed passes, µs per torrent | Third-fastest over fastest |
|---|---|---|---|
| 2026-11-29 | 1 | 1.5 1.3 1.0 0.9 0.8 0.7 0.7 | 21% |
| 2026-11-29 | 2 | 1.5 1.3 1.1 1.0 0.9 0.8 0.8 | 16% |
| 2026-11-29 | 3 | 1.5 1.2 1.1 1.0 0.9 0.8 0.7 | 17% |
| 2026-12-04 | 1 | 1.5 3.3 1.8 1.1 1.0 0.9 0.8 | 22% |
| 2026-12-04 | 2 | 1.5 1.3 1.2 1.0 0.9 0.8 0.7 | 19% |
| 2026-12-04 | 3 | 1.3 1.2 1.0 0.9 0.8 0.7 0.7 | 24% |

- **It's the case's own, not the host's:** in each attempt, the calibrations before and after were within 7% of each other, inside `DRIFT`. Every other held case in those attempts was steady. The fall is about 12% a pass and starts again on each attempt, when the case's trails are built afresh.
- **The same fall shows on the reference model:** a 7763 job on 2026-12-05 read 1.6 1.5 1.3 1.2 1.2 1.1 1.1. That fall was too small to flag.
- **Why one warm-up pass was enough for every other case:** one pass of every other case takes 4–30 ms. One pass of this case takes 0.4–0.8 ms, so one warm-up pass covered only a sliver of its warming.
- **On a local Xeon (unlisted, @ 2.30 GHz):** the same case fell from 2.2 to 1.2 µs over its first three passes, then held. A 30 ms busy-wait between building the trails and the first pass didn't remove that fall. So here the warming follows the passes, not the time. On CI the cause can't be split that way. The warm-up below covers both kinds.


## Diagnosis: the case was still warming when it was timed
- **The case:** "engine, packs on, 10,000 rules, mixed, at commit, from an always-adult source, from prepare's trail". The writer judges the find again from the trail that prepare kept, so it's the cheapest held case: about 1 µs per torrent, so one pass over the 512 torrents takes about half a millisecond. The next-cheapest held case, the core, takes about 8 µs per torrent.
- **Both failures (`main`, EPYC 9V45, rustc 1.100.1):** its passes fell through all seven timed passes, after the one warm-up pass, on every attempt. All three attempts flagged the case's spread, so no attempt could decide:

| Job | Attempt | Timed passes, µs per torrent | Third-fastest over fastest |
|---|---|---|---|
| 2026-11-29 | 1 | 1.5 1.3 1.0 0.9 0.8 0.7 0.7 | 21% |
| 2026-11-29 | 2 | 1.5 1.3 1.1 1.0 0.9 0.8 0.8 | 16% |
| 2026-11-29 | 3 | 1.5 1.2 1.1 1.0 0.9 0.8 0.7 | 17% |
| 2026-12-04 | 1 | 1.5 3.3 1.8 1.1 1.0 0.9 0.8 | 22% |
| 2026-12-04 | 2 | 1.5 1.3 1.2 1.0 0.9 0.8 0.7 | 19% |
| 2026-12-04 | 3 | 1.3 1.2 1.0 0.9 0.8 0.7 0.7 | 24% |

- **It's the case's own, not the host's:** in each attempt, the calibrations before and after were within 7% of each other, inside `DRIFT`. Every other held case in those attempts was steady. The fall is about 12% a pass and starts again on each attempt, when the case's trails are built afresh.
- **The same fall shows on the reference model:** a 7763 job on 2026-12-05 read 1.6 1.5 1.3 1.2 1.2 1.1 1.1. That fall was too small to flag.
- **Why one warm-up pass was enough for every other case:** one pass of every other case takes 4–30 ms. One pass of this case takes 0.4–0.8 ms, so one warm-up pass covered only a sliver of its warming.
- **On a local Xeon (unlisted, @ 2.30 GHz):** the same case fell from 2.2 to 1.2 µs over its first three passes, then held. A 30 ms busy-wait between building the trails and the first pass didn't remove that fall. So here the warming follows the passes, not the time. On CI the cause can't be split that way. The warm-up below covers both kinds.

## The change: one warm-up pass, then at least 25.6 ms more
- **The rule (`warm_up`, `WARM_UP_S`):** before its seven timed passes, a case runs one warm-up pass. It then runs more warm-up passes until they have taken 25.6 ms in all. 25.6 ms is one pass of a case at the budget: 50 µs × 512 torrents.
  - **Why the first pass doesn't count:** a case's first judgment may build what the case builds once, such as the 10,000-rule index. That happens in a re-measure, which skips the rule counts that build the index in an attempt, and in the cases with versions pending in shadow.
  - **The same in a re-measure:** the re-measure times a case through the same closure, so it warms the same way.
- **What changes for each case:**
  - **The trail case:** about 70 warm-up passes on CI's EPYC 9V45, at 0.7 µs per torrent, and 39–55 on the local Xeon.
  - **The core,** at about 8 µs per torrent: 6–8 warm-up passes on the local Xeon.
  - **A case of 25–50 µs per torrent:** three warm-up passes.
  - **A case of 50 µs or more:** two.
  - **What doesn't change:** every case gets the same seven timed passes, read by the same statistic. None of the warm-up passes is timed.
- **The cap:** at most 1,000 warm-up passes (`MAX_WARM_UP`), so a pass that reads no time can't hold the test forever.
- **What a longer warm-up can and can't do:**
  - It doesn't change how a timed pass judges: each still judges every torrent once, in the same order, after the same setup.
  - The budget already judges warm. §20.8 has had one warm-up first, and "fresh torrent sets cost the same as warm ones". Before this change, the trail case's third-fastest pass was already a warmed reading: 0.8–0.9 µs against 1.5 µs for the first timed pass.
  - **It may read the trail case warmer than ingest does.** Ingest judges each fresh trail once, and here the case is timed after about 70 passes over the same 512 trails. The case is far under the budget either way, about 1–2 µs against 50, so no verdict turns on it. Any future case cheap enough to warm this long reads the same way. The runner names this in its §2.19 flag.
- **On a slower or busier host:** the floor is in time, so such a host runs fewer warm-up passes. At the slowest speed the gate trusts (`SPEED`, 2×), the trail case still gets about 35. On a host 5× slower, it gets about 14. The model above settles in about 7.
- **Cost:** each case warms about 25.6 ms longer than before, plus at most one pass past the floor. An attempt times 27 cases, so it takes roughly 0.7–1.4 s more, and each re-measure adds its case's share again.
- **Why not more timed passes, or a longer pass:**
  - More timed passes would change the statistic, which the brief keeps.
  - A pass that judged each torrent several times would change what one pass measures.
  - A warm-up changes neither.
- **Why a time floor and not a pass count:** a count large enough for the trail case, say 10, would cost every case of 30–50 µs per torrent 10 passes, 0.15–0.25 s per case. A time floor costs those cases two extra passes. It also covers warming that depends on time as well as warming that depends on passes.

## Tests (`crates/filter/tests/props.rs`)
- **`the_warm_up_is_one_pass_and_then_one_at_the_budget`** checks the count:
  - `WARM_UP_S` is 50 µs × 512 torrents, and `BUDGET_SET` is 512;
  - at 50 µs per torrent or more, a case warms for two passes;
  - at 30 µs it warms for three, and at 0.9 µs for 57;
  - with half the torrents, the time halves, which checks the µs-to-seconds conversion;
  - a first pass of a full second, as an index build might take, doesn't count;
  - a pass that reads no time stops at the cap.
- **`a_case_still_warming_decides_once_warm`:**
  - The timed passes from the 2026-12-04 job's attempt 2, as the log rounds them, read past `DRIFT`: a spread of 29%, against 15% (the job read 19% from its unrounded passes).
  - So do the same passes in a model that falls 12% a pass, down to 0.7 µs. The model matches the job to within 0.05 µs.
  - The model warmed by `warm_up` reads all seven passes at 0.7 µs, with a spread under 1%.
- **Local mutants** (not committed) that each fail a test here:
  - dropping the µs-to-seconds factor: both tests fail;
  - stopping after the first warm-up pass: both tests fail;
  - counting the first pass toward the floor: the first test fails.
- **Local runs** (the unlisted Xeon, release, 3 runs of `budget` after this change, on a shared host):
  - The trail case read at its third-fastest pass:
    - 1.0 µs over a fastest of 1.0 (spread 0%), after 43 warm-up passes;
    - 0.9 over 0.9 on each of three attempts, after 55, 42 and 54;
    - 1.3 over 1.2 (8%), after 39.
  - Those spreads are read from the log's rounded passes.
  - The case never flagged. One run took three attempts, because the host was busy during the mixed-set cases.
  - Each run failed on held mixed-set cases at about 50–53 µs. That's this CPU's known skew against the calibration (`2026-11-21-X-filter-budget-remeasure.md`, `2026-11-28-X-filter-budget-drift.md`), so it says nothing about CI. CI's `filter budget` job is the check that counts.

## Owns
`crates/filter/tests/props.rs` (the budget test and its helpers) and this file.
