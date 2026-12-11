# X-upd-notice-owners (builder brief, 2026-12-11)

**Slice:** X-upd-notice-owners (read its runner/slices.yaml entry on main). Rescoped by the builder (acting runner) at step 0 to include the server side: Opus, updater code, so a fresh Opus review and /security-review if it can run.
**Branch:** `slice/X-upd-notice-owners` from current `main`.
**PR title (exact):** `X-upd-notice-owners: Updates: the notice for a Windows update refused with owners_unconfirmed says what to do`
**Owns:** `web/src/lib/features/settings/updates/**`, `crates/lodestar/src/update/windows/check.rs`, `crates/lodestar/src/update/windows/helper.rs` (the copy path's answer code only), `crates/lodestar/src/update/windows/rollback.rs` (only if the code must travel from CopyRefused), `crates/api/src/dto/updates.rs` (doc text for the new notice only), `openapi.json`, `web/src/lib/api/schema.d.ts` (regenerated), `docs/decisions/2026-12-11-X-upd-notice-owners.md`, its own tests. Update this slice's runner/slices.yaml `owns` to match (steward §1 step 4).

## Source
Runner records r29; X-sec-S5-11-12 (#1211) on main introduced the `owners_unconfirmed` refusal — read its decisions file and the server code that returns it to learn exactly what the user must do to fix it (don't invent steps). Audience per docs/owner-decisions.md §2.14: plain words, the safe choice, en and zh.

## Do
1. The Updates screen names the refusal in plain words with its next step, en and zh, accessible (status text, not colour alone).
2. Unit tests that fail on main.
3. `npm run size:ci` with no limit changed; else stop with exact bytes (step 0).
4. No Chromium here; leave Playwright to CI.

## Step-0 answers (builder, acting runner, §2.26/§2.19)
1. Server: add the notice code `install_refused_owners`. `status()` in check.rs reports it instead of `install_failed` when the helper's last answer for a newer version is `refused` with code `owners_unconfirmed`; the copy path keeps the code too (set `code` from `CopyRefused.why` when it is `owners_unconfirmed`). No new status field; `notices: string[]` gains one documented value. No change to when the helper refuses.
2. Web: one NOTICE_ORDER entry, en and zh title and body, tests that fail on main.
3. Wording, grounded only in what the code does (no invented steps): nothing was installed or changed; Lodestar couldn't confirm which Windows account owns some running programs, so it didn't install; try Install now again; if it keeps happening, the Windows Event Log has an entry from Lodestar's update helper with the count. Don't suggest restarting Windows or anything else not in the code.
4. Rust tests for both paths (direct install and copy) that fail on main; Windows-only code compiles on Linux where possible; rely on CI's Windows jobs.
