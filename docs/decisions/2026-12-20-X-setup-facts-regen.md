# X-setup-facts-regen decisions (PR pending)

`docs/setup.facts.md` describes the `v0.5.1` tag only, regenerated exactly. The runner ruled this at step 0 (2026-12-20).

## What was out of step
- **The tag's run matches.** github-docs' `discover.py` run on the tag (`12cd25ca`) gives the committed table's rows, except for 11 rows that later PRs edited by hand.
  - **Nine PUID/PGID/`TZ` rows** (the three Unraid templates) carried main's newer descriptions, though the header says every row refers to the tag. The `TZ` rows were edited in #1596.
  - **Two firewall rows** (`packaging/windows/main.wxs`) were corrected by hand. The generator gives "port ?/? profile not set" at the rule's first line (:138 and :151), because the port and profile attributes are on the next line.
- **Main isn't the cause.** Run on main, the generator gives 396 rows against 70: mostly new Unraid template, worker, companion and secret rows. That's unreleased source, so it isn't what changed the file.

## The ruling
- **Tag only.** The nine rows get the tag's own text back. The file is regenerated at each release tag. Guide text marked "(newer than v0.5.1)" cites main's source in its own PR. There's no `setup.facts.main.md`.
- **Hand-checked parts are kept and marked** "(hand-checked: the generator gives …)", so the next regeneration keeps them:
  - the two corrected firewall rows;
  - the "Verified release facts" table.
- **The skills commit:** `dvortsis/skills` at `e485bf3`. The pinned `6556c8b` (`.claude/skills/user-docs/SKILL.md`) could no longer be fetched.

## The guide against the tag (runner item 5)
- **PUID and PGID:** every guide line holds for the tag. `v0.5.1` already hands the data folder to `PUID`/`PGID` on start, and refuses `0` unless `LODESTAR_ALLOW_ROOT=1` (`crates/lodestar/src/privdrop.rs`). The advice to give Lodestar a number of its own is guidance, not newer behaviour.
- **`TZ` and the install window:** `v0.5.1` has no in-app update engine on Windows (section 4.8's note) and no automatic updates (section 3.5). So it had no install window, and `TZ` changed nothing a user could see; the tag's template says "Time zone for log timestamps".
  - Section 2.2 and appendix B now say that the digest hour and the install window are newer than v0.5.1, and that in v0.5.1 `TZ` changes nothing visible.
  - Chapter 4, appendix B's `updates.window` row and the glossary's **Install window** no longer say v0.5.1 used UTC on Windows. That wording came in with #1596 (X-windows-tz), and it was wrong: there was no window.
- A revisions row (3.31) records it.
