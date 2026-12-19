# X-notify-dispatch-c decisions

Part 3 of X-notify-dispatch: the digest is sent. It extends [part 1's](2026-12-18-X-notify-dispatch.md) and [part 2's](2026-12-19-X-notify-dispatch-b.md) decisions. The runner pre-approved the design at part 2's step 0, and approved this part's step 0 on 2026-12-19, with the conditions below.

## When it goes out
- **Local time is the host's:** `update::window::local_zone()` (`TZ`, else `/etc/localtime`, else UTC), the zone the install window uses. There's one meaning of "local" in the app.
- **Due at `digest_hour`:00,** every day, or on `digest_day` when weekly.
  - An hour that a DST gap skips is the transition itself, the first moment the clock reads past it.
  - An hour that repeats is its first pass. That's jiff's `compatible`, as the install window does.
  - Tests cover Central European and US Eastern time, on both of their changes.
- **Worked out fresh on each 60 s tick.** The dispatcher computes the latest moment at or before now that the schedule fell due, looking back 2 local dates (daily) or 8 (weekly). It never sleeps until a due time, so a clock change either way only changes the next tick's answer.
- **Once per period:**
  - The key is `digest:<daily|weekly>:<due unix>`, claimed per channel through `notify_deliveries`, as alerts are. It holds across restarts. The rows are kept 30 days, and the 10,000-row count trim spares digest rows (`notify_prune`), so heavy alert traffic can't drop a weekly digest's key within its week (tested).
  - While running, the dispatcher remembers the latest due it claimed, so a clock set back never reaches an older period.
  - A clock that was ahead and is put right (set back past what was counted) counts from the corrected time. Nothing at or before it is sent and nothing later is held back (tested). A period that comes up again is already in the store and isn't claimed twice.
  - **Accepted edges (runner, 2026-12-19):**
    - A clock that was ahead at a start uses up that period early: it's sent then, and isn't sent again when the clock is put right.
    - A clock stepped back across a due time can back-send the earlier period once, but only when nothing counted holds it back. A step back past a claimed or floored period moves the floor to the corrected time, so this needs a claim the store was refusing at that moment. That's accepted as very unlikely.
  - A claim the store refuses is tried again on the next tick.
- **Catch-up:**
  - Only the latest period that fell due is ever considered, so one missed while Lodestar was stopped is sent once at the start, and older ones never are.
  - A schedule changed while running counts from the change. Turning the digest on at 10:00, or moving its hour, never back-sends that morning's period.
  - **Known edge (runner call, 2026-12-19):** turn it on at 10:00, restart at 11:00, and that day's 03:00 period goes out once, because the start has no record of the change. That's accepted. 1.0 has no persisted floor, which would need a new store row.

## What it sends
- **Rendered at send time** by B11c's `digest()`, the same render as `GET /digest/preview`.
  - It reads Insights' rollups and snapshots, never `torrents` or the index. Each read is an indexed range scan over hour buckets × segment keys (336 buckets for a week with its comparison).
  - So its cost doesn't grow with the index, and stays under §3's 50 ms Insights p95 (gated in `search-bench`) at 50M, once per period.
  - "Show adult content" is the server's.
- **§18.7:** the digest holds counts, rates, Δs, the fixed content-type taxonomy, loss reasons and exception kinds. A private-source result is counted and never named.
  - `crates/api/tests/digest.rs` stores a private-source torrent with a distinctive name. It checks the torrent adds one to New searchable, and that its name, its hex and base32 hash, `/torrents/` and `magnet:` appear in no subject, text or HTML.
  - The dispatcher's test checks that every channel's wire carries the rendered digest and nothing else.
- **Channels:** `digest_channels` that are notification channels: email, ntfy and Discord.
  - The RSS feed isn't a channel yet. It keeps "(not active yet)" and stays a follow-up. Webhooks aren't a digest channel.
  - A channel taken off `digest_channels`, or the digest turned off, after a claim isn't sent. The check is the routing check alerts use; the digest turned off is tested.
