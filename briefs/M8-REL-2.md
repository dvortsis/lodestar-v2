# M8-REL-2 (runner brief, 2026-11-28; for a Duet-owned slot)

- **Slice:** M8-REL-2. Opus, core: relevance judging and the ranking gate.
- **Branch:** `slice/M8-REL-2` from current `main`.
- **PR title (exact):** `M8-REL-2: Public real-name judgment set from openly licensed sources, baseline, in the CI relevance job`
- **Drive the PR with** `.claude/skills/steward/SKILL.md`.
- **Ready signal:** a PR comment whose first line is `ready <full sha>` (runner-state `DUET-SLOTS.md`). Only the runner merges.

## Goal
A second committed judgment set with real names, taken only from openly licensed sources. It gets a baseline and is gated in CI's relevance job, next to the synthetic set.

## Read first
- `docs/plan/2026-11-06-m8-hardening.md`, OQ2 and the M8-REL-2 section.
- `docs/decisions/2026-11-06-runner-planning-wave-answers.md`, row M8 OQ2. That's the decision: "A committed set built only from openly licensed names, plus a held-out set judged on the import host, with only aggregates committed." This slice is the committed half.
- `docs/decisions/2026-10-22-R-relevance.md`. Judge from the ideal ranking, never from today's ranking.
- `docs/decisions/2026-11-12-M8-REL-1.md` and `bench/src/bin/relevance.rs`, for the formats and `--dir`.
- Architecture §8 and §17.

## Rules
- **Licence first.**
  - Use only names whose licence allows redistribution: public-domain or CC-licensed works, Linux and BSD distributions, open-source releases, and similar.
  - Record each source and its licence in a `SOURCES.md` inside `bench/relevance/real/`.
  - No adult content, no copyrighted release names and no scene or pirate release names. Nothing from the owner's corpus: no names or hashes from any soak, pilot or import.
- **Judgments come from the ideal ranking.** Write the judgments before you run the ranker, and commit them in that order: judgments first, then the baseline. That way the history shows they weren't fitted to the output.
- **Size:** big enough to measure (aim for at least 40 queries), small enough to review. Don't let the PR pass about 1,500 changed lines; if it would, split it and ask the runner.
- **The CI edit is one step only:** in ci.yml's `relevance` job, add `relevance --dir bench/relevance/real --gate` next to the existing step. Change nothing else in ci.yml.
  - X-ci-test-shard merged at 3fb5eed3, so main's ci.yml has a literal test matrix now.
  - Any ci.yml change gets the runner's `/security-review`.
- **The baseline and the gate threshold** follow the synthetic set's method. If you need a different tolerance, ask the runner at step 0, as a PR comment starting `runner question:`.
- **Owns:** `bench/relevance/real/**`, the one ci.yml step, and `docs/decisions/*-M8-REL-2.md`. Ask the runner before touching anything else.
- **Tests:** the set loads, every judged hash or id in it exists in the set's own corpus file, and the gate fails when a known-good result is removed.
- **Night rule:** no CPU load tests 06:00Z–15:00Z. A relevance run isn't a load test.

## Step 0
Before building, post as a PR comment (open a draft PR) or through the Duet chat:
- the source list with licences;
- the query count;
- the corpus format.
Then wait for the runner's go.
