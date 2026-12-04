# X-crfix-update: UPDATE-03, UPDATE-04 and UPDATE-06 fixes (important, updater)

Runner brief, 2026-12-04. Opus, core work: the updater and rollback. From the 2026-11-13 full code review, re-checked 2026-12-04 (all three still present). These findings are not held; the text below is the review's own.

- **Branch:** `slice/X-crfix-update` from current main. **PR title:** `X-crfix-update: Code review: UPDATE-03, UPDATE-04 and UPDATE-06 fixes (important, updater)`.
- **Owns:** `crates/lodestar/src/update/**`, `crates/lodestar/src/cli/rollback.rs`, `docs/decisions/*-X-crfix-update.md`. UPDATE-03's Windows half touches `crates/lodestar/src/windows/rollback.rs` and `windows/portable.rs`. Name the lines at step 0; the runner decides.
- **Spec:** `docs/architecture.md` §12 (updates, §12.2 probation and rollback), `docs/owner-decisions.md` (anything on updates and Windows), `runner/standards.md`.
- **Communication:** your session can't send messages to the runner. Post step 0 and `ready <PR> <full sha>` as comments on your PR (open it as a draft for step 0). The runner reads them there.

## Step 0
Post on the draft PR:
- the design for UPDATE-03 (both platforms) and UPDATE-04;
- for UPDATE-06, each inventory item: build it now, or record it as a stated limit for 1.0, citing any owner decision that already covers it. Building everything may not fit one PR. Propose a split if it's over about 1,500 lines;
- the tests (each must fail without its change; no fixed sleeps);
- the size.
Wait for the runner's go.

## Rules
- No fixed sleeps; condition waits need deadlines of at least 10 s. No CPU load tests 06:00Z–15:00Z.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.

## Findings (from the review)

### UPDATE-03 An update rollback that restores the store keeps the shared search index, which is then ahead of the store
- Severity: important
- Kind: correctness
- Confidence: likely
- Where: `crates/lodestar/src/update/journal.rs:136-142` and `:377-382` (only `index/` entries created since `pending.index_before` are removed; none at all when the rollback is asked for outside probation, `supervisor.rs:879`); contrast `crates/lodestar/src/cli/rollback.rs:11-13` and `:347-357` (the whole index is moved aside because "ids reused after the restore would show other torrents' data"); Windows removes nothing (`windows/rollback.rs`, `windows/portable.rs`).
- What: when the failed or rolled-back version migrated the store but kept the same index folder (`index/v{schema}-t{tokenizer}` unchanged), it has indexed every torrent stored since the snapshot into the folder the previous version also uses. After the snapshot is renamed over the store, the index holds documents and a watermark for ids the store doesn't have. SQLite hands those ids out again to different torrents.
- Failure scenario: 0.6.0 bumps the store schema only. A week later the user rolls back. The previous version opens an index whose watermark is thousands of ids ahead. Newly stored torrents with those ids are never indexed, and searches return the rolled-back era's titles under ids that now belong to other torrents.
- Not confirmed: whether `lodestar-search` detects an index ahead of the store at start and rebuilds. I found no such check in `crates/search/src/{index,live,rebuild}.rs` by grep, and the CLI's own comment says the hazard is real.
- Suggested fix: when the journal carries a snapshot (the store is restored), move the whole index aside or delete it in step 5, as the CLI does. Do the same on both Windows paths.
- Tracked?: partly. Windows "Removing a failed version's index folders" is a listed follow-up in `docs/decisions/2026-11-09-PK-win-upd-3.md` and `2026-11-11-PK-win-portable-upd.md`, described as a disk cost only. The same-folder case isn't mentioned for either platform and no slice was found.


### UPDATE-04 The supervisor's attempt count is lost when `pending` can't be written, so a failing version restarts forever
- Severity: important
- Kind: correctness
- Confidence: confirmed
- Where: `crates/lodestar/src/update/supervisor.rs:630-643` (`charge`), `:785-795` (`settle_time`), `:903-906` (`after`), `:647-653` (`out_of_attempts`).
- What: `charge` re-reads `pending` from disk on every loop iteration, adds one in memory and tolerates a failed write ("The attempt still counts in memory for this run"). The next iteration reads the disk again, so nothing carries over inside the same supervisor process. `settle_time`'s `used_ms` write fails the same way, so the cumulative deadline never accumulates either.
- Failure scenario: the data volume fills (or is remounted read-only) while a new version is in probation. The child fails to start, `after` sees `attempts == 1 < 3` and returns `Next::Again`, every time. The supervisor respawns the child in a tight loop with no backoff (each pass copies and hashes the binary), never rolls back, never halts, and never exits to let Docker's or systemd's restart policy take over.
- Suggested fix: keep the charged attempts and the used time in the `Supervisor` and take the larger of memory and disk; or treat a `pending` that can't be written before a start as "don't start" and exit non-zero, as §12.2 already requires for the switch.
- Tracked?: not found.


### UPDATE-06 Windows inventory: what still answers `not_built_yet` or is silently absent
- Severity: important
- Kind: gap
- Confidence: confirmed
- Where and what:
  - `windows/check.rs:1706-1708`: `POST /updates/rollback` always answers `not_built_yet` (PR 795).
  - `windows/check.rs:1078-1086` and `:1121-1160`: the policy is always given `Reason::NotBuiltYet`, so nothing ever installs automatically on Windows. "Install automatically" and "Always install security fixes" are accepted and shown but do nothing; only Install now installs.
  - `windows/check.rs:1315-1317`: `when: window` answers `not_built_yet`.
  - `cli/rollback.rs:127-130`: `lodestar rollback --update` refuses on Windows.
  - `windows/check.rs:1103` and `:1115`: the portable or MSI install without an installer handle answers `not_built_yet`.
  - `update/mod.rs:168-172`: any non-Unix, non-Windows target answers `windows_helper`.
  - Windows probation is "service Running for 60 s", one attempt, with no self-test; no `history.json` from the helper; no index cleanup (all recorded in `docs/decisions/2026-11-09-PK-win-upd-3.md`).
  - Nightly has no key on any platform (`crates/update/src/keys.rs:17`): the channel is selectable and every check answers `no_nightly_key`.
  - Not built anywhere in this area: worker updates over the cluster channel (§12.2, v0.6). I didn't check the "Notify me" before/after/failure notifications.
- Failure scenario: a Windows user chooses Install automatically with security fixes on, and a security release is never installed without a click.
- Suggested fix: finish the paths, or have Settings refuse or grey out the options the platform can't honour (the API already exposes `capability.reason`).
- Tracked?: Roll back is PR 795 / X-win-upd-manual-rollback; the probation, history and index gaps are follow-ups in the PK-win-upd-3 decisions file. I found no slice for automatic or windowed installs on Windows.


