# Release day: the owner's page

One page to follow on the day of a release, and for its rehearsal. What each step rests on, and what to do when a job fails, is in the [release runbook](release.md).

- **Your part:** one script and four approvals.
- **Time:** about 50 minutes to an hour from start to end. You're needed for a few clicks in it.
- **You can stop at any point before approval 3.** Until then nothing is released. But the tag uses up the version number: **after the script, stopping means that the next try needs a new number.**
- **You can also wait.** All four approvals have to be given within 14 days of the tag.

## Before the candidate: create the release line

Once for 1.0, some hours or a day before the rehearsal. It takes two minutes. It makes the branch `release/v1.0` from one commit of `main`. It releases nothing and uses up no version number.

The runner tells you when, and sends this block with the commit filled in. Paste it into PowerShell:

```powershell
$commit = '<the commit from the runner>'
$folder = Join-Path $env:TEMP "lodestar-line-$(Get-Random)"
git clone --quiet --no-checkout https://github.com/dvortsis/lodestar-v2 $folder
git -C $folder merge-base --is-ancestor $commit origin/main
if ($LASTEXITCODE -ne 0) { 'STOP: that commit is not on main. Nothing was changed.' }
else { git -C $folder push '--force-with-lease=refs/heads/release/v1.0:' origin "${commit}:refs/heads/release/v1.0" }
```

**What you should see:** a line with `[new branch]` that ends in `release/v1.0`. Tell the runner.

**If it says `STOP`, `rejected` or `stale info`,** nothing has changed. Send the runner that line. `stale info` means that the branch exists already with another commit.

Don't delete or move the branch afterwards. The rest of this page does that part.

## The values for the day

A session fills these in and sends them to you. Its check (`release_ready.py`) prints them, and must end with **READY** or **READY, once the line is moved**. The *release line* is the branch a version is released from, such as `release/v1.0`.

| Value | For this release | Where it comes from |
|---|---|---|
| Version | `v1.0.0` | The runner's plan |
| Commit | | The newest commit of the last pull request against the release line, or the candidate's own commit if nothing has changed since |
| The release line's present commit | | GitHub, at the moment of the check |

Don't press the merge button of that last pull request. The script does its part.

