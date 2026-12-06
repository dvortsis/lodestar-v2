# X-dra-status-pill: Design review DR-a-04 and DR-a-06 fixes (important, top bar status pill)

Runner brief, 2026-12-06. Sonnet helper (UI). From the M8-DR-a design review (#1330, `docs/review/v1/early/findings.md`). Both findings are Important, so this slice must land before the release/v1.0 cut. The runner reviews and tests the result before merge.

- **Branch:** `slice/X-dra-status-pill` from current main. **PR title:** `X-dra-status-pill: Design review: DR-a-04 and DR-a-06 fixes (important, top bar status pill)` (if runner records r45, PR #1335, lands first with a different title for this id, use that one).
- **Owns:** `web/src/lib/shell/StatusPill*`, `web/src/lib/shell/TopBar.svelte`, the shell's status helpers (`web/src/lib/shell/status*` if present; name the real files at step 0), the shell messages for these strings (en and zh), this slice's tests and e2e spec, `docs/decisions/*-X-dra-status-pill.md`. Size-limit entries and anything else are granted at step 0.
- **Never beside** X-alert-noun's toast change (`web/src/lib/ui/feedback/**`) if you'd need those files; you shouldn't.
- **Communication:** message the runner (`send_message` to `@parent`) for step 0 and `ready <PR> <full sha>`.

## The findings (verbatim from the review)
- **DR-a-04 (Important; top bar, status pill; all widths):** The pill reads "Connecting…" until the first pointer or key event: it stayed so for 30 s on an untouched page, and became "Warming up · …" about 4 s after a mouse move. Loading the pill on the first interaction (or after 30 s) is a recorded decision (`docs/decisions/2026-10-22-W9.md`; S-search-1 rejected starting it on idle), so the timing stands. The wording doesn't: the server is connected the whole time, so "Connecting…" is a state that isn't true. Suggested fix: keep the lazy load. Until the stream loads, show a neutral placeholder (the icon alone, or "Status") instead of "Connecting…" (`TopBar.svelte`'s static pill). This touches the first-load bundle, which has about 0.8 KB left, so the wording must fit in it.
- **DR-a-06 (Important; top bar, status pill; 1024 px and up):** "Warming up · 0 harvested · 0 stored" sits beside "2,208 searchable". The pill counts since this start but doesn't say so, so it reads as an empty index. Rules: §10.9.3 (every figure names its time base); 04 U27. Suggested fix: name the time base ("0 new since start"), or show the stored total when nothing is being harvested.

## Step 0
Send the runner:
- The real files and lines for the static pill, the lazy pill and their strings (en and zh).
- DR-a-04: the placeholder you propose (text or icon, its accessible name, what screen readers hear before and after the stream loads), and that the W9 lazy load is unchanged.
- DR-a-06: which option and the exact wording, checked against `docs/ui-glossary.md` and §10.9.3. If "stored" is a different figure from "searchable", say what each counts.
- Size: the first-load bundle's current margin (`npm run size:ci`) and your expected change. The first view must not grow past its limit; trim first.
- The files you'll change, an estimate of changed lines, and the tests (vitest for the placeholder and the wording; an e2e that the untouched page never shows "Connecting…" while connected; each must fail without its change).
Wait for the runner's go.

## Rules
- Owner UI rules in CLAUDE.md: tokens only (no hex), the §10.2 spacing ramp, `docs/ui-glossary.md` words, en and zh both.
- No fixed sleeps in tests; condition waits with deadlines of at least 10 s (the lazy pill's 30 s timer: use a fake clock or the interaction trigger, never a 30 s wait).
- Before pushing: `npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci`, `npx playwright test` for the specs you touch (`PW_CHROMIUM_PATH=/opt/pw-browsers/chromium`; never `playwright install`).
- Check every claim in the PR body and the decisions file against the code and the tests before `ready` (B-7).
- Write the branch name out in full when pushing (`git push -u origin slice/X-dra-status-pill`). Push once per round of fixes.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.
