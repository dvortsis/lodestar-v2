# X-va-theme-gates decisions

Package VP-4 of the visual audit (`docs/reviews/2026-12-22-comprehensive-audit/VISUAL_AUDIT.md`): VA-035, VA-082, VA-100, VA-031 and VA-101. The runner approved the rules and figures by message (2026-12-25Z). No family's own colours change.

- **Runner refinement of §10.18: Riverstone light's field border is `#82909C`,** no longer `#8796A2`. The old one has 3.04:1 on the surface but 2.79:1 on the page, where most fields stand. The new one has 3.27:1 and 3.01:1. The border is derived, not one of the colours the owner chose, and `--data-4`, `--color-neutral` and every supplied value stay. Riverstone dark's border passes and stays.
- **The field border must have 3:1 on the page and on the surface** (VA-082). Ten light themes fell short on the page.
- **The field border is a grey in every theme** (VA-035). It was the theme's fifth categorical colour, which is a grey in Riverstone and the muted families and a colour in 23 themes. There it now comes from the text's hue, with little chroma: 3:1 in light themes, 4.5:1 in dark ones, as Riverstone dark's has 4.69:1 on the surface. Besides Riverstone light, three themes darken a little for the page (Ember, Lavender Field and Moss light), and 21 don't change.
- **A page that no such border can stand out from** (a custom theme with two far-apart grounds) gets the best one there is, and the editor's report names the failed check.
- **Info differs from the warning by ΔE_ok 8 or more** (VA-100). Where the primary is nearer than that (Ayu light and dark, Ember light and dark, Sepia light and dark, Sandstone light), info is the ink of the theme's first categorical colour, a blue in all seven. A theme that misses it gets a warning, not a failure, so nobody's custom theme is refused for it; a test holds our own themes to it.
- **Info has the same 4.5:1 gate as the other inks,** as it's no longer always the primary.
- **A disabled checkbox, radio, switch, slider or field is drawn at 60%** (VA-031), Riverstone included. daisyUI draws the first four at 20% or 30%, an outline of about 1.2:1 at worst; now it's more than 1.8:1 in every theme. A field's text was at 40%.
- **The theme picker's cards** (VA-101) have the neutral border, with the same border on their radios, three columns from 1024 px and a sample button with 8 px corners that no longer looks like a pill.
- **A custom theme saved before this keeps its old border and info colour** until it's saved again, as it's stored finished. There's no migration.
- **Open, for the design review:** a switch that is on has the same empty track as one that is off (the second half of VA-082). A disabled button's label is at daisyUI's 20%.
- **Elsewhere:** Settings' find box (VA-039) takes the field border in X-va-settings. The status page's own copy of the border (`crates/lodestar/src/status.html`) is unchanged.
- **Owns:** `web/scripts/themes-core.ts`, `web/scripts/themes.test.ts`, `web/src/lib/theme/**`, `web/static/themes.json`, `web/src/lib/features/appearance/appearance.css`, the changed snapshot images in `web/e2e/`, this file.
