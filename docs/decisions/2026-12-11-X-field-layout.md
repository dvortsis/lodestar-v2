# X-field-layout decisions (#1404)

The Settings field layout from the UI review of 2026-11-13 (P4: "Boolean fields render an empty label row: a blank line with only the ⋯ menu, or a lone changed-dot"), deferred by X-settings-find because it cost about 100–120 B on every Settings first view (runner records r14). Done here at no size cost: no limit changed. §10.10.4's parts of a field are unchanged; only where a switch sits moved.

## The switch takes the label's row (§10.10.4, UI review P4)

- **A boolean field is one row:** the switch with its own label, the changed-from-default dot after it, and the ⋯ menu at the row's end. Before, the header row held only the dot and the menu, and the switch sat alone on the next row. The toggle primitive carries its label, so the switch is the label: nothing is lost, and the label is still always visible (§10.10.4).
- **The DOM order is the visual order:** switch, dot, menu. Nothing is reordered with CSS, so keyboard and screen-reader order match what's seen (WCAG 1.3.2, 2.4.3).
- **The switch's wrapper is the field's control area** (`data-control`), as the control's row is for every other field. A link to the field (`#<key>`), the error summary and Settings find still focus the switch and never the menu beside it. A locked switch takes no focus, as before. Unit tests cover both.
- **The switch moved from `Control.svelte` into `SettingField.svelte`,** so the field doesn't render one control in two places. `Control.svelte` now holds the text input only; the other controls still load on demand.
- **Help and errors stay tied to the switch** (`aria-describedby` from the field), as they were.
- **The switch keeps the toggle primitive's own text style** (body size, regular weight), the style of every switch in the app, rather than the label row's small medium label. It's the control's own label, as before, and the primitive (`$lib/ui/fields/Toggle.svelte`) is outside this slice's owns; matching the label style would need a prop there.
- **Automatic (`x-auto`) fields are unchanged:** their label row has a label, and the Automatic switch stays in the control area. No boolean setting has `x-auto` (the server's `Auto` is a number or a string), so a switch field has no Automatic switch; one that did would need its own layout, as the comment in `SettingField.svelte` says.

## How it pays for itself

Measured with `npm run size:ci` against main at the branch point. Every entry passes with its limit unchanged:

- Settings section (own JS + CSS): 33,705 → 33,699 B (−6);
- the Settings first views that carry the field (Logging, Insights, Integrations, Language, Notifications), the upload watch part and the wizard steps: −4 B each;
- the global CSS, the Alert route and the Welcome route: unchanged (14,357, 35,932 and 12,316 B).

The savings:

- **The marker's `display: inline-block` and `vertical-align: middle` are gone.** The dot is a flex item of the label row, where neither applies. It gains `flex: none`, so a long label wrapping beside it never squeezes it into an ellipse.
- **One toggle branch instead of two:** the switch's markup and handlers moved, not copied, and the empty control row a switch used to render is gone.
- **`flex: none` rather than the `flex-shrink` property name:** Tailwind reads the bare word `flex-shrink` in a scanned file as its legacy utility and adds it to the global CSS (+4 B), as it does `divider` (runner records r15).

## Not done here

- **The Overview's order below 1024 px** (X-settings-find's decisions say "X-field-layout does it with the DOM restructure, together with P4"). It's in the Overview screen, outside this slice's owns (`settings/form/**`), so it's left for the runner to place.
- **The status line's empty row:** a field with no status still renders an empty status block. It adds a gap, not a visible row, and it isn't part of P4.
