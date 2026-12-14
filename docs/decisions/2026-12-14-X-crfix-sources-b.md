# X-crfix-sources decisions (part 2)

SRC-06 and WEBFEAT-03 (important, sources), from the 2026-11-13 full code review, and a follow-up from part 1's review. The runner made these calls by message. Part 1 is `2026-12-14-X-crfix-sources.md` (#1469).

## SRC-06: a source whose polls fail no longer reads as healthy
- **Each source's health now says what its own polls report** (`SourceHealth`, §18.1's "blocked by source" and §18.8's per-source health):
  - `pacing`: `ready`, `backing_off` or `blocked`, with `until` in unix seconds and `all`.
    - The state is the worst over every host and polled unit the plugin's limiter tracks (`HostLimiter::worst`): blocked over backing off, and between two of the same, the one that lasts longer.
    - `all` says whether the hold covers everything the plugin asks: every host it tracks, or every polled unit (feed, indexer, cache), is held. It's false when only some are, say one Prowlarr indexer of several answering 429, while the rest are still asked.
    - `blocked` also covers a plugin's own wait for the source's limits (`Client::hold`: Discogs' quota, an API's `maxlag`), which the limiter records as a block.
  - `last_status`: the last answer's class, `2xx`, `3xx`, `4xx`, `5xx` or `transport` for no answer. A request that was never sent (a block, no egress) doesn't change it.
  - `last_poll`: when the last poll was granted, in unix seconds.
  - `last_parse`: the last page's counts (`kept`, `skipped`) and why it stopped early (`stop`), as the parser's fixed code.
  - `last_failure`: why the last poll gave nothing, as a code:
    - `http_status`, `blocked`, `transport`, `egress`;
    - `setup`: nothing was sent because the plugin can't reach the source yet (an address it can't use, a companion not ready);
    - `no_items`: a page whose every item was skipped;
    - `not_a_feed`: a 200 that isn't a feed (runner's review). Either the parse kept and skipped nothing and stopped early (a doctype, a body cut short or malformed), or an RSS or Torznab page kept and skipped nothing and has no `<channel>` element (an HTML maintenance, challenge or login page that parses cleanly). A whole, empty feed is no failure;
    - `api_error`;
    - `state_unsaved`: a poll time or Usenet entry couldn't be saved. Part 1 counted this; it shows while any such save still fails, and only when no poll failure is showing.
  - Nothing in health holds a URL, a status line, a body, a key or a unit's text: only counts, times and fixed codes.
