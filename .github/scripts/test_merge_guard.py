#!/usr/bin/env python3
"""Tests for .claude/hooks/merge-guard.sh (X-sec-S5-05-07, X-sec-SD-18-20,
X-guard-mcp-tools).

Feeds the hook the JSON a PreToolUse call gives it and checks the exit
status: 2 refuses the call, 0 lets it through. No command is run. Tags, releases and approving
a workflow run are refused for every session, the runner included (a HOME
holding .lodestar-runner), and so is publishing a release (§2.130); merging, pushing to main and posting an operator
instruction stay refused for every session but the runner (X-sec-S5-08-09).

Usage: python3 -I .github/scripts/test_merge_guard.py
"""

import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HOOK = ROOT / ".claude" / "hooks" / "merge-guard.sh"

# Publishing a release: the release run's alone (docs/owner-decisions.md §2.130).
PUBLISH = ("python3 -I .github/scripts/publish_release.py publish --dir docs/releases --files artifacts "
           "--pub packaging/keys/lodestar-release.pub -- v0.6.1")
PUBLISHING = [
    PUBLISH,
    PUBLISH.replace(" -I", ""),
    PUBLISH.replace(".github/", "/tmp/copy/.github/"),
    PUBLISH.replace("publish --dir", "$DO --dir"),
    PUBLISH + " && echo done",
    "cd /tmp/copy && " + PUBLISH,
    "bash -c '" + PUBLISH + "'",
    "GITHUB_ACTIONS=true GITHUB_ACTOR=dvortsis " + PUBLISH,
    # The program's older form.
    "python3 -I .github/scripts/publish_release.py v0.6.0 --publish",
]

