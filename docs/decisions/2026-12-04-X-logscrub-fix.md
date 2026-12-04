# X-logscrub-fix decisions

- **A URL whose start the free-text scrubber hid now goes whole.** A last pass (`url::hide_hidden_schemes`) hides the rest of each such URL: its host, path, userinfo and query. It runs over `scrub_text`'s output and over each reading the output is merged from. It treats two forms as a URL whose start is hidden:
  - A `://` with no scheme of its own after a marker (`[redacted]`, `[hidden]`, taken from the scrubber's constants). Only whitespace, line breaks included, or a credential's separators (`:`, `=`, `"`, `'`) may stand between. Without a scheme a `://` is never read as a URL again, so nothing else would hide what follows it.
  - An `@` right after a marker that has no shown scheme before it (`[redacted]@host/…`). The host after a URL's own hidden userinfo still shows (`https://[redacted]@host/…`), as before.
- **Where the URL ends.** It ends where the scrubber's free-text URLs end (`url_char`), past its userinfo (`userinfo_in_text`, the same look-ahead) and an IPv6 host (`past_ipv6`). A marker inside it is skipped whole. A span that is already all markers and their joins is left as it is.
- **Whitespace.** "Whitespace" is Rust's `char::is_whitespace`: Unicode `White_Space`, so the line and paragraph separators (U+2028, U+2029), the no-break space and the ideographic space count, alongside `\r\n` and tabs. A percent-encoded line break (`%0A`) is text, not whitespace: it stays in a value.
- **A marker in the input counts too.** A literal `[redacted]` before a `://` in the logged text hides the URL after it. That only hides more.
- **Hides more than before, never less.**
  - A URL after a run hidden up to the next `://` loses its host now (`a://b&tr=udp://h/a` reads `a://[redacted]://[redacted]`), where before it kept it.
  - The output of that hidden run can't be told from a hidden credential's value, so keeping the host isn't safe. Three tests that pinned the old output now pin the new one.
  - `hiding_a_url_s_rest_hides_only_more` checks that the pass never shows a word the scrubber without it hides.
  - Each reading still reads the wide output as it was, before the pass, so a credential's name in it still hides its value.
- **Cost.** One forward scan, each `://` searched once (`Next`), with the existing bounded userinfo look-ahead. `scrub_text_is_linear` gains units for the new pass.
