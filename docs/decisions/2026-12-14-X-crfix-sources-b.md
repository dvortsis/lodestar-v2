# X-crfix-sources decisions (part 2)

SRC-06 and WEBFEAT-03 (important, sources), from the 2026-11-13 full code review, and a follow-up from part 1's review. The runner made these calls by message. Part 1 is `2026-12-14-X-crfix-sources.md` (#1469).

## SRC-06: a source whose polls fail no longer reads as healthy
- **Each source's health now says what its own polls report** (`SourceHealth`, §18.1's "blocked by source" and §18.8's per-source health):
  - `pacing`: `ready`, `backing_off` or `blocked`, with `until` in unix seconds. It's the worst state over every host and polled unit the plugin's limiter tracks (`HostLimiter::worst`): blocked over backing off, and between two of the same, the one that lasts longer.
  - `last_status`: the last answer's class, `2xx`, `3xx`, `4xx`, `5xx` or `transport` for no answer. A request that was never sent (a block, no egress) doesn't change it.
  - `last_poll`: when the last poll was granted, in unix seconds.
  - `last_parse`: the last page's counts (`kept`, `skipped`) and why it stopped early (`stop`), as the parser's fixed code.
  - `last_failure`: why the last poll gave nothing, as a code:
    - `http_status`, `blocked`, `transport`, `egress`;
    - `no_items`: a page whose every item was skipped;
    - `api_error`;
    - `state_unsaved`: a poll time or Usenet entry couldn't be saved. Part 1 counted this; it shows while any such save still fails, and only when no poll failure is showing.
  - Nothing in health holds a URL, a status line, a body, a key or a unit's text: only counts, times and fixed codes.
- **How a plugin reports.** The plugin's client carries a shared `Report` (`Client::report`).
  - `Report::answered(&result)` records a failed answer.
  - `Report::parsed(kept, skipped, stop)` records a page and clears the last failure, unless every item was skipped.
  - `Report::failed(Failure)` covers the rest.
  - Nyaa and Sukebei, Academic Torrents, Internet Archive and Prowlarr (its list and each torrent indexer's page) report this way instead of discarding non-200 answers and parser summaries.
  - Prowlarr's Torznab API errors report `api_error`. Its Usenet pages report failed answers only.
  - Plugins not named here report nothing new, so their `last_parse` and `last_failure` stay null. Their `pacing`, `last_status` and `last_poll` still come from their limiter and client.
- **The pipeline keeps each running plugin's client** (`Kit::probe`) and reads the health when the sources are listed (`SourceStatus::plugin_health`). A plugin that never started shows nothing. A stopped one keeps what it last reported, but the Sources screen shows it only while the source runs.
- **The Sources screen.**
  - A running source whose `pacing` isn't ready shows "Blocked by the source" or "Waiting after failures" in its status pill, with the warning icon. It also says until when, through `formatDateTime`.
  - A running source with a `last_failure` gets a line naming it in words ("Last check: no answer from the source.").
  - An unknown code shows nothing, so an older screen copes with a newer server.
  - Runner's call (§2.19): the fields and the wording.
- **Not in this change.** Prowlarr's Usenet parse summaries aren't reported. No metric or log event changes, and `docs/metrics.md` is unchanged.

## WEBFEAT-03: the settings form starts from what was saved
- **`Source.config` returns the saved settings** (`sources.config.<plugin>`) for a source whose settings can be written. It's null otherwise, or when nothing is saved. It's the saved value, not the one the plugin was built with, so a save waiting for a restart shows what was saved.
- **It never carries a secret** (runner's condition). The server leaves out, at any depth (objects inside arrays too):
  - a setting the schema marks secret (`writeOnly`, `format: password`, or `x-secret`);
  - a setting whose name is credential-shaped: `apikey`, `api_key`, `passkey`, `token`, `password`, `passwd`, `secret`, `credential(s)`, `cookie`, `auth` or `authorization`, as the whole name or as any `_`/`-`-separated part, in any case;
  - a setting named like one of the plugin's own credentials.

  This is in `lodestar_api::dto::ops::public_config`. Credentials are stored and listed apart (`credentials`, names only), as before.
- **The sources with settings that can be written today** are Prowlarr/Jackett (`url`, `manager`, `agents`; `usenet` when it's on) and Torrent caches (`caches`, the address templates). Neither schema has a secret, and both plugins' checks refuse a user name or password in an address. Prowlarr also refuses a query. A torrent cache template's query is already shown in `endpoints`.
- **The form starts from the saved value of each setting it can draw.** A setting missing from what was saved, or saved in another shape, starts from its default, as the server reads it. A saved list is kept as saved, even when empty.
  - The intro says "These settings start from what you saved, and saving replaces it". With nothing saved, it keeps the old sentence about defaults.
  - Saving still replaces the whole config. The rule that turns Save off while a setting can't be drawn stays, since the form still can't keep what it can't show.
  - Runner's call (§2.19): the saved settings shown in the form.

## Part 1 follow-up: a Usenet hit is saved when it's granted
- **Prowlarr counts a Usenet indexer's API hit, and saves it, before it sends the page request,** at the time the poll was granted. A restart while the request is in flight finds the hit (runner's review of #1469). Before, the hit was counted and saved only once the answer came back.
- **A request the limiter or egress refused before sending** (`NotSent`) gives its hit back, and the entry is saved again. It still isn't an API hit, as before.

## Tests
Each fails with its part of the change taken out.
- `crates/sources/src/health.rs`:
  - `a_page_whose_every_item_was_skipped_is_a_failure`, `each_failed_answer_has_its_code`;
  - `a_403_shows_blocked_until_its_end_in_wall_clock_time`, `a_5xx_shows_backing_off_and_a_block_wins_over_it`;
  - `a_transport_failure_is_its_own_class_and_a_block_never_sent_none`, `a_save_still_failing_shows_as_state_unsaved`, `the_last_poll_is_the_grant_in_unix_seconds`.
- `crates/sources-plugins/tests/nyaa.rs`: `a_429_shows_in_health`, `a_page_with_no_usable_item_shows_in_health`. In `archive_org.rs`: `a_5xx_shows_in_health`.
- `crates/sources-plugins/tests/prowlarr_usenet.rs`: `a_usenet_hit_is_saved_before_its_request_is_answered`. Indexer 7's page never answers, and its hit is in the plugin's state meanwhile. `prowlarr.rs`'s `a_request_never_sent_isnt_a_hit` now counts at the grant and gives a refusal's hit back.
- `crates/api/src/dto/ops.rs`: `a_config_with_a_secret_comes_back_without_it`, `what_isnt_a_saved_object_is_none`, `ordinary_names_are_kept`. `crates/api/tests/sources_spec.rs` checks that `config` and the new health fields are always sent.
- `web/src/lib/features/sources`:
  - `config-form.test.ts`: "starts from saved settings, and from defaults for what was not saved";
  - `sources.test.ts`: "shows a running source the source is holding back" and "words each failure code";
  - `SourceRow.health.test.ts`: the pill, the until line and the failure line.
