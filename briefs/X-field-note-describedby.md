# X-field-note-describedby (builder brief, 2026-12-11)

**Slice:** X-field-note-describedby (read its runner/slices.yaml entry on main). Web. Fresh Opus review.
**Branch:** `slice/X-field-note-describedby` from current `main`.
**PR title (exact):** `X-field-note-describedby: Every settings field's note is read with its input`
**Owns:** `web/src/lib/features/settings/form/SettingField.svelte`, `web/src/lib/features/settings/form/*.test.ts`, `docs/decisions/2026-12-11-X-field-note-describedby.md`. Control.svelte and the field primitives are outside; if the pattern needs them, stop and ask (step 0) unless it's a one-line pass-through, which you name in the PR.

## Source
Runner records r25 (from X-vpn-bind-ui): `f.note` isn't in the input's aria-describedby. #1404 (X-field-layout) just changed SettingField.svelte: read it and its decisions file first, including how a switch now carries `{...cp}`. One pattern for every field type (text, number, select, switch, lazy widgets): describedby lists help, note and error ids that exist, in a stable order, with no dangling ids.

## Do
1. Implement the pattern; a unit test per field type that the note is in the accessible description, and that no id is referenced without an element.
2. `npm run size:ci` must pass with no limit changed; if it can't, stop and report exact bytes (step 0).
3. No Chromium here; leave Playwright to CI.
