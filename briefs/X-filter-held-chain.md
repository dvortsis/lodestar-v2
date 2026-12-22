# The held filter fixes: X-filter16-fix, X-filter04-08-fix, X-filter06-07-09-fix, X-filter12-fix-c

**Model:** Opus. **Kind:** core, child-safety core and filter engine. One session builds the four slices one at a time, each on its own branch `slice/<id>` with its own PR. Their entries in `runner/slices.yaml` give titles, `owns` and specs; leave that file and `runner/dashboard.yaml` alone.

All four are important held findings. They block the 1.0 cut (`docs/security/v1/README.md` §3 and §6).

## Held detail
- The runner says by message where the detail is. It never goes into a file on any branch, a commit, a PR, a comment, a branch name or a test name (`docs/security/v1/README.md` §5). Public text gives id, severity and surface only.
- Tests assert the invariant in general terms. An exact input that triggers a flaw is not committed.
- No real suspected illegal material, names or evasion terms anywhere, not even in messages. Synthetic examples only.

## Step 0: no code, one message to the runner
1. For each finding: still open on `main`, partly fixed, or fixed (by which PR), with the evidence. The findings are from November and December, and several fixes have merged since.
2. For each open one: the fix, what it does to stored data (generation bumps, a re-judge of every torrent, a migration), its cost at 10M and 50M torrents, and its performance against the filter budget.
3. **One re-judge, not four.** Each change that makes every stored torrent be judged again costs a large library hours. Propose how the four land so that a user pays for it once, for example one generation bump at the end.
4. The order, the size of each PR, and anything that needs a decision. Whatever weakens a content-safety rule goes to the owner through the runner.

## Process
- `runner/standards.md`, `.claude/skills/steward/SKILL.md`, architecture §20.
- Fresh-reviewer self-review, `/security-review` and a second fresh read on every PR.
- **Push nothing until the runner says so:** the CI queue is reserved for a release. Work and test locally.
- Split slow test runs into independent parts. Delete only files you created.
