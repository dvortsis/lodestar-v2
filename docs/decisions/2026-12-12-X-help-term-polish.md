# X-help-term-polish decisions

Follow-ups from #1411's review (X-help-terms, `docs/decisions/2026-12-11-X-help-terms.md`). This file supersedes one point of that one: the Torznab key's text (architecture §10.14.1). The order /help lists its terms in stays as X-help-terms decided.

- **Torznab key text says "Torznab access", not "Torznab scope".** The app's own words for what such a key needs are "Torznab access" (Settings → Outputs: "A key with only Torznab access is safer"; zh "只有 Torznab 权限的密钥更安全"), so the popover now reads "Give it Torznab access only." and zh "只给它 Torznab 权限。". The glossary (`docs/ui-glossary.md` `torznab_key`) names the scope by its key, `torznab`, which is the contract's term for the data, not a label; nothing in it changes. A test checks the help text against the Settings → Outputs message in both locales, so the two can't drift apart unnoticed.
- **Keeping related terms together in the /help index was considered and declined (builder's call as acting runner, size budgets).** The index lists the popover terms first and the rest after, which splits pairs such as ≈ and DHT estimate. An explicit order list fixes that, but costs about 70 B gzipped on the Help route, which had 4 B of headroom under its limit on `main` (the wording fix above uses those 4 B), so it would need a size-limit raise. The index's search box already finds any term by its name or text, so the order isn't worth a raise. No size limit changes in this slice.
- **Unchanged:** every term keeps its `#term-<key>` id and its place in the list, so each popover's "More in Help" still lands on its entry; which module holds a term (popover or index) is as X-help-terms decided.

## Size
Measured with `npm run size:ci`, gzipped, `origin/main` 2c518170f → this branch: Help route (own JS + CSS) 13,256 → 13,260 B (limit 13.26 KB, now at it); Help topic route 12,110 → 12,110 B (limit 12.11 KB); Help term popover (on demand) 34,922 → 34,920 B (limit 36.05 KB). No limit changes.
