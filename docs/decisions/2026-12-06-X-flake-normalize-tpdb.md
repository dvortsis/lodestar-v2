# X-flake-normalize-tpdb decisions (#1352)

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
- **The fix:** the walk records a private key in shared state (a `Cell<bool>` held by the visitors and seeds), and `has_private_key` returns it whether the walk ends in `Ok` or `Err`. A key found before an error still counts: `Value` reads it first, and fails on it, before reaching the later error.
- **The walk now follows `Value`'s own rule** (the fresh review; the runner was told). That rule, from serde_json 1.0.154 (`value/de.rs`, `visit_map` and `KeyClassifier`):
  - only an object's **first** key is treated specially;
  - it counts when its **decoded** text equals the token exactly. It matches in `visit_str` and `visit_string`, so an escaped key counts too.
  - What the walk used to do instead, wrong both ways:
    - It counted only an unescaped key. So `0{"\u0024serde_json::private::RawValue":0,"data":[]}`, an escaped root key, still tripped the harness with this branch's first fix: "invalid type: integer `0`, expected raw value". Reproduced on the built `tpdb` harness. The existing seed `private_raw_value_key_escaped.json` never caught it, because its key sits inside `data`, where the plugin skips escaped keys, so it never reached `second_reader`. That seed was never the evidence the old comment said it was.
    - It counted any key starting with the prefix, at any position. With "found before an error counts", that would also have skipped the "plugin accepted what serde_json refuses" assert after a non-first or prefix-only key, weakening `tpdb` and `stashdb`.
  - Now: an object's first key whose decoded text equals `RawValue`'s token, or `Number`'s, in case `arbitrary_precision` is ever unified into the fuzz build. Escaped or not.
  - A second seed: `fuzz/seeds/tpdb/private_raw_value_key_escaped_root.json`.
- **The three harnesses that share the module** (`tpdb`, `stashdb`, `json`) build, and pass over all their seeds: 13, 5 and 4. A private token as a later key, or a key that only starts with the prefix, is compared through `Value` again, and passes.
- **Checked without nightly.** The fuzz crate builds on stable as plain libFuzzer binaries, which run seed files once each.
  - Built with `main`'s `private_key.rs`, `tpdb` fails on the out-of-range seed with CI's own message.
  - With the first fix alone (unescaped keys only), it fails on the escaped-root seed.
  - With the whole fix, both pass.
  - `cargo fuzz` and nightly aren't installed in this session.
- `crates/sources-feeds/tests/tpdb.rs` reads its own fixtures (`tests/fixtures/tpdb`), not `fuzz/seeds`, so the seed doesn't reach it. It stays green.
