# X-logscrub-fix-2 decisions (#1270)

- **Fixes LOGSCRUB-03, LOGSCRUB-04, LOGSCRUB-05 and LOGSCRUB-06** (important, log redaction; the free-text URL and credential scrubber in `crates/log/src/url.rs`). Detail is held.
- **A stricter second reading that can only hide more.**
  - `url::scrub_text_slow_with` runs the usual reading, then the same reading with wider credential and URL rules on (`wide::strictly`, gated by `wide::needs_strict`).
  - Words the strict output no longer holds are hidden from the usual output (`only_more`), which never shows a word its first argument hides.
  - The usual reading is unchanged.
- **Checked against `main`:** across 1,771,912 generated and random lines, the output hides less in none and more in 94,829. The comparison was run outside the repository.
- **Tests:**
  - `a_credential_s_value_shows_no_more_in_any_context`
  - `a_name_after_a_percent_escape_hides_its_value`
  - `a_bearer_token_runs_past_an_ipv6_host`
  - `a_value_after_a_query_shows_no_more_than_alone`
  - `malformed_escapes_are_text`
  - `hiding_a_url_s_rest_hides_only_more`
  - `the_strict_reading_hides_only_more`
  - new units in `scrub_text_is_linear`.
- **Cost.** A line the strict reading applies to costs about twice as much, still linear. `scrub_text_is_linear` takes about 60 s in a debug build; its sizes stay, so it stays as sensitive.
