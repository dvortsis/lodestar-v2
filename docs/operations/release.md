# Release runbook: the owner's four approvals

The owner's own page for the day is [release-day.md](release-day.md). This one has the reasons behind it: what the owner sees after pushing a tag `vX.Y.Z`, what each approval makes public, and what to do when a job fails. It holds from the release after 0.6.1 on (`docs/decisions/2026-12-25-X-release-publish-needs.md`). The jobs are in `.github/workflows/release.yml`; the keys are described in `packaging/keys/README.md`.

## The line

Only the owner approves, on the run's page: **Review deployments**, tick `release`, **Approve and deploy**. A job that needs it shows as **Waiting**. Nothing becomes public until then, for hours if need be: v0.6.1's draft waited 7 hours.

| | Job that waits | Starts after | What your approval makes public | Runs for |
|---|---|---|---|---|
| 1 | `MSI and portable zip (windows x86_64)` | the version check and the web UI build | **No release.** It builds and tests the Windows packages, the update from every released version's MSI and from the newest one's portable ZIP included. The attestation job then runs by itself and records every package's checksum in GitHub's public attestation log. | 18 min |
| 2 | `draft GitHub release` | every package, the attestation, the Docker smoke test (the update from every released version's image included) and the arm64 build, all green | **Nothing.** It signs `SHA256SUMS` and makes a draft that only people with write access to the repository see. | Under 1 min |
| 3 | `publish (amd64 + arm64)` | the draft | **The Docker images:** `:X.Y.Z`, and `:X.Y` and `:latest` when this is the newest version of its line and of all. Docker users can update from here on. | 21 min |
| 4 | `publish release and update manifest` | the images | **The GitHub release, then the signed update list.** Installed copies see the update from here on. | Under 1 min |

The times are v0.6.1's. Approval 1 can be given about 2 minutes after the tag, and the draft waits for you about 20 minutes after approval 1. Given at once, all four take about 45 minutes.

- **One approval covers every job that waits in the environment at that moment.** GitHub asks for the environment, not for the job (seen on v0.6.1: one approval started the Windows job and the images within 14 seconds). The four jobs therefore never wait together, and `runner_guard.py` fails a change that would let two of them.
- **Before approval 3,** read the draft: its text, files and checksums are also on the run's page. Until then nothing is released: no image tag, no release page, no update.
- **The run's own files aren't a release.** As for every run in a public repository, anyone signed in to GitHub can download what the package jobs built from the run's page, for 14 days.
- **Give all four approvals within 14 days of the tag.** The run's files are kept that long. After that, a job that needs them fails, and only **Re-run all jobs** builds them again. That's safe only while the release page isn't public (see "Once the release page is public"). GitHub offers it for 30 days after the tag. A job that has waited 30 days ends.
- **Don't edit or publish a final version's draft by hand.** The last job compares it with the tagged commit and the run's files, and refuses a changed one.
- **A skipped or cancelled job counts as not done.** The draft and the images then don't run, and approvals 2 to 4 are never asked. If approval 1 is still waiting, approve or reject it: the run can't be re-run before it has ended.

**A release candidate (`vX.Y.Z-rc.N`)** takes the same four approvals. Its images get only their own tag: `:latest` and `:X.Y` stay where they are. The run doesn't publish its draft. Either publish it by hand and then give approval 4, which adds it to the Beta update list, or reject approval 4, which ends the run. Don't leave it waiting: it may hold up the weekly renewal of the update lists, which takes turns with this job.

**The nightly** has no draft. Its images wait until the package jobs have ended, 5 to 30 minutes later than before (measured on three nightlies; it depends on how busy the runners are), and go out whatever the packages came to. The smoke test and the arm64 build must still pass. It uses the `nightly` environment.

## Cutting the release line

From `main` to the first candidate, in this order. It's written for 1.0; for another version, change the numbers. Which tests then run on the candidate, and in what order, is in [v1-gates.md](v1-gates.md).

| | Who | What |
|---|---|---|
| 1 | runner | Checks that everything R-v1-cut waits for is merged, and names **the cut commit:** a commit of `main` whose four checks and heavy jobs passed, still at version 1.0.0. Lists what changed on the crawl's path since the qualified commit ([how](crawler-qual/README.md#after-a-pass-the-runner)). |
| 2 | runner | Has testerbox's session pause the bench loop by hand. Step 3 queues a benchmark, which the runner cancels: G-v1-10m counts only on the candidate. |
| 3 | **owner** | **Creates `release/v1.0` at that commit,** with the block in [release-day.md](release-day.md#before-the-candidate-create-the-release-line). |
| 4 | runner | Takes `main` to 1.1.0 on the same day (step 1 of "Before the tag"). Not before 3: the cut commit has to say 1.0.0. |
| 5 | a session | Opens **the release pull request** against `release/v1.0`, with everything in the list below, on a branch named `slice/…`. |
| 6 | runner | Reviews it. On its head, starts the long checks that need no candidate ([which](v1-gates.md#the-order-of-the-days)): a fault found now doesn't cost a version number. |
| 7 | a session | Runs `release_ready.py v1.0.0-rc.1 <head>` until it says **READY, once the line is moved**. |
| 8 | **owner** | Runs the script for `v1.0.0-rc.1`, gives approvals 1 to 3 and rejects the fourth ([the rehearsal](release-day.md#the-rehearsal-v100-rc1)). |

**One pull request, not several.** Nobody merges into the line: the owner's script moves it to the pull request's head. Two pull requests would need the owner twice.

**What it holds:**
- **The pins:** `python3 .github/scripts/set_version.py 1.0.0 --release`. The version is 1.0.0 already, so only the Unraid templates change.
- **`docs/releases/v1.0.0.update.json`,** from [the draft](v1-gates.md#the-update-metadata). Without it `v1.0.0-rc.1` is refused.
- **The Legal Notice's "Applies to" line,** [in the runner's wording](v1-gates.md#the-legal-notices-line), in both copies, with the notice's new fingerprint in `crates/api/src/legal.rs`, and the status line of `docs/legal/operator-guidance.md`. The notice is compiled in, so a candidate without it isn't what 1.0.0 will be.
- **M8-DOC-3b-5,** the guide's and the README's version text. `set_version.py` lists the places.
- **M8-DOC-4,** the README's lockups and `docs/releases/v1.0.0.md`. A candidate isn't refused without the release text, but the final version is.

**With all of it in the candidate, `v1.0.0` can go on the candidate's own commit:** what was tested is what's released, and the check says plain READY. Any later change, even to a text, needs one more pull request and another move of the line.

**What a session can't do here.** GitHub's ruleset "release branches" lets only the repository's admin role create, move or delete a line. Sessions use the owner's login, so GitHub wouldn't stop one: `.claude/hooks/merge-guard.sh` does, for the runner too. A session can open pull requests against the line and start workflows on it, except `release.yml`.

**What a push to the line starts,** its creation included:
- **Bench 10M,** on testerbox. It waits at most 24 hours for the machine, then GitHub drops it. The run of a newer push waits behind it, so the runner cancels the one from the older commit. The one that counts, on the candidate, the runner starts by hand when testerbox is free.
- **Soak screen,** up to 90 minutes on GitHub: an early warning, not a gate. Any branch under `release/` starts it, which is why the pull request's branch isn't named that.
- **Runner guard.**

`CI`, `Web` and `E2E` don't run on a push to the line. They run on the pull request, or by hand.

## Before the tag

An agent session does steps 1 to 3. The owner does step 4, only after the check says READY.

1. **On the day the release line leaves `main`,** `main` takes the next version: `python3 .github/scripts/set_version.py X.Y.Z`, by a pull request. Otherwise a nightly made after that day counts as older than the release and is offered it, though it may already hold a newer library format. The check below refuses the tag until it's done.
2. **On the release line,** `python3 .github/scripts/set_version.py X.Y.Z --release` sets the version and pins the Unraid templates. It also lists each place in the README and the guide that names the last release, to go through by hand.
   - **`migrates` and `reindex` in `docs/releases/vX.Y.Z.update.json`** say what the update to this release does: it changes the library's format, it rebuilds the search index. The update tests print what they saw, and compare it once the file is there.
   - If the file says `false` and a later pull request adds a migration or a new index, that pull request goes red. Change the file in it.
   - **`level` is `fix` only when both are `false`:** someone on "Fixes only" was promised no data migrations. Otherwise it's `feature` (or `major`, for manual steps), with `security: true` if it also fixes a security problem. The check below refuses anything else.
3. **The last pull request before the tag is against the release line itself.** It isn't merged. Wait until its checks are green, then ask whether its newest commit is ready. This changes nothing and makes no tag:

   ```bash
   python3 .github/scripts/release_ready.py vX.Y.Z COMMIT
   ```

   It runs what the release's first job runs, on that commit, and names everything that's missing at once. It also asks whether `main` is on a higher version, whether the tag is free, and whether the four checks passed on that commit. The last line is one of these:
   - **READY, once the line is moved:** go on with step 4. "Tag is on main or a release line" then shows `--`, because step 4 does that part.
   - **READY:** the release line holds the commit already, for example when the final version goes on the candidate's own commit. Go on with step 4; the script then only makes the tag.
   - **NOT READY:** the lines with `NO` say what's missing.
   - **NOT KNOWN:** something isn't settled, such as a clone that is behind or a check that is still running. It isn't a yes. The lines with `??` say what to do.

   Its checks count only when the commit already holds the whole release line; otherwise GitHub tested a merge and not the commit. Don't change the pull request's base: its checks then don't count any more.
4. **The owner's script for the day** moves the release line to that commit by fast-forward and makes the tag on it, together. No session pushes a release line or a tag. GitHub then shows the pull request as merged. Don't use its merge button: that makes a new commit, on which `e2e-ok` never runs, so the check can't say READY for it.

## After a release

**Check what's public.** An agent session runs this once the last job is green. It changes nothing:

```bash
python3 .github/scripts/release_verify.py vX.Y.Z
```

It downloads every file and compares it with the signed checksums, and checks the build records, the image tags and both update lists. The last line is **ALL FINE**, **WRONG** with the part that is, or **NOT ALL KNOWN** when something didn't answer. **In the first minutes after publishing,** GitHub may not show everything yet. The script tries again for only about 17 seconds. So wait a few minutes and run it again before you believe a WRONG. If it still says so, tell the owner at once: people may be installing it.

**Then** add the released version to the update test, so the next release is tested against it (`packaging/smoke/released.json`). It's one line in `crates/lodestar/tests/fixtures/make-library.sh`, one run of that script, a README beside the library, and one row with the checksums of the image, the MSI, the tarball and the ZIP. The image and the MSI are updated from every row; **the Linux service and the portable ZIP only from the newest row,** so that test moves on with each release. An agent session does this. If it's forgotten, the next release stops in its first job and names the missing version.

A version that was tagged but never released gets an entry with the reason instead of a row: `{"version": "X.Y.Z", "never_released": "…"}`.

## When a job fails

Read the failure first. **Re-run failed jobs** (top right on the run's page) keeps every job that passed and runs the failed one and those after it. It works while the run's files are kept (above). Each job of the line that runs again asks for its approval again.

| What you see | What's public | What to do |
|---|---|---|
| A build, a test, the attestation or approval 1's job is red | No release | Re-run failed jobs if the cause was a download or GitHub itself. A fault in the code needs a fix and a new version. |
| `draft GitHub release` is red | No release | Re-run failed jobs. It replaces the draft's files, and a final version's text. If the message says the version is already published, the release page is public: see "Once the release page is public". |
| `publish (amd64 + arm64)` is red **before** the step "Tag the checked digest" | No release. An image without a tag may be in the registry; nobody gets it by a version or by `:latest`. | Re-run failed jobs. |
| `publish (amd64 + arm64)` is red **in** the step "Tag the checked digest" | **Perhaps some of the tags,** see below | Re-run failed jobs. |
| `publish release and update manifest` is red | The images, and perhaps the release and one or both update lists | **Re-run failed jobs, and nothing else.** If the release is already out, the job checks its files, changes nothing and goes on to the update lists. If the message says `update-manifest has <channel>.published but no <channel>.json`, an upload was cut off: a re-run alone doesn't help, so do what the message says first. If it says that the draft was edited, this re-run fails again: follow "Re-running `draft GitHub release` on its own" below. |

**When the images job fails while tagging**
- The run is red at approval 3's job, and approval 4 is never asked. The message is `::error::<tag> is <digest>, not <digest>`, or an error from the registry.
- Some tags may have moved and others not: `:latest` can be the new version while `:X.Y` is still the old one. Each tag still names a complete image that passed its checks, so nobody gets a broken one.
- **A re-run puts it right.** It builds the images again, checks and attests them, and sets every tag to that new digest, also the ones that had moved. Until then, someone who follows `:latest` may already have the new version without its release page.
- The digest differs from the first try's, so anyone who pulled in between sees one more update of the same version.

**Once the release page is public**
- If the update lists are still missing, use only **Re-run failed jobs** while the last job is the red one.
- **Never use Re-run all jobs, and never re-run the draft job.** The draft job then refuses to touch the published release, the last job is skipped, and the run can't get to the update lists any more. Installed copies don't see the update.
- If that has happened, or the run's files are gone, a new version is needed to reach them.

**Re-running `draft GitHub release` on its own** (its page, **Re-run job**) also runs the images' job and the last one again, with an approval each. Before approval 3 that costs nothing. After it, the images are built again under the same version, with a new digest. It's the way to put back a draft that was edited by hand. Never do it once the release page is public (above).

## What this rests on

- **Seen on real runs:** one approval starts every waiting job (v0.6.1). **Re-run failed jobs** keeps what passed and runs the rest (v0.6.0, v0.6.0-rc.1). A job asks for its approval again in a re-run (v0.6.0-rc.1's second attempt, v0.6.0's third). Rejecting the last approval ends the run and changes nothing (v0.6.0-rc.1).
- **From GitHub's documentation:** a re-run includes the jobs that depend on the ones you re-run; the 30-day limits; who can download a run's files.
- **From the workflow and its tests:** the order, what each job needs, which tags move, and what the last job refuses.
- **Expected, not confirmed:** that a run can't be re-run while a job still waits, and that a waiting last job holds up the weekly renewal. The four approvals in this order and the images job failing while tagging haven't happened yet. After the first release on this line, correct this page from its run.
