# Politeness audit (M8-POL)

Every source plugin compiled into Lodestar 1.0, checked cap by cap against what architecture §18.1, §18.4 and §18.9 ask: per-host limits, back-off on errors, 429 and 503 (with `Retry-After`), and schedule windows. One row per plugin and cap, naming the test that proves it. A row without a test is a gap, and becomes an `X-*` slice before R-v1-cut (`docs/plan/2026-11-06-m8-hardening.md` §4.3).

Audited at `main` on 2026-12-11. Scope as `docs/owner-decisions.md` §2.93 (D1). The DHT crawler's load is G-v1-audits' bounded-load check (§2.85 D4), not this audit.

## How the tests work

All tests are in `crates/sources-plugins/tests/politeness_audit.rs`, unless a row names another file.

- **The plugin's real code path.** Each plugin runs, or is asked to look something up, through its own code. Its HTTP goes through the kit's `Client` and `HostLimiter`, with the limits its own policy gives it. It reaches a mock server at the `Fetch` seam, the same seam its contract tests replay fixtures on. Nothing touches the network.
- **The mock server** answers from the plugin's own recorded fixtures, or with the failures a row scripts. It records when each request arrived, and how many were in flight at once.
- **Time.** Tests run on tokio's paused clock, so a day of polls takes milliseconds. Waits are conditions with a 30 s real-time deadline. There are no fixed sleeps.
- **Each row can fail.** Each of the limiter's per-host bucket, poll gate, back-off and `Retry-After` handling was taken out by hand in turn. Every rate, back-off and `Retry-After` row then failed, as did every poll row but two. Those two, `clients_poll` and `torrent_cache_poll`, are held by the plugin's own wait as well, and their rows say so. With the identify runtime's wait between lookups taken out, `identify_pacing` failed. The other rows check a plugin's own cap (pages, quota, window, agents) directly.

## Caps every plugin shares

These are enforced in `crates/sources/src/manifest.rs` and `crates/sources/src/http.rs` for every plugin. Each plugin's rows below prove them through that plugin's own code.

| Cap | Value | Enforced in | Test |
|---|---|---|---|
| Declared caps match this audit | the values in the tables below | each plugin's `POLICY` | `declared_caps_match_the_audit_table` |
| Every plugin in the build is audited | 23 plugins | `catalogue.rs` | `the_audit_covers_every_plugin_in_the_catalogue` |
| No user setting loosens a cap | stricter side always wins, then the global floors | `manifest.rs` (`Policy::limits`, `Limits::floored`) | `no_user_setting_loosens_any_plugins_caps` |
| Global floors | at least 1 s between requests to a host, burst at most 4, poll at least 60 s, back-off base at least 1 s, at most 1 full scrape a day | `manifest.rs` (`floors`) | `the_global_floors_hold_every_plugin` |
| Back-off | after the *n*th failure in a row, at least `min(max, base × 2^(n−1))`; for 5xx, and 429 or 503 without `Retry-After` | `http.rs` (`backoff_delay`, `classify`) | each `<plugin>_backoff` row |
| `Retry-After` | 429 or 503 with `Retry-After` (seconds) blocks until then, capped at 24 h | `http.rs` (`classify`, `parse_retry_after`) | each `<plugin>_retry_after` row |
| Refusal | 401 or 403 blocks the host, until `Retry-After` or for the back-off's ceiling | `http.rs` (`classify`, `HostLimiter::record`) | `verdicts`, `host_wide_failures_in_a_poll_stay_on_the_host` (`crates/sources/src/http.rs`) |
| Response size | at most 16 MiB buffered; streamed bodies under the plugin's own cap | `http.rs` (`MAX_BODY`), `egress.rs` | `oversized_bodies_are_refused`, `a_body_over_the_plugins_cap_fails_closed_in_the_transport` (`crates/sources/src/egress_tests.rs`) |

## Feed and discovery plugins

"In 1.0" says whether the app registers the plugin (`crates/lodestar/src/services.rs`). "Off by consent gate" means it is registered but can't be turned on in this build, because its consent text isn't approved (`consent_text_approved`, `crates/pipeline/src/control.rs`). "Not registered" means it is compiled in and switched off: nothing in the app builds or runs it.

