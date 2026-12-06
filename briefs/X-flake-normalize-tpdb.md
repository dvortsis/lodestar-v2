# X-flake-normalize-tpdb: two test-only fixes for main's red CI run (blocker review 2026-12-06T09:33Z)

- **Kind:** core, Opus. **Branch:** `slice/X-flake-normalize-tpdb` from fresh `origin/main` (≥ ea6ab569). **PR title:** `X-flake-normalize-tpdb: Two test-only fixes for main's lib and fuzz failures`.
- **Owns:** `fuzz/fuzz_targets/common/private_key.rs`, `fuzz/fuzz_targets/tpdb.rs` (only if needed), `fuzz/seeds/tpdb/*` (one new seed), `docs/decisions/*-X-flake-normalize-tpdb.md`.
- **Runner grant:** in `crates/filter/src/normalize.rs`, the `long_words_read_in_parts` proptest only (X-filter12-fix owns the rest of `crates/filter/**`; the runner tells that session). No production code changes anywhere.

## 1. `test (ubuntu-latest, lib)`: `long_words_read_in_parts` (crates/filter/src/normalize.rs)
- Failure: `left: Some(0), right: Some(2): y0y`; minimal input head = "y", num = 0, tail = "y".
- Root cause (runner): a test bug. When `tail` equals `head`, `at(&tail)` finds the first token with that hash, which is `head` at position 0.
- Fix: make the check unambiguous. Either filter out cases where the two words are equal (`prop_assume!(head != tail)`), or look the tail up among the tokens after the number. Keep what the property means. Add the minimal case as a plain unit test.

## 2. `fuzz (shard 3)`: `tpdb` harness, `second_reader` assert (fuzz/fuzz_targets/tpdb.rs:44)
- Failure: "the plugin accepted what serde_json refuses: invalid type: floating point `1.5555555555555554e+34`, expected raw value at line 1 column 111".
- Input (base64, from the job log): `MO+7v3siZGF0YSI6eyIkc2VyZGVfanNvbjo6cHJpdmF0ZTo6UmF3VmFsdWUiOjE1NTU1NTU1NTU1NTU1NTU1NTU1NTU1NTU1NTU1NTU1NTU1LjU1NTU1NTU1NTU1NTU1NTU1NTU1NTU1MDU1NTU1NTU1NSwiaWRsdWUiOjE1NTU1NTU1NTU1NTU1NTU1NTU1NTFFMDU1NTU1NTU1NTU1NTU1NTU1LCJpZCI6MzE2MzE2fX0=`, i.e. a caps byte, a BOM, then `{"data":{"$serde_json::private::RawValue":<float>,"idlue":<number with an exponent out of range>,"id":316316}}`.
- Root cause (runner; confirm it): `private_key::has_private_key` returns `false` for anything serde_json can't read. Here the walk sees the private key, then fails on the out-of-range number later in the same object, so `unwrap_or(false)` throws away the key it already found. `second_reader` then compares through `Value`, which reads the private key as a raw value and errors with "expected raw value".
- Fix: a private key seen before an error still counts. For example, the walk records "found" in shared state (a `Cell<bool>` in the seed/visitor) and `has_private_key` returns it whether the walk ends in `Ok` or `Err`. Keep the existing rule that only an unescaped key counts. Add the input above as a seed under `fuzz/seeds/tpdb/` and check that `crates/sources-feeds/tests/tpdb.rs` (which reads the seeds) stays green. Run `cargo +nightly fuzz run tpdb` on the seed if the toolchain is there, or a plain test of `has_private_key` on the input if not.
- Check the other harnesses that use `common/private_key.rs` (`grep -rn private_key fuzz/fuzz_targets`) still compile and pass.

## Rules
- Test and harness code only. No production behaviour changes, no fixed sleeps, nothing skipped or quarantined.
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p lodestar-filter` and the sources-feeds tpdb test, and a fuzz build if you can (`cargo +nightly fuzz build tpdb`).
- A decisions file naming both root causes. Self-review per `.claude/skills/steward/SKILL.md`, then message the runner `ready` with the head sha.
