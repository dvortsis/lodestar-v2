# Held cluster and companion fixes: X-sec-S6-01-09 and the held findings the runner names by message

**Model:** Opus. **Kind:** core. Branch `slice/X-sec-S6-01-09`; the runner names further branches by message. `runner/slices.yaml` has the entry's title and `owns`; leave that file and `runner/dashboard.yaml` alone.

All are important held findings and block the 1.0 cut (`docs/security/v1/README.md` §3 and §6).

## Held detail
- The runner says by message where the detail is. It never goes into a file on any branch, a commit, a PR, a comment, a branch name or a test name (§5). Public text gives id, severity and surface only.
- Tests assert the invariant in general terms. An exact input that triggers a flaw is not committed.

## Step 0: no code, one message to the runner
1. For each finding: open, partly fixed or fixed on `main`, by which PR, with the evidence.
2. For each open one: who can cause it, the fix, what it changes for users, workers of older versions and stored data, and its cost against the budgets (architecture §19.8: grant p95 under 50 ms, 1,000 results a second).
3. The order, the size of each PR, what overlaps another running slice, and anything that needs a decision. Accepting a risk is the owner's decision, through the runner.

## Process
`runner/standards.md`, the steward skill, architecture §18.9 and §19. A fresh self-review, `/security-review` and a second fresh read on every PR. **Push when the runner says so.** Split slow test runs into independent parts; delete only files you created.
