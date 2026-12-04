# X-flake-suggest-close: The title-suggest close test doesn't time out on a slow runner

Runner brief, 2026-12-04. Opus, core: a test in the search crate's suggest index, which touches concurrency.

- **Branch:** `slice/X-flake-suggest-close` from current main. **PR title:** `X-flake-suggest-close: The title-suggest close test doesn't time out on a slow runner`.
- **Owns:** `crates/search/src/suggest/titles.rs`, `docs/decisions/*-X-flake-suggest-close.md`. Anything else goes to the runner first.
- **Spec:** `runner/standards.md`; CLAUDE.md "Multi-session work" (no fixed sleeps; condition waits with deadlines of at least 10 s).

## What failed
A Windows `test (windows-latest, lib)` job on #1278 (a PR that doesn't touch `crates/search`) failed in `suggest::titles::tests::close_waits_for_the_build_under_way_and_starts_no_other`: its 10 s wait for the builder to stop ran out. The test came with X-bench-scratch-race. No fix PR is open (`docs/owner-decisions.md` §2.18).

## Scope
1. Root-cause it. Read the test and the close path it exercises. Decide whether the wait is too tight for a loaded Windows runner (the build under way is slow), the test races its own setup, or close really can hang (a real bug).
2. If it's the test: make the wait condition-based with a deadline of at least 10 s and a margin that holds on the slowest runner, and make the build under way finish in bounded time (for example, a smaller build or a gate the test releases), so the deadline isn't racing CPU speed.
3. If it's the code: stop and bring the runner a design before you change production behaviour.
4. Show it holds: run the test in a loop (for example 200 runs, with the CPU loaded only outside 06:00Z-15:00Z) and report the failures before and after. Mutation check: the test must still fail if close starts another build or returns before the build under way ends.

## Step 0
Reply to the runner with the root cause and the fix (test or code) before you push. Small: no wait for a go unless it's a code change.

## Rules
- No fixed sleeps. Never skip or quarantine the test.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
