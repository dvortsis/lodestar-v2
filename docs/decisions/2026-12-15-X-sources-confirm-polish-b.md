# X-sources-confirm-polish-b decisions (#1490)

Follow-ups from the runner's review of #1489 (`2026-12-15-X-sources-confirm-polish.md`). The runner set the items, 2026-12-15; the choice in the first bullet (widen the doc, not the message) was left to this session.

- **`credentials_saved` names a side effect, so the `reason` doc is widened rather than the message changed.** `ErrorBody.reason` (and `ApiError::reason`) now says it can also name what a refused request did all the same, which the `message` doesn't. The refusal's message stays the enable's own sentence. Reason: the dialog already shows "Your details were saved" from the `reason`; repeating it in the message would show it twice.
- **The credentials route's doc says it sends no consent.** A Restricted or Overlay source's acknowledgement is given with `PATCH /sources/{id}`, so a `409 consent_required` from `PATCH /sources/{id}/credentials` means turning it on there. The OpenAPI files are regenerated.
- **No answer after sending the values reloads the list.** When the combined request gets no reply (the network), whether the values were stored isn't known. The dialog already left out "Nothing was changed"; it now also reads the list again, so the row shows what the server holds.
- **`source_consent_names_each_class` now fails without Lodestar's override.** It locks the store `Control` reads and polls `source_consent` once for every id: each answer is ready at once. The default calls `sources()`, which reads the store on a blocking task, so its first poll is pending. This replaces the "not tested" note in `2026-12-15-X-sources-confirm-polish.md`.

## Tests
- `crates/lodestar/src/ops/tests.rs`: `source_consent_names_each_class` (the store-lock check).
- `web/src/lib/features/sources/dialogs.test.ts`: "reloads the list when no answer came after sending the values".
- `crates/api/tests/ops.rs`: the doc comment on `store_and_enable_take_one_check` now says the four tries left all go through.
