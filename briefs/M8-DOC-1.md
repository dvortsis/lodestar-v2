# M8-DOC-1 (builder brief, 2026-12-11)

**Slice:** M8-DOC-1 (its runner/slices.yaml entry is on main). Docs. Fresh Opus review.
**Branch:** `slice/M8-DOC-1` from current `main`.
**PR title (exact):** `M8-DOC-1: docs/relevance.md (new) and docs/query-language.md at 1.0`
**Owns:** `docs/relevance.md`, `docs/query-language.md`.

## Source
docs/architecture.md §8 and §13; the code as it stands on main (crates/search: tokenizer, query parser, ranking, regex via RX-2; M8-REL-2's relevance work and its decisions files under docs/decisions/). These are developer/contract docs, not the user guide.

## Do
1. `docs/query-language.md`: bring it to 1.0 — every operator, field, range, phrase, negation, regex (RX-2: syntax, limits, how it's verified, timeouts), errors the parser returns and their codes, and examples. Each statement must match the code on main: cite the file or test that proves it. Where the doc and the code disagree, the code wins and the doc says so; if the code looks wrong, report it (don't change code).
2. `docs/relevance.md` (new): how ranking works at 1.0 — the scoring, field weights, boosts and tie-breaks, the relevance gate's corpus and metric (M8-REL-1/2), and how to run it. Same rule: cite code and tests; numbers from the code or decisions files, never invented.
3. Plain and short; tables where they help. No Rust build needed beyond reading; don't run benchmarks.
