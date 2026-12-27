# UI-look: a first look at the new design (1.1)

**You build:** a look at Lodestar in the owner's design kit, on the branch `slice/UI-look`, from `runner/ui-new-design`. It isn't merged and needs no pull request. Its pictures go to the owner, and what it teaches goes into the plan. Don't touch `main`; 1.0 is being finished there.

**Read first:** `docs/plan/2026-12-27-v1.1-new-design.md` (all of it; section 3 holds the rulings), `docs/design-kit/START-HERE.md` and its `docs/`, `docs/design-kit/preview.html` in the browser, then `docs/architecture.md` §10. Use the skills in `.claude/skills`: `application-interface-design` first, `theming-and-skins` for skins and palettes, the subject's owner for what's left open, `design-review` on your own pictures.

**Scope**
1. **Skins and colors:** the five skins as CSS; the theme compiler's tokens fed to the kit's names; Riverstone as the start, Atkinson in all skins; the kit's 40 color sets through the compiler, with a list of those that miss a gate.
2. **The frame:** top bar, rail with the plan's sections, page head, bottom bar, at all widths. Real data from the app's stores and test fixtures. Nothing made up: leave out what Lodestar doesn't know.
3. **Search** with results as a list and as a table, filters, the selection bar and the details panel. Keep every function it has today; list what you left for later.
4. **Appearance:** skin, colors (the 24 families and the 30 palettes, easy to find one in), density, text size.
Other pages may look wrong; say so on them with nothing but the frame.

**Measure and report:** the first load against 100 KB, with Modern alone and each skin's own file; how you kept the kit's bare-element rules off unmoved pages; what the plan has wrong or left out; for each slice of the plan, how large it looks.

**Pictures:** Modern light and dark, and each other skin in one of them: Search with the details panel, at 1440 x 900; Modern light also at 390 and 768; Appearance once. English, the neutral fixture names, `deviceScaleFactor: 2`, `--trace off`. Put them in `web/e2e/look/` on your branch.

**Order:** send me your approach in a few lines first (step 0) and go on without waiting unless I object. Send pictures as soon as Search in Modern stands, not only at the end. Look at each picture yourself and fix what's off before you send it.

**Rules:** no color outside the token files, no skin id in a component; names from the DHT are text only; English and Chinese; no push to any other branch; be frugal with tokens and CI (push rarely).