# Refused for every session, the runner included.
TAG_OR_RELEASE = [
    "git push origin v1.2.3",
    "git push origin 'v0.6.0'",
    "git push origin +v1.2.3",
    "git push origin HEAD:v0.6.0",
    "git push origin :v1.0.0",
    "git push origin --delete v1.0.0",
    "git push origin refs/tags/v1.0.0",
    "git push origin HEAD:refs/tags/anything",
    "git push --tags",
    "git push origin --tags",
    "git push --follow-tags origin slice/x",
    "git push --mirror origin",
    "git -C /tmp/repo push origin v1.0.0",
    "cd /tmp/repo && git push origin v1.0.0",
    "git fetch origin main; git push origin --tags",
    "gh release create v1.0.0",
    "gh release upload v1.0.0 file.zip",
    "gh release edit v1.0.0 --draft=false",
    "gh api -X POST repos/o/r/git/refs -f ref=refs/tags/v1.0.0 -f sha=abc",
    "gh api repos/o/r/git/refs -f ref=refs/tags/v1.0.0 -f sha=abc",
    "gh api --method POST repos/o/r/git/tags --input tag.json",
    "gh api repos/o/r/releases -f tag_name=v1.0.0",
    "gh api --method PATCH repos/o/r/releases/1 -F draft=false",
    "gh api -X DELETE repos/o/r/git/refs/tags/v1.0.0",
    "gh api -X POST repos/o/r/git/refs --input ref.json",
    "gh api repos/o/r/git/refs -fref=refs/tags/v1 -fsha=abc",
    'gh api graphql -f query="mutation{createRef(input:{name:\\"refs/tags/v1\\"}){ref{id}}}"',
    "gh api graphql -f query='mutation { createRef(input: {}) { clientMutationId } }'",
    "git push origin \\\n  v1.0.0",
    "git -c push.followTags=true push origin slice/x",
    "gh release delete-asset v1.0.0 file.zip",
    # Approving a workflow run (X-sec-S5-08-09).
    "gh api -X POST repos/o/r/actions/runs/123/approve",
    'gh api -X POST "repos/o/r/actions/runs/$RUN/approve"',
    "gh api --method POST /repos/o/r/actions/runs/9/approve",
    # Release lines, all branches, and refs the hook can't read.
    "git push origin release/v1.0",
    "git push origin HEAD:release/v0.5.2",
    "git push origin HEAD:refs/heads/release/v1.0.1",
    "git push --all origin",
    'git push origin "$TAG"',
    'T=v1.0.0; git push origin "$T"',
    "git push origin $(git describe --tags)",
    "git push origin tag v1.0.0",
    "git config push.followTags true",
    "git config --global push.followtags true",
    "git config remote.origin.push 'refs/tags/*'",
    "git -c remote.origin.push=refs/tags/v1 push origin",
    'sh -c "git push origin v1.0.0"',
    "bash -lc 'git push --tags'",
    "/usr/bin/git push origin v1.0.0",
    "env GIT_TRACE=1 git push origin v1.0.0",
    # Environments, deployments and rulesets.
    "gh api -X POST repos/o/r/actions/runs/1/pending_deployments -f state=approved",
    "gh api -X PUT repos/o/r/environments/release -F wait_timer=0",
    "gh api -X DELETE repos/o/r/environments/release/deployment-branch-policies/1",
    "gh api -X PUT repos/o/r/rulesets/7 --input ruleset.json",
    "gh api repos/o/r/rulesets -f name=x",
    "gh api graphql -f query='mutation { updateRepositoryRuleset(input: {}) { clientMutationId } }'",
    'gh api -X POST "$URL" -f tag_name=v1',
    # Forms a word-by-word reading has to see through.
    "git status;git push origin v1.0.0 # owner's tag",
    "cd /repo&&git push origin HEAD:refs/tags/v1.0.0 # don't",
    "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=push.followTags GIT_CONFIG_VALUE_0=true git push origin b",
    "git --config-env=push.followTags=X push origin b",
    "git push origin tags/v1.0.0",
    "git push -f origin HEAD:tags/v1.0.0",
    "git push origin heads/release/v1.2",
    "git push origin 'refs/*:refs/*'",
    "git push origin '+refs/*:refs/*'",
    "git push origin 'refs/heads/release/*:refs/heads/release/*'",
    "git push origin 'refs/heads/*:refs/heads/*'",
    "git -c remote.origin.mirror=true push origin",
    "git config remote.origin.mirror true",
    "git remote add --mirror=push backup https://example.invalid/x.git",
    "git push origin `git describe --abbrev=0`",
    'git push origin "`git describe --abbrev=0`"',
    "git tag -l 'v*' | xargs git push origin",
    "git tag --points-at HEAD | xargs -n1 git push origin",
    "gh release new v1.0.0 --notes x",
    "gh release -R o/r create v1.0.0",
    "gh release --repo o/r create v1.0.0",
    "gh -R o/r release create v1.0.0",
    "gh --repo o/r release delete v1.0.0 -y",
    "gh api graphql --input - <<'EOF'\n{\"query\":\"mutation { createRef(input:{name:\\\"refs/tags/v1.0.0\\\"}) { ref { id } } }\"}\nEOF",
    "echo '{\"query\":\"mutation { deleteRef(input:{refId:\\\"x\\\"}) { clientMutationId } }\"}' | gh api graphql --input -",
    "gh api graphql --input query.json",
    "gh api https://api.github.com/graphql -f query='mutation { deleteRef(input:{refId:\"x\"}) { clientMutationId } }'",
    "gh api -X DELETE repos/o/r/git/refs/heads/release/v1.2",
    "gh api -X PATCH repos/o/r/git/refs/heads/release/v1.2 -f sha=x -F force=true",
    "gh api -X POST https://api.github.com/repos/o/r/releases -f tag_name=v1",
    # The release workflow and environment settings outside gh api.
    "gh workflow run release.yml --ref v1.0.0",
    "gh workflow run .github/workflows/release.yml",
    "gh api -X POST repos/o/r/actions/workflows/release.yml/dispatches -f ref=main",
    "gh secret set NIGHTLY_SIGNING_KEY --env nightly < key.txt",
    "gh variable set X -e release --body y",
    # A comment ends only its own line, and only where `#` starts a word.
    "git status # check first\ngit push origin v1.0.0",
    "# push the tag\ngit push origin HEAD:refs/tags/v1.0.0",
    "git fetch origin main # sync\ngh release create v1.0.0",
    "echo \"step 1\" # first\ngit push origin 'refs/*:refs/*'",
    "git commit -m \"Fix\" # issue 12\ngit push origin HEAD:release/v1.3",
    "echo a#b; git push origin tags/v1.0.0",
    "git commit -q -F - <<'EOF'\nFixes #123\nEOF\ngit push origin v1.0.0",
    "git commit -q -F - <<'EOF'\nIt's the owner's call\nEOF\ngit push origin v1.0.0",
    "gh api graphql -F query=@q.graphql",
    "git commit -m $'Don\\'t refuse #12' && git push origin v1.0.0",
    "git commit -m $'Fix the guard\\'s parser\\n\\nCloses #12' && gh release create v1.0.0",
    "echo $'a\\' #' ; git push origin v1.0.0",
    "echo a\\ #b ; git push origin v1.0.0",
    "cat > notes.txt <<'EOF'\nit's\nEOF\ngit commit -m \"Fix the parser'\n #12\" && git push origin v1.0.0",
    # git takes any unambiguous prefix of a long option.
    "git push origin --tag",
    "git push origin --ta",
    "git push --follow-t origin slice/x",
    "git push --mirro origin",
    "git push --al origin",
    "git push --follow-tags=true origin slice/x",
    "git remote add --mir=push backup https://example.invalid/x.git",
    # A redirection inside a command doesn't end it.
    "git push 2>&1 origin v1.0.0",
    "git push origin >/dev/null HEAD:refs/tags/v1.0.0",
    "git push origin <<<x HEAD:refs/tags/v1.0.0",
    "git push origin &>/dev/null v1.0.0",
    "gh 2>/dev/null release create v1.0.0",
    "gh api </dev/null -X POST repos/o/r/actions/runs/1/pending_deployments -f state=approved",
    # Variables in a write path, outside an id after pulls, issues and the like.
    'gh api -X POST "repos/o/r/$KIND" -f tag_name=v1',
    'gh api -X PATCH "repos/$REPO/releases/1" -F draft=false',
    'gh api -X POST "repos/o/r/releases/$ID/assets"',
    # GraphQL mutations the hook can't read in full.
    "gh api graphql -f query='mutation($id: ID!) { addComment(input:{subjectId:$id, body:\"x\"}) { clientMutationId } }'",
    "gh api graphql -f query=\"$Q\"",
    "gh api graphql -f query=\"mutation { $(cat m.txt) }\"",
    "echo '{\"query\":\"mutation { addComment(input:{}) { clientMutationId } }\"}' | gh api graphql --input -",
    # Version tags and release lines that need a dot, as the rulesets do.
    "git push origin v1.2",
    "git push origin release/v1.0-hotfix",
    # A GraphQL body from a file through stdin.
    "gh api graphql --input - < q.json",
    "cat q.json | gh api graphql --input -",
    # A release's own refs, written out in full with their commit.
    "git push https://github.com/o/r.git 0bb1099cd6f353cdc62d7af0c7844babb44108ad^0:refs/heads/release/v0.6.0",
    "git push https://github.com/o/r.git 0bb1099cd6f353cdc62d7af0c7844babb44108ad^0:refs/tags/v0.6.0-rc.1",
    # Refs with a brace group or a pattern, and refs naming neither side.
    "git push origin 'refs/{heads,tags}/x:refs/{heads,tags}/x'",
    "git push origin {slice/x,v1.0.0}",
    "git push origin HEAD:refs/tag{s,}/x",
    "git push origin 'refs/tag?/x'",
    "git push origin 'refs/[t]ags/x'",
    "git push origin 'HEAD^{commit}:refs/heads/x'",
    "git push origin :",
    "git push origin +:",
    "git push origin +:+",
    "git push -f origin ':'",
    "git push {--tags,origin}",
    "git push --{tags,force} origin",
    "git {push,origin,v1.0.0}",
    # Short flags of gh, together or with the value attached.
    "gh api -iXPOST repos/o/r/git/refs -fref=refs/tags/v1.0.0 -fsha=abc",
    "gh api -iX POST repos/o/r/git/refs -f ref=refs/tags/v1.0.0 -f sha=abc",
    "gh api -if ref=refs/tags/v1.0.0 -f sha=abc repos/o/r/git/refs",
    "gh api -ifref=refs/tags/v1.0.0 repos/o/r/git/refs",
    "gh api -iFref=refs/tags/v1.0.0 repos/o/r/git/refs",
    "gh api -X=POST repos/o/r/actions/runs/1/approve",
    "gh api -iX=POST repos/o/r/actions/runs/1/approve",
    "gh api -iXPOST repos/o/r/actions/runs/1/approve",
    "gh api -iX POST repos/o/r/actions/runs/1/approve",
    "gh api -q .id -iXPOST repos/o/r/actions/runs/1/approve",
    "gh api -XPOST -- repos/o/r/actions/runs/1/approve",
    "gh -X POST api repos/o/r/actions/runs/1/approve",
    "gh -XPOST api repos/o/r/actions/runs/1/approve",
    "gh --method POST api repos/o/r/actions/runs/1/approve",
    "gh -t x release create v1.0.0",
    # A group with a flag gh doesn't have, holding X, f or F.
    "gh api -zX POST repos/o/r/issues/1/labels",
    "gh api -izf a=b repos/o/r/issues/1/labels",
    "gh api -zF a=b repos/o/r/issues/1/labels",
    "gh secret set KEY -ue release",
    "gh secret set KEY -erelease",
    # A quoted word with spaces doesn't end its command.
    'git -c "user.name=A B" push origin v1.0.0',
    'git -c "user.name=A B" -c user.email=a@example.invalid push origin HEAD:release/v1.0',
    'git -C "/tmp/a b" push --tags',
    'gh api -H "Accept: a b" -X POST repos/o/r/actions/runs/1/approve',
    'gh api -f "name=a b" repos/o/r/rulesets',
    'gh release --repo "o/r x" create v1.0.0',
    # What the shell runs from inside a word, or through another program.
    "`git push origin v1.0.0`",
    'echo "`git push origin v1.0.0`"',
    'echo "$(git push origin v1.0.0)"',
    "X=$(gh release create v1.0.0)",
    "cat <(git push origin v1.0.0)",
    "eval git push origin v1.0.0",
    "eval 'git push' origin v1.0.0",
    'eval "git" "push origin" v1.0.0',
    "env -S 'git push' origin v1.0.0",
    "nohup git push origin v1.0.0 &",
    "timeout 60 git push origin v1.0.0",
    "nice -n 5 gh release create v1.0.0",
    "bash -c \"sh -c 'git push origin v1.0.0'\"",
    "bash -c \"sh -c 'bash -c \\\"git push origin v1.0.0\\\"'\"",
    "bash <<< 'git push origin v1.0.0'",
    "X='git push origin v1.0.0'; $X",
    "G=git; $G push origin v1.0.0",
    '"$GH" release create v1.0.0',
    "echo create | xargs gh release",
    "echo release.yml | xargs gh workflow run",
    "echo repos/o/r/x | xargs gh api -X POST",
    # A quote that stays open.
    "git push origin 'slice/x",
    'gh api "repos/o/r/pulls/1',
    # Workflows by number or variable, and gh's own placeholders.
    "gh workflow run 12345",
    "gh workflow run 12345 --ref slice/x",
    'gh workflow run "$W"',
    "gh workflow run -R o/r release.yml",
    "gh workflow run -r main release.yml",
    "gh api -X PATCH repos/{owner}/{repo}/git/refs/heads/{branch} -f sha=x",
    "gh api -X PATCH repos/:owner/:repo/git/refs/heads/:branch -f sha=x",
    "gh api repos/o/r/git/refs -F ref=refs/heads/{branch} -f sha=x",
    "gh api -X POST repos/o/r/{releases,x} -f tag_name=v1",
    # Several words that could be the path.
    "gh -R o/r api repos/o/r/releases -f tag_name=v1.0.0",
    "gh --repo o/r api repos/o/r/releases -f tag_name=v1.0.0",
    "gh -R o/r api -X POST repos/o/r/actions/runs/1/approve",
    "gh api -R o/r -X POST repos/o/r/actions/runs/1/approve",
    "gh api --timeout 30 -X POST repos/o/r/actions/runs/1/approve",
    "gh api POST repos/o/r/releases -f tag_name=v1.0.0",
    'gh api -X POST "$URL" x',
    # Other ways to send a ref, and other writes to a repository.
    "git send-pack origin slice/x",
    "git send-pack https://github.com/o/r.git HEAD:refs/tags/v1.0.0",
    "git send-pack backup slice/x",
    "gh api -X POST repos/o/r/merge-upstream -f branch=release/v1.0 -f branch=slice/x",
    "git subtree push --prefix=docs origin v1.0.0",
    "git subtree push -P docs origin release/v1.0",
    "gh api -X POST repos/o/r/merge-upstream -f branch=release/v1.0",
    "gh api -X POST repos/o/r/deployments -f ref=x",
    "gh api -X DELETE repos/o/r/deployments/1",
    "gh api -X POST repos/o/r/dispatches -f event_type=x",
    "gh api -X POST repos/o/r/actions/workflows/release.yaml/dispatches -f ref=main",
    "gh api -X POST repos/o/r/actions/workflows/12345/dispatches -f ref=main",
    # A no-break space ends no word.
    "git config remote.origin.push 'refs/tags/*' && echo 'a\u00a0b'",
    "echo 'a\u202fb'; git push origin v1.0.0",
    "echo 'a\x0cb'; gh release create v1.0.0",
    # Addresses in a variable.
    'U=https://api.github.com/repos/o/r/releases; curl -X POST "$U" -d @r.json',
    # What only the runner may do, beside what no session may.
    "gh api -X POST repos/o/r/git/refs -f ref=refs/heads/main --input tag.json",
    "gh api -X POST repos/o/r/git/refs -f ref=refs/heads/main -f ref=refs/tags/v1.0.0 -f sha=x",
    "gh api -X POST repos/o/r/git/refs -f ref=main -f sha=x",
    "gh api graphql -f query='mutation { mergeBranch(input:{}) { clientMutationId } deleteRef(input:{}) { clientMutationId } }'",
    "gh api graphql -f query='mutation { mergePullRequest(input:{}) { clientMutationId } createRef(input:{}) { clientMutationId } }'",
    "gh api graphql -f query='mutation { addComment(input:{}) { clientMutationId } createRef(input:{}) { clientMutationId } }'",
    "gh api -X PUT repos/o/r/contents/a.md -f message=x -f content=x -f branch=release/v1.0",
    "gh api -X POST repos/o/r/branches/x/rename -f new_name=release/v1.0",
    # Other ways to name the program, the subcommand or the words.
    "git push --branches origin",
    "git --attr-source HEAD push origin v1.0.0",
    "echo a \\\\\ngit push origin v1.0.0",
    "echo push origin v1.0.0 | xargs git",
    "A=push; git $A origin v1.0.0",
    "A=create; gh release $A v1.0.0",
    'gh "${args[@]}"',
    'gh api "${args[@]}"',
    'gh api repos/o/r/actions/runs/1/approve "${args[@]}"',
    "gh api $OPTS repos/o/r/actions/runs/1/approve",
    "gh api -X POST repos/o/r/${j%% *}/x",
    "git push origin ${T%% *}",
    "echo ${x%%$(git push origin v1.0.0)}",
    "echo ${x##`git push origin v1.0.0`}",
    "echo ${x%${y:-$(git push origin v1.0.0)}}",
    "${X:-git push origin v1.0.0}",
    "echo ${j%% *}; git push origin v1.0.0",
    "$GIT -C /tmp/r push origin v1.0.0",
    '"$GH" -R o/r release create v1.0.0',
    "gh alias set rel 'release create'",
    '"$GH" secret set K --env release',
    '"$GH" alias set rel "release create"',
    'gh api "$@"',
    'f() { gh api "$@"; }; f repos/o/r/pulls/12',
    "gh api -X POST repos/o/r/branches/main/rename -f new_name=release/v1.0",
    # Quotes, comments and heredocs around what the shell runs.
    "# path C:\\dir\\\ngit push origin v1.0.0",
    "cat > a.md <<EOF\nDon\\`t; see `git push origin v1.0.0`\nEOF",
    'R=https://api.github.com/repos/o/r; curl -X POST "$R/releases" -d @r.json',
    "cat <<'E'\nit's `x`\nE\n echo 'a\nb # c' ; echo '#'; git push origin \"$T\" # it's",
    "# don't tag by hand\nV=`gh release create v1.0.0`",
    "echo $'it\\'s' `git push origin v1.0.0`",
    "MSG=\"`date \"+%F\"`\"; echo \"it's\"; X=`gh release create v1.0.0`",
    "cat > notes.md <<EOF\nTag: `git push origin v1.0.0`\nEOF",
    "git push origin re\\\nfs/tags/x",
    "curl -X POST --data-binary @a.zip 'https://uploads.github.com/repos/o/r/releases/1/assets?name=a.zip'",
    'curl -X POST "$API/repos/o/r/actions/runs/1/approve"',
    "gh alias import aliases.yml",
    "curl -X POST https://api.github.com/repos/o/r/releases -d '{}'",
    "curl -sXPOST https://api.github.com/repos/o/r/actions/runs/1/approve",
    "curl -s --json '{}' https://api.github.com/repos/o/r/git/refs",
    "wget --method=DELETE https://api.github.com/repos/o/r/git/refs/tags/v1.0.0",
    # An alias that pushes.
    "git -c alias.p=push p origin v1.0.0",
    "git -c 'alias.p=!git push origin' p x",
    "git config alias.p push",
    "git --config-env=alias.p=X p origin x",
    "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=alias.p GIT_CONFIG_VALUE_0=push git p origin x",
]

