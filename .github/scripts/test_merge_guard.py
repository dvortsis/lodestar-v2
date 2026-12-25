#!/usr/bin/env python3
"""Tests for .claude/hooks/merge-guard.sh (X-sec-S5-05-07).

Feeds the hook the JSON a PreToolUse call gives it and checks the exit
status: 2 refuses the call, 0 lets it through. Tags, releases and approving
a workflow run are refused for every session, the runner included (a HOME
holding .lodestar-runner), but for the one program that publishes a checked
draft (§2.130); merging, pushing to main and posting an operator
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

# The owner's grant for release 0.6.0 (docs/owner-decisions.md §2.124): these
# three commands, whole and unchanged, in the runner's session only.
GRANT_SHA = "0bb1099cd6f353cdc62d7af0c7844babb44108ad"
GRANT_PUSH = f"git push https://github.com/dvortsis/lodestar-v2.git {GRANT_SHA}^0:"
GRANTED = [GRANT_PUSH + ref for ref in
           ("refs/heads/release/v0.6.0", "refs/tags/v0.6.0-rc.1", "refs/tags/v0.6.0")]
# One change away from a granted command: refused for the runner too.
NEAR_GRANT = [
    GRANT_PUSH + "refs/tags/v0.6.0-rc.2",
    GRANT_PUSH + "refs/tags/v0.6.1",
    GRANT_PUSH + "refs/heads/release/v0.6.1",
    GRANT_PUSH + "refs/heads/release/v1.0",
    GRANTED[1].replace("^0", ""),
    GRANTED[1].replace("^0", "~1"),
    GRANTED[1].replace(GRANT_SHA, "HEAD"),
    GRANTED[1].replace(GRANT_SHA, GRANT_SHA[:12]),
    GRANTED[1].replace(GRANT_SHA, "1" * 40),
    GRANTED[1].replace(GRANT_SHA, "+" + GRANT_SHA),
    GRANTED[1].replace(GRANT_SHA, ""),
    GRANTED[1].replace("https://github.com/dvortsis/lodestar-v2.git", "origin"),
    GRANTED[1].replace("git push", "git push --force"),
    GRANTED[1].replace("git push", "git -C /tmp/repo push"),
    GRANTED[1] + " refs/tags/v0.6.0",
    GRANTED[1] + " --tags",
    GRANTED[1] + " && " + GRANTED[2],
    GRANTED[1] + "\n" + GRANTED[2],
    GRANTED[1] + "; git push origin v1.0.0",
    "cd /tmp/repo && " + GRANTED[1],
    "sh -c '" + GRANTED[1] + "'",
    "git push origin v0.6.0",
    "git push origin release/v0.6.0",
    "gh release create v0.6.0",
    "gh release edit v0.6.0 --draft=false",
    "gh api -X POST repos/dvortsis/lodestar-v2/actions/runs/1/pending_deployments --input approve.json",
]

# The owner's grant for publishing (docs/owner-decisions.md §2.130): this
# program, as the whole command, in the runner's session only.
PUBLISH = "python3 -I .github/scripts/publish_release.py v0.6.0 --publish"
# One change away from it: refused for the runner too.
NEAR_PUBLISH = [
    PUBLISH.replace("v0.6.0", "v0.6.0-rc.1"),
    PUBLISH.replace("v0.6.0", "$TAG"),
    PUBLISH.replace("v0.6.0", "0.6.0"),
    PUBLISH.replace(" -I", ""),
    PUBLISH.replace(".github/", "/tmp/copy/.github/"),
    PUBLISH.replace("--publish", "$MODE"),
    PUBLISH + " && echo done",
    PUBLISH + "\necho done",
    PUBLISH + " | tail -n 1",
    "cd /tmp/copy && " + PUBLISH,
    "bash -c '" + PUBLISH + "'",
    "GH_TOKEN=x " + PUBLISH,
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
    # Release lines, all branches, and refs the hook can't read.
    # Approving a workflow run (X-sec-S5-08-09).
    "gh api -X POST repos/o/r/actions/runs/123/approve",
    'gh api -X POST "repos/o/r/actions/runs/$RUN/approve"',
    "gh api --method POST /repos/o/r/actions/runs/9/approve",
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
        self.merger = Path(self.tmp.name) / "merger"
        self.merger.mkdir()
        (self.merger / ".lodestar-merger").touch()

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

    def test_the_hook_sees_the_comment_tool(self):
        settings = json.loads((ROOT / ".claude" / "settings.json").read_text())
        matchers = [h["matcher"] for h in settings["hooks"]["PreToolUse"]]
        self.assertTrue(any("mcp__github__add_issue_comment" in m.split("|") for m in matchers), matchers)

    def test_the_merger_may_merge_pull_requests_and_nothing_else(self):
        pr_merges = [
            "gh api -X PUT repos/o/r/pulls/12/merge -f merge_method=merge -f sha=abc",
            'gh api -X PUT "repos/o/r/pulls/$PR/merge"',
            "gh api -X PUT repos/o/r/pulls/12/ccr/auto_merge -f merge_method=squash",
            "git commit -m $'Don\\'t refuse #12' && gh api -X PUT repos/o/r/pulls/12/merge",
        ]
        for cmd in pr_merges:
            with self.subTest(cmd=cmd):
                self.assertExit(self.merger, cmd, 0)
                self.assertExit(self.session, cmd, 2)
        # Main, a branch merge through the API, and either one beside a PR's
        # merge stay the runner's.
        for cmd in ("git push origin HEAD:main",
                    "git push origin main",
                    "gh api -X POST repos/o/r/merges -f base=main -f head=x",
                    "gh api -X PUT repos/o/r/pulls/1/merge && gh api -X POST repos/o/r/merges -f base=main -f head=x",
                    "gh api -X PUT repos/o/r/pulls/1/merge && git push origin HEAD:main",
                    'gh api -X PUT repos/o/r/pulls/1/merge && gh api repos/o/r/issues/1/comments -f body="operator-instruction v1 do x"',
                    'gh api -X PUT repos/o/r/pulls/1/merge && gh pr comment 1 --body "operator-instruction v1 do x"'):
            with self.subTest(cmd=cmd):
                self.assertExit(self.merger, cmd, 2)
        for cmd in TAG_OR_RELEASE:
            with self.subTest(cmd=cmd):
                self.assertExit(self.merger, cmd, 2)
        call = {"tool_name": "mcp__github__merge_pull_request", "tool_input": {}}
        self.assertEqual(run_hook(self.merger, call).returncode, 0)
        push = {"tool_name": "mcp__github__push_files", "tool_input": {"branch": "main"}}
        self.assertEqual(run_hook(self.merger, push).returncode, 2)

    def test_mcp_merge_refused_except_for_the_runner(self):
        call = {"tool_name": "mcp__github__merge_pull_request", "tool_input": {}}
        self.assertEqual(run_hook(self.session, call).returncode, 2)
        self.assertEqual(run_hook(self.runner, call).returncode, 0)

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
                    "gh api -X POST repos/o/r/issues/1/comments -f body=x", "gh api --method=PUT repos/o/r/x"]:
            with self.subTest(cmd=cmd):
                got = run(cmd)
                self.assertEqual(got.returncode, 2, got.stderr)
                self.assertIn("couldn't read this command", got.stderr)
        for cmd in ["git status", "git commit -F notes.txt", "gh api repos/o/r/pulls/12", "gh pr view 12",
                    "cargo test --workspace"]:
            with self.subTest(cmd=cmd):
                self.assertEqual(run(cmd).returncode, 0)

    def test_the_owners_grant_is_three_exact_commands_for_the_runner(self):
        for cmd in GRANTED:
            with self.subTest(cmd=cmd):
                self.assertEqual(run_hook(self.runner, bash_call(cmd)).returncode, 0)
                self.assertEqual(run_hook(self.session, bash_call(cmd)).returncode, 2)
        for cmd in NEAR_GRANT:
            with self.subTest(cmd=cmd):
                self.assertEqual(run_hook(self.runner, bash_call(cmd)).returncode, 2)

    def test_publishing_is_one_exact_command_for_the_runner(self):
        self.assertExit(self.runner, PUBLISH, 0)
        for home in (self.session, self.merger):
            self.assertExit(home, PUBLISH, 2)
        for cmd in NEAR_PUBLISH:
            for home in (self.session, self.merger, self.runner):
                self.assertExit(home, cmd, 2)
        # Checking a draft and reading the program are open to every session.
        for cmd in (PUBLISH.removesuffix(" --publish"), "cat .github/scripts/publish_release.py",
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
