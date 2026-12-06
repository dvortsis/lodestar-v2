# X-dra-results-rows: Design review DR-a-10, DR-a-11 and DR-a-19 fixes (important, search rows and drawer)

- **Kind:** web. **Branch:** `slice/X-dra-results-rows` from fresh `origin/main`. **PR title:** `X-dra-results-rows: Design review: DR-a-10, DR-a-11 and DR-a-19 fixes (important, search rows and drawer)`.
- **Owns:** `web/src/lib/features/search/results/**`, `docs/decisions/*-X-dra-results-rows.md`. At step 0 it may take DR-a-19's drawer host (`web/src/lib/features/detail/DetailHost.svelte`, `web/src/lib/features/detail/host.css`); name any other file then. DR-a-11 also names Discover rows: if they don't share the search row component, name the file at step 0.
- **Spec:** `docs/review/v1/early/findings.md` (the findings, verbatim below), §10.4, §10.12, §10.15, `docs/design-tokens.md`, `docs/ui-glossary.md`.

## The findings (verbatim from docs/review/v1/early/findings.md)
| DR-a-19 | Important | Search, results drawer | 1024 px (x-large, 1024–1365) | The drawer overlays the results as planned, but it covers the right half of every row and the end of the count ("7 groups · 12 torre…"), so the rows beside it show cut off mid-title. §10.15 says the x-large overlay "keeps the list visible" | §10.15 (x-large: the drawer overlays the results and keeps the list visible); 01 I1 (fixed from 1366) | Keep the overlay without a scrim, so the list stays visible. While the drawer is open, switch the covered rows to their narrow layout, or start the overlay below the toolbar so the count stays whole |
| DR-a-10 | Polish | Search rows | 320 and 390 px | Titles cut off about 80 px before the row's edge: the space is held for row actions that aren't shown at this width ("Ilsa Marrowfield - The Lanter…") | §10.4 rows; `responsive-layout` | Release the action column's space when the actions are hidden |
| DR-a-11 | Polish | Search and Discover rows | All widths | A torrent never scraped shows a bare "—" in the seeders slot, with no icon ("305 MiB — 6 days ago"). Screen readers hear "never scraped"; sighted readers can't tell which fact is missing | §10.12 (null is "—" in its labelled place); status is icon plus text | Keep the seeders icon before the dash, or show "— seeders" in the comfortable row |

## Rules
- **Step 0:** message the runner the plan for each finding (for DR-a-19, which of the review's two options and why), the refined owns, and any first-view byte change you expect. Wait for `go`.
- Check at 320, 390, 768, 1024, 1366 and 1440 px, light and dark. e2e baselines that change are regenerated only for this slice's own changes; say which and why.
- Tokens only (no hex, no arbitrary values), spacing on the §10.2 ramp, strings in en and zh.
- `npm run check`, vitest for touched features, `npm run build`, `npm run size:ci`, the touched e2e specs. Any first-view growth needs the runner's call before you push.
- Self-review per `.claude/skills/steward/SKILL.md`, then message the runner `ready` with the head sha.
