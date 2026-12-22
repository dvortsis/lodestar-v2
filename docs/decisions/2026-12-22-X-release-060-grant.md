# X-release-060-grant: the runner may push release 0.6.0's branch and tags

**What:** the merge-guard hook lets the build runner run three exact commands: the pushes of `release/v0.6.0`, `v0.6.0-rc.1` and `v0.6.0`, all at commit `0bb1099cd6f353cdc62d7af0c7844babb44108ad`. The owner decided it (`docs/owner-decisions.md` §2.124). It loosens X-sec-S5-05-07, which refused every release push from every session.

**How it stays narrow**
- The whole command must equal one of the three, character for character. The commit and the repository's address are part of it, so another commit, ref, remote, option or a second command is refused, as before.
- The commit is written as `<commit>^0`. Git would read the plain number as the name of a local branch or tag first, if one had that name (found in review).
- Only the session holding `~/.lodestar-runner` gets it.
- The tags are plain (lightweight) tags, because a tag object's hash can't be written into the hook beforehand. The release workflow reads the tag's name and commit, which are the same either way.
- The hook can't tell whether the soak has passed. The runner pushes `v0.6.0` only after that, and no image, package or update is published until the owner approves it in GitHub's `release` environment.

**Ends:** the runner removes the exception once 0.6.0 is out.
