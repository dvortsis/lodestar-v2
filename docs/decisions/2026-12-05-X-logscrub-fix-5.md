# X-logscrub-fix-5 decisions (#1311)

- **Fixes LOGSCRUB-08** (important, log redaction; the free-text URL and credential scrubber). Detail is held.
- **A fourth level of the strict reading that can only hide more.**
  - Levels 0 to 3 are unchanged. Level 4 (`wide::fourth`) reads the line again with every level-3 rule and the ones below; its output is merged into the earlier levels' with `only_more`. A wider level may read past what a narrower one hid, so the third level keeps its own reading rather than changing it.
  - A credential's name may be closed by a bracket (`]`, `>`, `)`, `}`) as by a quote, may have `+` before its closing quote, and may take `=>` as its separator. After the separator, the name's own closing quote and a second separator are passed over before the value; an empty quoted value with the value straight after it reads that value.
  - In the viewer's reading, characters a viewer doesn't show (`wide::invisible_len`: zero-width and joining characters, direction marks and controls, invisible operators, variation selectors, the byte-order mark and the soft hyphen) are taken out, as control sequences are; corner-bracket quotes read as `"`; `\a` reads as BEL where a control sequence ends.
  - An escaped OSC's terminator may be escaped too: after an escape that stands for ESC, the `\` is read as one escape on its own (a reference with its `;`, otherwise the shortest), not chained to what follows.
- **Gate and fast path.** `wide::needs_strict(text, 4)` passes the forms above (`wide::fourth_forms`) in the line or in its viewer's reading, a character a viewer doesn't show, a corner-bracket quote, or a `]` on a line the third level reads. A line whose control sequences or characters a viewer doesn't show, taken out, join `bearer`, `lsk_` or `lsf_` at either level leaves the fast path.
- **Checked against `main`:** across 3,321,912 generated and random lines, the output hides less in none and more in 52,866; over the 16,517 benign lines, more in 7 (format strings where a `}` or `)` stands before `:` or `=`) and less in none. Levels 0 to 3 give the same output and gates as `main` on every line checked. The comparison was run outside the repository.
- **Tests:**
  - `a_framed_name_hides_its_value_as_the_plain_one`
  - `a_control_sequence_cut_off_at_the_line_s_end_is_read_safely`
  - `a_decorated_name_hides_its_value_as_the_plain_one`, with more quote, control, padding and separator atoms
  - `the_fast_path_matches_both_stages`, with more atoms
  - `scrub_text_is_linear`: its keyword units are composed from parts, and it has units for each new joint.
