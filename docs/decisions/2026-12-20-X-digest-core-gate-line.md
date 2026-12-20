# X-digest-core-gate-line decisions (#1591)

The Insights digest gives the `filter_core_gate` exception its own sentence. Before this, it fell back to "Needs attention: filter_core_gate." The runner approved the sentences at step 0 (2026-12-19).

## The sentences
- **Words from the Insights screen** (#1583/#1588, `web/src/lib/features/insights/messages/en.json`), word for word where the digest can say the same. The glossary has no term of its own for the core re-judge. The digest stays English only.
- **Phase 1, moving:** "Filtering is checking stored torrents again after a rules change, the likeliest first. Until it's done, search and browse show only the torrents already checked. No action needed."
- **Phase 2, moving:** "Filtering is checking every stored torrent again after a rules change: 42% done. Until it's done, search and browse show only the torrents already checked. No action needed."
  - The percent is `formatPercent` with 0 decimals, as on the screen.
  - With no `progress` (nothing stored yet), the phase-1 sentence is used.
- **Stuck** (`stalled_since` set): the phase's sentence without "No action needed.", then "Stuck after 3 tries in a row; the first failed try was Oct 22, 2026, 12:05 UTC. If this doesn't clear, use Copy diagnostics (Settings → About) and report the problem."
  - Without a count, it reads "Stuck since … UTC." instead.
  - Times are UTC, as every digest time is; the screen shows a relative time.
- **The diagnostics label** is the app's: "Copy diagnostics" on Settings → About. The About screen says Download diagnostics isn't available in this version, and the user guide marks "Download diagnostics" as planned. So the shipped button is Copy diagnostics. X-notify-docs checks the guide's wording.
- **One sentence for the text, the HTML and email's HTML**, built from the exception's own fields (phase, progress, stalled_since, failed_attempts). It names no torrent.
- The severity (Warning moving, Error stuck) and the fix path (`/settings/filters`) come from the exception, unchanged.

## Differences from the screen
- **"No action needed." while stuck (runner, 2026-12-19).** The screen still shows it beside the stuck lines. The digest drops it when stuck, so it never tells people to do nothing beside "report the problem". The screen's copy is the runner's follow-up **X-core-gate-stuck-copy** (web). This slice doesn't touch the web.
- **Phase 2 with no progress (approved at step 0).** The screen shows the phase-2 sentence with "—" as the percent. The digest uses the phase-1 sentence instead, so it never prints a sentence with a missing number.
- **Defensive wording.** The singular "try" and "Stuck since … UTC." (no count) can't happen with today's store: a stuck re-judge always has 3 or more failures counted. They're kept in case that changes, and tested.

## Tests
- `digest.rs`: phase 1, phase 2 with a percent, phase 2 without one, stuck with a count, and stuck without one each render their sentence and severity, in all three copies.
  - None has the generic line, and none has both "Stuck" and "No action needed".
  - The inert checks hold.
- `tests/digest.rs`: the no-names test now has a stuck core gate in its store. The digest says it's stuck, the generic line is gone, and the private-source torrent is still counted and never named.
