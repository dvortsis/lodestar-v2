# X-sec-S4-lists-api decisions

Fix for S4-01, S4-02, S4-03 and S4-04 (important; lists, the child-safety floor, sources), S4-08 (important; logs) and S4-11 (important; API). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). The runner made the calls below at step 0 (2026-12-17Z). Owns: `crates/filter/src/lists.rs` and `crates/filter/src/lists/**`, `crates/api/**`, `crates/lodestar/src/**`, `crates/sources/**`, plus a runner grant for `crates/store/src/subscriptions.rs`, `crates/store/src/schema.rs` (migration V22) and `crates/store/src/snapshots.rs` (the purge plan's known version).

## What the code does
- **Subscriptions are bounded.**
  - At most 32 lists (`lists::MAX_SUBSCRIPTIONS`, runner call (§2.26)), counted in `POST /filters/apply` under the store lock and in `[subscriptions]` at start. A URL that's already stored adds none.
  - At most 4,000,000 entries across the enabled lists of one kind, content hashes or merged IP ranges (`lists::MAX_TOTAL_ENTRIES`, runner call (§2.26)). A refresh that would pass it keeps the applied version and records the list's error. Accepting a held version, or switching a list on, that would pass it answers `409 too_many_list_entries`.
  - Due lists refresh 2 at a time (`subscriptions::PARALLEL`, runner call (§2.26)), never-checked first, then the longest unchecked. Each fetch keeps its 300 s limit.
- **The §20.13 sanity gate measures content** (`lodestar_filter::lists::gate`). Its 50 % and 10× bounds are §20.13's, measured against the applied version:
  - a content list by the hashes it drops and adds;
  - an IP list by the globally reachable addresses it stops and starts covering, per family: IPv4 without the special-purpose ranges, IPv6 within `2000::/3`.
  - A version waits for a decision when it drops more than half of what the applied version blocks, or grows more than tenfold.
  - **Ranges (runner call (§2.26)):** an IP list's version also waits when it leaves more than half of the applied version's public ranges not wholly covered.
  - **Over 30 days (runner call (§2.26)):** each applied version leaves a sample of up to 256 of its entries, chosen at random; for an IP list, addresses, a quarter per family drawn by address and a quarter by range. The samples are kept for 30 days, with the one in force when those 30 days began, stored with the subscription (`subscriptions.gate`, migration V22, opaque to the store). A version waits when it lacks more than half of any kept sample. A version applied within 12 hours of the newest sample leaves none of its own when it applies; once it has been in force 12 hours, the next refresh that judges a version, or the next accept, samples it, dated then. At most 64 samples are kept (runner call (§2.26)). That's at most about 330 KB per content list.
  - **Accepting a held version** opens a new window at it, at the accept. When the version in force has no sample and one is due, it's sampled first. Each kept sample the accepted version lacks more than half of goes. The accepted version is sampled when one is due, and otherwise once it has been in force 12 hours.
  - A window that opened in the future, or one whose age doesn't fit in the clock's range, reads as a new window; a sample dated past the present counts as taken at the present.
  - **Coverage (runner call (§2.26)):** an IP list's version also waits when it covers more than 5 points more of public IPv4, or of global IPv6, than the least of the kept versions.
  - **Windows:** 30-day windows follow one another from the first version; one opens afresh when you accept a held version, or after a whole window passes without a version applying. They bound a floor list's growth (below).
  - A family of addresses the applied version doesn't cover (IPv6 on an IPv4 list, say) is judged by its share of the address space alone. Every figure the state keeps is finite.
  - The reason shown with a held version names what was measured.
- **The locked floor:**
  - A list that joins the floor is fetched over https only (runner call (§2.26)). Subscribing one with another scheme answers `400 floor_needs_https`; `[subscriptions]` refuses it at start; a stored one records an error and isn't fetched. A redirect from https never leaves https, so every hop is https.
  - A floor list's version that adds more than a quarter of what the list held, at once or over its window and the one that precedes it, waits (runner call (§2.26)). So does one that adds anything after an applied version that held nothing. Accepting it takes the effect warning and the password; the API judges it in each window a refresh can have read (the kept one, the one that follows it, and the one in force at accept time), and any of them finding that growth takes the password.
- **List fetches take the crawl route** (`UpdateRoute`, as update checks and downloads do): through the crawl interface when one is set, and not at all while it's down. The list records "download failed: the network route is down". The SSRF guard checks each hop.
- **Filter change details (owner's decision §2.11):**
  - The line is built and written only while the opt-in is on and its deadline is ahead, as read when the line is written. That holds at the emit site (`log_events::change_details_on`) and in the log runtime, whose file and live-log copies drop an opt-in line once its deadline has passed.
  - What you typed (a query, keyword, scope, rule or list name) is kept under the opt-in, cut at 200 characters with a `…[cut]` marker, and quoted with its control characters escaped.
  - A list shows as its host alone. Items a change releases are counted, never named.
- **Previews and apply:**
  - `POST /filters/apply` checks a password, when one is sent, first, and assesses the change only once it passes; a wrong one answers 401 whatever the change. A password sent with apply counts toward the per-address confirm limit, whatever the change, so a client sends it with the confirmation the 428 asks for. A floor removal sent with the password and without the entries it names answers `400 floor_removal_needs_hashes` without reading the password.
  - Assessments share one bound of 4 (`filters::MAX_ASSESSMENTS`, runner call (§2.26)): preview jobs, `POST /filters/preview` and apply. Past it a preview answers `429 too_many_previews` at once. Apply waits up to 10 s for a slot (`filters::APPLY_SLOT_WAIT`, runner call (§2.26)) ahead of reading the password, then answers the same 429.
  - Apply judges a keyword override's narrower alternative only for the 428's warning, when no password is sent, so a confirmed change is replayed once. The assessment in a confirmed apply's answer has `neutralize: null` (the golden `apply_add_override_keyword.txt` is blessed with it).

## Strings
- `409 too_many_subscriptions`: "You're subscribed to 32 lists, the most Lodestar keeps. Remove one to add another."
- `409 too_many_list_entries`: "Your lists together would hold more than 4000000 entries. Remove or pause one first."
- `400 floor_needs_https` (field `url`): "A list that joins the locked floor must use an https URL."
- Held reasons:
  - "it drops {pct}% of its entries ({n} of {of})"
  - "it stops blocking {pct}% of the addresses it blocked"
  - "it stops blocking {pct}% of the ranges it blocked"
  - "it grew {k}-fold ({from} to {to} entries)"
  - "it blocks {k} times as many addresses"
  - "it would block {to} of public IPv4, up from {from}"
  - "it would block {to} of global IPv6, up from {from}"
  - "updates in the last 30 days have dropped {pct}% of the list"
  - "it adds {n} entries to the locked floor, more than a quarter of the {of} it had"
  - "the list is empty"
- List errors:
  - "kept the applied version: your lists together would hold more than 4000000 entries"
  - "a floor list is fetched over https only"
  - "download failed: the network route is down"
- The floor growth warning: "{name} is part of the locked floor, and this version adds more than a quarter to what it held, so Lodestar held it back. …"
- Configuration errors:
  - "subscriptions: at most 32 lists"
  - "subscriptions: a list that joins the floor needs an https URL"

## Tests
- `crates/filter/src/lists/gate.rs`:
  - `gate_measures_dropped_entries`
  - `gate_measures_ip_addresses`
  - `gate_bounds_public_coverage`
  - `gate_bounds_drift_since_baseline`
  - `gate_counts_public_addresses_only`
  - `gate_bounds_ranges`
  - `samples_keep_the_earlier_entries`
  - `samples_cover_the_window`
  - `accepted_version_keeps_the_samples`
  - `accept_samples_the_version_in_force`
  - `accepts_keep_the_window_samples`
  - `a_long_lived_version_is_sampled`
  - `odd_times_are_bounded`
  - `floor_growth_is_bounded`
  - `gate_judges_a_new_family_by_coverage`
  - `state_round_trips_and_rejects_damage`
  - `content_gate_follows_the_sets` (proptest, against an oracle that compares the sets)
  - `ip_gate_follows_the_addresses` (proptest, against an oracle that counts addresses)
  - `window_keeps_half_of_baseline` (proptest: up to 60 versions, each keeping a random share of the applied one and adding entries, some over 256, an hour to 20 days apart, with held versions accepted at random; against an oracle, no version a refresh applies keeps less than half of a version that was in force for at least 12 hours at any time over the 30 days that lead up to it, unless an accept since then kept less than half of it, with bounds of three and six tenths where that version held more than 256 entries)
- `crates/filter/src/lists.rs`: `public_part`
- `crates/store/tests/subscriptions.rs`: `gate_window_is_kept_with_an_applied_version_and_cleared_on_accept` (with `resolve_held_gated`, the accept path, which keeps the window it's given)
- `crates/lodestar/src/subscriptions.rs`:
  - `subscription_count_is_capped`
  - `floor_list_needs_https`
  - `total_entries_cap_keeps_the_applied_version`
  - `slow_list_does_not_delay_others`
  - `list_fetch_refused_when_route_down`
  - `gate_window_is_kept_and_content_is_judged`
- `crates/lodestar/src/logging/tests.rs`: `opt_in_lines_stop_at_the_deadline`
- `crates/api/src/log_events.rs`: `change_detail_text_is_bounded_and_escaped`
- `crates/api/tests/change_detail_opt_in.rs`: `change_detail_text_follows_opt_in` (the predicate and `log_change`, the emit site `FiltersApi::apply` calls)
- `crates/api/src/filters.rs`: `override_apply_assesses_once`, `assessments_are_capped`, `apply_slot_wait_is_bounded`
- `crates/api/tests/filters/subscriptions.rs`:
  - `floor_list_url_needs_https`
  - `subscribe_count_capped`
  - `list_entries_total_is_capped`
  - `floor_growth_past_a_quarter_needs_the_password`
  - `apply_checks_password_first`
  - `held_floor_growth_takes_the_password_in_any_window`
  - `floor_list_growth_from_nothing_needs_the_password`
  - `accepting_a_version_keeps_the_list_samples`

Existing tests that send a password with a change the server refuses for its input (`crates/api/tests/filters.rs` `too_large_to_judge_is_locked`, `crates/api/tests/pack_overrides.rs`, its bad-input test) send those requests from addresses of their own, or without the password, since every password sent counts toward the per-address limit.
