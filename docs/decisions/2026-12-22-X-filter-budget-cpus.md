# X-filter-budget-cpus decisions (#1659)

The `filter budget (§20.8)` job scales each time it measures to one reference processor. Two processors that GitHub's hosted machines use had no entry in the table (`ENGINE_SPEED` in `crates/filter/tests/props.rs`), so their jobs were scaled by the calibration alone. Against what the reference reads today, that was about 4% too high on the Xeon 6973P-C and 2.5% on the 6975P-C. The check failed twice for it on changes that don't touch the engine: on 2026-12-19 (50.3 µs, a 6975P-C) and on #1658 (50.6 µs, a 6973P-C).

- **Two entries.** Each job's mixed time ÷ its calibration, ÷ the same on the reference EPYC 7763 at the same code; then the median. The figures come from every `filter budget` job among the last 400 CI runs, 2026-12-17 to 2026-12-22, all on rustc 1.100.1. The run numbers are in the table.

  | Processor | Jobs | Mixed ÷ calibration, median (range) | ÷ 4.140 | × 10.59 ÷ 11.07 = skew |
  |---|---|---|---|---|
  | EPYC 7763 (reference) | 43 | 4.140 (4.05–4.39) | 1 | |
  | Xeon 6973P-C | 8 | 4.516 (4.42–5.08) | 1.091 | 1.044 |
  | Xeon 6975P-C | 26 | 4.456 (4.33–4.57) | 1.076 | 1.030 |

- **Why the last factor** (found in review): the gate divides by `CALIB_TYPICAL_NS`, the reference's calibration in November, 10.59 µs. The reference now calibrates at 11.07 µs. Without the factor, both models would read about 4% lower than the reference does for the same case, and the gate would be too lenient on them. With it, they read about 1% high.
- **No job was left out,** the two failed ones included.
- **What it changes:** a job on one of the two reads 2 to 3% lower than before. #1658's re-measured case would read 49.1 µs instead of 50.6, and the one of 2026-12-19 49.4 µs instead of 50.3. The room to 50 is thin on every processor (the reference reads about 48.3 µs for that case), so the engine needs more of it. On the reference and on the listed models, nothing changes.
- **Unchanged:** the owner's 50 µs, every case, the calibration, the re-measure rules and every other entry. An unlisted processor is still scaled by the calibration, with a warning. This is a measurement change the runner decides (`docs/owner-decisions.md` §2.26).
- **The tests that needed an unlisted model** used the 6973P-C's name. They now use a made-up one, with the same figures.
- **Follow-up (`X-filter-budget-rederive`, queued by the runner):** the file asks for all its figures to be re-derived when the toolchain changes, and it has since: 1.99.1 then, 1.100.1 now. Over the same runs, the reference reads 4.140 instead of 4.02 and calibrates at 11.07 µs instead of 10.59; the 9V45's skew would be 0.888 instead of 0.944, the 9V74's 0.915 instead of 0.922, the 8573C's 1.134 instead of 1.097 and the 8370C's 1.050 instead of 1.038. Until then the other models read low, the 9V45 by about 10%. A full re-derivation makes the gate stricter there, so it comes right after the engine has more room. It also takes the factor out of these two entries.
