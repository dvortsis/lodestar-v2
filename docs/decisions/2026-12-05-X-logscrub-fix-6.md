# X-logscrub-fix-6 decisions (#1332)

- **Fixes LOGSCRUB-09** (important, log redaction; the free-text URL and credential scrubber). Detail is held.
- **A fifth level of the strict reading** (`wide::fifth`, gated by `wide::needs_strict(text, 5)`) reads more separator and escape forms between a credential's name and its value. Its output is merged with `only_more`, as each level's is, so it never hides less than `main`; levels 0 to 4 are unchanged. It stays linear in the line's length.
- **Fast path.** Lines with an arrow, an arrow character or a look-alike dash leave it.
- **Cost.** A line the fifth level's gate passes and the fourth's doesn't is read twice more: about 6 to 23 µs against 0.4 to 1.6 µs on `main`. A line the fourth level already reads costs 1.7 to 1.9 times `main`'s. Lines made of arrow characters or look-alike dashes leave the fast path and cost about 37 to 88 times `main`'s, still linear (the pattern accepted for `->` in X-logscrub-fix-5). Plain and coloured lines keep the fast path. The other worst lines measured cost 1.4 to 3.0 times `main`'s here, and up to 4.0 times in the runner's review, and stay linear.
- **Checked against `main`:** across 3,259,517 lines (generated for this finding, and the earlier generated and random sets), on the head before the last change, the output hides less in none, and levels 0 to 4 give the same output and gates as `main` on every one; the final head was checked again on 159,520 of those lines (the sets generated for this finding, a sample of the others, and the benign set), with the same result. Over the 16,517 benign lines, nothing changes. The comparison was run outside the repository.
- **Tests:**
  - `a_name_decorated_in_any_order_hides_its_value`, `a_control_sequence_s_bytes_before_a_separator_hide_nothing`, `a_value_after_a_broken_osc_hides` and `a_bearer_token_after_an_escaped_osc_hides` (new)
  - `a_glued_name_hides_its_value_as_the_plain_one`, with more separators and stray quotes or space before them
  - `a_bearer_token_hides_however_it_is_framed`, with more joiners, at 4,096 cases
  - the escaped-OSC generator, with more terminator forms
  - `the_fast_path_matches_both_stages`, with more atoms
  - `scrub_text_is_linear`: units composed from parts for the new forms; `scrub_text_is_linear_with_many_words_before_one_run` (new)
