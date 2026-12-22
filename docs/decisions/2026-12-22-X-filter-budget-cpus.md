# X-filter-budget-cpus decisions

The `filter budget (§20.8)` job scales each time it measures to one reference processor. Two processors that GitHub's hosted machines use had no entry in the table (`ENGINE_SPEED` in `crates/filter/tests/props.rs`), so their jobs were scaled by the calibration alone. That read them 6 to 8% too high, and the check failed twice on changes that don't touch the engine: on 2026-12-19 (50.3 µs, a Xeon 6975P-C) and on #1658 (50.6 µs, a Xeon 6973P-C).

- **Two entries, by the file's own rule** (2026-10-30-F-filters-xcpu.md and the comment on `ENGINE_SPEED`): each job's mixed time ÷ its calibration, ÷ the same on the reference EPYC 7763 at the same code; the skew is the median. The figures come from every `filter budget` job among the last 400 CI runs, 2026-12-17 to 2026-12-22, all on rustc 1.100.1. The run numbers are in the table.

  | Processor | Jobs | Mixed ÷ calibration, median (range) | ÷ 4.140 = skew |
  |---|---|---|---|
  | EPYC 7763 (reference) | 43 | 4.140 (4.05–4.39) | 1 |
  | Xeon 6973P-C | 8 | 4.516 (4.42–5.08) | 1.091 |
  | Xeon 6975P-C | 26 | 4.456 (4.33–4.57) | 1.076 |

- **No job was left out,** the two failed ones included. Without them the medians would hardly move.
- **What it changes:** a job on one of the two reads lower than before, by 6 to 7%. #1658's re-measured case would read 47.0 µs instead of 50.6, and the one of 2026-12-19 47.3 µs instead of 50.3. On the reference and on the listed models, nothing changes.
- **Unchanged:** the owner's 50 µs, every case, the calibration, the re-measure rules and every other entry. An unlisted processor is still scaled by the calibration, with a warning. This is a measurement change the runner decides (`docs/owner-decisions.md` §2.26).
- **The tests that needed an unlisted model** used the 6973P-C's name. They now use a made-up one, with the same figures.
- **Follow-up (`X-filter-budget-rederive`):** the file asks for all its figures to be re-derived when the toolchain changes, and it has since: 1.99.1 then, 1.100.1 now. Over the same runs, the reference reads 4.140 instead of 4.02 and calibrates at 11.07 µs instead of 10.59 (median); the 9V45's skew would be 0.888 instead of 0.944, the 9V74's 0.915 instead of 0.922, the 8573C's 1.134 instead of 1.097 and the 8370C's 1.050 instead of 1.038. That makes most readings stricter, the 9V45's by about 11%, so it comes after the engine has more room.
