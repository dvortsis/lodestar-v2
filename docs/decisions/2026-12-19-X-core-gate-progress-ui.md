# X-core-gate-progress-ui decisions

The Insights overview words the `filter_core_gate` exception: filtering checks the stored torrents again after a rules change, and until it's done, search and browse show only the torrents already checked. Calls were made by message with the runner and are flagged to the owner under §2.19. The size limit is a §2.26 decision of the runner's.

Owns, by the runner's grants:
- `web/src/lib/features/insights/**` (the exception's branch in `overview/Exceptions.svelte`, its words in `messages/en.json` and `zh.json`, and its tests);
- `progress` in `CoreGateProgress` (`crates/api/src/dto/insights.rs`), its value in `crates/api/src/insights.rs`, and its assertions in `crates/api/tests/insights.rs`;
- the regenerated `web/src/lib/api/openapi.json` and `schema.d.ts`;
- the `exceptions[]` row in `docs/metrics.md`, for `filter_core_gate` and its `core_gate` fields;
- the "Insights overview (own JS + CSS)" limit in `web/.size-limit.mjs`;
- this file.

## What the exception says
- **Phase 1:** "Filtering is checking stored torrents again after a rules change, the likeliest first. Until it's done, search and browse show only the torrents already checked. No action needed."
- **Phase 2:** the same, checking every stored torrent, with "{percent} done" from `core_gate.progress` through `formatPercent` with no decimals, and "—" when `progress` is absent.
- **Stuck** (`stalled_since` set; runner, 2026-12-19): "Stuck after {count} tries in a row. First failed try:", then the time of the first failed try, and "If this doesn't clear, use Copy diagnostics (Settings → About) and report the problem." The severity shown is the one the API sends.
- **Diagnostics** (runner, 2026-12-19): the pointer names Copy diagnostics in Settings → About, in the words the help screen uses for a problem report.
- **No "Learn more" link** (runner, 2026-12-19): no help page covers the re-judge.
- **The fix link** is the one the API sends: Open settings, to Filters & Safety.
- **Screen readers** get the share as text in the sentence, and the first failed try's full date and time through `RelativeTime`.

## Phase 2's share comes from the server
- **The API sends `core_gate.progress` (runner, 2026-12-19):** metrics.md §1 has every figure the web shows come from a response field through a formatter, so the web computes no share.
- **`progress`** is `after / max_id` rounded down to whole percent and held at 0 to 0.99, so it reads 99% at most until the gate clears. It's absent in phase 1 and while no torrent is stored.
- **`CoreGateProgress` derives `PartialEq` without `Eq`**, since `progress` is a float.

## Size
- **"Insights overview (own JS + CSS)": 49,920 B → 50,432 B** (runner §2.26, 2026-12-19). It measures 49,858 B on main at 5cc0b92d and 50,412 B with this change (+554 B): the four sentences in en and zh and their branch in `Exceptions.svelte`. The limit is the measured size rounded up to the next 64 B.

## Tests
- `crates/api/src/insights.rs`: the share rounds down, holds at 0 to 0.99, and is absent in phase 1 and with nothing stored.
- `crates/api/tests/insights.rs`: the overview has no `progress` in phase 1, and 0.29, 0.99 and 0.99 in phase 2 with `after` at 117, 400 and 900 of 400.
- `overview/components.test.ts`: phase 1's words and fix link; phase 2's share as sent, 99% at most, and "—" when it's absent; the stuck line's count, time and report pointer, with the severity as sent.
- No e2e spec: the Insights specs cover the exceptions' layout and order, which this exception follows.
