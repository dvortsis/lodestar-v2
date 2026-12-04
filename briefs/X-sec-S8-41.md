# X-sec-S8-41: S8-41 fix (important, packaging; detail held)

Runner brief, 2026-12-04. Opus, packaging and user guide. Slot 4. Held work: the detail comes by message from the runner only. The owner decided how it's handled (owner-decisions §2.103, queue item 55); the runner sends that decision with the detail.

- **Branch:** `slice/X-sec-S8-41` from current main. **PR title:** `X-sec-S8-41: S8-41 fix (important, packaging; detail held)`.
- **Owns (component level, README §5):** `packaging/**`, `docker-compose.yml`, `docs/user/**`, `docs/decisions/*-X-sec-S8-41.md`. X-filter03-leftovers-3 may add one sentence to the user guide's watch-folder section; leave that section alone.
- **Spec:** architecture §11, `docs/security/v1/README.md` §5, `runner/standards.md`, the `user-docs` skill (`.claude/skills/user-docs/SKILL.md`).

## Step 0
Read the detail the runner sends. Reply with your plan (the files, the wording's outline, any test or check, the size), and wait for the go.

## Rules for held work
- Public text (docs, template text, comments, commit messages, the PR body, the decisions file) says only what Lodestar now recommends and does. It never names the flaw or its trigger, never gives a finding's class, and never says a default was weak. Held ids appear only in the PR title.
- The owner set the defaults (architecture §11); this slice doesn't change them.
- User docs follow the `user-docs` skill: plain, safe choice first, terms defined.
- /security-review before you mark ready. No fixed sleeps.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
