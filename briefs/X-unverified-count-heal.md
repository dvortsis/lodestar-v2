# X-unverified-count-heal (builder brief, 2026-12-08)

**Slice:** X-unverified-count-heal (runner/slices.yaml). Opus, core (store, on-disk state). A fresh Opus reviewer checks it.
**Branch:** `slice/X-unverified-count-heal` from current `main`.
**PR title (exact):** `X-unverified-count-heal: Heal the kept usenet unverified count if it drifts`
**Owns:** `crates/store/src/unverified.rs`, `crates/store/tests/unverified_cap_index.rs`, `docs/decisions/2026-12-08-X-unverified-count-heal.md`.

## Source
`docs/decisions/2026-11-24-runner-records-r17.md` (from #1099) and X-unverified-cap-index's decisions file. V16 keeps the unverified count with triggers. It is exact on every path today, but unlike `count(*)` a count that drifted too high would never correct itself and would evict below the cap. This is a gate before usenet writes default on.

## Do
1. Step 0 (yourself): read the store code and V16. Choose a bounded recount or check that heals the count (for example, on open, or when the cap evicts, recount within a bounded cost). Write the choice and its cost in the decisions file.
2. **No migration.** If the fix needs a schema change, stop before writing code and return the question: schema V20 is reserved for another slice, and only the builder can assign a version.
3. Never weaken an existing assertion. Add tests: a count forced high heals; a correct count is untouched; eviction never goes below the cap. Property test if it fits the existing file.
4. No fixed sleeps. Checks: CLAUDE.md "Before pushing" Rust checks (fmt, clippy -D warnings, `cargo test --workspace` once before the push).
