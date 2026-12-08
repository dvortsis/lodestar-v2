# X-start-wait-strings (builder brief, 2026-12-08)

**Slice:** X-start-wait-strings (runner/slices.yaml). Sonnet, helper, text only. A fresh Opus reviewer checks it.
**Branch:** `slice/X-start-wait-strings` from current `main`.
**PR title (exact):** `X-start-wait-strings: Restart-wait wording matches D-start (events, Dockerfile, wizard)`
**Owns:** `crates/lodestar/src/logging/events.rs`, `packaging/docker/Dockerfile`, `web/src/lib/features/wizard/messages/en.json`, `web/src/lib/features/wizard/messages/zh.json`, `web/src/lib/features/wizard/WizardPage.test.ts`, `docs/decisions/2026-12-08-X-start-wait-strings.md`.

## Source
`docs/decisions/2026-11-28-runner-records-r20.md` (X-start-wait-strings entry) and D-start's hand-off in `docs/decisions/2026-11-27-D-start.md` (#1148). Read both first, and the UX-start decisions file.

## Do
1. Step 0 (yourself): read the sources and the current text. List each string to change, old and new wording. If UX-start already replaced `wizard_how_cold`, leave the wizard files alone.
2. Change only wording, so it matches what D-start and UX-start settled:
   - the two restart-witness event messages in `logging/events.rs` that say restarts wait out the sampling delay;
   - the Dockerfile comment saying the first start after an update waits out the full suppression;
   - `wizard_how_cold` (en and zh) and its two `WizardPage.test.ts` checks, only if still present.
   No behaviour change, no new keys unless step 0 shows one is needed.
3. Checks: the Rust and web checks in CLAUDE.md "Before pushing" (crate-scoped `cargo test -p lodestar` is fine while iterating; run the full set once before the push).
4. Decisions file `docs/decisions/2026-12-08-X-start-wait-strings.md`: what changed and why.
