# X-aud-filters-gb decisions

Audit finding F-022 (runner records r50): a size typed in the Filters editor read `KB`/`MB`/`GB`/`TB` in 1,024s, so a rule typed as `size:>10GB` didn't hide what the search bar's `size:>10GB` finds. The rulings below are the runner's, from the slice brief.

## Supersedes
- **`docs/decisions/2026-11-22-X-units-typed.md`'s "the filters API's rule editor" under *Stored*, for typed input only.** What the user types in the Filters editor now reads with `Units::Typed`, as the search bar does (architecture §10.12). Stored rule text, and everything that reads it, keeps `Units::Stored` unchanged.

## The editor reads as typed
- **One reading for everything the editor sends** (`query` in `crates/api/src/filters.rs`): a rule and its `unless`, an *Always allow* entry, an override's query and scope, an exception's query, a classification rule, and the live test's draft (`POST /filters/test`). Preview, apply and the test read the same text the same way, so what a preview shows is what's applied.
- **What's stored is `to_query()`, in bytes or IEC units** (§10.12's canonical stored text). Both readings and every release read it the same way, so neither an upgrade nor a rollback moves a rule typed after this change. A typed `size:>10MB` is stored as `size:>=10000001`.
- **Existing rules are unchanged.** Stored text is still read with `lodestar_filter::load::rule_query` (`Units::Stored`), and no change rewrites another rule's text. A rule stored before FX-6-I9 as `size:<1GB` still holds what's under 1 GiB.
- **Confirming a pack override sends its stored `unless` as its AST reads, written out** (`confirm_as_set`). The confirm goes through the same set as a typed override; sending the stored text itself would read a `KB`…`TB` bound in it as typed. The API writes override rows with `to_query()`, so for those this sends the same text as before; for any other row it keeps the bound where it was.
- **A query that fits as typed but is over 2,048 bytes once written out is refused** as `400 query_syntax`, as saved searches are (X-units-typed). Stored, it wouldn't parse when the rules load, and a rule of yours that doesn't read holds every torrent back.
- **`GET /filters` lists a row stored before typed units as it reads** (`listed`): where a stored query, `unless`, allow entry, override query or scope, exception query, classification rule or pack override `unless` reads differently as typed than as stored (a `KB`…`TB` bound), it's listed as its stored AST written out, in bytes or IEC units. Clients send listed text back (the pack override editor resends its `unless`; an API client may resend a rule to change its action), and that text is now read as typed: listed as stored, a `size:<1GB` resent would move by about 7%. Listed this way it reads the same both ways, and the list shows what the row does. Such a row is listed whole in `to_query()`'s canonical form, not only its sizes. A row both readings agree on is listed as stored, unchanged. A row near the 2,048-byte limit can write out past it; sent back, that text is refused as `query_syntax` rather than read with another size, so the row is retyped instead.

## Not changed
- Rows both readings agree on are listed as stored, so a typed `size:>10MB` shows as `size:>=10000001`. Showing the typed echo (`to_query_typed()`) there, as saved searches do, is left to a later slice: it changes `GET /filters` for every client.
- No web change: the editor already sends the text as typed, and nothing in it describes size units.

## Files outside the brief's list (runner's grants)
- `crates/api/tests/golden/filters_overview_full.txt`: regenerated with `LODESTAR_BLESS=1`. The one change is the override query the golden adds as `size:>1GB`, now stored as `size:>=1000000001` (typed: more than 1,000,000,000 bytes) instead of `size:>1GiB`.
- `docs/query-language.md`: the "Saved filter rules keep their meaning" paragraph. A rule typed in **Filters** now reads its units as typed, like the search bar, and is stored in bytes or `KiB`…`TiB`; rules saved before keep their stored reading and are listed as they read.

## Tests
- `a_typed_rule_reads_the_set_the_same_search_reads` (property test): for any typed `size:`, `largest:` or `piece:` clause, in every unit spelling, with comparisons, ranges and `file:(…)`, the editor's AST is the one `/search` runs (`search::request_ast`), and its stored text loads as that AST under both readings.
- `a_typed_size_rule_hides_what_the_same_search_finds`: on an indexed library at 10 MB and 10 MiB, the rule typed `size:>10MB` puts aside exactly what the search bar finds, is stored canonical, and judges as typed, with its `unless`.
- `a_stored_rule_keeps_its_reading_when_the_editor_changes_another`, `confirming_an_override_keeps_its_stored_unless_reading`, `a_query_too_long_once_written_out_is_refused`, `a_stored_row_is_listed_as_it_reads_so_resending_it_keeps_its_set` (every listed kind) and `a_listed_row_past_the_limit_is_refused_when_sent_back` cover the last four bullets of *The editor reads as typed*.
