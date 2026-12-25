# Release runbook: the owner's four approvals

What the owner sees after pushing a tag `vX.Y.Z`, what each approval makes public, and what to do when a job fails. It holds from the release after 0.6.1 on (`docs/decisions/2026-12-25-X-release-publish-needs.md`). The jobs are in `.github/workflows/release.yml`; the keys are described in `packaging/keys/README.md`.

## The line

Only the owner approves, on the run's page: **Review deployments**, tick `release`, **Approve and deploy**. A job that needs it shows as **Waiting**. Nothing else happens until then, for hours if need be: v0.6.1's draft waited 7 hours.

| | Job that waits | Starts after | What your approval makes public | Runs for |
|---|---|---|---|---|
| 1 | `MSI and portable zip (windows x86_64)` | the version check and the web UI build | **No release.** It builds and tests the Windows packages. The attestation job then runs by itself and records every package's checksum in GitHub's public attestation log. | 18 min |
| 2 | `draft GitHub release` | every package, the attestation, the Docker smoke test (upgrades included) and the arm64 build, all green | **Nothing.** It signs `SHA256SUMS` and makes a draft that only people with write access to the repository see. | Under 1 min |
| 3 | `publish (amd64 + arm64)` | the draft | **The Docker images:** `:X.Y.Z`, and `:X.Y` and `:latest` when this is the newest version of its line and of all. Docker users can update from here on. | 21 min |
| 4 | `publish release and update manifest` | the images | **The GitHub release, then the signed update list.** Installed copies see the update from here on. | Under 1 min |

The times are v0.6.1's. Approval 1 can be given about 2 minutes after the tag, and the draft waits for you about 20 minutes after approval 1. Given at once, all four take about 45 minutes.

- **One approval covers every job that waits in the environment at that moment.** GitHub asks for the environment, not for the job (seen on v0.6.1: one approval started the Windows job and the images within 14 seconds). The four jobs therefore never wait together, and `runner_guard.py` fails a change that would let two of them.
- **Before approval 3,** read the draft: its text, files and checksums are also on the run's page. Until then nothing is released: no image tag, no release page, no update.
- **The run's own files aren't a release.** As for every run in a public repository, anyone signed in to GitHub can download what the package jobs built from the run's page, for 14 days.
- **Give all four approvals within 14 days of the tag.** The run's files are kept that long. After that, a job that needs them fails, and only **Re-run all jobs** builds them again. GitHub offers that for 30 days after the tag, and cancels a job that has waited 30 days.
- **Don't edit or publish a final version's draft by hand.** The last job compares it with the tagged commit and the run's files, and refuses a changed one.
- **A skipped or cancelled job counts as not done.** The draft and the images then don't run, and approvals 2 to 4 are never asked. If approval 1 is still waiting, approve or reject it: the run can't be re-run before it has ended.

**A release candidate (`vX.Y.Z-rc.N`)** takes the same four approvals. Its images get only their own tag: `:latest` and `:X.Y` stay where they are. The run doesn't publish its draft. Either publish it by hand and then give approval 4, which adds it to the Beta update list, or reject approval 4, which ends the run. Don't leave it waiting: it may hold up the weekly renewal of the update lists, which takes turns with this job.

**The nightly** has no draft. Its images wait until the package jobs have ended, 5 to 30 minutes later than before (measured on three nightlies; it depends on how busy the runners are), and go out whatever the packages came to. The smoke test and the arm64 build must still pass. It uses the `nightly` environment.

## When a job fails

Read the failure first. **Re-run failed jobs** (top right on the run's page) keeps every job that passed and runs the failed one and those after it. It works while the run's files are kept (above). Each job of the line that runs again asks for its approval again.

| What you see | What's public | What to do |
|---|---|---|
| A build, a test, the attestation or approval 1's job is red | No release | Re-run failed jobs if the cause was a download or GitHub itself. A fault in the code needs a fix and a new version. |
| `draft GitHub release` is red | No release | Re-run failed jobs. It replaces the draft's files, and a final version's text. If the message says the version is already published, stop: nothing needs this job any more. |
| `publish (amd64 + arm64)` is red **before** the step "Tag the checked digest" | No release. An image without a tag may be in the registry; nobody gets it by a version or by `:latest`. | Re-run failed jobs. |
| `publish (amd64 + arm64)` is red **in** the step "Tag the checked digest" | **Perhaps some of the tags,** see below | Re-run failed jobs. |
| `publish release and update manifest` is red | The images, and perhaps the release and one or both update lists | Re-run failed jobs. If the release is already out, the job checks its files, changes nothing and goes on to the update lists. If the message says `update-manifest has <channel>.published but no <channel>.json`, an upload was cut off: a re-run alone doesn't help, so do what the message says first. |

**When the images job fails while tagging**
- The run is red at approval 3's job, and approval 4 is never asked. The message is `::error::<tag> is <digest>, not <digest>`, or an error from the registry.
- Some tags may have moved and others not: `:latest` can be the new version while `:X.Y` is still the old one. Each tag still names a complete image that passed its checks, so nobody gets a broken one.
- **A re-run puts it right.** It builds the images again, checks and attests them, and sets every tag to that new digest, also the ones that had moved. Until then, someone who follows `:latest` may already have the new version without its release page.
- The digest differs from the first try's, so anyone who pulled in between sees one more update of the same version.

**Re-running `draft GitHub release` on its own** (its page, **Re-run job**) also runs the images' job and the last one again, with an approval each. Before approval 3 that costs nothing. After it, the images are built again under the same version, with a new digest. It's the way to put back a draft that was edited by hand. Once the release is published, the job refuses to touch it.

## What this rests on

- **Seen on real runs:** one approval starts every waiting job (v0.6.1). **Re-run failed jobs** keeps what passed and runs the rest (v0.6.0, v0.6.0-rc.1). Rejecting the last approval ends the run and changes nothing (v0.6.0-rc.1).
- **From GitHub's documentation:** a re-run includes the jobs that depend on the ones you re-run; the 30-day limits; who can download a run's files.
- **From the workflow and its tests:** the order, what each job needs, which tags move, and what the last job refuses.
- **Expected, not confirmed:** that a job asks for its approval again in a re-run, that a run can't be re-run while a job still waits, and that a waiting last job holds up the weekly renewal. The four approvals in this order and the images job failing while tagging haven't happened yet. After the first release on this line, correct this page from its run.
