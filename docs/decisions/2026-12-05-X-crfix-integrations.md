# X-crfix-integrations decisions

Fixes for INTEG-01 to INTEG-04 and LOGSET-03 from the 2026-11-13 code review. The scope calls are the runner's (step 0, 2026-12-05Z).

## INTEG-01 and LOGSET-03: settings that nothing reads say so (option B)

- **The gap:** nothing delivers a notification. `notify::deliver` has no caller, and the routes (`route_alerts`, `route_updates`, `route_health`), the Updates "Notify me" switches and the Insights digest are saved and shown, but nothing reads them. Nothing writes the query log either, so `query_logging` and `query_retention_days` gate nothing.
- **This PR labels them; it doesn't build delivery** (runner: option B).
  - Each of these fields reads "(not active yet)" in English and "（尚未生效）" in Chinese, with the same help sentence as Transport's uTP fields: nothing is sent (or recorded) until a later release, so a change only changes what is saved.
  - Fields: Notifications' three routes; Updates' "Notify me" group; Insights' digest, digest day, digest hour, digest channels, "Record searches" and "Keep searches for".
  - The Notifications screen's purpose text says that only "Send test" sends now; the section's own help is unchanged. "Send test" stays live.
  - The "Record searches?" consent text says searches are saved "once recording is active".
  - The saved-search dialog's channel badges need no label: they show only "In the app" and RSS, which both work.
- **The privacy summary never says searches are saved while nothing saves them.** `settings::privacy::summary` reports `query_logging: false` whatever `insights.query_logging` holds, behind a `QUERY_LOG_WRITTEN` constant, so the Overview banner stays quiet. The slice that adds the query-log writer sets the constant.
- **Delivery is a new slice, `X-notify-dispatch` (Opus, 1.0).** It covers the dispatcher from alert matches and from update and health events to the routed channels through `notify::deliver`, with:
  - a bounded queue;
  - a dedup key that survives a restart (a store table and migration);
  - private results mapped as §18.7 requires;
  - `record_delivery`;
  - the "Notify me" switches read;
  - HMAC-SHA256 webhook signing with a per-webhook secret, before the webhook contract ships.

  The digest's schedule and sending stay with X-crfix-api-insights, which reuses the dispatcher's per-channel send. Each slice takes off the labels for what it makes live, along with `web/src/lib/features/settings/notActive.test.ts`'s keys.

## INTEG-02: one magnet builder

- **The bug:** a v2-only torrent's stored `info_hash` is its truncated v2 hash. The saved-search RSS feed, the detail view and export wrote it as `xt=urn:btih:`, a link no client can use. "Send to client" and Torznab already named the v2 multihash.
- **One builder now makes every magnet Lodestar hands out:** `lodestar_integrations::clients::magnet::link`. The API's `torrents::magnet(row, max_name)` wraps it for a stored row and is used by detail, export and Torznab. "Send to client" calls `link` directly (see hybrids below). The RSS renderer calls `link` itself, with the name cleaned as a title is (bidi overrides dropped), so the renderer stays the security boundary.
  - v1: `xt=urn:btih:<v1>`, byte for byte as before.
  - Hybrid: `xt=urn:btih:<v1>&xt=urn:btmh:1220<v2>` when its v2 hash is stored (BEP 52). Torznab already did this. **Detail, export and the RSS feed gain the `btmh` topic for hybrids.** Clients still know a hybrid by its v1 hash (`Magnet::torrent_id`).
  - **"Send to client" keeps a hybrid's v1 topic alone, as before** (a refinement of the runner's ruling, flagged to it). A client that refuses an unknown `xt` would otherwise start failing sends that work today. It's passed no v2 hash for a hybrid, so the builder writes `btih` only.
  - v2-only: `xt=urn:btmh:1220<v2>` alone. **This changes detail, export and the RSS feed** for v2-only torrents.
  - Then `&dn=`, the name cut to a byte limit on a character boundary and percent-encoded: 256 bytes for Torznab, 1,024 for "Send to client" and the RSS feed, none for detail and export.
- **A v2-only torrent with no v2 hash stored** has no link that would resolve. "Send to client" refuses it `invalid` (as before). Detail returns an empty `magnet`. Detail's actions already treat that as no magnet (`isMagnet`), and Compare's Copy now does too: it copies nothing and says it couldn't get the magnet link, where before it copied an empty string and reported success. Its route's size limit goes from 22.92 to 22.96 KB (measured 22,959 B, +40 B) for the check and the toast (runner). Export's magnets format writes no line for it and counts it as skipped, as it does any row it leaves out; its CSV and JSON carry an empty `magnet`. (The DTO's docs don't say yet that `magnet` can be empty; note it next time the generated API files change.) Torznab leaves it off the page. The RSS feed gives the item no enclosure.

## INTEG-03: "Send selected files" is deferred

- `ClientSend` can't carry a file selection, and nothing sends a cached `.torrent`, though every torrent adapter implements both.
- Wiring it touches the API contract, the generated API files, the detail view's file tree and the adapters' pending-selection follow-up, so it's a new slice, **`X-send-files`** (Opus); the `.torrent` send joins it (runner).
- Until then, `Tree.svelte`'s comment no longer claims "Send selected files".

## INTEG-04

- Fixed elsewhere, by #1320 (X-sec-S7-01-04). Confirmed on `main` at 322d1581.

## Tests (each checked to fail without its change)

- `clients::magnet`: `links_name_v1_hybrid_and_v2_only_torrents`, `link_names_are_cut_on_a_character_and_encoded`, and the property `every_link_parses`.
- `notify::rss`: `enclosures_name_v1_hybrid_and_v2_only_torrents` and `enclosure_names_are_cut_to_fit`. The golden and the hostile-name property still hold.
- `torrents::tests::magnets_name_v1_hybrid_and_v2_only_torrents`, including the v1 link byte for byte; `settings::send`'s `magnets_name_v1_hybrid_and_v2_only_torrents_or_none` (a hybrid by btih alone); Torznab's `magnets_name_v2_hashes`.
- `tests/alerts.rs`: `the_feed_names_a_v2_only_torrent_by_its_v2_hash`. `tests/export.rs`: `v2_only_magnets_name_the_v2_hash` (export and detail alike, and the skipped count). `tests/torznab.rs`: `v2_only_items_name_the_v2_hash_or_drop_out`. `tests/send.rs`: the hybrid's v2 hash never reaches the client.
- `settings::privacy`: `searches_are_never_reported_saved_while_nothing_saves_them`.
- Web: Compare's `copies nothing when the torrent has no magnet, and says so`; `notActive.test.ts` (every label, en and zh), and the Notifications, Insights and Updates "not active yet" cases in `Connections.test.ts` and `advanced.test.ts`.
