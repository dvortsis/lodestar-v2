#!/usr/bin/env bash
# Pre-merge unsafe-code guard: runs origin/main's unsafe_policy.py --static-only
# over a PR head, as the blocked unsafe-policy-guard workflow does, and flags any
# new pull_request_target use. Usage: bash premerge_guard.sh <PR number>...
# Creates fresh worktrees under the scratchpad and removes them with git; deletes nothing else.
set -u
REPO=/home/user/lodestar-v2
BASE=/tmp/claude-0/-home-user-lodestar-v2/5bc338cd-3b83-5f81-a00f-2f3f5b6527f2/scratchpad/guardwt
mkdir -p "$BASE"
git -C "$REPO" fetch -q origin main
stamp=$(date -u +%Y%m%d%H%M%S)-$$
gm="$BASE/main-$stamp"
git -C "$REPO" worktree add -q --detach "$gm" origin/main
for n in "$@"; do
  sha=$(gh api "repos/dvortsis/lodestar-v2/pulls/$n" -q .head.sha)
  git -C "$REPO" fetch -q origin "$sha"
  gp="$BASE/pr-$n-$stamp"
  git -C "$REPO" worktree add -q --detach "$gp" "$sha"
  res=$(cd "$BASE" && python3 -I "$gm/.github/scripts/unsafe_policy.py" --static-only "$gp" 2>&1 | tail -3 | tr '\n' ' ')
  ptt=$(git -C "$REPO" diff --name-only "origin/main...$sha" -- .github/workflows | xargs -r -I{} git -C "$REPO" show "$sha:{}" 2>/dev/null | grep -c "pull_request_target:" || true)
  echo "#$n ${sha:0:8} guard: $res| pull_request_target in changed workflows: $ptt"
  git -C "$REPO" worktree remove --force "$gp"
done
git -C "$REPO" worktree remove --force "$gm"
