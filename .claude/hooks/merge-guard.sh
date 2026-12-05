#!/usr/bin/env bash
# PreToolUse guard: only the build runner merges or writes to main
# (runner/README.md, "Who merges"). The runner creates ~/.lodestar-runner
# when it starts; slice sessions and other sessions don't have it, so their
# merge, auto-merge and push-to-main calls are refused here. Exit 2 blocks
# the call and shows the message to the session. Any other failure lets the
# call through, so a broken hook can't stall the runner. (A bash syntax error
# would exit 2 and block every call; CI runs `bash -n` on this file and
# .github/scripts/test_merge_guard.py.)
#
# Tags and releases are refused for every session, the runner included: only
# the owner tags, by hand (X-sec-S5-05-07). That check runs before the
# runner's exemption.

input=$(cat)
tool=$(printf '%s' "$input" | jq -r '.tool_name // empty' 2>/dev/null) || exit 0

refuse_tag() {
  echo "Blocked by .claude/hooks/merge-guard.sh: $1 No session pushes tags or creates releases; the owner tags by hand. (A commit message or heredoc that only mentions such a command: write it to a file first.)" >&2
  exit 2
}

if [ "$tool" = Bash ]; then
  # Continuation lines joined, so a command split with a backslash is read whole.
  cmd=$(printf '%s' "$input" | jq -r '.tool_input.command // empty' 2>/dev/null | sed -e ':a' -e '/\\$/N; s/\\\n/ /; ta')
  # Each simple command on its own line, so a check sees one command at a time.
  lines=$(printf '%s\n' "$cmd" | sed -E 's/(&&|\|\||[;|&()])/\n/g')
  # The same, split only between commands: a gh api argument can hold parentheses.
  calls=$(printf '%s\n' "$cmd" | sed -E 's/(&&|\|\||[;|&])/\n/g')
  # The push itself (including `git -C <dir> push`).
  segs=$(printf '%s\n' "$lines" |
    grep -E '(^|[[:space:]])git([[:space:]]+-[^[:space:]]+([[:space:]]+[^-[:space:]][^[:space:]]*)?)*[[:space:]]+push([[:space:]]|$)')
  # --tags, --follow-tags, --mirror and push.followTags push tags; so does
  # any refspec naming refs/tags/ or a version tag (v1.2.3, +v1.2.3,
  # :v1.2.3, HEAD:v1.2.3).
  if printf '%s\n' "$segs" | grep -Eq -e '--(tags|follow-tags|mirror)([[:space:]=]|$)' \
       -e "([[:space:]:+'\"]|^)refs/tags/" -e "([[:space:]:+'\"]|^)v[0-9]" ||
     printf '%s\n' "$segs" | grep -Eqi 'push\.followtags'; then
    refuse_tag "this session may not push a tag."
  fi
  if printf '%s\n' "$lines" | grep -Eq '(^|[[:space:]])gh[[:space:]]+release[[:space:]]+(create|upload|edit|delete|delete-asset)([[:space:]]|$)'; then
    refuse_tag "this session may not create or change a release."
  fi
  # A `gh api` call that writes (a method other than GET, or fields without
  # `-X GET`, which make it a POST) to a tag, a ref other than a branch, or
  # a release; and a GraphQL call that names a tag, a ref or a release.
  api=$(printf '%s\n' "$calls" | grep -E '(^|[[:space:]])gh[[:space:]]+api([[:space:]]|$)')
  if printf '%s\n' "$api" |
       grep -Ev '(-X|--method)[[:space:]=]*["'"'"']?GET(["'"'"'[:space:]]|$)' |
       grep -E -e '(-X|--method)[[:space:]=]*["'"'"']?(POST|PUT|PATCH|DELETE)' \
         -e '[[:space:]](-[fF]|--field|--raw-field|--input)' |
       grep -E -e 'refs/tags' -e '/git/tags' -e '/releases' -e '/git/refs' |
       awk '!(/heads\// && !/tags/) { found = 1 } END { exit !found }' ||
     printf '%s\n' "$api" | grep -E '(^|[[:space:]])graphql([[:space:]]|$)' |
       grep -Eiq -e 'refs/tags' -e '(create|update|delete)refs?\b' -e 'release'; then
    refuse_tag "this session may not create or change a tag or a release."
  fi
fi

[ -f "$HOME/.lodestar-runner" ] && exit 0

refuse() {
  echo "Blocked by .claude/hooks/merge-guard.sh: $1 Only the build runner merges or writes to main. Push to your own branch, open or update the PR, and tell the runner (send_message to runner_session in state.json on the runner-state branch) that it's ready." >&2
  exit 2
}

case "$tool" in
  mcp__github__merge_pull_request | mcp__github__enable_pr_auto_merge)
    refuse "this session may not merge pull requests." ;;
  mcp__github__push_files | mcp__github__create_or_update_file | mcp__github__delete_file)
    branch=$(printf '%s' "$input" | jq -r '.tool_input.branch // empty' 2>/dev/null)
    case "$branch" in main | refs/heads/main) refuse "this session may not write to main." ;; esac ;;
  Bash)
    # $segs (above) holds only the push itself, not other commands chained
    # with it. A bare `git push` while on main, and raw API calls, get
    # through; branch protection on main backs those.
    if printf '%s\n' "$segs" |
       grep -Eq -e '--(all|mirror)([[:space:]=]|$)' -e "([[:space:]:+'\"]|^)(refs/heads/)?main(['\"]|[[:space:]<>]|$)"; then
      refuse "this session may not push to main."
    fi
    if printf '%s\n' "$cmd" | grep -Eq '(^|[[:space:];&|(])gh[[:space:]]+(pr[[:space:]]+merge|api[[:space:]].*/merge)'; then
      refuse "this session may not merge pull requests."
    fi ;;
esac
exit 0
