# X-windows-tz

Runner brief, 2026-12-20T02:10Z. Priority for 1.0.

## The problem
`crates/lodestar/Cargo.toml` builds jiff 0.2.38 with `default-features = false` and `["std", "tz-system", "tzdb-zoneinfo"]`. On Windows, jiff's zoneinfo search list is empty. So `update::window::local_zone()` (used by the update engine, the Windows checks and `notify_dispatch`) cannot resolve the system zone, and falls back to UTC. The digest hour and the update install window then run in UTC on Windows.

The guide says so (merged #1592). This slice fixes the code and the guide.

## Owns
- `crates/lodestar/Cargo.toml` (jiff features only) and `Cargo.lock`
- `crates/lodestar/src/update/window.rs` (`local_zone` and its tests)
- a Windows-only test, in that file's tests or `crates/lodestar/tests/`
- the guide lines:
  - `docs/user/04-install-on-windows-and-linux.md` (the settings table's and the bullet's "PC's local time");
  - `docs/user/05-use-lodestar.md` 5.4 ("On Windows it's always UTC", and the takeaway);
  - `docs/user/appendix-b-settings-reference.md` (`updates.window`, `insights.digest_hour`);
  - `docs/user/glossary.md` (Install window).
- the stale packaging TZ text: the `TZ` description in `packaging/unraid/*.xml` ("Time zone for log timestamps"), the `TZ` comment in `docker-compose.yml`, and `packaging/docker/README.md`. TZ sets the digest hour and the install window; log times stay UTC.
- `docs/decisions/2026-12-20-X-windows-tz.md`, with a heading naming the PR.

## What to build
1. **Step 0:** read jiff 0.2.38's features in `~/.cargo/registry`, and confirm the smallest feature set that resolves the Windows system zone. Expect `tzdb-bundle-platform`, which bundles the database on Windows only. Report:
   - the binary-size cost on Windows, if you can estimate it from the crate (the bundled data size);
   - whether Linux and the Docker image are unchanged.
   
   Don't use `tzdb-bundle-always`, unless step 0 shows the platform feature isn't enough.
2. **The fix:** whatever `local_zone()`'s third value means, keep its contract. Add a test that runs on the Windows CI job (`#[cfg(windows)]`) and asserts a named zone resolves: `TimeZone::get("Europe/Berlin")` works, and `local_zone()` gives a zone whose name isn't the UTC fallback when the system zone isn't UTC. If the runner's zone is UTC, assert only the lookup.
3. **The guide:** the Windows lines say the PC's time zone, marked "(newer than v0.5.1)" where the guide's version rule needs it. Run the user-docs gates (`.claude/skills/user-docs/SKILL.md` §7).
4. **Packaging text:** fix the three TZ descriptions. Keep them short and plain.

## Process
Reply with your step-0 findings and plan; I'll approve them. Then branch `slice/X-windows-tz` from main, PR titled `X-windows-tz: <title>`, follow `.claude/skills/steward/SKILL.md`, and send `ready <n> <sha>` when ci-ok is green. The Windows job must run your new test; name it in the PR.
