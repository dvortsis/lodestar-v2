# X-logscrub-cut decisions

- **Follows up LOGSCRUB-10** (important, log redaction; the free-text URL and credential scrubber). Detail is held.
- **The scrubber hides more forms of credential values.** The change only adds to what one reading hides, and that reading's output is merged with `only_more` as before, so the output never hides less than `main`. The levels of the first reading are unchanged. It adds no loop and stays linear in the line's length.
- **B-27** (test only): a property's generator now builds only the lines the property describes. Its failing seed is pinned.
- **Over the benign set** (677,196 distinct lines of the repository's own text: code, tests, fixtures and docs), nothing changes.
- **Cost (release, against `main`):** plain lines 0.395 to 0.430 µs against 0.407 to 0.436 µs; other lines within about ±0.3 µs; the worst lines measured (4 KiB, 64 KiB and 1 MiB of repeated generated units) 0.61 to 1.10 times `main`, linear.
- **Checked against `main`:** across 3,377,196 lines (the benign set, and generated, random and code-like sets), the output hides less on none and more on 264,868, all of them generated. The comparison was run outside the repository.
- **Tests:**
  - `a_credential_value_hides_in_generated_form_10` (new)
  - a pinned seed for `a_credential_value_hides_in_generated_form_7`
  - `a_credential_name_in_code_reads_as_before`, with its generator narrowed and a pinned seed
  - **Mutation-checked:** with the change reverted, `_7` (on its pinned seed) and `_10` fail; with the generator as it was, `a_credential_name_in_code_reads_as_before` fails.