**Now read the release text:** [`docs/releases/v1.0.0.md`](https://github.com/dvortsis/lodestar-v2/blob/release/v1.0/docs/releases/v1.0.0.md), or in the last pull request if it changes there. It's what everyone will read. A mistake costs nothing now; after the script it costs the version number.

## 1. Run the script

Open PowerShell and paste the block the runner sends you. It has the three values in it.

1. It reads GitHub first. If the tag exists already, or something has changed since the check, it stops with one sentence and has changed nothing.
2. It gets the commit into a new temporary folder and checks its version.
3. It moves the release line and makes the tag, both or neither. If the line holds the commit already, it only makes the tag.
4. It looks again and prints the link to the release run.

**What you should see:** the link. Open it and keep that page open.

To look for yourself, at any time:

```powershell
git ls-remote https://github.com/dvortsis/lodestar-v2 refs/tags/v1.0.0
```

One line that starts with the commit from the table: the tag is made. No line: there is no tag yet.

## 2. Give the four approvals

On the run's page: **Review deployments**, tick `release`, **Approve and deploy**. Only one job waits at a time.

| | About | The job that waits | What your approval makes public | Then it runs for about |
|---|---|---|---|---|
| 1 | 2 min after the tag | `MSI and portable zip (windows x86_64)` | No release | 17 to 26 min |
| 2 | 20 to 30 min | `draft GitHub release` | Nothing | Under 1 min |
| 3 | Right after 2 | `publish (amd64 + arm64)` | **The Docker images** | 21 min |
| 4 | 21 min after 3 | `publish release and update manifest` | **The release page, then the update list** | Under 1 min |

You can go away after approval 1. **Give approvals 3 and 4 in one sitting,** about 25 minutes: between them, Docker users already get the new version while the release page is still missing.

**Before approval 3, read the draft.** It's at the top of the [releases page](https://github.com/dvortsis/lodestar-v2/releases), marked **Draft**. Change nothing in it.
- The title and the text name this version, and the text is the one you read before the script.
- It has 22 files, not counting GitHub's two "Source code" files.

**Before approval 4,** look at the run's page: `publish (amd64 + arm64)` is green, and no job is red.

## 3. See that it's out

```powershell
(Invoke-RestMethod https://api.github.com/repos/dvortsis/lodestar-v2/releases/latest).tag_name
```

It should print `v1.0.0`. If it prints an older version, wait a few minutes and try again.

A session then downloads everything as a user would and compares it (`release_verify.py`). It tells you **ALL FINE**, or what's wrong. That takes a few minutes: right after publishing, GitHub may not show everything yet, so the session looks a second time before it reports a fault.

## When to stop and write

Don't approve anything more, and send the runner the link to the run, when:
- the script stopped with a sentence, or printed no link;
- a job is red;
- two jobs ask for approval at once, or the waiting job isn't the next one in the table;
- the draft has the wrong version, the wrong text or another number of files;
- a page asks something that isn't on this page.

Don't press **Re-run**, edit the draft or publish it by hand. After approval 3, write at once: the images are then public, and the runbook has a safe way on.

## The rehearsal: `v1.0.0-rc.1`

The same script and the same clicks, with `v1.0.0-rc.1` as the version. A release candidate (rc) is the finished version, made public only for testing.

**Three things differ from the page above:**
- **There's no release text to read** before the script.
- **The draft's text** is a short standard note that starts with "Draft. Windows files are not code-signed". That's right for a candidate.
- **Skip part 3.** GitHub goes on showing the last final version as the latest.

| It proves | It can't prove |
|---|---|
| The script moves the line and makes the tag | That `:latest` and `:1.0` move: a candidate's images get only their own tag |
| Approvals 1 to 3 come one at a time, in this order | That approval 4 publishes a final version's draft: for a candidate it doesn't |
| The update from every released version works, on Windows and in Docker | That installed copies on the Stable channel see the update |
| The packages, the signatures and the images are made as they will be for 1.0.0 | The check of the release text, which only a final version needs |

**At approval 4, reject it:** **Review deployments**, tick `release`, **Reject**. **The run then ends red. That's expected and isn't a fault:** nothing needs a re-run. The images stay public under `:1.0.0-rc.1` for the tests, and nobody is offered the candidate.

**Leave the draft where it is.** The installer for the Windows test is in it. Older drafts may be listed below it.

The other way offers the candidate to everyone on the Beta channel: publish the draft by hand as a pre-release, then give approval 4. It would also prove the update list. But it changes the library of everyone who installs it, and going back needs the copy saved before the update. The rehearsal doesn't need it.

Don't leave approval 4 waiting. It may hold up the weekly renewal of the update lists.

## Between the candidate and the release

These tests need the candidate and run on testerbox, the PC that only runs tests, one after another. A session starts them and reads the results.

| Test | Takes about |
|---|---|
| The 24-hour Linux test and the crawl, measured again: one run for both, with an hour of warm-up and a leak test before and after | About 26 hours |
| The comparison with bitmagnet, the program Lodestar has to beat, with the search-quality figures | 3 to 15 hours |
| The 10M benchmark | Under 1½ hours, or 4 to 6 if its library has to be built again |
| Reserve, for one run that has to be repeated | 1 day |

- **Together:** about 1½ to 2 days, or 3 with the reserve. The whole plan is in [v1-gates.md](v1-gates.md#the-order-of-the-days).
- **At the same time, on other machines:** the Windows test (about 26 hours, [its page](../soak/v1-windows.md)), a first-time installation by someone who follows only the guide, and the installation on Unraid. They add no days.
- **Yours:** on Windows, installing the candidate from its MSI by hand, and saying which PC the Windows test runs on. On testerbox, only a new VPN login, if the connection was lost for long. A session does the installation on Unraid.
- **If a test finds something that must be fixed,** there's a second candidate, `v1.0.0-rc.2`, and the tests it affects run again.
