# X-bench-open-vocab: The size bench can generate real-shaped file lists, and CI watches that profile

**Model:** Sonnet (bench scaffolding following the existing generator). **Kind:** helper.

## Why
X-index-bytes step 0 found that the real 47M store's torrent index is about 140 B a torrent above what the synthetic corpus projects to (entry 2: 658.6 B a torrent against a 560 B line). The cause is content: about 62 % of real rows (one source) carry full file lists of about 37 files, whose rare file-name words each cost index bytes. The 50k CI size gate (`ci.yml` `size-report --gate`) uses the synthetic generator, whose vocabulary is closed, so it can't see this growth.

## Do
1. In `bench/src/synth.rs`, add an opt-in profile, `--vocab open` on `size-report` (and anywhere else `Generator` is configured), alongside the default. Its goals:
   - a share of rows (default 62 %) carries a full file list. File counts follow a heavy-tailed distribution with a mean of about 37.
   - File and folder names draw words from an open vocabulary: a Zipf-like distribution over a very large word space, generated deterministically from the seed, plus realistic tokens (episode codes, years, resolutions, codecs, extensions), so rare words appear at a realistic rate.
   - It is deterministic for a seed, and the default profile's output is byte-identical to today's, so the existing gate's numbers don't move.
   - Document the parameters, and say where each default came from (the step-0 numbers above). Mark anything assumed as assumed.
2. In `ci.yml`, beside the existing gate, add a **warn-only** step: `size-report --torrents 50000 --vocab open --summary …`. It prints bytes per torrent into the job summary and never fails the job. Say in the PR that it becomes a gate once a real run calibrates it (runner ruling, 2026-12-21). `ci.yml` is a shared file under `.github/`: make the edit, and name it in the PR description. The runner reviews it.
3. Report in the PR: bytes per torrent at 50k and at 200k with `--vocab open` against the default, and how the gap compares with real data's ~140 B.

## Owns
`bench/src/synth.rs`, `bench/src/bin/size-report.rs` (the flag only), bench tests, the one new step in `.github/workflows/ci.yml`, and this slice's placement entry in `runner/slices.yaml`.

## Done when
- The default profile is unchanged: a test compares a seed's output before and after.
- The open profile is deterministic: a test runs one seed twice.
- CLAUDE.md's Rust checks pass, and CI is green. The new step is visible in the job summary.
