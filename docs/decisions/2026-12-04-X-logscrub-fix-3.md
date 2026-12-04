# X-logscrub-fix-3 decisions (#1290)

- **Fixes LOGSCRUB-07** (important, log redaction; the free-text URL and credential scrubber in `crates/log/src/url.rs`). Detail is held.
- **A second level of the strict reading that can only hide more.**
  - The strict reading (`wide::strictly`) now has levels. Level 1 is the strict reading as it was.
  - Level 2 adds wider rules for the escapes, separators and tokens the credential rules read.
  - Named HTML character references are read from a fixed list (`wide::NAMED_REFERENCES`), case-sensitive as in HTML: whitespace, the characters escapes and quotes are made of, and HTML's legacy forms without `;` for the five that have one. A name not on the list stays text. Numeric references take leading zeros and up to seven digits.
  - `url::scrub_text_slow_with` merges the usual reading with each level in turn (`only_more`), each level gated by `wide::needs_strict`. A wider level may read past what a narrower one hid, so neither stands in for the other.
- **Checked against `main`:** across 2,721,912 generated and random lines, the output hides less in none and more in 76,854. The comparison was run outside the repository.
- **Tests:**
  - `the_strict_reading_hides_only_more`, which now also checks against the first level's merge
  - `a_bearer_token_shows_through_no_decoration`
  - `a_name_between_control_sequences_hides_its_value`
  - `a_name_after_a_percent_escape_hides_its_value`
  - `the_second_strict_level_is_read_only_where_it_can_hide_more`
  - `a_bearer_token_s_bracket_runs_within_its_bound_and_line`
  - `a_cut_ends_on_a_character_boundary`
  - new units in `scrub_text_is_linear`.
- **Cost.** A line the second level applies to is read once more, still linear. The crate's debug test run takes about 75 s, most of it `scrub_text_is_linear`.
