# X-core-gate-stuck-copy decisions (#1594)

On the Insights overview, the core re-judge's exception (`filter_core_gate`) says "No action needed." only while the re-judge moves. Stuck, the same card asks for a report, so the sentence goes, as the digest does (#1591, X-digest-core-gate-line). Calls were made by message with the runner and are flagged to the owner under §2.19. The size limit is a §2.26 decision of the runner's.

Owns, by the runner's grants:
- `web/src/lib/features/insights/overview/Exceptions.svelte` and its unit tests (`components.test.ts`);
- the `insights_overview_exc_filter_core_gate_*` and `insights_overview_exc_core_gate_*` keys in `web/src/lib/features/insights/messages/en.json` and `zh.json` (the feature's only two locales), and the new key `insights_overview_exc_core_gate_with_no_action`;
- the stuck case in `web/e2e/insights.routes.test.ts`;
- the "Insights overview (own JS + CSS)" limit in `web/.size-limit.mjs`;
- this file.

## The copy (runner, 2026-12-20)
- **"No action needed." comes from its own key,** `insights_overview_exc_core_gate_with_no_action`, which takes the phase sentence as `{line}`: en "{line} No action needed.", zh "{line}无需操作。", so each locale joins the two as its own text does (runner, review of #1594). The two phase sentences end at "…show only the torrents already checked." The English text while the re-judge moves is word for word what it was.
- **Stuck (`stalled_since` set), it's left out.** The card keeps the stuck line and asks for Copy diagnostics and a report.
- **Phase 2 with no `progress` reads as phase 1,** as the digest does: "checking stored torrents again after a rules change, the likeliest first", not a dash for the share.

## Size (runner §2.26, 2026-12-20)
"Insights overview (own JS + CSS)": 50,432 → 50,560 B, measured 50,459 B, the measured size plus 64 B rounded up to the next 64 B.

## Tests
- `components.test.ts`: phase 1 ends "No action needed.", joined with no space in zh; phase 2 with a share shows it and ends the same way; phase 2 with no share reads as phase 1, with no percent and no dash; stuck, in phase 2 and in phase 1, shows the stuck and report lines and no "No action needed.".
- `e2e/insights.routes.test.ts`: a stuck core re-judge over the mock shows its share, the stuck line and the report line, and no "No action needed.".
