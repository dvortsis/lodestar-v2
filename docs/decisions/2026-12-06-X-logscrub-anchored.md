# X-logscrub-anchored decisions (#1365)

- **Follows up LOGSCRUB-09** (important, log redaction; the free-text URL and credential scrubber). Detail is held.
- **The scrubber hides more forms of credential values.** The new reading's output is merged with `only_more`, as each level's is, so the output never hides less than `main`; levels 0 to 5 and their gates are unchanged. It stays linear in the line's length.
- **Over the 16,517 benign lines** (the event catalogues rendered as log lines, the golden fixtures and other crates' test strings), a handful of lines hide more; listed with the detail.
- **Cost (release, against `main`):** plain lines about +0.05 µs; coloured lines about +0.46 µs and lines with non-Latin text about +0.25 µs. Over the worst lines measured (64 KiB and 1 MiB of repeated generated units, 74 in all) it stays linear; most are within 2 times `main`, and the rest are lines `main` reads on its fastest path, where this adds tens of milliseconds per MiB.
- **Checked against `main`:** across 3,481,277 lines (the benign set, and the generated and random sets of earlier rounds), the output hides less on none and more on 531,793, and the strict reading's levels give `main`'s output on every line. The comparison was run outside the repository.
- **The log check** (runner's grant) refuses more ways around the typed logging macro, each with a passing and a refused case.
- **Tests:**
  - `a_credential_value_hides_in_generated_form_1` to `_8` (new)
  - `words_after_a_credential_name_read_as_before`, `a_credential_name_in_code_reads_as_before`, `a_line_hides_no_less_than_before` (new)
  - `scrub_text_is_linear_over_generated_units` (new)
  - the log check's new `SecretPath` and `Paths` tests
  - **Mutation-checked:** with each rule of the reading reverted on its own, a test fails.
