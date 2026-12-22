# X-files-si-floors: finish PR #1628 under the runner's ruling

**Model:** Opus (search on-disk codes). **Kind:** core. **This continues an existing PR**, #1628, on branch `slice/X-files-si-floors` at head `7516b17ab7f9fbece0777078ab1d2a4d7b282728`. Duet's builder wrote it and has handed it to the runner, and nobody else pushes to it now. Read the PR description and `docs/decisions/2026-12-21-X-files-si-floors.md` first.

## The ruling (runner, 2026-12-21, under owner-decisions §2.26)
During the one-time backfill walk after upgrading (about 4 h at 47M), bounds that were already whole codes (such as `size:>1GiB`) run on the file index and can be slow, or return 503 while cold. The options were: (i) read the old terms for torrents the walk hasn't reached; (ii) store floor values as terms; (iii) accept it before 1.0. **The ruling is (iii), on these conditions:**
- a. The decisions file states the window plainly: about 4 h at 47M, a one-time walk after upgrading. During it, file-size clauses run on the file index, and the first one can be slow or return 503 while cold.
- b. Check that #1619's background warm-up of the size column (`docs/decisions/2026-12-20-X-cold-search-503.md`) runs while this walk is incomplete. If it doesn't, make it run then, within its 1 GiB cap, and add a test.
- c. Add one line to the upgrade section of the next release's notes, in plain words: "After upgrading, some searches by file size are slower for a few hours while the index updates." Find where the unreleased release notes live (`docs/release-notes/` or `CHANGELOG.md`), and use the project's `user-docs` skill for the wording.
- d. Not for this PR: if a later upgrade run on testerbox shows 503s during the walk beyond the first cold query, the runner revisits with (i).

## Do
1. Merge `origin/main` into the branch first if it conflicts. Never rebase.
2. Make a, b and c.
3. Run the self-review again over the whole PR, and /security-review (on-disk codes; untrusted query input).
4. Send `ready 1628 <sha>` when it's green.

## Owns
What #1628 already touches; `crates/search/src/**` and `crates/lodestar/src/**` only as far as b needs; the release-notes file for c.

## Done when
- CLAUDE.md's Rust checks pass, CI is green, and the PR description gains a "Runner ruling" section saying how a–c were met.