| Plugin | In 1.0 | Cap | Value | Enforced in | Test | Result |
|---|---|---|---|---|---|---|
| Academic Torrents (`academic`) | not registered | poll | 1 a hour | limiter poll gate | `academic_poll` | pass |
| | | per-host rate | 1 per 5 s | limiter | none: one request a poll, so the poll interval binds | n/a |
| | | back-off | 60 s to 6 h | limiter | `academic_backoff` | pass |
| | | `Retry-After` | honoured | limiter | `academic_retry_after` | pass |
| Internet Archive (`archive_org`) | not registered | poll | 1 a hour | limiter poll gate | `archive_org_poll` | pass |
| | | per-host rate | 1 a second | limiter | `archive_org_rate` | pass |
| | | pages a poll | at most 20 (500 rows each) | `archive_org.rs` (`MAX_PAGES`) | `archive_org_pages` | pass |
| | | back-off, first page | 60 s to 6 h | limiter | `archive_org_backoff` | pass |
| | | back-off, later pages | 60 s to 6 h | limiter | none | **gap G2** |
| | | `Retry-After` | honoured, on any page | limiter | `archive_org_retry_after`, `archive_org_page_retry_after` | pass |
| Nyaa (`nyaa`) | not registered | poll | 1 per 5 min | limiter poll gate | `nyaa_poll` | pass |
| | | per-host rate | 1 per 5 s | limiter | none: one request a poll | n/a |
| | | back-off | 60 s to 6 h | limiter | `nyaa_backoff` | pass |
| | | `Retry-After` | honoured | limiter | `nyaa_retry_after` | pass |
| Sukebei (`sukebei`) | not registered | poll | 1 per 5 min | limiter poll gate | `sukebei_poll` | pass |
| | | per-host rate | 1 per 5 s | limiter | none: one request a poll | n/a |
| | | back-off | 60 s to 6 h | limiter | `sukebei_backoff` | pass |
| | | `Retry-After` | honoured | limiter | `sukebei_retry_after` | pass |
| Prowlarr / Jackett (`prowlarr`) | off by consent gate | poll | 1 per 15 min, each indexer | limiter poll gate | `prowlarr_poll` | pass |
| | | per-host rate | 1 per 2 s, burst 2 | limiter | `prowlarr_rate` | pass |
| | | agents | indexers polled at most *agents* at once (setting 1 to 8, default 2) | `prowlarr.rs` | `prowlarr_agents` | pass |
| | | back-off | 60 s to 6 h, the list and each indexer on its own | limiter | `prowlarr_backoff`, `prowlarr_indexer_backoff` | pass |
| | | `Retry-After` | honoured, the list and each indexer on its own | limiter | `prowlarr_retry_after`, `prowlarr_indexer_retry_after` | pass |
| | | Usenet indexers | polled once an hour | `prowlarr.rs` (`USENET_POLL_EVERY`) | `usenet_indexers_are_polled_hourly_and_torrent_ones_as_before` (`tests/prowlarr_usenet.rs`) | pass |
| Download clients (`download_clients`) | not registered | poll | 1 a minute | `clients.rs` (its own wait) and the poll gate | `clients_poll` | pass |
| | | per-host rate | 1 a second, burst 4 | limiter | `clients_rate` | pass |
| | | exports a poll | at most 20 | `clients.rs` (`EXPORTS_PER_POLL`) | `torrents_over_the_export_budget_are_found_at_once` (`tests/clients.rs`) | pass |
| | | back-off, sign-in | 60 s to 1 h | limiter | `clients_backoff` | pass |
| | | back-off, list and exports | 60 s to 1 h | limiter | none | **gap G2** |
| | | `Retry-After` | honoured, on any request | limiter | `clients_retry_after`, `clients_list_retry_after` | pass |
| BEP 48 full scrape (`full_scrape`) | not registered | full scrapes | 1 a day per tracker host | limiter quota (`try_full_scrape`) | `full_scrape_daily_quota` | pass |
| | | across a restart | still 1 a day | `full_scrape.rs` (last attempt in plugin state) | `full_scrape_restart` | pass |
| | | schedule window | 01:00 to 07:00 | `full_scrape.rs` (`SCHEDULE`) | `full_scrape_window` | pass |
| | | per-host rate | 1 a minute | limiter | none: one request a day a host | n/a |
| | | back-off | 1 h to 1 day; only the base (1 h) is observable, because the daily quota keeps the host away longer than any later step | limiter | `full_scrape_backoff` | pass |
| | | `Retry-After` | honoured | limiter | `full_scrape_retry_after` | pass |
| | | reply size | 256 MiB, 10 min, 1 min stall | `full_scrape.rs` (`STREAM`) | `a_reply_over_the_plugins_cap_fails_closed` (`tests/full_scrape.rs`) | pass |
| Torrent caches (`torrent_cache`) | off by consent gate | lookups | 1 a minute per cache | `torrent_cache.rs` (`next_poll`) | `torrent_cache_poll` | pass |
| | | per-host rate | 1 per 10 s | limiter | none: one request a minute a cache | n/a |
| | | back-off | 60 s to 6 h; the cache is passed over meanwhile | limiter | `torrent_cache_backoff` | pass |
| | | `Retry-After` | honoured | limiter | `torrent_cache_retry_after` | pass |
| | | reply size | 8 MiB, 30 s, 10 s stall | `torrent_cache.rs` (`STREAM`) | `an_endless_reply_stops_at_the_byte_cap` (`tests/torrent_cache.rs`) | pass |
| Sonarr / Radarr webhooks (`arr`) | registered, off until enabled | outbound requests | none: it only receives | `arr.rs` | `arr_sends_nothing` | pass |

