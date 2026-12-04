# X-log-url-scrub-prop decisions (#1267)

- **A run the wide rules hide up to the next `://` now accounts for a percent-encoded magnet inside it, in their first pass as well as the second.**
  - **Before:** the wide rules' first pass (`wide::scrub_pass` with `encoded` false) starts spans at raw magnets only and leaves percent-encoded ones to the second pass. When it hid everything from a `://` up to the next one, the "a magnet in what's hidden gets its own span" rule (B-log1) looked only for raw magnets. So in `://magnet%3A%3F…%26dn%3D<name>&tr=udp://tracker.example/a`, the hidden run took the tracker URL's scheme along with the magnet. The second pass then saw only `://tracker.example/a`, a URL with no scheme, and showed its host. A magnet anywhere else is never shown.
  - **Now:** a raw magnet in the run, with no hard stop between it and the next `://`, still gets its own span, as before; it keeps priority, as its span reads its display name. With none, in the first pass, the last such encoded magnet goes with the hidden run, to the magnet's end (`magnet_span`), tracker URL included. The first pass hides more.
  - **Why the encoded one isn't left whole for the second pass:** a credential's name before it (`://token=magnet%3A…`) made the first pass's credential rules cut the value at the tracker's scheme, and the second pass then never saw a magnet.
  - Found by `magnets_keep_no_secret`. The minimal case is committed as a regression line. `a_hidden_run_takes_an_encoded_magnet_whole` covers it with `://token=` and `://key%3D` in front, double encoding, and a hard stop before the tracker. `a_raw_magnet_keeps_priority_in_a_hidden_run` covers a raw magnet followed by an encoded one.
- **The finder is separate from the one that extends a URL's span (`in_span`),** so each one's searches only move forward and every byte is scanned once.
- **Unchanged:**
  - A plain URL after a hidden run keeps its host (`a://b&tr=udp://h/` still shows `h`). Only a magnet's tracker is all torrent.
  - A `&tr=http://u:p@…` tail already lost its userinfo, before this change and after.
  - Stage 1 (`scrub_text_floor`) still doesn't know encoded magnets. `only_more` takes the wide rules' hiding into the output.
- A related shape is tracked separately.
