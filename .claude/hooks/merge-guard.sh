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
# Tags, releases, release lines, environments, rulesets, the release
# workflow and approving a workflow run are refused for every session, the
# runner included: only the owner tags, releases, cuts release lines and
# approves runs, by hand (X-sec-S5-05-07, X-sec-S5-08-09). That check runs
# before the runner's exemption. A comment holding an operator instruction
# is refused for every session but the runner (X-sec-S5-08-09). It reads the
# command as shell words
# (TAG_CHECK, Python's shlex, including the commands inside `sh -c "..."`);
# without python3 it lets the call through, like any other failure here.

input=$(cat)
tool=$(printf '%s' "$input" | jq -r '.tool_name // empty' 2>/dev/null) || exit 0

refuse_tag() {
  echo "Blocked by .claude/hooks/merge-guard.sh: $1 No session pushes tags or release lines, creates releases, runs the release workflow, approves workflow runs, or changes environments or rulesets; the owner does. (Text that only mentions such a command: write the text with the Write tool, then pass the file: \`git commit -F <file>\`, \`gh api … -F body=@<file>\`. A ref in a variable or a substitution: write it out.)" >&2
  exit 2
}

# Exit 2: refused for every session. Exit 3: a merge, refused for every
# session but the runner. The reason is printed.
TAG_CHECK=$(cat <<'PY'
import os, re, shlex, sys

OPS = ";&|()<>"
WORD_OR_OP = re.compile(r"[;&|()<>]+|[^\s;&|()<>]+")


def scan(text):
    """The text with comments removed (a `#` that starts a word, outside
    quotes, to the end of its line) and each unquoted newline made `;`."""
    out, quote, prev, i = [], None, "\n", 0
    while i < len(text):
        c = text[i]
        if quote:
            # Inside "..." and $'...' a backslash escapes the next character.
            if c == "\\" and quote in ('"', "$'") and i + 1 < len(text):
                out.append(c + text[i + 1])
                i += 2
                continue
            if c == quote[-1]:
                quote = None
            out.append(c)
        elif c == "$" and text[i + 1:i + 2] == "'":
            quote = "$'"
            out.append("$'")
            i += 2
            prev = "'"
            continue
        elif c in "'\"":
            quote = c
            out.append(c)
        elif c == "\\" and i + 1 < len(text):
            # An escaped character is part of a word, never a space before a comment.
            out.append(c + text[i + 1])
            i += 2
            prev = "x"
            continue
        elif c == "#" and (prev.isspace() or prev in OPS):
            end = text.find("\n", i)
            i = len(text) if end < 0 else end
            prev = "\n"
            continue
        elif c == "\n":
            out.append(" ; ")
        else:
            out.append(c)
        prev = c
        i += 1
    return "".join(out)


def words(text, depth=0):
    """Shell words, with each operator its own word. A word holding spaces
    (the script of `sh -c "..."`) is read again, two levels deep. Text shlex
    can't read (an apostrophe in a heredoc) is split on spaces and operators."""
    try:
        lex = shlex.shlex(text, posix=True, punctuation_chars=OPS)
        lex.whitespace_split = True
        lex.commenters = ""
        toks = list(lex)
    except ValueError:
        toks = [t.strip("'\"") for t in WORD_OR_OP.findall(text)]
    out = []
    for t in toks:
        out.append(t)
        if depth < 2 and re.search(r"\s", t):
            out += [";"] + words(t, depth + 1) + [";"]
    return out


def redirection(w):
    """`>`, `2>&`, `<<<`, `&>` and the like: not a command separator."""
    return bool(w) and set(w) <= set("<>&|") and ("<" in w or ">" in w)


def commands(text):
    cmd, out, toks, i = [], [], words(text), 0
    while i < len(toks):
        w = toks[i]
        i += 1
        if redirection(w):
            # Drop the redirection, its target (or heredoc delimiter) and a
            # file-descriptor number just before it; the command goes on.
            if cmd and cmd[-1].isdigit():
                cmd.pop()
            if i < len(toks) and not (set(toks[i]) <= set(OPS)):
                i += 1
            continue
        if w and set(w) <= set(OPS):
            if cmd:
                out.append(cmd)
            cmd = []
        elif w:
            cmd.append(w)
    if cmd:
        out.append(cmd)
    return out


BAD_KEY = re.compile(r"push\.followtags|remote\..+\.(push|mirror)")


def bad_config(key):
    return BAD_KEY.fullmatch(key.split("=", 1)[0].lower()) is not None


def unreadable(word):
    """A variable, a command substitution or a pattern: the hook can't tell what it names."""
    return any(c in word for c in "$`*")


def bad_ref(part):
    p = part.lstrip("+")
    if unreadable(p):
        return True
    p = re.sub(r"^refs/", "", p)
    # A tag, a version (what the release workflow takes as a tag), or a
    # release line as the rulesets define it (release/v*.*): a dot after v.
    # A branch like v2-topic or release/v052-rc1 is neither.
    return (p.startswith("tags/") or re.match(r"v[0-9]+\.", p) is not None
            or re.match(r"(heads/)?release/v[^/]*\.", p) is not None)


def long_option(a, names):
    """`--tag`, `--mirr=x`: git takes any unambiguous prefix of a long option."""
    opt = a[2:].split("=", 1)[0] if a.startswith("--") else ""
    return bool(opt) and any(n.startswith(opt) for n in names)


def positionals(args, value_opts):
    out, i = [], 0
    while i < len(args):
        a = args[i]
        if a in value_opts:
            i += 2
            continue
        if not a.startswith("-"):
            out.append(a)
        i += 1
    return out


CONFIG = "this session may not set push.followTags, a remote's push refspecs or a mirror."


def check_git(args, fed):
    i = 0
    while i < len(args):
        a = args[i]
        if a == "-c" and i + 1 < len(args):
            if bad_config(args[i + 1]):
                return CONFIG
            i += 2
            continue
        if (a.startswith("-c") and len(a) > 2 and bad_config(a[2:])) or (
                a.startswith("--config-env=") and bad_config(a[len("--config-env="):])):
            return CONFIG
        if a in ("-C", "--git-dir", "--work-tree", "--namespace", "--exec-path", "--config-env") and i + 1 < len(args):
            if a == "--config-env" and bad_config(args[i + 1]):
                return CONFIG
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
        return CONFIG
    if sub == "remote" and any(long_option(r, ("mirror",)) for r in rest):
        return CONFIG
    if sub != "push":
        return None
    if fed:
        return "this session may not push refs that xargs or parallel supply."
    for a in rest:
        if long_option(a, ("tags", "follow-tags", "mirror", "all")):
            return "this session may not push tags, all branches or a mirror."
        if a == "tag":
            return "this session may not push a tag."
    refs = positionals(rest, {"-o", "--push-option", "--repo", "--receive-pack", "--exec"})
    for k, ref in enumerate(refs):
        if k == 0:
            if unreadable(ref):
                return "this session may not push to a remote named by a variable or a substitution."
            continue
        for part in ref.split(":"):
            if bad_ref(part):
                return "this session may not push a tag, a release line, a pattern or a ref it can't read."
    return None


GH_GLOBAL = {"-R", "--repo", "--hostname"}
GH_API_VALUES = {"-X", "--method", "-f", "-F", "--field", "--raw-field", "--input", "-H", "--header",
                 "-q", "--jq", "-t", "--template", "--hostname", "--cache", "-p", "--preview"}
GQL_BAD = re.compile(r"(create|update|delete)refs?\b|release|ruleset|deployment|environment|refs/tags|"
                     r"workflowdispatch|(merge|automerge)pullrequest|enablepullrequestautomerge")
GQL_MERGE = re.compile(r"(merge|automerge)pullrequest|enablepullrequestautomerge")
ID_PARENTS = {"pulls", "issues", "comments", "runs", "commits", "reviews", "check-runs"}
# The header of an instruction to the cloud operator (infra/operator/message.py):
# only the build runner posts one (X-sec-S5-08-09).
INSTRUCTION = "operator-instruction v1"
INSTRUCTION_REFUSAL = ("instruction", "this session may not post an operator instruction; only the build runner does.")


def file_text(name):
    """A body file's text, or None when it can't be read (stdin, missing)."""
    if not name or name == "-" or unreadable(name):
        return None
    try:
        with open(os.path.expanduser(name), encoding="utf-8", errors="replace") as f:
            return f.read(1 << 20)
    except OSError:
        return None


def holds_instruction(fields, input_src, whole):
    """Whether a write's body may hold an operator instruction: in a field's
    value, a body file (`body=@f`, `--input f`), or text written into the
    command itself (a heredoc fed to `--input -`)."""
    texts = [whole]
    for f in fields:
        value = f.split("=", 1)[1] if "=" in f else f
        texts.append(value)
        if value.startswith("@"):
            texts.append(file_text(value[1:]) or "")
    if input_src is not None:
        texts.append(file_text(input_src) or "")
    return any(INSTRUCTION in t for t in texts)


def check_gh(args, whole):
    pos = positionals(args, GH_GLOBAL)
    if not pos:
        return None
    sub = pos[0]
    after = args[args.index(sub) + 1:]
    action = (positionals(after, GH_GLOBAL) or [""])[0]
    if sub == "release":
        if action in ("create", "new", "upload", "edit", "delete", "delete-asset"):
            return "this session may not create or change a release."
        return None
    if sub in ("secret", "variable") and action in ("set", "delete", "remove") and any(
            a in ("-e", "--env") or a.startswith("--env=") or (a.startswith("-e") and len(a) > 2) for a in after):
        return "this session may not change an environment's secrets or variables."
    if sub == "workflow" and action == "run":
        target = (positionals(after, GH_GLOBAL | {"--ref", "-r", "-f", "-F", "--field", "--raw-field"})[1:] or [""])[0]
        if re.fullmatch(r"(\.github/workflows/)?release(\.ya?ml)?", target.lower()):
            return "this session may not run the release workflow."
        return None
    if sub == "pr" and action == "merge":
        return ("merge", "this session may not merge pull requests.")
    if sub in ("pr", "issue") and action == "comment":
        files = [v for k, v in zip(after, after[1:]) if k in ("-F", "--body-file")]
        files += [a.split("=", 1)[1] for a in after if a.startswith("--body-file=")]
        if holds_instruction([], None, whole) or any(INSTRUCTION in (file_text(f) or "") for f in files):
            return INSTRUCTION_REFUSAL
        return None
    if sub != "api":
        return None
    rest = after
    method, fields, input_src, endpoint, i = None, [], None, None, 0
    while i < len(rest):
        a = rest[i]
        val = rest[i + 1] if i + 1 < len(rest) else ""
        if a in GH_API_VALUES:
            if a in ("-X", "--method"):
                method = val
            elif a in ("-f", "-F", "--field", "--raw-field"):
                fields.append(val)
            elif a == "--input":
                input_src = val
            i += 2
            continue
        m = re.match(r"(-X|--method=)(.+)", a)
        if m:
            method = m.group(2)
        elif re.match(r"(-[fF]|--field=|--raw-field=).", a):
            fields.append(re.sub(r"^(-[fF]|--field=|--raw-field=)", "", a))
        elif a.startswith("--input="):
            input_src = a[len("--input="):]
        elif not a.startswith("-") and endpoint is None:
            endpoint = a
        i += 1
    if endpoint is None:
        return None
    method = (method or ("POST" if fields or input_src is not None else "GET")).upper()
    path = re.sub(r"^[a-z]+://[^/]+", "", endpoint.split("?", 1)[0].lower()).strip("/")
    if re.search(r"(^|/)graphql$", path):
        # A body from a file or stdin can't be read here; `-f query=` covers
        # every ordinary use.
        if input_src is not None or any(re.match(r"[^=]*=@", f) for f in fields):
            return "this session may not send a GraphQL request from a file or stdin; pass the query with -f."
        text = " ".join(fields).lower()
        # A request the hook can't read in full is refused: a substitution, or
        # a variable in a mutation or in place of the whole query. A
        # written-out query with GraphQL variables is not.
        unread = any("$(" in f or "`" in f or ("$" in f and ("mutation" in f.lower() or "{" not in f))
                     for f in fields if re.match(r"query=", f))
        if unread:
            return "this session may not send a GraphQL request it can't read in full; pass it with -f, written out."
        if "addcomment" in text and holds_instruction(fields, input_src, whole):
            return INSTRUCTION_REFUSAL
        if "mutation" in text and GQL_BAD.search(text):
            if GQL_MERGE.search(text):
                return ("merge", "this session may not merge pull requests.")
            return "this session may not change a ref, release, ruleset, deployment, environment or workflow run."
        return None
    if method == "GET":
        return None
    # A variable is read as an id only right after pulls, issues and the like
    # ("repos/o/r/pulls/$PR/merge"); anywhere else in a write path it's refused.
    segments = path.split("/")
    for k, seg in enumerate(segments):
        if unreadable(seg):
            if (k > 0 and segments[k - 1] in ID_PARENTS
                    and re.fullmatch(r"\$(\w+|\{\w+\})", seg)):
                segments[k] = "0"
            else:
                return "this session may not write to an API path named by a variable or a substitution."
    path = "/".join(segments)
    if (re.search(r"(^|/)(releases|rulesets|environments|pending_deployments)(/|$)", path)
            or re.search(r"(^|/)git/tags(/|$)", path)
            or re.search(r"(^|/)git/refs/(?!heads/)", path)
            or re.search(r"(^|/)actions/workflows/(release\.ya?ml|\d+)/dispatches$", path)):
        return "this session may not change a tag, release, ruleset, environment, deployment or workflow run."
    if re.search(r"(^|/)actions/runs/[^/]+/approve$", path):
        return "this session may not approve a workflow run."
    if re.search(r"(^|/)issues/[^/]+/comments$", path) and holds_instruction(fields, input_src, whole):
        return INSTRUCTION_REFUSAL
    m = re.search(r"(^|/)git/refs/heads/(.+)$", path)
    if m and bad_ref(m.group(2)):
        return "this session may not change a release line."
    if re.search(r"(^|/)git/refs$", path):
        refs = [f.split("=", 1)[1] for f in fields if f.startswith("ref=")]
        if input_src is not None or not refs or not all(r.startswith("refs/heads/") and not bad_ref(r) for r in refs):
            return "this session may create only branch refs."
    if re.search(r"(^|/)pulls/[^/]+/(merge|ccr/auto_merge)$", path) or re.search(r"(^|/)merges$", path):
        return ("merge", "this session may not merge pull requests.")
    return None


def main():
    whole = re.sub(r"\\\n", " ", sys.stdin.read())
    # Read twice: as a whole, with quotes running across lines and comments
    # removed, and line by line with nothing removed, so neither an
    # apostrophe in a heredoc nor a quote the reading gets wrong can hide a
    # command (a line shlex can't read is split on spaces and operators).
    cmds = commands(scan(whole))
    for line in whole.split("\n"):
        cmds += commands(line)
    merge = None
    for cmd in cmds:
        for w in cmd:
            if w.startswith("GIT_CONFIG") and re.search(r"push\.followtags|remote\.[^=\s]+\.(push|mirror)", w.lower()):
                print(CONFIG)
                return 2
        for i, w in enumerate(cmd):
            name = os.path.basename(w)
            if name == "git":
                reason = check_git(cmd[i + 1:], any(os.path.basename(x) in ("xargs", "parallel") for x in cmd[:i]))
            elif name == "gh":
                reason = check_gh(cmd[i + 1:], whole)
            else:
                continue
            if isinstance(reason, tuple):
                merge = merge or reason[1]
            elif reason:
                print(reason)
                return 2
    if merge:
        print(merge)
        return 3
    return 0


sys.exit(main())
PY
)