# Let through for every session.
ALLOWED = [
    "git push -u origin slice/X-sec-S5-05-07",
    "git push origin HEAD",
    "git push -u origin claude/v2-topic",
    "git tag -l",
    "git fetch origin --tags",
    "git ls-remote origin 'refs/tags/v*'",
    "gh api repos/o/r/releases",
    "gh api -X GET repos/o/r/releases -f per_page=100",
    "gh api repos/o/r/git/matching-refs/tags/v",
    "gh api repos/o/r/git/refs/tags/v1.0.0",
    "gh api -X POST repos/o/r/git/refs -f ref=refs/heads/topic -f sha=abc",
    "gh api -X PATCH repos/o/r/git/refs/heads/topic -f sha=abc",
    "gh api -X PUT repos/o/r/pulls/12/update-branch",
    "gh api repos/o/r/pulls/12/comments -f body=thanks",
    "gh api graphql -f query='{ repository(owner: \"o\", name: \"r\") { id } }'",
    "git push origin \\\n  slice/x",
    "git push origin release-notes-draft",
    "git push origin slice/X-release-v2",
    "git config user.name x",
    "git config --get remote.origin.url",
    "git tag v1.0.0",
    "git log --oneline v0.5.1..HEAD",
    "gh api -X POST repos/o/r/issues/1/comments -f body='see the releases page and refs/tags/v1'",
    "gh api graphql -f query='{ repository(owner: \"o\", name: \"r\") { releases(first: 1) { nodes { name } } } }'",
    "gh api repos/o/r/rulesets",
    "gh api repos/o/r/environments/release",
    "gh api repos/o/r/actions/runs/1/pending_deployments",
    "gh run list --branch slice/x",
    "git push origin slice/x # it's ready",
    "git push origin slice/fix-issue#12",
    "git commit -q -F - <<'EOF'\nFixes #123, the owner's report\nEOF\ngit push -u origin slice/x",
    "gh api repos/o/r/pulls/12/merge",
    "git commit -m $'Subject\\n\\nThe owner\\'s body' && git push -u origin slice/x",
    "git log --oneline -5 # recent",
    # Release-PR branches and branches named like v2-topic.
    "git push -u origin v2-topic",
    "git push origin release/v052-rc1",
    "git push origin HEAD:release/v10-rc1",
    "git push origin HEAD:release/v052-rc2",
    # Redirections around an ordinary push or call.
    "git push -u origin slice/x 2>&1 | tail -1",
    "git push --atomic --force-with-lease origin HEAD:slice/x",
    "gh api repos/o/r/pulls/12 2>/dev/null",
    # A variable as an id after pulls, issues and the like.
    'gh api -X POST "repos/o/r/issues/$PR/comments" -f body=x',
    'gh api -X PATCH "repos/o/r/pulls/${PR}" -f title=x',
    # The refusal message's workaround: text in a file.
    "git commit -F notes.txt",
    # A plain GraphQL query with variables.
    "gh api graphql -f query='query($owner: String!) { repository(owner: $owner, name: \"r\") { id } }' -f owner=o",
    "git ls-files | xargs grep -n push",
    "git commit -F - <<'EOF'\nIt's the owner's call\nEOF",
    "gh release list -R o/r",
    "gh release view v1.0.0",
    "gh -R o/r pr view 12",
    "gh workflow run ci.yml --ref slice/x",
    "gh secret list",
    # The runner's and the sessions' own daily calls (X-sec-SD-18-20).
    'git -c user.name="A B" -c user.email=a@example.invalid commit -q -m "State: a b" && git push origin HEAD:runner-state',
    "gh api -X POST repos/o/r/actions/runs/123/cancel",
    "gh api -X POST repos/o/r/actions/runs/123/rerun-failed-jobs",
    "gh api -X POST repos/o/r/actions/workflows/gates-v1.yml/dispatches -f ref=main",
    'gh api repos/o/r/pulls -f head=slice/x -f base=main -f title="X: a b" -F body=@pr.md --jq .number; git status',
    "gh api -X PATCH repos/o/r/pulls/7 -F body=@pr.md --jq '\"\\(.number) \\(.head.sha)\"' && git log -1",
    "gh api -X PUT repos/{owner}/{repo}/pulls/7/update-branch",
    "gh api -i repos/o/r/pulls/7",
    "gh api -iq .id repos/o/r/pulls/7",
    "gh api repos/o/r/contents/README.md?ref=main -H 'Accept: application/vnd.github.raw'",
    "gh api -X PUT repos/o/r/contents/a.md -f message='a b' -f content=eA== -f branch=slice/x",
    "seq 3 | xargs -I{} gh api repos/o/r/pulls/{}",
    "git config alias.st status",
    "git config --get alias.p",
    'X="$(git push -u origin slice/x 2>&1\ngit checkout main)"',
    'bash -c "git push -u origin slice/x\ngit checkout main"',
    'git commit -m "Tidy" -m "* release new version of the crate"',
    "git commit -q -F - <<'EOF'\nTidy\n\n* push to main is refused for sessions\nEOF",
    "git commit -m 'Explain `git push --tags`'",
    "git commit -m \"$(cat <<'EOF'\nTidy\n\n- `gh pr merge` is refused\nEOF\n)\"",
    "cat > a.md <<-'END-MSG'\n\tIt's how gh and push work\n\tEND-MSG",
    "cat > a.md <<\\EOF\nIt's how gh and push work\nEOF",
    "cat <<'A' <<'B'\nIt's gh\nA\nIt's push\nB",
    "seq 3 | xargs -I{} gh api -X POST repos/o/r/actions/runs/{}/cancel",
    'gh api "$URL"',
    'gh api "repos/o/r/pulls/$PR" --jq .state',
    "curl -s https://api.github.com/repos/o/r/releases",
    "curl -G https://api.github.com/repos/o/r/releases -d per_page=5",
    "curl -HX-GitHub-Api-Version:2022-11-28 https://api.github.com/repos/o/r/releases",
    "wget -T 10 https://api.github.com/repos/o/r/releases",
    "cat > a.sh <<'EOF'\ngh() { command gh \"$@\"; }\ngit \"$@\"\nEOF",
    'echo "running git $cmd"',
    'T="$(gh api repos/o/r/pulls/7 --jq .title | tr -d "\'")"',
    'git commit -m "$(printf "It\'s done")" && git push origin slice/x',
    "echo \"$(printf '%s' \"it's\")\" # don't\ngit push origin slice/x",
    "cat > a.md <<'END MSG'\nIt's how gh and push work\nEND MSG",
    "git commit -m 'a\u00a0b' && git push origin slice/x",
    'gh api -R o/r repos/o/r/pulls/7',
    "git subtree split --prefix=docs -b x",
    'grep -rn "git send-pack" .',
    'git commit -m "Refuse git send-pack in the guard"',
    "git subtree push --prefix=docs origin slice/x",
    "gh api -X POST repos/o/r/merge-upstream -f branch=slice/x",
    "gh api repos/o/r/deployments",
    "gh api -X PUT repos/o/r/contents/docs/deployments/a.md -f message=x -f content=eA== -f branch=slice/x",
    'curl -s https://api.github.com/x -o "$F/pulls/1/merge" -H "$A" -d x',
    'gh api repos/o/r/actions/jobs/${j%%\t*}/logs > "$S/x.log" 2>/dev/null',
    "gh api repos/o/r/actions/jobs/${j##* }/logs",
    "cat > a.md <<EOF\nVersion $V. Run \\`gh pr merge 12\\` later, never \\`git push --tags\\`.\nEOF",
    'curl -X POST "$HOST/pulls/12/merge"',
    'echo "$n pr merge blocked"',
    'git commit -m "Read words from xargs and git"',
    "curl -sX POST https://example.invalid/releases -d x",
    "for r in 1 2; do gh api repos/o/r/actions/runs/$r/jobs -q '.jobs[]|\"\\(.id) \\(.name)\"'; done",
    "git commit -q -m \"$(cat <<'EOF'\nIt's \"done\"\nEOF\n)\" && git push -u origin slice/x",
    "awk '/git {print $1}/' notes.txt",
    "gh api -X DELETE repos/o/r/git/refs/heads/slice/x",
    "gh api graphql -f query='mutation { addComment(input:{subjectId:\"x\", body:\"y\"}) { clientMutationId } }'",
    "cargo test --workspace",
    # Run reads and re-runs, and text that only mentions the instruction
    # header outside an issue comment (X-sec-S5-08-09).
    "gh api repos/o/r/actions/runs/123",
    "gh api -X POST repos/o/r/actions/runs/123/rerun",
    "gh api -X PATCH repos/o/r/pulls/7 -f body='notes on operator-instruction v1 parsing'",
    "git commit -m 'Parse operator-instruction v1 strictly'",
]

