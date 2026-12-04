# X-logscrub-fix-2 decisions (#1270)

- **The free-text scrubber reads a line a second time, strictly, and hides what that reading hides too.**
  - `url::scrub_text_slow_with` runs its usual reading, then the same reading with three wider rules on (`wide::strictly`). The words the strict output no longer holds go from the usual one (`only_more`).
  - The usual reading is the same as before, so the merged output only hides more than it did. `hiding_a_url_s_rest_hides_only_more` checks it.
  - The wider rules sit in a reading of their own because each one hides text that later readings look at for credential names.
- **The strict reading's rules:**
  - **A name after a percent escape.** The credential rules (`wide::secret_cuts`) also read the line with each escape that comes before a name's character blanked to spaces: `%XX`, `%25XX` encoded twice, and a JSON `\uXXXX` or `%uXXXX`. A name glued to an escape then has its value hidden as it would alone. An encoded `=` or `:` right after a credential's name is its separator and is kept. A malformed escape (`%3`, `%G1`, a `%` at the end) is text.
  - **A `Bearer` token past an IPv6 host.** The `Bearer` token runs on past an IPv6 literal (`past_ipv6`), as a URL's host does.
  - **A URL where a credential's value starts.** When the text since the last span, with that span before it, ends on a credential's name and its separator (the URL's own `:` counts), the URL that follows is that value and goes whole. The check reads only the last span and the text since it, each once, so a line of URLs stays linear.
- **When it runs.** Only on lines where a strict rule can apply: a `%` or `\`, a `[` with `Bearer`, or two `://` or more (`wide::needs_strict`). Other lines are read once, as before.
- **Cost.**
  - The strict reading is the usual one again, so a line that needs it costs about twice as much, still linear.
  - `scrub_text_is_linear` gains units for the new rules: runs of escapes, URLs after a name, and plain URLs between short text.
  - That test now takes about 60 s in a debug build.
