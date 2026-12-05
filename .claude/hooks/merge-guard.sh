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
# Tags, releases, release lines, environments and rulesets are refused for
# every session, the runner included: only the owner tags and cuts release
# lines, by hand (X-sec-S5-05-07). That check runs before the runner's
# exemption. It reads the command as shell words (TAG_CHECK, Python's shlex,
# including the commands inside `sh -c "..."`); without python3 it lets the
# call through, like any other failure here.

input=$(cat)
tool=$(printf '%s' "$input" | jq -r '.tool_name // empty' 2>/dev/null) || exit 0

refuse_tag() {
  echo "Blocked by .claude/hooks/merge-guard.sh: $1 No session pushes tags or release lines, creates releases, or changes environments or rulesets; the owner does. (A commit message or heredoc that only mentions such a command: write it to a file first. A ref in a variable: write it out.)" >&2
  exit 2
}

TAG_CHECK=$(cat <<'PY'
import os, re, shlex, sys

SEP = {";", ";;", "&", "&&", "|", "||", "|&", "(", ")", "<", ">", ">>", "<<", "<<<"}


def words(text, depth=0):
    """Shell words, with each operator its own word. A word holding spaces
    (the script of `sh -c "..."`) is read again, two levels deep."""
    try:
        lex = shlex.shlex(text, posix=True, punctuation_chars=";&|()<>")
        lex.whitespace_split = True
        lex.commenters = ""
        toks = list(lex)
    except ValueError:
        toks = text.split()
    out = []
    for t in toks:
        out.append(t)
        if depth < 2 and re.search(r"\s", t):
            out += [";"] + words(t, depth + 1) + [";"]
    return out


def commands(text):
    cmd, out = [], []
    for w in words(text):
        if w in SEP or set(w) <= set(";&|()<>"):
            if cmd:
                out.append(cmd)
            cmd = []
        else:
            cmd.append(w)
    if cmd:
        out.append(cmd)
    return out


def bad_config(key):
    k = key.split("=", 1)[0].lower()
    return k == "push.followtags" or re.fullmatch(r"remote\..+\.push", k) is not None


def bad_ref(part):
    part = part.lstrip("+")
    return (part.startswith("$") or part.startswith("refs/tags/") or re.match(r"v[0-9]", part) is not None
            or re.match(r"(refs/heads/)?release/v[0-9]", part) is not None)


def check_git(args):
    i = 0
    while i < len(args):
        a = args[i]
        if a == "-c" and i + 1 < len(args):
            if bad_config(args[i + 1]):
                return "this session may not set push.followTags or a remote's push refspecs."
            i += 2
            continue
        if a.startswith("-c") and len(a) > 2 and bad_config(a[2:]):
            return "this session may not set push.followTags or a remote's push refspecs."
        if a in ("-C", "--git-dir", "--work-tree", "--namespace", "--exec-path") and i + 1 < len(args):
            i += 2
            continue
        if a.startswith("-"):
            i += 1
            continue
        break
    if i >= len(args):
        return None
    sub, rest = args[i], args[i + 1:]
    if sub == "config" and any(bad_config(r) for r in rest if not r.startswith("-")):
        return "this session may not set push.followTags or a remote's push refspecs."
    if sub != "push":
        return None
    positional, j = [], 0
    while j < len(rest):
        a = rest[j]
        if a in ("-o", "--push-option", "--repo", "--receive-pack", "--exec"):
            j += 2
            continue
        if re.match(r"--(tags|follow-tags|mirror|all)(=|$)", a):
            return "this session may not push tags, all branches or a mirror."
        if a == "tag":
            return "this session may not push a tag."
        if not a.startswith("-"):
            positional.append(a)
        j += 1
    for k, ref in enumerate(positional):
        if ref.startswith("$"):
            return "this session may not push a ref named by a variable."
        if k == 0:
            continue
        for part in ref.split(":"):
            if bad_ref(part):
                return "this session may not push a tag or a release line."
    return None


GH_VALUE_OPTS = {"-X", "--method", "-f", "-F", "--field", "--raw-field", "--input", "-H", "--header",
                 "-q", "--jq", "-t", "--template", "--hostname", "--cache", "-p", "--preview"}


def check_gh(args):
    sub = next((a for a in args if not a.startswith("-")), None)
    if sub == "release":
        rest = args[args.index("release") + 1:]
        action = next((a for a in rest if not a.startswith("-")), "")
        if action in ("create", "upload", "edit", "delete", "delete-asset"):
            return "this session may not create or change a release."
        return None
    if sub != "api":
        return None
    rest = args[args.index("api") + 1:]
    method, fields, has_input, endpoint, i = None, [], False, None, 0
    while i < len(rest):
        a = rest[i]
        val = rest[i + 1] if i + 1 < len(rest) else ""
        if a in GH_VALUE_OPTS:
            if a in ("-X", "--method"):
                method = val
            elif a in ("-f", "-F", "--field", "--raw-field"):
                fields.append(val)
            elif a == "--input":
                has_input = True
            i += 2
            continue
        m = re.match(r"(-X|--method=)(.+)", a)
        if m:
            method = m.group(2)
        elif re.match(r"(-[fF]|--field=|--raw-field=).", a):
            fields.append(re.sub(r"^(-[fF]|--field=|--raw-field=)", "", a))
        elif a.startswith("--input="):
            has_input = True
        elif not a.startswith("-") and endpoint is None:
            endpoint = a
        i += 1
    if endpoint is None:
        return None
    method = (method or ("POST" if fields or has_input else "GET")).upper()
    path = endpoint.split("?", 1)[0].strip("/").lower()
    if path == "graphql":
        text = " ".join(fields).lower()
        if "mutation" in text and re.search(
                r"(create|update|delete)refs?\b|release|ruleset|deployment|environment|refs/tags", text):
            return "this session may not change a ref, release, ruleset, deployment or environment."
        return None
    if method == "GET":
        return None
    if path.startswith("$"):
        return "this session may not write to an API path named by a variable."
    if (re.search(r"(^|/)(releases|rulesets|environments|pending_deployments)(/|$)", path)
            or re.search(r"(^|/)git/tags(/|$)", path)
            or re.search(r"(^|/)git/refs/(?!heads/)", path)):
        return "this session may not change a tag, release, ruleset, environment or deployment."
    if re.search(r"(^|/)git/refs$", path):
        refs = [f.split("=", 1)[1] for f in fields if f.startswith("ref=")]
        if has_input or not refs or not all(r.startswith("refs/heads/") and not bad_ref(r[11:]) for r in refs):
            return "this session may create only branch refs."
    return None


def main():
    text = re.sub(r"\\\n", " ", sys.stdin.read())
    text = text.replace("\n", " ; ")
    for cmd in commands(text):
        for i, w in enumerate(cmd):
            name = os.path.basename(w)
            reason = check_git(cmd[i + 1:]) if name == "git" else check_gh(cmd[i + 1:]) if name == "gh" else None
            if reason:
                print(reason)
                return 2
    return 0


sys.exit(main())
PY
)

if [ "$tool" = Bash ]; then
  cmd=$(printf '%s' "$input" | jq -r '.tool_input.command // empty' 2>/dev/null)
  reason=$(printf '%s' "$cmd" | python3 -I -c "$TAG_CHECK" 2>/dev/null)
  [ $? -eq 2 ] && refuse_tag "$reason"
  # The push itself (including `git -C <dir> push`), for the main check below.
  segs=$(printf '%s\n' "$cmd" | sed -e ':a' -e '/\\$/N; s/\\\n/ /; ta' | sed -E 's/(&&|\|\||[;|&()])/\n/g' |
    grep -E '(^|[[:space:]])git([[:space:]]+-[^[:space:]]+([[:space:]]+[^-[:space:]][^[:space:]]*)?)*[[:space:]]+push([[:space:]]|$)')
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