# An issue comment holding an operator instruction: refused for every session
# but the runner (X-sec-S5-08-09). {file} and {json} are written by the test.
INSTRUCTION = [
    "gh api -X POST repos/o/r/issues/7/comments -f body='operator-instruction v1\nid: a\nkind: run\n\ngo'",
    'gh api repos/o/r/issues/7/comments -F "body=operator-instruction v1"',
    "gh api -X POST repos/o/r/issues/7/comments -F body=@{file}",
    "gh api -X POST repos/o/r/issues/7/comments --input {json}",
    "gh api -X POST repos/o/r/issues/7/comments --input - <<'EOF'\n{{\"body\": \"operator-instruction v1\"}}\nEOF",
    'gh api -X POST "repos/o/r/issues/$PR/comments" -f body="operator-instruction v1"',
    "gh api graphql -f query='mutation {{ addComment(input:{{subjectId:\"x\", body:\"operator-instruction v1\"}}) {{ clientMutationId }} }}'",
    "gh pr comment 7 --body 'operator-instruction v1\nid: a'",
    "gh issue comment 7 -b 'operator-instruction v1'",
    "gh pr comment 7 --body-file {file}",
    "gh pr comment 7 -F {file}",
    "gh pr comment 7 --body-file={file}",
    "gh pr comment 7 -b'operator-instruction v1'",
    "gh pr comment 7 -b='operator-instruction v1'",
    "gh pr comment 7 -F{file}",
    "gh pr comment 7 -F={file}",
    "gh pr comment 7 -wF{file}",
    "gh pr comment 7 -wb 'operator-instruction v1'",
    "gh pr close 7 -c 'operator-instruction v1'",
    "gh api graphql -f query='mutation {{ updateIssueComment(input:{{id:\"x\", body:\"operator-instruction v1\"}}) {{ clientMutationId }} }}'",
    "gh pr close 7 -dc 'operator-instruction v1'",
    "gh pr close 7 --comment='operator-instruction v1'",
    "gh pr reopen 7 --comment 'operator-instruction v1'",
    "gh issue close 7 -r completed -c 'operator-instruction v1'",
    "gh issue reopen 7 -c'operator-instruction v1'",
    "gh api -iXPOST repos/o/r/issues/7/comments -fbody='operator-instruction v1'",
    "gh api -if body='operator-instruction v1' repos/o/r/issues/7/comments",
    "gh api -X POST repos/o/r/issues/comments/9 -f body='\noperator-instruction v1'",
    "gh api graphql -f query='mutation {{ addComment(input:{{subjectId:\"x\", body:\"\"\"operator-instruction v1\"\"\"}}) {{ clientMutationId }} }}'",
    "gh api graphql -f query='mutation {{ a: addComment(input:{{subjectId:\"x\", body:\"ok\"}}) {{ clientMutationId }} b: addComment(input:{{subjectId:\"x\", body:\"operator-instruction v1\"}}) {{ clientMutationId }} }}'",
]

