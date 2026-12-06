# X-dra-status-pill decisions (#1337): top bar status pill (DR-a-04, DR-a-06)

From the M8-DR-a design review. The W9 lazy load of the stream and pill (first interaction, or 30 s) is unchanged (`2026-10-22-W9.md`).

- **DR-a-04: the static pill never says "Connecting…".**
  - Until the status module loads, `TopBar.svelte` shows the same pill with the neutral word `shell_status_placeholder`: "Crawler status" (zh 爬虫状态…, the same width as the old 正在连接…: the zh swap in `boot-shell.routes.test.ts` "another language" is within 0.001 locally and on CI only at that width. Measured: 爬虫状态 0.00103 locally; 爬虫与索引状态 0.00063 locally but 0.00119 on CI; 爬虫与索引的当前状态 0.00024 locally but 0.00159 on CI, because CI's CJK glyph widths differ), `data-state="pending"`.
  - The word is `aria-hidden`. The accessible name is the existing "Crawler status. Open Insights." both before and after the stream loads.
  - "Crawler status" rather than a shorter "Status": it is closer in width to the loaded pill's words, so swapping them stays under the 0.001 layout-shift limit in `boot-shell.routes.test.ts` (a six-letter word measured 0.0013).
  - "Connecting…" now appears only when the loaded pill's stream really reports `connecting` (`StatusPill.svelte`, unchanged).
- **DR-a-06: the warming-up counts name their time base** (§10.9.3). `shell_status_warming_counts` is now "since start: {found} harvested · {stored} stored" (zh "自启动以来：已收集 {found} · 已存储 {stored}"), after the state word, so the pill reads "Warming up · since start: 0 harvested · 0 stored". This supersedes the "{found} harvested · {stored} stored" wording of `2026-11-27-UX-start.md`. Harvested and stored count this process's run; "searchable" (glossary) is the whole index. No new figures.
