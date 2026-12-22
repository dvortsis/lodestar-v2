# X-warm-log-events decisions (#1627)

The start's index warm-up (`2026-12-20-X-cold-search-503.md`) was written without its log lines, because their UI labels needed a size budget the runner hadn't granted. This file supersedes that file's "Not logged yet" bullet. These are the runner's calls, flagged to the owner under `docs/owner-decisions.md` §2.19.

## What the warm-up logs
- **`search.index_warmed` (Info, once per start)** when the serving index's warm-up ends, however it ends:
  - `bytes`: bytes of fast-field columns read into the page cache;
  - `columns`: the columns read whole in every segment, `none` or a prefix of `files.size,torrents.id,files.torrent` (`Warmed::whole_columns`). A column the index doesn't have (an older schema, or a file index with no segments) has nothing to read, so it counts as whole; `bytes` shows what was really read;
  - `capped`: it stopped at its byte cap, `WARM_AT_MOST`;
  - `stopped`: the handle stopped, or a swap retired the index, before it finished;
  - `elapsed_ms`: from the thread's start to the end of its reads.
  - It's logged from the serving index's warm-up thread (`rebuild.rs` `spawn_warmer`, through `warm::ended`), so a tool that calls `SearchIndex::warm` itself logs no `search.index_warmed`.
- **`search.index_warm_failed` (Warn)** when a step fails and the warm-up ends there:
  - `step`: `open` (a column's handles couldn't be opened), `read` (a column's bytes couldn't be read) or `start` (the thread couldn't start);
  - `column`: the column's name as in `columns`, or `none` for `start`;
  - `error`: the error's kind only, never its message, which can name a path. An I/O error logs its `ErrorKind` (`io:PermissionDenied`), including one Tantivy wraps when it opens a column. Any other Tantivy error logs `tantivy`, because its text isn't logged (`log_events::error`).
  - A failed `open` or `read` is followed by `search.index_warmed` with what was read before it. A failed `start` has no `search.index_warmed`.
- **A thread that can't start still doesn't fail the start.** Its error was dropped before; now it's logged.
- **The message and the Settings labels say "read-ahead", not "warm-up".** `docs/ui-glossary.md` gives "Warming up" (预热中) to the status pill's first phase after a start, so the Settings labels are "Search index read-ahead ended" and "Search index read-ahead failed" (预读), and the events' messages say "read-ahead" too. Both messages are neutral about the outcome, because the fields carry it: an ended line can follow a failure or a stop with `bytes=0`. The event ids and the code keep "warm".
- **The 50M gate rerun reads `search.index_warmed`** for the acceptance test that `2026-12-20-X-cold-search-503.md` describes: `bytes`, `columns`, `capped` and `elapsed_ms`, against the time of the first search.

## Tests
- `warm::tests::the_end_is_logged_with_what_it_read` and `a_failed_step_is_logged_with_its_column_and_kind` capture the two events' lines through the lib test binary's only log sink and check every field. `an_open_error_logs_its_kind_without_its_text` checks the open error's kinds.
- The sink keeps only these two events. Every other event in that binary goes nowhere, as it did with no subscriber.

## Size budget (runner's grant)
- **"Settings logging event names, search" goes from 2956 B to 3178 B.** The two events' English and Chinese labels measure 3146 B by `npm run size:ci`, 190 B over the old budget. The runner granted the measured size plus 32 B under `docs/owner-decisions.md` §2.26, which makes performance and UX changes to owner-set numbers the runner's call. The chunk loads only when Settings → Logging lists search events.