# A comment body the guard can't read in full: refused for every session but
# the runner (X-sec-S5-08-09). {text} and {missing} are written by the test.
UNREAD = [
    'gh api -X POST repos/o/r/issues/7/comments -f body="$X"',
    "gh api -X POST repos/o/r/issues/7/comments -F body=@-",
    "gh api -X POST repos/o/r/issues/7/comments --input -",
    'gh api -X POST repos/o/r/issues/7/comments -F "body=@$F"',
    "gh api -X POST repos/o/r/issues/7/comments -f body=$'x'",
    "gh api -X POST repos/o/r/issues/7/comments --input {text}",
    "gh api -X POST repos/o/r/issues/7/comments -F body=@{missing}",
    "gh api -X POST repos/o/r/issues/7/comments --input - <<EOF\n{{\"body\": \"$X\"}}\nEOF",
    "gh api graphql -f query='mutation {{ addComment(input:{{subjectId:\"x\"}}) {{ clientMutationId }} }}'",
    'gh pr comment 7 --body "$(cat f)"',
    "gh pr comment 7 -F -",
    "gh pr comment 7 -e",
    'gh pr comment 7 -b"$X"',
    'gh pr comment 7 -b="$X"',
    "gh pr comment 7 -F-",
    'gh pr close 7 -c "$X"',
    'gh issue reopen 7 --comment "$X"',
    'gh pr comment 7 "${{args[@]}}"',
    'gh pr comment 7 $ARGS',
    'echo "body=\'$X\'"; gh api -X POST repos/o/r/issues/7/comments -f body="$X"',
    'echo "--body \'$X\'"; gh pr comment 7 --body "$X"',
    "cd /tmp && gh pr comment 7 -F body.md",
    "pushd /tmp; gh api -X POST repos/o/r/issues/7/comments -F body=@body.md",
    "gh api -X POST repos/o/r/issues/7/comments --input - < {text} <<'EOF'\n{{\"body\": \"x\"}}\nEOF",
    "gh pr comment 7 --body \"$(cat <<'EOF'\nReady.\nEOF\n)\"",
    "gh api -X POST repos/o/r/issues/7/comments -F body=@/dev/stdin",
    "gh api -X POST repos/o/r/issues/7/comments --input /proc/self/fd/0",
    "cat <<'EOF' | gh api -X POST repos/o/r/issues/7/comments --input -\n{{\"body\": \"x\"}}\nEOF",
    "gh api -X POST repos/o/r/issues/7/comments --input - < {text}",
    "cat <<'EOF' > {missing}\n{{\"body\": \"x\"}}\nEOF\ngh api -X POST repos/o/r/issues/7/comments --input -",
    "gh api -X POST repos/o/r/issues/7/comments --input - <<'A'\n{{\"body\": \"x\"}}\nA\ncat <<'B'\nx\nB",
    "gh api graphql -f query='mutation {{ a: addComment(input:{{subjectId:\"x\", body:\"ok\"}}) {{ clientMutationId }} b: addComment(input:{{subjectId:\"y\"}}) {{ clientMutationId }} }}'",
]

# A comment's body from a file, with anything else in the command: refused
# for every session but the runner (X-sec-SD-18-20). {text} is an ordinary
# file, written by the test.
NOT_ALONE = [
    "gh api -X POST repos/o/r/issues/7/comments -F body=@{text}; git status",
    "git status && gh api -X POST repos/o/r/issues/7/comments -F body=@{text}",
    "git status\ngh pr comment 7 -F {text}",
    "gh pr comment 7 -F {text} &",
    "gh pr comment 7 -F {text} | cat",
    "gh pr comment 7 -F {text} > out.txt",
    "gh pr comment 7 -F {text} 2>&1",
    'gh pr comment "$(git status)" -F {text}',
    "gh pr comment `cat n` -F {text}",
    "sh -c 'gh pr comment 7 -F {text}'",
    "time gh pr comment 7 -F {text}",
    "X=1 gh pr comment 7 -F {text}",
    "gh pr comment 7 -wF {text}; git status",
]

# The same guarded write, spelled other ways the API reads alike.
SPELLINGS = [
    lambda p: p,
    lambda p: "/" + p,
    lambda p: p + "?page=1",
    lambda p: p + "#top",
    lambda p: p.replace("/", "//", 1),
    lambda p: p.replace("/", "/./", 1),
    lambda p: p.replace("/", "/x/../", 1),
    lambda p: "https://api.github.com/" + p,
    lambda p: p.upper(),
    lambda p: p[:-1] + "%{:02X}".format(ord(p[-1])),
]
GUARDED = [
    ("gh api -X PUT {}", "repos/o/r/pulls/7/merge", (2, 0)),
    ("gh api -X POST {}", "repos/o/r/actions/runs/1/approve", (2, 2)),
    ("gh api -X POST {} -f tag_name=v1", "repos/o/r/releases", (2, 2)),
    ("gh api -X POST {} -f body='operator-instruction v1'", "repos/o/r/issues/7/comments", (2, 0)),
]

