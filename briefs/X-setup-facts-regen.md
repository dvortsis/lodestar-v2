# X-setup-facts-regen

Slot 2. Docs only. Branch `slice/X-setup-facts-regen` from current main. PR title `X-setup-facts-regen: regenerate the setup facts`.

## Goal
`docs/setup.facts.md` comes from github-docs' `discover.py` and says it was generated from tag `v0.5.1`. Two things are out of step:
- the current `discover.py` emits more or different rows than the committed file;
- later PRs hand-edited rows to main's text (for example the `TZ` rows edited in #1596), although the header says every row refers to the tag.

## Scope
1. Read `.claude/skills/user-docs/SKILL.md` §3 and github-docs' discover docs. Find the skill scripts as the skill says.
2. Step 0: send the runner
   - what the current `discover.py` gives against the committed file (rows added, removed or changed);
   - your proposal for which source the file should describe (the `v0.5.1` tag, main, or both with a clear marker);
   - how the guide uses this file.

   Wait for the ruling.
3. Regenerate per the ruling. Keep the hand-checked notes that the generator can't produce, marked as checked.
4. Run the gates: `docs_tool.py sync docs/user --check` and `lint_docs.py docs/user --strict` (put the `LINT:` line in the PR body; known failures on main are acceptable when named).
5. Add a decisions file `docs/decisions/2026-12-20-X-setup-facts-regen.md`. Its heading gets (#n) in the fix round.

## Owns
- `docs/setup.facts.md`;
- the decisions file.