merge_reason=
parsed=
if [ "$tool" = Bash ]; then
  # Continuation lines joined, so a command split with a backslash is read whole.
  cmd=$(printf '%s' "$input" | jq -r '.tool_input.command // empty' 2>/dev/null | sed -e ':a' -e '/\\$/N; s/\\\n/ /; ta')
  reason=$(printf '%s' "$cmd" | python3 -I -c "$TAG_CHECK" 2>/dev/null)
  case $? in
    0) parsed=1 ;;
    2) refuse_tag "$reason" ;;
    3) parsed=1; merge_reason=$reason ;;
    *)
      # The parser didn't run (no python3) or failed: refuse only the
      # commands it exists to read, so reading and committing still work.
      if printf '%s\n' "$cmd" | grep -Eq -e '(^|[^[:alnum:]_.-])git([^;&|]*[[:space:]])?push([[:space:]]|$)' \
           -e '(^|[^[:alnum:]_.-])gh[[:space:]].*(release|workflow[[:space:]]+run|graphql)' \
           -e '(^|[^[:alnum:]_.-])gh[[:space:]].*(secret|variable)[[:space:]].*(-e|--env)' \
           -e '(^|[^[:alnum:]_.-])gh[[:space:]].*api.*((-X|--method)[[:space:]=]*["'"'"']?(POST|PUT|PATCH|DELETE)|[[:space:]](-[fF]|--field|--raw-field|--input))'; then
        refuse_tag "the guard couldn't read this command."
      fi ;;
  esac
  # The push itself (including `git -C <dir> push`), for the main check below.
  segs=$(printf '%s\n' "$cmd" | sed -E 's/(&&|\|\||[;|&()])/\n/g' |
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
  mcp__github__add_issue_comment)
    body=$(printf '%s' "$input" | jq -r '.tool_input.body // empty' 2>/dev/null)
    case "$body" in *"operator-instruction v1"*) refuse "this session may not post an operator instruction; only the build runner does." ;; esac ;;
  Bash)
    [ -n "$merge_reason" ] && refuse "$merge_reason"
    # $segs (above) holds only the push itself, not other commands chained
    # with it. A bare `git push` while on main, and raw API calls, get
    # through; branch protection on main backs those.
    if printf '%s\n' "$segs" |
       grep -Eq -e '--(all|mirror)([[:space:]=]|$)' -e "([[:space:]:+'\"]|^)(refs/heads/)?main(['\"]|[[:space:]<>]|$)"; then
      refuse "this session may not push to main."
    fi
    # The same merge check when the parser didn't run (no python3).
    if [ -z "$parsed" ] && printf '%s\n' "$cmd" | grep -Eq '(^|[[:space:];&|(])gh[[:space:]]+(pr[[:space:]]+merge|api[[:space:]].*/merge)'; then
      refuse "this session may not merge pull requests."
    fi ;;
esac
exit 0
