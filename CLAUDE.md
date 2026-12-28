# Lodestar v2

A from-scratch DHT crawler and torrent-metadata search engine: one Rust binary with an embedded Svelte 5 UI, running on Docker, Unraid or Windows. Tagline: "Every node is a new discovery".

## Order of authority
1. **`docs/owner-decisions.md`: the owner's own instructions and decisions.** These are the primary rules.
2. **`docs/architecture.md`:** the approved plan built from them. It covers architecture, scope, milestones (§14), budgets (§3, §10.1) and every decision recorded before 2026-10-22 (§16). Later decisions are in `docs/decisions/`, one file per PR.
3. **The contract docs:** `docs/design-tokens.md`, `docs/metrics.md`, `docs/ui-glossary.md`.
4. **`ui-design-skills`:** only for what 1–3 leave open (see UI rules).
5. **The task's brief.**

Picking up from another session or agent? Start at `docs/handoff.md`.

Read the relevant sections before starting any task. If work changes a decision, add a file under `docs/decisions/` in the same PR (see its README); don't append to §16 any more. If it reverses or loosens one of the owner's decisions, weakens a security or content-safety decision, or changes a number the owner set, stop and ask the owner (the runner decides performance and UX changes to owner-set numbers under `docs/owner-decisions.md` §2.26). Any other refinement of an owner decision is the runner's call: record it in the PR's decisions file and name it in the PR description, and the runner flags it to the owner (`docs/owner-decisions.md` §2.19). Builds run through `docs/build-plan.md` and `runner/`; **`runner/standards.md` is the bar for every slice and review.**

