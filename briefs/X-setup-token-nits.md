# X-setup-token-nits (builder brief, 2026-12-09)

**Slice:** X-setup-token-nits (runner/slices.yaml). Opus core (auth; untrusted input). Fresh Opus review plus /security-review.
**Branch:** `slice/X-setup-token-nits` from current `main`.
**PR title (exact):** `X-setup-token-nits: Setup-token check follow-ups: its own log label, the anchor kept on return, a fast boot-deadline test`
**Owns:** as in its slices.yaml entry: `crates/api/src/auth.rs`, `crates/api/src/auth/log_events.rs`, `crates/lodestar/src/settings/golden/logs_catalog.txt`, `web/src/lib/features/settings/logging/**`, `web/src/routes/+layout.ts`, `web/src/routes/layout.test.ts`, `web/src/lib/features/auth/token.ts`, `crates/api/src/auth/http.rs`, `docs/decisions/2026-11-22-X-setup-token-boot.md`, `docs/decisions/2026-12-09-X-setup-token-nits.md`.

## Source
Runner records r16 (`docs/decisions/2026-11-23-runner-records-r16.md`), from the API lane's review of #1083, and `docs/decisions/2026-11-22-X-setup-token-boot.md`. #1381 (X-alert-noun-text, merged 3e8fbbac) just changed log event texts, the logs catalog and the logging en/zh messages: build on main as it is now.

## Do
1. The Continue check logs action `setup_token` with its own label in the log catalog and the Settings > Logging Check filter, not as a failed setup. Update the catalog golden and the en and zh messages.
2. The boot redirect keeps `location.hash` in `next`, so returning lands on the same anchor; only a same-origin relative path is ever accepted as `next` (keep the existing open-redirect guard; add a test that an absolute or protocol-relative `next` is still refused).
3. The 5 s boot deadline is injected in `layout.test.ts` so the test runs fast with no fixed sleep.
4. Retry-After: the server's form and the client's parsing agree (the date form handled or the choice commented), with a test.
5. `http.rs` module doc reflowed; the doubled blank line in X-setup-token-boot's decisions file removed.
6. No size-limit raise: the Search route and Welcome entries must stay within their current limits (`npm run size:ci`). If any entry goes over, stop and return the numbers.
7. The setup token's attempt limit and lockout stay exactly as they are; nothing new about the token is revealed in logs or responses.
