# X-first-view-headroom: Search's first view gets byte headroom back

Runner brief, 2026-12-06. Web, Sonnet. From the blocker register, B-10.

**Why:** Lighthouse's total-byte-weight budget (`web/lighthouserc*.json`, 102,400 B) has about 21 B of room on main. Every first-view change so far took its measured bytes and nothing gave any back, so the next first-view change will fail. #1336 had to restructure to stay under it.

- **Branch:** `slice/X-first-view-headroom`, from current main, **after #1341 (X-shell-pill-width) merges**. That PR changes the shell's first-view bytes; start from its numbers.
- **PR title:** `X-first-view-headroom: Search's first view gets byte headroom back`.
- **Owns (provisional):** `web/.size-limit.mjs`, `docs/decisions/*-X-first-view-headroom.md`, and the first-view modules step 0 names. The runner grants them.
- **Goal:** at least 1,024 B of room under the Lighthouse byte budget on the Search first view, in en and zh, with **no gate lowered or loosened and no budget raised**. Every size-limit entry the work touches is re-measured and tightened to measured + the usual margin.
- **Also:** the Toaster chunk isn't measured by any size-limit entry, on main too (about 107 B). Add an entry for it.

## Step 0
Measure on main (after #1341): the Lighthouse total-byte-weight for Search's first view, and the largest contributors (chunks, CSS, fonts, messages). Send the runner by message:
- where the bytes can come from (dead code, messages loaded early that the first view doesn't show, CSS that only later views use, duplicated helpers, work that can move to a lazy chunk);
- the bytes each would save;
- the files;
- any visible change. Normally there is none; anything visible needs the runner's call.

Wait for the go.

## Rules
- No change in behaviour, text, layout or CLS (CLS ≤ 0.0005 stays). The e2e, visual and a11y suites stay green without new snapshot baselines, unless the runner agrees to one.
- `npm run size:ci` and the Lighthouse job are the measures. Quote their numbers before and after in the PR body.
- Before `ready`, `git diff --stat origin/main...HEAD` lists only owned or granted files.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
