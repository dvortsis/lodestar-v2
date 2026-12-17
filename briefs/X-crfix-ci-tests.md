# X-crfix-ci-tests: Code review: TEST-04, TEST-05, TEST-06 and INFRA-08 fixes (important, CI, fuzz and size gate)

Runner brief, 2026-12-17. Opus, core: CI fuzzing depth, the compiler pin and the performance gates. From the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32). Slot 2. The runner sends each finding's text by message.

- **Branch:** `slice/X-crfix-ci-tests` from current main. **PR title:** `X-crfix-ci-tests: Code review: TEST-04, TEST-05, TEST-06 and INFRA-08 fixes (important, CI, fuzz and size gate)`.
- **Owns:**
  - `.github/workflows/**`;
  - `fuzz/**`, except `fuzz/seeds/metainfo/**` (another slice is working there);
  - `web/.size-limit.mjs`, `bench/**`, `packaging/docker/Dockerfile`;
  - `docs/decisions/*-X-crfix-ci-tests.md`.
  - Granted for INFRA-08: `rust-toolchain.toml`.
  - Anything else goes to the runner first. The test in `crates/api/tests/insights.rs` that names the Insights budget isn't owned: propose its change at step 0.
- **Spec:** `runner/standards.md`, `docs/architecture.md` §3 and §10.1, `fuzz/README.md`, `docs/decisions/2026-11-05-X-fuzz-1105.md`, `docs/decisions/2026-10-22-P-release.md`, `docs/owner-decisions.md` §2.99 (ci.yml changes get a fresh review and `/security-review`).

## Scope
1. **TEST-04:** CI fuzzing.
   - Cache `fuzz/corpus/<target>` between runs.
   - Keep each target's `-max_len`, `-timeout` and `-malloc_limit_mb` in one small table under `fuzz/`, which CI reads.
   - Seed the targets that have no seeds from the crates' existing test vectors.
   - The nightly run gives each target ten minutes, or what fits its time limit.
   - PR CI time must not grow materially: state the measured job times.
2. **TEST-05:** the detail drawer's size gate and its stated budget disagree. The number is the runner's call under §2.26. The architecture and standards records are the runner's records PR, not this slice. At step 0, propose the figure, with the drawer's measured size on main and whether a reduction is cheap.
3. **TEST-06:** a relative performance check. Until the 10M runner covers PRs, compare the 200k `search-bench` run to a committed baseline with a tolerance (as `relevance` does), and say whether it should be a required check. Make the Insights budget test assert its budget in a release run (nightly), or rename it so it doesn't claim a budget it doesn't check. Confirm first what M8-PERF-1/3 already cover.
4. **INFRA-08:** pin the Rust toolchain to an exact version in `rust-toolchain.toml`. The Dockerfile reads it, or CI asserts the two agree, and the release jobs use it. A bump goes by PR. Propose the version at step 0: the CI stable in use today. Name every job whose compiler changes.

## Step 0
Confirm each finding still holds on main. Then reply to the runner with:
- each item's design;
- the measured CI time effect;
- the toolchain version and the jobs it changes;
- the drawer figure;
- the file list.

Wait for the go.

## Rules
- No fixed sleeps: condition waits need deadlines of at least 10 s.
- Pin actions by SHA as the workflows do. No `pull_request_target`. No new secrets.
- Run `/security-review` and a fresh second read before ready (owner-decisions §2.99).
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
