# X-sec-cr-release: INFRA-01 to INFRA-04 and INFRA-07 fix (important, release and CI; detail held)

Runner brief, 2026-12-17. Opus, core, security-sensitive. Slot 3. It blocks G-v1-security.

- **Branch:** `slice/X-sec-cr-release`, from current main. **PR title:** `X-sec-cr-release: <neutral title>`.
- **Owns:** `.github/workflows/**`, `.github/scripts/**`, `packaging/unraid/**`, `crates/update/**` and `docs/decisions/*-X-sec-cr-release.md`. Ask the runner for any other grant (for example `tools/status-connector/README.md`) before editing that file. The runner adds the `runner/slices.yaml` and dashboard entries; don't edit those files.
- **Spec:** `docs/security/v1/README.md` §5, `docs/security/v1/5-update-ci-supply-chain.md` (M8-SEC-5), `docs/decisions/2026-10-22-P-release.md`, `docs/owner-decisions.md` §2.99 (ci.yml and `.github/scripts/` changes get a fresh review and `/security-review`).
- **Owner steps:** where a fix needs a GitHub repository setting that no file in this repository can hold, the PR adds no live change for it. Write the owner's steps as a PowerShell script (the owner runs `gh` from PowerShell) and send it to the runner; the runner gives it to the owner. Never ask for or handle secrets.
- **Detail:** the runner sends the findings' detail by message. No file, commit, PR, comment, test name or code comment on any branch may hold it or hint at it (README §5).
  - Public text names each finding by id, severity and surface only, with the standard sentence: "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)."
  - Workflow comments describe what the step does, not what was wrong.
  - The decisions file opens with one line naming the ids, severity and surfaces, then lists behaviours with no ids on them (pattern: `docs/decisions/2026-12-14-X-sec-S2-11.md`).
  - No contrast wording: "now", "no longer", "instead of", "before", "previous", "still", "unchanged", "replaces".
- **Step 0:** confirm each finding still holds on main (some may have been fixed under X-sec-S5-* slices; drop those and say which commit fixed them), and check open PRs for any other change to `.github/workflows/**`. Then reply to the runner with the plan, the file list and how each change is tested, before coding.
- **Bar:** `runner/standards.md`.
  - The repo's workflow tests (`python3 -m pytest` under `.github/scripts/` and `infra/` where they cover these files), and `cargo test -p lodestar-update` if `crates/update` changes. A release-path change can't be run end to end from a PR: say what was exercised and what only runs on a tag.
  - Never push a tag, create a release or trigger a release workflow.
  - Run `/security-review` on the diff, then a fresh self-review.
  - Send the runner the head before every push, and push once per round.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
