# X-logscrub-fix-4 decisions (#1303)

- **Fixes LOGSCRUB-07 follow-ups** (important, log redaction; the free-text URL and credential scrubber). Detail is held.
- **A third level of the strict reading that can only hide more.**
  - Levels 1 and 2 are unchanged. Level 3 (`wide::strictest`) reads the line again; its output is merged into the earlier levels' with `only_more`, gated by `wide::needs_strict`.
  - At level 3 the credential rules also read the line the way a viewer shows it (`wide::normalised`): escapes as the byte they stand for, control sequences gone, look-alike quotes as `"` and other spacing as a space, read twice so an escape written with escapes reads too. A map from each of its bytes back to the line places each cut, widened to whole characters.
  - Level 3 also reads a few more forms of a `Bearer` token and its separators and frames. In the viewer's reading, where a control sequence taken out leaves `bearer` glued to what followed, the token is read from there.
  - Named references for punctuation (`wide::SYNTAX_REFERENCES`) and any other name with its `;` are read at level 3.
- **Fast path.** A line that holds a reference or a backslash escape can leave `plain_line`'s fast path, since level 3 may read a separator or a name in it; so can one whose control sequences, taken out, join `bearer`, `lsk_` or `lsf_`. A path segment that starts like an escape (`\U`, `\t`, `\e`) takes the slow path too.
- **Checked against `main`:**
  - Across 3,121,912 generated and random lines, the output hides less in none and more in 360,437. The comparison was run outside the repository.
  - Over 16,517 benign lines (the event catalogues rendered as log lines, the golden fixtures and other crates' test strings), it hides more in 18, all `Bearer {placeholder}` format strings, and less in none. No field name or line structure is hidden.
- **Cost.** A line the gate passes is read once more, in linear time; the release cost per line is in the PR description. The debug-build run of `scrub_text_is_linear` takes longer (82 s here before; with the new control-sequence linear test beside it, the two take about 150 s together); its sizes are unchanged.
- **Tests:**
  - `a_decorated_name_hides_its_value_as_the_plain_one`
  - `a_bearer_token_hides_however_it_is_framed`
  - `a_long_bracketed_bearer_token_hides_whole`
  - `the_third_level_s_text_maps_back_in_order`
  - `the_strict_reading_hides_only_more`, which now also checks against the first two levels' merge
  - `scrub_text_is_linear_after_a_control_sequence`, and new units in `scrub_text_is_linear`.
