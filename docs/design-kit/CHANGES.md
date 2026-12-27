# Changes

## 2026-12-27, second version

For an app that already uses the first version. Copy `ui/` again if you left it unchanged. Otherwise take the files below.

| What | Take | Then |
| --- | --- | --- |
| **Rows of entities**: the name has the first line, and everything else stands on the bottom line | The section "A list of entities" in `ui/styles/patterns.css` | Give each row the order of `sample/Sources.tsx`: `.entity-identity`, `.entity-about`, `.entity-status`, `.entity-counts`, `.row-actions`. Show an empty bar where there is none (`NoMeter`), and a state in every row |
| **Words for taking away**: one word for each way, never "Discard", and "Clear selection" is now "Deselect all" | The table in `docs/wording.md` | Go through all labels, tooltips and messages |
| **Clear or delete many** | `.queue-selection` in `patterns.css` | Follow `sample/Tasks.tsx` and "Clearing and deleting many" in `docs/behavior.md` |
| **Rule builder** with drag and drop, suggestions and undo | `RuleBuilder.tsx`, `RuleFlow.tsx`, `ruleModel.ts`, `ruleParts.ts`, `ruleDrag.tsx`, `SuggestField.tsx`, the new icons, and the two last sections of `patterns.css` | Only if the app has rules, filters or automation. See `docs/parts.md` and `sample/Rules.tsx` |
| Small: "Clear all" beside filters stands a little apart | `.filter-chips .link-button` in `workspace.css` | |

Skins, palettes, tokens and the frame are the same as before.