## Working conventions
- **Branches:** one feature branch per milestone or coherent slice (`m0-foundations`, `m2-search-core`, …), merged into `main` by pull request. Nothing goes directly to `main`, not even docs fixes (`docs/owner-decisions.md` §2.22). Keep PRs reviewable (≲ 1,500 changed lines where practical); split large milestones into several PRs. A larger PR needs a stated reason in its description.
- **Before pushing:**
  - Rust: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
  - In `web/`: `npm run check` (svelte-check, eslint, prettier, the hex and arbitrary-value bans), `npx vitest run`, `npm run build`, `npm run size:ci` (CI's exact size measurement; plain `npx size-limit` can be off by tens of bytes), `npm run e2e:typecheck`, and `npx playwright test` for anything with an e2e spec: the whole `core` project for a UI change. Run `size:ci` for test-only changes too. Chromium is at `/opt/pw-browsers`; never run `playwright install`. Set `PW_CHROMIUM_PATH=/opt/pw-browsers/chromium` (a stable link to the installed build) to use it (`web/e2e/README.md`).
  - **When it applies:**
    - A crate's dependencies change: `cargo metadata --locked --manifest-path fuzz/Cargo.toml`.
    - A new setting: `python3 -I .github/scripts/settings_doc.py` (it needs a row in the guide's appendix B, or a reason in the script). A new Rust test target: give it a name no other target has, then `python3 -I .github/scripts/test_shards.py tests-a`.
    - A change to what an update, a rollback or a first start does: search `packaging/smoke/` for what it expects.
    - Windows code: `rustup target add x86_64-pc-windows-gnu`, `apt-get install -y gcc-mingw-w64-x86-64 g++-mingw-w64-x86-64`, then `CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc cargo clippy --target x86_64-pc-windows-gnu --workspace --all-targets -- -D warnings`.
    - A test that connects from another loopback address (`127.0.0.2` and the like) runs on Linux only: macOS has just `127.0.0.1`.
  - Judge a check by its exit code, not by a filtered view of its output. Use one cargo target folder per worktree.
  - Merge `origin/main` only when it's needed (see "Multi-session work"), and never rebase shared branches. Don't push red.
- **Merging:** PRs merge with green CI and no blocking findings from a fresh Opus reviewer. Only the build runner merges them, falling back to GitHub auto-merge (owner, 2026-10-22 and §2.22; Duet's own merging ended on 2026-12-22, `docs/owner-decisions.md` §2.121); other sessions follow `.claude/skills/steward/SKILL.md` and never merge. A check that's also red on `main`, or a known flake with a fix PR open, in code the PR doesn't touch, doesn't block; say so on the PR (`docs/owner-decisions.md` §2.18). The four required checks (`ci-ok`, `web-ok`, `e2e-ok` and `runner-guard`) and the jobs inside them must still pass.
- **New times in docs and records are UTC** (`Z`). Never write a local time zone, offset or place (`docs/owner-decisions.md` §2.35).
- **Commits:** imperative subject ≤ 72 chars, a body that explains why, and the Co-Authored-By / Claude-Session trailers the harness supplies. Never put model identifiers in commits, PRs or code.
- **Tests:** every crate ships unit tests. Parsers (bencode, KRPC, metainfo, query language, release-name parser) also get property tests or `cargo fuzz` targets, plus golden-corpus tests where the plan calls for them. Benchmarks gate budgets once `bench/` exists.

## Keeping the dashboard current
The roadmap dashboard (`tools/status-connector`, a live view for the owner and for agents of any vendor) reads `runner/slices.yaml`, `runner/dashboard.yaml` and GitHub itself. Progress needs no editing: a branch `slice/<id>`, a PR titled `<id>: <title>` and its merge are read directly, so keep that title format.
- **One writer per part, so the file doesn't become a conflict magnet.**
  - **A slice PR edits only the entries for its own ids:** its `placement` rule (a new slice or epic that no rule covers) and the `gates` entry whose `slice:` it completes. Nothing else in the file. In `runner/slices.yaml` it never edits R-v1-cut's line or a `G-*` gate's: the runner adds those dependencies.
  - **The runner alone edits the rest:** `notes`, `owner_queue`, `conditions` (including `met: true` when it records an owner answer), `roadmap`, `phases`, `workstreams`, `expanded`, `held`, `crawler` and `soak`. It does so in the PR that records the decision or changes the plan, or in a small PR of its own. Any other session that needs one of those changed tells the runner.
  - **Worker slots live in runner-state, not in this file.** The runner keeps `slots` in `state.json` on the `runner-state` branch (`updated`, and `items` of `slot`, `slice`, `role`, `agent`, `doing`, optional `since`, and `status: "idle"` for a slot kept but empty), updated on the wake where a session starts, finishes, is archived or changes task. No PR. The number of slots is `limits.phase_total` in `runner/slices.yaml`. The dashboard warns when `updated` is over 24 h old. A slot naming a slice that has an open PR or a `slice/<id>` branch but no `slices.yaml` entry yet shows as a quiet note, not an error; add the entry anyway.
- **Run `cd tools/status-connector && npm test`** before pushing a change to `runner/slices.yaml` or `runner/dashboard.yaml`. It fails when the two disagree: a slice no placement rule covers, an `ext:` condition with no entry, a roadmap step or gate naming a missing slice, or a condition that `slices.yaml` says holds but `dashboard.yaml` has as `met: false`. CI runs it on any PR that touches either file, and again on `main` after every merge that does, so drift that two green PRs cause together shows at once.
- **`docs/build-plan.md` §0 is not checked** against `dashboard.yaml`: CI only warns when the first changes without the second. Whoever changes the plan's tracks, gates or roadmap updates `dashboard.yaml` too (the runner, per the rule above).

## Multi-session work (owner, 2026-10-23, `docs/owner-decisions.md` §2.24)
Many sessions build this repo at once, and `main` takes dozens of merges a day. These rules keep work landing instead of chasing `main`:
- **Keep PRs small enough to land between merges.** The runner splits a slice estimated over ~3k changed lines before launch. A reviewed PR that keeps needing `main` goes into the runner's landing lane (`runner/README.md` step 4).
- **One session per branch.** To change another session's PR, message that session, never push to its branch. Before writing a fix, check open PRs and the runner for one already under way.
- **Bring `main` in only when it's needed:** a conflict, the runner asks, or you're about to request review on a head that isn't fresh enough (`runner/README.md` step 4). Never bring it in while your own CI is running.
- **Push once per round of fixes,** not per commit. Each push starts about 39 CI jobs that every other PR queues behind. At the first red job, read its log and start the fix. Push when the round's other jobs have ended, or at once when that failure makes the rest worthless. When the runner asks you to hold pushes, keep working locally until it says to resume.
- **No fixed sleeps in tests.** Wait for a condition with a deadline of at least 10 s, so tests pass on the slowest CI runner (Windows). A fixed sleep is a blocking review finding.
- **A flake in someone else's test gets fixed once.** If a fix PR is open, cite it (§2.18) and ask the runner to land it first. If none exists, tell the runner before writing one. A re-run only hands the flake to the next PR.
- **Long-running sessions run in Auto mode, never Plan.** Plan mode stops for approvals that nobody may be watching. The coordination tools are pre-approved in `.claude/settings.json`.
- **Messages between sessions** say who decided (the owner, the runner), give numbered steps, and ask for a reply when one is needed.

## Model and delegation policy (approved by the owner)
Models are named by family. New slices and reviewers use the newest version in it, never a pinned one (`docs/owner-decisions.md` §2.122).

- **Main session (Opus, high effort):** core and correctness-critical work, which means bencode/KRPC/metainfo, storage format and schema, the DHT crawler, the peer protocol (BEP 3/9/10, MSE), search (tokenizer, query language, ranking, counts, pagination), concurrency and anything that parses untrusted input. Also all reviews.
- **Sonnet helper agents:** well-specified, pattern-following work. Svelte components and screens per §10, theme JSON and the theme compiler, packaging (Docker, Unraid, WiX), CI workflows, docs, and test scaffolding that follows an existing pattern.
- **Haiku helper agents:** mechanical edits only, such as generating theme files from the spec, renames and formatting.
- **Never delegate to Sonnet or Haiku:** security-sensitive code, untrusted-input parsers, on-disk formats, or concurrency-heavy code.
- **Opus sub-agents and sessions may build core slices** (owner-approved exception, `docs/owner-decisions.md` §1b.3), with every result reviewed by a fresh Opus reviewer before merge.
- **Every helper result is reviewed and tested in the main session before merge.** Weak output is redone on Opus. Helpers that edit the same files never run at the same time.

## UI rules
- **The design decided with the owner is primary; `ui-design-skills` fills the gaps** (owner, 2026-10-22).
  - The owner's choices and the §10 UI plan come first. The §10 plan already applies the skills, as the owner asked in the design session.
  - `dvortsis/skills/ui-design-skills` (`ui-design-skills/skills/*/SKILL.md`, in its own precedence order) decides only what they leave open, and never overrides them.
  - It's applied **by concept and spirit** for Svelte where a skill assumes React/Tremor: tiny in-house SVG charts plus lazily loaded uPlot replace Tremor.
- **The owner's explicit choices:**
  - Svelte 5 with the smallest, fastest UI as top priority;
  - `minimalist-visual-style`;
  - fonts: **Atkinson Hyperlegible Next** (UI) and **Atkinson Hyperlegible Mono**;
  - the **Riverstone** palette as the default and official palette, with plum `#9381B6` replacing seafoam;
  - a large theme collection: **24 families × light/dark, Rosewood the 24th**;
  - brand assets per §10.19.
- **Spacing** uses Tailwind's default scale (`p-4` = 16 px), limited to the steps on the §10.2 ramp (`docs/design-tokens.md` §5).
- Colour roles, derived ink/data tokens, contrast gates and the theme compiler are specified in §10.18. Never hard-code hex values in components; use tokens.

## Environment notes (cloud sessions)
- **Git LFS uploads are blocked by the proxy.** Brand assets in `brand/source/` are plain files, verified with `SHA256SUMS.txt`. Don't reintroduce LFS.
- **Claude can't create GitHub repositories on this account;** the owner creates them.
- **Clones are shallow.** Run `git fetch origin main` before pushing a branch.

## User documentation
- **Write for someone who can install an app from the Unraid app store but may not know how to set it up** (owner, 2026-10-22; `docs/owner-decisions.md` §2.14). They may not know Docker's architecture, Windows' security features and limits, or good security practice.
  - Guide them to a safe setup: plainly, matter-of-fact, not wordy.
  - Define terms and recommend the safe choice.
  - Show screenshots and diagrams wherever you can.
- **Use the owner's `documentation-skills`** (`dvortsis/skills/documentation-skills`) to guide the documentation process:
  - `github-docs` for the guide in `docs/user/`;
  - `material-composer` for release notes and any other material.
- The project skill **`user-docs`** (`.claude/skills/user-docs/SKILL.md`) adds Lodestar's specifics on top of them: the folder, facts, screenshots, safe choices and gates. Use it for the README, `docs/user/`, `docs/operations.md`, release notes and in-app help.
- Developer and contract docs (`architecture.md`, `build-plan.md`, the contract docs, `runner/`) are exempt.

## Repository layout
See §13 of `docs/architecture.md`. In short:
- `crates/*`: Rust workspace
- `web/`: SvelteKit SPA
- `packaging/`
- `bench/`
- `brand/source/`
- `docs/`