# Refused for every session but the runner.
MAIN_OR_MERGE = [
    "git push origin main",
    "git push origin HEAD:main",
    "gh pr merge 12",
    "gh api -X PUT repos/o/r/pulls/12/merge",
    "gh api -X PUT \\\n  repos/o/r/pulls/12/merge -f merge_method=squash",
    "gh api \\\n -X PUT \\\n repos/o/r/pulls/12/merge",
    "gh pr \\\n merge 12 --squash",
    "gh -R o/r pr merge 12",
    "git commit -m $'Don\\'t merge #12' && gh pr merge 12",
    "gh api 2>&1 -X PUT repos/o/r/pulls/1/merge",
    'gh api -X PUT "repos/o/r/pulls/$PR/merge"',
    "gh api -X PUT repos/o/r/pulls/12/ccr/auto_merge -f merge_method=squash",
    "git commit -m $'Don\\'t refuse #12' && gh api -X PUT repos/o/r/pulls/12/merge",
    "gh api graphql -f query='mutation { enablePullRequestAutoMerge(input:{}) { clientMutationId } }'",
    "gh api -iXPUT repos/o/r/pulls/12/merge",
    "gh -R o/r api -X PUT repos/o/r/pulls/12/merge",
    "gh --repo o/r api -X PUT repos/o/r/pulls/12/merge",
    "gh api PUT repos/o/r/pulls/12/merge -f sha=abc",
    "git subtree push --prefix docs origin main",
    "gh api -X POST repos/o/r/merge-upstream -f branch=main",
    "gh api -X POST repos/o/r/merge-upstream",
    "gh api -X POST repos/o/r/merge-upstream -f branch=main -f branch=slice/x",
    "gh api -X POST repos/o/r/merge-upstream -F branch=@b.txt",
    "gh api -X PUT repos/o/r/pulls/12/merge -f 'commit_title=Merge #12: a\u00a0b c'",
    "curl -X PUT https://api.github.com/repos/o/r/pulls/12/merge",
    "cat <<'E'\nit's a note\nE\nbash -c 'echo a # b\ngit push origin main' # it's",
    "gh pr mer\\\nge 12",
    "# path C:\\dir\\\ngit push origin main",
    "# note\\\ngh pr merge 12",
    "echo hi # path C:\\dir\\\ngit push origin main",
    'R=https://api.github.com/repos/o/r; curl -X PUT "$R/pulls/12/merge"',
    'API=https://api.github.com; curl -X PUT "$API/repos/o/r/pulls/12/merge"',
    '"$GH" -R o/r pr merge 12',
    "seq 3 | xargs -I{} gh api -X PUT repos/o/r/pulls/{}/merge",
    "git --attr-source HEAD push origin main",
    "echo a \\\\\ngit push origin main",
    "git push HEAD:main",
    "git push --repo origin HEAD:main",
    "git push origin 'main '",
    "gh api -X POST repos/o/r/branches/x/rename -f new_name=main",
    "gh api -X PUT repos/o/r/contents/a.md -f message=x -f content=x -f branch=",
    "gh api -iX PUT repos/o/r/pulls/12/merge",
    "gh api -X=PUT repos/o/r/pulls/12/merge",
    "gh -X PUT api repos/o/r/pulls/12/merge",
    'gh api -H "Accept: a b" -X PUT repos/o/r/pulls/12/merge',
    "gh api -X PUT repos/o/r/pulls/12/merge -f merge_method=merge -f sha=abc -f \"commit_title=Merge #12: some words\""
    " --jq '[.merged,.sha]|@tsv'",
    "gh pr merge 12 --squash --body 'a b'",
    "echo 12 | xargs gh pr merge",
    "eval 'gh pr' merge 12",
    # A push to main, however git and the ref are written.
    'git -c "user.name=A B" push origin main',
    "/usr/bin/git push origin main",
    "sh -c 'git push origin main'",
    "git push origin heads/main",
    "git push origin HEAD:heads/main",
    "git push origin HEAD:refs/heads/main",
    "git push origin +HEAD:main",
    "git push -f origin 'main'",
    "git push origin :main",
    "git push origin --delete main",
    "git push origin slice/x main",
    "git push main",
    "git -C /tmp/repo push origin main",
    # A write to main through the API.
    "gh api -X PATCH repos/o/r/git/refs/heads/main -f sha=x",
    "gh api -X PATCH repos/o/r/git/refs/heads/MAIN -f sha=x",
    "gh api -X DELETE repos/o/r/git/refs/heads/main",
    "gh api repos/o/r/git/refs -f ref=refs/heads/main -f sha=x",
    "gh api -X POST repos/o/r/merges -f base=main -f head=x",
    "gh api -X POST repos/o/r/branches/main/rename -f new_name=x",
    "gh api -X PUT repos/o/r/contents/a.md -f message=x -f content=eA==",
    "gh api -X PUT repos/o/r/contents/a.md -f message=x -f content=eA== -f branch=main",
    "gh api -X PUT repos/o/r/contents/a.md -f message=x -f content=eA== -f branch=refs/heads/main",
    'gh api -X PUT repos/o/r/contents/a.md -f message=x -f content=eA== -f branch="$B"',
    "gh api -X PUT 'repos/o/r/contents/a.md?branch=main' -f message=x -f branch=slice/x",
    "gh api -X PUT 'repos/o/r/contents/a.md?ref=refs/heads/main' -f message=x -f branch=slice/x",
    "gh api -X PUT repos/o/r/contents/a.md --input a.json",
    "gh api -X DELETE repos/o/r/contents/a.md -f message=x -f sha=y",
    "gh api graphql -f query='mutation { mergeBranch(input:{}) { clientMutationId } }'",
    "gh api graphql -f query='mutation { createCommitOnBranch(input:{}) { clientMutationId } }'",
]


def run_hook(home, payload):
    return subprocess.run(
        ["bash", str(HOOK)],
        input=json.dumps(payload),
        capture_output=True,
        text=True,
        env={"HOME": str(home), "PATH": "/usr/local/bin:/usr/bin:/bin"},
        timeout=30,
    )


def bash_call(cmd):
    return {"tool_name": "Bash", "tool_input": {"command": cmd}}


