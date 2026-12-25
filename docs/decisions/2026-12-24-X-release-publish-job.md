# X-release-publish-job: the release run publishes the checked draft

**What:** from the release after 0.6.0 on, the owner pushes the tag and gives the approvals. The release run does the rest, publishing included. Four jobs wait in the `release` environment: that's three approvals when the image and the draft job are approved together, as they can be. Replaces X-release-publish-grant (`docs/owner-decisions.md` §2.130, refined 2026-12-24).

**What the run does for a final version (`vX.Y.Z`)**
1. **`packages needed?`** refuses a tag whose commit has no usable `docs/releases/<tag>.md`, before anything is built. The image job doesn't wait for the draft job, so a check only there could fail after the image is public.
2. **`draft GitHub release`** puts that text into the draft, and shows the text, the files and the checksums on the run's page, for the owner to read before the last approval. A re-run puts the text back.
3. **`publish release and update manifest`** (was `update manifest`) checks the draft, publishes it, and then does what it did before.

**What it checks before it publishes** (`.github/scripts/publish_release.py publish`)
- This is the run that the owner's push of this tag started, at the commit the tag names. The image and the draft job succeeded: the job `needs` them.
- The release key is set and the update file is valid, so the manifest that follows can be signed.
- Exactly one release has the tag. The run made it, it's called `Lodestar X.Y.Z`, and it isn't a pre-release.
- Its files are exactly this run's, each byte for byte the same, plus `SHA256SUMS`, which lists exactly the packages, and its signature by the repository's key, made for this tag.
- Its text is the tagged commit's. **A text edited by hand is refused,** with how to put the tagged one back, so nothing is overwritten silently. A mistake found after the tag is corrected on GitHub once the release is out.
- Nothing on the draft changed between the check and the publishing, and the tag still names this run's commit. The files are compared again right after.

**A read that fails is tried again,** up to 3 more times: over 20 of them stand behind an approval. The one write never is. When GitHub doesn't answer after it, the job fails saying that the release may already be out, and that a re-run looks and goes on.

**A re-run** finds the release published, checks its files the same way, changes nothing and goes on to the manifest. If GitHub's answer gets lost, what the release says then decides.

**"Latest"** goes to it only if no higher final version is published.

**A pre-release** keeps its placeholder text and stays a draft. The two new steps don't run for it, nor for the nightly, whose steps are the ones it had.

**Permissions:** none added. Both jobs had `contents: write` and the owner's `release` environment already. The publishing step doesn't get the signing key, only whether it's set.

**minisign** comes from its pinned upstream release, checked against its SHA-256 and tried again after any error (`.github/scripts/install_minisign.sh`, shared with CI's round trip). A failed `apt-get` could cost the owner another approval.

**The guards**
- `merge-guard.sh` refuses publishing for every session, the runner's too. The marker and the one exact command are gone.
- `runner_guard.py` pins all five steps of the job (the manifest's script by its SHA-256), its `needs`, condition, environment and permissions, and refuses `publish_release.py` anywhere else, but for printing the text in the first and the draft job. Like the rest of that guard it's a tripwire, not a wall.

**What it means for a release**
- The text must be final when the tag is pushed. "Action Needed" carries no date any more: the day isn't known yet.
- The owner reads the draft before the last approval, not after it.

**Tests:** `test_publish_release.py` runs on every pull request, and with the real minisign in CI's `update manifest round trip`, where a skipped test fails.

**Not provable before a real tag:** GitHub's own approval, and the write with the workflow's token. A release candidate proves the draft job only.
