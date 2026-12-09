# X-alert-noun-text (builder brief, 2026-12-09)

**Slice:** X-alert-noun-text (runner/slices.yaml). Opus, core (text.rs handles untrusted input). A fresh Opus reviewer checks it, plus /security-review.
**Branch:** `slice/X-alert-noun-text` from current `main`.
**PR title (exact):** `X-alert-noun-text: Alert as the one noun in notifications, the digest, RSS and /status`
**Owns:** `crates/integrations/src/notify/text.rs`, `crates/integrations/tests/**`, `docs/decisions/2026-12-09-X-alert-noun-text.md`. If a string lives outside these files (RSS, /status, golden files), stop and return the question with the file list.

## Source
UI review 2026-11-13 04 §6f, placed by `docs/decisions/2026-11-14-runner-ui-review-placement.md`; the web side landed as X-alert-noun (`docs/decisions/2026-12-05-X-alert-noun.md`). `docs/ui-glossary.md` is the authority for the noun.

## Do
1. Wording only: make "alert" the one noun for what the user sets up (replacing older nouns the glossary retires) in notification text, the digest, RSS and /status strings that text.rs builds.
2. The cleaning and escaping of untrusted names and the withheld-private-items note stay exactly as they are, with their tests. Don't touch any escaping or truncation code path.
3. Update the tests/goldens that pin the old wording; add a test that fails if a retired noun reappears in text.rs output.
4. Checks: CLAUDE.md "Before pushing" Rust checks. No CPU load tests 06:00Z-15:00Z.