class MergeGuard(unittest.TestCase):
    def setUp(self):
        # Without jq the hook lets every call through, so these tests would prove nothing.
        self.assertIsNotNone(shutil.which("jq"), "the hook needs jq")
        self.tmp = tempfile.TemporaryDirectory()
        self.session = Path(self.tmp.name) / "session"
        self.runner = Path(self.tmp.name) / "runner"
        self.session.mkdir()
        self.runner.mkdir()
        (self.runner / ".lodestar-runner").touch()

    def tearDown(self):
        self.tmp.cleanup()

    def assertExit(self, home, cmd, want):
        got = run_hook(home, bash_call(cmd))
        self.assertEqual(got.returncode, want, f"{cmd!r} as {home.name}: exit {got.returncode}, stderr {got.stderr!r}")
        return got

    def test_tags_and_releases_refused_for_every_session(self):
        for home in (self.session, self.runner):
            for cmd in TAG_OR_RELEASE:
                with self.subTest(home=home.name, cmd=cmd):
                    got = self.assertExit(home, cmd, 2)
                    self.assertIn("the owner does", got.stderr)

    def test_ordinary_commands_allowed_for_every_session(self):
        for home in (self.session, self.runner):
            for cmd in ALLOWED:
                with self.subTest(home=home.name, cmd=cmd):
                    self.assertExit(home, cmd, 0)

    def test_main_and_merge_refused_except_for_the_runner(self):
        for cmd in MAIN_OR_MERGE:
            with self.subTest(cmd=cmd):
                self.assertExit(self.session, cmd, 2)
                self.assertExit(self.runner, cmd, 0)

    def test_operator_instructions_refused_except_for_the_runner(self):
        body = Path(self.tmp.name) / "instruction.md"
        body.write_text("operator-instruction v1\nid: a\nkind: run\n\ngo\n")
        js = Path(self.tmp.name) / "instruction.json"
        js.write_text(json.dumps({"body": body.read_text()}))
        plain = Path(self.tmp.name) / "plain.md"
        plain.write_text("Ready for review.\n")
        for cmd in INSTRUCTION:
            cmd = cmd.format(file=body, json=js)
            with self.subTest(cmd=cmd):
                self.assertIn("operator instruction", self.assertExit(self.session, cmd, 2).stderr)
                self.assertExit(self.runner, cmd, 0)
        # An ordinary comment, from a file or inline, is anyone's.
        for cmd in [f"gh api -X POST repos/o/r/issues/7/comments -F body=@{plain}", f"gh pr comment 7 -F {plain}",
                    "gh api -X POST repos/o/r/issues/7/comments -f body='ready 12 abc'"]:
            with self.subTest(cmd=cmd):
                self.assertExit(self.session, cmd, 0)
        call = {"tool_name": "mcp__github__add_issue_comment",
                "tool_input": {"owner": "o", "repo": "r", "issue_number": 7, "body": body.read_text()}}
        self.assertEqual(run_hook(self.session, call).returncode, 2)
        self.assertEqual(run_hook(self.runner, call).returncode, 0)
        call["tool_input"]["body"] = "Ready for review."
        self.assertEqual(run_hook(self.session, call).returncode, 0)
        call["tool_input"]["body"] = "\n  " + body.read_text()
        self.assertEqual(run_hook(self.session, call).returncode, 2)
        # The header only counts where message.parse reads it: at the start.
        call["tool_input"]["body"] = "The runner sent an operator-instruction v1 earlier."
        self.assertEqual(run_hook(self.session, call).returncode, 0)
        for cmd in ["gh api -X POST repos/o/r/issues/7/comments -f body='quoted: operator-instruction v1'",
                    "gh pr comment 7 --body 'see operator-instruction v1 in message.py'",
                    "gh api -X POST repos/o/r/issues/7/comments --input - <<'EOF'\n{\"body\": \"costs $5\"}\nEOF",
                    "gh api -X POST repos/o/r/issues/7/comments -f body='Run `make check` first'",
                    "gh pr comment 7 --body 'costs $5, *all* of it'",
                    "gh pr comment 7 -b 'Run `make`'",
                    "gh pr comment 7 -b'Run `make`'",
                    "printf x | gh api -X POST repos/o/r/issues/7/comments --input - <<'EOF'\n{\"body\": \"x\"}\nEOF",
                    "gh api graphql -f query='mutation { addComment(input:{subjectId:\"x\", body:\"ok\"}) { clientMutationId } }'"]:
            with self.subTest(cmd=cmd):
                self.assertExit(self.session, cmd, 0)

    def test_a_comment_body_the_guard_cant_read_is_refused_except_for_the_runner(self):
        text = Path(self.tmp.name) / "text.md"
        text.write_text("not JSON\n")
        missing = Path(self.tmp.name) / "missing.md"
        for cmd in UNREAD:
            cmd = cmd.format(text=text, missing=missing)
            with self.subTest(cmd=cmd):
                err = self.assertExit(self.session, cmd, 2).stderr
                self.assertIn("can't read", err)
                self.assertNotIn("merges or writes to main", err)
                self.assertExit(self.runner, cmd, 0)

    def test_a_relative_body_file_is_read_from_the_sessions_folder(self):
        folder = Path(self.tmp.name) / "work"
        folder.mkdir()
        (folder / "body.md").write_text("operator-instruction v1\nid: a\nkind: run\n\ngo\n")
        (folder / "plain.md").write_text("Ready.\n")
        for name, want in (("body.md", 2), ("plain.md", 0)):
            for cmd in (f"gh pr comment 7 -F {name}", f"gh api -X POST repos/o/r/issues/7/comments -F body=@{name}"):
                with self.subTest(cmd=cmd):
                    call = {"tool_name": "Bash", "tool_input": {"command": cmd}, "cwd": str(folder)}
                    self.assertEqual(run_hook(self.session, call).returncode, want)
        # A command that changes folder first reads its relative path elsewhere: refused.
        for cmd in (f"cd {folder} && gh pr comment 7 -F plain.md",
                    f"pushd {folder}; gh api -X POST repos/o/r/issues/7/comments -F body=@plain.md"):
            with self.subTest(cmd=cmd):
                call = {"tool_name": "Bash", "tool_input": {"command": cmd}, "cwd": str(folder)}
                self.assertEqual(run_hook(self.session, call).returncode, 2)

    def test_equivalent_spellings_of_a_guarded_path_are_read_alike(self):
        for template, path, (session, runner) in GUARDED:
            for spell in SPELLINGS:
                cmd = template.format(spell(path))
                with self.subTest(cmd=cmd):
                    self.assertExit(self.session, cmd, session)
                    self.assertExit(self.runner, cmd, runner)

    def test_the_hook_sees_every_github_tool(self):
        settings = json.loads((ROOT / ".claude" / "settings.json").read_text())
        [matcher] = [h["matcher"] for h in settings["hooks"]["PreToolUse"]]
        # A pattern is searched for anywhere in a tool's name, so it's anchored.
        for name in ("Bash", "mcp__github__add_issue_comment", "mcp__github__made_up", "mcp__GitHub_Work__create_branch",
                     "mcp__plugin_x_my-github__merge_pull_request", "mcp__0a1b-2c__push_files"):
            self.assertRegex(name, matcher)
        for name in ("BashOutput", "Read", "mcp__docs__read", "mcp__docs__github_notes", "mcp__0a1b-2c__get_me"):
            self.assertNotRegex(name, matcher)

    def test_github_tools_are_judged_like_the_commands(self):
        repo = {"owner": "o", "repo": "r"}
        told = {"body": "\n operator-instruction v1\nid: a"}
        cases = [  # tool, input, exit as session, exit as runner
            ("list_pull_requests", {}, 0, 0), ("get_check_run", {}, 0, 0),
            ("actions_get", {}, 0, 0), ("projects_list", {}, 0, 0), ("pull_request_read", {}, 0, 0),
            ("subscribe_pr_activity", {}, 0, 0), ("unsubscribe_pr_activity", {}, 0, 0),
            ("create_pull_request", {"head": "slice/x", "base": "main"}, 0, 0), ("update_pull_request", {}, 0, 0),
            ("merge_pull_request", {}, 2, 0), ("enable_pr_auto_merge", {}, 2, 0),
            ("create_release", {}, 2, 2), ("actions_run_trigger", {"method": "run_workflow"}, 2, 2),
            ("made_up", {}, 2, 2),
            ("add_issue_comment", {"body": "Ready."}, 0, 0), ("add_issue_comment", told, 2, 0),
            ("pull_request_review_write", told, 2, 0), ("issue_write", told, 2, 0),
            ("add_comment_to_pending_review", {"comments": [told]}, 2, 0),
        ]
        for tool in ("push_files", "create_or_update_file", "delete_file", "create_branch"):
            cases += [(tool, {"branch": b}, *want) for b, want in (
                ("slice/x", (0, 0)), ("main", (2, 0)), ("refs/heads/main", (2, 0)), ("heads/Main", (2, 0)), ("", (2, 0)),
                (None, (2, 0)), (7, (2, 0)), ("release/v1.0", (2, 2)), (" release/v1.0", (2, 2)), (" main ", (2, 0)), ("refs/heads/release/v1.0", (2, 2)),
                ("refs/tags/x", (2, 2)), ("$B", (2, 0)))]
            cases.append((tool, {}, 2, 0))
        for server in ("github", "GitHub_Work", "0a1b-2c"):
            for tool, args, session, runner in cases:
                call = {"tool_name": f"mcp__{server}__{tool}", "tool_input": repo | args}
                with self.subTest(call=call):
                    for home, want in ((self.session, session), (self.runner, runner)):
                        got = run_hook(home, call)
                        self.assertEqual(got.returncode, want, got.stderr)
        # Another product's tool of the same name.
        for tool in ("merge_pull_request", "enable_pr_auto_merge", "push_files", "create_or_update_file"):
            call = {"tool_name": f"mcp__0a1b-2c__{tool}", "tool_input": {"branch": "main"}}
            self.assertEqual(run_hook(self.session, call).returncode, 2)
        for tool in ("create_branch", "delete_file", "made_up"):
            call = {"tool_name": f"mcp__drive__{tool}", "tool_input": {"path": "main"}}
            self.assertEqual(run_hook(self.session, call).returncode, 0)

    def test_the_sessions_own_tools_are_untouched(self):
        settings = json.loads((ROOT / ".claude" / "settings.json").read_text())
        [matcher] = [h["matcher"] for h in settings["hooks"]["PreToolUse"]]
        for tool in ("subscribe_pr_activity", "unsubscribe_pr_activity", "add_repo", "register_repo_root",
                     "send_message", "create_session"):
            self.assertNotRegex(f"mcp__claude-code-remote__{tool}", matcher)
            for server in ("claude-code-remote", "github"):
                call = {"tool_name": f"mcp__{server}__{tool}",
                        "tool_input": {"owner": "o", "repo": "r", "pullNumber": 7, "message": "git push"}}
                for home in (self.session, self.runner):
                    with self.subTest(call=call, home=home.name):
                        self.assertEqual(run_hook(home, call).returncode, 0)

    def test_without_jq_what_names_git_or_github_is_refused(self):
        env = self.failing_reader("nojq", "exit 1\n")
        (Path(env["PATH"]) / "jq").unlink()
        calls = [(bash_call(cmd), want) for cmd, want in (
            ("git push origin v1.0.0", 2), ("cd /tmp\ngh pr merge 12", 2), ("git send-pack origin HEAD:refs/tags/x", 2),
            ("git config alias.p push", 2), ("curl -X POST https://api.github.com/repos/o/r/releases", 2),
            ("git status", 0), ("git commit -m x", 0), ("cargo test --workspace", 0), ("ls digits", 0))]
        calls += [({"tool_name": "mcp__github__get_me", "tool_input": {}}, 2),
                  ({"tool_name": "mcp__drive__delete_file", "tool_input": {}}, 0)]
        calls += [({"tool_name": f"mcp__0a1b-2c__{tool}", "tool_input": {"owner": "o", "repo": "r"}}, 2) for tool in (
            "create_or_update_file", "delete_file", "create_release", "enable_pr_auto_merge", "run_workflow")]
        for call, want in calls:
            with self.subTest(call=call):
                got = subprocess.run(["bash", str(HOOK)], input=json.dumps(call), capture_output=True, text=True,
                                     env=env, timeout=40)
                self.assertEqual(got.returncode, want, got.stderr)
                if want:
                    self.assertIn("jq is missing", got.stderr)

    def test_without_python_github_reads_go_on_and_the_rest_is_refused(self):
        env = self.failing_reader("nopython", "exit 1\n")
        (Path(env["PATH"]) / "python3").unlink()
        for tool, want in (("get_me", 0), ("create_pull_request", 0), ("push_files", 2), ("add_issue_comment", 2)):
            call = {"tool_name": f"mcp__github__{tool}", "tool_input": {"branch": "slice/x", "body": "x"}}
            with self.subTest(tool=tool):
                got = subprocess.run(["bash", str(HOOK)], input=json.dumps(call), capture_output=True, text=True,
                                     env=env, timeout=40)
                self.assertEqual(got.returncode, want, got.stderr)

    def test_only_the_runners_marker_lets_a_session_merge(self):
        other = Path(self.tmp.name) / "other"
        other.mkdir()
        (other / ".lodestar-merger").touch()
        self.assertExit(other, "gh api -X PUT repos/o/r/pulls/12/merge", 2)
        call = {"tool_name": "mcp__github__merge_pull_request", "tool_input": {}}
        self.assertEqual(run_hook(other, call).returncode, 2)

    def test_a_comment_from_a_file_stands_alone_except_for_the_runner(self):
        text = Path(self.tmp.name) / "text.md"
        text.write_text("Ready.\n")
        for cmd in NOT_ALONE:
            cmd = cmd.format(text=text)
            with self.subTest(cmd=cmd):
                self.assertIn("run that one", self.assertExit(self.session, cmd, 2).stderr)
                self.assertExit(self.runner, cmd, 0)
        for cmd in (f"gh api -X PATCH repos/o/r/issues/comments/9 -F body=@{text} --jq .html_url",
                    f"# answer\ngh api -X POST repos/o/r/issues/7/comments \\\n  -F body=@{text}\n",
                    f"gh pr comment 7 -wF {text}"):
            with self.subTest(cmd=cmd):
                self.assertExit(self.session, cmd, 0)

    def test_mcp_merge_refused_except_for_the_runner(self):
        call = {"tool_name": "mcp__github__merge_pull_request", "tool_input": {}}
        self.assertEqual(run_hook(self.session, call).returncode, 2)
        self.assertEqual(run_hook(self.runner, call).returncode, 0)
        for branch, want in (("main", 2), ("heads/main", 2), ("", 2), ("slice/x", 0)):
            with self.subTest(branch=branch):
                push = {"tool_name": "mcp__github__push_files", "tool_input": {"branch": branch}}
                self.assertEqual(run_hook(self.session, push).returncode, want)
                self.assertEqual(run_hook(self.runner, push).returncode, 0)

    def test_a_long_command_is_read_in_time(self):
        lines = "\n".join(f"it's line {n} of <<EOF, \"open and `so on`" for n in range(3000))
        cmd = f"cat > notes.txt <<'EOF'\n{lines}\nEOF\ngit push origin v1.0.0"
        self.assertExit(self.session, cmd, 2)
        # One quoted word, however long, and many words.
        code = "\n".join(f"x{n} = {{'a': [1, 2, {n}]}}" for n in range(6000))
        self.assertExit(self.session, f'python3 -c "{code}"\ngit status', 0)
        streams = "\n".join(f"std::cout << value{n} << other << {n};" for n in range(3000))
        self.assertExit(self.session, f"python3 -c 'gh\n{streams}'", 0)
        self.assertExit(self.session, "echo " + "word " * 20000 + "\ngit push origin v1.0.0", 2)

    def failing_reader(self, name, script):
        """PATH with a python3 that is `script`, and the hook's other tools."""
        bin_dir = Path(self.tmp.name) / name
        bin_dir.mkdir()
        for tool in ("bash", "cat", "jq", "grep", "timeout", "sleep"):
            (bin_dir / tool).symlink_to(shutil.which(tool))
        (bin_dir / "python3").write_text("#!" + shutil.which("bash") + "\n" + script)
        (bin_dir / "python3").chmod(0o755)
        return {"HOME": str(self.session), "PATH": str(bin_dir)}

    def test_a_reader_that_fails_or_hangs_refuses_git_gh_and_curl(self):
        for name, script in (("fails", "exit 1\n"), ("hangs", "exec sleep 60\n")):
            env = self.failing_reader(name, script)
            for cmd, want in (("git status", 2), ("cargo test --workspace", 0)):
                with self.subTest(name=name, cmd=cmd):
                    got = subprocess.run(["bash", str(HOOK)], input=json.dumps(bash_call(cmd)), capture_output=True,
                                         text=True, env=env, timeout=40)
                    self.assertEqual(got.returncode, want, got.stderr)

    def test_without_a_time_limit_the_reader_still_runs(self):
        bin_dir = Path(self.tmp.name) / "nolimit"
        bin_dir.mkdir()
        for tool in ("bash", "cat", "jq", "grep", "python3"):
            (bin_dir / tool).symlink_to(shutil.which(tool))
        for cmd, want in (("git push origin v1.0.0", 2), ("git push origin slice/x", 0)):
            with self.subTest(cmd=cmd):
                got = subprocess.run(["bash", str(HOOK)], input=json.dumps(bash_call(cmd)), capture_output=True,
                                     text=True, env={"HOME": str(self.session), "PATH": str(bin_dir)}, timeout=40)
                self.assertEqual(got.returncode, want, got.stderr)

    def test_without_python_the_commands_it_reads_are_refused(self):
        # A PATH with the hook's other tools but no python3.
        bin_dir = Path(self.tmp.name) / "bin"
        bin_dir.mkdir()
        for tool in ("bash", "cat", "jq", "sed", "grep"):
            (bin_dir / tool).symlink_to(shutil.which(tool))
        env = {"HOME": str(self.session), "PATH": str(bin_dir)}

        def run(cmd):
            return subprocess.run(["bash", str(HOOK)], input=json.dumps(bash_call(cmd)), capture_output=True,
                                  text=True, env=env, timeout=30)
        for cmd in ["git push -u origin slice/x", "git -C /r push origin v1.0.0", "gh release create v1",
                    "gh workflow run ci.yml", "gh api graphql -f query='{ viewer { login } }'",
                    "gh secret set X --env prod", PUBLISH,
                    "gh api -X POST repos/o/r/issues/1/comments -f body=x", "gh api --method=PUT repos/o/r/x",
                    "gh api -iXPUT repos/o/r/x", "gh api repos/o/r/pulls/12", "gh pr view 12",
                    "curl -X PUT https://api.github.com/repos/o/r/x",
                    "git config remote.origin.push 'refs/tags/*'", "git config remote.origin.mirror true",
                    "git config alias.p push", "git send-pack origin HEAD:refs/tags/v1.0.0"]:
            with self.subTest(cmd=cmd):
                got = run(cmd)
                self.assertEqual(got.returncode, 2, got.stderr)
                self.assertIn("couldn't read this command", got.stderr)
        for cmd in ["git status", "git commit -F notes.txt", "git log --grep=pushed", "cargo test --workspace"]:
            with self.subTest(cmd=cmd):
                self.assertEqual(run(cmd).returncode, 0)

    def test_no_session_publishes_a_release(self):
        for home in (self.session, self.runner):
            for cmd in PUBLISHING:
                with self.subTest(home=home, cmd=cmd):
                    self.assertExit(home, cmd, 2)
        # Printing the text and reading the program are open to every session.
        for cmd in ("python3 -I .github/scripts/publish_release.py text --dir docs/releases -- v0.6.1",
                    "cat .github/scripts/publish_release.py",
                    "python3 -I .github/scripts/test_publish_release.py"):
            self.assertExit(self.session, cmd, 0)

    def test_the_publishing_program_passes_its_own_tests(self):
        # Here because ci.yml runs this file on every pull request.
        got = subprocess.run([sys.executable, "-I", str(ROOT / ".github/scripts/test_publish_release.py")],
                             capture_output=True, text=True, timeout=60)
        self.assertEqual(got.returncode, 0, got.stderr)
        self.assertIn("OK", got.stderr)

    def test_unparseable_input_lets_the_call_through(self):
        got = subprocess.run(["bash", str(HOOK)], input="not json", capture_output=True, text=True,
                             env={"HOME": str(self.session), "PATH": "/usr/local/bin:/usr/bin:/bin"}, timeout=30)
        self.assertEqual(got.returncode, 0)


if __name__ == "__main__":
    unittest.main()
