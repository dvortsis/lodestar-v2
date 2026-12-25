# X-files-tab-matched decisions

- **The Files tab lists a file the search matched even when the torrent flags it as padding.** Such files are hidden unless "Show padding files" is on, so a result could say a file matched and the tab not show it. The matched file is marked and its folder open, like any other match. Other files flagged as padding stay hidden.
- **Only the matches the server names:** `matched_files` holds at most 20 positions (`MATCHED_FILES`, `crates/api/src/search.rs`), while the result shows the full count. A flagged match past the 20th isn't marked, and stays behind "Show padding files".
- **A search can match such a file on purpose.** The file index leaves out only what counts as padding by the shared rule (`lodestar_classify::payload::honoured_padding`), not everything a torrent flags. A flagged file that is really content can be found, so the tab has to show it. Since schema v10 (`2026-12-21-X-index-bytes.md`) a search can also match a file marked hidden (BEP 47); the tab already listed those.
- **A folder's size counts what the tab lists in it,** as before, so it includes a matched file flagged as padding.
- **The tab's own text filter still applies** to matched files: it hides only what the reader asks it to.
