# X-logscrub-anchored decisions (#1365)

- **Follows up LOGSCRUB-09** (important, log redaction; the free-text URL and credential scrubber). Detail is held.
- **The scrubber hides more forms of credential values.** The new reading's output is merged with `only_more`, as each level's is, so the output never hides less than `main`. The levels hide what `main` hides, and more only where the new name parts appear. It stays linear in the line's length.
- **Over the 16,517 benign lines** (the event catalogues rendered as log lines, the golden fixtures and other crates' test strings), a handful of lines hide more; listed with the detail.
- **Cost (release, against `main`):** plain lines about +0.05 µs; other lines up to about +0.5 µs. Over the worst lines measured (64 KiB and 1 MiB of repeated generated units) it stays linear, at up to about 20 times `main` and about +0.2 s per MiB.
- **Checked against `main`:** across 3,581,277 lines (the benign set, the generated and random sets of earlier rounds, and a set of generated lines with the new name parts), the output hides less on none and more on 612,173, and with the earlier name parts alone the levels give `main`'s output on every line. The comparison was run outside the repository.
- **The log check** (runner's grant) refuses more ways around the typed logging macro, each with a passing and a refused case. It may refuse a local name that shares one of the logging crate's other names (accepted).
- **Tests:**
  - `a_credential_value_hides_in_generated_form_1` to `_9` (new)
  - `words_after_a_credential_name_read_as_before`, `a_credential_name_in_code_reads_as_before`, `a_line_hides_no_less_than_before` (new)
  - `the_reading_by_names_does_bounded_work_per_byte` and `scrub_text_is_linear_over_generated_units` (new)
  - the log check's `log_check_case_1` to `_4` and other new `SecretPath` cases
  - **Mutation-checked:** with each rule of the reading reverted on its own, a test fails.