- **How a plugin reports.** The plugin's client carries a shared `Report` (`Client::report`).
  - `Report::answered(&result)` records a failed answer.
  - `Report::parsed(kept, skipped, stop)` records a page and clears the last failure, unless it kept nothing and either skipped every item or stopped early. The plugins' shared `report_parse` adds the `<channel>` check for RSS and Torznab bodies.
  - `Report::failed(Failure)` covers the rest.
  - One `Report` serves the whole source, so `last_failure` and `last_parse` are its most recent poll's outcome across all its feeds. With several Prowlarr indexers, one indexer's failure is cleared by the next indexer's good page, and one indexer's all-skipped page shows `no_items` until another's page clears it. The pacing line (with `all`) is what shows a hold that lasts.
  - Nyaa and Sukebei, Academic Torrents, Internet Archive and Prowlarr (its list and each torrent indexer's page) report this way instead of discarding non-200 answers and parser summaries.
  - Prowlarr's Torznab API errors report `api_error`. A Usenet page reports its kept items as a parse, with no skipped count, so it clears a failure as a torrent page does.
  - Plugins not named here report nothing new, so their `last_parse` and `last_failure` stay null. Their `pacing`, `last_status` and `last_poll` still come from their limiter and client.
- **The pipeline keeps each running plugin's client** (`Kit::probe`) and reads the health when the sources are listed (`SourceStatus::plugin_health`). A plugin that never started shows nothing. A stopped one keeps what it last reported, but the Sources screen shows it only while the source runs.
- **The Sources screen.**
  - **Everything held.** A running source whose `pacing` isn't ready and has `all` shows "Held back by the source" or "Waiting after failures" in its status pill, with the warning icon, and counts toward its group's "need attention".
  - **Only some held.** It keeps "Running", and a line says some of its feeds are held until when, "The rest are still checked".
  - Each line gives the time through `formatDateTime`.
  - A running source with a `last_failure` gets a line naming it in words ("Last check: no answer from the source.").
  - An unknown code shows nothing, so an older screen copes with a newer server.
  - Runner's call (§2.19): the fields and the wording.
- **The wording lives in its own module** (`health-note.ts`, used only by `HealthNote.svelte` in the row), not in `sources.ts`, which the dialogs share.
- **Two size limits rise** (runner's call, §2.26), for the new wording in en and zh. It lands in the sources feature's shared message chunk, so both of these grow. Each limit is the measurement plus about 1%, after the two "only some of its feeds" lines were merged into one message:
  - Settings SourcesScreen (first view): 34.39 → 35.9 KB (measured 35.55 kB);
  - Sources dialogs (on demand): 41.8 → 43.18 KB (measured 42.75 kB).
- **Not in this change.** No metric or log event changes, and `docs/metrics.md` is unchanged.

## WEBFEAT-03: the settings form starts from what was saved
- **`Source.config` returns the saved settings** (`sources.config.<plugin>`) for a source whose settings can be written, in the form the plugin's own check reads them back (`SourcePlugin::check_config`).
  - It's null otherwise, when nothing is saved, or when the check refuses what's saved. A start then builds from defaults, so the form starts from them too, and a value saved before a check was tightened is never returned unchecked.
  - It's the saved value, not the one the plugin was built with, so a save waiting for a restart shows what was saved.
- **It never carries a secret** (runner's condition). The server leaves out, at any depth (objects inside arrays too):
  - a setting the schema marks secret (`writeOnly`, `format: password`, or `x-secret`);
  - a setting whose name is credential-shaped: `apikey`, `api_key`, `passkey`, `token`, `password`, `passwd`, `secret`, `credential(s)`, `cookie`, `auth`, `authorization` or `key`, as the whole name or as any part when the name is split at `_`, `-` and camelCase steps, in any case. So `accessToken`, `privateKey` and `sessionKey` are left out, and `keyboard` isn't;
  - a setting named like one of the plugin's own credentials.

  This is in `lodestar_api::dto::ops::public_config`. Credentials are stored and listed apart (`credentials`, names only), as before.
- **The sources with settings that can be written today** are Prowlarr/Jackett (`url`, `manager`, `agents`; `usenet` when it's on) and Torrent caches (`caches`, the address templates). Neither schema has a secret, and both plugins' checks refuse a user name or password in an address. Prowlarr also refuses a query. A torrent cache template's query is already shown in `endpoints`.
- **The form starts from the saved value of each setting it can draw.** A setting missing from what was saved, or saved in another shape, starts from its default, as the server reads it. A saved list is kept as saved, even when empty.
  - The intro says "These settings start from what you saved, and saving replaces it". With nothing saved, it keeps the old sentence about defaults.
  - Saving still replaces the whole config. A saved setting the schema doesn't describe (Prowlarr's `usenet`) is sent back as it was saved, so changing another setting no longer turns Usenet off. A setting the form shows always comes from the form. A saved setting left out of `config` as secret-shaped can't be sent back, so a save would drop it. Neither editable plugin has one, and each plugin's check refuses fields it doesn't know.
  - The rule that turns Save off while a schema setting can't be drawn stays.
  - Runner's call (§2.19): the saved settings shown in the form.

## Part 1 follow-up: a Usenet hit is saved when it's granted
- **Prowlarr counts a Usenet indexer's API hit, and saves it, before it sends the page request,** at the time the poll was granted. A restart while the request is in flight finds the hit (runner's review of #1469). Before, the hit was counted and saved only once the answer came back.
- **A request the limiter or egress refused before sending** (`NotSent`) gives its hit back, and the entry is saved again. It still isn't an API hit, as before.
- **A stop during the unit's own wait,** after the hit was saved but before the request went, leaves a saved hit for a request never sent. That errs toward fewer requests, so it stays.

## Tests
Each fails with its part of the change taken out.
- `crates/sources/src/health.rs`:
  - `a_page_whose_every_item_was_skipped_is_a_failure` (with a stopped parse that kept nothing: `not_a_feed`; and a whole, empty feed: no failure), `each_failed_answer_has_its_code`;
  - `a_403_shows_blocked_until_its_end_in_wall_clock_time`, `a_5xx_shows_backing_off_and_a_block_wins_over_it`;
  - `one_indexer_rate_limited_of_two_is_a_partial_hold`;
  - `a_transport_failure_is_its_own_class_and_a_block_never_sent_none`, `a_save_still_failing_shows_as_state_unsaved`, `the_last_poll_is_the_grant_in_unix_seconds`.
- `crates/sources-plugins/tests/nyaa.rs`: `a_429_shows_in_health`, `an_html_page_instead_of_the_feed_shows_in_health` (the `nyaa_html` fixture: a 200 with a maintenance page reads `not_a_feed`), and `a_page_with_no_usable_item_shows_in_health` (a page of two items without a hash: `kept` 0, `skipped` 2, `no_items`). In `archive_org.rs`: `a_5xx_shows_in_health`.
- `crates/sources-plugins/tests/prowlarr_usenet.rs`: `a_usenet_hit_is_saved_before_its_request_is_answered`. Indexer 7's page never answers, and its hit is in the plugin's state meanwhile. `prowlarr.rs`'s `a_request_never_sent_isnt_a_hit` now counts at the grant and gives a refusal's hit back.
- `crates/api/src/dto/ops.rs`: `a_config_with_a_secret_comes_back_without_it`, `what_isnt_a_saved_object_is_none`, `ordinary_names_are_kept`. `crates/api/tests/sources_spec.rs` checks that `config` and the new health fields are always sent.
- `web/src/lib/features/sources`:
  - `config-form.test.ts`: "starts from saved settings, and from defaults for what was not saved", "sends back a saved setting the form does not show";
  - `sources.test.ts`: "shows a running source the source is holding back" (with a partial hold) and "words each failure code" (and none for `toString` or `__proto__`);
  - `SourceRow.health.test.ts`: the pill, the until line for all and for some, and the failure line.
