# X-filter-clock-aside: filter changes that come with time take the put-aside path

A filter change made in Settings goes through the put-aside and gate paths (X-sig-change-aside, #1555's rule put-aside, the core gate). This slice makes filter changes that happen with the passage of time go through the same paths, driven by a scheduler tick. The runner sends the specifics by message at launch; they don't go in a file, commit, PR, comment or test name until the runner says so.

- **Branch:** `slice/X-filter-clock-aside` from the latest `main`. PR title `X-filter-clock-aside: Apply time-driven filter changes through the put-aside path`.
- **Model:** Opus (filter, store, concurrency). A fresh Opus reviewer and /security-review before ready.
- **Owns (the runner confirms at step 0):** name the exact files at step 0. Expect parts of `crates/store/src/rules.rs` or `crates/store/src/filter.rs`, the api filters path, a pipeline or binary tick, their tests, and `docs/decisions/<date>-X-filter-clock-aside.md`. Not `crates/store/src/snapshots*`, `crates/store/src/pairs.rs` or `pair_key.rs` (slot 6), nor `crates/cluster/**` (slot 4), without a runner grant.
- **Public text:** describe the behaviour as a feature, in general terms. Neutral test names. No contrast words (now, as before, no longer, previous, unchanged, still, instead of, supersedes, replaces, removed, stricter). The runner reviews the wording before the first push.
- **Step 0:** read the runner's message, then reply with a plan: each time-driven change you find, the path it takes, the tick (where it runs, how often, what it costs), any on-disk change, owns, tests and size. Write no code before the ruling.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.
