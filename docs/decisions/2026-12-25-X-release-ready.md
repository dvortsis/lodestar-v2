# X-release-ready decisions

- **One check before the tag:** `.github/scripts/release_ready.py vX.Y.Z COMMIT` says READY, NOT READY or NOT KNOWN. A tag can't be moved, and until now a miss showed only once it was public.
- **It has no list of its own.** It takes the steps of `release.yml`'s first job from the commit to be tagged and runs them there, in a throwaway checkout. So it can't drift from what the release refuses. It knows the keys of the workflow, the job and its steps that it can follow. Any other gives NOT KNOWN, and a test fails until it's taught.
- **The steps get nothing else of the session:** no token, and no setting that GitHub doesn't have either. A commit that is on neither `main` nor a release line isn't run at all, with one exception (next).
- **The commit to tag is the head of the last pull request against the release line** (runner, 2026-12-25). `e2e-ok` runs only for a pull request, so a merge commit never has it. The check says "READY, once the line is moved" for that head while the pull request is open and the line can be moved to it by fast-forward. The owner's script moves the line and makes the tag together.
- **It goes on after a refusal,** so one run names everything that's missing.
- **What isn't settled is never a yes:** no answer or half a list, a clone that differs from origin, a check with a run still going, runs of different events that disagree, a check that never ran there, or a pull request's run that may have tested a merge and not the commit, also because its base was changed later. Runs of a fork don't count.
- **It only reads.** No tag, no push, no release; a test pins the commands it runs.
- **One command sets the version:** `.github/scripts/set_version.py`. It changes `Cargo.toml`, both lock files and `openapi.json`, and with `--release` the Unraid templates. It doesn't change what people read: a sentence that names a version may be about the release before. It lists those places instead.

## The version `main` carries (runner, 2026-12-25)

- **`main` carries the next planned release: 1.0.0 now.** It was still 0.5.0, so a nightly counted as older than the released 0.6.1.
- **It moves on when the release line leaves `main`, not after the release:** 1.1.0 on the day `release/v1.0` is cut. Otherwise a nightly made after the cut counts as older than 1.0.0 and is offered it, though it may already hold a newer library format. The check refuses a tag while `main` isn't above it.
- **What someone on a nightly sees:** 0.6.x is no longer offered, and 1.0.0 is offered once it's out, but only to nightlies made before the release line left `main`. About, `lodestar --version`, the log and a backup's README show the whole version, such as `1.0.0-nightly.20261225.9`, so a nightly can't be taken for the finished 1.0.0.
- **Kept short:** the user agent and the status JSON, which other programs read.
- **Run once in Docker,** with the published programs and the real signed list: on a folder where 0.6.1 had been installed by the updater (laid down by hand, as it leaves it), a nightly image numbered 1.0.0 started itself, opened the library and removed the installed copy. Going back to the 0.6.1 image stops with "database schema v28 is newer than this build supports (v27)", and `lodestar rollback` with the saved copy brings 0.6.1 back.
- **The Legal Notice is unchanged.**
