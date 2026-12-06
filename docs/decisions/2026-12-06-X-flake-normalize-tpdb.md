# X-flake-normalize-tpdb decisions

Two test-only fixes for `main`'s red CI run on 3e7e5f41 (the runner's blocker review, 2026-12-06T09:33Z). No production code changes.

## `test (ubuntu-latest, lib)`: `long_words_read_in_parts`
- **Root cause: a test bug**, as the runner found. The proptest glues `head`, a number and `tail` into one word, then looks each part up by its hash. When `tail` is the same word as `head` (`y0y`, or `po0po`), the lookup finds `head`'s token at position 0 first, so it reports 0 for the tail.
- **The fix:** the tail is looked up among the tokens after the number. The property is unchanged: the parts read side by side at positions 0, 1 and 2. Cases with equal words stay in, rather than being filtered out with `prop_assume!`.
- **The minimal case as a plain unit test:** `a_glued_word_whose_ends_repeat_reads_in_parts` (`y0y`).
- **Check:** with the old lookup and 300,000 cases, the proptest fails with `head = "po", num = 0, tail = "po"`. With the fix it passes.
- The proptest regression file (`crates/filter/proptest-regressions/normalize.txt`) is left alone: it's X-filter12-fix's.

## `fuzz (shard 3)`: the `tpdb` harness's `second_reader`
- **Root cause, as the runner found and confirmed here.** `private_key::has_private_key` (`fuzz/fuzz_targets/common/private_key.rs`) returned `false` for anything `serde_json` couldn't read.
  - The input (`fuzz/seeds/tpdb/private_raw_value_key_then_bad_number.json`) has the private key `$serde_json::private::RawValue`, then a number with an exponent out of range later in the same object.
  - The walk saw the key, failed on the number, and `unwrap_or(false)` threw the key away.
  - `second_reader` then compared through `serde_json::Value`, which reads the private key as a raw value first and fails with "invalid type: floating point …, expected raw value". The harness took that for the plugin accepting what `serde_json` refuses.
- **The fix:** the walk records a private key in shared state (a `Cell<bool>` held by the visitors and seeds), and `has_private_key` returns it whether the walk ends in `Ok` or `Err`.
  - A key found before an error still counts. The rule that only an unescaped key counts is unchanged: only a borrowed key (no escapes) sets it.
  - A document with a private key that `serde_json` can't read through is then skipped by the comparison through `Value`, like any document with a private key. `Value` misreads such a document anyway.
- **The three harnesses that share the module** (`tpdb`, `stashdb`, `json`) build, and pass over all their seeds: 12, 5 and 4.
- **Checked without nightly.** The fuzz crate builds on stable as plain libFuzzer binaries, which run seed files once each.
  - Built with `main`'s `private_key.rs`, `tpdb` fails on the new seed with CI's own message.
  - With the fix, it passes.
  - `cargo fuzz` and nightly aren't installed in this session.
- `crates/sources-feeds/tests/tpdb.rs` reads its own fixtures (`tests/fixtures/tpdb`), not `fuzz/seeds`, so the seed doesn't reach it. It stays green.
