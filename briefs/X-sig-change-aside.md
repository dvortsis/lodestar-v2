# X-sig-change-aside: a new payload signature puts its stored matches aside at once
**Model:** Opus. **Branch:** `slice/X-sig-change-aside`. **PR title:** `X-sig-change-aside: <title>`.

## What
- A change to the content filter's payload signatures (one added by a report, a confirmation or an import of signatures) puts the stored torrents it matches aside to be judged at once, as a user rule change does since #1555 and a pack switch-on does since #1560.
- The same for an override entry whose effect changes by the clock (an expiry, or leaving shadow mode), if step 0 finds it in scope.
- The runner sends the details by message. No file on any branch holds them.

## Spec
- `runner/standards.md` (the bar; `/security-review` and a fresh second read);
- `docs/security/v1/README.md` §5;
- decisions of X-sec-S4-07-10-12-13 (#1555), X-pack-switch-prompt (#1560) and X-pack-switch-prompt-b (#1564).

## Owns (component level)
- `crates/store/src/**`, `crates/filter/**`, `crates/pipeline/src/**`, `crates/pipeline/tests/**`, `crates/search/src/**`, `crates/store/tests/**`;
- `docs/decisions/*-X-sig-change-aside.md`.

## Timing
- **Step 0 now:** the plan, owns, size and tests. No code before the runner's ruling.
- **The build starts from main after #1564 merges.** It shares store `filter.rs` and the core re-judge.

## Process
- `.claude/skills/steward/SKILL.md`.
- `ready-local` before the first push, and every push waits for the runner's hygiene review.
- Then `ready <PR> <full sha>`. The runner merges.
