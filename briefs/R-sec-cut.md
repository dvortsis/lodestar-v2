# R-sec-cut: prepare the security release for v0.5.1 users, cut from main

**Model:** Opus, with `/security-review` on any code it touches. A fresh Opus reviewer reads each PR. **Kind:** gate. **Branch:** `slice/R-sec-cut` for PRs to `main`.

v0.5.1 users have been waiting since the README notice of 2026-12-12. Every blocking fix is merged. Aim for the shortest safe path, and ask early about anything that would add days.

## Read first
- `docs/owner-decisions.md` §2.93, §2.98, §2.107 (item 67) and §2.123; `runner/slices.yaml` `R-sec-cut`.
- The model for this work: `git show origin/runner-state:briefs/P-v052-cut.md`, `docs/plan/2026-11-06-v052-feature-manifest.md`, `docs/decisions/2026-11-07-P-v052-cut.md`, and how v0.5.1 was gated (`docs/decisions/2026-11-07-v051-release-verdict.md`).
- `docs/security/v1/README.md` §5: what may never be written down.
- The audit: F-103, F-104, F-108, F-116 and F-118 in `docs/reviews/2026-12-22-comprehensive-audit/`.

## Step 0: no code, no branch, one message to the runner
1. **Reachability, by message only.** For each held finding that R-sec-cut's list fixes, say whether v0.5.1 (the tag) has the flaw: yes, no, or can't tell, judged from the fix PR's diff against the tag. Which findings reach v0.5.1 is held detail: put it in no file, commit, PR or comment. Work through the blocking ones first. Finish with a one-line urgency view for the owner.
2. **The feature manifest, in outline:** what a v0.5.1 user would newly see or meet on `main`; what is inactive or hidden by default; what must not ship; every migration and index rebuild they go through, with time and disk estimates for a small, a typical and a large library.
3. **The version.** The runner's starting point is 0.6.0, because `packaging/unraid/validate.py` refuses the worker template below it. Say if semantic versioning points elsewhere.
4. **The cut point:** the first `main` commit whose CI is fully green, judged by every job's own conclusion. Say what is red now.
5. **The soak.** The slice's notes ask for 24 h on lodestar-host, but its test setup was removed on 2026-12-15. Compare: (a) setting lodestar-host up again; (b) testerbox, a physical machine, after its current import run; (c) letting G-cr-qual's 24 h run on testerbox, on this release's commit, count as the soak. Give calendar time, the owner's steps and what each proves. A crawl on testerbox beyond the two the owner approved needs their yes.
6. **The owner's steps,** in order, for one sitting: the runner merges these with its own list (branches, requests, advisories, settings), so give yours as a numbered list with exact commands and no placeholders.
7. **Size and split.**

## Then, after the runner's ruling
- **PR A on `main`:** the manifest with default-off tests for anything that must stay inactive; the upgrade smoke from v0.5.1 to this version, and the rollback to its snapshot (X-aud-upgrade-v051 pins part of it), on Docker and Windows; X-release-paths' release-workflow items, if they aren't merged yet.
- **Release notes** with `material-composer` and the `user-docs` skill. First lines: back up first, the upgrade is one-way, what happens to the index and for how long. Then that it fixes security problems, without naming any. Then how to change a pinned `:0.5.1` tag, because v0.5.1 has no update notice of its own.
- **The README and chapter 2 notice** is replaced at ship ("update to X.Y.Z; back up first") and stays until 1.0. Prepare the text; it merges when the release is out.
- **The release branch and tag are the owner's.** You prepare the commit, the checks and the steps. Never push a release branch or a tag.

## Owns
`docs/plan/*-sec-release-manifest.md`, `docs/releases/v<version>.md`, `docs/decisions/*-R-sec-cut.md`, new tests under `crates/lodestar/tests/**` for the upgrade, rollback and default-off checks. Anything else: ask first, naming the file.

## Done when
- The runner has the green cut commit, every workflow's result on it, the reachability answer, the soak plan and the owner's steps.
- The PRs are merged. No fixed sleeps; waits have a deadline of at least 10 s.
