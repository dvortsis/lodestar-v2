# X-docs-magnetico-ro: a read-only way to import a Magnetico copy

Runner brief, 2026-12-18. Docs only, no code change. Slot 3.

`docs/operations.md`, "Importing from Magnetico or Bitmagnet", says the Magnetico database folder must be writable (no `:ro`), because SQLite adds `-wal` and `-shm` files beside a WAL database. A database in rollback-journal mode (`journal_mode=DELETE`) needs no files beside it to be read. So a copy switched to that mode can be imported from a read-only mount. The G-import-50M run used this on testerbox.

1. **Add the read-only option** where the guide says "Keep the database folder writable":
   - Keep the writable folder as the simple path.
   - Add the option for readers who want the source mounted `:ro`, as numbered steps:
     1. Stop magneticod.
     2. Copy `database.sqlite3`, with its `-wal` file if there is one, to a folder with room.
     3. On the copy, run `sqlite3 database.sqlite3 'PRAGMA journal_mode=DELETE;'`. **Result:** it prints `delete`, and no `-wal` or `-shm` file stays beside the copy.
     4. Mount that folder `:ro` in the `docker run` line.
   - Say plainly that this changes only the copy, never magneticod's own database.
   - Point to the `sqlite3: command not found` advice that's already in "Development import troubleshooting", rather than repeating it.
2. **Check the claim before you write it.** On a local build of `main`:
   - Make a small Magnetico-shaped database (the importer's tests show the schema in `crates/sources-importers/src/magnetico/tests.rs`).
   - Switch it to `journal_mode=DELETE`, and put it in a folder the importing user can't write to. The session runs as root, which ignores permissions, so run `lodestar import inspect` and a `--limit` pilot `import start` as an unprivileged user (for example with `setpriv --reuid=nobody --regid=nogroup --clear-groups`), with a scratch data folder that user owns.
   - Show that both succeed, and that the same database left in WAL mode is refused with `folder_not_writable`.
   - Put the commands and their output in the PR description.
   - If it doesn't behave as described, stop and tell the runner before writing anything.
3. **Style:** follow the `user-docs` skill (`.claude/skills/user-docs/SKILL.md`) for audience and voice. The section is marked "Development builds only"; keep it that way.

- **Branch:** `slice/X-docs-magnetico-ro`. **PR title:** `X-docs-magnetico-ro: read-only Magnetico import option`.
- **Owns:**
  - `docs/operations.md`, only the Magnetico import passages (the import section and "Development import troubleshooting")
  - `docs/decisions/*-X-docs-magnetico-ro.md`, only if a decision changes (none expected)

  Ask the runner before editing anything else. Don't touch `crates/**`.
- **Step 0:** do item 2 first and send the runner the result in one message, then write.
- **Bar:** `runner/standards.md`. No model ids. UTC with `Z`. Keep the diff small.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and send `ready <PR> <full sha>`. The runner merges.
