# X-help-terms (builder brief, 2026-12-11)

**Slice:** X-help-terms (read its runner/slices.yaml entry on main). Web. Fresh Opus review.
**Branch:** `slice/X-help-terms` from current `main`.
**PR title (exact):** `X-help-terms: Glossary popovers for the terms the help pages use`
**Owns:** `web/src/lib/ui/help/**`, `docs/decisions/2026-12-11-X-help-terms.md`, its own tests. Messages files or help page content outside owns: a small, named touch is fine; stop and ask for more.

## Source
Runner records r25 (from #1192, X-help; docs/decisions/2026-11-28-X-help.md): X-help ships a popover only for what ≈ means. Step 0 decides whether more terms earn a popover, given the popover chunk's lazy cost, then adds them in en and zh. Use docs/ui-glossary.md as the source of terms and definitions (don't invent definitions; quote or tighten the glossary's). Audience per docs/owner-decisions.md §2.14.

## Do
1. Step 0 in the decisions file: list candidate terms the help pages actually use, the lazy-chunk cost per term, and which earn a popover. If none should, say so and stop with a PR that records it only if the brief's slice entry allows a no-op; otherwise report.
2. Add the chosen popovers, keyboard and screen-reader accessible like the ≈ one, en and zh.
3. `npm run size:ci` with no limit changed (popovers must stay lazy); else stop with exact bytes.
4. No Chromium here; leave Playwright to CI.