- **The notification:** kind `digest`; the subject as the title; the text (≤ 4,000 bytes) as the body; no link (there's no public address yet, as for alerts).
  - The text's links stay root-relative paths. Email's HTML (`mail_html`) writes them as plain text, not links: a root-relative link is dead in a mail client until there's a public address (runner). The preview's HTML keeps its links.
  - **Rendered once for all its channels.** Each digest key keeps its own render state (the render, its last failure, the render under way), so each channel gets the same numbers, a slow Insights is waited on once, and two keys never reset each other's retry spacing (tested).
  - **No stacked renders, and no repeated waits.** Insights reads in a blocking task that a timed-out wait doesn't stop. So a render runs on its own task, which writes its result into the key's state, and none is started beside it while it runs. A channel waits on it at most once per retry spacing, outside the shared lock: a render still running past its 10 s wait is spaced like a failure. Later passes look at it without waiting again, so a hung Insights doesn't hold up alerts (runner delta review; tested with a 3 s wait and three channels, where the second alert goes out without another wait). A render that panics is seen as finished without a result and counts as a failure. Only renders still running are kept past 4 keys.
  - **Retries and giving up.** A render that fails is tried again 60 s later, whichever channel asks; more channels or passes start no more (tested). It isn't given up after a few passes, because alert wakes can come seconds apart (fresh review). It's given up, and counted under `notify_stale_total`, once its period fell due over 6 hours ago (tested both ways).
  - **Stop.** A stop ends the wait for a render, whatever its timeout (tested).
  - **Claims.** A claim the store refuses is tried again on the next tick and sent once. A claimed period isn't claimed again while running, even with its row gone (tested).
  - No log line is written for a failed render. The dispatcher logs nothing today, and a new log event is outside this slice. A digest given up shows in `notify_stale_total`.

## HTML email (runner, 2026-12-19, with conditions)
- `Notification` gets an optional `html`: a whole document that email sends as its HTML part, in place of the one it builds from `body`. The other channels send `body`.
- **Conditions, each met:**
  - B11c's HTML escapes every value it prints (its builder takes markup only as `&'static str`). Its tests cover markup in segment keys and exception text, and a property test.
  - It loads nothing: no image, script, style sheet, frame or URL. Its links are root-relative. A test checks every `href` and the banned tags and schemes.
  - It's capped: B11c renders it within 96 KiB, and email ignores an `html` over its own 96 KiB part cap and falls back to the part built from the text (tested).
  - The no-names test checks the HTML part too.
- `crates/integrations/README.md` says how a channel may use it (item 6 of "A new notification channel"; granted after the fact by the runner, 2026-12-19).

## Labels
- "(not active yet)" comes off the digest, its day, its hour and "Digest goes to", in en and zh.
  - The hour's help says it's in the server's time zone, UTC unless `TZ` is set, not "your" time zone (fresh review, runner).
  - The user guide's `TZ` text (`docs/user/`) still says `TZ` only affects log timestamps. The follow-up **X-notify-docs** fixes it and adds a digest how-to; this PR doesn't edit `docs/user/` (runner).
  - The channels' help says the RSS feed isn't active yet ("Not active yet: the RSS feed."). It says so in the help rather than on the RSS option's label, whose words are compiled into the on-demand connection screens chunk, which has no room for them.
  - **Size:** no budget changes. The digest's help is shorter than before (it no longer says nothing is sent), which pays for the channels' notice. Measured with `npm run size:ci`: connection screens 18,437 B (budget 18,438), connection messages 4,551 B (4,583), Insights first view 46,219 B (46,252).
- `notActive.test.ts` and the Insights screen test hold both.
- No setting changed, so the API schema didn't either.

## Files outside the brief (runner grants, 2026-12-19)
- `crates/lodestar/src/settings/insights.rs`: its doc comment (the digest's settings are here, not in `notifications.rs`).
- `crates/api/src/lib.rs`: the `pub use` of `digest`, `Digest` and `DigestPeriod` for the dispatcher.
- `crates/api/src/insights.rs`: the two B11c `allow` attributes, no longer needed.
- `crates/integrations/src/notify/{mod.rs,email.rs}`: the optional `html` only.
- `crates/lodestar/src/services.rs`: wiring, one line.
- `crates/api/tests/digest.rs`: the no-names and HTML tests.
- `crates/integrations/README.md`: item 6 under "A new notification channel" (granted after the fact).
- `crates/store/src/notify_log.rs` (in the brief's owns): the count trim spares digest rows; no migration.
