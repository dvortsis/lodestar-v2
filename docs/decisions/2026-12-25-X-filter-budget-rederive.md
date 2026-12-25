# X-filter-budget-rederive decisions (#1734)

The figures by which the `filter budget (§20.8)` job scales its times to the reference processor are measured again (`crates/filter/tests/props.rs`). `2026-12-22-X-filter-budget-cpus.md` asked for it: the toolchain had moved from rustc 1.99.1 to 1.100.1, and some listed processors read low, the EPYC 9V45 by about 10%. X-filter-perf-1223 (#1699) has made the room for it.

- **The jobs:** every `filter budget` job of the CI runs from 2026-12-24 to 2026-12-25T07:45Z whose code holds #1699, 22 in all, on rustc 1.100.1. One job was left out: #1699's own on an EPYC 9V74 (run 51446828160, started on 2026-12-23 and run again on the 24th), which reads 3.609. With it the 9V74's entry would be 0.907. The 0.899 without it is the stricter one, so it stays. The run numbers are in the table in `props.rs`.

  | Processor | Jobs | Mixed ÷ calibration, median (range) | Skew before, on the new calibration | Skew now | Slowest held case with it, µs |
  |---|---|---|---|---|---|
  | EPYC 7763 (reference) | 8 | 3.919 (3.852–3.958) | 1 | 1 | 44.8 |
  | EPYC 9V45 | 7 | 3.312 (3.103–3.486) | 0.951 | 0.845 | 46.0 |
  | EPYC 9V74 | 3 | 3.525 (3.521–3.581) | 0.929 | 0.899 | 44.5 |
  | Xeon 6973P-C | 1 | 4.074 | 1.051 | 1.040 | 44.5 |
  | Xeon 6975P-C | 3 | 4.070 (4.010–4.112) | 1.037 | 1.039 | 44.1 |
  | Xeon 8573C | 0 | | 1.105 | 1.092, from the engine before #1699 | |
  | Xeon 8370C | 0 | | 1.045 | 1.010, from the engine before #1699 | |

  "Before, on the new calibration" is the old skew × 10.665 ÷ 10.59, which gives the same times as before.
- **The reference** (its 8 jobs): the typical calibration is 10.665 µs (was 10.59), the fastest 10.59 (was 10.45), and the mixed set's ratio 3.919 (was 4.02). It still reads its raw times.
- **What it changes:** the 9V45 reads 12% more than before and the 9V74 3% more, the 6973P-C 1% more. An unlisted processor, and the core's worst case (15 ms), read 1.3% more. The 8573C reads 1.2% more and the 8370C 3.4% more. So the check is stricter there. The 6975P-C reads 0.2% less.
- **Not measured on today's engine: the Xeon 8573C and the Xeon 8370C.** No job ran on one. Their entries come from their jobs since 2026-12-17 on the engine before #1699, all on rustc 1.100.1, none left out (runner). The reference over the same time: 54 jobs, ratio 4.147, calibration 11.06 µs. The last factor turns a skew taken at that calibration into one for today's 10.665 µs.

  | Processor | Jobs | Dates | Mixed ÷ calibration, median (range) | ÷ 4.147 | × 10.665 ÷ 11.06 = skew |
  |---|---|---|---|---|---|
  | Xeon 8573C | 39 | 2026-12-17 to 12-23 | 4.696 (4.572–4.964) | 1.132 | 1.092 |
  | Xeon 8370C | 9 | 2026-12-18 to 12-22 | 4.345 (4.227–4.415) | 1.048 | 1.010 |

  - The figures before, 1.105 and 1.045 on the new calibration, are 1.2% and 3.4% more lenient. The 1.134 and 1.050 in `2026-12-22-X-filter-budget-cpus.md` only look more lenient still: they belong to a calibration of 11.07 µs, and come to 1.093 and 1.012 here.
  - Both stay until a job on today's engine exists.
- **The Xeon 6973P-C's entry rests on one new job.** The old one, 1.051 on the new calibration, came from 8 jobs. The new one is taken so that every processor with a job on today's engine is measured on it (runner).
- **Jobs without X-filter19-fix-c (#1712) count too** (runner, under two conditions, both met):
  - at least two of the reference's jobs hold both changes: 6 of 8 do;
  - the two groups' medians differ by less than the jobs of one processor do. On the reference, both changes: 3.907 (6 jobs, 3.852–3.958); #1699 alone: 3.932 (2 jobs, 3.923–3.941). On the 9V45: 3.264 (3 jobs, 3.220–3.438) and 3.317 (4 jobs, 3.103–3.486).
- **Three measured processors have fewer than five jobs,** so their entries are provisional and each of their jobs says so: the 9V74, the 6973P-C and the 6975P-C. The 8370C's no longer is: it has nine, though on the engine before #1699.
- **Every provisional processor is measured again once it has five jobs** (runner). A job that goes red on one of them alone is checked against its own calibration first. It's never answered by raising the 50 µs.
- **The factor 10.59 ÷ 11.07 is gone** from the two Xeon 697xP entries. Their entries come from the same jobs as the reference's now.
- **A green job doesn't cover two cases that are over 50 µs on the reference:** an always-adult source's find read as found and as Adult (up to 52.3 µs), and that find's two judgments together (up to 54.8). They aren't held to it because the budget is per judgment, and each of them is one judgment read twice (X-commit-rejudge-reuse, `2026-11-06-X-commit-rejudge-reuse.md`). The job reports them, as before. That file gave the first as 46.8 µs, under the budget by a thin margin, and suggested telling the owner. Both are over 50 now, and the runner tells the owner with 1.0.
- **Unchanged:** the owner's 50 µs and the 15 ms, every case, the calibration itself and the re-measure rules. This is a measurement change the runner decides (`docs/owner-decisions.md` §2.26).
