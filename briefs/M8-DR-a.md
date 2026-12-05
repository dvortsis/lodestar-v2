# M8-DR-a: Design review, early part: the 1.0 screens that are already final

Runner brief, 2026-12-05T19:13Z. Opus, docs (a review; no product code). Spec: architecture §10.17 (review and validation process) and §17; `runner/slices.yaml` entries M8-DR-a and M8-DR; runner records r24 (the split).

- **Branch:** `slice/M8-DR-a` from current main. **PR title:** `M8-DR-a: Design review, early part: the 1.0 screens that are already final`.
- **Owns:** `docs/review/v1/early/**` only. Ask the runner, naming the file, before touching anything else. That includes web code, the 2026-11-13 review's scripts and any doc outside that folder. If a script needs a change, copy it into `docs/review/v1/early/scripts/` and change the copy.
- **Deps:** E-M6, done.

## Scope: the screens the runner names as final
In scope, every one by eye at 320, 390, 768, 1024, 1366, 1440, 1920 and 2560 px, Riverstone light and dark plus the rotating theme sample:
- Login, Welcome and Setup (the wizard, every step);
- Search **results** and the results drawer: everything on `/search` except the query bar;
- the torrent detail page (`/t/[hash]`) and Compare;
- Discover;
- Alerts (list and detail);
- Insights and its stages, **except** the workers stage and the status pill's fleet states;
- Logs;
- Help (index and a page);
- Settings, every section, **except** the crawl-interface field in the network section;
- Updates and Companions with real state, as far as the fixture server allows. Say what you couldn't reach.

Out of scope, because they're still changing for 1.0 and M8-DR covers them later:
- the query bar (RX-2);
- the Workers screen and fleet states (WK-16, through WK-G);
- the crawl-interface field (X-vpn-bind-ui).

Track U fill work isn't waited for. Review what's on main; a later change is M8-DR's delta.

## How
1. Use the `design-review` skill from the owner's `ui-design-skills`, under the order of authority in `CLAUDE.md`. The owner's choices and §10 come first; the skills fill only what those leave open. Also use `analytics-validation` for the numbers on Insights and the counts on Search.
2. Drive the real server on fixture data, as `docs/review/2026-11-13-ui-ux/README.md` describes. Use its scripts (`sweep.mjs`, `measure.mjs` and the `check-*.mjs` files) for axe, overflow, target sizes, spacing, radii, control heights, type, motion, zoom and text spacing. Chromium is at `/opt/pw-browsers`; set `PW_CHROMIUM_PATH=/opt/pw-browsers/chromium` and never run `playwright install`.
3. Check each earlier finding (01-review B/I/P, 04 U/D) on the in-scope screens: fixed, still open, or changed. Don't re-report what an open slice already covers; name the slice instead.
4. Don't commit screenshots or per-screen JSON. The scripts regenerate them. Up to about 12 small PNGs that show a finding are fine, under `docs/review/v1/early/images/`.

## Output
- `docs/review/v1/early/README.md`: scope, the commit reviewed, the widths and themes, how to repeat it, and what wasn't checked.
- `docs/review/v1/early/findings.md`: one row per finding with id (`DR-a-01`, …), severity (blocking, important, polish), screen, width or theme, what's wrong, the §10 or skill rule it breaks, and a suggested fix.
  - Blocking: wrong data, an unusable control, an axe serious or critical violation, content clipped or overlapping at a listed width.
  - Important: a clear break of §10 or a contract doc.
  - Polish: everything else.
- **Security, content-safety or privacy findings never go in any file or PR text.** If you find one, send it to the runner by message only, and the runner holds it.
- The runner turns the findings into X-* slices. Don't edit `runner/*.yaml`. Instead, end your ready message with a proposed grouping: slice id, title, findings and owned paths for each.

## Step 0
Before reviewing, send the runner by message:
- the commit you'll review;
- the screen list you'll actually cover, and anything you can't reach on fixture data;
- the script changes you need, if any;
- an estimate.

Wait for the go.

## Rules
- Push once per round of fixes. No fixed sleeps in any script; wait for a condition with a deadline of at least 10 s.
- New times are UTC (`Z`). No hosts, addresses or local paths in the files.
- Run `npm run check` in `web/` only if you touch anything there (you shouldn't). Docs-only PRs still need green CI.
- Then follow `.claude/skills/steward/SKILL.md` and message the runner `ready <PR> <full sha>`. The runner merges.
