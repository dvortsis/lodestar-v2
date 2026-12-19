# X-notify-docs: the user guide covers alerts' digest and what TZ sets

Runner brief, 2026-12-19Z. Alerts (X-notify-dispatch parts 1, 2 and c, #1580) are built. The guide needs to say how to use them.

## Do
1. Use the `user-docs` project skill and `github-docs` (CLAUDE.md "User documentation"). Read the settings registry and the merged code; never document planned behaviour as built.
2. Step 0 first: send the runner the outline (which chapter(s) of `docs/user/`, new sections, screenshots from `web/e2e/docs/` if a screen is shown) and wait for approval.
3. Content:
   - The digest: what it contains (no torrent names), daily vs weekly, which channels, when it's sent (the host's local hour), how to turn it on, how to preview it.
   - TZ: the container's TZ sets the digest hour and the update install window, not only log times. Unraid and Docker examples; the safe default.
   - Alert channels already in the guide: check they match what shipped; fix what doesn't.
4. Run the gates in `.claude/skills/user-docs/SKILL.md` §7 and put the `LINT:` line in the PR body.

## Owns
- `docs/user/**` (the alert/digest chapter(s) and the TZ text), `docs/user/images/**` for new shots, `web/e2e/docs/**` if a shot is added, `docs/setup.facts.md` if regenerated, `docs/decisions/*-X-notify-docs.md`.

## Gates
The user-docs gates; `npm run docs:shots` for a changed screen. Fresh Opus review.
