# X-docker-build-date: The Docker image records its build date

Runner brief, 2026-12-05. Packaging and CI. From runner records r30.

- **Branch:** `slice/X-docker-build-date`, from current main.
- **PR title:** `X-docker-build-date: The Docker image records its build date`.
- **Owns:** `packaging/docker/Dockerfile`, `.github/workflows/release.yml` and `docs/decisions/*-X-docker-build-date.md`. No other slice may change `release.yml` at the same time; the runner checks this before launch.
- **Spec:**
  - `docs/architecture.md` §12.2 (releases and reproducible builds);
  - how the binary reads its build date (`SOURCE_DATE_EPOCH`, the build script);
  - the release workflow;
  - `runner/standards.md`.

## The problem
- **What's missing:** the System page shows no build date in the Docker image.
- **Why:** the image build has no commit to read the date from.

## The change
1. **The Dockerfile** takes the built commit's time as `SOURCE_DATE_EPOCH`: an `ARG` before the cargo build, passed by each of the three build-push steps in `release.yml`.
2. **`release.yml` checks before it publishes** that every built artifact reports a build date: binary, image, tarball, MSI and portable zip alike.
3. **Keep the build reproducible:** the same commit gives the same date.

## Step 0
Send the runner:
1. **Confirm the gap on main,** with where the date comes from for the other artifacts.
2. **The design:** the ARG, how each build-push step passes it, and how the publish check reads each artifact's date. The check must not run untrusted input as script; use the workflow's existing hardening patterns.
3. **How it will be tested:**
   - `actionlint` and shellcheck pass;
   - any repo script test passes;
   - a local `docker build` with the ARG prints the date. Run that build after 15:00Z.

Wait for the runner's go.

## Rules
- **Workflow security:**
  - pinned actions;
  - minimal `permissions:`;
  - no new secrets;
  - no `${{ }}` expansion of untrusted values inside `run:`.
- **No CPU load tests 06:00Z–15:00Z.**
- **Process:** follow `.claude/skills/steward/SKILL.md`. The runner merges.
