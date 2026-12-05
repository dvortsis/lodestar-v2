# X-win-settings-bind-local: Windows: the settings loader applies the local-only default

Runner brief, 2026-12-05. Opus. Small: about 8 lines and a test (runner records r32).

- **Branch:** `slice/X-win-settings-bind-local`, from current main.
- **PR title:** `X-win-settings-bind-local: Windows: the settings loader applies the local-only default`.
- **Owns:** `crates/lodestar/src/cli/mod.rs` and `docs/decisions/*-X-win-settings-bind-local.md`. A test elsewhere in `crates/lodestar` needs the runner's grant.
- **Spec:**
  - `docs/architecture.md` §11 (the host, Windows) and the bind defaults;
  - `Config::local_only_by_default` in `crates/lodestar/src/config.rs` and its doc;
  - `runner/standards.md`.

## The problem
- **Serve applies it:** on Windows, a hand-run `serve` or `healthcheck` applies `config.local_only_by_default()` (`main.rs`, in the `load` closure around `cli::load_serve_config`), so the web UI defaults to this PC only unless the file or the environment says otherwise.
- **Other commands don't:** `cli::load_config` loads the same config for the other commands, including `lodestar settings` (get, set, list), and doesn't apply it.
- **The result:** on Windows, the settings CLI can report or act on a different effective bind than the one the server actually uses.

## Step 0
Send the runner:
1. **Confirm it on main.** Name the commands that read the effective bind through `load_config`.
2. **The change.** Apply it where `load_config` builds the config, on Windows only, yielding to the file and the environment exactly as the serve path does. Say whether the Windows service's own start path is affected (it must not be).
3. **The test.** It must fail without the change. A test that sets `cfg!(windows)` from outside isn't possible, so say how you'll cover it: a small function that takes the platform as an argument, for example.

Wait for the runner's go.

## Rules
- **Process:** follow `.claude/skills/steward/SKILL.md`, and run the Rust checks in CLAUDE.md before you push. The runner merges.
- **No CPU load tests 06:00Z–15:00Z.**