In every poll row the mock server is slow to answer (2 s), and the row checks that no more requests were in flight at once than the plugin's agents: one, or Prowlarr's setting.

## Lookup plugins

The identify plugins and the adult enrichers look things up when asked. None is registered in the 1.0 app: nothing outside tests builds an identify or adult-enrichment runtime for them. The adult enrichers (`tpdb`, `stashdb`) are also on hold.

Each lookup in the rate and failure rows uses a new plugin on a new state, sharing one limiter, so only the limiter paces it and no cached answer spares a request. TheTVDB keeps one plugin, as the runtime would: see note 3.

| Plugin | Per-host rate | Interval between lookups | Back-off | Tests | Result |
|---|---|---|---|---|---|
| AniDB (`anidb`) | 1 per 2 s | 2 s | 10 min to 6 h | `anidb_rate`, `anidb_backoff`, `anidb_retry_after`, `identify_intervals`, `identify_pacing`, `anidb_dump_once_a_day` | pass |
| AniList (`anilist`) | 1 per 2 s | 2 s | 60 s to 6 h | `anilist_rate`, `anilist_backoff`, `anilist_retry_after`, `identify_intervals`, `identify_pacing` | pass |
| Discogs (`discogs`) | 1 per 2.4 s | 2.4 s | 60 s to 6 h | `discogs_rate`, `discogs_backoff`, `discogs_retry_after`, `identify_intervals`, `identify_pacing` | pass |
| IGDB (`igdb`) | 1 a second | 1 s | 60 s to 6 h | `igdb_rate`, `igdb_backoff`, `igdb_retry_after`, `identify_intervals`, `identify_pacing` | pass |
| MusicBrainz (`musicbrainz`) | 1 a second | 1 s | 60 s to 6 h | `musicbrainz_rate`, `musicbrainz_backoff`, `musicbrainz_retry_after`, `identify_intervals`, `identify_pacing` | pass |
| Open Library (`openlibrary`) | 1 a second | 1 s | 60 s to 6 h | `openlibrary_rate`, `openlibrary_backoff`, `openlibrary_retry_after`, `identify_intervals`, `identify_pacing` | pass |
| PreDB (`predb`) | 1 per 2 s | 2 s | 60 s to 6 h | `predb_rate`, `predb_backoff`, `predb_retry_after`, `identify_intervals`, `identify_pacing` | pass |
| srrDB (`srrdb`) | 1 per 10 s | 10 s | 60 s to 6 h | `srrdb_rate`, `srrdb_backoff`, `srrdb_retry_after`, `identify_intervals`, `identify_pacing` | pass |
| Steam (`steam`) | 1 a second | 100 ms (the runtime's floor) | 60 s to 6 h | `steam_rate`, `steam_backoff`, `steam_retry_after`, `identify_intervals`, `identify_pacing` | pass |
| TMDB (`tmdb`) | 1 a second (declares 10; the floor wins) | 100 ms | 60 s to 6 h | `tmdb_rate`, `tmdb_backoff`, `tmdb_retry_after`, `identify_intervals`, `identify_pacing` | pass |
| TheTVDB (`tvdb`) | 1 a second | 1 s | 60 s to 6 h | `tvdb_rate`, `tvdb_backoff`, `tvdb_retry_after`, `identify_intervals`, `identify_pacing` | pass |
| Wikidata (`wikidata`) | 1 a second | 2 s | 60 s to 6 h: the search request, pass; the entities request, **gap G2** | `wikidata_rate`, `wikidata_backoff`, `wikidata_retry_after`, `identify_intervals`, `identify_pacing` | pass, except **gap G2** |
| ThePornDB (`tpdb`), on hold | 1 a second | none (not an identify plugin) | 60 s to 6 h | `tpdb_rate`, `tpdb_backoff`, `tpdb_retry_after` | pass |
| StashDB (`stashdb`), on hold | 1 a second | none | 60 s to 6 h | `stashdb_rate`, `stashdb_backoff`, `stashdb_retry_after` | pass |

- Rate, back-off and `Retry-After` are enforced by the limiter (`http.rs`). The interval between lookups is enforced by the identify runtime (`crates/pipeline/src/identify.rs`): `IdentifySource::new` sets it, never below the plugin's own interval or the 100 ms floor, and its run loop waits it out after each lookup. `identify_intervals` checks the interval it sets. `identify_pacing` runs the runtime on the paused clock, with its own interval set to nothing, and checks when it asked each plugin about four opened items. In that row the plugin's lookups only note the time and answer no match, and it accepts every kind of work, so one stored film serves every plugin; its manifest, terms, policy and interval are the plugin's own.
- Wikidata's back-off is proved for its first request, the search. A lookup that finds a match sends a second request, for the entities, and that one's back-off never grows: gap G2.
- `anidb_dump_once_a_day`: AniDB bans clients that fetch its title list more than once a day. The last fetch is kept in the plugin's state, so even a restarted plugin doesn't fetch it again within a day (`anidb.rs`, `DUMP_EVERY`).
- Some plugins add pacing of their own on top: Steam waits an hour after a failed list fetch (`a_failed_refresh_keeps_the_old_index_and_waits_to_retry`, `tests/steam.rs`), and Discogs paces to its plan's rate (`lookups_are_paced_at_the_plans_rate`, `tests/discogs.rs`).

## Gaps

| # | Gap | Plugins | Why | Next step |
|---|---|---|---|---|
| G1 | **User schedule windows are not enforced.** A window set in a source's settings is stored and shown, but no plugin is started or stopped by it. Only the full scrape keeps its own built-in window. | all but the full scrape | `docs/decisions/2026-11-02-SRC-14a.md`: `schedule.enforced` is always false, handed to scheduler v2 (§18.4). | An `X-*` slice before R-v1-cut, or the owner moves it to 1.1. No test can pass until it exists. |
| G2 | **A failing request after a successful one never backs off further.** When one poll or lookup sends a host more than one request (a client's list or an export after its sign-in, an Archive page after the first, Wikidata's entities request after its search), the later ones go through `Client::send`. A failure there backs the host off, but the next poll's or lookup's first request succeeds, and any success resets the host's failure count, so the back-off restarts at its first step every time. A client whose list keeps failing is asked about once a minute, for ever, not backed off to an hour; the Archive about once an hour, not backed off to six; Wikidata's entities request every 60 to 90 s, not backed off to six hours. A row that fails only that request shows it: `aim: "torrents/info"` or `aim: "page 2"` in `backoff_row`, or `aim: "wbgetentities"` in `lookup_backoff_row`. | `download_clients`, `archive_org`, `wikidata` | `HostLimiter::success`, which `record` and `record_poll` in `crates/sources/src/http.rs` call on any success: it resets the whole host. | An `X-*` slice: keep a failing request's back-off across other successes on its host, for every request sent through `send`, not only a poll's (a lookup has no poll unit to back off). Then add those three rows. |

The agents setting is also not enforced (same decision file), but it is not a gap here: every plugin's policy allows one agent, every plugin runs as one task, and each poll row shows at most one request in flight. Prowlarr runs its own *agents* setting, tested by `prowlarr_agents`.

## Notes

1. **Most plugins are compiled in but switched off.** The 1.0 app registers only the DHT, the Sonarr and Radarr webhooks, Prowlarr and the torrent caches, and the consent gate keeps the last two off in this build. The other plugins above are in the binary but nothing runs them. Their caps are still audited, because they ship.
2. **Moved to 1.1, not compiled as plugins:** IRC announce (`crates/sources-irc` has no plugin and nothing depends on it), and Nostr and Lemmy (parsers only, in `crates/sources-feeds`). Out of scope (§2.93 D1).
3. **TheTVDB keeps its sign-in.** Its rows use one plugin for every lookup, as the runtime has. The limiter starts a host's back-off over after any success on that host, so a plugin that signed in before each search would never back off past the first step. TheTVDB keeps its token for 25 days (`TOKEN_TTL`), so this doesn't happen.
4. **Per-host rate rows marked n/a** are for plugins that send one request to a host per poll interval or longer. The per-host bucket is still applied; the limiter's own tests prove it (`bucket_spaces_requests`, `crates/sources/src/http.rs`).
