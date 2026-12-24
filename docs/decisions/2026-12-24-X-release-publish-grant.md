# X-release-publish-grant: the runner fills in and publishes a checked draft release

**What:** the build runner may put the release text into a draft release and publish it. The owner decided it (`docs/owner-decisions.md` §2.130). It loosens X-sec-S5-05-07, which refused every change to a release from every session.

**How it stays narrow**
- One program does it, `.github/scripts/publish_release.py`. The merge-guard hook lets only the session holding `~/.lodestar-runner` run it with `--publish`, and only as the whole command. Every direct change to a release (`gh release edit`, `gh api … /releases/…`) stays refused, for the runner too.
- It refuses unless the tag is a final version, the owner's push of it started the release run, the image and the draft are finished, and every file was uploaded by that run and belongs to the version, with its checksum. So it can't publish a release candidate, a draft made by hand, or one whose owner approvals are missing.
- The text is `docs/releases/<tag>.md` as it is on `main`, so it has been reviewed.
- It never creates, deletes or replaces a release or a file, and it never approves anything. The approvals in GitHub's `release` environment stay the owner's, so nothing is built, signed or announced to installed copies without them.
- An older version published later doesn't become "Latest".
- Without `--publish` the program only checks and prints the text. Any session may run that.

**Not checked by the program:** the files' contents against `SHA256SUMS`. The release run checks them, and the release session compares them with GitHub's digests before it says a draft is ready.
