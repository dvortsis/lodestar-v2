# X-field-note-describedby decisions

Runner records r25, from X-vpn-bind-ui: a settings field's note (`f.note`, what the merge says when it dropped an edit because the field is now locked) wasn't in its control's `aria-describedby`, so a screen reader on the control never heard it. Now every field type reads it, through one pattern. No size limit changed.

## The note joins the field's help (§10.10.4)

- **The note is part of the help:** the field's help, then the set note (what a setting doesn't cover, X-vpn-bind-ui), then the note, joined into the one help text that the field primitive (`$lib/ui/fields/Field.svelte`) renders under the control with the help id. Every control already takes that id in its `aria-describedby`: text, number, select, segmented, radio, switch, the Automatic switch while on, the slider's number, the JSON fallback, the chip list's input, the secret and registered widgets. So the pattern is the one X-vpn-bind-ui chose for the set note, and no control or primitive changed.
- **A field with no help still gets an id:** the help is the note alone then, and the control's `aria-describedby` names it. With no help, set note or note, there is no help element and no id, as before.
- **Order:** help, set note, note, then the error (its own element after the help, as before). Each id appears once, and only for an element that exists: a locked secret or locked chip list has no input, and nothing points at one.
- **Joining:** a space between parts in en. zh puts no space after its full stop (`。`, and `！` `？`), as everywhere else in `messages/zh.json`, so the join drops the space after those. Every field's help ends with sentence punctuation in both languages, so the parts read as separate sentences. This also corrects the set note's zh join from X-vpn-bind-ui, which had a space after `。`.

## Runner's call, flagged to the owner (§2.19, §2.26)

- **The note's look changed.** It was its own line below the preview and any conflict, in body-coloured small text after an info icon. It is now the end of the muted help text under the control, with no icon, above the error and the status line.
- **Why:** the separate line with its own id cost 71 B on eight Settings first views (measured on the first attempt), over their limits. Folding the note into the help saves bytes instead, so no limit is raised. The builder, acting as runner, chose this over raising the limits (`docs/owner-decisions.md` §2.26 for UX and size). The note is still shown, and now read, while it holds.

## Size

Measured with `npm run size:ci` against main at the branch point (bytes, before → after). Every entry passes with its limit unchanged:

- Settings section (own JS + CSS): 33,699 → 33,631 (−68);
- Settings Logging, Insights, Integrations, Notifications and Language first views: 45,412 → 45,373, 46,213 → 46,175, 45,391 → 45,353, 46,483 → 46,445, 45,783 → 45,750 (−33 to −39);
- Settings upload watch part: 25,412 → 25,383 (−29); Wizard steps: 60,897 → 60,868 (−29);
- every other Settings first view, the Settings overview and the Welcome route: −4 or −5;
- Settings logging files and preview (on demand): 9,276 → 9,277 (+1).
